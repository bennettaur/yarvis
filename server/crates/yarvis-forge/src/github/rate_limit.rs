//! Holding a rate-limited token back until GitHub said it may call again,
//! instead of every poll and page load spending more requests on refusals.

use std::collections::HashMap;
use std::sync::Mutex;

use super::errors::{FailureReason, GithubError, header, rate_limit_wait_ms};
use super::json::js_number;
use super::transport::{HttpRequest, HttpResponse, Transport, TransportError};

/// Why [`RateLimits::send`] has no response.
#[derive(Debug)]
pub(crate) enum SendError {
    /// The token's bucket is still blocked, so nothing was sent.
    Backoff(GithubError),
    Transport(TransportError),
}

/// When each token may next call each of GitHub's rate-limit buckets, keyed
/// `<token key>:<bucket>`. Held per process rather than per client, since the
/// limit belongs to the token.
#[derive(Default)]
pub(crate) struct RateLimits {
    blocked_until: Mutex<HashMap<String, i64>>,
}

/// GitHub limits search, GraphQL and the rest of REST separately.
fn bucket_of(path: &str) -> &'static str {
    if path.ends_with("/graphql") {
        "graphql"
    } else if path.contains("/search/") {
        "search"
    } else {
        "core"
    }
}

impl RateLimits {
    /// Sends `request` unless its bucket is still blocked for this token, and
    /// records any wait GitHub's answer asks for (`Retry-After`, else
    /// `X-RateLimit-Reset`). `now` is read before and after the call.
    pub async fn send(
        &self,
        transport: &dyn Transport,
        token_key: &str,
        request: HttpRequest,
        now: &(dyn Fn() -> i64 + Send + Sync),
    ) -> Result<HttpResponse, SendError> {
        let path = url::Url::parse(&request.url)
            .map(|u| u.path().to_string())
            .unwrap_or_default();
        let key = format!("{token_key}:{}", bucket_of(&path));
        {
            let mut blocked = self.blocked_until.lock().expect("rate limit map");
            if let Some(&until) = blocked.get(&key) {
                let now = now();
                if now < until {
                    return Err(SendError::Backoff(backoff_error(until, now, &path)));
                }
                blocked.remove(&key);
            }
        }

        let response = transport
            .send(request)
            .await
            .map_err(SendError::Transport)?;
        // A secondary limit can be named only in the body, so a 403 reads it.
        let message = (response.status == 403).then(|| response.text());
        let now = now();
        let wait = rate_limit_wait_ms(response.status, &response.headers, message.as_deref(), now)
            .or_else(|| spent_budget_wait_ms(&response, now));
        if let Some(wait) = wait {
            self.blocked_until
                .lock()
                .expect("rate limit map")
                .insert(key, now + wait);
        }
        Ok(response)
    }
}

/// A reply that succeeded but left nothing in the budget: the next call would
/// be refused, so stop before it. GraphQL reports a spent limit this way, with
/// a 200, which is what lets reads switch to REST straight away.
fn spent_budget_wait_ms(response: &HttpResponse, now: i64) -> Option<i64> {
    if header(&response.headers, "x-ratelimit-remaining") != Some("0") {
        return None;
    }
    let reset = js_number(header(&response.headers, "x-ratelimit-reset"));
    if !reset.is_finite() || reset <= 0.0 {
        return None;
    }
    let wait = (reset * 1000.0) as i64 - now;
    (wait > 0).then_some(wait)
}

fn backoff_error(until: i64, now: i64, path: &str) -> GithubError {
    let seconds = ((until - now) as f64 / 1000.0).ceil() as i64;
    GithubError::new(
        429,
        FailureReason::RateLimited,
        format!(
            "GitHub's rate limit was hit. Waiting {seconds} more seconds before calling it again."
        ),
        path,
    )
}
