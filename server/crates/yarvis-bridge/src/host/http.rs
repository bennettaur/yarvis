//! The session and model channels: HTTP from the container, checked and
//! sent on with credentials the container never sees.

use std::collections::HashSet;
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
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
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};
use tokio::time::Instant;

use super::{HostConfig, inspect};
use crate::frame::Channel;

type BoxError = Box<dyn std::error::Error + Send + Sync>;
pub(super) type Body = UnsyncBoxBody<Bytes, BoxError>;

/// Hook posts, MCP calls and gh reads are small.
const MAX_SESSION_BODY: usize = 1024 * 1024;
/// The API takes requests up to 32 MB.
const MAX_MODEL_BODY: usize = 32 * 1024 * 1024;
/// Request line and headers.
pub(super) const MAX_HEAD: usize = 64 * 1024;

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
const DROPPED_REQUEST_HEADERS: [&str; 18] = [
    "authorization",
    "x-api-key",
    "x-yarvis-session-key",
    "x-yarvis-session-token",
    "x-yarvis-workspace",
    "x-yarvis-workspace-id",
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

/// The `anthropic-beta` values the container may send: what Claude Code
/// 2.1.347 sends. An unknown one is dropped and logged, so a Claude
/// Code update that adds one shows up in the server log instead of breaking
/// builds, and nothing turns on a beta that reaches out (web fetch, MCP
/// servers, code execution) without passing here.
pub const ALLOWED_BETAS: [&str; 8] = [
    "advanced-tool-use-2025-11-20",
    "claude-code-20250219",
    "context-management-2025-06-27",
    "effort-2025-11-24",
    "interleaved-thinking-2025-05-14",
    "mid-conversation-tool-changes-2026-07-01",
    "per-turn-control-2026-07-01",
    "thinking-token-count-2026-05-13",
];

/// The model response headers Claude Code reads, plus the rate-limit family.
/// The rest, the organization id among them, stays on the host.
const MODEL_RESPONSE_HEADERS: [&str; 5] = [
    "content-type",
    "request-id",
    "retry-after",
    "retry-after-ms",
    "x-should-retry",
];
const RATE_LIMIT_HEADERS: &str = "anthropic-ratelimit-";

/// Where the session channel goes: the session listener, as the run's build
/// terminal.
pub struct SessionUpstream {
    /// The session listener's port on 127.0.0.1.
    pub port: u16,
    /// The build terminal's session key. An ingest body naming another is
    /// refused.
    pub session_key: String,
    /// The run's workspace. An attention body naming another, or none, is
    /// refused.
    pub workspace_id: String,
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

/// A session route that stays quiet longer than this has stalled. MCP tool
/// calls send progress every 30 seconds, since Claude Code drops a silent one
/// after five minutes.
const SESSION_READ_TIMEOUT: Duration = Duration::from_secs(6 * 60);
/// `/ingest/permission` holds a request open for up to a day, waiting for the
/// user (`PERMISSION_HOLD` in the server). A little past that is a stall.
const PERMISSION_TIMEOUT: Duration = Duration::from_secs(86_400 + 60);
/// The container has this long to send a request's head.
pub(super) const HEAD_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone)]
pub(super) struct Clients {
    session: reqwest::Client,
    permission: reqwest::Client,
    model: reqwest::Client,
    /// One bridge's upload slots and unknown-beta log, shared by its streams.
    uploads: Arc<Semaphore>,
    dropped_betas: Arc<LogOnce>,
    refused_fields: Arc<LogOnce>,
}

impl Clients {
    pub(super) fn new() -> Result<Self, String> {
        // Never a proxy from the server's environment, and never a redirect,
        // which would replay the credentials to wherever it pointed.
        let session_client = || {
            reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .http1_only()
                .connect_timeout(Duration::from_secs(5))
        };
        let session = session_client()
            .read_timeout(SESSION_READ_TIMEOUT)
            .build()
            .map_err(|e| format!("couldn't build the session client: {e}"))?;
        let permission = session_client()
            .timeout(PERMISSION_TIMEOUT)
            .build()
            .map_err(|e| format!("couldn't build the session client: {e}"))?;
        let model = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(600))
            .build()
            .map_err(|e| format!("couldn't build the model client: {e}"))?;
        Ok(Self {
            session,
            permission,
            model,
            uploads: Arc::new(Semaphore::new(MAX_UPLOADS)),
            dropped_betas: Arc::new(LogOnce::new("dropped the anthropic-beta value")),
            refused_fields: Arc::new(LogOnce::new("refused a model request field")),
        })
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
        .timer(hyper_util::rt::TokioTimer::new())
        .header_read_timeout(HEAD_TIMEOUT)
        .serve_connection(TokioIo::new(stream), service)
        .await;
}

pub(super) fn text(status: StatusCode, message: impl Into<String>) -> Response<Body> {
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

/// How many chunks the checker may fall behind the upload.
const CHECK_QUEUE: usize = 8;
/// Model request bodies uploading at once per bridge. Each holds a checker
/// thread, and the parser can copy a string as long as the body.
pub(super) const MAX_UPLOADS: usize = 8;
/// How long a request waits for an upload slot before a 429.
const UPLOAD_QUEUE_WAIT: Duration = seconds(5);
/// A body with nothing new for this long has stalled.
const UPLOAD_IDLE: Duration = seconds(60);
/// The longest a whole body may take to arrive.
const UPLOAD_DEADLINE: Duration = seconds(10 * 60);

/// Tests run these timeouts at a hundredth of the time. They can't pause the
/// clock: tokio holds it still while the checker's blocking thread runs.
const fn seconds(n: u64) -> Duration {
    if cfg!(test) {
        Duration::from_millis(n * 10)
    } else {
        Duration::from_secs(n)
    }
}
/// Distinct unknown betas, or refused fields, logged per bridge.
const MAX_LOGGED: usize = 20;

/// A model request body on its way upstream. It fails once it passes the
/// cap, and, when `checked`, once the checker refuses it. The newest chunk
/// is always held back, and the last one goes only after the checker passed
/// the whole body, so a refused request never reaches the API whole.
struct Gate {
    body: http_body_util::BodyDataStream<Incoming>,
    held: Option<Bytes>,
    feed: Option<mpsc::Sender<Bytes>>,
    verdict: Option<tokio::task::JoinHandle<Result<(), String>>>,
    seen: usize,
    limit: usize,
    stop: Arc<Mutex<Option<Stopped>>>,
    finished: bool,
    /// The upload slot, given back once the body has ended or been cut.
    permit: Option<OwnedSemaphorePermit>,
    deadline: Instant,
}

/// Why the bridge cut a model request off.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Stopped {
    TooLarge,
    Refused(String),
    TimedOut,
}

impl Gate {
    fn new(
        body: Incoming,
        limit: usize,
        checked: Option<Arc<LogOnce>>,
        permit: OwnedSemaphorePermit,
    ) -> (Self, Arc<Mutex<Option<Stopped>>>) {
        let stop = Arc::new(Mutex::new(None));
        let (feed, verdict) = if let Some(refused_fields) = checked {
            let (sender, receiver) = mpsc::channel(CHECK_QUEUE);
            let verdict = tokio::task::spawn_blocking(move || {
                let chunks = inspect::Chunks {
                    receiver,
                    current: Bytes::new(),
                };
                inspect::check(chunks, &|field| refused_fields.log(field.as_bytes()))
            });
            (Some(sender), Some(verdict))
        } else {
            (None, None)
        };
        let gate = Self {
            body: body.into_data_stream(),
            held: None,
            feed,
            verdict,
            seen: 0,
            limit,
            stop: stop.clone(),
            finished: false,
            permit: Some(permit),
            deadline: Instant::now() + UPLOAD_DEADLINE,
        };
        (gate, stop)
    }

    fn cut(&mut self, why: Stopped) -> BoxError {
        self.finished = true;
        self.permit = None;
        let message = match &why {
            Stopped::TooLarge => "the request is over the bridge's limit".to_string(),
            Stopped::Refused(why) => why.clone(),
            Stopped::TimedOut => "the request body stalled".to_string(),
        };
        *self.stop.lock().unwrap_or_else(|e| e.into_inner()) = Some(why);
        BoxError::from(message)
    }

    /// The checker's answer, once it has stopped reading.
    async fn verdict(&mut self) -> Result<(), String> {
        match self.verdict.take() {
            Some(verdict) => verdict
                .await
                .unwrap_or_else(|_| Err("the bridge couldn't check this request".into())),
            None => Ok(()),
        }
    }

    async fn next(mut self) -> Option<(Result<Bytes, BoxError>, Self)> {
        if self.finished {
            return None;
        }
        loop {
            // The checker can refuse before the container sends more, so its
            // answer is waited on beside the next chunk.
            let wait_until = self.deadline.min(Instant::now() + UPLOAD_IDLE);
            let chunk = tokio::time::timeout_at(wait_until, self.body.next());
            let next = match self.verdict.as_mut() {
                Some(verdict) => tokio::select! {
                    next = chunk => next,
                    checked = verdict => {
                        self.verdict = None;
                        let why = match checked {
                            Ok(Err(why)) => why,
                            // It can't pass before the body ends.
                            Ok(Ok(())) => "the request ended early".into(),
                            Err(_) => "the bridge couldn't check this request".into(),
                        };
                        let error = self.cut(Stopped::Refused(why));
                        return Some((Err(error), self));
                    }
                },
                None => chunk.await,
            };
            let Ok(next) = next else {
                let error = self.cut(Stopped::TimedOut);
                return Some((Err(error), self));
            };
            match next {
                Some(Ok(chunk)) => {
                    self.seen = self.seen.saturating_add(chunk.len());
                    if self.seen > self.limit {
                        let error = self.cut(Stopped::TooLarge);
                        return Some((Err(error), self));
                    }
                    let fed = match &self.feed {
                        Some(feed) => feed.send(chunk.clone()).await.is_ok(),
                        None => true,
                    };
                    if !fed {
                        // The checker stopped reading early: it refused.
                        let why = self.verdict().await.err().unwrap_or_default();
                        let error = self.cut(Stopped::Refused(why));
                        return Some((Err(error), self));
                    }
                    if let Some(previous) = self.held.replace(chunk) {
                        return Some((Ok(previous), self));
                    }
                }
                Some(Err(e)) => {
                    self.finished = true;
                    return Some((Err(Box::new(e)), self));
                }
                None => {
                    self.feed = None;
                    if let Err(why) = self.verdict().await {
                        let error = self.cut(Stopped::Refused(why));
                        return Some((Err(error), self));
                    }
                    self.finished = true;
                    self.permit = None;
                    return self.held.take().map(|last| (Ok(last), self));
                }
            }
        }
    }

    fn into_body(self) -> reqwest::Body {
        reqwest::Body::wrap_stream(futures_util::stream::unfold(self, Gate::next))
    }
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
    model_headers(&HeaderMap::new(), &config.model.credential, &mut |_| {}).map(|_| ())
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

/// Whether an ingest body speaks for anyone but the build terminal: another
/// session key, or, on `/ingest/attention`, any workspace but the run's.
/// Only top-level fields are read: that is where the hooks put them.
fn names_someone_else(path: &str, body: &[u8], upstream: &SessionUpstream) -> bool {
    let parsed = serde_json::from_slice::<serde_json::Value>(body).ok();
    let field = |name: &str| parsed.as_ref().and_then(|v| v.get(name));
    let other_session =
        field("sessionKey").is_some_and(|key| key.as_str() != Some(upstream.session_key.as_str()));
    let other_workspace = path == "/ingest/attention"
        && field("workspaceId").and_then(|w| w.as_str()) != Some(upstream.workspace_id.as_str());
    other_session || other_workspace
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
    if route == SessionRoute::Ingest && names_someone_else(parts.uri.path(), &body, upstream) {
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
    let client = if parts.uri.path() == "/ingest/permission" {
        &clients.permission
    } else {
        &clients.session
    };
    let sent = client
        .request(parts.method, url)
        .headers(headers)
        .body(body)
        .send()
        .await;
    relay(sent, session_response_header)
}

fn session_response_header(name: &str) -> bool {
    !DROPPED_RESPONSE_HEADERS.contains(&name)
}

fn model_response_header(name: &str) -> bool {
    MODEL_RESPONSE_HEADERS.contains(&name) || name.starts_with(RATE_LIMIT_HEADERS)
}

fn model_headers(
    from: &HeaderMap,
    credential: &ModelCredential,
    dropped: &mut dyn FnMut(&[u8]),
) -> Result<HeaderMap, String> {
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
        }
        ModelCredential::None => {}
    }
    let mut betas = allowed_betas(from, dropped);
    if matches!(credential, ModelCredential::OAuthToken(_)) && !betas.contains(&OAUTH_BETA) {
        betas.push(OAUTH_BETA);
    }
    headers.remove("anthropic-beta");
    if !betas.is_empty() {
        // Every value is one of ours, so this is always a valid header.
        let value = HeaderValue::try_from(betas.join(","))
            .map_err(|_| "an allowed beta isn't a header value")?;
        headers.insert("anthropic-beta", value);
    }
    Ok(headers)
}

/// The container's betas that are on the list, as the list spells them.
/// The rest are handed to `dropped`.
fn allowed_betas(from: &HeaderMap, dropped: &mut dyn FnMut(&[u8])) -> Vec<&'static str> {
    let mut kept = Vec::new();
    let sent = from
        .get_all("anthropic-beta")
        .iter()
        .flat_map(|v| v.as_bytes().split(|b| *b == b','))
        .map(<[u8]>::trim_ascii)
        .filter(|b| !b.is_empty());
    for beta in sent {
        match ALLOWED_BETAS
            .iter()
            .chain([&OAUTH_BETA])
            .find(|allowed| allowed.as_bytes() == beta)
        {
            Some(allowed) if !kept.contains(allowed) => kept.push(*allowed),
            Some(_) => {}
            None => dropped(beta),
        }
    }
    kept
}

/// Logs each distinct value once per bridge, and at most [`MAX_LOGGED`]
/// of them, so a container can't fill the log by inventing names.
#[derive(Default)]
pub(super) struct LogOnce {
    what: &'static str,
    seen: Mutex<HashSet<Vec<u8>>>,
}

impl LogOnce {
    fn new(what: &'static str) -> Self {
        Self {
            what,
            seen: Mutex::default(),
        }
    }

    fn log(&self, value: &[u8]) {
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        if seen.len() < MAX_LOGGED && seen.insert(value.to_vec()) {
            tracing::warn!("[factory] bridge {} {}", self.what, printable(value));
        }
    }
}

/// Container-written bytes made safe for one log line.
pub(super) fn printable(bytes: &[u8]) -> String {
    const MAX: usize = 200;
    let text = String::from_utf8_lossy(&bytes[..bytes.len().min(MAX)]);
    text.escape_default().to_string()
}

async fn model(
    request: Request<Incoming>,
    config: &HostConfig,
    clients: &Clients,
) -> Response<Body> {
    // Claude Code adds `?beta=true`; nothing else goes through.
    let query_ok = matches!(request.uri().query(), None | Some("beta=true"));
    if !(MODEL_ROUTES.contains(&request.uri().path())
        && request.method() == Method::POST
        && query_ok)
    {
        return refused(&request);
    }
    let upstream = &config.model;
    let (parts, body) = request.into_parts();
    if declares_more_than(&parts.headers, MAX_MODEL_BODY) {
        return too_large(MAX_MODEL_BODY);
    }
    let permit = match tokio::time::timeout(
        UPLOAD_QUEUE_WAIT,
        clients.uploads.clone().acquire_owned(),
    )
    .await
    {
        Ok(Ok(permit)) => permit,
        _ => {
            return text(
                StatusCode::TOO_MANY_REQUESTS,
                "too many model requests are uploading at once",
            );
        }
    };
    // A local server bills nobody and reaches nothing on its own.
    let checked = (!matches!(upstream.credential, ModelCredential::None))
        .then(|| clients.refused_fields.clone());
    let (gate, stop) = Gate::new(body, MAX_MODEL_BODY, checked, permit);
    let body = gate.into_body();
    let dropped = &clients.dropped_betas;
    let headers = match model_headers(&parts.headers, &upstream.credential, &mut |beta| {
        dropped.log(beta)
    }) {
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
    let stopped = stop.lock().unwrap_or_else(|e| e.into_inner()).clone();
    match stopped {
        Some(Stopped::TooLarge) => too_large(MAX_MODEL_BODY),
        Some(Stopped::Refused(why)) => text(StatusCode::BAD_REQUEST, why),
        Some(Stopped::TimedOut) => text(
            StatusCode::REQUEST_TIMEOUT,
            "the request body stopped arriving or took too long",
        ),
        None => relay(sent, model_response_header),
    }
}

/// The upstream response, streamed back with the headers `keep` passes.
pub(super) fn relay(
    sent: reqwest::Result<reqwest::Response>,
    keep: fn(&str) -> bool,
) -> Response<Body> {
    let upstream = match sent {
        Ok(upstream) => upstream,
        // The error can name the URL, which is ours, not a secret, but it
        // tells the container nothing it needs.
        Err(_) => return text(StatusCode::BAD_GATEWAY, "the bridge couldn't reach it"),
    };
    let status = upstream.status();
    let mut headers = HeaderMap::new();
    for (name, value) in upstream.headers() {
        if keep(name.as_str()) {
            headers.append(name.clone(), value.clone());
        }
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
        let mine = SessionUpstream {
            port: 1,
            session_key: "ws-claude:1".into(),
            workspace_id: "1".into(),
            mcp_headers: Vec::new(),
            ingest_headers: Vec::new(),
        };
        let activity = "/ingest/activity";
        assert!(!names_someone_else(
            activity,
            br#"{"sessionKey":"ws-claude:1"}"#,
            &mine
        ));
        assert!(!names_someone_else(activity, br#"{"kind":"stop"}"#, &mine));
        assert!(!names_someone_else(activity, b"not json", &mine));
        assert!(names_someone_else(
            activity,
            br#"{"sessionKey":"ws-claude:2"}"#,
            &mine
        ));
        assert!(names_someone_else(activity, br#"{"sessionKey":7}"#, &mine));
    }

    #[test]
    fn an_attention_body_must_name_the_runs_workspace() {
        let mine = SessionUpstream {
            port: 1,
            session_key: "ws-claude:1".into(),
            workspace_id: "1".into(),
            mcp_headers: Vec::new(),
            ingest_headers: Vec::new(),
        };
        let attention = "/ingest/attention";
        let body = |workspace: &str| {
            format!(r#"{{"sessionKey":"ws-claude:1","kind":"stop"{workspace}}}"#).into_bytes()
        };
        assert!(!names_someone_else(
            attention,
            &body(r#","workspaceId":"1""#),
            &mine
        ));
        assert!(names_someone_else(
            attention,
            &body(r#","workspaceId":"2""#),
            &mine
        ));
        assert!(names_someone_else(attention, &body(""), &mine));
        assert!(names_someone_else(attention, b"not json", &mine));
    }

    #[test]
    fn an_api_key_replaces_the_containers_placeholder() {
        let mut from = HeaderMap::new();
        from.insert("x-api-key", HeaderValue::from_static("placeholder"));
        from.insert("authorization", HeaderValue::from_static("Bearer x"));
        let headers =
            model_headers(&from, &ModelCredential::ApiKey("real".into()), &mut |_| {}).unwrap();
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
        let headers = model_headers(
            &from,
            &ModelCredential::OAuthToken("tok".into()),
            &mut |_| {},
        )
        .unwrap();
        assert!(headers.get("x-api-key").is_none());
        assert_eq!(headers["authorization"], "Bearer tok");
        assert_eq!(
            headers["anthropic-beta"],
            "interleaved-thinking-2025-05-14,oauth-2025-04-20"
        );
        // Not added twice.
        let again = model_headers(
            &headers,
            &ModelCredential::OAuthToken("tok".into()),
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(
            again["anthropic-beta"],
            "interleaved-thinking-2025-05-14,oauth-2025-04-20"
        );
    }

    #[test]
    fn only_listed_betas_go_on() {
        let mut from = HeaderMap::new();
        from.append(
            "anthropic-beta",
            HeaderValue::from_static("web-fetch-2025-09-10, claude-code-20250219"),
        );
        from.append(
            "anthropic-beta",
            HeaderValue::from_static("mcp-client-2025-11-20,claude-code-20250219,,"),
        );
        for credential in [ModelCredential::ApiKey("k".into()), ModelCredential::None] {
            let headers = model_headers(&from, &credential, &mut |_| {}).unwrap();
            assert_eq!(headers["anthropic-beta"], "claude-code-20250219");
        }
        let mut unknown = HeaderMap::new();
        unknown.insert(
            "anthropic-beta",
            HeaderValue::from_static("files-api-2025-04-14"),
        );
        let headers =
            model_headers(&unknown, &ModelCredential::ApiKey("k".into()), &mut |_| {}).unwrap();
        assert!(headers.get("anthropic-beta").is_none());
    }

    #[test]
    fn each_unknown_beta_is_logged_once_and_only_so_many() {
        let dropped = LogOnce::new("test");
        for _ in 0..3 {
            dropped.log(b"files-api-2025-04-14");
        }
        let seen = |d: &LogOnce| d.seen.lock().unwrap().len();
        assert_eq!(seen(&dropped), 1);
        for i in 0..100 {
            dropped.log(format!("invented-{i}").as_bytes());
        }
        assert_eq!(seen(&dropped), MAX_LOGGED);
    }

    #[test]
    fn model_responses_keep_only_what_claude_code_reads() {
        for name in [
            "content-type",
            "request-id",
            "retry-after",
            "anthropic-ratelimit-unified-status",
            "anthropic-ratelimit-input-tokens-remaining",
        ] {
            assert!(model_response_header(name), "{name}");
        }
        for name in [
            "anthropic-organization-id",
            "set-cookie",
            "cf-ray",
            "via",
            "content-length",
        ] {
            assert!(!model_response_header(name), "{name}");
        }
    }

    #[test]
    fn container_text_is_logged_on_one_line() {
        assert_eq!(printable(b"a\nb\x1b[2J"), "a\\nb\\u{1b}[2J");
    }

    #[test]
    fn a_local_model_gets_no_credential() {
        let mut from = HeaderMap::new();
        from.insert("x-api-key", HeaderValue::from_static("placeholder"));
        let headers = model_headers(&from, &ModelCredential::None, &mut |_| {}).unwrap();
        assert!(headers.get("x-api-key").is_none());
        assert!(headers.get("authorization").is_none());
    }
}
