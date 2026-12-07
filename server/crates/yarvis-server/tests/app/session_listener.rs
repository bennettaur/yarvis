//! The session routes (`/ingest`, `/mcp`, `/browser`) are served on the
//! loopback session listener only, never on the main one.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use tower::ServiceExt;
use yarvis_server::{app, session_listener};

use crate::common::features::Api;

async fn status(router: axum::Router, path: &str, host: &str) -> StatusCode {
    send(router, "POST", path, host).await
}

async fn send(router: axum::Router, method: &str, path: &str, host: &str) -> StatusCode {
    let request = Request::builder()
        .method(method)
        .uri(path)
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

/// 401 rather than 404: each route is served here, and refuses a request
/// without its token.
#[tokio::test]
async fn the_session_listener_serves_them_behind_their_own_tokens() {
    let api = Api::without_db().await;
    for (method, path) in [
        ("POST", "/ingest/attention"),
        ("POST", "/mcp"),
        ("GET", "/browser/next"),
    ] {
        let got = send(
            session_listener::app(api.state.clone()),
            method,
            path,
            "127.0.0.1:4321",
        )
        .await;
        assert_eq!(got, StatusCode::UNAUTHORIZED, "{path}");
    }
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
