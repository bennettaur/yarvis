//! Workspaces service: the repo registry plus provisioning, syncing and
//! teardown of the per-workspace worktrees. Git and filesystem work goes
//! through `yarvis_git`; this module owns the database state and the
//! orchestration.

mod archive;
mod extra;
mod provision;
mod remote;
mod repos;
pub(crate) mod session_side;
mod sync;
mod track_branch;
mod types;
mod workspaces;

use axum::http::StatusCode;

pub use archive::{
    ArchiveHandle, ArchiveRepoError, ArchiveResult, ArchiveWorkspaceInput, IssueCloseError,
    IssueCloser, IssueToClose, archive_workspace, check_detail_integrity,
    check_workspace_integrity, issue_label, raise_integrity_alert, register_symlink_alerts,
    start_archive_workspace,
};
pub use extra::{ExtraWorktreeError, add_extra_worktree};
pub use provision::{
    AGENT_KICKOFF_INSTRUCTION, ProvisionEvent, ProvisionOptions, ProvisionRun, SessionStarter,
    clear_pending_brief, follow_provision, ignore_workspace_error, open_claimed_workspace,
    provision_and_wait, provision_workspace, resume_kick_offs, start_kick_off,
    write_workspace_files,
};
pub use remote::{
    GitUrlParts, RepoRemote, assert_safe_branch_name, assert_safe_clone_url, error_text,
    is_github_clone_url, is_safe_path_segment, parse_git_url, parse_repo_remote,
    primary_clone_path, slugify, workspace_repo_folder,
};
pub use repos::{
    CreateRepoInput, EnvSettings, REQUIRES_SIGNED_APPROVAL, UpdateRepoInput, create_repo,
    delete_repo, find_registered_repo, get_repo, list_repo_branches, list_repos,
    normalize_protected_paths, repo_requires_signed_approval, update_repo,
};
pub use sync::{
    RepoActionResult, RepoSyncOutcome, SyncMerge, SyncWorkspaceOptions, WorkspaceRepoSync,
    WorkspaceSyncResult, merge_base_into_workspace_repo, pull_workspace_repo, push_workspace_repo,
    sync_workspace_with_base, workspace_repo_sync,
};
pub use track_branch::{TrackBranchError, TrackBranchResult, TrackRepo, track_current_branch};
pub use types::*;
pub use workspaces::{
    CreateWorkspaceInput, LinkIssueInput, PrLocator, add_repo_to_workspace, code_in_container,
    create_workspace, find_ready_repo, find_repo_for_pr, find_workspace_for_pr,
    find_workspace_on_branch, get_workspace, get_workspace_repo, link_issue, link_task,
    list_workspaces, ready_repo_folders, rename_workspace, unlink_issue, unlink_task,
    workspace_pr_ref,
};

/// Why a workspace operation didn't happen. The message of every variant but
/// `Db` is written for the user (and the chat model) to read.
#[derive(Debug, thiserror::Error)]
pub enum WorkspaceError {
    /// The request can't be done as asked: a bad clone URL, a repo already in
    /// the workspace, a workspace in the wrong state.
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    NotFound(String),
    /// Something else is under way (a provision run, an archive); try again
    /// once it ends.
    #[error("{0}")]
    Busy(String),
    /// The device lacks a scope the request needs.
    #[error("{0}")]
    Forbidden(String),
    /// The edit changes something that takes a fresh sign-in.
    #[error("{}", crate::auth::fresh::REAUTH_REQUIRED)]
    NeedsFreshSignIn,
    #[error(transparent)]
    Db(#[from] sqlx::Error),
    #[error(transparent)]
    Unavailable(#[from] yarvis_db::DbError),
}

impl WorkspaceError {
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid(message.into())
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::NotFound(message.into())
    }

    pub fn status(&self) -> StatusCode {
        match self {
            Self::Invalid(_) => StatusCode::BAD_REQUEST,
            Self::NotFound(_) => StatusCode::NOT_FOUND,
            Self::Busy(_) => StatusCode::CONFLICT,
            Self::Forbidden(_) | Self::NeedsFreshSignIn => StatusCode::FORBIDDEN,
            Self::Db(_) | Self::Unavailable(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

impl From<yarvis_git::GitError> for WorkspaceError {
    fn from(e: yarvis_git::GitError) -> Self {
        Self::Invalid(e.to_string())
    }
}

impl From<WorkspaceError> for crate::error::ApiError {
    fn from(e: WorkspaceError) -> Self {
        match e {
            WorkspaceError::Db(e) => e.into(),
            WorkspaceError::Unavailable(e) => e.into(),
            other => crate::error::ApiError::new(other.status(), other.to_string()),
        }
    }
}

pub type WorkspaceResult<T> = Result<T, WorkspaceError>;

/// Whether a database error is Postgres's unique violation.
pub fn is_unique_violation(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .and_then(|e| e.code())
        .is_some_and(|code| code == "23505")
}

/// What the routes send for a workspace: everything but the pending brief,
/// which is how provisioning remembers a kick-off it still owes a session.
/// Nothing outside the server acts on it; clients open the workspace and
/// attach to whatever session is there.
pub fn without_pending_brief(value: &impl serde::Serialize) -> serde_json::Value {
    let mut json = serde_json::to_value(value).unwrap_or_default();
    if let Some(object) = json.as_object_mut() {
        object.remove("pendingBrief");
    }
    json
}
