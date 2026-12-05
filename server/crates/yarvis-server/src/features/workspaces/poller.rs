//! Ported from `sidecar/src/workspaces/poller.ts`.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::Instant;

use crate::AppState;

pub fn start(_state: &AppState) {
    // F0-STUB: workspaces::poller::start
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
