//! A turn's tool set: the built-in families, the connected MCP servers'
//! tools, and the approval wrapper that asks the user before a call runs.

use std::collections::HashMap;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use yarvis_llm::generate::{ActiveTools, Tool, ToolSet};
use yarvis_llm::types::Message;

use super::approvals::ToolApprovals;
use crate::AppState;
use crate::error::ApiError;
use crate::features::chat::tool_family::{ToolFamily, UntrustedReads};

/// One call waiting for a decision, as the surface shows it.
pub struct ApprovalRequest {
    pub tool_call_id: String,
    /// Registry id (`builtin:<name>` or `mcp:<server>:<tool>`), or a bare
    /// built-in name.
    pub id: String,
    /// Arguments with `callReason` already removed.
    pub args: Value,
    /// The model's own account of why it is making the call.
    pub reason: Option<String>,
    /// The tool's own description, for a surface that reviews the call itself.
    pub description: Option<String>,
    /// The conversation as the step that made the call sent it.
    pub messages: Arc<Vec<Message>>,
}

/// What the surface did with the request. `denied_message`, when set, is
/// what the model is told if the user says no.
#[derive(Default)]
pub struct ApprovalRequested {
    pub denied_message: Option<String>,
}

/// How a surface asks the user. The wrapper waits on `state.tool_approvals`
/// after `on_request` returns. Cancellation comes from the call's
/// `ToolContext::cancel`.
#[derive(Clone)]
pub struct ApprovalHooks {
    /// Sends the request to the client (SSE, the side-panel stream, Telegram).
    pub on_request:
        Arc<dyn Fn(ApprovalRequest) -> BoxFuture<'static, ApprovalRequested> + Send + Sync>,
    /// What the model is told on a denial when `on_request` gave no message.
    /// A surface where the user answers later says so.
    pub denied_message: Option<String>,
}

/// A call for auto mode's decision model. It can only approve: false falls
/// through to asking the user.
pub struct ReviewCall {
    pub id: String,
    pub description: Option<String>,
    pub args: Value,
    pub reason: Option<String>,
    pub messages: Arc<Vec<Message>>,
}

pub type ToolCallReviewer =
    Arc<dyn Fn(ReviewCall, CancellationToken) -> BoxFuture<'static, bool> + Send + Sync>;

/// Decides per call whether the user must be asked.
pub type NeedsApproval = Arc<dyn Fn(&Value) -> bool + Send + Sync>;

/// Wraps `tool` so every call asks the user first. The wrapped spec gains a
/// required `callReason`, which is removed before `tool` runs. A denial, a
/// timeout or a stopped turn returns a `{ denied: true, message }` result the
/// model reads, not an error.
pub fn wrap_tool_with_approval(
    _id: &str,
    _tool: Arc<dyn Tool>,
    _hooks: ApprovalHooks,
    _reviewer: Option<ToolCallReviewer>,
    _approvals: ToolApprovals,
) -> Arc<dyn Tool> {
    unimplemented!("mcp: wrap_tool_with_approval")
}

/// Asks only when `needs_approval(args)` holds at call time. With no
/// `hooks`, a call that needs approval is refused with
/// `{ needsApproval: true, message }` and never run.
pub fn wrap_tool_with_conditional_approval(
    _id: &str,
    _tool: Arc<dyn Tool>,
    _hooks: Option<ApprovalHooks>,
    _needs_approval: NeedsApproval,
    _reviewer: Option<ToolCallReviewer>,
    _approvals: ToolApprovals,
) -> Arc<dyn Tool> {
    unimplemented!("mcp: wrap_tool_with_conditional_approval")
}

/// The model-facing key for a registry id: a built-in's bare name, or
/// `mcp_<12 hex of sha256(id)>_<safe name>` cut to 64 characters.
pub fn model_tool_key(_id: &str) -> String {
    unimplemented!("mcp: model_tool_key")
}

/// A connected MCP server's tool, as chat mounts it.
#[derive(Clone)]
pub struct McpLiveTool {
    /// `mcp:<serverId>:<toolName>`.
    pub registry_id: String,
    /// The schema is the server's JSON, passed through. `callReason` is added
    /// by the approval wrapper, never by the server.
    pub tool: Arc<dyn Tool>,
}

/// Where chat gets the connected MCP tools. `McpManager` implements it; a
/// test hands `assemble_agent_toolset` its own list instead.
pub trait McpToolSource: Send + Sync {
    /// The tools of every connected server. A disconnected server's are absent.
    fn live_tools(&self) -> Vec<McpLiveTool>;
}

/// Inputs to one turn's tool set.
pub struct ToolsetOptions {
    pub session_id: String,
    pub families: Vec<ToolFamily>,
    /// `None` on a surface that can't prompt: MCP tools are left out, and a
    /// built-in that must ask is dropped.
    pub approval: Option<ApprovalHooks>,
    /// Spoken, scheduled-task or browser turn. Destructive built-ins ask on
    /// every call, and stored MCP consent is ignored.
    pub unproofread: bool,
    pub reads: Arc<UntrustedReads>,
    pub reviewer: Option<ToolCallReviewer>,
    /// Overrides `state.mcp.live_tools()`, for tests.
    pub live_tools: Option<Vec<McpLiveTool>>,
}

pub struct AgentToolset {
    pub tools: ToolSet,
    /// Model-facing key to registry id, for every MCP tool in `tools`.
    pub registry_id_by_key: HashMap<String, String>,
    /// For `GenerateOptions::active_tools`: always-on, mounted and meta
    /// tools, recomputed per step.
    pub active_tools: ActiveTools,
}

pub async fn assemble_agent_toolset(
    _state: &AppState,
    _options: ToolsetOptions,
) -> Result<AgentToolset, ApiError> {
    unimplemented!("mcp: assemble_agent_toolset")
}
