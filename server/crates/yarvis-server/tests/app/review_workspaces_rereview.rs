//! Tests for re-reviews, the since-review reads and verification feedback.

#[path = "review_workspaces_rereview_feedback.rs"]
mod feedback;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;
use yarvis_server::AppState;
use yarvis_server::features::review_workspaces::{feedback as feedback_routes, since_reads};

use crate::common::features::Api;

/// The 2D routes on their own, at the path the sidecar served them
/// (`/api/review-workspaces`), until they are merged into
/// `review_workspaces::routes::router`.
fn routes(state: AppState) -> Router {
    Router::new()
        .nest(
            "/api/review-workspaces",
            since_reads::router().merge(feedback_routes::router()),
        )
        .with_state(state)
}

/// Sends a request to [`routes`]; `path` starts `/api/`.
pub async fn call(api: &Api, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
    let body = body.map_or_else(Body::empty, |b| Body::from(b.to_string()));
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(body)
        .unwrap();
    let response = routes(api.state.clone()).oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}
