//! The workspaces functions start-work calls. Their bodies belong to the
//! workspaces module; these are the calls this module makes, in one place, so
//! wiring them is one edit.

use uuid::Uuid;

use crate::AppState;

/// A workspace for an issue: its name, the repos to cut worktrees from (none
/// gives a scratch workspace) and the brief its agent starts on.
#[derive(Debug, Clone)]
pub struct NewIssueWorkspace {
    pub name: String,
    pub repo_ids: Vec<Uuid>,
    pub brief: String,
    pub harness: Option<String>,
}

/// Creates the workspace row and returns its id. The error is one a user can
/// act on, such as a repo id that isn't registered.
pub async fn create_workspace(state: &AppState, input: NewIssueWorkspace) -> Result<Uuid, String> {
    let _ = (state, input);
    unimplemented!("workspaces: create_workspace")
}

/// Provisions the workspace, seeds its brief and launches its agent session,
/// in the background, so nothing depends on the caller staying connected.
pub fn start_kick_off(state: &AppState, workspace_id: Uuid) {
    let _ = (state, workspace_id);
    unimplemented!("workspaces: start_kick_off")
}
