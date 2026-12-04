//! `/api/sidecar/api/jobs`: each built-in job's state, and run now, so the
//! consolidation and digest passes can be inspected and kicked from Settings
//! rather than only happening on their schedule.
//!
//! `/config` and `/agent-jobs` aren't registered here yet, so their paths
//! still reach the sidecar.
//! Ported from `sidecar/src/jobs/routes.ts`.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use serde_json::{Value, json};

use super::registry::{all_jobs, find_job};
use super::scheduler::{JobTrigger, RunOutcome, RunStatus, job_statuses, run_job};
use crate::AppState;
use crate::error::{ApiError, ApiResult};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(list_route))
        .route("/{name}/run", post(run_route))
}

async fn list_route(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let jobs = job_statuses(&all_jobs(), state.db.pool()?, Utc::now()).await?;
    Ok(Json(json!({ "jobs": jobs })))
}

/// Runs a built-in job now, schedule or not. A job already in flight
/// answers 409 with `busy`: the lease refuses a second copy rather than
/// queueing it.
async fn run_route(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> ApiResult<(StatusCode, Json<RunOutcome>)> {
    let job = find_job(&name).ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "unknown job"))?;
    let outcome = run_job(&job, &state, Utc::now(), JobTrigger::Manual).await?;
    let status = if outcome.status == RunStatus::Busy {
        StatusCode::CONFLICT
    } else {
        StatusCode::OK
    };
    Ok((status, Json(outcome)))
}
