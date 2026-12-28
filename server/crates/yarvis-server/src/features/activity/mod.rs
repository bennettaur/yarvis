//! What agent sessions and chat turns are doing right now, for the Agent
//! Field page and the live session list.

pub mod classify;
pub mod sessions;
pub mod state;
pub mod turn;

use std::convert::Infallible;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use futures_util::Stream;
use serde_json::json;
use tokio::sync::broadcast::error::RecvError;
use uuid::Uuid;

pub use state::{ActivityEvent, ActivityHub, ActivityOrigin, ActivityType, clip_label};
pub use turn::TurnActivity;

use crate::AppState;
use crate::error::ApiError;
use crate::features::attention::MAX_SESSION_KEY;
use crate::features::attention::ingest::{
    IngestToken, SESSION_KEY_HEADER, SESSION_TOKEN_HEADER, session_key_belongs_to,
    session_token_matches,
};
use crate::features::{QueryPairs, is_uuid, read_body};
use classify::{ClaudeHook, from_claude_hook};

/// A PreToolUse body carries the tool's whole input, so a Write of a big file
/// is big. Only a few fields are read; a body past this is refused and that
/// one event is skipped.
const MAX_BODY_BYTES: usize = 1024 * 1024;

/// Heartbeat interval so an idle stream isn't dropped.
const HEARTBEAT: Duration = Duration::from_secs(15);

/// `/api/sidecar/api/activity`, behind the device token.
pub fn router() -> Router<AppState> {
    Router::new().route("/stream", get(stream_route))
}

/// `/ingest/activity`, outside `/api` like the other session hooks, on the
/// scoped attention token plus the PTY's own session token. All a caller can
/// do is put an event for its own workspace on the Agent Field page, and
/// change what the live session list says about its own terminal.
pub fn ingest_router() -> Router<AppState> {
    Router::new().route("/", post(ingest_route))
}

fn ping() -> Event {
    Event::default().data(json!({ "type": "ping" }).to_string())
}

/// Purely forward: the page draws only what is happening now.
async fn stream_route(
    State(state): State<AppState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let rx = state.activity.subscribe();
    // The client counts the stream as live from its first frame, so send one now.
    let first = futures_util::stream::once(async { Ok(ping()) });
    let frames = futures_util::stream::unfold(rx, |mut rx| async move {
        loop {
            let frame = match tokio::time::timeout(HEARTBEAT, rx.recv()).await {
                Ok(Ok(event)) => {
                    Event::default().data(json!({ "type": "event", "event": event }).to_string())
                }
                // A stalled reader skips the oldest events.
                Ok(Err(RecvError::Lagged(_))) => continue,
                Ok(Err(RecvError::Closed)) => return None,
                Err(_) => ping(),
            };
            return Some((Ok(frame), rx));
        }
    });
    Sse::new(futures_util::StreamExt::chain(first, frames))
}

async fn workspace_name(state: &AppState, workspace_id: Uuid) -> Option<String> {
    if let Some(name) = state.activity.cached_name(workspace_id) {
        return Some(name);
    }
    let db = state.db.pool().ok()?;
    // A failed lookup isn't cached, and must not drop the event: it falls
    // back to a generic name.
    let name: String = sqlx::query_scalar("SELECT name FROM workspaces WHERE id = $1")
        .bind(workspace_id)
        .fetch_optional(db)
        .await
        .ok()
        .flatten()?;
    state.activity.remember_name(workspace_id, name.clone());
    Some(name)
}

async fn ingest_route(
    _: IngestToken,
    State(state): State<AppState>,
    query: QueryPairs,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let too_large = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<usize>().ok())
        .is_some_and(|len| len > MAX_BODY_BYTES);
    if too_large {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Some(workspace_id) = query
        .get("workspaceId")
        .filter(|id| is_uuid(id))
        .and_then(|id| Uuid::parse_str(id).ok())
    else {
        return ApiError::bad_request("workspaceId must be a uuid").into_response();
    };
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    let session_key = header(SESSION_KEY_HEADER).unwrap_or_default();
    let key_len = session_key.chars().count();
    if key_len == 0 || key_len > MAX_SESSION_KEY {
        return ApiError::bad_request(format!("missing or malformed {SESSION_KEY_HEADER}"))
            .into_response();
    }
    let token = header(SESSION_TOKEN_HEADER).unwrap_or_default();
    if !session_token_matches(&state.session_tokens.signing_key, session_key, token) {
        return ApiError::forbidden("session token does not match the session key").into_response();
    }
    if !session_key_belongs_to(session_key, &workspace_id.to_string()) {
        return ApiError::bad_request("session key does not belong to that workspace")
            .into_response();
    }
    let body = match read_body(body, MAX_BODY_BYTES, "too large").await {
        Ok(body) => body,
        Err(e) if e.status == StatusCode::PAYLOAD_TOO_LARGE => {
            return StatusCode::PAYLOAD_TOO_LARGE.into_response();
        }
        Err(e) => return e.into_response(),
    };
    let hook = match ClaudeHook::parse(&body) {
        Ok(hook) => hook,
        Err(e) => return ApiError::bad_request(e).into_response(),
    };
    // Claude Code also sends its idle notification while a permission prompt
    // sits unanswered. The turn isn't over then: it carries on once answered.
    let permissions = &state.attention_permissions;
    if hook.is_failed_turn_end() {
        permissions.forget_handed_back(session_key);
    }
    if !(hook.is_idle_prompt() && permissions.waiting_sessions().contains(session_key)) {
        state.activity.sessions.apply(session_key, &hook);
    }
    // Nobody is watching the page, so skip the lookup.
    if !state.activity.has_subscribers() {
        return StatusCode::NO_CONTENT.into_response();
    }
    let name = workspace_name(&state, workspace_id).await;
    if let Some(event) = from_claude_hook(&hook, name.as_deref().unwrap_or("claude")) {
        state.activity.publish(event);
    }
    StatusCode::NO_CONTENT.into_response()
}
