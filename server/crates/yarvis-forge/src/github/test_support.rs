//! Fake GitHubs for the client's tests, in the shape of the sidecar's fake `fetch`.

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use futures_util::FutureExt;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::Value;

use super::client::{GithubClient, create_github_client};
use super::endpoints::{Clock, GithubConfig, GithubEndpoints, system_clock};
use super::transport::{FnTransport, HttpRequest, HttpResponse, TransportError};

pub(crate) const API: &str = "https://api.github.com";

pub(crate) fn response(status: u16, body: impl Into<Vec<u8>>) -> HttpResponse {
    HttpResponse {
        status,
        headers: HeaderMap::new(),
        body: body.into(),
    }
}

pub(crate) fn json_response(status: u16, body: &Value) -> HttpResponse {
    response(status, serde_json::to_vec(body).unwrap())
}

pub(crate) fn ok_json(body: &Value) -> HttpResponse {
    json_response(200, body)
}

pub(crate) fn with_headers(mut response: HttpResponse, headers: &[(&str, &str)]) -> HttpResponse {
    for (name, value) in headers {
        response.headers.insert(
            HeaderName::from_bytes(name.to_ascii_lowercase().as_bytes()).unwrap(),
            HeaderValue::from_str(value).unwrap(),
        );
    }
    response
}

/// The request's URL without the API base, as the sidecar's fakes matched it.
pub(crate) fn path_of(request: &HttpRequest) -> String {
    request
        .url
        .strip_prefix(API)
        .unwrap_or(&request.url)
        .to_string()
}

/// The URL's path alone, as `new URL(url).pathname`.
pub(crate) fn pathname(request: &HttpRequest) -> String {
    url::Url::parse(&request.url).unwrap().path().to_string()
}

pub(crate) fn body_json(request: &HttpRequest) -> Value {
    request
        .body
        .as_deref()
        .map(|b| serde_json::from_slice(b).unwrap())
        .unwrap_or(Value::Null)
}

pub(crate) fn header_of(request: &HttpRequest, name: &str) -> Option<String> {
    request
        .headers
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.clone())
}

/// A clock a test can move.
#[derive(Clone)]
pub(crate) struct TestClock(pub Arc<AtomicI64>);

impl TestClock {
    pub fn at(ms: i64) -> Self {
        Self(Arc::new(AtomicI64::new(ms)))
    }

    pub fn set(&self, ms: i64) {
        self.0.store(ms, Ordering::SeqCst);
    }

    pub fn clock(&self) -> Clock {
        let now = self.0.clone();
        Arc::new(move || now.load(Ordering::SeqCst))
    }
}

pub(crate) fn config_with(
    endpoints: GithubEndpoints,
    clock: Clock,
    handler: impl Fn(HttpRequest) -> Result<HttpResponse, TransportError> + Send + Sync + 'static,
) -> GithubConfig {
    let handler = Arc::new(handler);
    let transport = FnTransport(move |request: HttpRequest| {
        let handler = handler.clone();
        async move { handler(request) }.boxed()
    });
    GithubConfig::with_transport(endpoints, Arc::new(transport), clock)
}

/// A client for token `t` on github.com, answered by `handler`.
pub(crate) fn client(
    handler: impl Fn(HttpRequest) -> HttpResponse + Send + Sync + 'static,
) -> GithubClient {
    client_as("t", handler)
}

pub(crate) fn client_as(
    token: &str,
    handler: impl Fn(HttpRequest) -> HttpResponse + Send + Sync + 'static,
) -> GithubClient {
    let config = config_with(GithubEndpoints::default(), system_clock(), move |r| {
        Ok(handler(r))
    });
    create_github_client(&config, token)
}

/// A client whose requests can fail before any answer, as a dropped connection does.
pub(crate) fn fallible_client(
    handler: impl Fn(HttpRequest) -> Result<HttpResponse, TransportError> + Send + Sync + 'static,
) -> GithubClient {
    create_github_client(
        &config_with(GithubEndpoints::default(), system_clock(), handler),
        "t",
    )
}

/// The sidecar's `fakeFetch`: the first route whose path is a prefix of the
/// request's answers with its JSON, anything else 404s.
pub(crate) fn fake_fetch(routes: Vec<(&'static str, Value)>) -> GithubClient {
    client(move |request| {
        let path = path_of(&request);
        match routes.iter().find(|(k, _)| path.starts_with(k)) {
            Some((_, body)) => ok_json(body),
            None => response(404, "not found"),
        }
    })
}

/// Like [`fake_fetch`], but the longest matching prefix wins.
pub(crate) fn fake_fetch_longest(routes: Vec<(&'static str, Value)>) -> GithubClient {
    client(move |request| {
        let path = path_of(&request);
        match routes
            .iter()
            .filter(|(k, _)| path.starts_with(k))
            .max_by_key(|(k, _)| k.len())
        {
            Some((_, body)) => ok_json(body),
            None => response(404, "not found"),
        }
    })
}

/// Every request a fake saw, in order.
#[derive(Clone)]
pub(crate) struct Recorder<T>(pub Arc<Mutex<Vec<T>>>);

impl<T> Default for Recorder<T> {
    fn default() -> Self {
        Self(Arc::default())
    }
}

impl<T: Clone> Recorder<T> {
    pub fn push(&self, item: T) {
        self.0.lock().unwrap().push(item);
    }

    pub fn all(&self) -> Vec<T> {
        self.0.lock().unwrap().clone()
    }

    pub fn len(&self) -> usize {
        self.0.lock().unwrap().len()
    }
}
