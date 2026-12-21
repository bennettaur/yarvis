//! A workspace repo's stacked pull requests.
//!
//! Two sources are combined here. The API-derived stack
//! (`GithubClient::pr_stack`) knows every layer's review state and check
//! rollup but has to infer membership from base/head branch names, because
//! GitHub ships stacks through the `gh stack` CLI and exposes no API for them.
//! The CLI knows the real grouping (GitHub's stack number, which branches
//! belong, and whether each needs a rebase) but only from inside a checkout,
//! which is exactly what a workspace has.
//!
//! So the CLI decides membership and order when it is available, the API
//! supplies each layer's status, and a repo without `gh stack` still gets the
//! derived stack rather than nothing.

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
use yarvis_forge::types::pr::{
    ChecksSummary, MergeMethod, NO_PULL_REQUEST, PrRef, PrStack, StackEntry,
};
use yarvis_git::{GhRunner, GitRunOptions, GitRunResult, GitRunner};
use yarvis_llm::error::redact_secrets;

use super::integrity::{check_before_write, describe_findings};
use super::prs::branch_pr;
use super::service::{
    RepoRemote, WorkspaceError, WorkspaceRepo, WorkspaceRepoPr, WorkspaceResult, get_repo,
    get_workspace, parse_repo_remote, raise_integrity_alert,
};
use super::worktrees::{ResolveWorktreeError, resolve_worktree};
use crate::AppState;
use crate::features::factory::ship::factory_merge;

/// `gh stack view` is a couple of API calls; it should never take this long.
const VIEW_TIMEOUT: Duration = Duration::from_secs(30);

/// Merging a stack walks it PR by PR, and each merge waits on GitHub.
const MERGE_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// One branch as `gh stack view --json` reports it.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GhStackBranch {
    pub name: Option<String>,
    pub is_current: Option<bool>,
    pub is_merged: Option<bool>,
    pub is_queued: Option<bool>,
    pub needs_rebase: Option<bool>,
    pub pr: Option<GhStackPr>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct GhStackPr {
    pub number: Option<i64>,
    pub url: Option<String>,
    pub state: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GhStackView {
    pub trunk: Option<String>,
    pub current_branch: Option<String>,
    pub number: Option<i64>,
    #[serde(default)]
    pub branches: Vec<GhStackBranch>,
}

/// Everything `gh` writes reaches the user's screen, and it is the combined
/// output of a third-party extension and the `git` subprocesses it drives.
/// Redacting is cheaper than reasoning about what all of that might print.
fn gh_output(result: &GitRunResult) -> String {
    let parts: Vec<&str> = [result.stdout.trim(), result.stderr.trim()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect();
    redact_secrets(&parts.join("\n"))
}

/// Reads the stack the worktree is on. A non-zero exit is the ordinary answer
/// here (no stack, no extension, no `gh` at all), so it comes back as a reason
/// rather than an error: the caller still has an API-derived stack to show,
/// and the reason tells the user why the CLI half is missing.
async fn read_gh_stack(gh: &dyn GitRunner, cwd: &Path) -> Result<GhStackView, String> {
    let args = ["stack", "view", "--json"].map(String::from).to_vec();
    let options = GitRunOptions {
        cwd: Some(cwd.to_path_buf()),
        timeout: Some(VIEW_TIMEOUT),
        stdin: None,
    };
    // A missing `gh` binary fails the spawn rather than exiting non-zero, and
    // "the CLI isn't installed" is the most ordinary reason here.
    let result = gh
        .run(args, options)
        .await
        .map_err(|e| redact_secrets(&e.to_string()))?;
    if result.exit_code != 0 {
        let output = gh_output(&result);
        return Err(if output.is_empty() {
            format!("gh stack view exited {}", result.exit_code)
        } else {
            output
        });
    }
    let parsed: Value = serde_json::from_str(&result.stdout)
        .map_err(|_| "could not parse gh stack view output".to_string())?;
    if !parsed.get("branches").is_some_and(Value::is_array) {
        return Err(if parsed.is_object() {
            "gh stack view returned no branches".to_string()
        } else {
            "could not parse gh stack view output".to_string()
        });
    }
    serde_json::from_value(parsed).map_err(|_| "could not parse gh stack view output".to_string())
}

/// A layer the CLI knows about but the API walk did not reach: a branch pushed
/// with no pull request yet, or one whose PR the derived stack stopped short
/// of. Everything the API would have supplied is left empty rather than
/// guessed, and `status_known` says so, because empty checks are otherwise
/// indistinguishable from passing ones.
fn entry_from_branch(branch: &GhStackBranch, owner: &str, repo: &str) -> StackEntry {
    let pr = branch.pr.clone().unwrap_or_default();
    let number = pr.number.unwrap_or(NO_PULL_REQUEST);
    let state = pr.state.unwrap_or_default().to_lowercase();
    let state_or_default = if !state.is_empty() {
        state.clone()
    } else if number == NO_PULL_REQUEST {
        "none".to_string()
    } else {
        "open".to_string()
    };
    StackEntry {
        pr_ref: PrRef::Github {
            owner: owner.to_string(),
            repo: repo.to_string(),
            number,
        },
        number,
        title: String::new(),
        url: pr.url.unwrap_or_default(),
        base_ref: String::new(),
        head_ref: branch.name.clone().unwrap_or_default(),
        head_sha: String::new(),
        state: state_or_default,
        merged: branch.is_merged.unwrap_or(false) || state == "merged",
        draft: false,
        queued: branch.is_queued.unwrap_or(false) || state == "queued",
        checks: ChecksSummary {
            total: 0,
            success: 0,
            failure: 0,
            pending: 0,
        },
        review_decision: None,
        is_current: branch.is_current.unwrap_or(false),
        needs_update: branch.needs_rebase.unwrap_or(false),
        status_known: false,
    }
}

/// Rebuilds the stack from the CLI's branch list, taking each layer's status
/// from the matching API entry.
///
/// The CLI is authoritative on membership and order, so a PR the branch walk
/// picked up that `gh stack` doesn't consider part of the stack is dropped:
/// the walk can't tell a stack from two unrelated PRs that happen to chain,
/// and the CLI can. It settles `is_current` for the same reason: it reads the
/// branch the worktree is actually on, where the walk only knows which PR it
/// was seeded from, and honouring both would let two layers claim the spot.
///
/// `needs_update` is the one field taken as the union of the two verdicts:
/// both sides compare real commits, and either being sure is enough.
pub fn apply_gh_stack(
    derived: Option<&PrStack>,
    view: &GhStackView,
    owner: &str,
    repo: &str,
) -> PrStack {
    let derived_entries = derived.map(|d| d.entries.as_slice()).unwrap_or_default();
    let by_number: HashMap<i64, &StackEntry> =
        derived_entries.iter().map(|e| (e.number, e)).collect();
    let by_branch: HashMap<&str, &StackEntry> = derived_entries
        .iter()
        .map(|e| (e.head_ref.as_str(), e))
        .collect();

    let entries = view
        .branches
        .iter()
        .map(|branch| {
            let matched = branch
                .pr
                .as_ref()
                .and_then(|pr| pr.number)
                .filter(|n| *n != 0)
                .and_then(|n| by_number.get(&n))
                .or_else(|| {
                    branch
                        .name
                        .as_deref()
                        .filter(|name| !name.is_empty())
                        .and_then(|name| by_branch.get(name))
                });
            let base = match matched {
                Some(entry) => (*entry).clone(),
                None => entry_from_branch(branch, owner, repo),
            };
            StackEntry {
                is_current: branch.is_current.unwrap_or(false),
                merged: base.merged || branch.is_merged.unwrap_or(false),
                queued: base.queued || branch.is_queued.unwrap_or(false),
                needs_update: base.needs_update || branch.needs_rebase.unwrap_or(false),
                ..base
            }
        })
        .collect();

    PrStack {
        trunk: view
            .trunk
            .clone()
            .or_else(|| derived.map(|d| d.trunk.clone()))
            .unwrap_or_default(),
        entries,
        stack_number: view.number,
        // The CLI lists the stack in full, so nothing is cut off once it has spoken.
        truncated: false,
    }
}

/// The layers `gh stack merge <up_to>` would actually land: that PR and
/// everything below it not already merged, bottom first, the order the merge
/// happens in.
///
/// Mirrored by `mergePlan` in `src/lib/pr/stack.ts`, which is what the
/// confirm button counts. Keeping the two in step is the point; see
/// [`merge_workspace_repo_stack`].
pub fn merge_plan(stack: &PrStack, up_to: i64) -> Vec<i64> {
    if up_to == NO_PULL_REQUEST {
        return Vec::new();
    }
    let Some(top) = stack.entries.iter().position(|e| e.number == up_to) else {
        return Vec::new();
    };
    stack.entries[..=top]
        .iter()
        .filter(|e| e.number != NO_PULL_REQUEST && !e.merged)
        .map(|e| e.number)
        .collect()
}

/// The stack as the right column's Stack tab reads it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceStack {
    pub stack: Option<PrStack>,
    /// Why `gh stack` didn't contribute, when it didn't.
    pub gh_stack_error: Option<String>,
    /// Why GitHub didn't contribute, when it didn't. A stack still renders
    /// without it, but every layer comes back with `status_known` false, and
    /// the reason is what explains the blanks.
    pub pr_stack_error: Option<String>,
}

/// The stack for one workspace repo: derived from the API, then reconciled
/// against `gh stack` in the worktree. `derived` reads the API's stack
/// (`Ok(None)` when there is nothing to read it from); it runs alongside the
/// CLI. A failure on either half is survivable and reported as such.
pub async fn load_workspace_stack(
    gh: &dyn GitRunner,
    derived: impl Future<Output = Result<Option<PrStack>, String>>,
    worktree_path: &Path,
    owner: &str,
    repo: &str,
) -> WorkspaceStack {
    let (derived, cli) = tokio::join!(derived, read_gh_stack(gh, worktree_path));
    let (stack, pr_stack_error) = match derived {
        Ok(stack) => (stack, None),
        Err(e) => (None, Some(e)),
    };
    match cli {
        Err(reason) => WorkspaceStack {
            stack,
            gh_stack_error: Some(reason),
            pr_stack_error,
        },
        Ok(view) => WorkspaceStack {
            stack: Some(apply_gh_stack(stack.as_ref(), &view, owner, repo)),
            gh_stack_error: None,
            pr_stack_error,
        },
    }
}

/// What a merge did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StackMergeResult {
    pub merged: bool,
    /// What `gh` said, so a refusal reaches the user with its reason intact.
    pub output: String,
}

fn merge_flag(method: MergeMethod) -> &'static str {
    match method {
        MergeMethod::Merge => "--merge",
        MergeMethod::Squash => "--squash",
        MergeMethod::Rebase => "--rebase",
    }
}

/// Merges the stack in a worktree, up to and including `up_to`.
///
/// Scoped to a PR rather than the whole stack: the layers above the one being
/// looked at are the ones least likely to be ready, and `gh stack merge <pr>`
/// stops there. The merge is all-or-nothing on GitHub's side, so a failure
/// here leaves the stack as it was. With no method, `gh` uses the repo's
/// last-used one, as when a user runs it by hand.
pub async fn merge_stack(
    gh: &dyn GitRunner,
    worktree_path: &Path,
    up_to: i64,
    method: Option<MergeMethod>,
) -> Result<StackMergeResult, yarvis_git::GitError> {
    let mut args: Vec<String> = vec![
        "stack".into(),
        "merge".into(),
        up_to.to_string(),
        "--yes".into(),
    ];
    if let Some(method) = method {
        args.push(merge_flag(method).into());
    }
    let options = GitRunOptions {
        cwd: Some(worktree_path.to_path_buf()),
        timeout: Some(MERGE_TIMEOUT),
        stdin: None,
    };
    let result = gh.run(args, options).await?;
    Ok(StackMergeResult {
        merged: result.exit_code == 0,
        output: gh_output(&result),
    })
}

/// Everything reading or merging a workspace repo's stack needs: which
/// worktree to run `gh` in, which GitHub repo it belongs to, and the branch.
struct StackContext {
    worktree_path: PathBuf,
    /// The repo's primary clone, whose git data every worktree shares.
    clone_path: PathBuf,
    owner: String,
    repo: String,
    branch: Option<String>,
    /// The main PR the poller found on the primary branch.
    polled_pr_number: Option<i64>,
}

/// The repo is matched on its workspace as well as its own id: this leads to
/// an irreversible merge, which should be reachable only through the
/// workspace that holds the worktree it runs in.
///
/// A repo that isn't on GitHub has no stack to read (Azure DevOps has no
/// equivalent), so it's refused rather than answered with an empty stack,
/// which would read as "not stacked".
async fn stack_context(
    db: &sqlx::PgPool,
    workspace_id: Uuid,
    workspace_repo_id: Uuid,
    worktree: Option<&Path>,
    git: &dyn GitRunner,
) -> WorkspaceResult<StackContext> {
    let wr: Option<WorkspaceRepo> =
        sqlx::query_as("SELECT * FROM workspace_repos WHERE id = $1 AND workspace_id = $2")
            .bind(workspace_repo_id)
            .bind(workspace_id)
            .fetch_optional(db)
            .await?;
    let wr = wr.ok_or_else(|| WorkspaceError::not_found("workspace repo not found"))?;
    let repo = get_repo(db, wr.repo_id)
        .await?
        .ok_or_else(|| WorkspaceError::not_found("workspace repo not found"))?;
    let prs: Vec<WorkspaceRepoPr> =
        sqlx::query_as("SELECT * FROM workspace_repo_pr WHERE workspace_repo_id = $1")
            .bind(workspace_repo_id)
            .fetch_all(db)
            .await?;

    let remote = parse_repo_remote(&repo.clone_url);
    if matches!(remote, Some(RepoRemote::Azure { .. })) {
        return Err(WorkspaceError::invalid(
            "stacked pull requests are a GitHub feature",
        ));
    }
    let target = resolve_worktree(db, workspace_repo_id, worktree, git)
        .await
        .map_err(|e| match e {
            ResolveWorktreeError::Db(e) => WorkspaceError::Db(e),
            other => WorkspaceError::invalid(redact_secrets(&other.to_string())),
        })?;
    // The clone URL is the source of truth for a repo that has one; the
    // registration columns are the fallback, as in the poller.
    let (owner, name) = match remote {
        Some(RepoRemote::Github { owner, repo }) => (owner, repo),
        _ => (repo.owner.clone(), repo.repo.clone()),
    };
    let polled_pr_number = if target.primary {
        branch_pr(&prs, &wr.branch).map(|pr| i64::from(pr.pr_number))
    } else {
        None
    };
    Ok(StackContext {
        worktree_path: target.path,
        clone_path: PathBuf::from(&repo.primary_clone_path),
        owner,
        repo: name,
        branch: target.branch,
        polled_pr_number,
    })
}

/// Resolves the repo and reads its stack, for the two entry points below.
async fn read_stack(
    state: &AppState,
    workspace_id: Uuid,
    workspace_repo_id: Uuid,
    worktree: Option<&Path>,
    gh: &dyn GitRunner,
    git: &dyn GitRunner,
) -> WorkspaceResult<(WorkspaceStack, StackContext)> {
    let db = state.db.pool()?;
    let context = stack_context(db, workspace_id, workspace_repo_id, worktree, git).await?;
    let client = crate::features::github::github_client(state)
        .await
        .unwrap_or_else(|e| {
            tracing::error!("[workspaces] couldn't read the GitHub token: {e}");
            None
        });

    // The poller watches only the primary branch, so another worktree's PR is
    // looked up here. A failed lookup is reported as `pr_stack_error`; the
    // stack from `gh stack view` still shows.
    let mut pr_number = context.polled_pr_number;
    let mut lookup_error = None;
    if pr_number.is_none()
        && let (Some(client), Some(branch)) = (&client, &context.branch)
    {
        match client
            .find_pr_by_branch(&context.owner, &context.repo, branch)
            .await
        {
            Ok(pr) => pr_number = pr.map(|p| p.number),
            Err(e) => lookup_error = Some(redact_secrets(&e.to_string())),
        }
    }

    let derived = async {
        match (&client, pr_number) {
            (Some(client), Some(number)) => client
                .pr_stack(&context.owner, &context.repo, number)
                .await
                .map(Some)
                .map_err(|e| redact_secrets(&e.to_string())),
            _ => Ok(None),
        }
    };
    let mut loaded = load_workspace_stack(
        gh,
        derived,
        &context.worktree_path,
        &context.owner,
        &context.repo,
    )
    .await;
    if loaded.pr_stack_error.is_none() {
        loaded.pr_stack_error = lookup_error;
    }
    Ok((loaded, context))
}

/// The `gh` runner for the configured GitHub token. `gh stack` is a
/// third-party extension under the user's home folder, and `gh stack merge`
/// drives git in a worktree an agent session can write to, so both see the
/// token; GitHub offers no other way to read or merge a stack. With no token
/// configured `gh` falls back to the user's own `gh auth login`.
async fn gh_runner(state: &AppState) -> GhRunner {
    let token = crate::features::github::github_token(state)
        .await
        .unwrap_or_else(|e| {
            tracing::error!("[workspaces] couldn't read the GitHub token: {e}");
            None
        });
    GhRunner::new(token.as_deref())
}

/// [`workspace_repo_stack`] with the runners given, for tests.
pub async fn workspace_repo_stack_with(
    state: &AppState,
    workspace_id: Uuid,
    workspace_repo_id: Uuid,
    worktree: Option<&Path>,
    gh: &dyn GitRunner,
    git: &dyn GitRunner,
) -> WorkspaceResult<WorkspaceStack> {
    let (stack, _) = read_stack(state, workspace_id, workspace_repo_id, worktree, gh, git).await?;
    Ok(stack)
}

/// The stacked pull requests a workspace repo's branch belongs to, as the
/// right column's Stack tab reads it: `{ stack, ghStackError, prStackError }`.
/// `worktree` picks one of the repo's other worktrees; the primary one when
/// `None`. Errors carry the message the routes map by text ("not found" 404,
/// "being archived" 409, else 400).
pub async fn workspace_repo_stack(
    state: &AppState,
    workspace_id: Uuid,
    workspace_repo_id: Uuid,
    worktree: Option<&Path>,
) -> WorkspaceResult<Value> {
    let gh = gh_runner(state).await;
    let stack = workspace_repo_stack_with(
        state,
        workspace_id,
        workspace_repo_id,
        worktree,
        &gh,
        state.workspaces.git(),
    )
    .await?;
    Ok(serde_json::to_value(stack).unwrap_or(Value::Null))
}

/// What a stack merge acts on, as [`merge_workspace_repo_stack`] takes it.
pub struct StackMerge<'a> {
    pub up_to: i64,
    /// The plan the user was shown: the layers the confirm button counted.
    pub expected: &'a [i64],
    /// Each layer's head commit as the user saw it, by PR number.
    pub expected_heads: &'a HashMap<i64, String>,
    pub method: Option<MergeMethod>,
    pub worktree: Option<&'a Path>,
    /// The device holds the approve scope. Merging a layer a factory run
    /// owns is the user's sign-off, as answering its requests is.
    pub may_approve: bool,
}

/// [`merge_workspace_repo_stack`] with the runners given, for tests.
///
/// The stack is re-read and the plan recomputed, and a plan that differs from
/// `expected` refuses the merge. Membership alone wouldn't be enough:
/// `gh stack merge` takes every layer below the number it is handed too, so an
/// agent restacking in this same worktree between the click and the call could
/// turn a confirmed "merge 2" into five, irreversibly, without anyone being
/// asked again. Restacking mid-review is how the feature is meant to be used.
pub async fn merge_workspace_repo_stack_with(
    state: &AppState,
    workspace_id: Uuid,
    workspace_repo_id: Uuid,
    merge: StackMerge<'_>,
    gh: &dyn GitRunner,
    git: &dyn GitRunner,
) -> WorkspaceResult<StackMergeResult> {
    let (loaded, context) = read_stack(
        state,
        workspace_id,
        workspace_repo_id,
        merge.worktree,
        gh,
        git,
    )
    .await?;
    if let Some(reason) = loaded.gh_stack_error {
        return Err(WorkspaceError::invalid(format!(
            "gh stack is not available here: {reason}"
        )));
    }
    let Some(stack) = loaded
        .stack
        .filter(|s| s.entries.iter().any(|e| e.number == merge.up_to))
    else {
        return Err(WorkspaceError::invalid(format!(
            "#{} is not part of this stack",
            merge.up_to
        )));
    };
    let plan = merge_plan(&stack, merge.up_to);
    if plan != merge.expected {
        let would = if plan.is_empty() {
            "nothing".to_string()
        } else {
            plan.iter()
                .map(|n| format!("#{n}"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        return Err(WorkspaceError::invalid(format!(
            "the stack changed since you looked — it would now merge {would}"
        )));
    }
    // Every layer is held to the rules a single factory PR's merge is.
    let db = state.db.pool()?;
    for number in &plan {
        let head = merge.expected_heads.get(number).map_or("", String::as_str);
        let check = factory_merge(db, &context.owner, &context.repo, *number, head).await?;
        if check.belongs && !merge.may_approve {
            return Err(WorkspaceError::Forbidden(format!(
                "#{number} is a factory PR, and merging one needs a device with the approve scope"
            )));
        }
        if let Some(why) = check.refusal {
            return Err(WorkspaceError::invalid(format!("#{number}: {why}")));
        }
    }
    // `gh stack merge` runs git in this worktree, so it is checked like a
    // sync, right before, and fails closed.
    let findings = check_before_write(git, &context.clone_path, &context.worktree_path).await;
    if !findings.is_empty() {
        let db = state.db.pool()?;
        if let Some(workspace) = get_workspace(db, workspace_id).await? {
            raise_integrity_alert(state, &workspace, &findings).await;
        }
        return Err(WorkspaceError::invalid(format!(
            "the clone's git data has been changed in a way that could run code or alter what is merged: {}",
            describe_findings(&findings)
        )));
    }
    // The plan pins which PRs merge, not what is in them: a push to a layer
    // between the click and the call would merge commits nobody looked at.
    check_layer_heads(gh, &context.worktree_path, &plan, merge.expected_heads).await?;
    Ok(merge_stack(gh, &context.worktree_path, merge.up_to, merge.method).await?)
}

const HEAD_CHECK_TIMEOUT: Duration = Duration::from_secs(30);

/// Refuses unless every layer in `plan` still has the head commit the user
/// saw, read from GitHub through `gh` right before the merge.
async fn check_layer_heads(
    gh: &dyn GitRunner,
    worktree: &Path,
    plan: &[i64],
    expected: &HashMap<i64, String>,
) -> WorkspaceResult<()> {
    for number in plan {
        let Some(seen) = expected.get(number).filter(|sha| !sha.is_empty()) else {
            return Err(WorkspaceError::invalid(format!(
                "#{number}'s head commit wasn't sent; reload the stack and try again"
            )));
        };
        let options = GitRunOptions {
            cwd: Some(worktree.to_path_buf()),
            timeout: Some(HEAD_CHECK_TIMEOUT),
            stdin: None,
        };
        let args = [
            "pr",
            "view",
            &number.to_string(),
            "--json",
            "headRefOid",
            "--jq",
            ".headRefOid",
        ]
        .map(String::from)
        .to_vec();
        let read = gh
            .run(args, options)
            .await
            .map_err(|e| WorkspaceError::invalid(format!("couldn't read #{number}'s head: {e}")))?;
        if read.exit_code != 0 {
            return Err(WorkspaceError::invalid(format!(
                "couldn't read #{number}'s head: {}",
                redact_secrets(read.stderr.trim())
            )));
        }
        if read.stdout.trim() != seen.as_str() {
            return Err(WorkspaceError::invalid(format!(
                "#{number} has new commits since you looked; reload the stack before merging"
            )));
        }
    }
    Ok(())
}

/// Merges the stack up to and including `up_to`, refusing unless a fresh read
/// gives the same plan as `expected`, the layers the user confirmed, and
/// every one of them still has the head commit the user saw.
/// Answers `{ merged, output }`.
pub async fn merge_workspace_repo_stack(
    state: &AppState,
    workspace_id: Uuid,
    workspace_repo_id: Uuid,
    merge: StackMerge<'_>,
) -> WorkspaceResult<Value> {
    let gh = gh_runner(state).await;
    let result = merge_workspace_repo_stack_with(
        state,
        workspace_id,
        workspace_repo_id,
        merge,
        &gh,
        state.workspaces.git(),
    )
    .await?;
    Ok(serde_json::to_value(result).unwrap_or(Value::Null))
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use yarvis_forge::types::pr::ReviewDecision;
    use yarvis_git::{FakeGitRunner, GitError, GitFuture};

    use super::*;

    fn ok(stdout: &str) -> GitRunResult {
        GitRunResult {
            stdout: stdout.into(),
            stderr: String::new(),
            exit_code: 0,
        }
    }

    fn entry(number: i64, head_ref: &str) -> StackEntry {
        StackEntry {
            pr_ref: PrRef::Github {
                owner: "o".into(),
                repo: "r".into(),
                number,
            },
            number,
            title: format!("pr {number}"),
            url: format!("https://github.com/o/r/pull/{number}"),
            base_ref: String::new(),
            head_ref: head_ref.into(),
            head_sha: format!("{number:040}"),
            state: "open".into(),
            merged: false,
            draft: false,
            queued: false,
            checks: ChecksSummary {
                total: 1,
                success: 1,
                failure: 0,
                pending: 0,
            },
            review_decision: Some(ReviewDecision::Approved),
            is_current: false,
            needs_update: false,
            status_known: true,
        }
    }

    fn derived() -> PrStack {
        PrStack {
            trunk: "main".into(),
            stack_number: None,
            truncated: false,
            entries: vec![
                entry(1, "auth"),
                StackEntry {
                    is_current: true,
                    ..entry(2, "api")
                },
            ],
        }
    }

    fn view_json() -> Value {
        json!({
            "trunk": "main",
            "currentBranch": "api",
            "number": 7,
            "branches": [
                { "name": "auth", "isMerged": false, "needsRebase": false, "pr": { "number": 1, "state": "OPEN" } },
                { "name": "api", "isCurrent": true, "needsRebase": true, "pr": { "number": 2, "state": "OPEN" } },
            ],
        })
    }

    fn view() -> GhStackView {
        serde_json::from_value(view_json()).unwrap()
    }

    fn numbers(stack: &PrStack) -> Vec<i64> {
        stack.entries.iter().map(|e| e.number).collect()
    }

    fn heads(stack: &PrStack) -> Vec<&str> {
        stack.entries.iter().map(|e| e.head_ref.as_str()).collect()
    }

    // describe("applyGhStack")

    #[test]
    fn keeps_the_apis_per_layer_status_while_taking_the_clis_grouping() {
        let stack = apply_gh_stack(Some(&derived()), &view(), "o", "r");
        assert_eq!(stack.stack_number, Some(7));
        assert_eq!(numbers(&stack), [1, 2]);
        assert_eq!(
            stack.entries[1].review_decision,
            Some(ReviewDecision::Approved)
        );
        assert_eq!(stack.entries[1].checks.success, 1);
    }

    #[test]
    fn takes_either_sources_word_that_a_layer_needs_restacking() {
        let stack = apply_gh_stack(Some(&derived()), &view(), "o", "r");
        // Only the CLI said so here, and that is enough.
        let needs: Vec<bool> = stack.entries.iter().map(|e| e.needs_update).collect();
        assert_eq!(needs, [false, true]);
    }

    // The branch walk can't tell a stack from two unrelated PRs that happen to
    // chain; `gh stack` can, so its list decides who is in.
    #[test]
    fn drops_a_pull_request_the_cli_does_not_consider_part_of_the_stack() {
        let mut with_stranger = derived();
        with_stranger.entries.push(entry(3, "unrelated"));
        let stack = apply_gh_stack(Some(&with_stranger), &view(), "o", "r");
        assert_eq!(numbers(&stack), [1, 2]);
    }

    #[test]
    fn includes_a_branch_that_has_no_pull_request_yet() {
        let mut with_draft_branch = view();
        with_draft_branch.branches.push(GhStackBranch {
            name: Some("ui".into()),
            is_current: Some(false),
            ..GhStackBranch::default()
        });
        let stack = apply_gh_stack(Some(&derived()), &with_draft_branch, "o", "r");
        assert_eq!(stack.entries.len(), 3);
        let ui = &stack.entries[2];
        assert_eq!(
            (ui.number, ui.head_ref.as_str(), ui.state.as_str()),
            (0, "ui", "none")
        );
    }

    #[test]
    fn builds_the_whole_stack_from_the_cli_when_github_gave_nothing() {
        let stack = apply_gh_stack(None, &view(), "o", "r");
        assert_eq!(heads(&stack), ["auth", "api"]);
        assert!(stack.entries[1].is_current);
    }

    // describe("loadWorkspaceStack")

    async fn load(gh: &dyn GitRunner, derived: Result<Option<PrStack>, String>) -> WorkspaceStack {
        load_workspace_stack(gh, async { derived }, Path::new("/w/api"), "o", "r").await
    }

    #[tokio::test]
    async fn reads_the_stack_out_of_the_worktree() {
        let body = view_json().to_string();
        let gh = FakeGitRunner::new(move |_| ok(&body));
        let result = load(&gh, Ok(None)).await;
        assert_eq!(gh.calls()[0], ["stack", "view", "--json"]);
        assert_eq!(result.gh_stack_error, None);
        assert_eq!(heads(result.stack.as_ref().unwrap()), ["auth", "api"]);
    }

    // No stack, no extension and no `gh` at all are all ordinary answers here,
    // and the reason is what tells the user which one they hit.
    #[tokio::test]
    async fn reports_why_gh_stack_could_not_answer_rather_than_failing() {
        let gh = FakeGitRunner::new(|_| GitRunResult {
            stdout: String::new(),
            stderr: "unknown command: stack".into(),
            exit_code: 1,
        });
        let result = load(&gh, Ok(None)).await;
        assert!(result.stack.is_none());
        assert_eq!(
            result.gh_stack_error.as_deref(),
            Some("unknown command: stack")
        );
    }

    #[tokio::test]
    async fn reports_unparseable_output_rather_than_throwing_at_the_route() {
        let gh = FakeGitRunner::new(|_| ok("not json"));
        let result = load(&gh, Ok(None)).await;
        assert_eq!(
            result.gh_stack_error.as_deref(),
            Some("could not parse gh stack view output")
        );
    }

    // describe("mergeStack")

    #[tokio::test]
    async fn merges_up_to_a_pull_request_without_prompting() {
        let gh = FakeGitRunner::new(|_| ok("merged 2 pull requests"));
        let result = merge_stack(&gh, Path::new("/w/api"), 2, Some(MergeMethod::Squash))
            .await
            .unwrap();
        assert_eq!(gh.calls()[0], ["stack", "merge", "2", "--yes", "--squash"]);
        assert_eq!(
            result,
            StackMergeResult {
                merged: true,
                output: "merged 2 pull requests".into()
            }
        );
    }

    #[tokio::test]
    async fn leaves_the_method_to_gh_when_the_caller_names_none() {
        let gh = FakeGitRunner::new(|_| ok(""));
        merge_stack(&gh, Path::new("/w/api"), 5, None)
            .await
            .unwrap();
        assert_eq!(gh.calls()[0], ["stack", "merge", "5", "--yes"]);
    }

    // The stack is all-or-nothing on GitHub's side, so the refusal reason is
    // the whole of what the user gets to act on.
    #[tokio::test]
    async fn returns_ghs_refusal_rather_than_throwing_it_away() {
        let gh = FakeGitRunner::new(|_| GitRunResult {
            stdout: String::new(),
            stderr: "#3 is a draft".into(),
            exit_code: 1,
        });
        let result = merge_stack(&gh, Path::new("/w/api"), 3, None)
            .await
            .unwrap();
        assert_eq!(
            result,
            StackMergeResult {
                merged: false,
                output: "#3 is a draft".into()
            }
        );
    }

    // describe("loadWorkspaceStack with a provider")

    // A layer nobody could fetch must not read as a clean PR awaiting review,
    // so the reason travels with the stack rather than being swallowed.
    #[tokio::test]
    async fn reports_an_unreachable_github_and_still_shows_the_clis_branches() {
        let body = view_json().to_string();
        let gh = FakeGitRunner::new(move |_| ok(&body));
        let result = load(&gh, Err("github graphql -> 502".into())).await;
        assert_eq!(
            result.pr_stack_error.as_deref(),
            Some("github graphql -> 502")
        );
        assert_eq!(result.gh_stack_error, None);
        let stack = result.stack.unwrap();
        assert_eq!(heads(&stack), ["auth", "api"]);
        assert!(!stack.entries.iter().all(|e| e.status_known));
    }

    /// A `gh` whose spawn fails, as when it isn't installed.
    struct MissingGh;

    impl GitRunner for MissingGh {
        fn run(&self, _args: Vec<String>, _opts: GitRunOptions) -> GitFuture<'_> {
            Box::pin(async { Err(GitError::Refused("spawn gh ENOENT".into())) })
        }
    }

    // `gh` missing entirely fails the spawn rather than exiting non-zero.
    #[tokio::test]
    async fn survives_gh_not_being_installed_at_all() {
        let result = load(&MissingGh, Ok(Some(derived()))).await;
        assert_eq!(result.gh_stack_error.as_deref(), Some("spawn gh ENOENT"));
        assert_eq!(numbers(result.stack.as_ref().unwrap()), [1, 2]);
    }

    // describe("mergePlan")

    fn stack_of(entries: Vec<StackEntry>) -> PrStack {
        PrStack {
            trunk: "main".into(),
            entries,
            stack_number: None,
            truncated: false,
        }
    }

    // The count the confirm button shows comes from here, so a stack whose
    // bottom has already landed must not promise to merge it again.
    #[test]
    fn lists_the_target_and_every_unmerged_layer_below_it() {
        let s = stack_of(vec![
            StackEntry {
                merged: true,
                ..entry(1, "auth")
            },
            entry(2, "api"),
            entry(3, "ui"),
        ]);
        assert_eq!(merge_plan(&s, 3), [2, 3]);
        assert_eq!(merge_plan(&s, 2), [2]);
    }

    #[test]
    fn skips_a_branch_that_has_no_pull_request_to_merge() {
        let s = stack_of(vec![entry(0, "wip"), entry(2, "api")]);
        assert_eq!(merge_plan(&s, 2), [2]);
        assert!(merge_plan(&s, 0).is_empty());
    }

    #[test]
    fn plans_nothing_for_a_pull_request_outside_the_stack() {
        assert!(merge_plan(&stack_of(vec![entry(1, "auth")]), 99).is_empty());
    }
}
