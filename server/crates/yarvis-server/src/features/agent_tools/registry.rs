//! What the registry knows about the built-ins, read from the same families
//! a turn assembles, so a built-in can't be offered without being registered.

use serde_json::Value;

use super::store::ToolSource;
use crate::AppState;
use crate::features::chat::tool_family::ToolPolicy;

/// One built-in as the registry indexes it.
pub struct ToolDescriptor {
    /// `builtin:<name>`.
    pub id: String,
    pub source: ToolSource,
    pub server_id: Option<String>,
    pub name: String,
    pub description: String,
    pub input_schema: Option<Value>,
    pub default_policy: ToolPolicy,
}

/// What a sync changed, for the startup log line.
#[derive(Debug, Default)]
pub struct SyncCounts {
    pub added: usize,
    pub updated: usize,
    pub removed: usize,
}

#[derive(Debug, thiserror::Error)]
pub enum AgentToolsError {
    #[error(transparent)]
    Db(#[from] sqlx::Error),
    #[error("{0}")]
    Embedding(String),
}

pub fn builtin_descriptors(_state: &AppState) -> Vec<ToolDescriptor> {
    unimplemented!("agent_tools: builtin_descriptors")
}

/// The built-ins in the always-on families, `delegation` left out.
pub fn always_on_builtin_tool_names(_state: &AppState) -> Vec<String> {
    unimplemented!("agent_tools: always_on_builtin_tool_names")
}

/// Brings the registry's built-in rows in line with the families.
pub async fn sync_builtins(_state: &AppState) -> Result<SyncCounts, AgentToolsError> {
    // F0-STUB: startup calls this, so it reports nothing synced until the
    // registry is ported.
    Ok(SyncCounts::default())
}
