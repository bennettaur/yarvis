//! `/api/sidecar/api/factory`.

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use super::config::{FactoryConfig, get_factory_config, save_factory_config};
use super::engine::tick_soon;
use super::notes::{NoteError, NoteOutcome, add_note};
use super::queue::{QueueError, QueueTicket, abandon_run, pause_run, queue_ticket};
use super::requests::{Answer, AnswerError, answer_request, open_requests, run_requests};
use super::store::{Direction, get_run, get_run_detail, list_events, list_runs, move_run};
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::{json_body, parse_uuid};

/// Finished runs the list shows below the live ones.
const FINISHED_SHOWN: i64 = 20;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/runs", get(list_route).post(enqueue_route))
        .route("/runs/{id}", get(detail_route))
        .route("/runs/{id}/events", get(events_route))
        .route("/runs/{id}/cancel", post(cancel_route))
        .route("/runs/{id}/move", post(move_route))
        .route("/runs/{id}/pause", post(pause_route))
        .route("/runs/{id}/resume", post(resume_route))
        .route("/runs/{id}/notes", post(note_route))
        .route("/requests", get(requests_route))
        .route("/requests/{id}/answer", post(answer_route))
        .route("/config", get(get_config_route).put(put_config_route))
}

fn run_id(raw: &str) -> ApiResult<Uuid> {
    parse_uuid(raw).ok_or_else(|| ApiError::bad_request("invalid id"))
}

async fn list_route(State(state): State<AppState>) -> ApiResult<Response> {
    let runs = list_runs(state.db.pool()?, FINISHED_SHOWN).await?;
    Ok(Json(json!({ "runs": runs })).into_response())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EnqueueBody {
    line_id: String,
    repo_id: String,
    number: i64,
    /// The line's priority when left out.
    priority: Option<i32>,
}

/// Queues a GitHub issue on a line ([`queue_ticket`]).
async fn enqueue_route(State(state): State<AppState>, body: Bytes) -> ApiResult<Response> {
    let input: EnqueueBody = json_body(&body)?;
    let repo_id =
        parse_uuid(&input.repo_id).ok_or_else(|| ApiError::bad_request("invalid repoId"))?;
    // Out of range reads as not positive, which queue_ticket refuses.
    let number = i32::try_from(input.number).unwrap_or(-1);
    let run = queue_ticket(
        &state,
        QueueTicket {
            line_id: &input.line_id,
            repo_id,
            number,
            priority: input.priority,
        },
    )
    .await
    .map_err(|e| match e {
        QueueError::Refused(why) => ApiError::bad_request(why),
        QueueError::AlreadyQueued(why) => ApiError::conflict(why),
        QueueError::Internal(why) => ApiError::internal(why),
    })?;
    Ok(Json(json!({ "run": run })).into_response())
}

/// One run for its page: the run with its steps and reviews, its events,
/// and every request it made.
async fn detail_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    let db = state.db.pool()?;
    let id = run_id(&id)?;
    let Some(run) = get_run_detail(db, id).await? else {
        return Err(ApiError::not_found());
    };
    let events = list_events(db, id).await?;
    let requests = run_requests(db, id).await?;
    Ok(Json(json!({ "run": run, "events": events, "requests": requests })).into_response())
}

async fn events_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    let db = state.db.pool()?;
    let id = run_id(&id)?;
    if get_run(db, id).await?.is_none() {
        return Err(ApiError::not_found());
    }
    let events = list_events(db, id).await?;
    Ok(Json(json!({ "events": events })).into_response())
}

async fn cancel_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    let id = run_id(&id)?;
    if !abandon_run(&state, id).await? {
        return Err(ApiError::conflict("not found, or already finished"));
    }
    Ok(Json(json!({ "ok": true })).into_response())
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum MoveDirection {
    Up,
    Down,
}

#[derive(Deserialize)]
struct MoveBody {
    direction: MoveDirection,
}

async fn move_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<Response> {
    let db = state.db.pool()?;
    let id = run_id(&id)?;
    let input: MoveBody = json_body(&body)?;
    let direction = match input.direction {
        MoveDirection::Up => Direction::Up,
        MoveDirection::Down => Direction::Down,
    };
    let moved = move_run(db, id, direction).await?;
    Ok(Json(json!({ "moved": moved })).into_response())
}

async fn pause_route(State(state): State<AppState>, Path(id): Path<String>) -> ApiResult<Response> {
    set_paused_route(&state, &id, true).await
}

async fn resume_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    set_paused_route(&state, &id, false).await
}

async fn set_paused_route(state: &AppState, id: &str, paused: bool) -> ApiResult<Response> {
    let id = run_id(id)?;
    if !pause_run(state, id, paused).await? {
        let already = if paused { "paused" } else { "running" };
        return Err(ApiError::conflict(format!(
            "not found, finished or shipping, or already {already}"
        )));
    }
    Ok(Json(json!({ "ok": true })).into_response())
}

#[derive(Deserialize)]
struct NoteBody {
    text: String,
}

async fn note_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<Response> {
    let id = run_id(&id)?;
    let input: NoteBody = json_body(&body)?;
    let delivered = match add_note(&state, id, &input.text).await {
        Ok(outcome) => outcome == NoteOutcome::Delivered,
        Err(NoteError::Refused(reason)) => return Err(ApiError::bad_request(reason)),
        Err(NoteError::Db(e)) => return Err(e.into()),
    };
    Ok(Json(json!({ "ok": true, "delivered": delivered })).into_response())
}

async fn get_config_route(State(state): State<AppState>) -> ApiResult<Json<FactoryConfig>> {
    get_factory_config(&state)
        .await
        .map(Json)
        .map_err(ApiError::internal)
}

async fn put_config_route(
    State(state): State<AppState>,
    body: Bytes,
) -> ApiResult<Json<FactoryConfig>> {
    let input: FactoryConfig = json_body(&body)?;
    input.validate().map_err(ApiError::bad_request)?;
    let saved = save_factory_config(&state, input).await?;
    tick_soon(&state);
    Ok(Json(saved))
}

/// The requests waiting on the user, oldest first.
async fn requests_route(State(state): State<AppState>) -> ApiResult<Response> {
    let requests = open_requests(state.db.pool()?).await?;
    Ok(Json(json!({ "requests": requests })).into_response())
}

#[derive(Deserialize)]
struct AnswerBody {
    /// One of the request's option labels.
    choice: Option<String>,
    /// The user's own words.
    answer: Option<String>,
}

/// Answers a request and unblocks what it held up. Answering takes the same
/// scope as answering an agent's question.
async fn answer_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<Response> {
    let id = run_id(&id)?;
    let input: AnswerBody = json_body(&body)?;
    let answered = answer_request(
        &state,
        id,
        Answer {
            choice: input.choice,
            text: input.answer,
        },
    )
    .await
    .map_err(|e| match e {
        AnswerError::NotFound => ApiError::not_found(),
        AnswerError::Closed => ApiError::conflict("that request was already answered"),
        AnswerError::Invalid(message) => ApiError::bad_request(message),
        AnswerError::Db(e) => e.into(),
    })?;
    Ok(Json(answered.to_json()).into_response())
}
