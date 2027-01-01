//! Review workspaces: named sets of pull requests, each checked out in its own
//! detached worktree so the review UI can read the whole tree, diff any file
//! and point tools at real files.
//!
//! Disk layout, all under the workspaces root:
//!   .review-repos/<provider>/<owner…>/<repo>   one blobless clone per repo
//!   .review/<workspace id>/<refDomKey>         one detached worktree per PR
//! The clone is never a coding workspace's clone, even when the repo is
//! registered, so review traffic can't move anything someone is working in.
//!
//! A sync (clone or refresh) runs in the background (see `progress.rs`). A PR
//! is `ready`, reviewable, as soon as its shas are fetched, since every read
//! comes from git objects; the changed blobs are then downloaded in one batch
//! and the worktree checked out, tracked by `worktree_status`, which only
//! setup and code navigation wait on.

mod deps;
mod draft;
mod lifecycle;
mod patches;
mod paths;
mod reads;
mod setup;
mod symbols;
mod sync;
mod types;

use axum::http::StatusCode;

pub use deps::{DefaultReviewDeps, PrMeta, ReviewDeps, https_remote_for, locator_for, review_deps};
pub use draft::{DraftCommit, check_out_draft, remove_draft, sweep_drafts};
pub use lifecycle::{
    add_review_pr, archive_review_workspace, create_review_workspace, get_review_pr,
    get_review_workspace, list_review_workspaces, refresh_review_pr, refresh_review_pr_unasked,
    remove_review_pr, rename_review_workspace, require_active_workspace, resume_if_stalled,
    touch_review_workspace,
};
pub use patches::{
    BulkClass, DiffFacts, PatchSources, classify_bulk, diff_facts_of, review_changed_submodules,
    review_diff_facts, review_patch_sources,
};
pub use paths::{
    assert_worktree_in_workspace, ref_dom_key, review_clone_path, review_session_files_dir,
    review_session_folder, review_workspace_dir, review_workspaces_root,
};
pub use reads::{
    ChangedFile, ChangedFilesRead, FileRead, ReadyPr, ReviewFileDiff, TreeRead, cached_file_at,
    changed_files, ready_from, require_ready_pr, review_changed_files, review_diff, review_file,
    review_tree,
};
pub use setup::{
    SETUP_SANDBOX_NOTES, SETUP_WITHHELD_ENV, SetupAnswer, SetupInfo, answer_review_setup,
    review_setup_info,
};
pub use symbols::{SymbolRequest, SymbolSearchKind, SymbolSearchRead, review_symbol_search};
pub use sync::{
    check_out_at, clone_lock, head_source_for, keep_reviewed_commit, remove_pr_worktree,
    runners_for,
};
pub use types::*;

/// A refusal with the HTTP status the route answers with, or a failure the
/// user can't act on.
#[derive(Debug, thiserror::Error)]
pub enum ReviewWorkspaceError {
    #[error("{message}")]
    Refused { status: StatusCode, message: String },
    #[error(transparent)]
    Db(#[from] sqlx::Error),
    #[error(transparent)]
    Unavailable(#[from] yarvis_db::DbError),
    /// Anything else: logged, and answered as a 500.
    #[error("{0}")]
    Internal(String),
}

impl ReviewWorkspaceError {
    pub fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self::Refused {
            status,
            message: message.into(),
        }
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, message)
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, message)
    }

    pub fn bad_gateway(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_GATEWAY, message)
    }

    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new(StatusCode::SERVICE_UNAVAILABLE, message)
    }

    pub fn internal(message: impl std::fmt::Display) -> Self {
        Self::Internal(message.to_string())
    }

    /// The status a refusal carries; `None` for a failure.
    pub fn status(&self) -> Option<StatusCode> {
        match self {
            Self::Refused { status, .. } => Some(*status),
            _ => None,
        }
    }
}

impl From<super::git::UnsafePathError> for ReviewWorkspaceError {
    fn from(e: super::git::UnsafePathError) -> Self {
        Self::bad_request(e.to_string())
    }
}

impl From<super::git::ReviewGitError> for ReviewWorkspaceError {
    fn from(e: super::git::ReviewGitError) -> Self {
        match e {
            super::git::ReviewGitError::UnsafePath(e) => e.into(),
            other => Self::Internal(other.to_string()),
        }
    }
}

impl From<yarvis_git::GitError> for ReviewWorkspaceError {
    fn from(e: yarvis_git::GitError) -> Self {
        Self::Internal(e.to_string())
    }
}

impl From<ReviewWorkspaceError> for crate::error::ApiError {
    fn from(e: ReviewWorkspaceError) -> Self {
        match e {
            ReviewWorkspaceError::Refused { status, message } => Self::new(status, message),
            ReviewWorkspaceError::Db(e) => e.into(),
            ReviewWorkspaceError::Unavailable(e) => e.into(),
            ReviewWorkspaceError::Internal(message) => {
                Self::internal(format!("[review-workspaces] {message}"))
            }
        }
    }
}

pub type ReviewResult<T> = Result<T, ReviewWorkspaceError>;

/// A failure's message, with anything shaped like a credential taken out.
pub fn safe_message(e: &impl std::fmt::Display) -> String {
    yarvis_llm::error::redact_secrets(&e.to_string())
}
