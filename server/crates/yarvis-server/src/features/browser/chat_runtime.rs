//! The chat runtime calls the side panel makes: chat sessions, their
//! messages, and an agent turn. Each wraps a `features::chat` function and
//! maps it onto what the panel is sent, so the panel's routes don't depend on
//! the chat module's row types.

use std::collections::HashMap;
use std::sync::Arc;

use futures_util::StreamExt;
use futures_util::stream::BoxStream;
use serde::Serialize;
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use yarvis_db::Timestamp;
use yarvis_llm::model::LanguageModel;
use yarvis_llm::registry::ProviderContext;

use crate::AppState;
use crate::features::chat::agent::{AgentEvent, AgentTurnParams, run_agent_turn};
use crate::features::chat::config::ChatConfig;
use crate::features::chat::service::{self, ChatSession, Role};
use crate::features::chat::types::{ChatMessageMetadata, MessageSource, ToolActivityStatus};
use crate::features::mcp::chat_tools::{ApprovalHooks, ToolReviewOutcome};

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
    pub role: Role,
    pub content: String,
    /// The assistant's own note to itself, though its role is the user's.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub scheduled_task: bool,
    pub created_at: Timestamp,
}

impl From<ChatSession> for PanelSession {
    fn from(session: ChatSession) -> Self {
        Self {
            id: session.id,
            title: session.title,
            updated_at: session.updated_at,
        }
    }
}

/// Every visible chat, most recently updated first.
pub async fn list_sessions(db: &PgPool) -> sqlx::Result<Vec<PanelSession>> {
    let sessions = service::list_sessions(db).await?;
    Ok(sessions.into_iter().map(PanelSession::from).collect())
}

pub async fn create_session(db: &PgPool, title: Option<&str>) -> sqlx::Result<PanelSession> {
    Ok(service::create_session(db, title, false).await?.into())
}

/// A session's messages, oldest first.
pub async fn get_messages(db: &PgPool, session_id: Uuid) -> sqlx::Result<Vec<PanelMessage>> {
    let messages = service::get_messages(db, session_id).await?;
    Ok(messages
        .into_iter()
        .map(|m| PanelMessage {
            id: m.id,
            scheduled_task: m.metadata().and_then(|meta| meta.source)
                == Some(MessageSource::ScheduledTask),
            role: m.role,
            content: m.content,
            created_at: m.created_at,
        })
        .collect())
}

/// One side-panel turn, with the model the route already resolved.
pub struct PanelTurn {
    pub model: Arc<dyn LanguageModel>,
    pub budget: ChatConfig,
    pub session_id: Uuid,
    pub message: String,
    /// `Browser` for a typed message, `Meeting` for captured speech. Either
    /// marks the turn as unreviewed, since it carries other people's words.
    pub source: MessageSource,
    /// The tab beside the panel (`describe_tab`), sent as screen context.
    pub context: Option<String>,
    pub server_names: HashMap<String, String>,
    pub approval: ApprovalHooks,
    /// For the decision model, whose verdict is shown with each approval.
    pub provider_ctx: Option<Arc<ProviderContext>>,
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
        status: ToolActivityStatus,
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
        /// The workspace a send is addressed to.
        #[serde(skip_serializing_if = "Option::is_none")]
        workspace: Option<String>,
        #[serde(rename = "decisionReview", skip_serializing_if = "Option::is_none")]
        decision_review: Option<ToolReviewOutcome>,
    },
}

/// Starts the turn. Dropping the stream stops it, as the user pressing Stop does.
pub fn start_turn(state: &AppState, turn: PanelTurn) -> BoxStream<'static, PanelEvent> {
    let mut params = AgentTurnParams::new(state.clone(), turn.model, turn.session_id, turn.message);
    params.context = turn.context;
    params.user_metadata = Some(ChatMessageMetadata {
        source: Some(turn.source),
        ..ChatMessageMetadata::default()
    });
    params.server_names = turn.server_names;
    params.approval = Some(turn.approval);
    params.provider_ctx = turn.provider_ctx;
    params.cancel = turn.cancel;
    params.budget = turn.budget;
    run_agent_turn(params)
        .filter_map(|event| std::future::ready(panel_event(event)))
        .boxed()
}

/// `None` for what the panel doesn't show.
fn panel_event(event: AgentEvent) -> Option<PanelEvent> {
    Some(match event {
        AgentEvent::Delta { text } => PanelEvent::Delta { text },
        AgentEvent::ToolCall { id, name, .. } => PanelEvent::ToolCall { id, name },
        AgentEvent::ToolResult { id, status, .. } => PanelEvent::ToolResult { id, status },
        AgentEvent::Attention { reason } => PanelEvent::Attention { reason },
        AgentEvent::Error { message, .. } => PanelEvent::Error { message },
        AgentEvent::Done { .. } => PanelEvent::Done,
        AgentEvent::Reasoning { .. } => return None,
    })
}
