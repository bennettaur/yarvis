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

/// Where provisioning seeds a workspace's brief.
pub const WORKSPACE_BRIEF_FILE: &str = ".yarvis/brief.md";

/// What a start-work tool says it will start. Copied from the sidecar's
/// `sessionDescription` so tool descriptions can be built before the
/// workspaces module exists; the two must say the same thing.
pub fn session_description(remote_control: bool) -> &'static str {
    if remote_control {
        "a remote-controllable Claude Code session (drivable from claude.ai/code or the Claude mobile app by its name, and visible as a live terminal in the Workspaces tab)"
    } else {
        "a Claude Code session (visible as a live terminal in the Workspaces tab)"
    }
}

/// An agent harness id, as `list_agent_harnesses` lists them.
pub const HARNESS_ID_PATTERN: &str = "^[a-z0-9][a-z0-9-]{0,39}$";
pub const HARNESS_ID_DESCRIPTION: &str = "Id of the agent harness to run, from list_agent_harnesses. Omit for the user's default. Only pass one the user asked for.";

pub fn is_harness_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    (1..=40).contains(&bytes.len())
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

/// Why the assistant may not start `harness`, or `None` when it may.
pub async fn harness_choice_error(
    state: &AppState,
    harness: Option<&str>,
    remote_control: bool,
) -> Option<String> {
    let _ = (state, harness, remote_control);
    unimplemented!("workspaces: harness_choice_error")
}

/// How a tool's start-work ended. `Started` carries the tool result the
/// workspaces module builds (`kickOffResult`), which this module adds to.
pub enum ToolKickOff {
    Started {
        result: serde_json::Map<String, serde_json::Value>,
        repo_names: Vec<String>,
    },
    /// Provisioning didn't finish; the value is the tool's error result.
    Failed(serde_json::Value),
}

/// Creates and provisions a workspace, awaited rather than backgrounded,
/// because the model reports the outcome to the user.
pub async fn create_and_provision(
    state: &AppState,
    input: NewIssueWorkspace,
    remote_control: bool,
) -> Result<(Uuid, ToolKickOff), String> {
    let _ = (state, input, remote_control);
    unimplemented!("workspaces: create_workspace + provision_workspace + kick_off_result")
}

/// The host a clone URL points at: "github", "azure", or `None` when it can't
/// be parsed. `parseRepoRemote(url)?.provider` in the sidecar.
pub fn remote_provider(clone_url: &str) -> Option<&'static str> {
    let _ = clone_url;
    unimplemented!("workspaces: parse_repo_remote")
}
