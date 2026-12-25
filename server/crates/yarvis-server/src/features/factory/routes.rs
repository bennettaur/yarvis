//! `/api/sidecar/api/factory`.

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use super::config::{FactoryConfig, get_factory_config, save_factory_config};
use super::engine::tick_soon;
use super::feeder::feed_skips;
use super::follow_up::report_problem;
use super::metrics::get_run_metrics;
use super::notes::{NoteError, NoteOutcome, add_note, unread_note_ids};
use super::publish_scan::{HeldSecrets, scan};
use super::queue::{
    QueueDescription, QueueError, QueueTicket, abandon_run, pause_refusal, pause_run,
    queue_description, queue_ticket, retry_ticket,
};
use super::requests::{
    Answer, AnswerError, AnswerVia, PAUSED_REFUSAL, answer_request, choose_one_of_text,
    open_requests, run_requests,
};
use super::store::{Direction, get_run_detail, get_ticket_run, list_events, list_runs, move_run};
use super::timing::{slow_stays, stage_times};
use crate::AppState;
use crate::auth::DeviceContext;
use crate::error::{ApiError, ApiResult};
use crate::features::github::github_client;
use crate::features::signed_approvals::{SignatureBody, UncheckedApproval};
use crate::features::{json_body, parse_uuid};
use crate::security_keys::Page;

/// Finished runs the list shows below the live ones.
const FINISHED_SHOWN: i64 = 20;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/runs", get(list_route).post(enqueue_route))
        .route("/runs/{id}", get(detail_route))
        .route("/runs/{id}/cancel", post(cancel_route))
        .route("/runs/{id}/move", post(move_route))
        .route(
            "/runs/{id}/tickets/{ticket}/retry",
            post(retry_ticket_route),
        )
        .route(
            "/runs/{id}/tickets/{ticket}/problem",
            post(report_problem_route),
        )
        .route("/runs/{id}/pause", post(pause_route))
        .route("/runs/{id}/resume", post(resume_route))
        .route("/runs/{id}/notes", post(note_route))
        .route("/timing", get(timing_route))
        .route("/requests", get(requests_route))
        .route("/feed-skips", get(feed_skips_route))
        .route("/github-user-id", get(github_user_id_route))
        .route("/requests/{id}/answer", post(answer_route))
        .route("/config-file/scan", post(scan_config_file_route))
        .route("/config", get(get_config_route).put(put_config_route))
}

fn run_id(raw: &str) -> ApiResult<Uuid> {
    parse_uuid(raw).ok_or_else(|| ApiError::bad_request("invalid id"))
}

async fn list_route(State(state): State<AppState>) -> ApiResult<Response> {
    let runs = list_runs(state.db.pool()?, FINISHED_SHOWN).await?;
    Ok(Json(json!({ "runs": runs })).into_response())
}

/// How long each line's work takes in each stage, and what is slower now.
async fn timing_route(State(state): State<AppState>) -> ApiResult<Response> {
    let db = state.db.pool()?;
    let (stages, slow) = tokio::try_join!(stage_times(db), slow_stays(db))?;
    Ok(Json(json!({ "stages": stages, "slow": slow })).into_response())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EnqueueBody {
    line_id: String,
    repo_id: String,
    /// A GitHub issue's number. Give either this or `title`.
    number: Option<i64>,
    /// A description's title and text, for a ticket with no issue.
    title: Option<String>,
    #[serde(default)]
    description: String,
    /// The line's priority when left out.
    priority: Option<i32>,
}

/// Queues a GitHub issue ([`queue_ticket`]) or a description
/// ([`queue_description`]) on a line.
async fn enqueue_route(State(state): State<AppState>, body: Bytes) -> ApiResult<Response> {
    let input: EnqueueBody = json_body(&body)?;
    let repo_id =
        parse_uuid(&input.repo_id).ok_or_else(|| ApiError::bad_request("invalid repoId"))?;
    let queued = match (input.number, input.title.as_deref()) {
        (Some(number), None) if input.description.is_empty() => {
            queue_ticket(
                &state,
                QueueTicket {
                    line_id: &input.line_id,
                    repo_id,
                    // Out of range reads as not positive, which queue_ticket refuses.
                    number: i32::try_from(number).unwrap_or(-1),
                    priority: input.priority,
                },
            )
            .await
        }
        (None, Some(title)) => {
            queue_description(
                &state,
                QueueDescription {
                    line_id: &input.line_id,
                    repo_id,
                    title,
                    body: &input.description,
                    source_key: None,
                    shaping_run_id: None,
                    accepted: None,
                    priority: input.priority,
                },
            )
            .await
        }
        _ => {
            return Err(ApiError::bad_request(
                "give either an issue number, or a title and description",
            ));
        }
    };
    let run = queued.map_err(queue_error)?;
    Ok(Json(json!({ "run": run })).into_response())
}

fn queue_error(e: QueueError) -> ApiError {
    match e {
        QueueError::Refused(why) => ApiError::bad_request(why),
        QueueError::AlreadyQueued(why) => ApiError::conflict(why),
        QueueError::Internal(why) => ApiError::internal(why),
    }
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
    let unread_notes = unread_note_ids(db, id).await?;
    let metrics = get_run_metrics(db, id).await?;
    Ok(Json(json!({
        "run": run,
        "events": events,
        "requests": requests,
        "unreadNoteIds": unread_notes,
        "metrics": metrics,
    }))
    .into_response())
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

/// Builds a failed or closed ticket of a run with several repos again.
async fn retry_ticket_route(
    State(state): State<AppState>,
    Path((id, ticket)): Path<(String, String)>,
) -> ApiResult<Response> {
    let (id, ticket) = (run_id(&id)?, run_id(&ticket)?);
    let of_run = get_ticket_run(state.db.pool()?, ticket)
        .await?
        .is_some_and(|run| run.id == id);
    if !of_run {
        return Err(ApiError::not_found());
    }
    let new = retry_ticket(&state, ticket).await.map_err(queue_error)?;
    Ok(Json(json!({ "ticketId": new })).into_response())
}

#[derive(Deserialize)]
struct ProblemBody {
    title: String,
    #[serde(default)]
    details: String,
}

/// Queues a run to fix a problem with what a ticket delivered.
async fn report_problem_route(
    State(state): State<AppState>,
    Path((id, ticket)): Path<(String, String)>,
    body: Bytes,
) -> ApiResult<Response> {
    let (id, ticket) = (run_id(&id)?, run_id(&ticket)?);
    let input: ProblemBody = json_body(&body)?;
    let run = report_problem(&state, id, ticket, &input.title, &input.details)
        .await
        .map_err(queue_error)?;
    Ok(Json(json!({ "run": run })).into_response())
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
    pause_or_resume(&state, &id, true).await
}

async fn resume_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    pause_or_resume(&state, &id, false).await
}

async fn pause_or_resume(state: &AppState, id: &str, paused: bool) -> ApiResult<Response> {
    let id = run_id(id)?;
    if !pause_run(state, id, paused).await? {
        return Err(ApiError::conflict(pause_refusal(paused)));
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

#[derive(Deserialize)]
struct ConfigFileBody {
    texts: Vec<TextToScan>,
}

#[derive(Deserialize)]
struct TextToScan {
    /// Named in the answer.
    place: String,
    text: String,
}

/// Looks for a credential in the config file the user is about to take
/// elsewhere, since a playbook can have one pasted into it.
async fn scan_config_file_route(State(state): State<AppState>, body: Bytes) -> ApiResult<Response> {
    let input: ConfigFileBody = json_body(&body)?;
    let held = HeldSecrets::read_shared(&state)
        .await
        .map_err(ApiError::internal)?;
    let found = input
        .texts
        .iter()
        .find_map(|t| scan(&t.place, t.text.as_bytes(), &held))
        .map(|f| f.located());
    Ok(Json(json!({ "found": found })).into_response())
}

/// The issues each line's feeder last passed over, and why.
async fn feed_skips_route(State(state): State<AppState>) -> ApiResult<Response> {
    let skips = feed_skips(&state).await?;
    Ok(Json(json!({ "skips": skips })).into_response())
}

#[derive(Deserialize)]
struct LoginQuery {
    login: String,
}

/// A GitHub login's numeric id, for a feeder's author list. Ids, not logins,
/// are what a feeder trusts, since a freed login can be taken by someone else.
async fn github_user_id_route(
    State(state): State<AppState>,
    Query(query): Query<LoginQuery>,
) -> ApiResult<Response> {
    let github = github_client(&state)
        .await
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::bad_request("GitHub token not configured"))?;
    let id = github
        .user_id(query.login.trim())
        .await
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    Ok(Json(json!({ "id": id })).into_response())
}

/// The requests waiting on the user, the one holding up the most first.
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
    /// A security key's signature approving the run's PR.
    signature: Option<SignatureBody>,
}

/// Answers a request and unblocks what it held up. Answering takes the same
/// scope as answering an agent's question.
async fn answer_route(
    State(state): State<AppState>,
    Extension(device): Extension<DeviceContext>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<Response> {
    let id = run_id(&id)?;
    let input: AnswerBody = json_body(&body)?;
    let signature = match input.signature {
        Some(body) => Some(UncheckedApproval {
            device_id: device.device_id,
            page: Page::from_headers(&headers, &state)?,
            body,
        }),
        None => None,
    };
    let answered = answer_request(
        &state,
        id,
        Answer {
            choice: input.choice,
            text: input.answer,
            via: AnswerVia::FactoryPage,
            signature,
        },
    )
    .await
    .map_err(|e| match e {
        AnswerError::NotFound => ApiError::not_found(),
        AnswerError::Closed => ApiError::conflict("that request was already answered"),
        AnswerError::Paused => ApiError::conflict(PAUSED_REFUSAL),
        AnswerError::NeedsChoice(labels) => ApiError::bad_request(choose_one_of_text(&labels)),
        AnswerError::Invalid(message) => ApiError::bad_request(message),
        AnswerError::Db(e) => e.into(),
    })?;
    Ok(Json(answered.to_json()).into_response())
}
