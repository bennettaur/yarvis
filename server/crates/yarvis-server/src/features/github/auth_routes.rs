//! GitHub sign-in, at `/api/github-auth`. Kept apart from the `/api/github`
//! routes because those need the database and signing in must not.
//! Ported from `sidecar/src/github/authRoutes.ts`.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::future::BoxFuture;
use serde_json::json;
use yarvis_forge::github::create_github_client;
use yarvis_forge::github::device_flow::{
    DeviceFlowDeps, DeviceFlowStart, DeviceFlowStatus, GithubDeviceFlow, LookupLogin, SaveToken,
    github_client_id,
};

use crate::AppState;
use crate::features::core::Core;

/// What the routes need from a sign-in flow. `GithubDeviceFlow` is the real
/// one; tests stand in their own, since its requests always go to github.com.
pub trait DeviceFlow: Send + Sync {
    fn start(&self) -> BoxFuture<'_, Result<DeviceFlowStart, String>>;
    fn status(&self, id: &str) -> Option<DeviceFlowStatus>;
    fn cancel(&self, id: &str);
}

impl DeviceFlow for GithubDeviceFlow {
    fn start(&self) -> BoxFuture<'_, Result<DeviceFlowStart, String>> {
        Box::pin(GithubDeviceFlow::start(self))
    }

    fn status(&self, id: &str) -> Option<DeviceFlowStatus> {
        GithubDeviceFlow::status(self, id)
    }

    fn cancel(&self, id: &str) {
        GithubDeviceFlow::cancel(self, id)
    }
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(configured))
        .route("/device", post(start))
        .route("/device/{id}", get(status).delete(cancel))
}

/// The sign-in flow, or `None` where sign-in is off.
fn device_flow(state: &AppState) -> Option<Arc<dyn DeviceFlow>> {
    state.forge.device_flow(|| default_device_flow(state))
}

fn default_device_flow(state: &AppState) -> Option<Arc<dyn DeviceFlow>> {
    let config = state.forge.github_config().clone();
    // A github.com token would be sent to whatever stands in for the API.
    if config.endpoints().is_overridden() {
        return None;
    }
    let core = Core::new(state);
    // Writes `github_token` and nothing else: the Core method can't reach any
    // other key.
    let save_token: SaveToken = Arc::new(move |token: String| {
        let core = core.clone();
        Box::pin(async move {
            core.save_github_token(&token)
                .await
                .map_err(|e| e.to_string())
        })
    });
    let lookup_login: LookupLogin = Arc::new(move |token: String| {
        let config = config.clone();
        Box::pin(async move {
            create_github_client(&config, &token)
                .viewer()
                .await
                .map(|viewer| viewer.login)
                .map_err(|e| e.to_string())
        })
    });
    Some(Arc::new(GithubDeviceFlow::new(DeviceFlowDeps {
        client_id: github_client_id(std::env::var("YARVIS_GITHUB_CLIENT_ID").ok().as_deref()),
        save_token,
        lookup_login: Some(lookup_login),
    })))
}

/// Lets Settings hide the button where sign-in is off.
async fn configured(State(state): State<AppState>) -> Json<serde_json::Value> {
    Json(json!({ "configured": device_flow(&state).is_some() }))
}

async fn start(State(state): State<AppState>) -> Response {
    let Some(flow) = device_flow(&state) else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "error": "GitHub sign-in isn't available here",
                "reason": "not_configured",
            })),
        )
            .into_response();
    };
    match flow.start().await {
        Ok(started) => Json(started).into_response(),
        Err(e) => {
            tracing::error!("[github] device flow start failed: {e}");
            (StatusCode::BAD_GATEWAY, Json(json!({ "error": e }))).into_response()
        }
    }
}

async fn status(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match device_flow(&state).and_then(|flow| flow.status(&id)) {
        Some(status) => Json(status).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "unknown sign-in" })),
        )
            .into_response(),
    }
}

async fn cancel(State(state): State<AppState>, Path(id): Path<String>) -> StatusCode {
    if let Some(flow) = device_flow(&state) {
        flow.cancel(&id);
    }
    StatusCode::NO_CONTENT
}
