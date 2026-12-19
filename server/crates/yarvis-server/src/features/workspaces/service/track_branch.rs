//! Moving a workspace repo's tracked branch to the one its worktree has
//! checked out, for work that started on an existing branch and moved to a
//! new branch stacked on top of it.

use std::path::Path;

use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_git::{GitRunOptions, GitRunner, list_local_branches};

use super::extra::branches_in_use;
use super::remote::assert_safe_branch_name;
use super::session_side::write_claude_settings;
use super::{
    WorkspaceError, WorkspaceRepoDetail, WorkspaceRepoStatus, WorkspaceStatus, find_ready_repo,
    get_workspace, ready_repo_folders,
};
use crate::AppState;
use crate::features::workspaces::extra_worktree::{branch_collision, is_reserved_branch_name};
use crate::features::workspaces::poller::{PrLinkError, detect_workspace_prs};
use crate::features::workspaces::sandbox_paths::is_safe_branch;
use crate::features::workspaces::worktrees::checked_out_branch;

/// Which of the workspace's repos to retrack, and who is asking.
pub enum TrackRepo<'a> {
    /// The workspace repo's id, from the user in the UI.
    Id(Uuid),
    /// The repo's folder in the workspace, or its name, from the workspace's
    /// agent. Held to the stricter rules in `assert_agent_may_track`.
    Named(&'a str),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackBranchResult {
    pub repo: String,
    pub previous_branch: String,
    pub branch: String,
    /// False when the repo already tracked the checked-out branch.
    pub changed: bool,
    /// PRs from the previous branch that were unlinked.
    pub unlinked_prs: Vec<i32>,
    /// Why the PR search that follows didn't run, when it didn't. The tracked
    /// branch has still changed, and the poller searches it on its next tick.
    pub detect_error: Option<String>,
}

/// Why `track_current_branch` didn't retrack. A refusal is written for the
/// caller; a failure is git or the database going wrong.
#[derive(Debug, thiserror::Error)]
pub enum TrackBranchError {
    #[error("{0}")]
    Refused(String),
    #[error(transparent)]
    Failed(#[from] WorkspaceError),
}

impl From<sqlx::Error> for TrackBranchError {
    fn from(e: sqlx::Error) -> Self {
        Self::Failed(e.into())
    }
}

impl From<yarvis_git::GitError> for TrackBranchError {
    fn from(e: yarvis_git::GitError) -> Self {
        Self::Failed(e.into())
    }
}

fn refuse<T>(message: impl Into<String>) -> Result<T, TrackBranchError> {
    Err(TrackBranchError::Refused(message.into()))
}

/// Points a workspace repo at the branch its primary worktree has checked out,
/// so PR tracking, sync and archive follow the work rather than the branch the
/// workspace started on. PRs linked from the previous branch are unlinked, and
/// the workspace's branches are searched for PRs again.
///
/// The branch name comes from git, never the caller. A session can write its
/// worktree's admin folder and so point HEAD at any ref, so this refuses
/// another active workspace's branch, the repo's default or this repo's base
/// branch, anything the sandbox grant can't express as a path, and a branch
/// that isn't in the clone. An agent is also held to `assert_agent_may_track`.
pub async fn track_current_branch(
    state: &AppState,
    workspace_id: Uuid,
    which: TrackRepo<'_>,
) -> Result<TrackBranchResult, TrackBranchError> {
    let db = state.db.pool().map_err(WorkspaceError::from)?;
    let Some(detail) = get_workspace(db, workspace_id).await? else {
        return refuse("workspace not found");
    };
    let by_agent = matches!(which, TrackRepo::Named(_));
    let found = match which {
        TrackRepo::Id(id) => detail.repos.iter().find(|r| r.id == id),
        TrackRepo::Named(name) => find_ready_repo(&detail, name),
    };
    let Some(workspace_repo) = found else {
        return refuse(format!(
            "workspace repo not found (ready repos: {})",
            ready_repo_folders(&detail)
        ));
    };
    let ws = &state.workspaces;
    let git = ws.git();
    let clone = Path::new(&workspace_repo.repo.primary_clone_path);

    let result = {
        let _lock = ws
            .repo_locks()
            .lock(&workspace_repo.repo_id.to_string())
            .await;
        // Again under the lock: an archive or provision run that started since
        // the read above would rewrite the row this changes.
        let Some(current) = get_workspace(db, workspace_id).await? else {
            return refuse("workspace not found");
        };
        if current.status != WorkspaceStatus::Active {
            return refuse(format!(
                "the workspace is {}, not active",
                current.status.as_str()
            ));
        }
        if ws.is_provisioning(workspace_id) {
            return refuse("provisioning is still running for this workspace");
        }
        let Some(wr) = current
            .repos
            .iter()
            .find(|r| r.id == workspace_repo.id && r.status == WorkspaceRepoStatus::Ready)
        else {
            return refuse(format!("{} is not ready", workspace_repo.folder()));
        };

        let Some(branch) = checked_out_branch(git, clone, Path::new(&wr.worktree_path)).await?
        else {
            return refuse(format!(
                "{} has no branch checked out (a detached HEAD); check one out first",
                wr.folder()
            ));
        };
        let mut result = TrackBranchResult {
            repo: wr.folder().to_string(),
            previous_branch: wr.branch.clone(),
            branch,
            changed: false,
            unlinked_prs: Vec::new(),
            detect_error: None,
        };
        if result.branch == wr.branch {
            return Ok(result);
        }
        assert_trackable(db, git, clone, wr, &result.branch).await?;
        if by_agent {
            assert_agent_may_track(db, git, clone, wr, &result.branch).await?;
        }
        let Some(unlinked) = retrack_row(db, wr.id, &wr.branch, &result.branch).await? else {
            return refuse("the tracked branch changed meanwhile; try again");
        };
        result.unlinked_prs = unlinked;
        result.changed = true;
        result
    };

    // Grants the sandbox the new branch's refs, which a push updates.
    if let Some(after) = get_workspace(db, workspace_id).await? {
        write_claude_settings(&after);
    }
    let detect_error = match detect_workspace_prs(state, workspace_id).await {
        Ok(_) => None,
        Err(e) => {
            tracing::warn!("[workspaces] PR search after retracking failed: {e}");
            // A database error can carry SQL; a provider's message is already redacted.
            Some(match e {
                PrLinkError::Db(_) => "the PR search failed; see the server log".to_string(),
                other => other.to_string(),
            })
        }
    };
    Ok(TrackBranchResult {
        detect_error,
        ..result
    })
}

/// Refuses a checked-out branch the workspace mustn't take on.
async fn assert_trackable(
    db: &PgPool,
    git: &dyn GitRunner,
    clone: &Path,
    wr: &WorkspaceRepoDetail,
    branch: &str,
) -> Result<(), TrackBranchError> {
    if assert_safe_branch_name(branch).is_err() || !is_safe_branch(branch) {
        return refuse(format!("unsupported branch name: {branch}"));
    }
    if is_reserved_branch_name(branch) {
        return refuse(format!("{branch} can't be tracked by a workspace"));
    }
    if branch.eq_ignore_ascii_case(&wr.base_branch) {
        return refuse(format!(
            "{branch} is this repo's base branch, which the workspace merges into"
        ));
    }
    let local = list_local_branches(git, clone).await?;
    if !local.iter().any(|b| b == branch) {
        return refuse(format!("{branch} is not a local branch of the clone"));
    }
    // This row's own branches are left out: they are what's being replaced.
    let taken: Vec<String> = branches_in_use(db, wr)
        .await?
        .into_iter()
        .filter(|b| *b != wr.branch)
        .collect();
    if let Some(collision) = branch_collision(branch, taken.iter()) {
        return refuse(format!(
            "{branch} collides with {collision}, which another workspace or the repo's default branch uses"
        ));
    }
    Ok(())
}

/// The agent's extra limits, since its session can point HEAD at any local
/// branch. `add_worktree` never hands an agent an existing local branch, so
/// this only lets it take on one stacked on the branch it already tracks,
/// which a branch it cut on top of that is, and never a branch any workspace
/// row has named, archived ones included (an archived workspace keeps a
/// branch that hasn't landed), nor one of this workspace's added worktrees.
async fn assert_agent_may_track(
    db: &PgPool,
    git: &dyn GitRunner,
    clone: &Path,
    wr: &WorkspaceRepoDetail,
    branch: &str,
) -> Result<(), TrackBranchError> {
    let named: Vec<String> = sqlx::query_scalar(
        "SELECT branch FROM workspace_repos WHERE repo_id = $1 AND id <> $2
         UNION ALL
         SELECT e.branch FROM workspace_extra_worktrees e
         JOIN workspace_repos wr ON wr.id = e.workspace_repo_id
         WHERE wr.repo_id = $1",
    )
    .bind(wr.repo_id)
    .bind(wr.id)
    .fetch_all(db)
    .await?;
    if let Some(collision) = branch_collision(branch, named.iter()) {
        return refuse(format!(
            "{branch} collides with {collision}, which a workspace already uses"
        ));
    }
    let args = [
        "merge-base",
        "--is-ancestor",
        &format!("refs/heads/{}", wr.branch),
        &format!("refs/heads/{branch}"),
    ];
    let stacked = git
        .run(
            args.iter().map(|a| a.to_string()).collect(),
            GitRunOptions::in_dir(clone),
        )
        .await?
        .exit_code
        == 0;
    if !stacked {
        return refuse(format!(
            "{branch} isn't stacked on {}, the branch this workspace tracks; ask the user to track it from the workspace page",
            wr.branch
        ));
    }
    Ok(())
}

/// Moves the row to `branch` and unlinks the PRs from `previous`, in one
/// transaction. Returns the unlinked PR numbers, or `None` when the row no
/// longer tracks `previous`.
///
/// The previous branch's PRs were linked for being on the tracked branch, so
/// they go with it; leaving them would keep showing that branch's PR as the
/// workspace's. Their rows are deleted rather than dismissed: a dismissal is
/// the user saying "not this one", and the agent or the user may still link
/// one again by number. A row the user already dismissed stays, so neither a
/// later link by the agent nor a search brings that PR back. `existing_branch` is set because the branch is no
/// longer one provisioning cut, so provisioning again checks it out as is.
/// The search time is cleared so the repo reads "not looked" until the search
/// for the new branch runs.
async fn retrack_row(
    db: &PgPool,
    workspace_repo_id: Uuid,
    previous: &str,
    branch: &str,
) -> sqlx::Result<Option<Vec<i32>>> {
    let mut tx = db.begin().await?;
    let moved = sqlx::query(
        "UPDATE workspace_repos
         SET branch = $3, existing_branch = true, prs_polled_at = NULL, prs_poll_error = NULL
         WHERE id = $1 AND branch = $2",
    )
    .bind(workspace_repo_id)
    .bind(previous)
    .bind(branch)
    .execute(&mut *tx)
    .await?;
    if moved.rows_affected() == 0 {
        return Ok(None);
    }
    let unlinked: Vec<i32> = sqlx::query_scalar(
        "DELETE FROM workspace_repo_pr
         WHERE workspace_repo_id = $1 AND head_branch = $2 AND NOT dismissed
         RETURNING pr_number",
    )
    .bind(workspace_repo_id)
    .bind(previous)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Some(unlinked))
}
