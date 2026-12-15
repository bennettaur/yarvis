//! The container runtime container builders run in: detecting Apple's
//! `container` CLI, and building the base image and each repo's layer.
//! Nothing here starts a builder yet.

pub mod build;
pub mod detect;
pub mod images;
pub mod runner;
pub mod store;

use std::sync::Arc;

use axum::extract::{Path, State as AxumState};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::json;

use self::build::{
    StartError, check_base, check_repo, runtime_status, start_base_rebuild, start_repo_rebuild,
};
use self::runner::{ContainerRunner, SystemRunner};
use self::store::list_images;
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::parse_uuid;

/// The runner every `container` call goes through. Tests swap in a fake.
#[derive(Clone)]
pub struct State {
    runner: Arc<dyn ContainerRunner>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            runner: Arc::new(SystemRunner),
        }
    }
}

impl State {
    /// The same state with every program going to `runner`. For tests.
    pub fn with_runner(runner: Arc<dyn ContainerRunner>) -> Self {
        Self { runner }
    }

    pub fn runner(&self) -> &dyn ContainerRunner {
        self.runner.as_ref()
    }

    pub fn runner_arc(&self) -> Arc<dyn ContainerRunner> {
        self.runner.clone()
    }
}

/// `/api/sidecar/api/factory/containers`.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(status_route))
        .route("/base/rebuild", post(rebuild_base_route))
        .route("/base/check", post(check_base_route))
        .route("/repos/{id}/rebuild", post(rebuild_repo_route))
        .route("/repos/{id}/check", post(check_repo_route))
}

fn start_error(e: StartError) -> ApiError {
    match e {
        StartError::NotReady(problems) => ApiError::conflict(problems.join(" ")),
        StartError::Busy => ApiError::conflict("A build of this image is already running."),
        StartError::NoRepo => ApiError::not_found(),
        StartError::Failed(e) => ApiError::new(StatusCode::BAD_GATEWAY, e),
    }
}

fn repo_id(raw: &str) -> ApiResult<uuid::Uuid> {
    parse_uuid(raw).ok_or_else(|| ApiError::bad_request("invalid id"))
}

async fn status_route(AxumState(state): AxumState<AppState>) -> ApiResult<Response> {
    let images = list_images(state.db.pool()?).await?;
    let runtime = runtime_status(&state).await;
    Ok(Json(json!({ "runtime": runtime, "images": images })).into_response())
}

async fn rebuild_base_route(AxumState(state): AxumState<AppState>) -> ApiResult<Response> {
    start_base_rebuild(&state).await.map_err(start_error)?;
    Ok((StatusCode::ACCEPTED, Json(json!({ "started": true }))).into_response())
}

async fn rebuild_repo_route(
    AxumState(state): AxumState<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    start_repo_rebuild(&state, repo_id(&id)?)
        .await
        .map_err(start_error)?;
    Ok((StatusCode::ACCEPTED, Json(json!({ "started": true }))).into_response())
}

async fn check_base_route(AxumState(state): AxumState<AppState>) -> ApiResult<Response> {
    let fresh = check_base(&state).await.map_err(start_error)?;
    Ok(Json(fresh).into_response())
}

async fn check_repo_route(
    AxumState(state): AxumState<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    let fresh = check_repo(&state, repo_id(&id)?)
        .await
        .map_err(start_error)?;
    Ok(Json(fresh).into_response())
}
