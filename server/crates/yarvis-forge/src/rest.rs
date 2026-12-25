//! The HTTP plumbing the Azure DevOps, Azure Boards and JIRA clients share.
//!
//! Every request carries the user's credential, so a client can't be built for
//! a base URL outside the provider's hosts, and a redirect is followed only
//! within the original origin.

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use futures_util::future::BoxFuture;
use reqwest::Method;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue};
use serde::de::DeserializeOwned;
use serde_json::Value;
use yarvis_llm::url_safety::{OutboundUrlOptions, validate_outbound_url};

const MAX_REDIRECTS: usize = 5;

/// A failed call to a provider. The message never holds the credential.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ClientError {
    /// The base URL isn't one the credential may be sent to.
    #[error("{0}")]
    BaseUrl(String),
    #[error("{message}")]
    Status { status: u16, message: String },
    #[error("request failed: {0}")]
    Transport(String),
    #[error("unexpected response: {0}")]
    Response(String),
    /// Not sent, because it would land on other code than the user saw. The
    /// message is for the user.
    #[error("{0}")]
    Refused(String),
}

#[derive(Debug, Clone)]
pub struct Request {
    pub method: Method,
    pub url: String,
    pub headers: HeaderMap,
    pub body: Option<Vec<u8>>,
}

#[derive(Debug, Clone)]
pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

impl Response {
    pub fn is_ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn json<T: DeserializeOwned>(&self) -> Result<T, ClientError> {
        serde_json::from_slice(&self.body).map_err(|e| ClientError::Response(e.to_string()))
    }
}

/// What sends a client's requests. Tests supply their own.
pub trait Transport: Send + Sync {
    fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, ClientError>>;
}

struct HttpTransport(reqwest::Client);

/// One client for the process, so connections to a host are pooled across
/// requests rather than rebuilt for each.
static HTTP: LazyLock<Arc<HttpTransport>> = LazyLock::new(|| {
    yarvis_llm::http::ensure_crypto_provider();
    let same_origin = reqwest::redirect::Policy::custom(|attempt| {
        let first = attempt.previous().first().map(url::Url::origin);
        if attempt.previous().len() > MAX_REDIRECTS || first != Some(attempt.url().origin()) {
            attempt.stop()
        } else {
            attempt.follow()
        }
    });
    let client = reqwest::Client::builder()
        .redirect(same_origin)
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(300))
        .build()
        .expect("the TLS backend initializes");
    Arc::new(HttpTransport(client))
});

pub(crate) fn default_transport() -> Arc<dyn Transport> {
    HTTP.clone()
}

impl Transport for HttpTransport {
    fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, ClientError>> {
        Box::pin(async move {
            // The URL is left out of errors: its query can hold the user's search text.
            let failed = |e: reqwest::Error| ClientError::Transport(with_causes(&e.without_url()));
            let mut builder = self
                .0
                .request(request.method, &request.url)
                .headers(request.headers);
            if let Some(body) = request.body {
                builder = builder.body(body);
            }
            let response = builder.send().await.map_err(failed)?;
            let status = response.status().as_u16();
            let body = response.bytes().await.map_err(failed)?.to_vec();
            Ok(Response { status, body })
        })
    }
}

// reqwest's own message leaves out the cause (DNS, TLS, refused, timed out).
fn with_causes(error: &dyn std::error::Error) -> String {
    let mut message = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        message.push_str(&format!(": {cause}"));
        source = cause.source();
    }
    message
}

/// The string, or empty when `value` isn't one.
pub(crate) fn string(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

/// The array's entries, or none when `value` isn't an array.
pub(crate) fn items(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

/// Accepts `base_url` only when it passes the outbound URL guard, is https and
/// its host is `host_allowed`.
pub(crate) fn is_allowed_base_url(base_url: &str, host_allowed: impl Fn(&str) -> bool) -> bool {
    validate_outbound_url(base_url, OutboundUrlOptions::default())
        .is_ok_and(|url| url.scheme() == "https" && url.host_str().is_some_and(host_allowed))
}

/// A JSON request with HTTP Basic auth for `user` and `token`.
pub(crate) fn request(
    method: Method,
    url: String,
    user: &str,
    token: &str,
    content_type: Option<&'static str>,
    body: Option<Vec<u8>>,
) -> Result<Request, ClientError> {
    let basic = format!("Basic {}", STANDARD.encode(format!("{user}:{token}")));
    let mut auth = HeaderValue::from_str(&basic)
        .map_err(|_| ClientError::Transport("invalid credential".into()))?;
    auth.set_sensitive(true);
    let mut headers = HeaderMap::new();
    headers.insert(AUTHORIZATION, auth);
    headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
    if let Some(content_type) = content_type {
        headers.insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    }
    Ok(Request {
        method,
        url,
        headers,
        body,
    })
}

pub(crate) fn json_bytes(value: &impl serde::Serialize) -> Result<Vec<u8>, ClientError> {
    serde_json::to_vec(value).map_err(|e| ClientError::Response(e.to_string()))
}

/// JavaScript's `encodeURIComponent`.
pub(crate) fn encode_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
pub(crate) mod testing {
    use std::sync::{Arc, Mutex};

    use serde_json::Value;

    use super::*;

    type Reply = Box<dyn Fn(&Request) -> (u16, Value) + Send + Sync>;

    /// A transport answering from `reply` and keeping every request it got.
    pub struct Fake {
        reply: Reply,
        pub seen: Mutex<Vec<Request>>,
    }

    pub fn fake(reply: impl Fn(&Request) -> (u16, Value) + Send + Sync + 'static) -> Arc<Fake> {
        Arc::new(Fake {
            reply: Box::new(reply),
            seen: Mutex::new(Vec::new()),
        })
    }

    impl Fake {
        pub fn requests(&self) -> Vec<Request> {
            self.seen.lock().unwrap().clone()
        }

        pub fn count(&self) -> usize {
            self.seen.lock().unwrap().len()
        }
    }

    impl Request {
        pub fn json(&self) -> Value {
            self.body
                .as_deref()
                .map(|b| serde_json::from_slice(b).unwrap())
                .unwrap_or(Value::Null)
        }
    }

    impl Transport for Fake {
        fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, ClientError>> {
            let (status, body) = (self.reply)(&request);
            self.seen.lock().unwrap().push(request);
            // A null body stands for an empty one, as a 204 has.
            let body = if body.is_null() {
                Vec::new()
            } else {
                body.to_string().into_bytes()
            };
            Box::pin(async move { Ok(Response { status, body }) })
        }
    }
}

#[cfg(test)]
mod tests {
    use axum::Router;
    use axum::http::{HeaderMap as AxumHeaders, StatusCode};
    use axum::response::IntoResponse;
    use axum::routing::get;

    use super::*;

    async fn serve(router: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        format!("http://{address}")
    }

    fn redirect_to(location: String) -> impl IntoResponse {
        (StatusCode::TEMPORARY_REDIRECT, [("location", location)])
    }

    async fn get_with_credential(url: String) -> Response {
        let request = request(Method::GET, url, "", "pat", None, None).unwrap();
        default_transport().send(request).await.unwrap()
    }

    #[tokio::test]
    async fn follows_a_redirect_within_the_origin() {
        let base = serve(
            Router::new()
                .route("/a", get(|| async { redirect_to("/b".into()) }))
                .route(
                    "/b",
                    get(|headers: AxumHeaders| async move {
                        headers["authorization"].to_str().unwrap().to_string()
                    }),
                ),
        )
        .await;
        let response = get_with_credential(format!("{base}/a")).await;
        assert_eq!(response.body, b"Basic OnBhdA==");
    }

    #[tokio::test]
    async fn never_follows_a_redirect_to_another_origin() {
        let elsewhere = serve(Router::new().route("/", get(|| async { "reached" }))).await;
        let base = serve(Router::new().route(
            "/a",
            get(move || async move { redirect_to(format!("{elsewhere}/")) }),
        ))
        .await;
        let response = get_with_credential(format!("{base}/a")).await;
        assert_eq!(response.status, 307);
        assert!(!response.is_ok());
    }

    #[test]
    fn encodes_like_encode_uri_component() {
        assert_eq!(
            encode_component("a b/c?d=é$(1)'"),
            "a%20b%2Fc%3Fd%3D%C3%A9%24(1)'"
        );
    }
}
