//! The review workspace rows, as the routes send them.

use serde::Serialize;
use uuid::Uuid;
use yarvis_db::Timestamp;

use crate::features::pr::types::PrRef;

/// `review_workspaces.status`.
pub const WORKSPACE_ACTIVE: &str = "active";
pub const WORKSPACE_ARCHIVING: &str = "archiving";
pub const WORKSPACE_ARCHIVED: &str = "archived";

/// `review_workspace_prs.status`: `pending`, `cloning`, `ready` or `error`.
pub const PR_PENDING: &str = "pending";
pub const PR_CLONING: &str = "cloning";
pub const PR_READY: &str = "ready";
pub const PR_ERROR: &str = "error";

/// `review_workspace_prs.worktree_status`: `pending`, `checking-out`, `ready`
/// or `error`.
pub const WORKTREE_CHECKING_OUT: &str = "checking-out";
pub const WORKTREE_READY: &str = "ready";
pub const WORKTREE_ERROR: &str = "error";

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct ReviewWorkspace {
    pub id: Uuid,
    pub name: String,
    pub status: String,
    pub error: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub last_opened_at: Option<Timestamp>,
    /// Whether the workspace's Ask Claude sessions load the repos' own
    /// skills and `CLAUDE.md`.
    pub ask_claude_repo_config: bool,
    /// `user`, or `assistant` for one the assistant opened.
    pub opened_by: String,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct ReviewWorkspacePr {
    pub id: Uuid,
    pub workspace_id: Uuid,
    pub ref_key: String,
    #[sqlx(rename = "ref", json)]
    #[serde(rename = "ref")]
    pub pr_ref: PrRef,
    pub title: String,
    pub author: Option<String>,
    pub head_ref: Option<String>,
    pub base_ref: Option<String>,
    pub color_index: i32,
    pub position: i32,
    pub status: String,
    pub error: Option<String>,
    pub worktree_path: String,
    pub worktree_status: String,
    pub head_sha: Option<String>,
    pub base_sha: Option<String>,
    pub merge_base_sha: Option<String>,
    pub setup_consent: Option<String>,
    pub setup_status: Option<String>,
    pub setup_log: Option<String>,
    pub added_at: Timestamp,
    pub setup_head_sha: Option<String>,
}

impl ReviewWorkspacePr {
    /// Fetched and checked out: what setup, code navigation and agent runs
    /// wait for.
    pub fn is_checked_out(&self) -> bool {
        self.status == PR_READY && self.worktree_status == WORKTREE_READY && self.head_sha.is_some()
    }

    pub fn has_checkout_failed(&self) -> bool {
        self.status == PR_ERROR || self.worktree_status == WORKTREE_ERROR
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ReviewWorkspaceDetail {
    #[serde(flatten)]
    pub workspace: ReviewWorkspace,
    pub prs: Vec<ReviewWorkspacePr>,
}

/// A workspace as the list shows it: the PRs' setup logs are only read on
/// demand.
#[derive(Debug, Clone, Serialize)]
pub struct ReviewWorkspaceSummary {
    #[serde(flatten)]
    pub workspace: ReviewWorkspace,
    pub prs: Vec<PrWithoutLog>,
}

/// [`ReviewWorkspacePr`] with `setupLog` left out of its JSON. The list reads
/// the rows with the log blanked.
#[derive(Debug, Clone)]
pub struct PrWithoutLog(pub ReviewWorkspacePr);

impl Serialize for PrWithoutLog {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut value = serde_json::to_value(&self.0).map_err(serde::ser::Error::custom)?;
        if let Some(object) = value.as_object_mut() {
            object.remove("setupLog");
        }
        value.serialize(serializer)
    }
}
