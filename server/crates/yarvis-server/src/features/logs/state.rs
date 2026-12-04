//! An in-memory tail of everything the server logged, so the app can show the
//! user what happened without running the process from a terminal: a
//! packaged build's stdout goes nowhere they can reach. Ported from
//! `lib/log.ts`.
//!
//! Capture is a `tracing` layer, not a logging API of its own: every log line
//! is already written where something went wrong, and a parallel API would
//! only be adopted by the code that remembered to. The same redaction applies
//! to the console copy through [`RedactingWriter`], since the log file is the
//! copy a user is invited to attach to a bug report.

use std::collections::{BTreeSet, VecDeque};
use std::fmt::Write as _;
use std::io::Write;
use std::sync::{Arc, LazyLock, Mutex};

use serde::{Deserialize, Serialize};
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::{Context, Layer};
use yarvis_db::Timestamp;
use yarvis_llm::error::redact_secrets;

/// Entries kept in memory. A few thousand lines covers a session's work.
pub const CAPACITY: usize = 2000;
/// Longest single line kept, in characters, so a stray dump can't push the
/// useful lines out.
const MAX_LINE: usize = 8000;
/// Longest `[scope]` prefix read as a scope.
const MAX_SCOPE: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Debug,
    Info,
    Warn,
    Error,
}

impl LogLevel {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "debug" => Some(Self::Debug),
            "info" => Some(Self::Info),
            "warn" => Some(Self::Warn),
            "error" => Some(Self::Error),
            _ => None,
        }
    }

    fn from_tracing(level: &Level) -> Self {
        match *level {
            Level::ERROR => Self::Error,
            Level::WARN => Self::Warn,
            Level::INFO => Self::Info,
            _ => Self::Debug,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LogEntry {
    /// Rises within a process run; the cursor a poller passes back as `after`.
    pub seq: u64,
    pub at: Timestamp,
    pub level: LogLevel,
    /// The `[chat]`-style prefix the line opened with, if any.
    pub scope: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, Default)]
pub struct LogQuery {
    /// Lowest level to include.
    pub min_level: Option<LogLevel>,
    /// Only lines from this scope.
    pub scope: Option<String>,
    /// Only lines whose message contains this text, case-insensitively.
    pub contains: Option<String>,
    /// Only entries newer than this `seq`, for polling without re-reading the tail.
    pub after: Option<u64>,
    /// `None` is 500.
    pub limit: Option<usize>,
}

#[derive(Default)]
struct Buffer {
    entries: VecDeque<LogEntry>,
    next_seq: u64,
}

/// A handle to a log tail. `Default` is the process's own tail, the one the
/// layer `main` installs feeds; [`LogTail::new`] makes a separate one for a
/// test.
#[derive(Clone)]
pub struct LogTail {
    buffer: Arc<Mutex<Buffer>>,
}

static GLOBAL: LazyLock<LogTail> = LazyLock::new(LogTail::new);

impl Default for LogTail {
    fn default() -> Self {
        Self::global()
    }
}

impl LogTail {
    pub fn new() -> Self {
        Self {
            buffer: Arc::new(Mutex::new(Buffer {
                entries: VecDeque::new(),
                next_seq: 1,
            })),
        }
    }

    /// The process's tail.
    pub fn global() -> Self {
        GLOBAL.clone()
    }

    /// The `tracing` layer that feeds this tail.
    pub fn layer(&self) -> TailLayer {
        TailLayer { tail: self.clone() }
    }

    fn buffer(&self) -> std::sync::MutexGuard<'_, Buffer> {
        self.buffer.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Adds one line and answers with it as kept: redacted and capped.
    pub fn record(&self, level: LogLevel, line: &str) -> String {
        let kept = redact_and_cap(line);
        let (scope, message) = split_scope(&kept);
        let entry_scope = scope.map(str::to_string);
        let message = message.to_string();
        let mut buffer = self.buffer();
        let seq = buffer.next_seq;
        buffer.next_seq += 1;
        buffer.entries.push_back(LogEntry {
            seq,
            at: Timestamp::now(),
            level,
            scope: entry_scope,
            message,
        });
        while buffer.entries.len() > CAPACITY {
            buffer.entries.pop_front();
        }
        kept
    }

    /// The most recent matching entries, oldest first.
    pub fn recent(&self, query: &LogQuery) -> Vec<LogEntry> {
        let min = query.min_level.unwrap_or(LogLevel::Debug);
        let needle = query.contains.as_deref().map(str::to_lowercase);
        let limit = query.limit.unwrap_or(500);
        let buffer = self.buffer();
        let mut matched: Vec<LogEntry> = buffer
            .entries
            .iter()
            .rev()
            .filter(|e| {
                e.level >= min
                    && query
                        .scope
                        .as_deref()
                        .is_none_or(|s| s.is_empty() || e.scope.as_deref() == Some(s))
                    && query.after.is_none_or(|after| e.seq > after)
                    && needle
                        .as_deref()
                        .is_none_or(|n| n.is_empty() || e.message.to_lowercase().contains(n))
            })
            .take(limit)
            .cloned()
            .collect();
        matched.reverse();
        matched
    }

    /// Every scope seen in the tail, sorted, for a filter the user picks from.
    pub fn known_scopes(&self) -> Vec<String> {
        self.buffer()
            .entries
            .iter()
            .filter_map(|e| e.scope.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }
}

/// Redacts before truncating: a credential straddling the cut would otherwise
/// lose the tail that makes it match, and half a token is still a leak.
fn redact_and_cap(line: &str) -> String {
    let redacted = redact_secrets(line);
    match redacted.char_indices().nth(MAX_LINE) {
        Some((cut, _)) => format!("{}…", &redacted[..cut]),
        None => redacted,
    }
}

/// Splits a leading `[scope]`, as every hand-written log line is prefixed.
fn split_scope(line: &str) -> (Option<&str>, &str) {
    let Some(rest) = line.strip_prefix('[') else {
        return (None, line);
    };
    let Some(end) = rest.find(']') else {
        return (None, line);
    };
    let scope = &rest[..end];
    let valid = (1..=MAX_SCOPE).contains(&scope.len())
        && scope
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'_' | b'-'));
    if !valid {
        return (None, line);
    }
    (Some(scope), rest[end + 1..].trim_start())
}

/// Feeds every event into a [`LogTail`].
pub struct TailLayer {
    tail: LogTail,
}

impl<S: Subscriber> Layer<S> for TailLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let mut line = LineVisitor::default();
        event.record(&mut line);
        self.tail.record(
            LogLevel::from_tracing(event.metadata().level()),
            &line.finish(),
        );
    }
}

/// The event's message, then its other fields as `name=value`.
#[derive(Default)]
struct LineVisitor {
    message: String,
    fields: String,
}

impl LineVisitor {
    fn finish(self) -> String {
        if self.fields.is_empty() {
            self.message
        } else if self.message.is_empty() {
            self.fields.trim_start().to_string()
        } else {
            self.message + &self.fields
        }
    }
}

impl Visit for LineVisitor {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message.push_str(value);
        } else {
            let _ = write!(self.fields, " {}={value}", field.name());
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            let _ = write!(self.message, "{value:?}");
        } else {
            let _ = write!(self.fields, " {}={value:?}", field.name());
        }
    }
}

/// Wraps the console writer so what reaches stdout, and the log file the
/// app tees it into, is redacted the same way the tail is.
pub struct RedactingWriter<M> {
    inner: M,
}

impl<M> RedactingWriter<M> {
    pub fn new(inner: M) -> Self {
        Self { inner }
    }
}

impl<'a, M: MakeWriter<'a>> MakeWriter<'a> for RedactingWriter<M> {
    type Writer = RedactedLine<M::Writer>;

    fn make_writer(&'a self) -> Self::Writer {
        RedactedLine {
            inner: self.inner.make_writer(),
            pending: Vec::new(),
        }
    }
}

/// Buffers one formatted event and writes it, redacted, when dropped. The
/// `fmt` layer makes one writer per event, so a line is never split across
/// two.
pub struct RedactedLine<W: Write> {
    inner: W,
    pending: Vec<u8>,
}

impl<W: Write> Write for RedactedLine<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.pending.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if !self.pending.is_empty() {
            let text = String::from_utf8_lossy(&self.pending);
            self.inner.write_all(redact_secrets(&text).as_bytes())?;
            self.pending.clear();
        }
        self.inner.flush()
    }
}

impl<W: Write> Drop for RedactedLine<W> {
    fn drop(&mut self) {
        let _ = self.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "sk-ant-abcdef0123456789abcdef";

    fn messages(entries: Vec<LogEntry>) -> Vec<String> {
        entries.into_iter().map(|e| e.message).collect()
    }

    // record

    #[test]
    fn splits_the_scope_prefix_every_log_line_already_carries() {
        let tail = LogTail::new();
        tail.record(LogLevel::Error, "[chat] model error: nope");
        let entry = &tail.recent(&LogQuery::default())[0];
        assert_eq!(entry.scope.as_deref(), Some("chat"));
        assert_eq!(entry.message, "model error: nope");
    }

    #[test]
    fn keeps_an_unprefixed_line_whole() {
        let tail = LogTail::new();
        tail.record(LogLevel::Info, "listening on 127.0.0.1:1234");
        let entry = &tail.recent(&LogQuery::default())[0];
        assert_eq!(entry.scope, None);
        assert_eq!(entry.message, "listening on 127.0.0.1:1234");
    }

    #[test]
    fn redacts_credentials_before_they_are_held_in_memory() {
        let tail = LogTail::new();
        tail.record(
            LogLevel::Error,
            &format!("[llm] Wrong API key provided: {TOKEN}."),
        );
        assert!(
            tail.recent(&LogQuery::default())[0]
                .message
                .contains("[redacted-token]")
        );
    }

    #[test]
    fn returns_the_redacted_line_which_is_what_the_console_gets() {
        let line = LogTail::new().record(LogLevel::Error, &format!("[llm] key: {TOKEN}"));
        assert_eq!(line, "[llm] key: [redacted-token]");
    }

    // recentLogs

    #[test]
    fn filters_by_level_scope_text_and_cursor() {
        let tail = LogTail::new();
        tail.record(LogLevel::Debug, "[chat] noisy");
        tail.record(LogLevel::Warn, "[chat] careful");
        tail.record(LogLevel::Error, "[mcp] broken");

        let query = |q: LogQuery| messages(tail.recent(&q));
        assert_eq!(
            query(LogQuery {
                min_level: Some(LogLevel::Warn),
                ..LogQuery::default()
            }),
            ["careful", "broken"]
        );
        assert_eq!(
            query(LogQuery {
                scope: Some("mcp".into()),
                ..LogQuery::default()
            }),
            ["broken"]
        );
        assert_eq!(
            query(LogQuery {
                contains: Some("CARE".into()),
                ..LogQuery::default()
            }),
            ["careful"]
        );
        let after = tail.recent(&LogQuery::default())[0].seq;
        assert_eq!(
            query(LogQuery {
                after: Some(after),
                ..LogQuery::default()
            }),
            ["careful", "broken"]
        );
    }

    #[test]
    fn returns_the_newest_entries_when_the_limit_bites() {
        let tail = LogTail::new();
        for i in 0..5 {
            tail.record(LogLevel::Info, &format!("line {i}"));
        }
        assert_eq!(
            messages(tail.recent(&LogQuery {
                limit: Some(2),
                ..LogQuery::default()
            })),
            ["line 3", "line 4"]
        );
    }

    // knownScopes

    #[test]
    fn lists_each_scope_once_sorted() {
        let tail = LogTail::new();
        tail.record(LogLevel::Info, "[mcp] a");
        tail.record(LogLevel::Info, "[chat] b");
        tail.record(LogLevel::Info, "[mcp] c");
        tail.record(LogLevel::Info, "unscoped");
        assert_eq!(tail.known_scopes(), ["chat", "mcp"]);
    }

    // capacity and truncation

    #[test]
    fn keeps_only_the_newest_lines_once_the_buffer_is_full() {
        let tail = LogTail::new();
        for i in 0..2100 {
            tail.record(LogLevel::Info, &format!("line {i}"));
        }
        let kept = tail.recent(&LogQuery {
            limit: Some(2000),
            ..LogQuery::default()
        });
        assert_eq!(kept.len(), 2000);
        assert_eq!(kept[0].message, "line 100");
    }

    #[test]
    fn redacts_before_truncating_so_a_token_straddling_the_cut_cant_survive() {
        let tail = LogTail::new();
        tail.record(LogLevel::Error, &format!("{} {TOKEN}", "x".repeat(7985)));
        assert!(
            !tail.recent(&LogQuery::default())[0]
                .message
                .contains("sk-ant-")
        );
    }

    #[test]
    fn caps_a_long_line() {
        let tail = LogTail::new();
        tail.record(LogLevel::Info, &"é".repeat(9000));
        let message = &tail.recent(&LogQuery::default())[0].message;
        assert_eq!(message.chars().count(), MAX_LINE + 1);
        assert!(message.ends_with('…'));
    }

    #[test]
    fn reads_only_a_well_formed_scope() {
        assert_eq!(split_scope("[a b] x"), (None, "[a b] x"));
        assert_eq!(split_scope("[] x"), (None, "[] x"));
        assert_eq!(split_scope(&format!("[{}] x", "a".repeat(33))).0, None);
        assert_eq!(
            split_scope("[agent-runs:x_1] y"),
            (Some("agent-runs:x_1"), "y")
        );
    }

    // the tracing layer and the console writer

    #[test]
    fn the_layer_records_events_with_their_fields() {
        use tracing_subscriber::prelude::*;
        let tail = LogTail::new();
        let subscriber = tracing_subscriber::registry().with(tail.layer());
        tracing::subscriber::with_default(subscriber, || {
            tracing::warn!(code = 502, "[mcp] failed: {}", TOKEN);
            tracing::debug!("plain");
        });
        let entries = tail.recent(&LogQuery::default());
        assert_eq!(entries[0].level, LogLevel::Warn);
        assert_eq!(entries[0].scope.as_deref(), Some("mcp"));
        assert_eq!(entries[0].message, "failed: [redacted-token] code=502");
        assert_eq!(entries[1].level, LogLevel::Debug);
    }

    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);

    impl Write for Captured {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn the_console_copy_is_redacted_too() {
        let out = Captured::default();
        let sink = out.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(RedactingWriter::new(move || sink.clone()))
            .with_ansi(false)
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            tracing::error!("[llm] key: {}", TOKEN);
        });
        let text = String::from_utf8(out.0.lock().unwrap().clone()).unwrap();
        assert!(text.contains("[llm] key: [redacted-token]"), "{text}");
        assert!(!text.contains("sk-ant-"));
    }
}
