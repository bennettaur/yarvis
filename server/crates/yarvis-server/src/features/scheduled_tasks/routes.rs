//! `/api/sidecar/api/scheduled-tasks`: what the assistant has scheduled for
//! itself in every chat, for the Automations page. Cancelling any chat's task
//! is the user's alone: the agent's tool reaches only its own chat's.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{delete, get};
use axum::{Json, Router};
use serde_json::{Value, json};

use super::service::{CancelOutcome, cancel_any_scheduled_task, list_all_pending_scheduled_tasks};
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::parse_uuid;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(list_route))
        .route("/{id}", delete(cancel_route))
}

async fn list_route(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let tasks = list_all_pending_scheduled_tasks(state.db.pool()?).await?;
    Ok(Json(json!({ "tasks": tasks })))
}

async fn cancel_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let gone = || {
        ApiError::new(
            StatusCode::NOT_FOUND,
            "that task already ran or was cancelled",
        )
    };
    let id = parse_uuid(&id).ok_or_else(gone)?;
    match cancel_any_scheduled_task(state.db.pool()?, id).await? {
        CancelOutcome::Cancelled => Ok(Json(json!({ "cancelled": true }))),
        CancelOutcome::InPass => Err(ApiError::new(
            StatusCode::CONFLICT,
            "A pass is already working on this",
        )),
        CancelOutcome::Gone => Err(gone()),
    }
}
