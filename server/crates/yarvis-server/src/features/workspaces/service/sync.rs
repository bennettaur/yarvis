//! Branch divergence for one repo, and the bulk "merge each branch's base
//! into it and push what merged cleanly".

use std::path::Path;

use serde::Serialize;
use serde_json::json;
use uuid::Uuid;
use yarvis_git::{
    FastForward, GitError, MergeOutcome, branch_sync, fast_forward_worktree, fetch_remote,
    merge_base_into_worktree, push_branch, remote_ref, tracks_lfs_files, worktree_status,
};

use super::remote::{assert_safe_branch_name, error_text};
use super::{
    WorkspaceDetail, WorkspaceError, WorkspaceRepoDetail, WorkspaceRepoStatus, WorkspaceResult,
    WorkspaceStatus, get_repo, get_workspace, get_workspace_repo, raise_integrity_alert,
};
use crate::AppState;
use crate::features::events::{EventType, NewEvent, emit_event};
use crate::features::issues::service::sanitize_issue_text;
use crate::features::workspaces::integrity::{
    IntegrityFinding, check_before_write, describe_findings,
};
use crate::features::workspaces::worktrees::checked_out_branch;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceRepoSync {
    /// Local commits not yet on the remote branch.
    pub ahead: u64,
    /// Remote-branch commits missing locally. 0 until pushed.
    pub behind: u64,
    /// Commits the base branch has moved on by since this branch.
    pub base_behind: u64,
    pub has_remote: bool,
    /// Set when the fetch before counting failed (offline, auth); the counts
    /// are then last-known rather than current.
    pub fetch_error: Option<String>,
    /// The branch the worktree has checked out, when git could say and it
    /// isn't a detached HEAD. It differs from the tracked branch when work
    /// moved onto a new branch, which the UI offers to track instead.
    pub checked_out_branch: Option<String>,
}

/// Push/pull divergence for a workspace repo's branch. Fetches first, under
/// the repo lock so it never races a worktree add or remove; a failed fetch is
/// reported alongside the last-known counts.
pub async fn workspace_repo_sync(
    state: &AppState,
    workspace_repo_id: Uuid,
) -> WorkspaceResult<WorkspaceRepoSync> {
    let db = state.db.pool()?;
    let wr = get_workspace_repo(db, workspace_repo_id).await?;
    let in_container: bool =
        sqlx::query_scalar("SELECT code_in_container FROM workspaces WHERE id = $1")
            .bind(wr.workspace_id)
            .fetch_one(db)
            .await?;
    if in_container {
        return Err(WorkspaceError::invalid(
            "this build's code lives in its container, not on this Mac",
        ));
    }
    let repo = get_repo(db, wr.repo_id)
        .await?
        .ok_or_else(|| WorkspaceError::invalid("repo not found"))?;
    let ws = &state.workspaces;
    let fetch_error = {
        let _lock = ws.repo_locks().lock(&wr.repo_id.to_string()).await;
        fetch_remote(ws.git(), Path::new(&repo.primary_clone_path))
            .await
            .err()
            .map(|e| e.to_string())
    };
    let sync = branch_sync(
        ws.git(),
        Path::new(&wr.worktree_path),
        &wr.branch,
        &wr.base_branch,
    )
    .await?;
    let checked_out_branch = checked_out_branch(
        ws.git(),
        Path::new(&repo.primary_clone_path),
        Path::new(&wr.worktree_path),
    )
    .await
    .unwrap_or_else(|e| {
        tracing::warn!("[workspaces] couldn't read the checked-out branch: {e}");
        None
    });
    Ok(WorkspaceRepoSync {
        ahead: sync.ahead,
        behind: sync.behind,
        base_behind: sync.base_behind,
        has_remote: sync.has_remote,
        fetch_error,
        checked_out_branch,
    })
}

/// How many conflicted paths a repo reports before the list is cut short. A
/// sync over every workspace otherwise pours a whole tree of paths into the
/// chat model's context; `conflict_count` still carries the true total.
const CONFLICT_LIST_CAP: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SyncMerge {
    UpToDate,
    Merged,
    Conflict,
    /// The merge was never attempted; `note` says why.
    Skipped,
}

/// What a sync did to one workspace repo's branch, and what it stopped short of.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoSyncOutcome {
    pub workspace_repo_id: Uuid,
    pub repo: String,
    pub branch: String,
    pub base_branch: String,
    /// Anything but `Skipped` means the merge ran and the worktree was
    /// changed, whatever happened after.
    pub merge: SyncMerge,
    /// Paths left with conflict markers, capped at `CONFLICT_LIST_CAP`.
    pub conflicts: Vec<String>,
    pub conflict_count: usize,
    pub pushed: bool,
    /// Why the merge was skipped, why the push didn't happen, or what git said
    /// when a step failed. `None` when there's nothing worth reporting.
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceSyncResult {
    pub workspace_id: Uuid,
    pub name: String,
    pub repos: Vec<RepoSyncOutcome>,
}

#[derive(Debug, Clone, Copy)]
pub struct SyncWorkspaceOptions {
    /// Push each branch that merged cleanly and has commits the remote lacks.
    /// Pushing is half of what "sync" means here.
    pub push: bool,
}

impl Default for SyncWorkspaceOptions {
    fn default() -> Self {
        Self { push: true }
    }
}

/// What a sync worked out about one repo, as against which repo it was.
struct Progress {
    merge: SyncMerge,
    conflicts: Vec<String>,
    conflict_count: usize,
    pushed: bool,
    note: Option<String>,
}

/// A repo the sync left exactly as it found it, and why.
fn skipped(note: String) -> Progress {
    Progress {
        merge: SyncMerge::Skipped,
        conflicts: Vec::new(),
        conflict_count: 0,
        pushed: false,
        note: Some(note),
    }
}

/// Merges each of a workspace's branches with its base and pushes what merged
/// cleanly: "pull main into all my open PRs", with every reason a repo was
/// left alone reported rather than thrown.
///
/// A repo is skipped when its worktree has uncommitted tracked changes, is
/// part-way through a merge, rebase or cherry-pick, or has something other
/// than its own branch checked out: merging over those would entangle
/// uncommitted work, or land the merge where the push wouldn't publish it. A
/// repo that uses Git LFS is skipped too. A conflicted merge is left in the
/// worktree for the agent session to resolve, and that repo isn't pushed.
pub async fn sync_workspace_with_base(
    state: &AppState,
    workspace_id: Uuid,
    opts: SyncWorkspaceOptions,
) -> WorkspaceResult<WorkspaceSyncResult> {
    let db = state.db.pool()?;
    let detail = get_workspace(db, workspace_id)
        .await?
        .ok_or_else(|| WorkspaceError::not_found("workspace not found"))?;
    // An archiving or half-provisioned workspace has worktrees that may
    // already be gone.
    if detail.status != WorkspaceStatus::Active {
        return Err(WorkspaceError::invalid(format!(
            "workspace is not active (status: {})",
            detail.status.as_str()
        )));
    }
    if detail.workspace.code_in_container {
        return Err(WorkspaceError::invalid(
            "this build's code lives in its container, not on this Mac",
        ));
    }

    let mut outcomes = Vec::with_capacity(detail.repos.len());
    // Sequential: repos often share a primary clone lock, and a bulk run's
    // report is easier to trust when each step happened in a known order.
    for wr in &detail.repos {
        let progress = if wr.status != WorkspaceRepoStatus::Ready {
            skipped(format!(
                "worktree is not ready (status: {})",
                wr.status.as_str()
            ))
        } else {
            match sync_one_repo(state, wr, opts.push).await {
                Ok(progress) => progress,
                Err(SyncStop::Tampered(findings)) => {
                    raise_integrity_alert(state, &detail, &findings).await;
                    skipped(format!(
                        "the clone's git data has been changed in a way that could run code or alter what is pushed, so nothing was merged or pushed: {}",
                        describe_findings(&findings)
                    ))
                }
                // Nothing here reaches past the merge: `sync_one_repo` reports
                // its own push failure, so this happened before the worktree
                // was touched.
                Err(SyncStop::Failed(message)) => {
                    skipped(sanitize_issue_text(&error_text(&message)))
                }
            }
        };
        outcomes.push(RepoSyncOutcome {
            workspace_repo_id: wr.id,
            repo: wr.repo.name.clone(),
            branch: wr.branch.clone(),
            base_branch: wr.base_branch.clone(),
            merge: progress.merge,
            conflicts: progress.conflicts,
            conflict_count: progress.conflict_count,
            pushed: progress.pushed,
            note: progress.note,
        });
    }

    let count = |f: &dyn Fn(&RepoSyncOutcome) -> bool| outcomes.iter().filter(|o| f(o)).count();
    emit_event(
        db,
        NewEvent {
            source: Some("workspaces"),
            payload: Some(json!({
                "workspaceId": detail.id,
                "name": detail.name,
                "merged": count(&|o| o.merge == SyncMerge::Merged),
                "conflicted": count(&|o| o.merge == SyncMerge::Conflict),
                "skipped": count(&|o| o.merge == SyncMerge::Skipped),
                "pushed": count(&|o| o.pushed),
            })),
            ..NewEvent::new(EventType::WorkspaceSynced)
        },
    )
    .await;

    Ok(WorkspaceSyncResult {
        workspace_id: detail.id,
        name: detail.name.clone(),
        repos: outcomes,
    })
}

enum SyncStop {
    Tampered(Vec<IntegrityFinding>),
    Failed(String),
}

impl<E: std::fmt::Display> From<E> for SyncStop {
    fn from(e: E) -> Self {
        Self::Failed(e.to_string())
    }
}

/// Fetches, then refuses a clone that fails the integrity check: the step
/// before anything that writes to a worktree or the remote.
async fn fetch_and_check(state: &AppState, wr: &WorkspaceRepoDetail) -> Result<(), SyncStop> {
    let ws = &state.workspaces;
    let git = ws.git();
    let clone = Path::new(&wr.repo.primary_clone_path);
    {
        let _lock = ws.repo_locks().lock(&wr.repo_id.to_string()).await;
        fetch_remote(git, clone).await?;
    }
    let findings = check_before_write(git, clone, Path::new(&wr.worktree_path)).await;
    if !findings.is_empty() {
        return Err(SyncStop::Tampered(findings));
    }
    Ok(())
}

/// [`fetch_and_check`], then why the worktree can't take a merge, if it can't:
/// uncommitted tracked changes, a merge, rebase or cherry-pick part-way
/// through, or something other than its own branch checked out.
async fn check_ready_to_merge(
    state: &AppState,
    wr: &WorkspaceRepoDetail,
) -> Result<Option<String>, SyncStop> {
    fetch_and_check(state, wr).await?;
    let status = worktree_status(state.workspaces.git(), Path::new(&wr.worktree_path)).await?;
    if let Some(op) = status.in_progress {
        return Ok(Some(format!(
            "a {op} is already in progress in this worktree"
        )));
    }
    if !status.dirty_files.is_empty() {
        return Ok(Some(format!(
            "uncommitted changes in {} file(s); commit or stash them first",
            status.dirty_files.len()
        )));
    }
    // Merging into a detached HEAD, or a branch other than the one the push
    // names, would strand the merge commit and report a push of none of it.
    if status.branch.as_deref() != Some(wr.branch.as_str()) {
        return Ok(Some(format!(
            "worktree is on {} rather than {}",
            status.branch.as_deref().unwrap_or("a detached HEAD"),
            wr.branch
        )));
    }
    Ok(None)
}

/// Fetch, refuse a worktree whose clone fails the integrity check or that isn't
/// on its own branch with a clean tree, merge, then push what the remote is
/// missing. Nothing past the merge returns an error: once the worktree has
/// changed, a failure must not read as a merge that never ran.
async fn sync_one_repo(
    state: &AppState,
    wr: &WorkspaceRepoDetail,
    push: bool,
) -> Result<Progress, SyncStop> {
    let git = state.workspaces.git();
    let worktree = Path::new(&wr.worktree_path);
    if let Some(reason) = check_ready_to_merge(state, wr).await? {
        return Ok(skipped(reason));
    }
    // The merge and push run with hooks off, which is what LFS needs to
    // upload, and the merge with its filter off too.
    let base = remote_ref(&wr.base_branch);
    if tracks_lfs_files(git, worktree, &["HEAD", &base]).await? {
        return Ok(skipped(LFS_REFUSAL.into()));
    }
    // Before the merge, so a name git could misread stops the sequence while
    // the worktree is untouched.
    if push {
        assert_safe_branch_name(&wr.branch).map_err(SyncStop::Failed)?;
    }

    let merge = match merge_base_into_worktree(git, worktree, &wr.base_branch).await? {
        MergeOutcome::Conflict { files } => {
            return Ok(Progress {
                merge: SyncMerge::Conflict,
                conflict_count: files.len(),
                conflicts: files.into_iter().take(CONFLICT_LIST_CAP).collect(),
                pushed: false,
                note: Some(
                    "merge left conflicts in the worktree; resolve them before pushing".into(),
                ),
            });
        }
        MergeOutcome::UpToDate => SyncMerge::UpToDate,
        MergeOutcome::Merged => SyncMerge::Merged,
    };
    let merged = |pushed: bool, note: Option<String>| Progress {
        merge,
        conflicts: Vec::new(),
        conflict_count: 0,
        pushed,
        note,
    };
    if !push {
        return Ok(merged(false, None));
    }

    // Push only what the remote is missing, so a bulk run doesn't make a dozen
    // no-op network calls.
    let pushed = async {
        let sync = branch_sync(git, worktree, &wr.branch, &wr.base_branch).await?;
        if sync.ahead == 0 {
            return Ok(false);
        }
        push_branch(git, worktree, &wr.branch).await.map(|_| true)
    }
    .await;
    Ok(match pushed {
        Ok(true) => merged(true, None),
        Ok(false) => merged(false, Some("nothing to push".into())),
        Err(e) => merged(
            false,
            Some(format!(
                "merged, but the push failed: {}",
                sanitize_issue_text(&error_text(&e.to_string()))
            )),
        ),
    })
}

/// What a pull, base merge or push from the workspace page did, and how the
/// branch stands after it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoActionResult {
    /// One line for the user on what happened.
    pub message: String,
    /// Paths a base merge left with conflict markers, capped at
    /// `CONFLICT_LIST_CAP`.
    pub conflicts: Vec<String>,
    pub conflict_count: usize,
    /// The counts after the action, so the page needn't fetch again.
    pub sync: WorkspaceRepoSync,
}

impl RepoActionResult {
    fn done(message: String, sync: WorkspaceRepoSync) -> Self {
        Self {
            message,
            conflicts: Vec::new(),
            conflict_count: 0,
            sync,
        }
    }
}

/// Why Yarvis won't pull, merge or push for a repo that uses Git LFS: it runs
/// git with the repo's hooks off, and LFS uploads from a hook and downloads
/// through a filter that can reach any host a branch names.
const LFS_REFUSAL: &str = "this repo stores files in Git LFS, which needs the repo's git hooks, and Yarvis runs git without them; pull, merge and push it from a terminal instead";

/// The workspace and repo a button on the workspace page acts on. The repo has
/// to belong to that workspace and be ready, and the workspace to be active,
/// for the same reasons the bulk sync skips the rest.
async fn repo_for_action(
    state: &AppState,
    workspace_id: Uuid,
    workspace_repo_id: Uuid,
) -> WorkspaceResult<(WorkspaceDetail, WorkspaceRepoDetail)> {
    let db = state.db.pool()?;
    let detail = get_workspace(db, workspace_id)
        .await?
        .ok_or_else(|| WorkspaceError::not_found("workspace not found"))?;
    if detail.status != WorkspaceStatus::Active {
        return Err(WorkspaceError::invalid(format!(
            "workspace is not active (status: {})",
            detail.status.as_str()
        )));
    }
    let wr = detail
        .repos
        .iter()
        .find(|r| r.id == workspace_repo_id)
        .cloned()
        .ok_or_else(|| WorkspaceError::not_found("workspace repo not found"))?;
    if wr.status != WorkspaceRepoStatus::Ready {
        return Err(WorkspaceError::invalid(format!(
            "worktree is not ready (status: {})",
            wr.status.as_str()
        )));
    }
    Ok((detail, wr))
}

/// The error a route sends for a check that stopped an action, raising the
/// integrity alert the way the bulk sync does.
async fn refusal(state: &AppState, detail: &WorkspaceDetail, stop: SyncStop) -> WorkspaceError {
    match stop {
        SyncStop::Tampered(findings) => {
            raise_integrity_alert(state, detail, &findings).await;
            WorkspaceError::invalid(format!(
                "the clone's git data has been changed in a way that could run code or alter what is pushed, so Yarvis won't pull, merge or push it: {}",
                describe_findings(&findings)
            ))
        }
        SyncStop::Failed(message) => git_refusal(&message),
    }
}

/// [`check_ready_to_merge`] as an error a route can send.
async fn require_ready_to_merge(
    state: &AppState,
    detail: &WorkspaceDetail,
    wr: &WorkspaceRepoDetail,
) -> WorkspaceResult<()> {
    match check_ready_to_merge(state, wr).await {
        Ok(None) => Ok(()),
        Ok(Some(reason)) => Err(WorkspaceError::invalid(reason)),
        Err(stop) => Err(refusal(state, detail, stop).await),
    }
}

/// Git's own message as the user sees it, credentials and hidden characters
/// removed.
fn git_refusal(message: &str) -> WorkspaceError {
    WorkspaceError::invalid(sanitize_issue_text(&error_text(message)))
}

fn git_failure(e: GitError) -> WorkspaceError {
    git_refusal(&e.to_string())
}

/// Refuses with [`LFS_REFUSAL`] when any of `revisions` routes files through
/// LFS. Each action names what it would bring in or publish as well as what
/// is checked out: a pull or merge also checks the incoming ref.
async fn refuse_lfs(
    state: &AppState,
    wr: &WorkspaceRepoDetail,
    revisions: &[&str],
) -> WorkspaceResult<()> {
    let worktree = Path::new(&wr.worktree_path);
    if tracks_lfs_files(state.workspaces.git(), worktree, revisions)
        .await
        .map_err(git_failure)?
    {
        return Err(WorkspaceError::invalid(LFS_REFUSAL));
    }
    Ok(())
}

/// The branch's counts from the refs the action's own fetch left, without
/// fetching again.
async fn current_sync(
    state: &AppState,
    wr: &WorkspaceRepoDetail,
) -> WorkspaceResult<WorkspaceRepoSync> {
    let sync = branch_sync(
        state.workspaces.git(),
        Path::new(&wr.worktree_path),
        &wr.branch,
        &wr.base_branch,
    )
    .await
    .map_err(git_failure)?;
    // Same read as the poll's, so a repo showing a branch drift keeps showing
    // it after a button's result replaces the poll's counts.
    let db = state.db.pool()?;
    let repo = get_repo(db, wr.repo_id)
        .await?
        .ok_or_else(|| WorkspaceError::invalid("repo not found"))?;
    let checked_out_branch = checked_out_branch(
        state.workspaces.git(),
        Path::new(&repo.primary_clone_path),
        Path::new(&wr.worktree_path),
    )
    .await
    .unwrap_or_else(|e| {
        tracing::warn!("[workspaces] couldn't read the checked-out branch: {e}");
        None
    });
    Ok(WorkspaceRepoSync {
        ahead: sync.ahead,
        behind: sync.behind,
        base_behind: sync.base_behind,
        has_remote: sync.has_remote,
        fetch_error: None,
        checked_out_branch,
    })
}

fn plural(n: impl Into<u64>, noun: &str) -> String {
    let n = n.into();
    format!("{n} {noun}{}", if n == 1 { "" } else { "s" })
}

/// Brings a workspace repo's branch up to `origin/<branch>`, fast-forward
/// only. A branch that has commits of its own as well is refused with how far
/// each side has moved, since joining them is a merge or rebase for the user
/// or the agent to choose. Refused under the same conditions a base merge is.
pub async fn pull_workspace_repo(
    state: &AppState,
    workspace_id: Uuid,
    workspace_repo_id: Uuid,
) -> WorkspaceResult<RepoActionResult> {
    let (detail, wr) = repo_for_action(state, workspace_id, workspace_repo_id).await?;
    require_ready_to_merge(state, &detail, &wr).await?;
    let before = current_sync(state, &wr).await?;
    if !before.has_remote {
        return Err(WorkspaceError::invalid(format!(
            "{} hasn't been pushed yet, so there's nothing to pull",
            wr.branch
        )));
    }
    let remote = remote_ref(&wr.branch);
    refuse_lfs(state, &wr, &["HEAD", &remote]).await?;

    let git = state.workspaces.git();
    let worktree = Path::new(&wr.worktree_path);
    let message = match fast_forward_worktree(git, worktree, &wr.branch)
        .await
        .map_err(git_failure)?
    {
        FastForward::UpToDate => format!("Already up to date with origin/{}", wr.branch),
        FastForward::FastForwarded => format!(
            "Pulled {} from origin/{}",
            plural(before.behind, "commit"),
            wr.branch
        ),
        FastForward::Diverged => {
            return Err(WorkspaceError::invalid(format!(
                "{branch} and origin/{branch} have each moved on ({} here, {} on the remote), so it can't be fast-forwarded; merge or rebase it in the worktree, or ask the agent to",
                plural(before.ahead, "commit"),
                plural(before.behind, "commit"),
                branch = wr.branch,
            )));
        }
    };
    Ok(RepoActionResult::done(
        message,
        current_sync(state, &wr).await?,
    ))
}

/// Merges `origin/<base>` into one workspace repo's branch, without pushing:
/// the bulk sync for a single repo, from a button. A conflicted merge is left
/// in the worktree, as the bulk sync leaves it, and reported in the result
/// rather than as an error, since the worktree has changed.
pub async fn merge_base_into_workspace_repo(
    state: &AppState,
    workspace_id: Uuid,
    workspace_repo_id: Uuid,
) -> WorkspaceResult<RepoActionResult> {
    let (detail, wr) = repo_for_action(state, workspace_id, workspace_repo_id).await?;
    require_ready_to_merge(state, &detail, &wr).await?;
    let base = remote_ref(&wr.base_branch);
    refuse_lfs(state, &wr, &["HEAD", &base]).await?;

    let git = state.workspaces.git();
    let worktree = Path::new(&wr.worktree_path);
    let outcome = merge_base_into_worktree(git, worktree, &wr.base_branch)
        .await
        .map_err(git_failure)?;
    let sync = current_sync(state, &wr).await?;
    Ok(match outcome {
        MergeOutcome::UpToDate => RepoActionResult::done(
            format!("Already up to date with origin/{}", wr.base_branch),
            sync,
        ),
        MergeOutcome::Merged => RepoActionResult::done(
            format!("Merged origin/{} into {}", wr.base_branch, wr.branch),
            sync,
        ),
        MergeOutcome::Conflict { files } => RepoActionResult {
            message: format!(
                "Merging origin/{} left conflicts in {}; resolve them in the worktree, or ask the agent to",
                wr.base_branch,
                plural(files.len() as u64, "file")
            ),
            conflict_count: files.len(),
            conflicts: files.into_iter().take(CONFLICT_LIST_CAP).collect(),
            sync,
        },
    })
}

/// Pushes one workspace repo's branch to origin, setting it as upstream.
/// Uncommitted changes don't change what that publishes, so unlike a pull or
/// merge they don't stop it. A different checkout does stop it, since the
/// counts the push is judged by are taken from `HEAD`. A rejected push comes
/// back with git's reason, for the user or the agent to sort out.
pub async fn push_workspace_repo(
    state: &AppState,
    workspace_id: Uuid,
    workspace_repo_id: Uuid,
) -> WorkspaceResult<RepoActionResult> {
    let (detail, wr) = repo_for_action(state, workspace_id, workspace_repo_id).await?;
    assert_safe_branch_name(&wr.branch).map_err(WorkspaceError::invalid)?;
    if let Err(stop) = fetch_and_check(state, &wr).await {
        return Err(refusal(state, &detail, stop).await);
    }
    let git = state.workspaces.git();
    let worktree = Path::new(&wr.worktree_path);
    let status = worktree_status(git, worktree).await.map_err(git_failure)?;
    if status.branch.as_deref() != Some(wr.branch.as_str()) {
        return Err(WorkspaceError::invalid(format!(
            "worktree is on {} rather than {}",
            status.branch.as_deref().unwrap_or("a detached HEAD"),
            wr.branch
        )));
    }
    refuse_lfs(state, &wr, &["HEAD"]).await?;

    let before = current_sync(state, &wr).await?;
    if before.ahead == 0 {
        return Ok(RepoActionResult::done("Nothing to push".into(), before));
    }
    push_branch(git, worktree, &wr.branch)
        .await
        .map_err(git_failure)?;
    Ok(RepoActionResult::done(
        format!(
            "Pushed {} to origin/{}",
            plural(before.ahead, "commit"),
            wr.branch
        ),
        current_sync(state, &wr).await?,
    ))
}
