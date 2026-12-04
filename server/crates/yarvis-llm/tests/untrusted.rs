//! `get_untrusted` against local servers.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::Request;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use yarvis_llm::untrusted::{UntrustedGetError, get_untrusted};
use yarvis_llm::url_safety::OutboundUrlOptions;

const LOOPBACK_OK: OutboundUrlOptions = OutboundUrlOptions {
    allow_loopback: true,
};

const TIMEOUT: Duration = Duration::from_secs(5);

/// A server that answers every request with `reply` and records the request
/// headers it saw.
async fn serve(
    reply: impl Fn(&str) -> Response + Clone + Send + Sync + 'static,
) -> (SocketAddr, Arc<Mutex<Vec<HeaderMap>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let router = Router::new().fallback(move |request: Request| {
        let (log, reply) = (log.clone(), reply.clone());
        async move {
            log.lock().unwrap().push(request.headers().clone());
            reply(request.uri().path())
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (addr, seen)
}

fn redirect(to: String) -> Response {
    (StatusCode::FOUND, [(header::LOCATION, to)]).into_response()
}

async fn get(
    url: &str,
    options: OutboundUrlOptions,
) -> Result<yarvis_llm::untrusted::UntrustedResponse, UntrustedGetError> {
    get_untrusted(
        url,
        &[("user-agent", "test"), ("x-secret", "s3cret")],
        1024,
        TIMEOUT,
        options,
    )
    .await
}

#[tokio::test]
async fn reads_a_body_and_its_content_type() {
    let (addr, _) =
        serve(|_| ([(header::CONTENT_TYPE, "text/plain")], "hello").into_response()).await;
    let response = get(&format!("http://{addr}/"), LOOPBACK_OK).await.unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(response.content_type.as_deref(), Some("text/plain"));
    assert_eq!(response.body.as_deref(), Some(&b"hello"[..]));
}

#[tokio::test]
async fn refuses_loopback_unless_allowed() {
    let (addr, seen) = serve(|_| "secret".into_response()).await;
    for url in [
        format!("http://{addr}/"),
        format!("http://localhost:{}/", addr.port()),
    ] {
        let error = get(&url, OutboundUrlOptions::default()).await.unwrap_err();
        assert!(error.to_string().contains("private address"), "{error}");
    }
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn returns_a_failed_status_without_its_body() {
    let (addr, _) = serve(|_| (StatusCode::NOT_FOUND, "missing").into_response()).await;
    let response = get(&format!("http://{addr}/"), LOOPBACK_OK).await.unwrap();
    assert_eq!(response.status, 404);
    assert!(response.body.is_none());
}

#[tokio::test]
async fn keeps_headers_on_a_same_origin_redirect() {
    let (addr, seen) = serve(|path| match path {
        "/start" => redirect("/end".into()),
        _ => "done".into_response(),
    })
    .await;
    let response = get(&format!("http://{addr}/start"), LOOPBACK_OK)
        .await
        .unwrap();
    assert_eq!(response.url, format!("http://{addr}/end"));
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[1]["x-secret"], "s3cret");
}

#[tokio::test]
async fn drops_all_but_portable_headers_on_a_cross_origin_redirect() {
    let (target, target_seen) = serve(|_| "landed".into_response()).await;
    let (start, _) = serve(move |_| redirect(format!("http://localhost:{}/", target.port()))).await;

    let response = get(&format!("http://{start}/"), LOOPBACK_OK).await.unwrap();
    assert_eq!(response.body.as_deref(), Some(&b"landed"[..]));
    let seen = target_seen.lock().unwrap();
    assert_eq!(seen[0]["user-agent"], "test");
    assert!(seen[0].get("x-secret").is_none());
}

#[tokio::test]
async fn refuses_a_redirect_to_a_private_address() {
    let (addr, _) = serve(|_| redirect("http://10.0.0.1/admin".into())).await;
    let error = get(&format!("http://{addr}/"), LOOPBACK_OK)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("private address"), "{error}");
}

#[tokio::test]
async fn stops_after_five_redirects() {
    let (addr, seen) = serve(|_| redirect("/again".into())).await;
    let error = get(&format!("http://{addr}/"), LOOPBACK_OK)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("too many redirects"), "{error}");
    assert_eq!(seen.lock().unwrap().len(), 6);
}

#[tokio::test]
async fn refuses_a_body_declared_over_the_cap() {
    let (addr, _) = serve(|_| "x".repeat(2048).into_response()).await;
    let error = get(&format!("http://{addr}/"), LOOPBACK_OK)
        .await
        .unwrap_err();
    assert!(
        matches!(error, UntrustedGetError::Declared(2048)),
        "{error}"
    );
}

#[tokio::test]
async fn refuses_a_streamed_body_that_runs_past_the_cap() {
    let (addr, _) = serve(|_| {
        let chunks = (0..4).map(|_| Ok::<_, std::io::Error>("x".repeat(512)));
        axum::body::Body::from_stream(futures_util::stream::iter(chunks)).into_response()
    })
    .await;
    let error = get(&format!("http://{addr}/"), LOOPBACK_OK)
        .await
        .unwrap_err();
    assert!(
        matches!(error, UntrustedGetError::Exceeded(1024)),
        "{error}"
    );
}
