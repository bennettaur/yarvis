//! The chat runtime calls the side panel makes: chat sessions, their
//! messages, and an agent turn. Each wraps the `features::chat` function of the
//! same name, mapped onto what the panel sends, so the panel's routes don't
//! depend on the chat module's row types.
// 0D-STUB: `chat::service` and `chat::agent::run_agent_turn` come with 0D,
// so each body is `unimplemented!` until then. Each body becomes a call to them:
// - `list_sessions`, `get_messages`: the service functions, mapped field by field;
// - `create_session`: `chat::service::create_session(db, title, false)`;
// - `start_turn`: `AgentTurnParams::new(state, model, session_id, message)` with
//   `context`, `user_metadata` `{ source: Browser }`, `cancel`, `server_names`,
//   `approval`, `model_ref` and `budget` from `get_chat_budget`, then
//   `run_agent_turn`, mapping each `AgentEvent` onto the `PanelEvent` of the same name.

use std::collections::HashMap;
use std::sync::Arc;

use futures_util::stream::BoxStream;
use serde::Serialize;
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use yarvis_db::Timestamp;
use yarvis_llm::model::LanguageModel;

use crate::AppState;
use crate::features::mcp::chat_tools::ApprovalHooks;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelSession {
    pub id: Uuid,
    pub title: Option<String>,
    pub updated_at: Timestamp,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelMessage {
    pub id: Uuid,
    /// `user`, `assistant`, `system` or `tool`.
    pub role: String,
    pub content: String,
    pub created_at: Timestamp,
}

/// Every visible chat, most recently updated first.
pub async fn list_sessions(_db: &PgPool) -> sqlx::Result<Vec<PanelSession>> {
    unimplemented!("chat: list_sessions")
}

pub async fn create_session(_db: &PgPool, _title: Option<&str>) -> sqlx::Result<PanelSession> {
    unimplemented!("chat: create_session")
}

/// A session's messages, oldest first.
pub async fn get_messages(_db: &PgPool, _session_id: Uuid) -> sqlx::Result<Vec<PanelMessage>> {
    unimplemented!("chat: get_messages")
}

/// One side-panel turn, with the model the route already resolved.
pub struct PanelTurn {
    pub model: Arc<dyn LanguageModel>,
    pub provider: String,
    pub model_id: String,
    pub session_id: Uuid,
    pub message: String,
    /// The tab beside the panel (`describe_tab`), sent as screen context.
    pub context: Option<String>,
    pub server_names: HashMap<String, String>,
    pub approval: ApprovalHooks,
    pub cancel: CancellationToken,
}

/// What the panel is sent of a turn, one SSE event each. Tool results stay
/// out: a page's text can be most of a native message's 1 MiB, and the panel
/// only shows tool names.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PanelEvent {
    Delta {
        text: String,
    },
    ToolCall {
        id: String,
        name: String,
    },
    ToolResult {
        id: String,
        status: String,
    },
    Attention {
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    Error {
        message: String,
    },
    Done,
    /// Written by the approval hook, not by the turn's own events.
    ToolApprovalRequest {
        id: String,
        name: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        server: Option<String>,
        args: String,
    },
}

/// Starts the turn. Dropping the stream stops it, as the user pressing Stop does.
pub async fn start_turn(
    _state: &AppState,
    _turn: PanelTurn,
) -> Result<BoxStream<'static, PanelEvent>, crate::error::ApiError> {
    unimplemented!("chat: run_agent_turn")
}
