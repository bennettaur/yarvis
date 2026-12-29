//! `/api/sidecar/api/verification-reports`.

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::service::{
    ReportSettings, VerificationReport, get_report, get_settings, list_reports, make_report_now,
    mark_opened, read_comments_again, retry_suggestions, save_settings,
};
use super::session::start_session;
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::agent_runs::service::RunDeps;
use crate::features::review_workspaces::rereview::run::DefaultRereviewDeps;
use crate::features::{json_body, parse_uuid};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(list_route).post(make_route))
        .route("/settings", get(get_settings_route).put(put_settings_route))
        .route("/{id}", get(get_route))
        .route("/{id}/opened", post(opened_route))
        .route("/{id}/comments", post(read_comments_route))
        .route("/{id}/suggestions", post(retry_suggestions_route))
        .route("/{id}/session", post(start_session_route))
}

fn report_id(raw: &str) -> ApiResult<Uuid> {
    parse_uuid(raw).ok_or_else(|| ApiError::bad_request("invalid id"))
}

async fn list_route(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let reports = list_reports(state.db.pool()?).await?;
    Ok(Json(json!({ "reports": reports })))
}

async fn get_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<VerificationReport>> {
    let db = state.db.pool()?;
    get_report(db, report_id(&id)?)
        .await?
        .map(Json)
        .ok_or_else(ApiError::not_found)
}

/// Makes a report now, on the days up to today.
async fn make_route(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    // The database check comes first.
    state.db.pool()?;
    let provider = DefaultRereviewDeps {
        state: state.clone(),
    };
    let made = make_report_now(&state, Utc::now(), &provider, RunDeps::default())
        .await
        .map_err(ApiError::internal)?;
    match made {
        Some(id) => Ok(Json(json!({ "id": id }))),
        None => Err(ApiError::conflict(
            "You haven't decided a PR with a report from the checks in this period, and no comments from reviewers were found on yours",
        )),
    }
}

async fn opened_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    if !mark_opened(state.db.pool()?, report_id(&id)?).await? {
        return Err(ApiError::not_found());
    }
    Ok(Json(json!({ "ok": true })))
}

/// Reads the comments the report couldn't.
async fn read_comments_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let provider = DefaultRereviewDeps {
        state: state.clone(),
    };
    if !read_comments_again(state.db.pool()?, report_id(&id)?, &provider).await? {
        return Err(ApiError::not_found());
    }
    Ok(Json(json!({ "ok": true })))
}

/// Asks for the suggestions again after a failed run.
async fn retry_suggestions_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    state.db.pool()?;
    retry_suggestions(&state, report_id(&id)?, RunDeps::default())
        .await
        .map_err(ApiError::internal)?
        .map_err(ApiError::conflict)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartSessionBody {
    suggestion_ids: Vec<Uuid>,
}

/// Opens a workspace for the ticked suggestions. Answers once it exists.
async fn start_session_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    state.db.pool()?;
    let report_id = report_id(&id)?;
    let input: StartSessionBody = json_body(&body)?;
    // In a task of its own, so a page that goes away can't leave the ticks
    // taken with no workspace.
    let started =
        tokio::spawn(async move { start_session(&state, report_id, &input.suggestion_ids).await })
            .await
            .map_err(ApiError::internal)?
            .map_err(ApiError::internal)?;
    match started {
        Ok(workspace_id) => Ok(Json(json!({ "workspaceId": workspace_id }))),
        Err(message) => Err(ApiError::conflict(message)),
    }
}

async fn get_settings_route(State(state): State<AppState>) -> ApiResult<Json<ReportSettings>> {
    get_settings(&state)
        .await
        .map(Json)
        .map_err(ApiError::internal)
}

async fn put_settings_route(
    State(state): State<AppState>,
    body: Bytes,
) -> ApiResult<Json<ReportSettings>> {
    let input: ReportSettings = json_body(&body)?;
    Ok(Json(save_settings(&state, input).await?))
}
