//! Why a GitHub call failed, read from GitHub's own answer. Callers branch on
//! `FailureReason`, so a change to a rule here changes what they do.

use reqwest::header::HeaderMap;
use serde::Serialize;
use serde_json::Value;

use super::json::{arr, js_number};

/// Why GitHub refused a request, as far as its response says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureReason {
    Unauthorized,
    SsoRequired,
    MissingPermission,
    Forbidden,
    RateLimited,
    NotFound,
    UpstreamError,
}

impl FailureReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unauthorized => "unauthorized",
            Self::SsoRequired => "sso_required",
            Self::MissingPermission => "missing_permission",
            Self::Forbidden => "forbidden",
            Self::RateLimited => "rate_limited",
            Self::NotFound => "not_found",
            Self::UpstreamError => "upstream_error",
        }
    }

    /// The status a route answers with for this reason. Never 401: every
    /// Yarvis client reads a 401 as its own device token being rejected and
    /// signs out, so GitHub rejecting its token is an upstream failure.
    pub fn http_status(self) -> u16 {
        match self {
            Self::Unauthorized | Self::UpstreamError => 502,
            Self::SsoRequired | Self::MissingPermission | Self::Forbidden => 403,
            Self::RateLimited => 429,
            Self::NotFound => 404,
        }
    }
}

const SIGN_IN_AGAIN: &str = "Sign in to GitHub again in Settings → Credentials.";

/// A failed GitHub call. Its `Display` keeps the `github <request> -> <status>`
/// prefix callers and logs match on, followed by an explanation a user can act on.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("github {request} -> {status}: {explanation}")]
pub struct GithubError {
    pub status: u16,
    pub reason: FailureReason,
    pub explanation: String,
    pub request: String,
    /// GitHub's per-field reasons on a 422, such as a line outside the diff.
    pub details: Vec<String>,
}

impl GithubError {
    pub fn new(
        status: u16,
        reason: FailureReason,
        explanation: impl Into<String>,
        request: impl Into<String>,
    ) -> Self {
        Self {
            status,
            reason,
            explanation: explanation.into(),
            request: request.into(),
            details: Vec::new(),
        }
    }

    pub fn with_details(mut self, details: Vec<String>) -> Self {
        self.details = details;
        self
    }
}

/// What a client call can fail with.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ClientError {
    /// GitHub answered, and refused.
    #[error(transparent)]
    Github(#[from] GithubError),
    /// The caller asked for something the client won't send, such as a path
    /// that leaves the repository. Nothing was sent.
    #[error("{0}")]
    InvalidInput(String),
    /// Anything else: GitHub unreachable on a REST call, an unreadable reply,
    /// or a pull request missing where the caller expected one.
    #[error("{0}")]
    Other(String),
}

impl ClientError {
    pub fn github(&self) -> Option<&GithubError> {
        match self {
            Self::Github(e) => Some(e),
            _ => None,
        }
    }

    pub fn reason(&self) -> Option<FailureReason> {
        self.github().map(|e| e.reason)
    }
}

/// A proxy error or outage page can be a whole HTML document, so plain text is cut short.
const MAX_PLAIN_MESSAGE_LENGTH: usize = 200;

/// Details can echo text other people wrote, such as a branch or label name, and
/// reach logs, the UI and the assistant's tool results, so they are kept short.
const MAX_ERROR_DETAILS: usize = 5;
const MAX_ERROR_DETAIL_LENGTH: usize = 200;

/// Used when GitHub signals a rate limit but gives no time to wait.
const DEFAULT_RATE_LIMIT_WAIT_MS: i64 = 60_000;

/// Builds a [`GithubError`] from a non-ok response. GitHub explains most
/// refusals in headers rather than the status: a 403 can be SSO, a missing
/// permission, an org blocking the app, or a rate limit.
/// <https://docs.github.com/en/rest/using-the-rest-api/troubleshooting-the-rest-api>
pub fn github_error_from(
    status: u16,
    headers: &HeaderMap,
    body: &[u8],
    request: &str,
    now_ms: i64,
) -> GithubError {
    let (message, details) = read_github_message(headers, body);
    // "Validation Failed" is GitHub's own wording for a 422, used when the body has none.
    let summary = message
        .clone()
        .or_else(|| (status == 422).then(|| "Validation Failed".to_string()));
    let mut full_message = message.clone();
    if !details.is_empty() {
        let detail_text = details.join("; ");
        full_message = Some(match summary {
            Some(s) => format!("{s} ({detail_text})"),
            None => detail_text,
        });
    }
    let (reason, explanation) = classify(
        status,
        headers,
        message.as_deref(),
        full_message.as_deref(),
        now_ms,
    );
    GithubError::new(status, reason, explanation, request).with_details(details)
}

fn read_github_message(headers: &HeaderMap, body: &[u8]) -> (Option<String>, Vec<String>) {
    let text = String::from_utf8_lossy(body);
    match serde_json::from_str::<Value>(&text) {
        // `null` has no fields to read, which reads as no message.
        Ok(Value::Null) => (None, Vec::new()),
        Ok(parsed) => {
            let message = parsed
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_string);
            let details = arr(&parsed["errors"])
                .iter()
                .flat_map(describe_error_entry)
                .take(MAX_ERROR_DETAILS)
                .map(|d| d.chars().take(MAX_ERROR_DETAIL_LENGTH).collect())
                .collect();
            (message, details)
        }
        Err(_) => {
            let content_type = header(headers, "content-type").unwrap_or("");
            if content_type.to_ascii_lowercase().contains("html") {
                return (None, Vec::new());
            }
            let trimmed: String = text.trim().chars().take(MAX_PLAIN_MESSAGE_LENGTH).collect();
            ((!trimmed.is_empty()).then_some(trimmed), Vec::new())
        }
    }
}

/// GitHub sends an `errors` entry either as a plain string or as
/// `{ field, code, message }`. An entry with none of those gives nothing.
fn describe_error_entry(entry: &Value) -> Vec<String> {
    if let Some(s) = entry.as_str() {
        return vec![s.to_string()];
    }
    if !entry.is_object() {
        return Vec::new();
    }
    let field = entry["field"].as_str();
    if let Some(message) = entry["message"].as_str() {
        return vec![match field {
            Some(f) => format!("{f}: {message}"),
            None => message.to_string(),
        }];
    }
    match (field, entry["code"].as_str()) {
        (Some(f), Some(code)) => vec![format!("{f} {code}")],
        (Some(f), None) => vec![f.to_string()],
        _ => Vec::new(),
    }
}

pub(crate) fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

/// How long GitHub asked us to wait, or `None` when the response isn't a rate
/// limit. A primary limit has no requests left; a secondary limit sends
/// Retry-After, or says so only in the message.
/// <https://docs.github.com/en/rest/using-the-rest-api/rate-limits-for-the-rest-api#exceeding-the-rate-limit>
pub fn rate_limit_wait_ms(
    status: u16,
    headers: &HeaderMap,
    message: Option<&str>,
    now_ms: i64,
) -> Option<i64> {
    if status != 403 && status != 429 {
        return None;
    }
    let retry_after = js_number(header(headers, "retry-after"));
    if retry_after.is_finite() && retry_after > 0.0 {
        return Some((retry_after * 1000.0) as i64);
    }
    if header(headers, "x-ratelimit-remaining") == Some("0") {
        let reset = js_number(header(headers, "x-ratelimit-reset"));
        return Some(if reset.is_finite() && reset > 0.0 {
            ((reset * 1000.0) as i64 - now_ms).max(0)
        } else {
            DEFAULT_RATE_LIMIT_WAIT_MS
        });
    }
    if status == 429 || message.is_some_and(|m| m.to_ascii_lowercase().contains("rate limit")) {
        return Some(DEFAULT_RATE_LIMIT_WAIT_MS);
    }
    None
}

/// `message` is GitHub's own top-level message, the only text trusted to decide
/// the reason. `shown` adds the `errors` details, which can echo text other
/// people wrote, so it only goes into the explanation.
fn classify(
    status: u16,
    headers: &HeaderMap,
    message: Option<&str>,
    shown: Option<&str>,
    now_ms: i64,
) -> (FailureReason, String) {
    if status == 401 {
        return (
            FailureReason::Unauthorized,
            format!("GitHub rejected the token. It has expired or been revoked. {SIGN_IN_AGAIN}"),
        );
    }

    if let Some(wait_ms) = rate_limit_wait_ms(status, headers, message, now_ms) {
        return (
            FailureReason::RateLimited,
            rate_limit_explanation(headers, wait_ms),
        );
    }

    if status == 403 {
        if let Some(sso) = header(headers, "x-github-sso").filter(|s| !s.is_empty()) {
            let url = sso
                .find("url=")
                .map(|i| &sso[i + 4..])
                .map(|rest| rest.split(char::is_whitespace).next().unwrap_or(""))
                .filter(|u| !u.is_empty());
            let explanation = match url {
                Some(url) => format!(
                    "This organization requires SAML SSO, and the token isn't authorized for it. Authorize it at {url}"
                ),
                None => "This organization requires SAML SSO, and the token isn't authorized for it. Authorize it for the organization on GitHub.".to_string(),
            };
            return (FailureReason::SsoRequired, explanation);
        }

        // Fine-grained tokens and GitHub Apps name the permission they lacked.
        if let Some(permissions) =
            header(headers, "x-accepted-github-permissions").filter(|s| !s.is_empty())
        {
            return (
                FailureReason::MissingPermission,
                format!(
                    "The token is missing a permission this needs (GitHub accepts: {permissions})."
                ),
            );
        }

        // Classic tokens and OAuth apps name the scopes instead.
        let accepted = header(headers, "x-accepted-oauth-scopes").filter(|s| !s.is_empty());
        let granted = header(headers, "x-oauth-scopes");
        if let (Some(accepted), Some(granted)) = (accepted, granted)
            && !has_any_scope(granted, accepted)
        {
            let has = if granted.is_empty() { "none" } else { granted };
            return (
                FailureReason::MissingPermission,
                format!(
                    "The token is missing a scope this needs (needs one of: {accepted}; has: {has}). {SIGN_IN_AGAIN}"
                ),
            );
        }

        // An org that restricts OAuth app access, a repo that's archived, and
        // similar refusals carry no header, only GitHub's own message.
        return (
            FailureReason::Forbidden,
            match shown.filter(|s| !s.is_empty()) {
                Some(s) => format!("GitHub refused the request: {s}"),
                None => "GitHub refused the request.".to_string(),
            },
        );
    }

    if status == 404 {
        return (
            FailureReason::NotFound,
            "Not found. GitHub also answers 404 for a private repository the token can't see, so check the token has access to it.".to_string(),
        );
    }

    (
        FailureReason::UpstreamError,
        match shown.filter(|s| !s.is_empty()) {
            Some(s) => format!("GitHub returned an error: {s}"),
            None => "GitHub returned an error.".to_string(),
        },
    )
}

fn rate_limit_explanation(headers: &HeaderMap, wait_ms: i64) -> String {
    let reset = js_number(header(headers, "x-ratelimit-reset"));
    if !headers.contains_key("retry-after") && reset.is_finite() && reset > 0.0 {
        let at = chrono::DateTime::from_timestamp(reset as i64, 0)
            .map(|t| t.with_timezone(&chrono::Local).format("%H:%M").to_string())
            .unwrap_or_default();
        return format!("GitHub's rate limit was hit. It resets at {at}.");
    }
    format!(
        "GitHub's rate limit was hit. Try again in {} seconds.",
        (wait_ms as f64 / 1000.0).ceil() as i64
    )
}

fn has_any_scope(granted: &str, accepted: &str) -> bool {
    let have: Vec<&str> = granted.split(',').map(str::trim).collect();
    accepted
        .split(',')
        .map(str::trim)
        .any(|scope| have.contains(&scope))
}

/// One entry of a GraphQL reply's `errors` array, kept as GitHub sent it.
#[derive(Debug, Clone, PartialEq)]
pub struct GraphqlErrorEntry(pub Value);

impl GraphqlErrorEntry {
    pub fn kind(&self) -> Option<&str> {
        self.0["type"].as_str()
    }

    pub fn message(&self) -> Option<&str> {
        self.0["message"].as_str()
    }

    pub fn path(&self) -> &[Value] {
        arr(&self.0["path"])
    }

    /// GitHub withholding one check from a token that may not read it, rather than failing the query.
    pub(crate) fn is_refused_check(&self) -> bool {
        self.kind() == Some("FORBIDDEN")
            && self
                .path()
                .iter()
                .any(|p| p.as_str() == Some("statusCheckRollup"))
    }
}

/// Builds a [`GithubError`] from a GraphQL reply that carries errors. GraphQL
/// answers most refusals with a 200 and names the reason in each error's `type`,
/// where REST would use the status and headers.
pub fn github_error_from_graphql(errors: &[GraphqlErrorEntry]) -> GithubError {
    let messages: Vec<&str> = errors
        .iter()
        .filter_map(|e| e.message())
        .filter(|m| !m.is_empty())
        .collect();
    let detail = if messages.is_empty() {
        serde_json::to_string(&errors.iter().map(|e| &e.0).collect::<Vec<_>>()).unwrap_or_default()
    } else {
        messages.join("; ")
    };
    let has = |kind: &str| errors.iter().any(|e| e.kind() == Some(kind));
    if has("RATE_LIMITED") {
        return GithubError::new(
            429,
            FailureReason::RateLimited,
            "GitHub's GraphQL rate limit was hit.",
            "graphql",
        );
    }
    if errors.iter().any(|e| {
        e.message()
            .unwrap_or("")
            .to_ascii_lowercase()
            .contains("saml")
    }) {
        return GithubError::new(
            403,
            FailureReason::SsoRequired,
            format!(
                "This organization requires SAML SSO, and the token isn't authorized for it. {detail}"
            ),
            "graphql",
        );
    }
    if has("FORBIDDEN") {
        return GithubError::new(
            403,
            FailureReason::Forbidden,
            format!("GitHub refused the request: {detail}"),
            "graphql",
        );
    }
    if has("NOT_FOUND") {
        return GithubError::new(
            404,
            FailureReason::NotFound,
            format!(
                "Not found ({detail}). GitHub also answers this for a private repository the token can't see, so check the token has access to it."
            ),
            "graphql",
        );
    }
    GithubError::new(
        502,
        FailureReason::UpstreamError,
        format!("GitHub returned an error: {detail}"),
        "graphql",
    )
}

/// Whether a read that failed through GraphQL should be retried through REST.
/// Only when GraphQL couldn't answer at all: its rate limit is spent, GitHub is
/// failing, or the network is. A refusal (no access, SSO, not found) would be
/// the answer either way, so it is reported, not retried. An error type this
/// doesn't recognise, such as a query a GitHub Enterprise server can't run,
/// falls back too, since REST may still answer it.
pub fn should_fall_back_to_rest(e: &ClientError) -> bool {
    matches!(
        e.reason(),
        Some(FailureReason::RateLimited | FailureReason::UpstreamError)
    )
}
