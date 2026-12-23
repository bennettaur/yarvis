//! `/api/sidecar/api/offload`.

use axum::body::Bytes;
use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};

use super::config::{OffloadConfig, get_offload_config, save_offload_config};
use super::runner::pump_soon;
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::json_body;

pub fn router() -> Router<AppState> {
    Router::new().route("/config", get(get_config_route).put(put_config_route))
}

async fn get_config_route(State(state): State<AppState>) -> ApiResult<Json<OffloadConfig>> {
    get_offload_config(&state)
        .await
        .map(Json)
        .map_err(ApiError::internal)
}

async fn put_config_route(
    State(state): State<AppState>,
    body: Bytes,
) -> ApiResult<Json<OffloadConfig>> {
    let input: OffloadConfig = json_body(&body)?;
    input.validate().map_err(ApiError::bad_request)?;
    let saved = save_offload_config(&state, input).await?;
    // A raised limit has room for tasks already waiting.
    pump_soon(&state);
    Ok(Json(saved))
}
