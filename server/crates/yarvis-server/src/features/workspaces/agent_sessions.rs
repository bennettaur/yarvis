//! The Claude Code sessions each workspace's SessionStart hook registered.

use crate::AppState;

/// Permission to resume one Claude Code session. Built only by
/// `find_resumable` from a session row its SessionStart hook verified. The
/// fields are private to this module, so nothing else can make one.
pub struct ResumeGrant {
    workspace_id: String,
    root_path: String,
    workspace_name: String,
    claude_session_id: String,
    /// The stored harness id. A row from before harnesses is the built-in agent.
    harness: String,
}

impl ResumeGrant {
    pub fn workspace_id(&self) -> &str {
        &self.workspace_id
    }

    pub fn root_path(&self) -> &str {
        &self.root_path
    }

    pub fn workspace_name(&self) -> &str {
        &self.workspace_name
    }

    pub fn claude_session_id(&self) -> &str {
        &self.claude_session_id
    }

    pub fn harness(&self) -> &str {
        &self.harness
    }
}

pub async fn find_resumable(_state: &AppState) -> Result<Vec<ResumeGrant>, sqlx::Error> {
    unimplemented!("workspaces: find_resumable")
}
