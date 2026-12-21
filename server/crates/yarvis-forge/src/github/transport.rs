//! Sending one HTTP request and reading the whole answer. The client goes
//! through [`Transport`] so tests can stand in for GitHub without a server,
//! the way a JavaScript client would inject `fetch`.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use reqwest::header::HeaderMap;
use reqwest::{Method, StatusCode};
use yarvis_llm::untrusted::get_untrusted;
use yarvis_llm::url_safety::OutboundUrlOptions;

/// Sent with every request: GitHub refuses a REST call that has no User-Agent.
const USER_AGENT: &str = concat!("yarvis/", env!("CARGO_PKG_VERSION"));

#[derive(Debug, Clone)]
pub(crate) struct HttpRequest {
    pub method: Method,
    pub url: String,
    pub headers: Vec<(&'static str, String)>,
    pub body: Option<Vec<u8>>,
    /// A deadline for the whole exchange, body included.
    pub timeout: Option<Duration>,
}

impl HttpRequest {
    pub fn new(method: Method, url: String) -> Self {
        Self {
            method,
            url,
            headers: Vec::new(),
            body: None,
            timeout: None,
        }
    }

    pub fn header(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.headers.push((name, value.into()));
        self
    }

    pub fn body(mut self, body: Vec<u8>) -> Self {
        self.body = Some(body);
        self
    }

    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }
}

#[derive(Debug, Clone)]
pub(crate) struct HttpResponse {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

impl HttpResponse {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// The request never got an answer.
#[derive(Debug, Clone)]
pub(crate) struct TransportError {
    pub message: String,
    /// The request's own deadline passed.
    pub timed_out: bool,
}

pub(crate) trait Transport: Send + Sync {
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>>;
}

/// Sends through reqwest, one client per host the transport was built for.
/// A URL on any other host is refused before anything leaves the machine,
/// so a stored token only ever goes where the endpoints say.
pub(crate) struct ReqwestTransport {
    clients: HashMap<String, reqwest::Client>,
}

impl ReqwestTransport {
    /// `origins` are full URLs whose scheme, host and port may be called.
    pub fn for_origins<'a>(origins: impl IntoIterator<Item = &'a str>) -> Self {
        yarvis_llm::http::ensure_crypto_provider();
        let mut clients = HashMap::new();
        for raw in origins {
            let Some(origin) = origin_of(raw) else {
                continue;
            };
            clients
                .entry(origin.clone())
                .or_insert_with(|| build_client(origin));
        }
        Self { clients }
    }
}

fn build_client(origin: String) -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(10))
        .pool_idle_timeout(Duration::from_secs(90))
        // A redirect is followed only within the host it started on.
        .redirect(reqwest::redirect::Policy::custom(move |attempt| {
            if attempt.previous().len() >= 10
                || origin_of(attempt.url().as_str()).as_deref() != Some(&origin)
            {
                attempt.stop()
            } else {
                attempt.follow()
            }
        }))
        .build()
        .expect("the TLS backend initializes")
}

/// `scheme://host:port`, the key a client is kept under.
pub(crate) fn origin_of(raw: &str) -> Option<String> {
    let url = url::Url::parse(raw).ok()?;
    url.host_str()?;
    Some(url.origin().ascii_serialization())
}

impl Transport for ReqwestTransport {
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
        Box::pin(async move {
            let Some(client) = origin_of(&request.url).and_then(|o| self.clients.get(&o)) else {
                return Err(TransportError {
                    message: format!(
                        "refused to send a GitHub request to {}",
                        host_of(&request.url)
                    ),
                    timed_out: false,
                });
            };
            let mut builder = client.request(request.method, &request.url);
            for (name, value) in request.headers {
                builder = builder.header(name, value);
            }
            if let Some(body) = request.body {
                builder = builder.body(body);
            }
            if let Some(timeout) = request.timeout {
                builder = builder.timeout(timeout);
            }
            let failed = |e: reqwest::Error| TransportError {
                timed_out: e.is_timeout(),
                message: e.without_url().to_string(),
            };
            let response = builder.send().await.map_err(failed)?;
            let status: StatusCode = response.status();
            let headers = response.headers().clone();
            let body = response.bytes().await.map_err(failed)?.to_vec();
            Ok(HttpResponse {
                status: status.as_u16(),
                headers,
                body,
            })
        })
    }
}

/// The most of a job log a download reads. GitHub keeps a step's output
/// whole, so a noisy job can run to tens of megabytes; past this the log is
/// refused rather than read into memory.
const MAX_DOWNLOAD_BYTES: usize = 64 * 1024 * 1024;

/// A job log download covers the whole log, which can be tens of megabytes.
pub(crate) const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60);

/// Fetches the signed, short-lived link GitHub redirects a job log download
/// to, on a storage host that varies from one download to the next. It goes
/// through `yarvis-llm`'s `get_untrusted`, so the SSRF guard runs on every
/// hop and the body is capped, and nothing sent this way carries the token.
pub(crate) struct DownloadTransport;

impl Transport for DownloadTransport {
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
        Box::pin(async move {
            let headers: Vec<(&str, &str)> = request
                .headers
                .iter()
                .map(|(name, value)| (*name, value.as_str()))
                .collect();
            let response = get_untrusted(
                &request.url,
                &headers,
                MAX_DOWNLOAD_BYTES,
                request.timeout.unwrap_or(DOWNLOAD_TIMEOUT),
                OutboundUrlOptions::default(),
            )
            .await
            .map_err(|e| TransportError {
                timed_out: false,
                message: e.to_string(),
            })?;
            // The caller reads only the status and body of a download.
            Ok(HttpResponse {
                status: response.status,
                headers: HeaderMap::new(),
                body: response.body.map(|b| b.to_vec()).unwrap_or_default(),
            })
        })
    }
}

fn host_of(raw: &str) -> String {
    url::Url::parse(raw)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_else(|| "an unparseable URL".to_string())
}

/// A transport answering from a closure, for tests.
#[cfg(test)]
pub(crate) struct FnTransport<F>(pub F);

#[cfg(test)]
impl<F> Transport for FnTransport<F>
where
    F: Fn(HttpRequest) -> BoxFuture<'static, Result<HttpResponse, TransportError>> + Send + Sync,
{
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
        (self.0)(request)
    }
}

pub(crate) type SharedTransport = Arc<dyn Transport>;

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn refuses_a_host_it_was_not_built_for() {
        let transport = ReqwestTransport::for_origins(["http://127.0.0.1:1"]);
        let error = transport
            .send(HttpRequest::new(
                Method::GET,
                "https://example.com/user".into(),
            ))
            .await
            .unwrap_err();
        assert!(error.message.contains("example.com"), "{}", error.message);
    }

    #[test]
    fn keeps_one_client_per_host() {
        let transport = ReqwestTransport::for_origins([
            "https://api.github.com",
            "https://api.github.com/graphql",
            "http://127.0.0.1:4010/graphql",
        ]);
        assert_eq!(transport.clients.len(), 2);
    }
}
