//! GETs of a URL nobody vetted, such as a page the user asked to ingest: the
//! Rust side of the sidecar's `guardedFetch` with its pinned transport.
//!
//! - The SSRF check runs on every redirect hop, not just the first.
//! - The connection goes to an address that was checked. The client resolves
//!   names through [`SafeResolver`], which refuses a name with any private
//!   address, so a DNS-rebinding host can't pass a check and then connect
//!   somewhere else. A literal IP never reaches a resolver, so the static
//!   check covers it.
//! - A redirect to another origin keeps only headers that say nothing about
//!   who is asking.
//! - The body is read with a size cap, and one deadline covers the redirect
//!   chain and the body read.
//!
//! Like [`crate::guarded`], requests skip any HTTP proxy in the environment.

use std::net::SocketAddr;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use bytes::Bytes;
use reqwest::Method;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::header::HeaderMap;
use url::Url;

use crate::error::{LlmError, timeout_error, without_query};
use crate::http::{HttpClient, header_map, read_limited};
use crate::url_safety::{
    OutboundUrlOptions, UrlSafetyError, is_refused_address, validate_outbound_url,
};

const MAX_REDIRECTS: usize = 5;

/// Request headers that may follow a redirect to any origin.
const PORTABLE_HEADERS: [&str; 3] = ["accept", "accept-language", "user-agent"];

const REFUSED_HOST: &str = "refusing to reach this host";

/// Resolves a name and refuses it when any of its addresses is private, so the
/// address checked is the address connected to.
struct SafeResolver {
    options: OutboundUrlOptions,
}

impl Resolve for SafeResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let options = self.options;
        Box::pin(async move {
            // One message for a failed lookup, no addresses and a private
            // one, so the error can't be used to tell which internal names
            // exist.
            let refused = || UrlSafetyError(REFUSED_HOST.into());
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((name.as_str(), 0))
                .await
                .map_err(|_| refused())?
                .collect();
            if addrs.is_empty() || addrs.iter().any(|a| is_refused_address(a.ip(), options)) {
                return Err(refused().into());
            }
            Ok(Box::new(addrs.into_iter()) as Addrs)
        })
    }
}

fn pinned_client(options: OutboundUrlOptions) -> HttpClient {
    HttpClient::from_builder(
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .no_proxy()
            .dns_resolver(Arc::new(SafeResolver { options })),
    )
    .expect("the TLS backend initializes")
}

static STRICT: LazyLock<HttpClient> =
    LazyLock::new(|| pinned_client(OutboundUrlOptions::default()));

static LOOPBACK_OK: LazyLock<HttpClient> = LazyLock::new(|| {
    pinned_client(OutboundUrlOptions {
        allow_loopback: true,
    })
});

/// What [`get_untrusted`] got back. The body is read only for a 2xx answer.
#[derive(Debug, Clone)]
pub struct UntrustedResponse {
    pub status: u16,
    /// The final URL, after redirects.
    pub url: String,
    pub content_type: Option<String>,
    pub body: Option<Bytes>,
}

#[derive(Debug, thiserror::Error)]
pub enum UntrustedGetError {
    /// The server announced a body over the cap.
    #[error("response too large: {0} bytes")]
    Declared(u64),
    /// The body ran past the cap while it was read.
    #[error("response too large: exceeded {0} bytes")]
    Exceeded(usize),
    #[error(transparent)]
    Fetch(#[from] LlmError),
}

/// GETs `url` with `headers`, following up to five redirects with the SSRF
/// check on each hop. A 2xx body is read up to `max_bytes`; any other status
/// is returned without its body for the caller to report. `timeout` covers
/// the whole chain and the body read. `options.allow_loopback` is for tests
/// against a local server.
pub async fn get_untrusted(
    url: &str,
    headers: &[(&str, &str)],
    max_bytes: usize,
    timeout: Duration,
    options: OutboundUrlOptions,
) -> Result<UntrustedResponse, UntrustedGetError> {
    let http = if options.allow_loopback {
        &*LOOPBACK_OK
    } else {
        &*STRICT
    };
    let headers = header_map(headers.iter().copied())?;
    let fetch = async {
        let response = follow(http, url, headers, options).await?;
        let status = response.status();
        let final_url = response.url().to_string();
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        if !status.is_success() {
            return Ok(UntrustedResponse {
                status: status.as_u16(),
                url: final_url,
                content_type,
                body: None,
            });
        }
        if let Some(declared) = response.content_length()
            && declared > max_bytes as u64
        {
            return Err(UntrustedGetError::Declared(declared));
        }
        let body = read_limited(response, max_bytes, &final_url).await?;
        if body.truncated {
            return Err(UntrustedGetError::Exceeded(max_bytes));
        }
        Ok(UntrustedResponse {
            status: status.as_u16(),
            url: final_url,
            content_type,
            body: Some(Bytes::from(body.bytes)),
        })
    };
    tokio::time::timeout(timeout, fetch)
        .await
        .unwrap_or_else(|_| Err(timeout_error(Some(url), timeout).into()))
}

async fn follow(
    http: &HttpClient,
    url: &str,
    mut headers: HeaderMap,
    options: OutboundUrlOptions,
) -> Result<reqwest::Response, LlmError> {
    let mut current: Url = validate_outbound_url(url, options)?;
    let origin = current.origin();
    let mut redirects = 0;
    loop {
        let response = http
            .inner()
            .request(Method::GET, current.clone())
            .headers(headers.clone())
            .send()
            .await
            .map_err(|e| LlmError::from_reqwest(e, current.as_str()))?;
        if !response.status().is_redirection() {
            return Ok(response);
        }
        let Some(location) = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|l| l.to_str().ok())
            .map(str::to_string)
        else {
            return Ok(response);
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
        current = validate_outbound_url(next.as_str(), options)?;
        if current.origin() != origin {
            headers = portable(&headers);
        }
    }
}

fn portable(headers: &HeaderMap) -> HeaderMap {
    headers
        .iter()
        .filter(|(name, _)| PORTABLE_HEADERS.contains(&name.as_str()))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn resolve(host: &str, options: OutboundUrlOptions) -> Result<Vec<SocketAddr>, String> {
        let resolver = SafeResolver { options };
        match resolver.resolve(host.parse().unwrap()).await {
            Ok(addrs) => Ok(addrs.collect()),
            Err(e) => Err(e.to_string()),
        }
    }

    #[tokio::test]
    async fn refuses_a_name_that_resolves_to_a_private_address() {
        assert_eq!(
            resolve("localhost", OutboundUrlOptions::default()).await,
            Err(REFUSED_HOST.to_string())
        );
    }

    #[tokio::test]
    async fn allows_a_loopback_name_when_loopback_is_allowed() {
        let addrs = resolve(
            "localhost",
            OutboundUrlOptions {
                allow_loopback: true,
            },
        )
        .await
        .unwrap();
        assert!(addrs.iter().all(|a| a.ip().is_loopback()), "{addrs:?}");
    }

    #[tokio::test]
    async fn refuses_a_name_that_does_not_resolve_with_the_same_message() {
        assert_eq!(
            resolve("no-such-host.invalid", OutboundUrlOptions::default()).await,
            Err(REFUSED_HOST.to_string())
        );
    }
}
