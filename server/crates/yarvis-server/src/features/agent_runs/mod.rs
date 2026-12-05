//! Headless Claude Code, OpenCode and Pi runs that viewers follow live.
//! Ported from `sidecar/src/agentRuns/`.
//!
//! Reading and stopping runs. Starting one is each feature's own route, since
//! what to run and against what is the feature's business; these routes are
//! the same for every kind.

pub mod opencode_catalog;
pub mod service;
pub mod state;

pub use state::State;

use std::convert::Infallible;
use std::time::Duration;

use axum::extract::{Path, State as AxumState};
use axum::http::StatusCode;
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::Stream;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::{QueryPairs, parse_uuid};

/// How often an idle event stream sends a ping. A run can think for minutes
/// between events, and an idle connection is closed by a proxy well before that ends.
const HEARTBEAT: Duration = Duration::from_secs(25);

/// `/api/sidecar/api/agent-runs`.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(list_route))
        .route("/{id}", get(get_route))
        .route("/{id}/events", get(events_route))
        .route("/{id}/cancel", post(cancel_route))
}

fn run_id(raw: &str) -> ApiResult<Uuid> {
    parse_uuid(raw).ok_or_else(|| ApiError::bad_request("invalid run id"))
}

/// `?kind=` (up to 100 chars), `?target=` (up to 500) and `?limit=` (1 to 100, default 20).
async fn list_route(
    AxumState(state): AxumState<AppState>,
    query: QueryPairs,
) -> ApiResult<Json<Vec<service::AgentRunSummary>>> {
    let pool = state.db.pool()?;
    let text = |key: &str, max: usize| match query.get(key) {
        None => Ok(None),
        Some(value) if !value.is_empty() && value.chars().count() <= max => Ok(Some(value)),
        Some(_) => Err(ApiError::bad_request(format!("invalid {key}"))),
    };
    let kind = text("kind", 100)?;
    let target = text("target", 500)?;
    let limit = match query.get("limit") {
        None => 20,
        Some(raw) => match raw.trim().parse::<i64>() {
            Ok(n) if (1..=100).contains(&n) => n,
            _ => return Err(ApiError::bad_request("invalid limit")),
        },
    };
    Ok(Json(
        service::list_agent_runs(pool, kind, target, limit).await?,
    ))
}

async fn get_route(
    AxumState(state): AxumState<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let id = run_id(&id)?;
    let pool = state.db.pool()?;
    let run = service::get_agent_run_summary(pool, id)
        .await?
        .ok_or_else(ApiError::not_found)?;
    let mut body = serde_json::to_value(run).map_err(ApiError::internal)?;
    body["live"] = json!(state.agent_runs.registry.is_live(&id.to_string()));
    Ok(Json(body))
}

fn frame(event: &impl serde::Serialize) -> Event {
    Event::default().data(serde_json::to_string(event).unwrap_or_default())
}

/// Streams a run's events as SSE: what it has done so far, then what it does
/// next, ending with a `done` event. A finished run replays its stored
/// events. `{"type":"ping"}` frames keep an idle connection open and carry
/// nothing. Closing the stream stops following; the run carries on.
async fn events_route(
    AxumState(state): AxumState<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    let id = run_id(&id)?;
    let key = id.to_string();
    let pool = state.db.pool()?.clone();
    let registry = state.agent_runs.registry.clone();
    let live = if registry.is_live(&key) {
        registry.follow(&key)
    } else {
        None
    };
    let frames: Box<dyn Stream<Item = Event> + Send + Unpin> = match live {
        Some(rx) => Box::new(Box::pin(futures_util::stream::unfold(
            rx,
            |mut rx| async move {
                let frame = match tokio::time::timeout(HEARTBEAT, rx.recv()).await {
                    Ok(Some(event)) => frame(&event),
                    Ok(None) => return None,
                    Err(_) => frame(&json!({ "type": "ping" })),
                };
                Some((frame, rx))
            },
        ))),
        // Not live here: it finished, or it belongs to another instance.
        // Checked before the stream opens so a wrong id is a 404, not an empty stream.
        None => {
            let stored = service::get_agent_run_events(&pool, id)
                .await?
                .ok_or_else(ApiError::not_found)?;
            let mut frames: Vec<Event> = stored.events.iter().map(frame).collect();
            if stored.status == "running" {
                frames.push(frame(&json!({
                    "type": "error",
                    "message": "this run is in progress in another Yarvis instance and can't be followed here",
                })));
            }
            Box::new(futures_util::stream::iter(frames))
        }
    };
    let stream = futures_util::StreamExt::map(frames, Ok::<_, Infallible>);
    Ok(Sse::new(stream).into_response())
}

async fn cancel_route(
    AxumState(state): AxumState<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    let id = run_id(&id)?;
    if state.agent_runs.registry.cancel(&id.to_string()) {
        return Ok((StatusCode::ACCEPTED, Json(json!({ "cancelling": true }))).into_response());
    }
    let pool = state.db.pool()?;
    let run = service::get_agent_run_summary(pool, id)
        .await?
        .ok_or_else(ApiError::not_found)?;
    Err(ApiError::conflict(if run.status == "running" {
        "this run is in progress in another Yarvis instance"
    } else {
        "this run has already finished"
    }))
}
