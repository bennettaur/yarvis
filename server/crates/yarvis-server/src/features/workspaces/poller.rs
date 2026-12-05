//! Ported from `sidecar/src/workspaces/poller.ts`.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::Instant;

use uuid::Uuid;

use super::service::WorkspaceError;
use crate::AppState;

pub fn start(_state: &AppState) {
    // F0-STUB: workspaces::poller::start
}

/// How many PRs a workspace repo may have before the agent's links are
/// refused. Every linked PR is re-read on the user's provider rate limit.
pub const MAX_AGENT_LINKED_PRS: usize = 20;

/// GraphQL's `Int` is 32-bit, so a larger PR number can only fail at the provider.
pub const MAX_PR_NUMBER: i64 = 2_147_483_647;

/// A request to link or detect a PR that can't be met, as opposed to a
/// provider failure. Its message is written for the caller.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct PrLinkRefusal(pub String);

#[derive(Debug, thiserror::Error)]
pub enum LinkPrError {
    #[error(transparent)]
    Refused(#[from] PrLinkRefusal),
    #[error(transparent)]
    Failed(#[from] WorkspaceError),
}

/// The PR a link recorded, as the provider reported it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkedPr {
    pub pr_url: Option<String>,
    pub pr_state: Option<String>,
}

/// Links PR `number` to one of a workspace's repos. Without `relink` (the
/// agent's link) it refuses a PR the user unlinked, one from a fork, and a
/// repo already holding [`MAX_AGENT_LINKED_PRS`].
pub async fn link_workspace_pr(
    _state: &AppState,
    _workspace_id: Uuid,
    _workspace_repo_id: Uuid,
    _number: i64,
    _relink: bool,
) -> Result<LinkedPr, LinkPrError> {
    unimplemented!("workspaces::poller: link_workspace_pr")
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
