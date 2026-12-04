//! The attention stream's read and mutate routes, under `/api/attention`.
//! `GET /` hydrates the list, `GET /stream` delivers live deltas over SSE,
//! `PATCH /{id}` moves an item through its lifecycle, and `POST /clear` does
//! the same for every pending item in a scope.
//!
//! Still in the sidecar: `/ingest/*` (Claude Code hooks call it on the
//! sidecar's port with the scoped attention token) and
//! `/api/attention/permissions`, which shares in-memory state with
//! `/ingest/permission`. `crate::app` routes that path to the proxy.

pub mod category;
pub mod hub;
pub mod ingest;
pub mod nav_target;
pub mod permissions;
pub mod raise;
pub mod service;
pub mod tools;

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
        .route("/{id}", patch(patch_route))
}

/// `?status=` filters; an unknown status lists everything, as the sidecar did.
async fn list_route(
    State(state): State<AppState>,
    query: QueryPairs,
) -> ApiResult<Json<Vec<AttentionItem>>> {
    let options = ListAttention {
        status: query.get("status").and_then(AttentionStatus::parse),
        ..ListAttention::default()
    };
    Ok(Json(list_attention(state.db.pool()?, &options).await?))
}

/// Forward only: no replay. The stream ends whenever this client may have
/// missed a frame, and clients re-read `GET /` when they reconnect.
async fn stream_route(
    State(state): State<AppState>,
) -> ApiResult<Sse<impl Stream<Item = Result<Event, Infallible>>>> {
    state.db.pool()?;
    let rx = state.attention.subscribe(&state.db_notify, &state.db).await;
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
    // A malformed id names no item. The sidecar let it reach Postgres and
    // answered 500.
    let id = parse_uuid(&id).ok_or_else(ApiError::not_found)?;
    update_attention_status(state.db.pool()?, id, body.status.into())
        .await?
        .map(Json)
        .ok_or_else(ApiError::not_found)
}
