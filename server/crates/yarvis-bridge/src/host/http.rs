//! The session and model channels: HTTP from the container, checked and
//! sent on with credentials the container never sees.

use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use bytes::Bytes;
use futures_util::{StreamExt, TryStreamExt};
use http::header::{self, HeaderMap, HeaderName, HeaderValue};
use http::{Method, Request, Response, StatusCode};
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt, Full, Limited, StreamBody};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::io::DuplexStream;

use super::HostConfig;
use crate::frame::Channel;

type BoxError = Box<dyn std::error::Error + Send + Sync>;
type Body = UnsyncBoxBody<Bytes, BoxError>;

/// Hook posts, MCP calls and gh reads are small.
const MAX_SESSION_BODY: usize = 1024 * 1024;
/// The API takes requests up to 32 MB.
const MAX_MODEL_BODY: usize = 32 * 1024 * 1024;
/// Request line and headers.
const MAX_HEAD: usize = 64 * 1024;

/// The hook and gh routes a build calls. Everything else under `/ingest`
/// (the channel relay, which container sessions don't run) and outside it
/// (the browser routes) is refused.
const INGEST_ROUTES: [&str; 6] = [
    "/ingest/attention",
    "/ingest/permission",
    "/ingest/permission/settled",
    "/ingest/activity",
    "/ingest/agent-session",
    "/ingest/github-read",
];

const MODEL_ROUTES: [&str; 2] = ["/v1/messages", "/v1/messages/count_tokens"];

/// Dropped from every request before it goes on: what would say who is
/// asking, and the hop-by-hop headers.
const DROPPED_REQUEST_HEADERS: [&str; 17] = [
    "authorization",
    "x-api-key",
    "x-yarvis-session-key",
    "x-yarvis-session-token",
    "x-yarvis-workspace",
    "cookie",
    "proxy-authorization",
    "host",
    "forwarded",
    "x-forwarded-for",
    "connection",
    "keep-alive",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

const DROPPED_RESPONSE_HEADERS: [&str; 9] = [
    "set-cookie",
    "connection",
    "keep-alive",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    // The body is streamed back, so hyper frames it itself.
    "content-length",
];

/// The beta that lets a subscription OAuth token call the Messages API.
const OAUTH_BETA: &str = "oauth-2025-04-20";

/// Where the session channel goes: the session listener, as the run's build
/// terminal.
pub struct SessionUpstream {
    /// The session listener's port on 127.0.0.1.
    pub port: u16,
    /// The build terminal's session key. An ingest body naming another is
    /// refused.
    pub session_key: String,
    /// Added to `/mcp` requests.
    pub mcp_headers: Vec<(String, String)>,
    /// Added to the allowed `/ingest/*` requests.
    pub ingest_headers: Vec<(String, String)>,
}

/// The credential the host side adds to model requests.
pub enum ModelCredential {
    /// Sent as `x-api-key`.
    ApiKey(String),
    /// A subscription token from `claude setup-token`, sent as a bearer
    /// token with the OAuth beta. UNVERIFIED: nothing here has checked that
    /// the API takes one through a gateway like this.
    OAuthToken(String),
    /// A local server that needs none.
    None,
}

pub struct ModelUpstream {
    /// The API's origin, or a local server's base URL. Requests go to it
    /// with the container's path appended.
    pub base_url: String,
    pub credential: ModelCredential,
}

#[derive(Clone)]
pub(super) struct Clients {
    session: reqwest::Client,
    model: reqwest::Client,
}

impl Clients {
    pub(super) fn new() -> Result<Self, String> {
        // Never a proxy from the server's environment, and never a redirect,
        // which would replay the credentials to wherever it pointed.
        let session = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .http1_only()
            .connect_timeout(Duration::from_secs(5))
            .build()
            .map_err(|e| format!("couldn't build the session client: {e}"))?;
        let model = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(600))
            .build()
            .map_err(|e| format!("couldn't build the model client: {e}"))?;
        Ok(Self { session, model })
    }
}

/// Serves HTTP/1.1 on one stream until the container closes it.
pub(super) async fn serve(
    stream: DuplexStream,
    channel: Channel,
    config: Arc<HostConfig>,
    clients: Clients,
) {
    let service = service_fn(move |request| {
        let config = config.clone();
        let clients = clients.clone();
        async move {
            Ok::<_, Infallible>(match channel {
                Channel::Model => model(request, &config, &clients).await,
                _ => session(request, &config, &clients).await,
            })
        }
    });
    let _ = hyper::server::conn::http1::Builder::new()
        .max_buf_size(MAX_HEAD)
        .serve_connection(TokioIo::new(stream), service)
        .await;
}

fn text(status: StatusCode, message: impl Into<String>) -> Response<Body> {
    let mut response = Response::new(
        Full::new(Bytes::from(message.into() + "\n"))
            .map_err(|never| match never {})
            .boxed_unsync(),
    );
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    response
}

fn refused(request: &Request<Incoming>) -> Response<Body> {
    text(
        StatusCode::FORBIDDEN,
        format!(
            "{} {} isn't allowed through the Yarvis bridge",
            request.method(),
            request.uri().path()
        ),
    )
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SessionRoute {
    Mcp,
    Ingest,
}

fn session_route(method: &Method, path: &str) -> Option<SessionRoute> {
    if path == "/mcp" && matches!(*method, Method::GET | Method::POST | Method::DELETE) {
        return Some(SessionRoute::Mcp);
    }
    (INGEST_ROUTES.contains(&path) && *method == Method::POST).then_some(SessionRoute::Ingest)
}

fn too_large(limit: usize) -> Response<Body> {
    text(
        StatusCode::PAYLOAD_TOO_LARGE,
        format!("the request is over the bridge's {limit}-byte limit"),
    )
}

/// A model request is sent on as it arrives, since prompts can be large and
/// nothing here reads them. The stream fails once it passes `limit` bytes,
/// which ends the upstream request, and `over` says why.
fn capped_stream(body: Incoming, limit: usize, over: Arc<AtomicBool>) -> reqwest::Body {
    let mut seen = 0usize;
    let stream = body.into_data_stream().map(move |chunk| {
        let chunk = chunk.map_err(|e| Box::new(e) as BoxError)?;
        seen = seen.saturating_add(chunk.len());
        if seen > limit {
            over.store(true, Ordering::SeqCst);
            return Err(BoxError::from("the request is over the bridge's limit"));
        }
        Ok(chunk)
    });
    reqwest::Body::wrap_stream(stream)
}

fn declares_more_than(headers: &HeaderMap, limit: usize) -> bool {
    headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .is_some_and(|len| len > limit as u64)
}

/// The body, or the response that refuses it. A declared length over the
/// limit is refused before any of the body is read.
async fn read_body(
    headers: &HeaderMap,
    body: Incoming,
    limit: usize,
) -> Result<Bytes, Box<Response<Body>>> {
    if declares_more_than(headers, limit) {
        return Err(Box::new(too_large(limit)));
    }
    match Limited::new(body, limit).collect().await {
        Ok(collected) => Ok(collected.to_bytes()),
        Err(e) if e.is::<http_body_util::LengthLimitError>() => Err(Box::new(too_large(limit))),
        Err(e) => Err(Box::new(text(
            StatusCode::BAD_REQUEST,
            format!("couldn't read the request: {e}"),
        ))),
    }
}

/// Refuses a config whose credentials can't be sent as headers, so a bad
/// secret fails the bridge's start instead of each request.
pub(super) fn check_config(config: &HostConfig) -> Result<(), String> {
    let session = &config.session;
    forwarded_headers(&HeaderMap::new(), &session.mcp_headers)?;
    forwarded_headers(&HeaderMap::new(), &session.ingest_headers)?;
    model_headers(&HeaderMap::new(), &config.model.credential).map(|_| ())
}

/// The container's headers, less the dropped ones, plus `added`.
fn forwarded_headers(from: &HeaderMap, added: &[(String, String)]) -> Result<HeaderMap, String> {
    let mut headers = from.clone();
    for name in DROPPED_REQUEST_HEADERS {
        headers.remove(name);
    }
    for (name, value) in added {
        let name = HeaderName::try_from(name.as_str()).map_err(|e| format!("{name}: {e}"))?;
        let value = HeaderValue::try_from(value.as_str()).map_err(|e| format!("{name}: {e}"))?;
        headers.insert(name, value);
    }
    Ok(headers)
}

/// Whether an ingest body names a session other than the build terminal's.
/// Only a top-level `sessionKey` is read: that is where the hooks put it.
fn names_another_session(body: &[u8], session_key: &str) -> bool {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v.get("sessionKey").cloned())
        .is_some_and(|key| key.as_str() != Some(session_key))
}

async fn session(
    request: Request<Incoming>,
    config: &HostConfig,
    clients: &Clients,
) -> Response<Body> {
    let Some(route) = session_route(request.method(), request.uri().path()) else {
        return refused(&request);
    };
    let upstream = &config.session;
    let added = match route {
        SessionRoute::Mcp => &upstream.mcp_headers,
        SessionRoute::Ingest => &upstream.ingest_headers,
    };
    let (parts, body) = request.into_parts();
    let body = match read_body(&parts.headers, body, MAX_SESSION_BODY).await {
        Ok(body) => body,
        Err(response) => return *response,
    };
    if route == SessionRoute::Ingest && names_another_session(&body, &upstream.session_key) {
        return text(
            StatusCode::FORBIDDEN,
            "this bridge speaks only for its own build terminal",
        );
    }
    let mut headers = match forwarded_headers(&parts.headers, added) {
        Ok(headers) => headers,
        Err(e) => return text(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    // The session listener refuses any Host that isn't loopback.
    headers.insert(
        header::HOST,
        HeaderValue::from_str(&format!("127.0.0.1:{}", upstream.port))
            .unwrap_or(HeaderValue::from_static("127.0.0.1")),
    );
    let url = format!(
        "http://127.0.0.1:{}{}",
        upstream.port,
        parts.uri.path_and_query().map_or("/", |p| p.as_str())
    );
    let sent = clients
        .session
        .request(parts.method, url)
        .headers(headers)
        .body(body)
        .send()
        .await;
    relay(sent)
}

fn model_headers(from: &HeaderMap, credential: &ModelCredential) -> Result<HeaderMap, String> {
    let mut headers = forwarded_headers(from, &[])?;
    match credential {
        ModelCredential::ApiKey(key) => {
            let value = HeaderValue::try_from(key.as_str())
                .map_err(|_| "the factory API key has a character a header can't hold")?;
            headers.insert("x-api-key", value);
        }
        ModelCredential::OAuthToken(token) => {
            let value = HeaderValue::try_from(format!("Bearer {token}"))
                .map_err(|_| "the factory OAuth token has a character a header can't hold")?;
            headers.insert(header::AUTHORIZATION, value);
            let betas = headers
                .get_all("anthropic-beta")
                .iter()
                .filter_map(|v| v.to_str().ok())
                .flat_map(|v| v.split(','))
                .map(str::trim)
                .filter(|b| !b.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>();
            let mut joined = betas.clone();
            if !betas.iter().any(|b| b == OAUTH_BETA) {
                joined.push(OAUTH_BETA.to_string());
            }
            let value = HeaderValue::try_from(joined.join(","))
                .map_err(|_| "the container's anthropic-beta header isn't text")?;
            headers.insert("anthropic-beta", value);
        }
        ModelCredential::None => {}
    }
    Ok(headers)
}

async fn model(
    request: Request<Incoming>,
    config: &HostConfig,
    clients: &Clients,
) -> Response<Body> {
    if !(MODEL_ROUTES.contains(&request.uri().path()) && request.method() == Method::POST) {
        return refused(&request);
    }
    let upstream = &config.model;
    let (parts, body) = request.into_parts();
    if declares_more_than(&parts.headers, MAX_MODEL_BODY) {
        return too_large(MAX_MODEL_BODY);
    }
    let over = Arc::new(AtomicBool::new(false));
    let body = capped_stream(body, MAX_MODEL_BODY, over.clone());
    let headers = match model_headers(&parts.headers, &upstream.credential) {
        Ok(headers) => headers,
        Err(e) => return text(StatusCode::BAD_REQUEST, e),
    };
    let url = format!(
        "{}{}",
        upstream.base_url.trim_end_matches('/'),
        parts.uri.path_and_query().map_or("/", |p| p.as_str())
    );
    let sent = clients
        .model
        .request(parts.method, url)
        .headers(headers)
        .body(body)
        .send()
        .await;
    if over.load(Ordering::SeqCst) {
        return too_large(MAX_MODEL_BODY);
    }
    relay(sent)
}

/// The upstream response, streamed back.
fn relay(sent: reqwest::Result<reqwest::Response>) -> Response<Body> {
    let upstream = match sent {
        Ok(upstream) => upstream,
        // The error can name the URL, which is ours, not a secret, but it
        // tells the container nothing it needs.
        Err(_) => return text(StatusCode::BAD_GATEWAY, "the bridge couldn't reach it"),
    };
    let status = upstream.status();
    let mut headers = upstream.headers().clone();
    for name in DROPPED_RESPONSE_HEADERS {
        headers.remove(name);
    }
    let body = StreamBody::new(
        upstream
            .bytes_stream()
            .map_ok(hyper::body::Frame::data)
            .map_err(|e| Box::new(e) as BoxError),
    );
    let mut response = Response::new(BodyExt::boxed_unsync(body));
    *response.status_mut() = status;
    *response.headers_mut() = headers;
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_listed_session_routes_pass() {
        assert_eq!(
            session_route(&Method::POST, "/mcp"),
            Some(SessionRoute::Mcp)
        );
        assert_eq!(session_route(&Method::GET, "/mcp"), Some(SessionRoute::Mcp));
        for path in INGEST_ROUTES {
            assert_eq!(
                session_route(&Method::POST, path),
                Some(SessionRoute::Ingest),
                "{path}"
            );
            assert_eq!(session_route(&Method::GET, path), None, "{path}");
        }
        for path in [
            "/ingest/channel/next",
            "/ingest/channel/reply",
            "/ingest/activity/stream",
            "/browser/next",
            "/mcp/",
            "/mcp/../browser/next",
            "/ingest/attention/",
            "/INGEST/attention",
            "/ingest/%61ttention",
            "/",
        ] {
            assert_eq!(session_route(&Method::POST, path), None, "{path}");
        }
        assert_eq!(session_route(&Method::PUT, "/mcp"), None);
    }

    #[test]
    fn the_containers_credentials_are_replaced() {
        let mut from = HeaderMap::new();
        for (name, value) in [
            ("authorization", "Bearer from-the-container"),
            ("x-yarvis-session-key", "ws-claude:other"),
            ("x-yarvis-session-token", "forged"),
            ("x-yarvis-workspace", "another"),
            ("cookie", "a=b"),
            ("content-type", "application/json"),
            ("mcp-session-id", "abc"),
        ] {
            from.append(name, HeaderValue::from_static(value));
        }
        let headers = forwarded_headers(
            &from,
            &[
                ("authorization".into(), "Bearer real".into()),
                ("x-yarvis-session-key".into(), "ws-claude:mine".into()),
            ],
        )
        .unwrap();
        assert_eq!(headers["authorization"], "Bearer real");
        assert_eq!(headers.get_all("authorization").iter().count(), 1);
        assert_eq!(headers["x-yarvis-session-key"], "ws-claude:mine");
        for gone in ["x-yarvis-session-token", "x-yarvis-workspace", "cookie"] {
            assert!(headers.get(gone).is_none(), "{gone}");
        }
        assert_eq!(headers["content-type"], "application/json");
        assert_eq!(headers["mcp-session-id"], "abc");
    }

    #[test]
    fn an_ingest_body_may_name_only_the_build_terminal() {
        let mine = "ws-claude:1";
        assert!(!names_another_session(
            br#"{"sessionKey":"ws-claude:1"}"#,
            mine
        ));
        assert!(!names_another_session(br#"{"kind":"stop"}"#, mine));
        assert!(!names_another_session(b"not json", mine));
        assert!(names_another_session(
            br#"{"sessionKey":"ws-claude:2"}"#,
            mine
        ));
        assert!(names_another_session(br#"{"sessionKey":7}"#, mine));
    }

    #[test]
    fn an_api_key_replaces_the_containers_placeholder() {
        let mut from = HeaderMap::new();
        from.insert("x-api-key", HeaderValue::from_static("placeholder"));
        from.insert("authorization", HeaderValue::from_static("Bearer x"));
        let headers = model_headers(&from, &ModelCredential::ApiKey("real".into())).unwrap();
        assert_eq!(headers["x-api-key"], "real");
        assert!(headers.get("authorization").is_none());
    }

    #[test]
    fn an_oauth_token_goes_as_a_bearer_with_the_oauth_beta() {
        let mut from = HeaderMap::new();
        from.insert("x-api-key", HeaderValue::from_static("placeholder"));
        from.insert(
            "anthropic-beta",
            HeaderValue::from_static("interleaved-thinking-2025-05-14, fine-grained"),
        );
        let headers = model_headers(&from, &ModelCredential::OAuthToken("tok".into())).unwrap();
        assert!(headers.get("x-api-key").is_none());
        assert_eq!(headers["authorization"], "Bearer tok");
        assert_eq!(
            headers["anthropic-beta"],
            "interleaved-thinking-2025-05-14,fine-grained,oauth-2025-04-20"
        );
        // Not added twice.
        let again = model_headers(&headers, &ModelCredential::OAuthToken("tok".into())).unwrap();
        assert_eq!(
            again["anthropic-beta"],
            "interleaved-thinking-2025-05-14,fine-grained,oauth-2025-04-20"
        );
    }

    #[test]
    fn a_local_model_gets_no_credential() {
        let mut from = HeaderMap::new();
        from.insert("x-api-key", HeaderValue::from_static("placeholder"));
        let headers = model_headers(&from, &ModelCredential::None).unwrap();
        assert!(headers.get("x-api-key").is_none());
        assert!(headers.get("authorization").is_none());
    }
}
