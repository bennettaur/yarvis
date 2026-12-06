//! The session routes (`/ingest`, `/mcp`, `/browser`) are served on the
//! loopback session listener only, never on the main one.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use tower::ServiceExt;
use yarvis_server::{app, session_listener};

use crate::common::features::Api;

async fn status(router: axum::Router, path: &str, host: &str) -> StatusCode {
    let request = Request::post(path)
        .header("host", host)
        .header("content-type", "application/json")
        .body(Body::from("{}"))
        .unwrap();
    router.oneshot(request).await.unwrap().status()
}

#[tokio::test]
async fn the_main_listener_doesnt_serve_the_session_routes() {
    let api = Api::without_db().await;
    for path in ["/ingest/attention", "/browser/next", "/mcp"] {
        let got = status(app(api.state.clone()), path, "localhost").await;
        assert_eq!(got, StatusCode::NOT_FOUND, "{path}");
    }
}

#[tokio::test]
async fn the_session_listener_serves_them_behind_their_own_tokens() {
    let api = Api::without_db().await;
    let got = status(
        session_listener::app(api.state.clone()),
        "/ingest/attention",
        "127.0.0.1:4321",
    )
    .await;
    assert_eq!(got, StatusCode::UNAUTHORIZED);
}

/// A page can point a name it controls at 127.0.0.1.
#[tokio::test]
async fn the_session_listener_refuses_a_host_that_isnt_loopback() {
    let api = Api::without_db().await;
    let got = status(
        session_listener::app(api.state.clone()),
        "/ingest/attention",
        "evil.example:4321",
    )
    .await;
    assert_eq!(got, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn binding_records_the_port_sessions_are_given() {
    let api = Api::without_db().await;
    assert_eq!(api.state.session_port.get(), None);
    let listener = session_listener::bind(&api.state).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    assert_eq!(api.state.session_port.get(), Some(port));
    assert!(listener.local_addr().unwrap().ip().is_loopback());
}
