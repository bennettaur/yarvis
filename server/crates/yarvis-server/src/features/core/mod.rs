//! What the sidecar reached through the control socket, as direct calls.
//!
//! Each method keeps the socket method's narrowing in its signature: a spawn
//! has no resume field, a resume needs a `ResumeGrant` only the startup sweep
//! can build, and the token savers write one key each.

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::Value;

use crate::AppState;
use crate::features::workspaces::agent_sessions::ResumeGrant;
use crate::harness::HarnessKind;
use crate::pty::PtyManager;
use crate::secret_blob::SecretBlob;

/// `claude.spawnReview` and `claude.killReview` gave up after this long, and
/// removals still wait on them.
pub const REVIEW_SESSION_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error("{0}")]
    Refused(String),
    #[error("the core took too long to answer")]
    Timeout,
}

/// Every method runs PTY and secrets work on the blocking pool, since it can
/// wait on the secrets lock or a store prompt.
#[derive(Clone)]
pub struct Core {
    #[allow(dead_code)]
    pty: PtyManager,
    #[allow(dead_code)]
    secrets: SecretBlob,
}

impl Core {
    pub fn new(state: &AppState) -> Self {
        Self {
            pty: state.pty.clone(),
            secrets: state.secrets.clone(),
        }
    }

    /// Starts a workspace's agent session. Always runs the assistant-harness
    /// gate: the harness id may come from a model that read it in an issue.
    pub async fn spawn_agent_session(&self, _req: SpawnAgentSession) -> Result<(), CoreError> {
        unimplemented!("core: spawn_agent_session")
    }

    /// Relaunches a session a restart cut off, with `--resume`. Only the
    /// startup sweep has a `ResumeGrant`; never expose this to a tool.
    pub async fn resume_agent_session(&self, _grant: ResumeGrant) -> Result<(), CoreError> {
        unimplemented!("core: resume_agent_session")
    }

    pub async fn kill_agent_session(&self, _workspace_id: &str) -> Result<(), CoreError> {
        unimplemented!("core: kill_agent_session")
    }

    pub async fn spawn_review_session(&self, _req: SpawnReviewSession) -> Result<(), CoreError> {
        unimplemented!("core: spawn_review_session")
    }

    pub async fn kill_review_session(&self, _workspace_id: &str) -> Result<(), CoreError> {
        unimplemented!("core: kill_review_session")
    }

    /// Delivery only: the agent may have been showing a dialog the text answers.
    pub async fn send_instruction(
        &self,
        _workspace_id: &str,
        _instruction: &str,
        _agent_pids: &[u32],
    ) -> Result<(), CoreError> {
        unimplemented!("core: send_instruction")
    }

    pub async fn send_slash_command(
        &self,
        _workspace_id: &str,
        _command: &str,
        _arguments: Option<&str>,
        _agent_pids: &[u32],
    ) -> Result<(), CoreError> {
        unimplemented!("core: send_slash_command")
    }

    /// Stores (or with `None` forgets) one MCP server's OAuth bundle. Can
    /// write nothing outside that server's `oauth` subtree.
    pub async fn save_mcp_oauth(
        &self,
        _server_id: &str,
        _oauth: Option<Value>,
    ) -> Result<(), CoreError> {
        unimplemented!("core: save_mcp_oauth")
    }

    /// Stores the device-flow token in `github_token` and nowhere else.
    pub async fn save_github_token(&self, _token: &str) -> Result<(), CoreError> {
        unimplemented!("core: save_github_token")
    }

    /// One saved harness's kind, program and environment, secrets included,
    /// for a verification run. Never log or store the result.
    pub async fn harness_run_env(&self, _harness_id: &str) -> Result<HarnessRunEnv, CoreError> {
        unimplemented!("core: harness_run_env")
    }
}

pub struct SpawnAgentSession {
    pub workspace_id: String,
    pub cwd: String,
    pub name: String,
    /// Off unless the caller asks, so code that doesn't know about it can't
    /// opt in.
    pub remote_control: bool,
    /// What the session starts on (issue "Start work"); `None` for a session
    /// the user drives.
    pub instruction: Option<String>,
    /// A saved harness id; `None` is the user's default. Never a command.
    pub harness: Option<String>,
}

pub struct SpawnReviewSession {
    pub workspace_id: String,
    pub cwd: String,
    pub add_dirs: Vec<String>,
    /// JSON text for the file `--settings` reads.
    pub settings: String,
    /// Which PR is checked out where, appended to the guardrail.
    pub context: String,
    pub load_repo_config: bool,
}

pub struct HarnessRunEnv {
    pub kind: HarnessKind,
    pub program: String,
    pub env: BTreeMap<String, String>,
}

/// Workspace ids are UUIDs; reject anything else so the value can't smuggle a
/// surprising character into the session key.
pub fn validate_workspace_id(id: &str) -> Result<(), String> {
    let ok = !id.is_empty()
        && id.len() <= 64
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    if ok {
        Ok(())
    } else {
        Err("invalid workspaceId".into())
    }
}
