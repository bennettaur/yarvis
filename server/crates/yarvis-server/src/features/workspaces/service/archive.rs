//! Archiving: tearing down a workspace's worktrees, landed branches and
//! folder, plus the integrity and symlink alerts the teardown and the git
//! runner raise.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::FutureExt;
use futures_util::future::{BoxFuture, Shared};
use serde::Serialize;
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_git::{
    RemoveWorktree, canonical_path, delete_branch, has_uncommitted_changes, landed_tip,
    remove_worktree, set_symlink_handler, unpushed_commit_count,
};

use super::session_side::{issue_closer_for, stop_claude_session};
use super::{
    WorkspaceDetail, WorkspaceError, WorkspaceRepoDetail, WorkspaceRepoStatus, WorkspaceResult,
    WorkspaceStatus, get_workspace,
};
use crate::AppState;
use crate::features::attention::service::{
    AttentionCategory, AttentionKind, AttentionScope, AttentionSource, AttentionStatus,
    NewAttention, clear_attention_scope, create_attention,
};
use crate::features::events::{EventType, NewEvent, emit_event};
use crate::features::factory::shaping;
use crate::features::issues::service::{
    IssueLink, IssueLocalStatus, mark_links_done, sanitize_issue_text,
};
use crate::features::workspaces::agent_sessions::{
    ARCHIVED_END_REASON, end_workspace_agent_sessions,
};
use crate::features::workspaces::env_file::remove_env_file_for_archive;
use crate::features::workspaces::integrity::{
    IntegrityFinding, check_repo_integrity, describe_findings,
};
use crate::features::workspaces::prs::is_on_branch;
use crate::features::workspaces::review_comments::delete_workspace_review_comments;
use crate::features::workspaces::workspace_folder::remove_workspace_folder;
use crate::features::workspaces::worktrees::extra_worktrees;

#[derive(Debug, Clone, Default)]
pub struct ArchiveWorkspaceInput {
    pub summary: Option<String>,
    pub merged_pr_url: Option<String>,
    /// Discard uncommitted work in the worktrees.
    pub force: bool,
    /// This workspace's linked issues to close on their tracker once it is
    /// fully archived. Ids of issues linked elsewhere are ignored.
    pub close_issue_ids: Vec<Uuid>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ArchiveRepoError {
    pub repo: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveResult {
    pub status: WorkspaceStatus,
    pub errors: Vec<ArchiveRepoError>,
    /// Linked tasks completed (only when fully archived).
    pub completed_tasks: usize,
    /// Linked issues closed on their tracker, as `issue_label` names them.
    pub closed_issues: Vec<String>,
    /// Picked linked issues their tracker refused to close, left open.
    pub issue_close_errors: Vec<IssueCloseError>,
}

#[derive(Debug, Clone, Serialize)]
pub struct IssueCloseError {
    /// The issue, as `issue_label` names it.
    pub issue: String,
    /// The tracker's reason, sanitized and capped: it is shown to the user and
    /// the chat model.
    pub message: String,
}

/// What a closer needs to name an issue on its tracker.
#[derive(Debug, Clone)]
pub struct IssueToClose {
    pub provider: String,
    pub source_key: String,
    pub external_id: String,
}

/// Closes a linked issue on its tracker, failing with a reason the user can
/// act on. Injectable so archiving is testable without a tracker.
pub type IssueCloser =
    Arc<dyn Fn(IssueToClose) -> BoxFuture<'static, Result<(), String>> + Send + Sync>;

/// A teardown in flight, which a second request joins.
pub type ArchiveHandle = Shared<BoxFuture<'static, Result<ArchiveResult, String>>>;

/// How an issue is named to the user, matching the archive dialog:
/// `owner/repo#12` on GitHub, `PROJ-45` on JIRA, `#678` on Azure Boards.
pub fn issue_label(provider: &str, source_key: &str, external_id: &str) -> String {
    match provider {
        "github" => format!("{source_key}#{external_id}"),
        "azure" => format!("#{external_id}"),
        _ => external_id.to_string(),
    }
}

fn link_label(link: &IssueLink) -> String {
    issue_label(&link.provider, &link.source_key, &link.external_id)
}

/// Tracker error bodies can be long; the reason fits well inside this.
const ISSUE_CLOSE_ERROR_CAP: usize = 300;
/// Keeps a long git error from filling the attention row.
const ARCHIVE_ERROR_BODY_CAP: usize = 500;
/// Long enough to name what was found, short enough for the bell.
const INTEGRITY_BODY_CAP: usize = 1000;
/// How often one clone's refusals may re-raise the alert, so a polled status
/// doesn't hammer it.
const SYMLINK_ALERT_INTERVAL: Duration = Duration::from_secs(60);

/// The first `max` characters.
fn cap(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// The URL of a PR raised from this workspace, so archival can record it even
/// when the PR hasn't merged yet. Prefers a merged PR (the landed change), else
/// a still-open one; a closed PR is an abandoned change.
fn linked_pr_url(detail: &WorkspaceDetail) -> Option<String> {
    // A PR from the workspace's own branch is its work; one linked from
    // another branch counts only when the repo has none of its own.
    let with_pr: Vec<_> = detail
        .repos
        .iter()
        .flat_map(|r| {
            let mut prs: Vec<_> = r
                .prs
                .iter()
                .filter(|p| p.pr_url.is_some() && p.pr_state.as_deref() != Some("closed"))
                .collect();
            prs.sort_by_key(|p| !is_on_branch(*p, &r.branch));
            prs
        })
        .collect();
    with_pr
        .iter()
        .find(|p| p.pr_state.as_deref() == Some("merged"))
        .or(with_pr.first())
        .and_then(|p| p.pr_url.clone())
}

/// Flags a workspace whose clone shows signs of tampering (see `integrity`).
/// One item per workspace: a second finding updates it rather than stacking.
/// Best-effort.
pub async fn raise_integrity_alert(
    state: &AppState,
    workspace: &WorkspaceDetail,
    findings: &[IntegrityFinding],
) {
    raise_integrity_alert_for(state, workspace.id, &workspace.name, findings).await;
}

async fn raise_integrity_alert_for(
    state: &AppState,
    id: Uuid,
    name: &str,
    findings: &[IntegrityFinding],
) {
    let described = describe_findings(findings);
    tracing::error!("[workspaces] git integrity check failed for workspace {id}: {described}");
    let Ok(db) = state.db.pool() else { return };
    let mut item = NewAttention::new(
        AttentionSource::System,
        AttentionKind::Error,
        AttentionCategory::Build,
        name,
    );
    item.session_key = Some(format!("workspace-integrity:{id}"));
    item.workspace_id = Some(id);
    item.body = Some(cap(
        &format!(
            "Yarvis won't push or merge for this workspace until you look at its git data — {described}"
        ),
        INTEGRITY_BODY_CAP,
    ));
    item.nav_target = Some(json!({"type": "workspace", "workspaceId": id}));
    item.payload = Some(json!({"integrityFindings": findings}));
    if let Err(e) = create_attention(db, item).await {
        tracing::error!("[workspaces] failed to raise integrity attention: {e}");
    }
}

/// Flags every workspace on a clone whose git data the runner refused for a
/// symlink. The refusal happens in the runner whether or not this is
/// registered; this only tells the user.
pub fn register_symlink_alerts(state: &AppState) {
    let last_alert: Arc<Mutex<HashMap<PathBuf, Instant>>> = Arc::default();
    let state = state.clone();
    let handle = tokio::runtime::Handle::try_current().ok();
    set_symlink_handler(Some(Arc::new(move |git_dir: &Path, findings| {
        {
            let mut last = last_alert.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            if last
                .get(git_dir)
                .is_some_and(|at| now.duration_since(*at) < SYMLINK_ALERT_INTERVAL)
            {
                return;
            }
            last.insert(git_dir.to_path_buf(), now);
        }
        let Some(handle) = handle.clone() else { return };
        let state = state.clone();
        let clone_path = git_dir.parent().map(Path::to_path_buf).unwrap_or_default();
        let findings: Vec<IntegrityFinding> = findings
            .iter()
            .map(|f| IntegrityFinding {
                problem: f.problem.clone(),
                location: f.path.display().to_string(),
            })
            .collect();
        handle.spawn(async move {
            if let Err(e) = flag_workspaces_on_clone(&state, &clone_path, &findings).await {
                tracing::error!("[workspaces] flagging a symlink in git data failed: {e}");
            }
        });
    })));
}

async fn flag_workspaces_on_clone(
    state: &AppState,
    clone_path: &Path,
    findings: &[IntegrityFinding],
) -> Result<(), WorkspaceError> {
    let db = state.db.pool()?;
    let rows: Vec<(Uuid, String, String)> = sqlx::query_as(
        "SELECT w.id, w.name, r.primary_clone_path
         FROM workspace_repos wr
         JOIN workspaces w ON w.id = wr.workspace_id
         JOIN repos r ON r.id = wr.repo_id",
    )
    .fetch_all(db)
    .await?;
    let mut seen = HashSet::new();
    for (id, name, path) in rows {
        if seen.contains(&id) || canonical_path(Path::new(&path)) != clone_path {
            continue;
        }
        seen.insert(id);
        raise_integrity_alert_for(state, id, &name, findings).await;
    }
    Ok(())
}

/// Runs the integrity check on each repo that has a worktree on disk and flags
/// the workspace when anything turns up. For the checkpoints that only report
/// (provision, a session ending, archive): a check that fails to run finds
/// nothing here, while the check right before a push or merge fails closed.
/// A workspace that no longer exists finds nothing.
pub async fn check_workspace_integrity(
    state: &AppState,
    workspace_id: Uuid,
) -> WorkspaceResult<Vec<IntegrityFinding>> {
    let Some(detail) = get_workspace(state.db.pool()?, workspace_id).await? else {
        return Ok(Vec::new());
    };
    Ok(check_detail_integrity(state, &detail).await)
}

/// [`check_workspace_integrity`], for a caller that already read the workspace.
pub async fn check_detail_integrity(
    state: &AppState,
    detail: &WorkspaceDetail,
) -> Vec<IntegrityFinding> {
    let mut findings = Vec::new();
    for wr in &detail.repos {
        let worktree = PathBuf::from(&wr.worktree_path);
        if !worktree.exists() {
            continue;
        }
        let checked = check_repo_integrity(
            state.workspaces.git(),
            Path::new(&wr.repo.primary_clone_path),
            &worktree,
            false,
        )
        .await;
        findings.extend(checked.unwrap_or_default());
    }
    if !findings.is_empty() {
        raise_integrity_alert(state, detail, &findings).await;
    }
    findings
}

/// Raises a failed archive on the attention stream. The teardown runs in the
/// background, so there may be nothing on screen to show the error. No
/// session key on purpose: such an item clears itself once the user opens the
/// workspace, which is where the retry lives. Best-effort.
async fn raise_archive_failure(
    state: &AppState,
    detail: &WorkspaceDetail,
    errors: &[ArchiveRepoError],
) {
    let summary = if errors.is_empty() {
        "the worktrees could not be removed".to_string()
    } else {
        errors
            .iter()
            .map(|e| format!("{}: {}", e.repo, e.message))
            .collect::<Vec<_>>()
            .join("; ")
    };
    raise_workspace_error(
        state,
        detail,
        format!("Archive stopped — {summary}"),
        json!({"archiveErrors": errors}),
    )
    .await;
}

async fn raise_workspace_error(
    state: &AppState,
    detail: &WorkspaceDetail,
    body: String,
    payload: serde_json::Value,
) {
    let Ok(db) = state.db.pool() else { return };
    let mut item = NewAttention::new(
        AttentionSource::System,
        AttentionKind::Error,
        AttentionCategory::Build,
        detail.name.clone(),
    );
    item.workspace_id = Some(detail.id);
    item.body = Some(cap(&body, ARCHIVE_ERROR_BODY_CAP));
    item.nav_target = Some(json!({"type": "workspace", "workspaceId": detail.id}));
    item.payload = Some(payload);
    if let Err(e) = create_attention(db, item).await {
        tracing::error!("[workspaces] failed to raise archive attention: {e}");
    }
}

/// Marks the workspace `archiving` and records the summary and PR URL up
/// front, so a caller that doesn't wait for the teardown still sees the new
/// state. Returns the detail read before the flip, which the teardown works from.
async fn begin_archive(
    db: &PgPool,
    id: Uuid,
    input: &ArchiveWorkspaceInput,
) -> WorkspaceResult<WorkspaceDetail> {
    let detail = get_workspace(db, id)
        .await?
        .ok_or_else(|| WorkspaceError::not_found("workspace not found"))?;
    // The error is cleared so `archiving` with no error means "teardown still
    // running": a retry after a dirty-worktree refusal must not read as failed.
    sqlx::query(
        "UPDATE workspaces
         SET status = 'archiving', summary = $2, merged_pr_url = $3, error = NULL, updated_at = now()
         WHERE id = $1",
    )
    .bind(id)
    .bind(input.summary.clone().or(detail.summary.clone()))
    .bind(merged_pr_url(&detail, input))
    .execute(db)
    .await?;
    Ok(detail)
}

fn merged_pr_url(detail: &WorkspaceDetail, input: &ArchiveWorkspaceInput) -> Option<String> {
    input
        .merged_pr_url
        .clone()
        .or(detail.merged_pr_url.clone())
        .or_else(|| linked_pr_url(detail))
}

fn track_archive(
    state: &AppState,
    detail: WorkspaceDetail,
    input: ArchiveWorkspaceInput,
) -> ArchiveHandle {
    let id = detail.id;
    let task_state = state.clone();
    let handle: ArchiveHandle = async move {
        let result = tokio::spawn({
            let state = task_state.clone();
            async move { remove_worktrees_and_finish(&state, &detail, &input).await }
        })
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r.map_err(|e| e.to_string()));
        task_state.workspaces.archivals().remove(&id);
        result
    }
    .boxed()
    .shared();
    state.workspaces.archivals().insert(id, handle.clone());
    // Driven on its own task so the teardown runs whether or not anyone waits.
    tokio::spawn(handle.clone());
    handle
}

/// Starts a workspace's teardown, or joins the one running. Returns the
/// workspace as it was before only when this call started it.
///
/// One that already saved why it was refused is waited out first, so a retry
/// made on seeing that error starts instead of joining the refused attempt.
async fn start_or_join_archive(
    state: &AppState,
    id: Uuid,
    input: ArchiveWorkspaceInput,
) -> WorkspaceResult<(ArchiveHandle, Option<WorkspaceDetail>)> {
    let db = state.db.pool()?;
    let _starting = state
        .workspaces
        .archive_starts()
        .lock(&id.to_string())
        .await;
    let running = state.workspaces.archivals().get(&id).cloned();
    if let Some(running) = running {
        let refused: Option<bool> =
            sqlx::query_scalar("SELECT error IS NOT NULL FROM workspaces WHERE id = $1")
                .bind(id)
                .fetch_optional(db)
                .await?;
        if refused != Some(true) {
            return Ok((running, None));
        }
        let _ = running.await;
    }
    let detail = begin_archive(db, id, &input).await?;
    let handle = track_archive(state, detail.clone(), input);
    Ok((handle, Some(detail)))
}

/// Tears down a workspace's worktrees, its landed branches and its folder, and
/// marks it archived. Idempotent and safe to retry after a partial failure: a
/// repo whose worktree won't remove (uncommitted changes without `force`)
/// keeps the workspace in `archiving` with the error recorded.
pub async fn archive_workspace(
    state: &AppState,
    id: Uuid,
    input: ArchiveWorkspaceInput,
) -> WorkspaceResult<ArchiveResult> {
    let (handle, _) = start_or_join_archive(state, id, input).await?;
    handle.await.map_err(WorkspaceError::Invalid)
}

/// Starts the teardown and returns as soon as the workspace reads `archiving`,
/// so the caller isn't held for the length of a worktree removal. The outcome
/// lands on the workspace row, which callers poll.
pub async fn start_archive_workspace(
    state: &AppState,
    id: Uuid,
    input: ArchiveWorkspaceInput,
) -> WorkspaceResult<ArchiveResult> {
    if let (handle, Some(detail)) = start_or_join_archive(state, id, input).await? {
        let state = state.clone();
        tokio::spawn(async move {
            if let Err(message) = handle.await {
                tracing::error!("[workspaces] background archive failed: {message}");
                if let Ok(db) = state.db.pool() {
                    let _ = sqlx::query(
                        "UPDATE workspaces SET error = $2, updated_at = now() WHERE id = $1",
                    )
                    .bind(id)
                    .bind(&message)
                    .execute(db)
                    .await;
                }
                // Nothing waits on this, so the flag is the only way an
                // unexpected failure reaches the user.
                raise_archive_failure(
                    &state,
                    &detail,
                    &[ArchiveRepoError {
                        repo: "workspace".into(),
                        message,
                    }],
                )
                .await;
            }
        });
    }
    Ok(ArchiveResult {
        status: WorkspaceStatus::Archiving,
        errors: Vec::new(),
        completed_tasks: 0,
        closed_issues: Vec::new(),
        issue_close_errors: Vec::new(),
    })
}

/// The commit at which to delete a repo's local branch once its worktree is
/// gone, so archived workspaces don't pile up branches in the shared clone, or
/// `None` to keep it. Only a landed branch goes, and a git failure keeps it.
///
/// Fails instead when a landed branch has commits neither a remote nor its
/// merged PR has (work added after the merge) and `force` isn't set, so the
/// user hears about them while the worktree is still there to push from.
async fn branch_tip_to_delete(
    state: &AppState,
    wr: &WorkspaceRepoDetail,
    force: bool,
) -> Result<Option<String>, String> {
    let git = state.workspaces.git();
    let clone = Path::new(&wr.repo.primary_clone_path);
    // Only a PR that merged from this branch says anything about it.
    let merged = wr
        .prs
        .iter()
        .find(|pr| pr.pr_state.as_deref() == Some("merged") && is_on_branch(*pr, &wr.branch));
    let merged_head = merged.and_then(|pr| pr.head_sha.as_deref());
    let checked = async {
        let tip = landed_tip(git, clone, &wr.branch, &wr.base_branch, merged.is_some()).await?;
        let Some(tip) = tip else { return Ok((None, 0)) };
        if force {
            return Ok((Some(tip), 0));
        }
        let unpushed = unpushed_commit_count(git, clone, &tip, merged_head).await?;
        Ok::<_, yarvis_git::GitError>((Some(tip), unpushed))
    }
    .await;
    let (tip, unpushed) = match checked {
        Ok(checked) => checked,
        Err(e) => {
            tracing::warn!(
                "[workspaces] couldn't check branch {} before archive, keeping it: {e}",
                wr.branch
            );
            return Ok(None);
        }
    };
    if unpushed == 0 {
        return Ok(tip);
    }
    if merged.is_some() && merged_head.is_none() {
        // Polled before the PR cache kept a head commit: a squash merge's own
        // commits look unpushed too, so there's no telling them from new work.
        tracing::warn!(
            "[workspaces] kept branch {}: its merged PR's head commit is unknown",
            wr.branch
        );
        return Ok(None);
    }
    let dirty = has_uncommitted_changes(git, Path::new(&wr.worktree_path))
        .await
        .unwrap_or(false);
    Err(format!(
        "branch {} has {unpushed} commit(s) that no remote has{} — Force remove deletes them",
        wr.branch,
        if dirty {
            ", and its worktree has uncommitted changes"
        } else {
            ""
        }
    ))
}

/// The branches active workspaces on this repo use, as `extra::branches_in_use`
/// reads them, lowercased.
async fn branches_in_use_lower(
    db: &PgPool,
    wr: &WorkspaceRepoDetail,
) -> sqlx::Result<HashSet<String>> {
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT lower(b) FROM (
           SELECT wr.branch AS b FROM workspace_repos wr JOIN workspaces w ON w.id = wr.workspace_id
             WHERE wr.repo_id = $1 AND w.status <> 'archived'
           UNION ALL
           SELECT wr.base_branch FROM workspace_repos wr JOIN workspaces w ON w.id = wr.workspace_id
             WHERE wr.repo_id = $1 AND w.status <> 'archived'
           UNION ALL
           SELECT e.branch FROM workspace_extra_worktrees e
             JOIN workspace_repos wr ON wr.id = e.workspace_repo_id
             JOIN workspaces w ON w.id = wr.workspace_id
             WHERE wr.repo_id = $1 AND w.status <> 'archived' AND wr.id <> $2
         ) names",
    )
    .bind(wr.repo_id)
    .bind(wr.id)
    .fetch_all(db)
    .await?;
    let mut names: HashSet<String> = rows.into_iter().collect();
    names.extend(wr.repo.default_branch.as_ref().map(|b| b.to_lowercase()));
    Ok(names)
}

/// Deletes the local branches `add_worktree` made for a repo once their
/// worktrees are gone, and forgets the worktrees. Only a branch the base
/// already contains goes, so nothing deleted is lost. The names come from the
/// table, not git, since the agent can write git's record of a worktree.
async fn delete_landed_extra_branches(
    state: &AppState,
    wr: &WorkspaceRepoDetail,
) -> Result<(), WorkspaceError> {
    let db = state.db.pool()?;
    let git = state.workspaces.git();
    let clone = Path::new(&wr.repo.primary_clone_path);
    let in_use = branches_in_use_lower(db, wr).await?;
    for extra in &wr.extra_worktrees {
        if in_use.contains(&extra.branch.to_lowercase()) {
            continue;
        }
        let deleted = async {
            if let Some(tip) = landed_tip(git, clone, &extra.branch, &wr.base_branch, false).await?
            {
                delete_branch(git, clone, &extra.branch, Some(&tip)).await?;
            }
            Ok::<_, yarvis_git::GitError>(())
        }
        .await;
        if let Err(e) = deleted {
            tracing::warn!(
                "[workspaces] couldn't delete extra worktree branch {}: {e}",
                extra.branch
            );
        }
    }
    sqlx::query("DELETE FROM workspace_extra_worktrees WHERE workspace_repo_id = $1")
        .bind(wr.id)
        .execute(db)
        .await?;
    Ok(())
}

/// Removes the env files Yarvis filled in, before anything that can stop the
/// archive. A failure is logged, not returned: the worktree's removal takes
/// the file with it, and the row stays when it doesn't, so the workspace still
/// offers to remove it.
async fn remove_env_files(state: &AppState, db: &PgPool, detail: &WorkspaceDetail) {
    for wr in &detail.repos {
        let _lock = state
            .workspaces
            .repo_locks()
            .lock(&wr.repo_id.to_string())
            .await;
        if let Err(e) = remove_env_file_for_archive(db, wr.id, &wr.worktree_path).await {
            tracing::warn!("[workspaces] couldn't remove the env file before archive: {e}");
        }
    }
}

/// Removes one repo's extra and own worktrees, under its repo lock.
async fn tear_down_repo(
    state: &AppState,
    detail: &WorkspaceDetail,
    wr: &WorkspaceRepoDetail,
    force: bool,
) -> Result<(), String> {
    let ws = &state.workspaces;
    let git = ws.git();
    let _lock = ws.repo_locks().lock(&wr.repo_id.to_string()).await;
    let clone = Path::new(&wr.repo.primary_clone_path);
    let root = Path::new(&detail.root_path);
    let opts = RemoveWorktree {
        force,
        workspace_root: root,
    };
    // Checked before anything is removed. An extra worktree that stops this
    // attempt would otherwise hide the unpushed commits, and the Force retry
    // that follows skips the check and deletes them unwarned.
    let (branch_tip, unpushed_error) = if wr.status == WorkspaceRepoStatus::Removed {
        (None, None)
    } else {
        match branch_tip_to_delete(state, wr, force).await {
            Ok(tip) => (tip, None),
            Err(e) => (None, Some(e)),
        }
    };
    // Swept for a repo already torn down too: an agent can add a worktree
    // after that repo's turn, and the folder can't go while git holds one.
    let removed = async {
        for extra in extra_worktrees(git, clone, root, Path::new(&wr.worktree_path)).await? {
            remove_worktree(git, clone, &extra, opts).await?;
        }
        Ok::<_, yarvis_git::GitError>(())
    }
    .await;
    if let Err(e) = removed {
        // Both reasons, since the Force retry the user reaches for skips the
        // commit check.
        return Err(match unpushed_error {
            Some(unpushed) => format!("{e}; {unpushed}"),
            None => e.to_string(),
        });
    }
    // Logged, not returned: an error here mustn't hide the unpushed-commits warning.
    if let Err(e) = delete_landed_extra_branches(state, wr).await {
        tracing::warn!("[workspaces] couldn't clean up extra worktree branches: {e}");
    }
    if let Some(unpushed) = unpushed_error {
        return Err(unpushed);
    }
    if wr.status == WorkspaceRepoStatus::Removed {
        return Ok(());
    }
    remove_worktree(git, clone, Path::new(&wr.worktree_path), opts)
        .await
        .map_err(|e| e.to_string())?;
    if let Some(tip) = branch_tip
        && let Err(e) = delete_branch(git, clone, &wr.branch, Some(&tip)).await
    {
        tracing::warn!(
            "[workspaces] couldn't delete branch {} after removing its worktree: {e}",
            wr.branch
        );
    }
    Ok(())
}

async fn remove_worktrees_and_finish(
    state: &AppState,
    detail: &WorkspaceDetail,
    input: &ArchiveWorkspaceInput,
) -> WorkspaceResult<ArchiveResult> {
    let db = state.db.pool()?;
    let id = detail.id;

    // Every session in the workspace, terminal panes included, so none is
    // listed as running or resumed once the worktrees are gone. First, so the
    // agent tab's row reads `archived` rather than the stop's `stopped`.
    end_workspace_agent_sessions(db, id, ARCHIVED_END_REASON, None).await?;
    // So the agent isn't holding the worktree while it is removed.
    stop_claude_session(state, id).await;
    remove_env_files(state, db, detail).await;
    let tasks_stopped = crate::features::offload::harness::stop_workspace_tasks(state, id)
        .await
        .map_err(|e| format!("couldn't stop its offloaded tasks, so its worktrees stay: {e}"));

    shaping::keep_doc(db, detail)
        .await
        .map_err(WorkspaceError::Invalid)?;

    // While the worktrees still exist: removing them clears what was planted
    // in them, but not what was planted in the shared clone. A container
    // build's workspace has neither on the host.
    if !detail.code_in_container {
        check_detail_integrity(state, detail).await;
    }

    let mut errors = Vec::new();
    for wr in &detail.repos {
        // Its branch was never made in the clone, and its code goes with the
        // container, so there is nothing to tear down but the row.
        let torn_down = if detail.code_in_container {
            Ok(())
        } else if let Err(e) = &tasks_stopped {
            Err(e.clone())
        } else {
            tear_down_repo(state, detail, wr, input.force).await
        };
        match torn_down {
            Ok(()) if wr.status == WorkspaceRepoStatus::Removed => {}
            Ok(()) => {
                sqlx::query(
                    "UPDATE workspace_repos SET status = 'removed', error = NULL WHERE id = $1",
                )
                .bind(wr.id)
                .execute(db)
                .await?;
            }
            Err(message) => {
                sqlx::query(
                    "UPDATE workspace_repos SET status = 'error', error = $2 WHERE id = $1",
                )
                .bind(wr.id)
                .bind(&message)
                .execute(db)
                .await?;
                errors.push(ArchiveRepoError {
                    repo: wr.repo.name.clone(),
                    message,
                });
            }
        }
    }

    let mut folder_error = None;
    // Only once every worktree is gone: deleting the folder under one git
    // still holds would leave the clone pointing at a missing checkout.
    if errors.is_empty()
        && let Err(e) =
            remove_workspace_folder(Path::new(&detail.root_path), &detail.slug, input.force).await
    {
        errors.push(ArchiveRepoError {
            repo: "workspace folder".into(),
            message: e.clone(),
        });
        folder_error = Some(e);
    }

    let fully_removed = errors.is_empty();
    if fully_removed {
        shaping::end_run(db, detail).await?;
    }
    let status = if fully_removed {
        WorkspaceStatus::Archived
    } else {
        WorkspaceStatus::Archiving
    };
    let summary = input.summary.clone().or(detail.summary.clone());
    let pr_url = merged_pr_url(detail, input);
    // A torn-down workspace has no session left to hand a kick-off to, so a
    // brief still pending on it is kept alive for nobody.
    sqlx::query(
        "UPDATE workspaces SET
           status = $2, summary = $3, merged_pr_url = $4, error = $5,
           pending_issue_prompt = CASE WHEN $6 THEN NULL ELSE pending_issue_prompt END,
           pending_harness = CASE WHEN $6 THEN NULL ELSE pending_harness END,
           archived_at = CASE WHEN $6 THEN now() ELSE NULL END,
           updated_at = now()
         WHERE id = $1",
    )
    .bind(id)
    .bind(status)
    .bind(&summary)
    .bind(&pr_url)
    .bind(if fully_removed {
        None
    } else {
        Some(folder_error.unwrap_or_else(|| "one or more worktrees could not be removed".into()))
    })
    .bind(fully_removed)
    .execute(db)
    .await?;

    // The linked task is done only once the workspace is fully torn down, so a
    // partial archive stays reopenable.
    let completed_tasks = if fully_removed {
        sqlx::query(
            "UPDATE tasks
             SET status = 'done', stage = NULL, completed_at = now(), updated_at = now()
             WHERE workspace_id = $1 AND status = 'open'",
        )
        .bind(id)
        .execute(db)
        .await?
        .rows_affected() as usize
    } else {
        0
    };

    if fully_removed {
        // The self-review notes pointed at worktrees that no longer exist.
        delete_workspace_review_comments(db, id).await?;
        // An archived workspace can't want anything: drop whatever it was
        // still flagging, the failure a previous attempt raised included.
        clear_attention_scope(
            db,
            AttentionScope {
                session_key: None,
                workspace_id: Some(id),
            },
            AttentionStatus::Resolved,
        )
        .await?;
    } else {
        raise_archive_failure(state, detail, &errors).await;
    }

    // After the attention scope is cleared, so a close failure it raises stays up.
    let (closed_issues, issue_close_errors) = if fully_removed && !input.close_issue_ids.is_empty()
    {
        let closer = state
            .workspaces
            .issue_closer()
            .cloned()
            .unwrap_or_else(|| issue_closer_for(state));
        close_linked_issues(state, detail, input, &closer).await
    } else {
        (Vec::new(), Vec::new())
    };

    if fully_removed {
        emit_event(
            db,
            NewEvent {
                source: Some("workspaces"),
                payload: Some(json!({
                    "workspaceId": id,
                    "name": detail.name,
                    "summary": summary,
                    "mergedPrUrl": pr_url,
                    "completedTasks": completed_tasks,
                    "closedIssues": closed_issues.len(),
                })),
                ..NewEvent::new(EventType::WorkspaceArchived)
            },
        )
        .await;
    }

    Ok(ArchiveResult {
        status,
        errors,
        completed_tasks,
        closed_issues,
        issue_close_errors,
    })
}

/// Closes the linked issues the user picked when archiving, and marks the ones
/// that closed `done` locally. Best-effort: the archive has finished, so a
/// tracker that refuses only raises an attention item naming what stayed open.
/// Issues already done locally are skipped.
async fn close_linked_issues(
    state: &AppState,
    detail: &WorkspaceDetail,
    input: &ArchiveWorkspaceInput,
    closer: &IssueCloser,
) -> (Vec<String>, Vec<IssueCloseError>) {
    let requested: HashSet<Uuid> = input.close_issue_ids.iter().copied().collect();
    let mut closed = Vec::new();
    let mut failures = Vec::new();
    for link in detail
        .issues
        .iter()
        .filter(|l| requested.contains(&l.id) && l.local_status != IssueLocalStatus::Done)
    {
        let result = closer(IssueToClose {
            provider: link.provider.clone(),
            source_key: link.source_key.clone(),
            external_id: link.external_id.clone(),
        })
        .await;
        match result {
            Ok(()) => closed.push(link),
            Err(message) => {
                tracing::warn!(
                    "[workspaces] failed to close {} issue {}: {message}",
                    link.provider,
                    link.external_id
                );
                failures.push(IssueCloseError {
                    issue: link_label(link),
                    message: cap(&sanitize_issue_text(&message), ISSUE_CLOSE_ERROR_CAP),
                });
            }
        }
    }
    if let Ok(db) = state.db.pool() {
        let ids: Vec<Uuid> = closed.iter().map(|l| l.id).collect();
        // The archive already succeeded; a stale local status mustn't report
        // it as failed.
        if let Err(e) = mark_links_done(db, &ids).await {
            tracing::warn!("[workspaces] failed to mark closed issues done: {e}");
        }
    }
    if !failures.is_empty() {
        let summary = failures
            .iter()
            .map(|f| format!("{}: {}", f.issue, f.message))
            .collect::<Vec<_>>()
            .join("; ");
        raise_workspace_error(
            state,
            detail,
            format!("Archived, but could not close {summary}"),
            json!({"issueCloseErrors": failures}),
        )
        .await;
    }
    (closed.into_iter().map(link_label).collect(), failures)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_issues_the_way_the_archive_dialog_does() {
        assert_eq!(issue_label("github", "acme/widget", "12"), "acme/widget#12");
        assert_eq!(issue_label("jira", "PROJ", "PROJ-45"), "PROJ-45");
        assert_eq!(issue_label("azure", "org/proj", "678"), "#678");
    }

    #[test]
    fn caps_by_characters_not_bytes() {
        assert_eq!(cap("ééé", 2), "éé");
    }
}
