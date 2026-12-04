//! The tool registry's rows (`agent_tools`): every built-in and MCP tool, its
//! policy, and the user's standing consent for an MCP tool.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::features::chat::tool_family::ToolPolicy;

/// The user's standing consent for one MCP tool, set in the Tool Manager.
/// Built-ins are never covered by it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolApproval {
    Ask,
    Auto,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolSource {
    Builtin,
    Mcp,
}

pub struct RegistryTool {
    /// `builtin:<name>` or `mcp:<serverId>:<toolName>`.
    pub id: String,
    pub source: ToolSource,
    pub server_id: Option<String>,
    pub name: String,
    pub description: String,
    pub input_schema: Option<Value>,
    pub policy: ToolPolicy,
    pub approval: ToolApproval,
}

pub async fn list_registry_tools(_db: &yarvis_db::Db) -> Result<Vec<RegistryTool>, sqlx::Error> {
    unimplemented!("agent_tools: list_registry_tools")
}
