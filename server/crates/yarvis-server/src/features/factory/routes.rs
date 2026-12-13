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
use super::criteria_review::cancel_checker;
use super::engine::tick_soon;
use super::lines::current_lines;
use super::requests::{Answer, AnswerError, Answered, answer_request, open_requests};
use super::store::{
    Direction, NewRun, cancel_run, enqueue, get_run, list_events, list_runs, move_run,
};
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::factory_lines::LinePriority;
use crate::features::github::github_client;
use crate::features::workspaces::claude_session::stop_claude_session;
use crate::features::workspaces::service::get_repo;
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

/// Queues a GitHub issue on a line. The issue's title and body, and the line
/// as it is now, are copied, and the builder works from those copies.
async fn enqueue_route(State(state): State<AppState>, body: Bytes) -> ApiResult<Response> {
    let db = state.db.pool()?;
    let input: EnqueueBody = json_body(&body)?;
    let lines = current_lines(&state);
    if lines.is_empty() {
        return Err(ApiError::bad_request(
            "the factory has no lines yet: add one in Settings → Repositories → Factory lines",
        ));
    }
    let line = lines
        .iter()
        .find(|l| l.id == input.line_id)
        .ok_or_else(|| ApiError::bad_request(format!("no line named \"{}\"", input.line_id)))?;
    let repo_id =
        parse_uuid(&input.repo_id).ok_or_else(|| ApiError::bad_request("invalid repoId"))?;
    if !line.repos.contains(&repo_id) {
        return Err(ApiError::bad_request(format!(
            "the {} line doesn't build in that repo",
            line.name
        )));
    }
    let number = i32::try_from(input.number)
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| ApiError::bad_request("number must be a positive issue number"))?;
    let repo = get_repo(db, repo_id)
        .await?
        .ok_or_else(|| ApiError::bad_request("repo not found"))?;
    let github = github_client(&state)
        .await
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::bad_request("GitHub token not configured"))?;
    let issue = github
        .issue_detail(&repo.owner, &repo.repo, i64::from(number))
        .await
        .map_err(|e| ApiError::bad_request(format!("couldn't load issue #{number}: {e}")))?;
    if issue.summary.state != "open" {
        return Err(ApiError::bad_request(format!("issue #{number} isn't open")));
    }
    // Snapshotted so a builder on a public repo is kept from the user's
    // memories. A failed read leaves it unknown, which counts as public.
    let repo_private = match github.repo_is_private(&repo.owner, &repo.repo).await {
        Ok(private) => private,
        Err(e) => {
            tracing::warn!(
                "[factory] couldn't read whether {}/{} is private: {e}",
                repo.owner,
                repo.repo
            );
            None
        }
    };
    let queued = enqueue(
        db,
        &NewRun {
            repo_id,
            source_kind: "github_issue",
            source_number: number,
            source_title: &issue.summary.title,
            source_body: &issue.body,
            source_url: &issue.summary.url,
            // Held to the range the line priorities map onto, so a request
            // can't jump every line's queue.
            priority: input.priority.map_or_else(
                || line.priority.run_priority(),
                |p| {
                    p.clamp(
                        LinePriority::Low.run_priority(),
                        LinePriority::Urgent.run_priority(),
                    )
                },
            ),
            line,
            repo_private,
        },
    )
    .await?;
    let Some(run) = queued else {
        return Err(ApiError::conflict(format!(
            "issue #{number} is already queued or building"
        )));
    };
    tick_soon(&state);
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
    let Some(cancelled) = cancel_run(db, id).await? else {
        return Err(ApiError::conflict("not found, or already finished"));
    };
    // A cancelled run's sessions are stopped, or the builder would carry on,
    // open a PR nobody is waiting for, and run beside the next build past the
    // limit. The engine archives the planning workspace.
    cancel_checker(&state, id).await;
    for workspace_id in [cancelled.workspace_id, cancelled.planning_workspace_id]
        .into_iter()
        .flatten()
    {
        if let Err(e) = stop_claude_session(&state, workspace_id).await {
            tracing::warn!("[factory] couldn't stop the cancelled run's session: {e}");
        }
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
        Answered::Failed => json!({ "ok": true, "failed": true }),
    })
    .into_response())
}
