//! `/api/sidecar/api/keep-awake`: the switch and where it stands, and the
//! settings.

use axum::body::Bytes;
use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;

use super::config::{KeepAwakeConfig, get_keep_awake_config, save_keep_awake_config};
use super::{KeepAwakeStatus, reconcile, set_switch};
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::json_body;

const UNSUPPORTED: &str = "keeping the machine awake needs macOS's caffeinate";

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(status_route).put(switch_route))
        .route("/config", get(config_route).put(save_config_route))
}

async fn status_route(State(state): State<AppState>) -> ApiResult<Json<KeepAwakeStatus>> {
    reconcile(&state)
        .await
        .map(Json)
        .map_err(ApiError::internal)
}

#[derive(Deserialize)]
struct SwitchBody {
    on: bool,
}

async fn switch_route(
    State(state): State<AppState>,
    body: Bytes,
) -> ApiResult<Json<KeepAwakeStatus>> {
    let body: SwitchBody = json_body(&body)?;
    if body.on && !reconcile(&state).await.is_ok_and(|s| s.supported) {
        return Err(ApiError::bad_request(UNSUPPORTED));
    }
    set_switch(&state, body.on)
        .await
        .map(Json)
        .map_err(ApiError::internal)
}

async fn config_route(State(state): State<AppState>) -> ApiResult<Json<KeepAwakeConfig>> {
    Ok(Json(get_keep_awake_config(&state.settings).await?))
}

async fn save_config_route(
    State(state): State<AppState>,
    body: Bytes,
) -> ApiResult<Json<KeepAwakeConfig>> {
    let body: KeepAwakeConfig = json_body(&body)?;
    let saved = save_keep_awake_config(&state.settings, body).await?;
    // The display choice or heads-down mode may have just started or ended
    // the assertion.
    reconcile(&state).await.map_err(ApiError::internal)?;
    Ok(Json(saved))
}
