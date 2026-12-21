//! The container runtime container builders run in: detecting Apple's
//! `container` CLI, building the base image and each repo's layer, the
//! bridge a builder's container reaches Yarvis through, and each run's build
//! container, from its first bundle in to its removal, with the builder's
//! session and bridge running in it ([`launch`]).

pub mod bridge;
pub mod build;
pub mod builder;
pub mod bundle;
pub mod detect;
pub mod images;
pub mod launch;
pub mod reconcile;
pub mod runner;
pub mod session;
pub mod store;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{Path, State as AxumState};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::json;
use tokio::sync::Mutex;
use yarvis_llm::error::redact_secrets;

use self::build::{
    StartError, check_base, check_repo, runtime_status, start_base_rebuild, start_repo_rebuild,
};
use self::detect::{ROSETTA_DIR, RuntimeStatus};
use self::runner::{ContainerRunner, SystemRunner};
use self::store::{BASE_KEY, image_output, list_images, repo_key};
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::parse_uuid;

/// How long a runtime check is reused. Settings polls while a build runs,
/// and each check starts four programs.
const RUNTIME_CACHE_TTL: Duration = Duration::from_secs(10);

/// The runner every `container` call goes through, and the last runtime
/// check. Tests swap in a fake runner.
#[derive(Clone)]
pub struct State {
    runner: Arc<dyn ContainerRunner>,
    runtime: Arc<Mutex<Option<(Instant, RuntimeStatus)>>>,
    rosetta_dir: PathBuf,
    /// The bridges this server runs for container builds.
    pub(crate) live: launch::Live,
}

impl Default for State {
    fn default() -> Self {
        Self::with_runner(Arc::new(SystemRunner))
    }
}

impl State {
    /// The same state with every program going to `runner`. For tests.
    pub fn with_runner(runner: Arc<dyn ContainerRunner>) -> Self {
        Self {
            runner,
            runtime: Arc::default(),
            rosetta_dir: PathBuf::from(ROSETTA_DIR),
            live: launch::Live::default(),
        }
    }

    /// The same state looking for Rosetta at `dir`. For tests.
    pub fn with_rosetta_dir(mut self, dir: PathBuf) -> Self {
        self.rosetta_dir = dir;
        self
    }

    pub(crate) fn rosetta_dir(&self) -> &std::path::Path {
        &self.rosetta_dir
    }

    pub fn runner(&self) -> &dyn ContainerRunner {
        self.runner.as_ref()
    }

    pub fn runner_arc(&self) -> Arc<dyn ContainerRunner> {
        self.runner.clone()
    }

    pub(crate) async fn cached_runtime(&self) -> Option<RuntimeStatus> {
        match &*self.runtime.lock().await {
            Some((at, status)) if at.elapsed() < RUNTIME_CACHE_TTL => Some(status.clone()),
            _ => None,
        }
    }

    pub(crate) async fn cache_runtime(&self, status: &RuntimeStatus) {
        *self.runtime.lock().await = Some((Instant::now(), status.clone()));
    }
}

/// `/api/sidecar/api/factory/containers`.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(status_route))
        .route("/base/rebuild", post(rebuild_base_route))
        .route("/base/check", post(check_base_route))
        .route("/base/output", get(base_output_route))
        .route("/repos/{id}/rebuild", post(rebuild_repo_route))
        .route("/repos/{id}/check", post(check_repo_route))
        .route("/repos/{id}/output", get(repo_output_route))
}

fn start_error(e: StartError) -> ApiError {
    match e {
        StartError::NotReady(problems) => ApiError::conflict(problems.join(" ")),
        StartError::Busy => ApiError::conflict("A build of this image is already running."),
        StartError::NoRepo => ApiError::not_found(),
        // Git's errors can carry a remote URL with its credentials.
        StartError::Failed(e) => ApiError::new(StatusCode::BAD_GATEWAY, redact_secrets(&e)),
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

async fn output_response(state: &AppState, key: &str) -> ApiResult<Response> {
    let output = image_output(state.db.pool()?, key)
        .await?
        .ok_or_else(ApiError::not_found)?;
    Ok(Json(output).into_response())
}

async fn base_output_route(AxumState(state): AxumState<AppState>) -> ApiResult<Response> {
    output_response(&state, BASE_KEY).await
}

async fn repo_output_route(
    AxumState(state): AxumState<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    output_response(&state, &repo_key(repo_id(&id)?)).await
}
