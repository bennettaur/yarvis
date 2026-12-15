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
use super::queue::{QueueError, QueueTicket, queue_ticket};
use super::refine::stop_run_sessions;
use super::requests::{Answer, AnswerError, Answered, answer_request, open_requests};
use super::ship::drop_ship_stream;
use super::store::{Direction, cancel_run, get_run, list_events, list_runs, move_run};
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::{json_body, parse_uuid};

/// Finished runs the list shows below the live ones.
const FINISHED_SHOWN: i64 = 20;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/runs", get(list_route).post(enqueue_route))
        .route("/runs/{id}/events", get(events_route))
        .route("/runs/{id}/cancel", post(cancel_route))
        .route("/runs/{id}/move", post(move_route))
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
    let db = state.db.pool()?;
    let id = run_id(&id)?;
    let before = get_run(db, id).await?;
    let Some(cancelled) = cancel_run(db, id).await? else {
        return Err(ApiError::conflict("not found, or already finished"));
    };
    // A cancelled run's sessions are stopped, or the builder would carry on,
    // open a PR nobody is waiting for, and run beside the next build past the
    // limit. The engine archives the planning workspace.
    stop_run_sessions(
        &state,
        id,
        [cancelled.workspace_id, cancelled.planning_workspace_id],
    )
    .await;
    // A shipping run's stream is dropped; its PR stays for the user.
    if let Some(stream) = cancelled.owned_stream_id {
        drop_ship_stream(db, stream).await;
    }
    // An approval Yarvis submitted no longer stands for anything.
    if let Some(run) = before {
        super::app_identity::approve::dismiss_approval(&state, &run).await;
    }
    tick_soon(&state);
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
    Ok(Json(match answered {
        Answered::Resumed { delivered } => json!({ "ok": true, "delivered": delivered }),
        Answered::Approved => json!({ "ok": true, "approved": true }),
        Answered::Restarted => json!({ "ok": true, "restarted": true }),
        Answered::ReviewingAgain => json!({ "ok": true, "reviewingAgain": true }),
        Answered::Failed => json!({ "ok": true, "failed": true }),
        Answered::Shipped => json!({ "ok": true, "shipped": true }),
        Answered::Ended => json!({ "ok": true, "ended": true }),
        Answered::KeptWaiting => json!({ "ok": true, "keptWaiting": true }),
        Answered::Requeued { run_id } => json!({ "ok": true, "requeuedRunId": run_id }),
        Answered::RequeueRefused { reason } => {
            json!({ "ok": true, "ended": true, "requeueRefused": reason })
        }
        Answered::HandedOff => json!({ "ok": true, "ended": true, "handedOff": true }),
    })
    .into_response())
}
