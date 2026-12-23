//! `/api/sidecar/api/factory/shaping`.

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;

use super::plan::{AcceptPlan, accept_plan, plan_builds, read_plan};
use super::{
    NewShapingRun, ShapingRun, finish_shaping_run, get_shaping_run, list_shaping_runs, read_doc,
    start_shaping_run, write_doc,
};
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::{json_body, parse_uuid};

const FINISHED_SHOWN: i64 = 20;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(list_route).post(start_route))
        .route("/{id}", get(detail_route))
        .route("/{id}/doc", put(doc_route))
        .route("/{id}/plan", get(plan_route))
        .route("/{id}/accept", post(accept_route))
        .route("/{id}/finish", post(finish_route))
}

async fn find(state: &AppState, raw: &str) -> ApiResult<ShapingRun> {
    let id = parse_uuid(raw).ok_or_else(|| ApiError::bad_request("invalid id"))?;
    get_shaping_run(state.db.pool()?, id)
        .await?
        .ok_or_else(ApiError::not_found)
}

async fn list_route(State(state): State<AppState>) -> ApiResult<Response> {
    let runs = list_shaping_runs(state.db.pool()?, FINISHED_SHOWN).await?;
    Ok(Json(json!({ "runs": runs })).into_response())
}

async fn start_route(State(state): State<AppState>, body: Bytes) -> ApiResult<Response> {
    let input: NewShapingRun = json_body(&body)?;
    let run = start_shaping_run(&state, input).await?;
    Ok((StatusCode::CREATED, Json(json!({ "run": run }))).into_response())
}

async fn detail_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    let run = find(&state, &id).await?;
    let doc = read_doc(&run).await;
    let builds = plan_builds(state.db.pool()?, run.id).await?;
    Ok(Json(json!({ "run": run, "doc": doc, "builds": builds })).into_response())
}

/// Everything the user reviews before a build starts.
async fn plan_route(State(state): State<AppState>, Path(id): Path<String>) -> ApiResult<Response> {
    let run = find(&state, &id).await?;
    Ok(Json(read_plan(&state, &run).await?).into_response())
}

async fn accept_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<Response> {
    let input: AcceptPlan = json_body(&body)?;
    let run = find(&state, &id).await?;
    // Its own task, so a closed page can't stop it between registering a repo
    // and queueing the builds.
    let builds = tokio::spawn(async move { accept_plan(&state, &run, input).await })
        .await
        .map_err(|e| ApiError::internal(e.to_string()))??;
    Ok((StatusCode::CREATED, Json(json!({ "builds": builds }))).into_response())
}

#[derive(Deserialize)]
struct DocBody {
    content: String,
    /// Of the version the user edited.
    hash: String,
}

async fn doc_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<Response> {
    let input: DocBody = json_body(&body)?;
    let run = find(&state, &id).await?;
    let written = write_doc(&run, input.content, input.hash).await?;
    Ok(Json(json!({ "hash": written.hash })).into_response())
}

async fn finish_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    let run = find(&state, &id).await?;
    finish_shaping_run(&state, &run).await?;
    Ok(Json(json!({ "ok": true })).into_response())
}
