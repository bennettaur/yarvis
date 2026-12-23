//! Parsers for Claude Code's `~/.claude` data formats, free of filesystem
//! access so they can be tested with fixtures.
//!
//! Session transcripts are JSONL: one JSON object per line. Message lines
//! have type `user`/`assistant` with a `message` field; other line types
//! carry session metadata (`custom-title`, `last-prompt`, etc.).
//!
//! Every parser reads a [`BufRead`], a line at a time, so a transcript that
//! runs to tens of megabytes is never held whole in memory, and reads each
//! line into the borrowed [`Line`] rather than a JSON tree. A `&str`'s bytes
//! are a `BufRead`, which is how the tests feed them.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::io::BufRead;
use std::ops::ControlFlow;

use serde::{Deserialize, Serialize};
use serde_json::Number;

use super::line::{Block, Content, Line};

#[derive(Debug, Default, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSummary {
    pub id: Option<String>,
    pub title: Option<String>,
    pub first_prompt: Option<String>,
    pub last_prompt: Option<String>,
    pub message_count: u64,
    pub cwd: Option<String>,
    pub git_branch: Option<String>,
    pub started_at: Option<String>,
    pub updated_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TranscriptEntry {
    pub role: String,
    pub text: String,
    pub timestamp: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HistoryEntry {
    pub display: String,
    pub project: Option<String>,
    pub timestamp: Option<Number>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ActivityTurn {
    pub text: String,
    pub timestamp: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecentActivity {
    /// The newest prompts the user typed, oldest first.
    pub prompts: Vec<ActivityTurn>,
    /// The agent's newest text reply, which says where the work got to.
    pub last_reply: Option<ActivityTurn>,
    /// The newest line of any kind, including tool traffic and subagents the
    /// other fields skip.
    pub last_activity_at: Option<String>,
}

/// JavaScript's `\s`, which `String.prototype.trim` also uses. Rust's
/// `char::is_whitespace` differs on U+FEFF (JavaScript: yes) and U+0085
/// (JavaScript: no).
fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

pub(super) fn trim_js(s: &str) -> &str {
    s.trim_matches(is_js_space)
}

/// `s` trimmed, reusing its buffer when there was nothing to trim.
fn trim_owned(s: String) -> String {
    let trimmed = trim_js(&s);
    if trimmed.len() == s.len() {
        s
    } else {
        trimmed.to_string()
    }
}

/// How full a session's context was at its last reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextUse {
    pub model: String,
    /// The input tokens of the last request, cached ones included. `None` once
    /// the session has been compacted, until its next reply.
    pub tokens: Option<u64>,
}

#[derive(Deserialize)]
struct UsageLine {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    subtype: Option<String>,
    #[serde(rename = "isSidechain", default)]
    is_sidechain: bool,
    #[serde(default)]
    message: Option<UsageMessage>,
}

#[derive(Deserialize)]
struct UsageMessage {
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    usage: Option<Usage>,
}

#[derive(Deserialize)]
struct Usage {
    input_tokens: u64,
    #[serde(default)]
    cache_creation_input_tokens: Option<u64>,
    #[serde(default)]
    cache_read_input_tokens: Option<u64>,
}

/// Past any real model's window, so a corrupt count is dropped, not shown.
pub const MAX_CONTEXT_TOKENS: u64 = 100_000_000;

/// The model Claude Code names on a message it wrote itself, such as an API error.
const SYNTHETIC_MODEL: &str = "<synthetic>";

/// Finds the main thread's last reply, reading from the end.
pub(super) fn parse_context_use(transcript: &[u8]) -> Option<ContextUse> {
    let mut compacted = false;
    for line in transcript.rsplit(|b| *b == b'\n') {
        let Ok(line) = serde_json::from_slice::<UsageLine>(line) else {
            continue;
        };
        if line.kind == "system" && line.subtype.as_deref() == Some("compact_boundary") {
            compacted = true;
        }
        if line.kind != "assistant" || line.is_sidechain {
            continue;
        }
        let Some(UsageMessage {
            model: Some(model),
            usage: Some(usage),
        }) = line.message
        else {
            continue;
        };
        if model == SYNTHETIC_MODEL {
            continue;
        }
        let tokens = usage
            .input_tokens
            .saturating_add(usage.cache_creation_input_tokens.unwrap_or(0))
            .saturating_add(usage.cache_read_input_tokens.unwrap_or(0));
        return Some(ContextUse {
            model,
            tokens: (!compacted && tokens <= MAX_CONTEXT_TOKENS).then_some(tokens),
        });
    }
    None
}

/// Calls `f` with each line that parses as JSON, in order, until it breaks.
/// A blank or malformed line is skipped rather than failing the transcript.
/// Reading stops silently at an I/O error partway through a file and the
/// lines before it count.
pub(super) fn for_each_json_line<R: BufRead>(
    mut reader: R,
    mut f: impl FnMut(Line<'_>) -> ControlFlow<()>,
) {
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        // Lossy like Node's `readFile(..., "utf8")`: a stray bad byte costs
        // one character, not the line.
        let line: Cow<str> = String::from_utf8_lossy(&buf);
        let line = trim_js(&line);
        if line.is_empty() {
            continue;
        }
        if let Ok(line) = serde_json::from_str::<Line>(line)
            && f(line).is_break()
        {
            return;
        }
    }
}

/// A string field that counts as set: JavaScript's `if (obj.field)`.
fn non_empty<'a>(field: &'a Option<Cow<'_, str>>) -> Option<&'a str> {
    field.as_deref().filter(|s| !s.is_empty())
}

/// Readable text from a message's `content` (a string or an array of blocks).
pub(super) fn extract_text(content: &Content) -> String {
    match content {
        Content::Text(s) => s.to_string(),
        Content::Blocks(blocks) => {
            let mut parts: Vec<Cow<str>> = Vec::new();
            for block in blocks {
                match block.kind.as_deref() {
                    Some("text") => {
                        if let Some(text) = &block.text {
                            parts.push(Cow::Borrowed(text));
                        }
                    }
                    Some("tool_use") => {
                        let name = block.name.as_deref().unwrap_or("?");
                        parts.push(Cow::Owned(format!("[tool: {name}]")));
                    }
                    Some("tool_result") => parts.push(Cow::Borrowed("[tool result]")),
                    _ => {}
                }
            }
            trim_owned(parts.join("\n"))
        }
        Content::None => String::new(),
    }
}

pub(super) fn parse_session_summary<R: BufRead>(reader: R) -> SessionSummary {
    let mut summary = SessionSummary::default();
    for_each_json_line(reader, |line| {
        if summary.id.is_none()
            && let Some(id) = non_empty(&line.session_id)
        {
            summary.id = Some(id.to_string());
        }

        // An empty timestamp is a string, so it is recorded, but any later
        // one replaces it.
        if let Some(ts) = line.timestamp.as_deref() {
            if summary
                .started_at
                .as_deref()
                .is_none_or(|s| s.is_empty() || ts < s)
            {
                summary.started_at = Some(ts.to_string());
            }
            if summary
                .updated_at
                .as_deref()
                .is_none_or(|s| s.is_empty() || ts > s)
            {
                summary.updated_at = Some(ts.to_string());
            }
        }

        match line.kind.as_deref() {
            Some("custom-title") => {
                if let Some(title) = non_empty(&line.custom_title) {
                    summary.title = Some(title.to_string());
                }
            }
            Some("last-prompt") => {
                if let Some(prompt) = non_empty(&line.last_prompt) {
                    summary.last_prompt = Some(prompt.to_string());
                }
            }
            Some(kind @ ("user" | "assistant")) => {
                summary.message_count += 1;
                if summary.cwd.is_none()
                    && let Some(cwd) = non_empty(&line.cwd)
                {
                    summary.cwd = Some(cwd.to_string());
                }
                if summary.git_branch.is_none()
                    && let Some(branch) = non_empty(&line.git_branch)
                {
                    summary.git_branch = Some(branch.to_string());
                }
                // An empty first prompt doesn't count as one, so a later
                // string replaces it.
                if kind == "user"
                    && summary.first_prompt.as_deref().is_none_or(str::is_empty)
                    && let Content::Text(prompt) = &line.message.content
                {
                    summary.first_prompt = Some(prompt.to_string());
                }
            }
            _ => {}
        }
        ControlFlow::Continue(())
    });
    summary
}

/// The directory a session ran in, from its first message line that names
/// one. Stops reading there: listing projects needs nothing else.
pub(super) fn first_session_cwd<R: BufRead>(reader: R) -> Option<String> {
    let mut cwd = None;
    for_each_json_line(reader, |line| {
        if matches!(line.kind.as_deref(), Some("user" | "assistant"))
            && let Some(found) = non_empty(&line.cwd)
        {
            cwd = Some(found.to_string());
            return ControlFlow::Break(());
        }
        ControlFlow::Continue(())
    });
    cwd
}

pub(super) fn parse_transcript<R: BufRead>(reader: R) -> Vec<TranscriptEntry> {
    let mut entries = Vec::new();
    for_each_json_line(reader, |line| {
        let Some(kind @ ("user" | "assistant")) = line.kind.as_deref() else {
            return ControlFlow::Continue(());
        };
        let text = extract_text(&line.message.content);
        if text.is_empty() {
            return ControlFlow::Continue(());
        }
        let role = line.message.role.as_deref().unwrap_or(kind);
        entries.push(TranscriptEntry {
            role: role.to_string(),
            text,
            timestamp: line.timestamp.as_deref().map(str::to_string),
        });
        ControlFlow::Continue(())
    });
    entries
}

/// Text Claude Code writes into a user line that the user didn't type: slash
/// command plumbing, its output, injected reminders, IDE context and the
/// interrupt marker.
const INJECTED_PREFIXES: &[&str] = &[
    "<command-name>",
    "<command-message>",
    "<command-args>",
    "<local-command-",
    // A reminder whose closing tag was cut off; closed ones are stripped.
    "<system-reminder>",
    "<ide_",
    "<user-prompt-submit-hook>",
    "Caveat: The messages below were generated by the user",
    "[Request interrupted",
];

/// The blocks of `content`: a string stands for one text block, anything
/// else that isn't an array for none.
fn for_each_block<'a>(content: &'a Content, mut f: impl FnMut(Option<&'a str>, Option<&'a str>)) {
    match content {
        Content::Text(s) => f(Some("text"), Some(s)),
        Content::Blocks(blocks) => {
            for Block { kind, text, .. } in blocks {
                f(kind.as_deref(), text.as_deref());
            }
        }
        Content::None => {}
    }
}

/// `text` without its `<system-reminder>…</system-reminder>` spans. An
/// opening tag with no closing one stays: a reminder cut off mid-way is
/// recognized as injected by its prefix instead.
fn strip_reminders(text: &str) -> Cow<'_, str> {
    const OPEN: &str = "<system-reminder>";
    const CLOSE: &str = "</system-reminder>";
    if !text.contains(OPEN) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(OPEN) {
        let after = &rest[start + OPEN.len()..];
        let Some(end) = after.find(CLOSE) else { break };
        out.push_str(&rest[..start]);
        rest = &after[end + CLOSE.len()..];
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// What the user typed on a user line, or "" when the line is tool traffic
/// or harness text.
fn extract_typed_prompt(content: &Content) -> String {
    // A line carrying a tool result is the harness replying to the agent,
    // even when it also has text in it.
    let mut has_tool_result = false;
    for_each_block(content, |kind, _| {
        has_tool_result |= kind == Some("tool_result");
    });
    if has_tool_result {
        return String::new();
    }
    let mut parts: Vec<String> = Vec::new();
    for_each_block(content, |kind, text| {
        let (Some("text"), Some(text)) = (kind, text) else {
            return;
        };
        let text = strip_reminders(text);
        let text = trim_js(&text);
        if text.is_empty() || INJECTED_PREFIXES.iter().any(|p| text.starts_with(p)) {
            return;
        }
        parts.push(text.to_string());
    });
    // One part is already trimmed; several joined with `\n` are too, since
    // each part is.
    parts.join("\n")
}

/// The prose of an agent turn, leaving out its tool calls.
fn extract_reply_text(content: &Content) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for_each_block(content, |kind, text| {
        if let (Some("text"), Some(text)) = (kind, text) {
            parts.push(text);
        }
    });
    trim_owned(parts.join("\n"))
}

/// What a session was most recently doing: the last prompts the user typed,
/// with tool traffic and harness-injected lines dropped, and the agent's last
/// reply. Subagent (sidechain) lines and compaction summaries are skipped,
/// since neither is the user talking to the session.
pub(super) fn parse_recent_activity<R: BufRead>(reader: R, prompt_limit: usize) -> RecentActivity {
    let mut prompts: Vec<ActivityTurn> = Vec::new();
    let mut last_reply = None;
    let mut last_activity_at: Option<String> = None;

    for_each_json_line(reader, |line| {
        let Some(kind @ ("user" | "assistant")) = line.kind.as_deref() else {
            return ControlFlow::Continue(());
        };
        let timestamp = line.timestamp.as_deref();
        // An empty timestamp isn't activity.
        if let Some(ts) = timestamp.filter(|ts| !ts.is_empty())
            && last_activity_at.as_deref().is_none_or(|last| ts > last)
        {
            last_activity_at = Some(ts.to_string());
        }
        if line.is_sidechain || line.is_meta || line.is_compact_summary {
            return ControlFlow::Continue(());
        }

        let turn = |text: String| ActivityTurn {
            text,
            timestamp: timestamp.map(str::to_string),
        };
        if kind == "user" {
            let text = extract_typed_prompt(&line.message.content);
            if !text.is_empty() {
                prompts.push(turn(text));
            }
        } else {
            let text = extract_reply_text(&line.message.content);
            if !text.is_empty() {
                last_reply = Some(turn(text));
            }
        }
        ControlFlow::Continue(())
    });

    // A limit of 0 keeps everything.
    if prompt_limit > 0 && prompts.len() > prompt_limit {
        prompts.drain(..prompts.len() - prompt_limit);
    }
    RecentActivity {
        prompts,
        last_reply,
        last_activity_at,
    }
}

#[cfg(test)]
/// History entries newest first. `limit` is read as `slice(0, limit)`: a
/// negative one drops that many of the oldest instead.
pub(super) fn parse_history<R: BufRead>(reader: R, limit: i64) -> Vec<HistoryEntry> {
    parse_project_history(reader, limit, None)
}

/// How many of the newest history lines a project filter looks through.
const PROJECT_HISTORY_WINDOW: usize = 100_000;

/// [`parse_history`] for one project's entries, among the newest
/// [`PROJECT_HISTORY_WINDOW`] lines. Only the entries that can be returned are
/// kept while reading: the newest `limit`, or all of them for a negative one.
pub(super) fn parse_project_history<R: BufRead>(
    reader: R,
    limit: i64,
    project: Option<&str>,
) -> Vec<HistoryEntry> {
    let keep = usize::try_from(limit).ok();
    let mut kept: VecDeque<(usize, HistoryEntry)> = VecDeque::new();
    let mut lines = 0usize;
    for_each_json_line(reader, |line| {
        let index = lines;
        lines += 1;
        if project.is_some_and(|p| line.project.as_deref() != Some(p)) {
            return ControlFlow::Continue(());
        }
        kept.push_back((
            index,
            HistoryEntry {
                display: line.display.as_deref().unwrap_or_default().to_string(),
                project: line.project.as_deref().map(str::to_string),
                timestamp: line.timestamp_number,
            },
        ));
        if keep.is_some_and(|keep| kept.len() > keep) {
            kept.pop_front();
        }
        ControlFlow::Continue(())
    });
    let window_start = if project.is_some() {
        lines.saturating_sub(PROJECT_HISTORY_WINDOW)
    } else {
        0
    };
    let mut entries: Vec<HistoryEntry> = kept
        .into_iter()
        .filter(|(index, _)| *index >= window_start)
        .map(|(_, entry)| entry)
        .rev()
        .collect();
    take_js(&mut entries, limit);
    entries
}

/// `entries.slice(0, limit)` in place.
pub(super) fn take_js<T>(entries: &mut Vec<T>, limit: i64) {
    let len = entries.len() as i64;
    let end = if limit < 0 {
        len + limit
    } else {
        limit.min(len)
    };
    entries.truncate(end.max(0) as usize);
}

/// The first markdown H1, if any (see [`plan_heading`]).
#[cfg(test)]
pub(super) fn parse_plan_title(markdown: &str) -> Option<String> {
    markdown.split('\n').find_map(plan_heading)
}

/// The title in `line` if it is an H1: the match of `^#\s+(.+)$` under
/// JavaScript's rules, where `.` stops at any line terminator (so a CRLF
/// file's heading has no title) and `\s+` gives one character back to `.+`.
pub(super) fn plan_heading(line: &str) -> Option<String> {
    let after = line.strip_prefix('#')?;
    let rest = after.trim_start_matches(is_js_space);
    let spaces = &after[..after.len() - rest.len()];
    let is_terminator = |c: char| matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}');
    if spaces.is_empty() || rest.contains(is_terminator) {
        return None;
    }
    if rest.is_empty() {
        // `.+` takes the last whitespace character `\s+` handed back.
        let last = spaces.chars().next_back()?;
        return (spaces.chars().count() > 1 && !is_terminator(last)).then(String::new);
    }
    Some(trim_js(rest).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn lines(values: &[Value]) -> String {
        values
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn text_of(content: Value) -> String {
        let raw = content.to_string();
        extract_text(&serde_json::from_str::<Content>(&raw).unwrap())
    }

    fn transcript() -> String {
        let mut text = lines(&[
            json!({ "type": "custom-title", "customTitle": "My Session", "sessionId": "s1" }),
            json!({
                "type": "user",
                "sessionId": "s1",
                "timestamp": "2026-05-01T10:00:00Z",
                "cwd": "/Users/x/proj",
                "gitBranch": "main",
                "message": { "role": "user", "content": "first prompt" },
            }),
            json!({
                "type": "assistant",
                "sessionId": "s1",
                "timestamp": "2026-05-01T10:01:00Z",
                "message": {
                    "role": "assistant",
                    "content": [
                        { "type": "text", "text": "hello" },
                        { "type": "tool_use", "name": "Bash" },
                    ],
                },
            }),
            json!({ "type": "last-prompt", "lastPrompt": "final prompt", "sessionId": "s1" }),
        ]);
        text.push_str("\ndefinitely not json{");
        text
    }

    #[test]
    fn summarizes_a_session_skipping_malformed_lines() {
        let s = parse_session_summary(transcript().as_bytes());
        assert_eq!(s.id.as_deref(), Some("s1"));
        assert_eq!(s.title.as_deref(), Some("My Session"));
        assert_eq!(s.first_prompt.as_deref(), Some("first prompt"));
        assert_eq!(s.last_prompt.as_deref(), Some("final prompt"));
        assert_eq!(s.message_count, 2);
        assert_eq!(s.cwd.as_deref(), Some("/Users/x/proj"));
        assert_eq!(s.git_branch.as_deref(), Some("main"));
        assert_eq!(s.started_at.as_deref(), Some("2026-05-01T10:00:00Z"));
        assert_eq!(s.updated_at.as_deref(), Some("2026-05-01T10:01:00Z"));
    }

    #[test]
    fn extracts_text_from_string_and_block_array_content() {
        assert_eq!(text_of(json!("plain")), "plain");
        assert_eq!(
            text_of(json!([
                { "type": "text", "text": "a" },
                { "type": "tool_use", "name": "Edit" },
                { "type": "tool_result" },
            ])),
            "a\n[tool: Edit]\n[tool result]"
        );
        assert_eq!(text_of(json!([{ "type": "tool_use" }])), "[tool: ?]");
        assert_eq!(text_of(json!(5)), "");
    }

    #[test]
    fn builds_a_transcript_of_user_and_assistant_entries() {
        let entries = parse_transcript(transcript().as_bytes());
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].role, "user");
        assert_eq!(entries[0].text, "first prompt");
        assert_eq!(entries[1].text, "hello\n[tool: Bash]");
    }

    #[test]
    fn parses_history_newest_first_with_a_limit() {
        let content = lines(&[
            json!({ "display": "older", "project": "/a", "timestamp": 1 }),
            json!({ "display": "newer", "project": "/b", "timestamp": 2 }),
        ]);
        let entries = parse_history(content.as_bytes(), 1);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].display, "newer");
        // A negative limit drops the oldest, as `slice(0, -1)` does.
        assert_eq!(parse_history(content.as_bytes(), -1).len(), 1);
        assert_eq!(parse_history(content.as_bytes(), 0).len(), 0);
    }

    #[test]
    fn reads_the_first_markdown_h1_as_the_plan_title() {
        assert_eq!(
            parse_plan_title("intro\n# The Plan\nbody").as_deref(),
            Some("The Plan")
        );
        assert_eq!(parse_plan_title("no heading here"), None);
        assert_eq!(parse_plan_title("## Not an H1\n#NoSpace"), None);
        // `.` doesn't match `\r`, so a CRLF heading has no title (parity).
        assert_eq!(parse_plan_title("# Windows\r\nbody"), None);
        assert_eq!(parse_plan_title("#   ").as_deref(), Some(""));
        assert_eq!(parse_plan_title("# "), None);
    }

    #[test]
    fn ignores_a_field_of_the_wrong_type_without_dropping_the_line() {
        let content = lines(&[json!({
            "type": "user",
            "sessionId": { "a": 1 },
            "timestamp": 123,
            "cwd": 5,
            "gitBranch": ["x"],
            "customTitle": true,
            "message": { "role": 7, "content": { "text": "no" } },
        })]);
        let s = parse_session_summary(content.as_bytes());
        assert_eq!(s.message_count, 1);
        assert_eq!(s.id, None);
        assert_eq!(s.cwd, None);
        assert_eq!(s.git_branch, None);
        assert_eq!(s.started_at, None);
        assert_eq!(s.first_prompt, None);
        // A `message` that isn't an object, and lines that aren't objects.
        let content = lines(&[
            json!({ "type": "user", "message": "text", "cwd": "/a" }),
            json!(5),
            json!([1, 2]),
            json!("str"),
            json!(null),
        ]);
        let s = parse_session_summary(content.as_bytes());
        assert_eq!((s.message_count, s.cwd.as_deref()), (1, Some("/a")));
        // A block that isn't an object, a block's wrong-typed fields.
        let content = lines(&[json!({
            "type": "user",
            "message": { "content": [
                null, 5, ["x"], "s",
                { "type": 3, "text": "no" },
                { "type": "text", "text": 4 },
                { "type": "text", "text": "kept" },
                { "type": "tool_use", "name": 5 },
                { "type": "tool_use", "name": ["x"] },
            ] },
        })]);
        let entries = parse_transcript(content.as_bytes());
        assert_eq!(entries[0].text, "kept\n[tool: 5]\n[tool: ?]");
    }

    #[test]
    fn decodes_escaped_strings() {
        let content = lines(&[json!({
            "type": "user",
            "cwd": "/Users/\u{e9}/\"quoted\"",
            "timestamp": "2026-05-01T10:00:00Z",
            "message": { "role": "user", "content": "line one\nsays \"hi\" \\ \u{1f600}" },
        })]);
        assert!(content.contains("\\n") && content.contains("\\\""));
        let entries = parse_transcript(content.as_bytes());
        assert_eq!(entries[0].text, "line one\nsays \"hi\" \\ \u{1f600}");
        assert_eq!(
            parse_session_summary(content.as_bytes()).cwd.as_deref(),
            Some("/Users/\u{e9}/\"quoted\"")
        );
        // An escaped key still names its field.
        let escaped = r#"{"t\u0079pe":"user","message":{"content":"x"}}"#;
        assert_eq!(parse_session_summary(escaped.as_bytes()).message_count, 1);
    }

    /// A repeated key takes its last value, even a wrong-typed one, as
    /// `JSON.parse` does.
    #[test]
    fn a_repeated_key_takes_its_last_value() {
        let content = [
            r#"{"type":"user","type":"assistant","cwd":"/a","cwd":5,"message":{"content":"one","content":"two"}}"#,
            r#"{"type":"user","cwd":5,"cwd":"/b"}"#,
        ]
        .join("\n");
        let s = parse_session_summary(content.as_bytes());
        assert_eq!(s.first_prompt, None, "the first line ended up an assistant");
        assert_eq!(s.cwd.as_deref(), Some("/b"));
        let entries = parse_transcript(content.as_bytes());
        assert_eq!(
            (entries[0].role.as_str(), entries[0].text.as_str()),
            ("assistant", "two")
        );
    }

    #[test]
    fn an_empty_timestamp_is_replaced_by_a_later_one() {
        let content = [
            json!({ "type": "user", "timestamp": "" }),
            json!({ "type": "user", "timestamp": "2026-05-01T10:00:00Z" }),
            json!({ "type": "user", "timestamp": "2026-05-01T09:00:00Z" }),
        ]
        .map(|v| v.to_string())
        .join("\n");
        let s = parse_session_summary(content.as_bytes());
        assert_eq!(s.started_at.as_deref(), Some("2026-05-01T09:00:00Z"));
        assert_eq!(s.updated_at.as_deref(), Some("2026-05-01T10:00:00Z"));
        // Alone, it is still what the file says.
        let only = json!({ "type": "user", "timestamp": "" }).to_string();
        let s = parse_session_summary(only.as_bytes());
        assert_eq!(s.started_at.as_deref(), Some(""));
    }

    #[test]
    fn history_reads_lines_that_are_not_objects_as_empty_entries() {
        let content = "5\n[1]\nnull\n{\"display\":\"x\",\"timestamp\":1.5}";
        let entries = parse_history(content.as_bytes(), 10);
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[0].display, "x");
        assert_eq!(
            entries[0]
                .timestamp
                .as_ref()
                .map(Number::to_string)
                .as_deref(),
            Some("1.5")
        );
        assert_eq!(entries[3].display, "");
    }

    #[test]
    fn filters_a_projects_history_while_reading() {
        let content = lines(&[
            json!({ "display": "a1", "project": "/a" }),
            json!({ "display": "b1", "project": "/b" }),
            json!({ "display": "a2", "project": "/a" }),
            json!({ "display": "a3", "project": "/a" }),
        ]);
        let shown = |limit, project| {
            parse_project_history(content.as_bytes(), limit, project)
                .into_iter()
                .map(|e| e.display)
                .collect::<Vec<_>>()
        };
        assert_eq!(shown(2, Some("/a")), ["a3", "a2"]);
        assert_eq!(shown(10, Some("/a")), ["a3", "a2", "a1"]);
        assert_eq!(shown(-1, Some("/a")), ["a3", "a2"]);
        assert_eq!(shown(0, Some("/a")), Vec::<String>::new());
        assert_eq!(shown(10, Some("/none")), Vec::<String>::new());
        assert_eq!(shown(2, None), ["a3", "a2"]);
    }

    mod recent_activity {
        use super::*;

        fn at(minute: u32) -> String {
            format!("2026-05-01T10:{minute:02}:00Z")
        }

        fn line(kind: &str, minute: u32, content: Value, extra: Value) -> String {
            let mut obj = json!({
                "type": kind,
                "timestamp": at(minute),
                "message": { "role": kind, "content": content },
            });
            if let (Some(obj), Some(extra)) = (obj.as_object_mut(), extra.as_object()) {
                obj.extend(extra.clone());
            }
            obj.to_string()
        }

        fn user(minute: u32, content: Value) -> String {
            line("user", minute, content, json!({}))
        }

        fn assistant(minute: u32, content: Value) -> String {
            line("assistant", minute, content, json!({}))
        }

        fn texts(activity: &RecentActivity) -> Vec<&str> {
            activity.prompts.iter().map(|p| p.text.as_str()).collect()
        }

        #[test]
        fn keeps_only_what_the_user_typed_newest_last() {
            let content = [
                user(1, json!("add a login page")),
                assistant(2, json!([{ "type": "tool_use", "name": "Edit" }])),
                user(3, json!([{ "type": "tool_result", "content": "ok" }])),
                user(4, json!("<command-name>/clear</command-name>")),
                user(5, json!("<local-command-stdout>done</local-command-stdout>")),
                user(
                    6,
                    json!("Caveat: The messages below were generated by the user while running local commands."),
                ),
                user(7, json!("[Request interrupted by user]")),
                line("user", 8, json!("injected context"), json!({ "isMeta": true })),
                line("user", 9, json!("subagent task"), json!({ "isSidechain": true })),
                line(
                    "user",
                    10,
                    json!("summary of earlier"),
                    json!({ "isCompactSummary": true }),
                ),
                user(
                    11,
                    json!([
                        { "type": "text", "text": "<system-reminder>be careful</system-reminder>" },
                        { "type": "text", "text": "now add a logout button" },
                    ]),
                ),
            ]
            .join("\n");
            let activity = parse_recent_activity(content.as_bytes(), 5);
            assert_eq!(
                texts(&activity),
                ["add a login page", "now add a logout button"]
            );
            assert_eq!(activity.prompts[1].timestamp, Some(at(11)));
        }

        #[test]
        fn strips_a_reminder_embedded_in_a_typed_prompt() {
            let content = user(
                1,
                json!("fix the bug<system-reminder>hidden</system-reminder>"),
            );
            let activity = parse_recent_activity(content.as_bytes(), 5);
            assert_eq!(texts(&activity), ["fix the bug"]);
        }

        #[test]
        fn limits_to_the_newest_prompts() {
            let content = [
                user(1, json!("one")),
                user(2, json!("two")),
                user(3, json!("three")),
            ]
            .join("\n");
            let activity = parse_recent_activity(content.as_bytes(), 2);
            assert_eq!(texts(&activity), ["two", "three"]);
        }

        #[test]
        fn takes_the_agents_last_text_reply_skipping_tool_only_turns_and_subagents() {
            let content = [
                user(1, json!("ship it")),
                assistant(2, json!([{ "type": "text", "text": "Opened the PR." }])),
                assistant(3, json!([{ "type": "tool_use", "name": "Bash" }])),
                line(
                    "assistant",
                    4,
                    json!([{ "type": "text", "text": "subagent chatter" }]),
                    json!({ "isSidechain": true }),
                ),
            ]
            .join("\n");
            let activity = parse_recent_activity(content.as_bytes(), 5);
            assert_eq!(
                activity.last_reply,
                Some(ActivityTurn {
                    text: "Opened the PR.".into(),
                    timestamp: Some(at(2)),
                })
            );
            // Activity includes the turns the reply skipped.
            assert_eq!(activity.last_activity_at, Some(at(4)));
        }

        #[test]
        fn drops_a_line_mixing_a_tool_result_with_text_and_other_injected_prefixes() {
            let content = [
                user(
                    1,
                    json!([
                        { "type": "tool_result", "content": "ok" },
                        { "type": "text", "text": "looks like a prompt" },
                    ]),
                ),
                user(2, json!("<ide_opened_file>src/a.ts</ide_opened_file>")),
                user(
                    3,
                    json!("<user-prompt-submit-hook>ran</user-prompt-submit-hook>"),
                ),
                user(4, json!("Caveat: this one the user typed")),
            ]
            .join("\n");
            let activity = parse_recent_activity(content.as_bytes(), 5);
            assert_eq!(texts(&activity), ["Caveat: this one the user typed"]);
        }

        #[test]
        fn reads_a_reply_given_as_a_plain_string() {
            let activity = parse_recent_activity(assistant(1, json!("All done.")).as_bytes(), 5);
            assert_eq!(
                activity.last_reply.map(|r| r.text).as_deref(),
                Some("All done.")
            );
        }

        #[test]
        fn reports_nothing_for_a_session_with_no_typed_prompts() {
            let content = user(1, json!([{ "type": "tool_result" }]));
            let activity = parse_recent_activity(content.as_bytes(), 5);
            assert!(activity.prompts.is_empty());
            assert_eq!(activity.last_reply, None);
        }

        #[test]
        fn an_empty_timestamp_is_not_activity() {
            let content = [
                user(1, json!("first")),
                line("user", 2, json!("second"), json!({ "timestamp": "" })),
            ]
            .join("\n");
            let activity = parse_recent_activity(content.as_bytes(), 5);
            assert_eq!(activity.last_activity_at, Some(at(1)));
            // The turn keeps the timestamp it had.
            assert_eq!(activity.prompts[1].timestamp.as_deref(), Some(""));
        }

        #[test]
        fn a_flag_is_read_by_its_truthiness() {
            let content = [
                line("user", 1, json!("a"), json!({ "isMeta": 0 })),
                line("user", 2, json!("b"), json!({ "isMeta": "" })),
                line("user", 3, json!("c"), json!({ "isMeta": null })),
                line("user", 4, json!("d"), json!({ "isMeta": "yes" })),
                line("user", 5, json!("e"), json!({ "isSidechain": 1 })),
                line("user", 6, json!("f"), json!({ "isCompactSummary": [] })),
            ]
            .join("\n");
            let activity = parse_recent_activity(content.as_bytes(), 9);
            assert_eq!(texts(&activity), ["a", "b", "c"]);
        }

        #[test]
        fn an_unclosed_reminder_marks_the_line_as_injected() {
            let content = user(1, json!("<system-reminder>cut off"));
            assert!(
                parse_recent_activity(content.as_bytes(), 5)
                    .prompts
                    .is_empty()
            );
        }
    }

    fn reply(model: &str, tokens: u64, sidechain: bool) -> Value {
        json!({
            "type": "assistant", "isSidechain": sidechain,
            "message": { "model": model, "content": [], "usage": {
                "input_tokens": tokens, "cache_creation_input_tokens": 20,
                "cache_read_input_tokens": 300, "output_tokens": 9_000,
            } },
        })
    }

    fn context_use(values: &[Value]) -> Option<(String, Option<u64>)> {
        parse_context_use(lines(values).as_bytes()).map(|c| (c.model, c.tokens))
    }

    #[test]
    fn context_use_is_the_main_threads_last_reply() {
        assert_eq!(context_use(&[json!({ "type": "user" })]), None);
        assert_eq!(
            context_use(&[
                reply("old", 1, false),
                reply("claude-opus-5-5", 4, false),
                reply("claude-haiku-4-5", 7, true),
                reply("<synthetic>", 0, false),
                json!({ "type": "user", "message": { "role": "user", "content": "hi" } }),
            ]),
            Some(("claude-opus-5-5".into(), Some(324)))
        );
    }

    #[test]
    fn context_use_is_unknown_between_a_compaction_and_the_next_reply() {
        let boundary = json!({ "type": "system", "subtype": "compact_boundary" });
        assert_eq!(
            context_use(&[reply("m", 4, false), boundary.clone()]),
            Some(("m".into(), None))
        );
        assert_eq!(
            context_use(&[reply("m", 4, false), boundary, reply("m", 1, false)]),
            Some(("m".into(), Some(321)))
        );
    }

    #[test]
    fn context_use_drops_a_count_no_model_could_hold() {
        assert_eq!(
            context_use(&[reply("m", u64::MAX, false)]),
            Some(("m".into(), None))
        );
    }
}
