//! A POST to a user-configured provider outside the [`crate::model::LanguageModel`]
//! clients: Ollama's native chat and System One.
//!
//! The body is the user's conversation, so a redirect to another origin is
//! refused rather than followed: it would replay the body and every custom
//! header there. Each hop gets the same static URL check the provider's base
//! URL got when it was saved, without resolving DNS, so a LAN hostname that
//! works for a chat turn works here too. Unlike the sidecar's guarded fetch,
//! the address a name resolves to is not pinned and checked.

use std::time::Duration;

use bytes::Bytes;
use reqwest::{Method, StatusCode};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::error::{LlmError, TransportKind, without_query};
use crate::http::{HttpClient, api_error, cancellable, header_map};
use crate::url_safety::{OutboundUrlOptions, validate_outbound_url};

const MAX_REDIRECTS: usize = 5;

const LOOPBACK_OK: OutboundUrlOptions = OutboundUrlOptions {
    allow_loopback: true,
};

/// POSTs `body` to `url`, following same-origin redirects, and returns the
/// response once it has a 2xx status. Any other status is an
/// [`LlmError::Api`]. `timeout` covers the headers of the whole chain;
/// reading the body is bounded by `cancel`.
pub(crate) async fn post_same_origin(
    http: &HttpClient,
    url: &str,
    headers: &[(String, String)],
    body: Bytes,
    timeout: Duration,
    cancel: &CancellationToken,
) -> Result<reqwest::Response, LlmError> {
    let headers = header_map(headers.iter().map(|(k, v)| (k.as_str(), v.as_str())))?;
    let mut current: Url = validate_outbound_url(url, LOOPBACK_OK)?;
    let origin = current.origin();
    let chain = async {
        let mut method = Method::POST;
        let mut body = Some(body);
        let mut redirects = 0;
        loop {
            let mut request = http
                .inner()
                .request(method.clone(), current.clone())
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .headers(headers.clone());
            if let Some(bytes) = &body {
                // Cloning `Bytes` shares the buffer rather than copying it.
                request = request.body(bytes.clone());
            }
            let response = request
                .send()
                .await
                .map_err(|e| LlmError::from_reqwest(e, current.as_str()))?;
            let status = response.status();
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|l| l.to_str().ok())
                .map(str::to_string);
            let (true, Some(location)) = (status.is_redirection(), location) else {
                if status.is_success() {
                    return Ok(response);
                }
                return Err(api_error(response, current.as_str()).await);
            };
            redirects += 1;
            if redirects > MAX_REDIRECTS {
                return Err(LlmError::Config("too many redirects".into()));
            }
            let next = current.join(&location).map_err(|_| {
                LlmError::Config(format!(
                    "invalid redirect location: {}",
                    without_query(&location)
                ))
            })?;
            if next.origin() != origin {
                return Err(LlmError::Config(format!(
                    "refused a redirect to another origin ({})",
                    next.origin().ascii_serialization()
                )));
            }
            current = validate_outbound_url(next.as_str(), LOOPBACK_OK)?;
            let becomes_get = status == StatusCode::SEE_OTHER
                || (matches!(status, StatusCode::MOVED_PERMANENTLY | StatusCode::FOUND)
                    && method == Method::POST);
            if becomes_get {
                method = Method::GET;
                body = None;
            }
        }
    };
    cancellable(cancel, async {
        tokio::time::timeout(timeout, chain)
            .await
            .unwrap_or_else(|_| {
                Err(LlmError::Transport {
                    message: format!("no answer within {}s", timeout.as_secs()),
                    kind: TransportKind::Timeout,
                    url: Some(url.to_string()),
                })
            })
    })
    .await
}
