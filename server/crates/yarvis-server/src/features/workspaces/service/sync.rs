//! Branch divergence for one repo, and the bulk "merge each branch's base
//! into it and push what merged cleanly".

use std::path::Path;

use serde::Serialize;
use serde_json::json;
use uuid::Uuid;
use yarvis_git::{
    MergeOutcome, branch_sync, fetch_remote, merge_base_into_worktree, push_branch, worktree_status,
};

use super::remote::{assert_safe_branch_name, error_text};
use super::{
    WorkspaceError, WorkspaceRepoDetail, WorkspaceRepoStatus, WorkspaceResult, WorkspaceStatus,
    get_repo, get_workspace, get_workspace_repo, raise_integrity_alert,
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
/// conflicted merge is left in the worktree for the agent session to resolve,
/// and that repo isn't pushed.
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

/// Fetch, refuse a worktree whose clone fails the integrity check or that isn't
/// on its own branch with a clean tree, merge, then push what the remote is
/// missing. Nothing past the merge returns an error: once the worktree has
/// changed, a failure must not read as a merge that never ran.
async fn sync_one_repo(
    state: &AppState,
    wr: &WorkspaceRepoDetail,
    push: bool,
) -> Result<Progress, SyncStop> {
    let ws = &state.workspaces;
    let git = ws.git();
    let clone = Path::new(&wr.repo.primary_clone_path);
    let worktree = Path::new(&wr.worktree_path);
    {
        let _lock = ws.repo_locks().lock(&wr.repo_id.to_string()).await;
        fetch_remote(git, clone).await?;
    }

    let findings = check_before_write(git, clone, worktree).await;
    if !findings.is_empty() {
        return Err(SyncStop::Tampered(findings));
    }

    let status = worktree_status(git, worktree).await?;
    if let Some(op) = status.in_progress {
        return Ok(skipped(format!(
            "a {op} is already in progress in this worktree"
        )));
    }
    if !status.dirty_files.is_empty() {
        return Ok(skipped(format!(
            "uncommitted changes in {} file(s); commit or stash them first",
            status.dirty_files.len()
        )));
    }
    // Merging into a detached HEAD, or a branch other than the one the push
    // names, would strand the merge commit and report a push of none of it.
    if status.branch.as_deref() != Some(wr.branch.as_str()) {
        return Ok(skipped(format!(
            "worktree is on {} rather than {}",
            status.branch.as_deref().unwrap_or("a detached HEAD"),
            wr.branch
        )));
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
