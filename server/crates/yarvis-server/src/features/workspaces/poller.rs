//! Ported from `sidecar/src/workspaces/poller.ts`.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::Instant;

use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use super::service::Repo;
use crate::AppState;

pub fn start(_state: &AppState) {
    // F0-STUB: workspaces::poller::start
}

/// GraphQL's `Int` is 32-bit, so a larger PR number can only fail at the provider.
pub const MAX_PR_NUMBER: i64 = 2_147_483_647;

/// How many PRs a workspace repo may have before the agent's links are refused.
pub const MAX_AGENT_LINKED_PRS: usize = 20;

/// Why a PR link, unlink or lookup didn't happen.
#[derive(Debug, thiserror::Error)]
pub enum PrLinkError {
    /// A request that can't be met, as opposed to a provider failure: 400.
    #[error("{0}")]
    Refused(String),
    /// An unlink naming a PR the repo doesn't have: 404.
    #[error("{0}")]
    NotLinked(String),
    /// The provider failed. The message is redacted and safe to show: 502.
    #[error("{0}")]
    Provider(String),
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

/// The newest PR on a branch, read live for the right column's view of one
/// worktree. `None` when no configured provider can answer for this repo; the
/// PR's `prNumber` is null when the branch has no PR.
pub async fn lookup_branch_pr(
    _state: &AppState,
    _repo: &Repo,
    _branch: &str,
) -> Result<Option<Value>, PrLinkError> {
    unimplemented!("poller: lookup_branch_pr")
}

/// Searches every repo's branches for PRs now, adding what it finds. One entry
/// per workspace repo.
pub async fn detect_workspace_prs(
    _state: &AppState,
    _workspace_id: Uuid,
) -> Result<Vec<Value>, PrLinkError> {
    unimplemented!("poller: detect_workspace_prs")
}

/// Links one of a workspace repo's PRs by number, beside any it already has.
/// `relink` undoes the user's earlier unlink, so only the user's own request
/// sets it.
pub async fn link_workspace_pr(
    _state: &AppState,
    _workspace_id: Uuid,
    _workspace_repo_id: Uuid,
    _number: i64,
    _relink: bool,
) -> Result<Value, PrLinkError> {
    unimplemented!("poller: link_workspace_pr")
}

/// Links a PR to a workspace made for it, before anything has read the PR. The
/// row is left unpolled so the next tick reads the rest. Linking it again
/// undoes an earlier unlink.
pub async fn seed_workspace_pr(
    db: &PgPool,
    workspace_repo_id: Uuid,
    number: i64,
    head_branch: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO workspace_repo_pr (workspace_repo_id, pr_number, head_branch)
         VALUES ($1, $2, $3)
         ON CONFLICT (workspace_repo_id, pr_number)
         DO UPDATE SET dismissed = false, updated_at = now()",
    )
    .bind(workspace_repo_id)
    .bind(number as i32)
    .bind(head_branch)
    .execute(db)
    .await?;
    Ok(())
}

/// Unlinks one of a workspace repo's PRs; a later search of its branch won't
/// add it back.
pub async fn unlink_workspace_pr(
    _db: &PgPool,
    _workspace_id: Uuid,
    _workspace_repo_id: Uuid,
    _number: i64,
) -> Result<(), PrLinkError> {
    unimplemented!("poller: unlink_workspace_pr")
}

/// When the UI last read each workspace's detail, by workspace id, and when
/// it last read the workspace list (whose rows show PR badges). The poller
/// reads these to decide which PRs are due a refresh.
#[derive(Default)]
struct Views {
    workspaces: HashMap<String, Instant>,
    list: Option<Instant>,
}

static VIEWS: LazyLock<Mutex<Views>> = LazyLock::new(Mutex::default);

fn views() -> std::sync::MutexGuard<'static, Views> {
    VIEWS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Records that the UI read one workspace's detail while the user was looking at it.
pub fn mark_workspace_viewed(workspace_id: &str) {
    views()
        .workspaces
        .insert(workspace_id.to_string(), Instant::now());
}

/// Records that the UI read the workspace list while the user was looking at it.
pub fn mark_workspace_list_viewed() {
    views().list = Some(Instant::now());
}

/// When the UI last read this workspace's detail, if ever.
pub fn workspace_viewed_at(workspace_id: &str) -> Option<Instant> {
    views().workspaces.get(workspace_id).copied()
}

/// When the UI last read the workspace list, if ever.
pub fn workspace_list_viewed_at() -> Option<Instant> {
    views().list
}

/// Forgets every recorded view. For tests.
pub fn reset_workspace_views() {
    *views() = Views::default();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_a_workspace_view_and_a_list_view() {
        let id = uuid::Uuid::new_v4().to_string();
        assert!(workspace_viewed_at(&id).is_none());
        mark_workspace_viewed(&id);
        assert!(workspace_viewed_at(&id).is_some());
        mark_workspace_list_viewed();
        assert!(workspace_list_viewed_at().is_some());
    }
}
