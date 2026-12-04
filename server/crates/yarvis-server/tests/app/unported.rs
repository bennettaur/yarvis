//! Modules with an empty router: their paths must still reach the sidecar.

use axum::http::StatusCode;

use crate::common::features::Api;

#[tokio::test]
async fn an_unported_modules_paths_still_reach_the_sidecar() {
    let api = Api::without_db().await;
    // The proxy's 503, since no sidecar runs here. A native route would be a
    // 404 or the route's own answer.
    for path in [
        "/api/chat/sessions",
        "/api/workspaces",
        "/api/workspaces/abc/files",
        "/api/pr/github/o/r/1",
        "/api/jobs",
        "/api/model-catalog",
        "/api/mutation-testing-config",
    ] {
        let (status, _) = api.get(path).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{path}");
    }
}
