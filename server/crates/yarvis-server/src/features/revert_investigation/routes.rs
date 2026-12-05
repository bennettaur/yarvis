//! `/api/sidecar/api/revert-investigations`.
//! Ported from `sidecar/src/revertInvestigation/routes.ts`.

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::json;
use uuid::Uuid;

use super::service::{
    RevertInvestigationSettings, StartDeps, dismiss_investigation,
    get_revert_investigation_settings, list_investigations, save_revert_investigation_settings,
    start_investigation,
};
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::{json_body, parse_uuid};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(list_route))
        .route("/settings", get(get_settings_route).put(put_settings_route))
        .route("/{id}/start", post(start_route))
        .route("/{id}/dismiss", post(dismiss_route))
}

fn investigation_id(raw: &str) -> ApiResult<Uuid> {
    parse_uuid(raw).ok_or_else(|| ApiError::bad_request("invalid id"))
}

async fn list_route(State(state): State<AppState>) -> ApiResult<Response> {
    let rows = list_investigations(state.db.pool()?).await?;
    Ok(Json(json!({ "investigations": rows })).into_response())
}

async fn start_route(State(state): State<AppState>, Path(id): Path<String>) -> ApiResult<Response> {
    // The database check comes first, as the sidecar's middleware ran it.
    state.db.pool()?;
    let id = investigation_id(&id)?;
    match start_investigation(&state, id, &StartDeps::default())
        .await
        .map_err(ApiError::internal)?
    {
        Ok(workspace_id) => Ok(Json(json!({ "workspaceId": workspace_id })).into_response()),
        Err(error) => Ok((StatusCode::CONFLICT, Json(json!({ "error": error }))).into_response()),
    }
}

async fn dismiss_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    let db = state.db.pool()?;
    let id = investigation_id(&id)?;
    if !dismiss_investigation(db, id).await? {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "not found, or already acted on",
        ));
    }
    Ok(Json(json!({ "ok": true })).into_response())
}

async fn get_settings_route(
    State(state): State<AppState>,
) -> ApiResult<Json<RevertInvestigationSettings>> {
    state.db.pool()?;
    get_revert_investigation_settings(&state)
        .await
        .map(Json)
        .map_err(ApiError::internal)
}

async fn put_settings_route(
    State(state): State<AppState>,
    body: Bytes,
) -> ApiResult<Json<RevertInvestigationSettings>> {
    state.db.pool()?;
    let input: RevertInvestigationSettings = json_body(&body)?;
    Ok(Json(
        save_revert_investigation_settings(&state, input).await?,
    ))
}
