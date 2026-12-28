//! Sending a request to a provider and reading its answer: JSON in one piece,
//! or a stream decoded as it arrives.

use std::collections::VecDeque;
use std::sync::{LazyLock, Once};
use std::time::Duration;

use bytes::Bytes;
use futures_util::StreamExt;
use futures_util::stream::{self, BoxStream};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::error::{ApiError, LlmError, TransportKind};
use crate::model::ModelStream;
use crate::types::ModelEvent;

/// The most of an error response kept. Enough for any provider's message; a
/// proxy's HTML error page past this is cut off.
const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;

/// The most of a non-streamed answer read. A model's reply or a batch of
/// embeddings fits well inside this; more is a misbehaving server.
const MAX_JSON_BODY_BYTES: usize = 32 * 1024 * 1024;

/// The longest one SSE line or event may grow, the same bound the AWS event
/// stream decoder puts on one message.
pub(crate) const MAX_EVENT_BYTES: usize = 16 * 1024 * 1024;

/// How long a stream may go without sending a byte before the turn fails.
/// Providers send keep-alive pings far more often than this, and a turn has
/// to end even when nobody is there to cancel it.
const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// An HTTP client that never follows redirects, the only kind this crate
/// sends with. A provider request carries an API key, sometimes in a custom
/// header that a redirect to another host would replay, and the conversation
/// in its body. Where a redirect is allowed (same origin, for Ollama,
/// System One and Gemini's Decisions API) the crate follows it by hand after checking it.
#[derive(Clone, Debug)]
pub struct HttpClient(reqwest::Client);

/// Installs ring as the process's rustls crypto provider, once.
///
/// reqwest is built without a provider of its own, so building a client before
/// one is installed panics. rustls can't pick a default either, because
/// `monty-pool` compiles in aws-lc-rs beside ring. Test binaries never run
/// `main`, so every client constructor calls this too.
pub fn ensure_crypto_provider() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        // An error means a provider is already installed, which is fine.
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

impl HttpClient {
    /// Builds a client from `builder` with redirects turned off, whatever
    /// the builder said.
    pub fn from_builder(builder: reqwest::ClientBuilder) -> Result<Self, LlmError> {
        ensure_crypto_provider();
        builder
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map(Self)
            .map_err(|e| LlmError::Config(format!("couldn't build the HTTP client: {e}")))
    }

    pub(crate) fn inner(&self) -> &reqwest::Client {
        &self.0
    }
}

static CLIENT: LazyLock<HttpClient> = LazyLock::new(|| {
    HttpClient::from_builder(
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .pool_idle_timeout(Duration::from_secs(90)),
    )
    .expect("the TLS backend initializes")
});

/// The process's client, so every call shares one connection pool.
pub fn default_http_client() -> HttpClient {
    CLIENT.clone()
}

/// Whether a header's value is a credential, kept out of `Debug` output.
fn is_sensitive(name: &HeaderName) -> bool {
    let name = name.as_str();
    name == "authorization"
        || ["key", "token", "secret", "cookie", "auth", "password"]
            .iter()
            .any(|word| name.contains(word))
}

/// Request headers from name/value pairs. A header the user configured with
/// a name or value HTTP can't carry is a configuration error, not a panic.
pub(crate) fn header_map<'a>(
    pairs: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Result<HeaderMap, LlmError> {
    let mut headers = HeaderMap::new();
    for (name, value) in pairs {
        let name = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| LlmError::Config(format!("invalid header name: {name}")))?;
        // `from_str` takes only ASCII. Neither takes a line break.
        let mut value = HeaderValue::from_bytes(value.as_bytes())
            .map_err(|_| LlmError::Config(format!("invalid value for header {name}")))?;
        if is_sensitive(&name) {
            value.set_sensitive(true);
        }
        headers.insert(name, value);
    }
    Ok(headers)
}

/// A request body as JSON.
pub(crate) fn json_body(value: &impl serde::Serialize) -> Result<Bytes, LlmError> {
    serde_json::to_vec(value)
        .map(Bytes::from)
        .map_err(|e| LlmError::Encode(e.to_string()))
}

/// `base` and `path` joined with exactly one slash between them.
pub(crate) fn join_url(base: &str, path: &str) -> String {
    format!(
        "{}/{}",
        base.trim_end_matches('/'),
        path.trim_start_matches('/')
    )
}

/// A body read up to a limit.
pub(crate) struct LimitedBody {
    pub(crate) bytes: Vec<u8>,
    /// The body went on past the limit; `bytes` holds its first `limit` bytes.
    pub(crate) truncated: bool,
}

/// Reads a body, stopping at `limit` bytes.
pub(crate) async fn read_limited(
    response: reqwest::Response,
    limit: usize,
    url: &str,
) -> Result<LimitedBody, LlmError> {
    let expected = response.content_length().unwrap_or(0) as usize;
    let mut bytes = Vec::with_capacity(expected.min(limit));
    let mut body = response.bytes_stream();
    while let Some(chunk) = body.next().await {
        let chunk = chunk.map_err(|e| LlmError::from_reqwest(e, url))?;
        let room = limit - bytes.len();
        if chunk.len() > room {
            bytes.extend_from_slice(&chunk[..room]);
            return Ok(LimitedBody {
                bytes,
                truncated: true,
            });
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(LimitedBody {
        bytes,
        truncated: false,
    })
}

/// Runs `future` unless `cancel` fires first.
pub(crate) async fn cancellable<T>(
    cancel: &CancellationToken,
    future: impl Future<Output = Result<T, LlmError>>,
) -> Result<T, LlmError> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(LlmError::Cancelled),
        result = future => result,
    }
}

/// POSTs `body` and returns the response once it has a 2xx status. Any other
/// status is returned as [`LlmError::Api`] with what the provider said.
pub(crate) async fn post(
    client: &HttpClient,
    url: &str,
    headers: HeaderMap,
    body: impl Into<reqwest::Body>,
    cancel: &CancellationToken,
) -> Result<reqwest::Response, LlmError> {
    cancellable(cancel, async {
        let response = client
            .inner()
            .post(url)
            .headers(headers)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body)
            .send()
            .await
            .map_err(|e| LlmError::from_reqwest(e, url))?;
        if response.status().is_success() {
            return Ok(response);
        }
        Err(api_error(response, url).await)
    })
    .await
}

/// Builds the error for a non-2xx response, reading what the provider said.
pub(crate) async fn api_error(response: reqwest::Response, url: &str) -> LlmError {
    let status = response.status().as_u16();
    let retry_after = retry_after(response.headers());
    let body = match read_limited(response, MAX_ERROR_BODY_BYTES, url).await {
        Ok(body) => String::from_utf8_lossy(&body.bytes).into_owned(),
        Err(e) => return e,
    };
    let parsed: Option<Value> = serde_json::from_str(&body).ok();
    let (message, error_type) = parsed.as_ref().map(error_fields).unwrap_or((None, None));
    let message = message
        .or_else(|| (!body.trim().is_empty() && body.len() < 300).then(|| body.trim().to_string()))
        .unwrap_or_else(|| {
            reqwest::StatusCode::from_u16(status)
                .ok()
                .and_then(|s| s.canonical_reason())
                .unwrap_or("request failed")
                .to_string()
        });
    LlmError::Api(ApiError {
        message,
        status: Some(status),
        url: Some(url.to_string()),
        body: Some(body),
        error_type,
        retry_after,
    })
}

/// The message and type out of the error shapes providers and gateways
/// answer with: `{error: {message, type}}`, `{error: "…"}`, `{message}`,
/// `{detail}`, or a JSON array of one of those (Gemini's streamed errors).
pub(crate) fn error_fields(value: &Value) -> (Option<String>, Option<String>) {
    let value = match value {
        Value::Array(items) if !items.is_empty() => &items[0],
        other => other,
    };
    let string = |v: Option<&Value>| v.and_then(Value::as_str).map(str::to_string);
    if let Some(error) = value.get("error") {
        if let Some(text) = error.as_str() {
            return (Some(text.to_string()), string(value.get("type")));
        }
        let message = string(error.get("message"));
        let kind = string(error.get("type"))
            .or_else(|| string(error.get("status")))
            .or_else(|| string(error.get("code")));
        if message.is_some() {
            return (message, kind);
        }
    }
    let message = string(value.get("message"))
        .or_else(|| string(value.get("Message")))
        .or_else(|| string(value.get("detail")));
    (message, string(value.get("type")))
}

/// How long the provider asked us to wait, from `retry-after-ms` or
/// `retry-after` in seconds.
fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    // A value `Duration` can't hold (negative, NaN, infinite, huge) is ignored.
    let duration = |name: &str, scale: f64| -> Option<Duration> {
        let number = headers
            .get(name)?
            .to_str()
            .ok()?
            .trim()
            .parse::<f64>()
            .ok()?;
        Duration::try_from_secs_f64(number / scale).ok()
    };
    duration("retry-after-ms", 1000.0).or_else(|| duration("retry-after", 1.0))
}

/// Reads a whole JSON response into `T`.
pub(crate) async fn read_json<T: DeserializeOwned>(
    response: reqwest::Response,
    url: &str,
    cancel: &CancellationToken,
) -> Result<T, LlmError> {
    let body = cancellable(cancel, read_limited(response, MAX_JSON_BODY_BYTES, url)).await?;
    if body.truncated {
        return Err(LlmError::InvalidResponse {
            message: format!(
                "the provider's answer was over {} MiB",
                MAX_JSON_BODY_BYTES / (1024 * 1024)
            ),
            url: Some(url.to_string()),
            body: None,
        });
    }
    serde_json::from_slice(&body.bytes).map_err(|e| LlmError::InvalidResponse {
        message: format!("the provider's answer was not the expected shape: {e}"),
        url: Some(url.to_string()),
        body: Some(String::from_utf8_lossy(&body.bytes).into_owned()),
    })
}

/// Turns raw body bytes into model events, keeping whatever partial frame a
/// chunk ends in until the next one completes it.
pub(crate) trait StreamDecoder: Send + 'static {
    fn feed(&mut self, chunk: &[u8], out: &mut VecDeque<Result<ModelEvent, LlmError>>);

    /// Called once when the body ends. A stream that ended before the
    /// provider said it was finished pushes an error here.
    fn end(&mut self, out: &mut VecDeque<Result<ModelEvent, LlmError>>);
}

struct StreamState<D> {
    body: BoxStream<'static, reqwest::Result<Bytes>>,
    decoder: D,
    queue: VecDeque<Result<ModelEvent, LlmError>>,
    url: String,
    cancel: CancellationToken,
    done: bool,
}

/// Decodes a response body as it arrives. The stream stops after its first
/// error, ends with [`LlmError::Cancelled`] when `cancel` fires, and fails
/// with a timeout when the provider goes quiet for too long.
pub(crate) fn decode_stream<D: StreamDecoder>(
    response: reqwest::Response,
    decoder: D,
    url: &str,
    cancel: &CancellationToken,
) -> ModelStream {
    let state = StreamState {
        body: response.bytes_stream().boxed(),
        decoder,
        queue: VecDeque::new(),
        url: url.to_string(),
        cancel: cancel.clone(),
        done: false,
    };
    stream::unfold(state, |mut state| async move {
        loop {
            if let Some(item) = state.queue.pop_front() {
                if item.is_err() {
                    state.done = true;
                    state.queue.clear();
                }
                return Some((item, state));
            }
            if state.done {
                return None;
            }
            let next = tokio::select! {
                biased;
                _ = state.cancel.cancelled() => {
                    state.queue.push_back(Err(LlmError::Cancelled));
                    continue;
                }
                next = tokio::time::timeout(STREAM_IDLE_TIMEOUT, state.body.next()) => next,
            };
            match next {
                Err(_) => state.queue.push_back(Err(LlmError::Transport {
                    message: format!(
                        "the provider sent nothing for {} minutes",
                        STREAM_IDLE_TIMEOUT.as_secs() / 60
                    ),
                    kind: TransportKind::Timeout,
                    url: Some(state.url.clone()),
                })),
                Ok(Some(Ok(chunk))) => state.decoder.feed(&chunk, &mut state.queue),
                Ok(Some(Err(e))) => {
                    let mut error = LlmError::from_reqwest(e, &state.url);
                    if let LlmError::Transport { kind, .. } = &mut error {
                        *kind = TransportKind::Interrupted;
                    }
                    state.queue.push_back(Err(error));
                }
                Ok(None) => {
                    state.done = true;
                    state.decoder.end(&mut state.queue);
                }
            }
        }
    })
    .boxed()
}

/// The error for a stream that closed before its finish event.
pub(crate) fn ended_early(url: &str) -> LlmError {
    LlmError::Transport {
        message: "the stream ended before the model finished".into(),
        kind: TransportKind::Interrupted,
        url: Some(url.to_string()),
    }
}

/// One server-sent event.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct SseEvent {
    pub event: Option<String>,
    pub data: String,
}

/// An incremental server-sent-events parser. It keeps only the unfinished
/// line between chunks.
#[derive(Debug, Default)]
pub(crate) struct SseParser {
    buf: Vec<u8>,
    /// How much of `buf` is known to hold no newline, so a long line arriving
    /// in many chunks isn't rescanned from its start each time.
    scanned: usize,
    event: Option<String>,
    data: String,
    has_data: bool,
}

impl SseParser {
    /// Parses what `chunk` completes. Errors when a line or an event grows
    /// past [`MAX_EVENT_BYTES`], which only a broken or hostile server sends.
    pub fn feed(&mut self, chunk: &[u8], out: &mut Vec<SseEvent>) -> Result<(), LlmError> {
        self.buf.extend_from_slice(chunk);
        // Taken out so each line can borrow it while `self` is updated.
        let buf = std::mem::take(&mut self.buf);
        let mut start = 0;
        let mut search_from = self.scanned;
        let mut result = Ok(());
        while let Some(offset) = buf[search_from..].iter().position(|&b| b == b'\n') {
            let end = search_from + offset;
            let line = &buf[start..end];
            self.line(line.strip_suffix(b"\r").unwrap_or(line), out);
            start = end + 1;
            search_from = start;
            if self.data.len() > MAX_EVENT_BYTES {
                result = Err(too_long());
                break;
            }
        }
        self.buf = buf;
        self.buf.drain(..start);
        self.scanned = self.buf.len();
        if self.buf.len() > MAX_EVENT_BYTES {
            result = Err(too_long());
        }
        result
    }

    /// Dispatches an event the body ended without a blank line after.
    pub fn finish(&mut self, out: &mut Vec<SseEvent>) {
        if !self.buf.is_empty() {
            let rest = std::mem::take(&mut self.buf);
            self.scanned = 0;
            self.line(rest.strip_suffix(b"\r").unwrap_or(&rest), out);
        }
        self.dispatch(out);
    }

    fn line(&mut self, line: &[u8], out: &mut Vec<SseEvent>) {
        if line.is_empty() {
            self.dispatch(out);
            return;
        }
        if line[0] == b':' {
            return;
        }
        let (field, value) = match line.iter().position(|&b| b == b':') {
            Some(colon) => {
                let value = &line[colon + 1..];
                (&line[..colon], value.strip_prefix(b" ").unwrap_or(value))
            }
            None => (line, &b""[..]),
        };
        match field {
            b"event" => self.event = Some(String::from_utf8_lossy(value).into_owned()),
            b"data" => {
                if self.has_data {
                    self.data.push('\n');
                }
                self.data.push_str(&String::from_utf8_lossy(value));
                self.has_data = true;
            }
            _ => {}
        }
    }

    fn dispatch(&mut self, out: &mut Vec<SseEvent>) {
        if self.has_data {
            out.push(SseEvent {
                event: self.event.take(),
                data: std::mem::take(&mut self.data),
            });
            self.has_data = false;
        }
        self.event = None;
    }
}

fn too_long() -> LlmError {
    LlmError::InvalidResponse {
        message: format!(
            "the provider streamed an event over {} MiB",
            MAX_EVENT_BYTES / (1024 * 1024)
        ),
        url: None,
        body: None,
    }
}

/// What a provider does with each server-sent event.
pub(crate) trait SseHandler: Send + 'static {
    fn event(&mut self, event: SseEvent, out: &mut Vec<ModelEvent>) -> Result<(), LlmError>;

    /// Called when the body ends; errors if the provider never finished.
    fn end(&mut self, out: &mut Vec<ModelEvent>) -> Result<(), LlmError>;
}

/// Adapts an [`SseHandler`] to a [`StreamDecoder`].
pub(crate) struct Sse<H> {
    parser: SseParser,
    handler: H,
    events: Vec<SseEvent>,
    model_events: Vec<ModelEvent>,
}

impl<H: SseHandler> Sse<H> {
    pub fn new(handler: H) -> Self {
        Self {
            parser: SseParser::default(),
            handler,
            events: Vec::new(),
            model_events: Vec::new(),
        }
    }

    fn drain(&mut self, out: &mut VecDeque<Result<ModelEvent, LlmError>>) {
        for event in self.events.drain(..) {
            let result = self.handler.event(event, &mut self.model_events);
            out.extend(self.model_events.drain(..).map(Ok));
            if let Err(e) = result {
                out.push_back(Err(e));
                return;
            }
        }
    }
}

impl<H: SseHandler> StreamDecoder for Sse<H> {
    fn feed(&mut self, chunk: &[u8], out: &mut VecDeque<Result<ModelEvent, LlmError>>) {
        let parsed = self.parser.feed(chunk, &mut self.events);
        self.drain(out);
        if let Err(e) = parsed {
            out.push_back(Err(e));
        }
    }

    fn end(&mut self, out: &mut VecDeque<Result<ModelEvent, LlmError>>) {
        self.parser.finish(&mut self.events);
        self.drain(out);
        let result = self.handler.end(&mut self.model_events);
        out.extend(self.model_events.drain(..).map(Ok));
        if let Err(e) = result {
            out.push_back(Err(e));
        }
    }
}

/// Parses one event's JSON data.
pub(crate) fn parse_data<T: DeserializeOwned>(data: &str) -> Result<T, LlmError> {
    serde_json::from_str(data).map_err(|e| LlmError::InvalidResponse {
        message: format!("the provider streamed an event that was not the expected shape: {e}"),
        url: None,
        body: Some(data.to_string()),
    })
}

/// A JSON value from a tool call's argument text. Text that isn't JSON is
/// kept as a string so the tool loop can report it as invalid input.
pub(crate) fn parse_tool_input(arguments: &str) -> Value {
    if arguments.trim().is_empty() {
        return Value::Object(Default::default());
    }
    serde_json::from_str(arguments).unwrap_or_else(|_| Value::String(arguments.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_all(chunks: &[&str]) -> Vec<SseEvent> {
        let mut parser = SseParser::default();
        let mut out = Vec::new();
        for chunk in chunks {
            parser.feed(chunk.as_bytes(), &mut out).unwrap();
        }
        parser.finish(&mut out);
        out
    }

    #[test]
    fn parses_events_split_across_chunks() {
        let events = parse_all(&[
            "event: message_start\nda",
            "ta: {\"a\":1}\n",
            "\n: keep-alive\n\ndata: [DONE]\r\n\r\n",
        ]);
        assert_eq!(
            events,
            [
                SseEvent {
                    event: Some("message_start".into()),
                    data: "{\"a\":1}".into()
                },
                SseEvent {
                    event: None,
                    data: "[DONE]".into()
                },
            ]
        );
    }

    #[test]
    fn joins_multi_line_data_and_dispatches_a_trailing_event() {
        let events = parse_all(&["data: one\ndata: two\n\ndata: last"]);
        assert_eq!(events[0].data, "one\ntwo");
        assert_eq!(events[1].data, "last");
    }

    #[test]
    fn reads_the_common_error_shapes() {
        let fields = |s: &str| error_fields(&serde_json::from_str(s).unwrap());
        assert_eq!(
            fields(
                r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#
            ),
            (Some("Overloaded".into()), Some("overloaded_error".into()))
        );
        assert_eq!(
            fields(r#"{"error":"model not found"}"#),
            (Some("model not found".into()), None)
        );
        assert_eq!(
            fields(r#"[{"error":{"code":400,"message":"bad","status":"INVALID_ARGUMENT"}}]"#),
            (Some("bad".into()), Some("INVALID_ARGUMENT".into()))
        );
        assert_eq!(
            fields(r#"{"message":"denied"}"#),
            (Some("denied".into()), None)
        );
    }

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        header_map(pairs.iter().copied()).unwrap()
    }

    #[test]
    fn a_header_value_may_hold_non_ascii_text_but_no_control_characters() {
        assert_eq!(
            headers(&[("x-team", "Zoë")])["x-team"].as_bytes(),
            "Zoë".as_bytes()
        );
        for value in ["a\r\nx-other: b", "a\nb", "a\0b", "a\x7fb"] {
            assert!(header_map([("x-team", value)]).is_err(), "{value:?}");
        }
    }

    #[test]
    fn reads_retry_after_in_seconds_or_milliseconds() {
        assert_eq!(
            retry_after(&headers(&[("retry-after", "3")])),
            Some(Duration::from_secs(3))
        );
        assert_eq!(
            retry_after(&headers(&[("retry-after-ms", "250"), ("retry-after", "9")])),
            Some(Duration::from_millis(250))
        );
        assert_eq!(retry_after(&headers(&[])), None);
    }

    #[test]
    fn ignores_a_retry_after_no_duration_can_hold() {
        for value in ["inf", "1e400", "-5", "NaN", "soon"] {
            assert_eq!(
                retry_after(&headers(&[("retry-after", value)])),
                None,
                "{value}"
            );
            assert_eq!(
                retry_after(&headers(&[("retry-after-ms", value)])),
                None,
                "{value}"
            );
        }
    }

    #[test]
    fn marks_credential_headers_sensitive() {
        let map = headers(&[
            ("Authorization", "Bearer x"),
            ("x-api-key", "k"),
            ("X-Auth-Token", "t"),
            ("Cookie", "c"),
            ("X-Client-Secret", "s"),
            ("X-Team", "core"),
        ]);
        let sensitive: Vec<&str> = map
            .iter()
            .filter(|(_, v)| v.is_sensitive())
            .map(|(k, _)| k.as_str())
            .collect();
        assert_eq!(
            sensitive,
            [
                "authorization",
                "x-api-key",
                "x-auth-token",
                "cookie",
                "x-client-secret"
            ]
        );
    }

    #[test]
    fn refuses_a_line_longer_than_the_event_limit() {
        let mut parser = SseParser::default();
        let mut out = Vec::new();
        let chunk = vec![b'a'; 1024 * 1024];
        let mut result = Ok(());
        for _ in 0..=MAX_EVENT_BYTES / chunk.len() {
            result = parser.feed(&chunk, &mut out);
            if result.is_err() {
                break;
            }
        }
        assert!(matches!(result, Err(LlmError::InvalidResponse { .. })));
    }

    #[test]
    fn refuses_an_event_whose_data_lines_add_up_past_the_limit() {
        let mut parser = SseParser::default();
        let mut out = Vec::new();
        let line = format!("data: {}\n", "a".repeat(1024 * 1024));
        let mut result = Ok(());
        for _ in 0..=MAX_EVENT_BYTES / (1024 * 1024) {
            result = parser.feed(line.as_bytes(), &mut out);
            if result.is_err() {
                break;
            }
        }
        assert!(result.is_err());
        assert!(out.is_empty());
    }

    #[test]
    fn joins_a_url_with_one_slash() {
        assert_eq!(join_url("http://h:1/", "/v1"), "http://h:1/v1");
        assert_eq!(join_url("http://h:1", "api/chat"), "http://h:1/api/chat");
    }

    /// Each chunk becomes one text delta.
    struct Chunks;

    impl StreamDecoder for Chunks {
        fn feed(&mut self, chunk: &[u8], out: &mut VecDeque<Result<ModelEvent, LlmError>>) {
            out.push_back(Ok(ModelEvent::TextDelta(
                String::from_utf8_lossy(chunk).into_owned(),
            )));
        }

        fn end(&mut self, _: &mut VecDeque<Result<ModelEvent, LlmError>>) {}
    }

    /// A response that sends one chunk and then nothing, without closing.
    fn stalled_response() -> reqwest::Response {
        let body = stream::iter([Ok::<_, std::io::Error>(Bytes::from_static(b"hi"))])
            .chain(stream::pending());
        reqwest::Response::from(
            axum::http::Response::builder()
                .body(reqwest::Body::wrap_stream(body))
                .unwrap(),
        )
    }

    #[tokio::test]
    async fn a_stream_ends_with_cancelled_when_its_token_fires_mid_body() {
        let cancel = CancellationToken::new();
        let mut stream = decode_stream(stalled_response(), Chunks, "http://x", &cancel);
        assert!(matches!(
            stream.next().await,
            Some(Ok(ModelEvent::TextDelta(_)))
        ));
        cancel.cancel();
        assert!(matches!(
            stream.next().await,
            Some(Err(LlmError::Cancelled))
        ));
        assert!(stream.next().await.is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn a_stream_that_goes_quiet_fails_with_a_timeout() {
        let cancel = CancellationToken::new();
        let mut stream = decode_stream(stalled_response(), Chunks, "http://x", &cancel);
        stream.next().await;
        let error = stream.next().await;
        assert!(
            matches!(
                error,
                Some(Err(LlmError::Transport {
                    kind: TransportKind::Timeout,
                    ..
                }))
            ),
            "{error:?}"
        );
    }
}
