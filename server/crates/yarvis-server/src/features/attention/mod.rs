//! The attention stream's read and mutate routes, under `/api/attention`.
//! `GET /` hydrates the list, `GET /stream` delivers live deltas over SSE,
//! `PATCH /{id}` moves an item through its lifecycle, and `POST /clear` does
//! the same for every pending item in a scope. `GET /permissions` and
//! `POST /permissions/{id}` list and answer the permission prompts sessions
//! hold open on `/ingest/permission` ([`ingest`]).

pub mod category;
pub mod hub;
pub mod ingest;
pub mod nav_target;
pub mod permissions;
pub mod raise;
pub mod service;
pub mod tools;
pub mod triage;

use std::convert::Infallible;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::response::sse::{Event, Sse};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use futures_util::Stream;
use serde::Deserialize;
use tokio::sync::broadcast::error::RecvError;

pub use hub::{AttentionHub, HubMessage};
pub use service::*;

use super::{Patch, QueryPairs, json_body, parse_uuid};
use crate::AppState;
use crate::error::{ApiError, ApiResult};

/// Bounds what a client can name as a scope, as the ingest route bounds
/// what a hook can store.
pub const MAX_SESSION_KEY: usize = 256;

/// So proxies and keep-alive timers don't drop an idle stream.
const HEARTBEAT: Duration = Duration::from_secs(25);

const PING: &str = r#"{"type":"ping"}"#;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(list_route))
        .route("/stream", get(stream_route))
        .route("/clear", post(clear_route))
        .route("/permissions", get(list_permissions_route))
        .route("/permissions/{id}", post(decide_permission_route))
        .route("/{id}", patch(patch_route))
}

/// `?status=` filters; an unknown status lists everything.
async fn list_route(
    State(state): State<AppState>,
    query: QueryPairs,
) -> ApiResult<Json<Vec<AttentionItem>>> {
    let options = ListAttention {
        status: query.get("status").and_then(AttentionStatus::parse),
        ..ListAttention::default()
    };
    // Read before the rows too: a decision that lands in between would leave
    // an item that is about to be quieted looking settled.
    let deciding = state.attention.deciding();
    let mut items = list_attention(state.db.pool()?, &options).await?;
    state.attention.mark_deciding(&mut items);
    for item in &mut items {
        item.deciding |= deciding.contains(&item.id);
    }
    Ok(Json(items))
}

/// Forward only: no replay. The stream ends whenever this client may have
/// missed a frame, and clients re-read `GET /` when they reconnect.
async fn stream_route(
    State(state): State<AppState>,
) -> ApiResult<Sse<impl Stream<Item = Result<Event, Infallible>>>> {
    state.db.pool()?;
    let rx = state.attention.subscribe(&state).await;
    let frames = futures_util::stream::unfold(rx, |mut rx| async move {
        let data = match tokio::time::timeout(HEARTBEAT, rx.recv()).await {
            Ok(Ok(HubMessage::Frame(frame))) => Event::default().data(&*frame),
            // This client may have missed a frame: end, so it re-reads.
            Ok(Ok(HubMessage::Reset) | Err(RecvError::Lagged(_) | RecvError::Closed)) => {
                return None;
            }
            Err(_) => Event::default().data(PING),
        };
        Some((Ok(data), rx))
    });
    Ok(Sse::new(frames))
}

/// The statuses a client may move an item to; `pending` is only ever set by
/// a producer.
#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum ClearedStatus {
    Read,
    Resolved,
    Dismissed,
}

impl From<ClearedStatus> for AttentionStatus {
    fn from(status: ClearedStatus) -> Self {
        match status {
            ClearedStatus::Read => Self::Read,
            ClearedStatus::Resolved => Self::Resolved,
            ClearedStatus::Dismissed => Self::Dismissed,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClearBody {
    // `Patch` so a `null` is refused, as zod's `.optional()` did.
    #[serde(default)]
    session_key: Patch<String>,
    #[serde(default)]
    workspace_id: Patch<String>,
    status: ClearedStatus,
}

/// Exactly one scope field. An empty scope would clear the whole stream, and
/// both at once would read as an intersection while the query does a union.
async fn clear_route(
    State(state): State<AppState>,
    body: Bytes,
) -> ApiResult<Json<Vec<AttentionItem>>> {
    let body: ClearBody = json_body(&body)?;
    let session_key = match body.session_key {
        Patch::Absent => None,
        Patch::Null => return Err(ApiError::bad_request("sessionKey must be a string")),
        Patch::Value(key) => {
            let len = key.chars().count();
            if len == 0 || len > MAX_SESSION_KEY {
                return Err(ApiError::bad_request(format!(
                    "sessionKey must be 1 to {MAX_SESSION_KEY} characters"
                )));
            }
            Some(key)
        }
    };
    let workspace_id = match body.workspace_id {
        Patch::Absent => None,
        Patch::Null => return Err(ApiError::bad_request("workspaceId must be a uuid")),
        Patch::Value(raw) => Some(
            parse_uuid(&raw).ok_or_else(|| ApiError::bad_request("workspaceId must be a uuid"))?,
        ),
    };
    if session_key.is_some() == workspace_id.is_some() {
        return Err(ApiError::bad_request(
            "exactly one of sessionKey or workspaceId is required",
        ));
    }
    let scope = AttentionScope {
        session_key: session_key.as_deref(),
        workspace_id,
    };
    let rows = clear_attention_scope(state.db.pool()?, scope, body.status.into()).await?;
    Ok(Json(rows))
}

/// Permission requests still waiting on this server, oldest first,
/// optionally for one session.
async fn list_permissions_route(
    State(state): State<AppState>,
    query: QueryPairs,
) -> Json<Vec<permissions::PermissionRequestInfo>> {
    let session_key = query.get("sessionKey").filter(|k| !k.is_empty());
    Json(state.attention_permissions.list(session_key))
}

/// What the user chose for a prompt. `answer` replies to an
/// `AskUserQuestion` prompt, keyed by each question's text.
#[derive(Deserialize)]
#[serde(tag = "behavior", rename_all = "lowercase")]
enum DecisionBody {
    Allow,
    Answer {
        // Keys aren't capped: each must equal one of the prompt's own
        // question texts.
        answers: std::collections::BTreeMap<String, String>,
    },
    Deny {
        #[serde(default)]
        message: Option<String>,
    },
    Terminal,
}

/// Longest answer or denial message, after trimming.
const MAX_DECISION_TEXT: usize = 4_000;

async fn decide_permission_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<Json<serde_json::Value>> {
    use permissions::{AnswerOutcome, PermissionDecision};
    let gone = || ApiError::new(axum::http::StatusCode::GONE, "no longer waiting");
    let store = &state.attention_permissions;
    let decision = match json_body::<DecisionBody>(&body)? {
        DecisionBody::Answer { answers } => {
            let mut trimmed = serde_json::Map::new();
            for (question, answer) in answers {
                let answer = answer.trim();
                let len = answer.chars().count();
                if len == 0 || len > MAX_DECISION_TEXT {
                    return Err(ApiError::bad_request(format!(
                        "each answer must be 1 to {MAX_DECISION_TEXT} characters"
                    )));
                }
                trimmed.insert(question, answer.into());
            }
            return match store.answer_question(&id, trimmed) {
                AnswerOutcome::Answered => Ok(Json(serde_json::json!({ "ok": true }))),
                AnswerOutcome::Gone => Err(gone()),
                AnswerOutcome::Mismatch => Err(ApiError::bad_request(
                    "answers don't match the prompt's questions",
                )),
            };
        }
        DecisionBody::Allow => PermissionDecision::Allow {
            updated_input: None,
        },
        DecisionBody::Deny { message } => {
            let message = message.map(|m| m.trim().to_string());
            if message
                .as_ref()
                .is_some_and(|m| m.chars().count() > MAX_DECISION_TEXT)
            {
                return Err(ApiError::bad_request(format!(
                    "message must be at most {MAX_DECISION_TEXT} characters"
                )));
            }
            PermissionDecision::Deny { message }
        }
        DecisionBody::Terminal => PermissionDecision::Terminal,
    };
    if !store.decide(&id, decision) {
        return Err(gone());
    }
    Ok(Json(serde_json::json!({ "ok": true })))
}

#[derive(Deserialize)]
struct PatchBody {
    status: ClearedStatus,
}

async fn patch_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<Json<AttentionItem>> {
    let body: PatchBody = json_body(&body)?;
    // A malformed id names no item, so it never reaches Postgres.
    let id = parse_uuid(&id).ok_or_else(ApiError::not_found)?;
    update_attention_status(state.db.pool()?, id, body.status.into())
        .await?
        .map(Json)
        .ok_or_else(ApiError::not_found)
}
