//! Reads `claude -p --output-format stream-json --verbose`, one JSON object
//! per line, into the events a run streams to the UI.
//!
//! The format is Claude Code's, not ours, and it grows fields with every
//! release, so this reads only what it needs and skips what it doesn't know:
//! an unknown line type or a malformed line is dropped rather than failing the
//! run. The lines it relies on:
//!
//! - `system`/`init`: the session starting (model, plugins loaded).
//! - `system`/`api_retry`: the API failing and being retried.
//! - `system`/`task_started`, `task_notification`, `task_updated`: a
//!   delegation's lifecycle, which is the only place a backgrounded one ends.
//! - `assistant`: a model message, with `text` and `tool_use` blocks and its
//!   token usage. A message from inside a delegation carries the delegating
//!   `tool_use` id as `parent_tool_use_id`.
//! - `user`: tool results going back to the model, which is where a
//!   foreground delegation's end shows up.
//! - `result`: the run's end, with answer, `structured_output` (with
//!   `--json-schema`), cost, duration, session id, `is_error` and `subtype`.
//!
//! Everything that reaches an event is model- or tool-composed text that is
//! kept and displayed, so it is redacted for credential shapes and capped here.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::events::{AgentRunEvent, SubagentPhase};
use crate::pricing::estimate_cost_usd;
use crate::text::{
    Json, MAX_FILE_READS, MAX_PATH_CHARS, MAX_SUMMARY_CHARS, MAX_TEXT_CHARS, as_number, as_object,
    as_str, clip, first_string, one_line, shown_path,
};
use yarvis_llm::error::redact_secrets;

/// One Read call, as the run made it.
#[derive(Debug, Clone, PartialEq)]
pub struct FileRead {
    /// The path as given.
    pub path: String,
    /// The 1-based line it started at; `None` when the key was absent, for the
    /// tool's default.
    pub offset: Option<f64>,
    /// How many lines it asked for; `None` when the key was absent.
    pub limit: Option<f64>,
    /// It gave an offset or limit in a shape that isn't a number, so what it
    /// showed can't be told and it counts for nothing.
    pub malformed: bool,
    /// The tool answered with an error.
    pub failed: bool,
    /// Which delegation made it; `None` for the main agent.
    pub subagent_id: Option<String>,
}

/// A search the run made, to be asked again of files that change later.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(
    tag = "tool",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum FileSearch {
    Grep {
        pattern: String,
        path: Option<String>,
        ignore_case: bool,
        multiline: bool,
    },
    Glob {
        pattern: String,
        path: Option<String>,
    },
    /// The run looked at something this record can't say.
    Unknown,
}

/// The other tools a read-only run can be offered. None shows it a file.
const TOOLS_WITHOUT_FILES: [&str; 5] = [
    "TodoWrite",
    "TaskCreate",
    "TaskGet",
    "TaskList",
    "TaskUpdate",
];

/// The tools Claude Code delegates through; it has used both names.
pub const DELEGATION_TOOLS: [&str; 2] = ["Agent", "Task"];

/// How `--json-schema` hands back its answer; the `result` line carries it too.
const STRUCTURED_OUTPUT_TOOL: &str = "StructuredOutput";

/// Task statuses that mean a delegation is over.
const TASK_ENDED: [&str; 6] = [
    "completed",
    "failed",
    "killed",
    "cancelled",
    "stopped",
    "error",
];

/// The `result` line, before the runner validates its output.
#[derive(Debug, Clone, PartialEq)]
pub struct ClaudeStreamResult {
    pub is_error: bool,
    /// "success", or why it stopped ("error_max_turns", …).
    pub subtype: Option<String>,
    pub text: String,
    /// `Value::Null` when there was none.
    pub structured_output: Value,
    pub cost_usd: Option<f64>,
    pub duration_ms: Option<i64>,
    pub session_id: Option<String>,
}

#[derive(Debug, Default)]
pub struct ParsedLine {
    pub events: Vec<AgentRunEvent>,
    pub result: Option<ClaudeStreamResult>,
}

impl ParsedLine {
    fn events(events: Vec<AgentRunEvent>) -> Self {
        Self {
            events,
            result: None,
        }
    }
}

/// What turns one process's output lines into a run's events and answer.
pub trait ProcessParser: Send {
    fn parse_line(&mut self, line: &str) -> ParsedLine;
    /// The run's Read calls so far, in the order it made them.
    fn file_reads(&self) -> Vec<FileRead>;
    /// What else the run looked at.
    fn searches(&self) -> BTreeSet<FileSearch> {
        BTreeSet::from([FileSearch::Unknown])
    }
    /// Each delegation's subagent type, by delegation id.
    fn subagents(&self) -> HashMap<String, String>;
    /// What the run has spent so far.
    fn estimated_cost_usd(&self) -> f64;
    /// Ends every delegation still open when the run stops.
    fn close_open_delegations(&mut self) -> Vec<AgentRunEvent>;
}

/// A short, human description of what a tool call does: the path it reads,
/// the command it runs. Paths inside the run's directory are shown relative.
pub fn summarize_tool_input(name: &str, input: &Value, cwd: &Path) -> String {
    let Some(input) = input.as_object() else {
        return String::new();
    };
    let path = |key: &str| as_str(input.get(key)).map(|raw| shown_path(raw, cwd));
    let summary = match name {
        "Bash" => as_str(input.get("command")).map(str::to_string),
        "Read" | "Write" | "Edit" | "MultiEdit" | "NotebookEdit" => {
            path("file_path").or_else(|| path("notebook_path"))
        }
        "Grep" | "Glob" => {
            let pattern = as_str(input.get("pattern"));
            match (pattern, path("path")) {
                (Some(p), Some(w)) if !p.is_empty() && !w.is_empty() => Some(format!("{p} in {w}")),
                (p, _) => p.map(str::to_string),
            }
        }
        "WebFetch" => as_str(input.get("url")).map(str::to_string),
        "WebSearch" => as_str(input.get("query")).map(str::to_string),
        "Skill" => as_str(input.get("skill"))
            .or_else(|| as_str(input.get("command")))
            .map(str::to_string),
        _ => None,
    };
    // An unknown tool (an MCP tool, one added in a later release): its first
    // string argument is usually the one that says what it is doing.
    let summary = summary.unwrap_or_else(|| first_string(input));
    one_line(&summary, MAX_SUMMARY_CHARS)
}

struct OpenDelegation {
    name: String,
    description: String,
    /// A backgrounded delegation's tool result only says it started.
    background: bool,
}

/// Holds what spans lines (which delegations are open, what has been spent)
/// and turns each line into events.
pub struct StreamJsonParser {
    cwd: PathBuf,
    open_delegations: Vec<(String, OpenDelegation)>,
    /// Task ids, which the lifecycle lines use, to the delegating `tool_use` id.
    task_tool_use: HashMap<String, String>,
    /// Estimated cost per API message. Each content block repeats its message's usage.
    message_costs: HashMap<String, f64>,
    /// Every Read call, by `tool_use` id, in order. Kept apart from the
    /// events, since a run's event history is capped and what it read must be
    /// whole to say which files it never opened.
    reads: Vec<(String, FileRead)>,
    read_ids: HashSet<String>,
    searches: BTreeSet<FileSearch>,
    /// Every delegation's subagent type, by its `tool_use` id, kept after it ends.
    delegation_names: HashMap<String, String>,
}

impl StreamJsonParser {
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        Self {
            cwd: cwd.into(),
            open_delegations: Vec::new(),
            task_tool_use: HashMap::new(),
            message_costs: HashMap::new(),
            reads: Vec::new(),
            read_ids: HashSet::new(),
            searches: BTreeSet::new(),
            delegation_names: HashMap::new(),
        }
    }

    fn stop_delegation(&mut self, id: &str, failed: bool) -> Option<AgentRunEvent> {
        let at = self.open_delegations.iter().position(|(k, _)| k == id)?;
        let (id, delegation) = self.open_delegations.remove(at);
        Some(AgentRunEvent::Subagent {
            phase: SubagentPhase::Stop,
            id,
            name: delegation.name,
            description: delegation.description,
            failed: Some(failed),
        })
    }

    fn parse_system(&mut self, message: &Json) -> Vec<AgentRunEvent> {
        match as_str(message.get("subtype")) {
            Some("init") => {
                let model = as_str(message.get("model"));
                let plugins: Vec<&str> = message
                    .get("plugins")
                    .and_then(Value::as_array)
                    .map(|list| {
                        list.iter()
                            .filter_map(|p| as_str(p.get("name")).or_else(|| p.as_str()))
                            .collect()
                    })
                    .unwrap_or_default();
                let mut parts = vec!["Claude Code started".to_string()];
                if let Some(model) = model {
                    parts.push(format!("with {model}"));
                }
                if !plugins.is_empty() {
                    parts.push(format!("(plugins: {})", plugins.join(", ")));
                }
                vec![AgentRunEvent::status(one_line(
                    &parts.join(" "),
                    MAX_SUMMARY_CHARS,
                ))]
            }
            Some("api_retry") => {
                let attempt = as_number(message.get("attempt"));
                let max = as_number(message.get("max_retries"));
                let progress = match (attempt, max) {
                    (Some(a), Some(m)) => format!(" (attempt {} of {})", number(a), number(m)),
                    _ => String::new(),
                };
                vec![AgentRunEvent::status(format!(
                    "The API request failed; retrying{progress}"
                ))]
            }
            Some("task_started") => {
                if let (Some(task), Some(tool)) = (
                    as_str(message.get("task_id")),
                    as_str(message.get("tool_use_id")),
                ) {
                    self.task_tool_use.insert(task.into(), tool.into());
                }
                vec![]
            }
            Some("task_notification") => {
                let tool_use = as_str(message.get("tool_use_id"))
                    .map(str::to_string)
                    .or_else(|| {
                        let task = as_str(message.get("task_id")).unwrap_or_default();
                        self.task_tool_use.get(task).cloned()
                    });
                let status = as_str(message.get("status")).filter(|s| TASK_ENDED.contains(s));
                match (tool_use, status) {
                    (Some(id), Some(status)) => self
                        .stop_delegation(&id, status != "completed")
                        .into_iter()
                        .collect(),
                    _ => vec![],
                }
            }
            Some("task_updated") => {
                let task = as_str(message.get("task_id")).unwrap_or_default();
                let tool_use = self.task_tool_use.get(task).cloned();
                let status = as_str(as_object(message.get("patch")).and_then(|p| p.get("status")))
                    .filter(|s| TASK_ENDED.contains(s));
                match (tool_use, status) {
                    (Some(id), Some(status)) => self
                        .stop_delegation(&id, status != "completed")
                        .into_iter()
                        .collect(),
                    _ => vec![],
                }
            }
            _ => vec![],
        }
    }

    fn parse_assistant(&mut self, message: &Json) -> Vec<AgentRunEvent> {
        let subagent_id = as_str(message.get("parent_tool_use_id")).map(str::to_string);
        let Some(body) = as_object(message.get("message")) else {
            return vec![];
        };
        if let (Some(id), Some(usage)) = (as_str(body.get("id")), body.get("usage"))
            && usage.is_object()
        {
            let cost = estimate_cost_usd(as_str(body.get("model")), usage);
            self.message_costs.insert(id.to_string(), cost);
        }
        let Some(content) = body.get("content").and_then(Value::as_array) else {
            return vec![];
        };
        let mut events = Vec::new();
        for block in content.iter().filter_map(Value::as_object) {
            match as_str(block.get("type")) {
                Some("text") => {
                    let text = as_str(block.get("text")).unwrap_or_default().trim();
                    if !text.is_empty() {
                        events.push(AgentRunEvent::Text {
                            text: clip(&redact_secrets(text), MAX_TEXT_CHARS),
                            subagent_id: subagent_id.clone(),
                        });
                    }
                }
                Some("tool_use") => {
                    let (Some(id), Some(name)) =
                        (as_str(block.get("id")), as_str(block.get("name")))
                    else {
                        continue;
                    };
                    if name == STRUCTURED_OUTPUT_TOOL {
                        continue;
                    }
                    let input = block.get("input").cloned().unwrap_or(Value::Null);
                    if DELEGATION_TOOLS.contains(&name) {
                        let name = one_line(
                            as_str(input.get("subagent_type")).unwrap_or("general-purpose"),
                            MAX_SUMMARY_CHARS,
                        );
                        let description = one_line(
                            as_str(input.get("description")).unwrap_or_default(),
                            MAX_SUMMARY_CHARS,
                        );
                        self.open_delegations.retain(|(k, _)| k != id);
                        self.open_delegations.push((
                            id.to_string(),
                            OpenDelegation {
                                name: name.clone(),
                                description: description.clone(),
                                background: input.get("run_in_background")
                                    == Some(&Value::Bool(true)),
                            },
                        ));
                        self.delegation_names.insert(id.to_string(), name.clone());
                        events.push(AgentRunEvent::Subagent {
                            phase: SubagentPhase::Start,
                            id: id.to_string(),
                            name,
                            description,
                            failed: None,
                        });
                    } else {
                        if name == "Read" {
                            if !self.record_read(id, &input, subagent_id.clone()) {
                                self.searches.insert(FileSearch::Unknown);
                            }
                        } else if !TOOLS_WITHOUT_FILES.contains(&name) {
                            self.record_search(name, &input);
                        }
                        events.push(AgentRunEvent::Tool {
                            id: id.to_string(),
                            name: name.to_string(),
                            summary: summarize_tool_input(name, &input, &self.cwd),
                            subagent_id: subagent_id.clone(),
                        });
                    }
                }
                _ => {}
            }
        }
        events
    }

    /// Keeps one Read call. An `offset` or `limit` that is there but isn't a
    /// number marks the read malformed rather than falling back to the
    /// defaults, since what the tool then showed can't be known. False when it kept nothing.
    fn record_read(&mut self, id: &str, input: &Value, subagent_id: Option<String>) -> bool {
        let Some(input) = input.as_object() else {
            return false;
        };
        if self.reads.len() >= MAX_FILE_READS {
            return false;
        }
        let Some(path) = as_str(input.get("file_path")) else {
            return false;
        };
        if path.is_empty() || path.chars().count() > MAX_PATH_CHARS {
            return false;
        }
        let field = |key: &str| match input.get(key) {
            None => (None, false),
            Some(value) => {
                let number = value.as_f64();
                (number, number.is_none())
            }
        };
        let (offset, bad_offset) = field("offset");
        let (limit, bad_limit) = field("limit");
        let read = FileRead {
            path: path.to_string(),
            offset,
            limit,
            malformed: bad_offset || bad_limit,
            failed: false,
            subagent_id,
        };
        if let Some(existing) = self.reads.iter_mut().find(|(k, _)| k == id) {
            existing.1 = read;
        } else {
            self.read_ids.insert(id.to_string());
            self.reads.push((id.to_string(), read));
        }
        true
    }

    fn record_search(&mut self, name: &str, input: &Value) {
        let text = |key: &str| {
            let value = input.get(key).and_then(Value::as_str);
            value.filter(|v| v.chars().count() <= MAX_PATH_CHARS)
        };
        // Anything but a plain "no" counts, since that only finds more.
        let on = |key: &str| input.get(key).is_some_and(|v| *v != Value::Bool(false));
        let path = text("path").map(str::to_string);
        let search = match (name, text("pattern")) {
            _ if self.searches.len() >= MAX_FILE_READS => FileSearch::Unknown,
            _ if path.is_none() && on("path") => FileSearch::Unknown,
            ("Grep", Some(pattern)) => FileSearch::Grep {
                pattern: pattern.into(),
                path,
                ignore_case: on("-i"),
                multiline: on("multiline"),
            },
            ("Glob", Some(pattern)) => FileSearch::Glob {
                pattern: pattern.into(),
                path,
            },
            _ => FileSearch::Unknown,
        };
        self.searches.insert(search);
    }

    fn parse_user(&mut self, message: &Json) -> Vec<AgentRunEvent> {
        let Some(content) = as_object(message.get("message"))
            .and_then(|m| m.get("content"))
            .and_then(Value::as_array)
        else {
            return vec![];
        };
        let mut events = Vec::new();
        for block in content.iter().filter_map(Value::as_object) {
            if as_str(block.get("type")) != Some("tool_result") {
                continue;
            }
            let Some(id) = as_str(block.get("tool_use_id")) else {
                continue;
            };
            let is_error = block.get("is_error") == Some(&Value::Bool(true));
            if is_error
                && self.read_ids.contains(id)
                && let Some((_, read)) = self.reads.iter_mut().find(|(k, _)| k == id)
            {
                read.failed = true;
            }
            let foreground = self
                .open_delegations
                .iter()
                .any(|(k, d)| k == id && !d.background);
            if !foreground {
                continue;
            }
            events.extend(self.stop_delegation(id, is_error));
        }
        events
    }

    fn parse_result(message: &Json) -> ClaudeStreamResult {
        ClaudeStreamResult {
            is_error: message.get("is_error") == Some(&Value::Bool(true)),
            subtype: as_str(message.get("subtype")).map(str::to_string),
            text: clip(
                &redact_secrets(as_str(message.get("result")).unwrap_or_default()),
                MAX_TEXT_CHARS,
            ),
            structured_output: message
                .get("structured_output")
                .cloned()
                .unwrap_or(Value::Null),
            cost_usd: as_number(message.get("total_cost_usd")),
            duration_ms: as_number(message.get("duration_ms")).map(|ms| ms.round() as i64),
            session_id: as_str(message.get("session_id")).map(str::to_string),
        }
    }
}

/// A count as JavaScript prints it: no `.0` on a whole number.
fn number(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        n.to_string()
    }
}

impl ProcessParser for StreamJsonParser {
    fn parse_line(&mut self, line: &str) -> ParsedLine {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return ParsedLine::default();
        }
        let Ok(Value::Object(message)) = serde_json::from_str::<Value>(trimmed) else {
            return ParsedLine::default();
        };
        match as_str(message.get("type")) {
            Some("system") => ParsedLine::events(self.parse_system(&message)),
            Some("assistant") => ParsedLine::events(self.parse_assistant(&message)),
            Some("user") => ParsedLine::events(self.parse_user(&message)),
            Some("result") => ParsedLine {
                events: vec![],
                result: Some(Self::parse_result(&message)),
            },
            _ => ParsedLine::default(),
        }
    }

    fn file_reads(&self) -> Vec<FileRead> {
        self.reads.iter().map(|(_, r)| r.clone()).collect()
    }

    fn searches(&self) -> BTreeSet<FileSearch> {
        self.searches.clone()
    }

    fn subagents(&self) -> HashMap<String, String> {
        self.delegation_names.clone()
    }

    fn estimated_cost_usd(&self) -> f64 {
        self.message_costs.values().sum()
    }

    /// A run that ends mid-delegation (cancelled, timed out, killed) never
    /// says the subagent stopped, and a view would show it running forever.
    fn close_open_delegations(&mut self) -> Vec<AgentRunEvent> {
        let ids: Vec<String> = self
            .open_delegations
            .iter()
            .map(|(k, _)| k.clone())
            .collect();
        ids.iter()
            .filter_map(|id| self.stop_delegation(id, true))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture(name: &str) -> String {
        std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures")
                .join(name),
        )
        .unwrap()
    }

    /// The fixtures are trimmed captures of real `claude -p --output-format
    /// stream-json --verbose` runs (Claude Code 2.1.307).
    fn parse_fixture(name: &str) -> (Vec<AgentRunEvent>, Option<ClaudeStreamResult>) {
        let mut parser = StreamJsonParser::new("/work/repo");
        let mut events = Vec::new();
        let mut result = None;
        for line in fixture(name).split('\n') {
            let parsed = parser.parse_line(line);
            events.extend(parsed.events);
            if parsed.result.is_some() {
                result = parsed.result;
            }
        }
        (events, result)
    }

    fn line(value: Value) -> String {
        value.to_string()
    }

    // reading a captured run

    #[test]
    fn reports_the_session_starting_with_the_plugins_it_loaded() {
        let (events, _) = parse_fixture("subagent-structured-output.jsonl");
        assert_eq!(
            events[0],
            AgentRunEvent::status(
                "Claude Code started with claude-haiku-5-5 (plugins: yarvis-review)"
            )
        );
    }

    #[test]
    fn brackets_a_delegation_with_start_and_stop_and_nests_its_tool_calls_under_it() {
        let (events, _) = parse_fixture("subagent-structured-output.jsonl");
        let id = "toolu_01SbbaCQXc87rsRfRULmJanP";
        let delegation = |phase, failed| AgentRunEvent::Subagent {
            phase,
            id: id.into(),
            name: "general-purpose".into(),
            description: "List files in current directory".into(),
            failed,
        };
        assert!(events.contains(&delegation(SubagentPhase::Start, None)));
        assert!(events.contains(&delegation(SubagentPhase::Stop, Some(false))));
        let tools: Vec<_> = events
            .iter()
            .filter(|e| matches!(e, AgentRunEvent::Tool { subagent_id: Some(s), .. } if s == id))
            .collect();
        assert_eq!(tools.len(), 2);
        assert!(
            matches!(tools[0], AgentRunEvent::Tool { name, summary, .. } if name == "Bash" && summary == "ls")
        );
    }

    #[test]
    fn shows_the_main_agents_own_tool_calls_with_paths_relative_to_the_run() {
        let (events, _) = parse_fixture("subagent-structured-output.jsonl");
        assert!(events.contains(&AgentRunEvent::Tool {
            id: "toolu_012Xjj9yiRVi932ZvynhQZqY".into(),
            name: "Read".into(),
            summary: "a.txt".into(),
            subagent_id: None,
        }));
    }

    fn assistant(parent: Option<&str>, content: Value) -> String {
        line(json!({
            "type": "assistant",
            "parent_tool_use_id": parent,
            "message": { "id": format!("msg_{}", rand_id()), "content": content },
        }))
    }

    fn rand_id() -> u64 {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        NEXT.fetch_add(1, Ordering::Relaxed)
    }

    fn read(id: &str, input: Value) -> Value {
        json!({ "type": "tool_use", "id": id, "name": "Read", "input": input })
    }

    // Read calls, kept apart from the events

    #[test]
    fn keeps_the_main_agents_reads_with_the_path_whole() {
        let mut parser = StreamJsonParser::new("/work/repo");
        for l in fixture("subagent-structured-output.jsonl").split('\n') {
            parser.parse_line(l);
        }
        assert_eq!(
            parser.file_reads(),
            vec![FileRead {
                path: "/work/repo/a.txt".into(),
                offset: None,
                limit: None,
                malformed: false,
                failed: false,
                subagent_id: None,
            }]
        );
    }

    #[test]
    fn keeps_each_search_and_says_when_it_cant_tell_what_was_looked_at() {
        let searches = |name: &str, input: Value| {
            let mut parser = StreamJsonParser::new("/work/repo");
            parser.parse_line(&assistant(
                None,
                json!([{ "type": "tool_use", "id": "toolu_s", "name": name, "input": input }]),
            ));
            parser.searches().into_iter().collect::<Vec<_>>()
        };
        assert_eq!(
            searches("Grep", json!({ "pattern": "x", "path": "src", "-i": true })),
            [FileSearch::Grep {
                pattern: "x".into(),
                path: Some("src".into()),
                ignore_case: true,
                multiline: false,
            }]
        );
        assert_eq!(
            searches("Glob", json!({ "pattern": "*.ts" })),
            [FileSearch::Glob {
                pattern: "*.ts".into(),
                path: None,
            }]
        );
        for (name, input) in [
            ("Read", json!({ "file_path": "a.ts" })),
            ("TodoWrite", json!({ "todos": [] })),
        ] {
            assert_eq!(searches(name, input), [], "{name}");
        }
        for (name, input) in [
            ("Read", json!({})),
            ("Grep", json!({ "pattern": 1 })),
            ("Grep", json!({ "pattern": "x", "path": ["src"] })),
            ("Bash", json!({ "command": "cat a.ts" })),
        ] {
            assert_eq!(searches(name, input), [FileSearch::Unknown], "{name}");
        }
    }

    #[test]
    fn records_a_subagents_failed_read_under_its_delegation_by_parent_tool_use_id() {
        let mut parser = StreamJsonParser::new("/work/repo");
        parser.parse_line(&assistant(
            None,
            json!([{ "type": "tool_use", "id": "toolu_task", "name": "Agent",
                     "input": { "subagent_type": "yarvis-review:test-reviewer", "description": "tests" } }]),
        ));
        // A path past the summary's cap is still kept whole.
        let long = format!("/work/repo/{}x.ts", "d/".repeat(200));
        parser.parse_line(&assistant(
            Some("toolu_task"),
            json!([read(
                "toolu_r",
                json!({ "file_path": long, "offset": 5, "limit": 9 })
            )]),
        ));
        parser.parse_line(&line(json!({
            "type": "user",
            "parent_tool_use_id": "toolu_task",
            "message": { "content": [{ "type": "tool_result", "tool_use_id": "toolu_r", "is_error": true }] },
        })));
        assert_eq!(
            parser.file_reads(),
            vec![FileRead {
                path: long,
                offset: Some(5.0),
                limit: Some(9.0),
                malformed: false,
                failed: true,
                subagent_id: Some("toolu_task".into()),
            }]
        );
        assert_eq!(
            parser.subagents().get("toolu_task").map(String::as_str),
            Some("yarvis-review:test-reviewer")
        );
    }

    #[test]
    fn marks_an_offset_or_limit_that_is_there_but_isnt_a_number_as_malformed() {
        let mut parser = StreamJsonParser::new("/work/repo");
        parser.parse_line(&assistant(
            None,
            json!([
                read(
                    "a",
                    json!({ "file_path": "/x.diff", "offset": "1", "limit": 800 })
                ),
                read("b", json!({ "file_path": "/x.diff", "limit": null })),
                read("c", json!({ "file_path": "/x.diff" })),
            ]),
        ));
        // Only a key that is absent gets the tool's default.
        let seen: Vec<_> = parser
            .file_reads()
            .iter()
            .map(|r| (r.malformed, r.limit))
            .collect();
        assert_eq!(seen, [(true, Some(800.0)), (true, None), (false, None)]);
    }

    #[test]
    fn keeps_the_delegation_tool_and_the_structured_output_tool_out_of_the_tool_list() {
        let (events, _) = parse_fixture("subagent-structured-output.jsonl");
        let names: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                AgentRunEvent::Tool { name, .. } => Some(name.as_str()),
                _ => None,
            })
            .collect();
        assert!(!names.contains(&"Agent"));
        assert!(!names.contains(&"StructuredOutput"));
    }

    #[test]
    fn passes_the_main_agents_text_through() {
        let (events, _) = parse_fixture("subagent-structured-output.jsonl");
        let texts: Vec<_> = events
            .iter()
            .filter(|e| matches!(e, AgentRunEvent::Text { .. }))
            .collect();
        assert_eq!(texts.len(), 1);
        assert!(
            matches!(texts[0], AgentRunEvent::Text { text, subagent_id: None } if text.starts_with("There are 2 files"))
        );
    }

    #[test]
    fn reads_the_structured_output_cost_and_session_from_the_result_line() {
        let (_, result) = parse_fixture("subagent-structured-output.jsonl");
        assert_eq!(
            result.unwrap(),
            ClaudeStreamResult {
                is_error: false,
                subtype: Some("success".into()),
                text: r#"{"count":2}"#.into(),
                structured_output: json!({ "count": 2 }),
                cost_usd: Some(0.012149559999999998),
                duration_ms: Some(14832),
                session_id: Some("e4aa03c0-b411-4d9f-9a54-fd1d3f9870af".into()),
            }
        );
    }

    // reading a run that failed at the API

    #[test]
    fn reports_the_retries() {
        let (events, _) = parse_fixture("api-error.jsonl");
        assert!(events.contains(&AgentRunEvent::status(
            "The API request failed; retrying (attempt 1 of 10)"
        )));
    }

    #[test]
    fn marks_the_result_as_an_error_with_the_reason_as_its_text() {
        let (_, result) = parse_fixture("api-error.jsonl");
        let result = result.unwrap();
        assert!(result.is_error);
        assert!(result.text.starts_with("API Error:"));
        assert_eq!(result.structured_output, Value::Null);
    }

    // lines it doesn't understand

    #[test]
    fn skips_malformed_and_unknown_lines_rather_than_failing() {
        let mut parser = StreamJsonParser::new("/work/repo");
        assert!(parser.parse_line("not json").events.is_empty());
        assert!(
            parser
                .parse_line(r#"{"type":"brand_new_thing"}"#)
                .events
                .is_empty()
        );
        assert!(parser.parse_line("[1,2]").events.is_empty());
        assert!(parser.parse_line("").events.is_empty());
    }

    #[test]
    fn redacts_credential_shapes_from_text_before_it_becomes_an_event() {
        let mut parser = StreamJsonParser::new("/work/repo");
        let l = line(json!({
            "type": "assistant", "parent_tool_use_id": null,
            "message": { "content": [{ "type": "text", "text": "the key is sk-ant-abcdefghijklmnopqrstuvwx" }] },
        }));
        let events = parser.parse_line(&l).events;
        assert!(matches!(events[0], AgentRunEvent::Text { .. }));
        assert!(
            !serde_json::to_string(&events[0])
                .unwrap()
                .contains("abcdefghijklmnop")
        );
    }

    // summarising a tool call

    #[test]
    fn shows_the_command_a_shell_call_runs_on_one_line_and_capped() {
        let r = Path::new("/r");
        assert_eq!(
            summarize_tool_input("Bash", &json!({ "command": "bun test\n  --watch" }), r),
            "bun test --watch"
        );
        assert_eq!(
            summarize_tool_input("Bash", &json!({ "command": "x".repeat(500) }), r)
                .chars()
                .count(),
            160
        );
    }

    #[test]
    fn keeps_a_path_outside_the_runs_directory_absolute() {
        assert_eq!(
            summarize_tool_input(
                "Read",
                &json!({ "file_path": "/etc/hosts" }),
                Path::new("/work/repo")
            ),
            "/etc/hosts"
        );
    }

    #[test]
    fn names_the_pattern_and_where_a_search_looks() {
        assert_eq!(
            summarize_tool_input(
                "Grep",
                &json!({ "pattern": "TODO", "path": "/work/repo/src" }),
                Path::new("/work/repo")
            ),
            "TODO in src"
        );
    }

    #[test]
    fn falls_back_to_the_first_string_argument_of_a_tool_it_doesnt_know() {
        assert_eq!(
            summarize_tool_input(
                "mcp__x__lookup",
                &json!({ "limit": 3, "query": "flaky tests" }),
                Path::new("/r")
            ),
            "flaky tests"
        );
    }

    #[test]
    fn redacts_a_credential_a_command_carries() {
        let summary = summarize_tool_input(
            "Bash",
            &json!({ "command": "curl -H 'Authorization: Bearer abcdefghijklmnopqrstuvwxyz' x" }),
            Path::new("/r"),
        );
        assert!(!summary.contains("abcdefghijklmnop"));
    }

    fn delegate(id: &str, background: bool) -> String {
        line(json!({
            "type": "assistant", "parent_tool_use_id": null,
            "message": { "id": format!("msg_{id}"), "content": [{
                "type": "tool_use", "id": id, "name": "Agent",
                "input": { "subagent_type": "reviewer", "description": "look", "run_in_background": background },
            }] },
        }))
    }

    fn tool_result(id: &str, is_error: bool) -> String {
        line(json!({
            "type": "user", "parent_tool_use_id": null,
            "message": { "content": [{ "type": "tool_result", "tool_use_id": id, "is_error": is_error, "content": "x" }] },
        }))
    }

    // delegations

    #[test]
    fn marks_a_delegation_that_ended_in_an_error_as_failed() {
        let mut parser = StreamJsonParser::new("/r");
        parser.parse_line(&delegate("t1", false));
        assert_eq!(
            parser.parse_line(&tool_result("t1", true)).events,
            vec![AgentRunEvent::Subagent {
                phase: SubagentPhase::Stop,
                id: "t1".into(),
                name: "reviewer".into(),
                description: "look".into(),
                failed: Some(true),
            }]
        );
    }

    #[test]
    fn waits_for_a_backgrounded_delegations_task_to_end_not_its_launch_result() {
        let mut parser = StreamJsonParser::new("/r");
        parser.parse_line(&delegate("t2", true));
        parser.parse_line(&line(
            json!({ "type": "system", "subtype": "task_started", "task_id": "task-2", "tool_use_id": "t2" }),
        ));
        assert!(
            parser
                .parse_line(&tool_result("t2", false))
                .events
                .is_empty()
        );
        let ended = parser.parse_line(&line(json!({
            "type": "system", "subtype": "task_updated", "task_id": "task-2", "patch": { "status": "completed" },
        })));
        assert!(matches!(
            &ended.events[..],
            [AgentRunEvent::Subagent { phase: SubagentPhase::Stop, id, failed: Some(false), .. }] if id == "t2"
        ));
    }

    #[test]
    fn closes_delegations_still_open_when_the_run_stops_as_failed() {
        let mut parser = StreamJsonParser::new("/r");
        parser.parse_line(&delegate("t3", false));
        assert!(matches!(
            &parser.close_open_delegations()[..],
            [AgentRunEvent::Subagent { phase: SubagentPhase::Stop, id, failed: Some(true), .. }] if id == "t3"
        ));
        assert!(parser.close_open_delegations().is_empty());
    }

    // estimating what a run has spent

    #[test]
    fn counts_each_api_message_once_however_many_lines_repeat_its_usage() {
        let mut parser = StreamJsonParser::new("/r");
        let message = |block: Value| {
            line(json!({
                "type": "assistant", "parent_tool_use_id": null,
                "message": { "id": "msg_1", "model": "claude-opus-5-5",
                             "usage": { "input_tokens": 1_000_000, "output_tokens": 0 }, "content": [block] },
            }))
        };
        parser.parse_line(&message(json!({ "type": "text", "text": "a" })));
        parser.parse_line(&message(json!({ "type": "text", "text": "b" })));
        assert!((parser.estimated_cost_usd() - 4.0).abs() < 1e-6);
    }

    #[test]
    fn prices_a_model_it_doesnt_know_at_the_dearest_rates_rather_than_at_nothing() {
        let mut parser = StreamJsonParser::new("/r");
        parser.parse_line(&line(json!({
            "type": "assistant", "parent_tool_use_id": null,
            "message": { "id": "msg_2", "model": "claude-future-9",
                         "usage": { "output_tokens": 1_000_000 }, "content": [] },
        })));
        assert!((parser.estimated_cost_usd() - 50.0).abs() < 1e-6);
    }
}
