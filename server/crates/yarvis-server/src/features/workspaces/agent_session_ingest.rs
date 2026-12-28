//! Agent-session ingest, mounted at `/ingest/agent-session` outside `/api`
//! like attention-ingest, and on the same scoped token: the hooks run in the
//! session's shell, which holds only that token. A request must also carry its
//! PTY's own session token, so all a caller can do is record that a Claude
//! session in its own terminal started or ended.

use std::collections::HashMap;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use serde::Deserialize;
use uuid::Uuid;

use super::agent_sessions::{
    AgentSessionEnd, AgentSessionStart, harness_token_matches, record_agent_session_end,
    record_agent_session_start,
};
use super::service::{WorkspaceStatus, check_detail_integrity, get_workspace};
use super::session_headers::{HARNESS_TOKEN_HEADER, SESSION_KEY_HEADER, SESSION_TOKEN_HEADER};
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::attention::MAX_SESSION_KEY;
use crate::features::attention::ingest::{
    AttentionToken, session_key_belongs_to, session_token_matches,
};
use crate::features::parse_uuid;
use crate::harness::is_valid_id;

/// Claude's hook input is a few hundred bytes; this only bounds a token holder.
const MAX_BODY_BYTES: usize = 64 * 1024;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", post(ingest_route))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
}

/// The PTY id charset the core generates. Session keys are returned to the
/// chat model by `list_workspaces`, so they are held to plain identifiers.
pub fn is_valid_session_key(key: &str) -> bool {
    !key.is_empty()
        && key.chars().count() <= MAX_SESSION_KEY
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'_' | b'.' | b'/' | b'-'))
}

/// Yarvis's own values ride in the query string (the workspace baked into the
/// hook, Claude's pid, the PTY's harness), since the body is Claude's hook
/// input forwarded unchanged.
struct IngestQuery {
    workspace_id: Uuid,
    pid: i32,
    /// `None` when the terminal carries no harness (a session started by hand
    /// in a workspace pane).
    harness: Option<String>,
}

impl IngestQuery {
    fn parse(query: &HashMap<String, String>) -> Result<Self, ApiError> {
        let workspace_id = query
            .get("workspaceId")
            .and_then(|v| parse_uuid(v))
            .ok_or_else(|| ApiError::bad_request("workspaceId must be a uuid"))?;
        let pid = query
            .get("pid")
            .and_then(|v| v.trim().parse::<i64>().ok())
            .filter(|p| (1..=i64::from(i32::MAX)).contains(p))
            .ok_or_else(|| ApiError::bad_request("pid must be a positive integer"))?;
        let harness = match query.get("harness").map(String::as_str) {
            None | Some("") => None,
            Some(id) if is_valid_id(id) => Some(id.to_string()),
            Some(_) => return Err(ApiError::bad_request("harness is not a valid harness id")),
        };
        Ok(Self {
            workspace_id,
            pid: pid as i32,
            harness,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
enum HookEvent {
    SessionStart,
    SessionEnd,
}

/// The fields used from Claude Code's hook input. Everything else in it
/// (transcript path, cwd, cost estimates on a resume) is dropped.
#[derive(Debug, Deserialize)]
struct HookInput {
    hook_event_name: HookEvent,
    session_id: String,
    source: Option<String>,
    reason: Option<String>,
}

impl HookInput {
    fn parse(body: &Bytes) -> Result<Self, ApiError> {
        let input: Self =
            serde_json::from_slice(body).map_err(|e| ApiError::bad_request(e.to_string()))?;
        // Session ids reach the chat model, so they are held to plain identifiers.
        let id_ok = (1..=128).contains(&input.session_id.len())
            && input
                .session_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-');
        if !id_ok {
            return Err(ApiError::bad_request(
                "session_id must be 1 to 128 letters, digits or dashes",
            ));
        }
        let short = |v: &Option<String>| v.as_ref().is_none_or(|s| s.chars().count() <= 32);
        if !short(&input.source) || !short(&input.reason) {
            return Err(ApiError::bad_request(
                "source and reason must be at most 32 characters",
            ));
        }
        Ok(input)
    }
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
}

async fn ingest_route(
    _: AttentionToken,
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<StatusCode> {
    let query = IngestQuery::parse(&query)?;
    let session_key = header(&headers, SESSION_KEY_HEADER);
    if !is_valid_session_key(session_key) {
        return Err(ApiError::bad_request(format!(
            "missing or malformed {SESSION_KEY_HEADER}"
        )));
    }
    let signing_key = &state.session_tokens.signing_key;
    if !session_token_matches(
        signing_key,
        session_key,
        header(&headers, SESSION_TOKEN_HEADER),
    ) {
        return Err(ApiError::forbidden(
            "session token does not match the session key",
        ));
    }
    let input = HookInput::parse(&body)?;
    if let Some(harness) = &query.harness
        && !harness_token_matches(
            signing_key,
            session_key,
            harness,
            header(&headers, HARNESS_TOKEN_HEADER),
        )
    {
        return Err(ApiError::forbidden(
            "harness token does not match the session's harness",
        ));
    }
    if !session_key_belongs_to(session_key, &query.workspace_id.to_string()) {
        return Err(ApiError::bad_request(
            "session key does not belong to that workspace",
        ));
    }
    let db = state.db.pool()?;
    let exists: Option<(Uuid,)> = sqlx::query_as("SELECT id FROM workspaces WHERE id = $1")
        .bind(query.workspace_id)
        .fetch_optional(db)
        .await?;
    if exists.is_none() {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "workspace not found"));
    }

    // Compaction also reports a start, in the middle of a turn, when a
    // subagent's prompt can still be open.
    if input.source.as_deref() != Some("compact") {
        state.attention_permissions.forget_handed_back(session_key);
    }
    match input.hook_event_name {
        HookEvent::SessionStart => {
            record_agent_session_start(
                db,
                &AgentSessionStart {
                    workspace_id: query.workspace_id,
                    session_key: session_key.to_string(),
                    claude_session_id: input.session_id,
                    pid: query.pid,
                    in_foreground: state.pty.in_foreground(session_key, query.pid),
                    harness: query.harness,
                    source: input.source,
                },
            )
            .await?;
        }
        HookEvent::SessionEnd => {
            let claude_session_id = input.session_id;
            record_agent_session_end(
                db,
                &AgentSessionEnd {
                    session_key: session_key.to_string(),
                    claude_session_id: claude_session_id.clone(),
                    reason: input.reason,
                },
            )
            .await?;
            state
                .activity
                .sessions
                .remove(session_key, &claude_session_id);
            // A session that ended is when anything it planted in the clone
            // is complete, so look then rather than at the next push. In the
            // background: the hook is waiting on this answer while Claude exits.
            tokio::spawn(check_ended_session_workspace(
                state.clone(),
                query.workspace_id,
            ));
        }
    }
    Ok(StatusCode::NO_CONTENT)
}

/// The git integrity check run when a session ends, for a workspace still in
/// use. Logs rather than fails: the request has already been answered.
async fn check_ended_session_workspace(state: AppState, workspace_id: Uuid) {
    let detail = match state.db.pool() {
        Ok(db) => get_workspace(db, workspace_id).await,
        Err(e) => {
            tracing::error!("[workspaces] git integrity check after a session ended failed: {e}");
            return;
        }
    };
    match detail {
        Ok(Some(detail)) if detail.status == WorkspaceStatus::Active => {
            check_detail_integrity(&state, &detail).await;
        }
        Ok(_) => {}
        Err(e) => {
            tracing::error!("[workspaces] git integrity check after a session ended failed: {e}")
        }
    }
}
