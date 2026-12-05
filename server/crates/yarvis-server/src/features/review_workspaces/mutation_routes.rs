//! Mutation testing's routes: a PR's passes under the review-workspace router
//! (behind its bearer wall, like the rest of it), and the settings section
//! on a router of its own, since it lives in settings.json rather than the
//! database.
//! Ported from `sidecar/src/reviewWorkspaces/mutationRoutes.ts` and the routes
//! in `mutationConfig.ts`.

use std::convert::Infallible;
use std::sync::LazyLock;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path, State as AxumState};
use axum::http::StatusCode;
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::mutation_config::{
    MutationTestingConfig, get_mutation_testing_config, parse_patch, save_mutation_testing_config,
};
use super::mutation_testing::{
    StartRequest, get_mutation_testing, running_mutation_run_id, start_mutation_testing,
};
use super::service::{ReviewWorkspaceError, review_deps};
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::parse_uuid;

/// An idle progress stream sends a ping this often; a planning run can go
/// quiet for minutes.
const HEARTBEAT: Duration = Duration::from_secs(25);

static HEAD_SHA: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-9a-f]{40}([0-9a-f]{24})?$").expect("valid pattern"));

/// `…/prs/{pr_id}/mutation-testing`, merged into the review-workspace router.
pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/{id}/prs/{pr_id}/mutation-testing",
            get(get_route).post(start_route),
        )
        .route(
            "/{id}/prs/{pr_id}/mutation-testing/progress",
            get(progress_route),
        )
        .route(
            "/{id}/prs/{pr_id}/mutation-testing/cancel",
            post(cancel_route),
        )
}

/// `/api/sidecar/api/mutation-testing-config`.
pub fn config_router() -> Router<AppState> {
    Router::new().route("/", get(get_config_route).patch(patch_config_route))
}

/// Both ids of a PR path, checked as uuids so a malformed one is a 400 rather
/// than a Postgres cast error.
fn pr_ids(raw_ws: &str, raw_pr: &str) -> ApiResult<(Uuid, Uuid)> {
    let ws =
        parse_uuid(raw_ws).ok_or_else(|| ApiError::bad_request("invalid review workspace id"))?;
    let pr = parse_uuid(raw_pr).ok_or_else(|| ApiError::bad_request("invalid pull request id"))?;
    Ok((ws, pr))
}

fn fail(e: ReviewWorkspaceError) -> ApiError {
    if e.status().is_none() {
        tracing::error!("[mutation-testing] {e}");
    }
    e.into()
}

/// The latest pass with its results so far, and whether a new one can start.
async fn get_route(
    AxumState(state): AxumState<AppState>,
    Path((id, pr_id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let (id, pr_id) = pr_ids(&id, &pr_id)?;
    Ok(Json(
        get_mutation_testing(&state, id, pr_id)
            .await
            .map_err(fail)?,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StartBody {
    head_sha: String,
    #[serde(default)]
    confirm_run_tests: bool,
}

/// 202 with a new pass's id, or 200 with the one already running for this PR.
async fn start_route(
    AxumState(state): AxumState<AppState>,
    Path((id, pr_id)): Path<(String, String)>,
    body: Bytes,
) -> ApiResult<Response> {
    let body: StartBody =
        serde_json::from_slice(&body).map_err(|e| ApiError::bad_request(e.to_string()))?;
    if !HEAD_SHA.is_match(&body.head_sha) {
        return Err(ApiError::bad_request("headSha: not a commit id"));
    }
    let (id, pr_id) = pr_ids(&id, &pr_id)?;
    let started = start_mutation_testing(
        &state,
        id,
        pr_id,
        StartRequest {
            head_sha: body.head_sha,
            confirm_run_tests: body.confirm_run_tests,
        },
        review_deps(&state),
    )
    .await
    .map_err(fail)?;
    let status = if started.existing {
        StatusCode::OK
    } else {
        StatusCode::ACCEPTED
    };
    Ok((status, Json(json!(started))).into_response())
}

fn frame(event: &impl serde::Serialize) -> Event {
    Event::default().data(serde_json::to_string(event).unwrap_or_default())
}

/// Streams the running pass's progress as SSE: what it has done so far, then
/// what it does next, ending with `done`. Ends at once when nothing is
/// running here; the GET above has the stored results.
async fn progress_route(
    AxumState(state): AxumState<AppState>,
    Path((id, pr_id)): Path<(String, String)>,
) -> ApiResult<Response> {
    let (id, pr_id) = pr_ids(&id, &pr_id)?;
    let run_id = running_mutation_run_id(state.db.pool()?, id, pr_id)
        .await
        .map_err(fail)?;
    let registry = &state.review_workspaces.mutation.registry;
    let rx = run_id
        .map(|run_id| run_id.to_string())
        .filter(|key| registry.is_live(key))
        .and_then(|key| registry.follow(&key));
    let frames = futures_util::stream::unfold(rx, |rx| async move {
        let mut rx = rx?;
        let frame = match tokio::time::timeout(HEARTBEAT, rx.recv()).await {
            Ok(Some(event)) => frame(&event),
            Ok(None) => return None,
            Err(_) => frame(&json!({ "type": "ping" })),
        };
        Some((Ok::<_, Infallible>(frame), Some(rx)))
    });
    Ok(Sse::new(frames).into_response())
}

/// Stops the running pass. What it found so far stays on its row.
async fn cancel_route(
    AxumState(state): AxumState<AppState>,
    Path((id, pr_id)): Path<(String, String)>,
) -> ApiResult<Response> {
    let (id, pr_id) = pr_ids(&id, &pr_id)?;
    let run_id = running_mutation_run_id(state.db.pool()?, id, pr_id)
        .await
        .map_err(fail)?;
    if let Some(run_id) = run_id
        && state
            .review_workspaces
            .mutation
            .registry
            .cancel(&run_id.to_string())
    {
        return Ok((
            StatusCode::ACCEPTED,
            Json(json!({ "cancelling": true, "runId": run_id })),
        )
            .into_response());
    }
    let error = if run_id.is_some() {
        "this run is in progress in another Yarvis instance"
    } else {
        "no mutation run is in progress"
    };
    Ok((StatusCode::CONFLICT, Json(json!({ "error": error }))).into_response())
}

async fn get_config_route(
    AxumState(state): AxumState<AppState>,
) -> ApiResult<Json<MutationTestingConfig>> {
    let config = get_mutation_testing_config(&state.settings)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(config))
}

async fn patch_config_route(
    AxumState(state): AxumState<AppState>,
    body: Bytes,
) -> ApiResult<Json<MutationTestingConfig>> {
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let patch = parse_patch(&body).map_err(ApiError::bad_request)?;
    let config = save_mutation_testing_config(&state.settings, patch)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(config))
}
