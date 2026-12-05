//! The relay's side of the channel, mounted at `/ingest/channel` outside
//! `/api`. Like the agent-session hooks, a request needs the scoped ingest
//! token and its PTY's own session token, so a relay can only read the
//! messages meant for the terminal it runs in and answer as that terminal.
//! Ported from `sidecar/src/channel/routes.ts`.

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, FromRequestParts, State};
use axum::http::StatusCode;
use axum::http::request::Parts;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};

use super::protocol::{RELAY_ID_HEADER, RELAY_PID_HEADER};
use super::state::RelayIdentity;
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::attention::ingest::{
    IngestToken, SESSION_KEY_HEADER, SESSION_TOKEN_HEADER, session_token_matches,
};
use crate::features::parse_uuid;
use crate::features::workspaces::agent_session_ingest::is_valid_session_key;

/// Longest reply a session can post; the agent reads it back into a prompt.
pub const MAX_REPLY_CHARS: usize = 8_000;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/next", get(next_route))
        .route("/reply", post(reply_route))
        // Room for a maximum-length reply in UTF-8 (up to 4 bytes a character).
        .layer(DefaultBodyLimit::max(MAX_REPLY_CHARS * 4))
}

/// The terminal a relay request comes from, and the relay making it.
struct RelayRequest {
    session_key: String,
    relay: RelayIdentity,
}

impl FromRequestParts<AppState> for RelayRequest {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        IngestToken::from_request_parts(parts, state).await?;
        let header = |name: &str| {
            parts
                .headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string()
        };
        let session_key = header(SESSION_KEY_HEADER);
        if !is_valid_session_key(&session_key) {
            return Err(ApiError::bad_request(format!(
                "missing or malformed {SESSION_KEY_HEADER}"
            )));
        }
        if !session_token_matches(
            &state.session_tokens.signing_key,
            &session_key,
            &header(SESSION_TOKEN_HEADER),
        ) {
            return Err(ApiError::forbidden(
                "session token does not match the session key",
            ));
        }
        let relay_id = parse_uuid(&header(RELAY_ID_HEADER));
        // A pid is a 32-bit signed integer.
        let pid = header(RELAY_PID_HEADER)
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|p| (1..=i32::MAX as u32).contains(p));
        let (Some(relay_id), Some(pid)) = (relay_id, pid) else {
            return Err(ApiError::bad_request("missing or malformed relay headers"));
        };
        Ok(Self {
            session_key,
            relay: RelayIdentity {
                relay_id: relay_id.to_string(),
                pid,
            },
        })
    }
}

async fn next_route(
    request: RelayRequest,
    State(state): State<AppState>,
) -> ApiResult<Json<Value>> {
    let Some(poll) = state.channel.next(&request.session_key, &request.relay) else {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "another relay owns this terminal's channel",
        ));
    };
    // A client that disconnects drops this future, and with it the poll.
    Ok(Json(json!({ "messages": poll.wait().await })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReplyBody {
    message_id: String,
    text: String,
}

async fn reply_route(
    request: RelayRequest,
    State(state): State<AppState>,
    body: Bytes,
) -> ApiResult<StatusCode> {
    let body: ReplyBody =
        serde_json::from_slice(&body).map_err(|e| ApiError::bad_request(e.to_string()))?;
    let Some(message_id) = parse_uuid(&body.message_id) else {
        return Err(ApiError::bad_request("messageId must be a uuid"));
    };
    let chars = body.text.chars().count();
    if chars == 0 || chars > MAX_REPLY_CHARS {
        return Err(ApiError::bad_request(format!(
            "text must be 1 to {MAX_REPLY_CHARS} characters"
        )));
    }
    let recorded = state.channel.record_reply(
        &request.session_key,
        &request.relay.relay_id,
        &message_id.to_string(),
        &body.text,
    );
    if !recorded {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "no message with that id was sent to this session",
        ));
    }
    Ok(StatusCode::NO_CONTENT)
}
