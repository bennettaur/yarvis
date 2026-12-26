//! Runs a part of a fan-out run on Pi (`@earendil-works/pi-coding-agent`)
//! instead of Claude Code. What Yarvis relies
//! on is Pi's own CLI, which is the contract a customized build has to keep:
//!
//! - `--mode json`: one JSONL event per line, ending with `agent_settled`.
//! - `--tools read,grep,find,ls` as the only tools offered. Pi has no
//!   permission rules, so nothing else limits what those tools may read. The
//!   `sandbox-exec` profile does: in the home folder, the temp folder and the
//!   shared folders it reads only the checkout, the context folder and Pi's
//!   own package, never a CLI's logins; it writes only in its own folder; and
//!   it runs only Node (or a compiled Pi), ripgrep and fd. System folders such
//!   as `/usr` stay readable, since Node needs them.
//! - No config but the run's: `PI_CODING_AGENT_DIR` points at an empty folder
//!   of its own (the user's `~/.pi/agent` holds extensions, which are code,
//!   and `auth.json`, which holds logins), and `--no-extensions`, `--no-mcp`,
//!   `--no-skills`, `--no-prompt-templates`, `--no-themes`,
//!   `--no-context-files` (no `AGENTS.md` or `CLAUDE.md`) and `--no-approve`
//!   (no project `.pi` folder) load nothing else. It starts in a folder of
//!   its own rather than the checkout too, since Pi reads project config from
//!   its working directory.
//! - `--no-session`, so no transcript is written, and `--offline`, so it
//!   downloads neither a model catalog nor the ripgrep or fd it can't find.
//! - `--system-prompt <file>` replaces Pi's prompt with the plugin agent's.
//! - `--model provider/id[:thinking]`, the thinking level carrying the effort.
//!
//! Provider keys come only from the harness's secret environment. A part
//! that uses a tool it wasn't given fails, whatever it answered.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde_json::Value;

use crate::events::AgentRunEvent;
use crate::sandboxed_cli::{checkout_instructions, json_answer, realpath_or};
use crate::stream_json::{ClaudeStreamResult, FileRead, ParsedLine, ProcessParser};
use crate::text::{
    Json, MAX_FILE_READS, MAX_PATH_CHARS, MAX_SUMMARY_CHARS, as_number, as_object, as_str,
    first_string, one_line, redacted_text, shown_path,
};

/// What a Claude Code tool list grants, in Pi's tool names.
fn pi_names(tool: &str) -> Option<&'static [&'static str]> {
    match tool {
        "Read" => Some(&["read"]),
        "Grep" => Some(&["grep"]),
        "Glob" => Some(&["find", "ls"]),
        _ => None,
    }
}

/// The program Pi's own tool runs, by tool.
fn tool_program(tool: &str) -> Option<&'static str> {
    match tool {
        "grep" => Some("rg"),
        "find" => Some("fd"),
        _ => None,
    }
}

/// Pi's tools for `allowed_tools`, less any whose program isn't installed
/// (`available` says which are), since `--offline` keeps Pi from downloading
/// it. Anything else is refused, so a caller can't believe it granted a tool
/// this backend never offers.
pub fn pi_tools(
    allowed_tools: &[String],
    available: impl Fn(&str) -> bool,
) -> Result<Vec<String>, String> {
    let mut tools: Vec<String> = Vec::new();
    for tool in allowed_tools {
        let names = pi_names(tool).ok_or_else(|| format!("a Pi run can't be given {tool}"))?;
        for name in names {
            if !tools.iter().any(|t| t == name) {
                tools.push(name.to_string());
            }
        }
    }
    tools.retain(|tool| tool_program(tool).is_none_or(&available));
    Ok(tools)
}

/// The process's folders, all inside one private temp folder that goes when
/// it ends.
#[derive(Debug)]
pub struct PiDirs {
    pub root: PathBuf,
    /// Its `HOME`.
    pub home: PathBuf,
    /// Its working directory, which stays empty.
    pub project: PathBuf,
    /// `PI_CODING_AGENT_DIR`.
    pub agent: PathBuf,
    pub tmp: PathBuf,
    /// The system prompt, passed by path rather than on the command line.
    pub system_prompt: PathBuf,
}

pub fn make_pi_dirs(base: Option<&Path>) -> std::io::Result<PiDirs> {
    let base = base.map_or_else(std::env::temp_dir, Path::to_path_buf);
    let root = crate::opencode::private_dir(&base, "yarvis-pi-")?;
    let dirs = PiDirs {
        home: root.join("home"),
        project: root.join("project"),
        agent: root.join("agent"),
        tmp: root.join("tmp"),
        system_prompt: root.join("system-prompt.md"),
        root,
    };
    for dir in [&dirs.home, &dirs.project, &dirs.agent, &dirs.tmp] {
        if let Err(e) = std::fs::create_dir_all(dir) {
            remove_pi_dirs(&dirs);
            return Err(e);
        }
    }
    Ok(dirs)
}

pub fn remove_pi_dirs(dirs: &PiDirs) {
    let _ = std::fs::remove_dir_all(&dirs.root);
}

/// Added to the agent's prompt: where the checkout is and how to answer.
/// `tools` are the ones the run was given, so the prompt names no tool a
/// missing program left out.
pub fn pi_instructions(checkout: &str, answer_schema: &str, tools: &[String]) -> String {
    let names = match tools {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    };
    checkout_instructions(checkout, answer_schema, &names)
}

/// How to start Pi. An npm install's `pi` is a link to a Node script, which
/// is run with the `node` installed beside it (npm puts global bins next to
/// Node's) so no version manager's shim runs under the sandbox. Anything
/// else, such as a compiled build, is run as it is. A shell wrapper can't run
/// that way: the profile lets it run neither its shell nor what the wrapper
/// starts.
#[derive(Debug, Clone, PartialEq)]
pub struct PiLaunch {
    /// What `sandbox-exec` runs.
    pub program: PathBuf,
    /// Before Pi's own arguments: the script, when `program` is Node.
    pub args: Vec<String>,
    /// The executables the profile allows.
    pub programs: Vec<PathBuf>,
    /// Folders the profile lets it read: Pi's package, which holds its dependencies.
    pub readable: Vec<PathBuf>,
}

pub fn pi_launch(
    program: &Path,
    on_path: impl Fn(&str) -> Option<PathBuf>,
    home: &Path,
) -> Result<PiLaunch, String> {
    let script = realpath_or(program);
    if !is_node_script(&script) {
        return Ok(PiLaunch {
            program: program.to_path_buf(),
            args: vec![],
            programs: vec![program.to_path_buf()],
            readable: vec![],
        });
    }
    let beside = program
        .parent()
        .unwrap_or_else(|| Path::new("/"))
        .join("node");
    let node = if beside.exists() {
        beside
    } else {
        on_path("node").ok_or_else(|| {
            format!(
                "Pi ({}) is a Node script, but there's no node beside it or on PATH",
                program.display()
            )
        })?
    };
    let real_node = realpath_or(&node);
    // A version manager's shim resolves to the manager itself, which can't run under the sandbox.
    if real_node.file_name().and_then(|n| n.to_str()) != Some("node") {
        return Err(format!(
            "Pi's node ({}) is {}, not Node itself; install Pi with npm so its node sits beside it",
            node.display(),
            real_node.display()
        ));
    }
    Ok(PiLaunch {
        program: real_node.clone(),
        args: vec![script.to_string_lossy().into_owned()],
        programs: vec![real_node],
        readable: vec![package_root(&script, &realpath_or(home))?],
    })
}

/// Whether `path` starts with a `#!` line that runs Node.
fn is_node_script(path: &Path) -> bool {
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    let mut head = Vec::with_capacity(128);
    if file.take(128).read_to_end(&mut head).is_err() {
        return false;
    }
    let text = String::from_utf8_lossy(&head);
    let line = text.split('\n').next().unwrap_or_default();
    line.starts_with("#!")
        && line
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .any(|word| word == "node")
}

/// The package `script` is the `pi` bin of: the nearest folder above it with
/// a `package.json` whose `bin` names it. The profile lets the run read all
/// of it, so a `package.json` that only happens to sit above the script (one
/// in the home folder, say) is refused rather than granted.
fn package_root(script: &Path, home: &Path) -> Result<PathBuf, String> {
    let refused = || {
        format!(
            "Pi's script {} isn't the pi bin of an npm package",
            script.display()
        )
    };
    for dir in script.ancestors().skip(1) {
        if dir.parent().is_none() {
            break;
        }
        let manifest = dir.join("package.json");
        if !manifest.exists() {
            continue;
        }
        // A folder holding the home folder, or the home folder itself, is never Pi's package.
        if !bin_names(&manifest, dir).iter().any(|p| p == script) || home.starts_with(dir) {
            break;
        }
        return Ok(dir.to_path_buf());
    }
    Err(refused())
}

/// The scripts a `package.json`'s `bin` names, resolved.
fn bin_names(manifest: &Path, dir: &Path) -> Vec<PathBuf> {
    let Ok(text) = std::fs::read_to_string(manifest) else {
        return vec![];
    };
    let Ok(Value::Object(json)) = serde_json::from_str::<Value>(&text) else {
        return vec![];
    };
    let paths: Vec<&str> = match json.get("bin") {
        Some(Value::String(one)) => vec![one],
        Some(Value::Object(map)) => map.values().filter_map(Value::as_str).collect(),
        _ => vec![],
    };
    paths.iter().map(|p| realpath_or(&dir.join(p))).collect()
}

/// Over the harness's environment: every folder Pi reads or writes points
/// into the process's own.
pub fn pi_env(dirs: &PiDirs) -> Vec<(String, String)> {
    let path = |p: PathBuf| p.to_string_lossy().into_owned();
    vec![
        ("HOME".into(), path(dirs.home.clone())),
        ("PI_CODING_AGENT_DIR".into(), path(dirs.agent.clone())),
        ("XDG_CONFIG_HOME".into(), path(dirs.home.join(".config"))),
        ("XDG_DATA_HOME".into(), path(dirs.home.join(".local/share"))),
        (
            "XDG_STATE_HOME".into(),
            path(dirs.home.join(".local/state")),
        ),
        ("XDG_CACHE_HOME".into(), path(dirs.home.join(".cache"))),
        ("TMPDIR".into(), path(dirs.tmp.clone())),
        ("PI_OFFLINE".into(), "1".into()),
        ("PI_SKIP_VERSION_CHECK".into(), "1".into()),
        ("PI_TELEMETRY".into(), "0".into()),
    ]
}

pub struct PiCommand<'a> {
    /// What applies the profile: `sandbox-exec`, or a test's stand-in.
    pub sandbox_exec: &'a str,
    pub launch: &'a PiLaunch,
    pub profile: &'a str,
    pub tools: &'a [String],
    pub system_prompt_file: &'a Path,
    pub model: &'a str,
    pub prompt: &'a str,
}

/// The program and argv: Pi under `sandbox-exec`. The message is the last
/// argument, after `--`; it is the task Yarvis wrote, not PR text, which
/// reaches the run only as files.
pub fn pi_command(options: &PiCommand) -> (String, Vec<String>) {
    let mut args = vec![
        "-p".to_string(),
        options.profile.to_string(),
        options.launch.program.to_string_lossy().into_owned(),
    ];
    args.extend(options.launch.args.iter().cloned());
    args.extend(
        [
            "--mode",
            "json",
            "--no-session",
            "--offline",
            "--no-approve",
            "--no-extensions",
            "--no-mcp",
            "--no-skills",
            "--no-prompt-templates",
            "--no-themes",
            "--no-context-files",
            "--tools",
        ]
        .iter()
        .map(|s| s.to_string()),
    );
    args.push(options.tools.join(","));
    args.push("--system-prompt".into());
    args.push(options.system_prompt_file.to_string_lossy().into_owned());
    args.push("--model".into());
    args.push(options.model.to_string());
    args.push("--".into());
    args.push(options.prompt.to_string());
    (options.sandbox_exec.to_string(), args)
}

/// Writes the system prompt where `--system-prompt` reads it.
pub fn write_pi_system_prompt(dirs: &PiDirs, system: &str) -> std::io::Result<()> {
    std::fs::write(&dirs.system_prompt, format!("{system}\n"))
}

/// Pi's tool names, shown under Claude Code's.
fn claude_tool_name(tool: &str) -> &str {
    match tool {
        "read" => "Read",
        "grep" => "Grep",
        "find" => "Glob",
        "ls" => "LS",
        other => other,
    }
}

struct LastMessage {
    text: String,
    stop_reason: Option<String>,
    error: Option<String>,
}

/// Reads `pi --mode json`, one JSON object per line, into the events a run
/// streams, as [`crate::stream_json::StreamJsonParser`] does for Claude
/// Code. The lines it relies on: the `session` header (its `id`),
/// `tool_execution_start` (`toolCallId`, `toolName`, `args`),
/// `tool_execution_end` (`result.details`, `isError`), `message_end` with
/// each finished message (an assistant's `content`, `stopReason`,
/// `errorMessage` and `usage.cost.total`), and `agent_settled`, after which
/// Pi does nothing more. Anything else is skipped.
///
/// The answer is the last assistant message's text, once Pi has settled: a
/// retried turn ends with a later message, and `agent_end` can come before a
/// retry.
pub struct PiEventParser {
    checkout: PathBuf,
    allowed_tools: HashSet<String>,
    reads: Vec<FileRead>,
    /// The first tool it used that it wasn't given, which fails the run.
    forbidden: Option<String>,
    cost: f64,
    session_id: Option<String>,
    /// The last finished assistant message, which once Pi settles is the answer.
    last: Option<LastMessage>,
    /// Each read's arguments, until its result says what it showed.
    pending_reads: HashMap<String, Json>,
    started_at: Instant,
}

impl PiEventParser {
    /// `checkout` is what tool summaries are shown relative to;
    /// `allowed_tools` are Pi's names for the tools the run was given.
    pub fn new(checkout: impl Into<PathBuf>, allowed_tools: HashSet<String>) -> Self {
        Self {
            checkout: checkout.into(),
            allowed_tools,
            reads: Vec::new(),
            forbidden: None,
            cost: 0.0,
            session_id: None,
            last: None,
            pending_reads: HashMap::new(),
            started_at: Instant::now(),
        }
    }

    fn message_ended(&mut self, value: Option<&Value>) -> Vec<AgentRunEvent> {
        let Some(message) = as_object(value) else {
            return vec![];
        };
        if as_str(message.get("role")) != Some("assistant") {
            return vec![];
        }
        let cost = as_object(message.get("usage"))
            .and_then(|u| as_object(u.get("cost")))
            .and_then(|c| as_number(c.get("total")));
        self.cost += cost.unwrap_or(0.0);
        let text = message
            .get("content")
            .and_then(Value::as_array)
            .map(|blocks| {
                blocks
                    .iter()
                    .filter_map(Value::as_object)
                    .filter(|b| as_str(b.get("type")) == Some("text"))
                    .map(|b| as_str(b.get("text")).unwrap_or_default().trim())
                    .filter(|t| !t.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n\n")
            })
            .unwrap_or_default();
        self.last = Some(LastMessage {
            text: text.clone(),
            stop_reason: as_str(message.get("stopReason")).map(str::to_string),
            error: as_str(message.get("errorMessage")).map(str::to_string),
        });
        if text.is_empty() {
            return vec![];
        }
        vec![AgentRunEvent::Text {
            text: redacted_text(&text),
            subagent_id: None,
        }]
    }

    fn settled(&self, aborted: bool) -> ClaudeStreamResult {
        if aborted {
            return self.result(true, "Pi stopped the run".into());
        }
        let Some(last) = &self.last else {
            return self.result(true, "Pi settled without answering".into());
        };
        if last.stop_reason.as_deref() != Some("stop") {
            let why = last.error.clone().unwrap_or_else(|| {
                format!(
                    "its last message stopped with {}",
                    last.stop_reason.as_deref().unwrap_or("no reason")
                )
            });
            return self.result(true, why);
        }
        self.result(false, last.text.clone())
    }

    fn result(&self, mut is_error: bool, mut text: String) -> ClaudeStreamResult {
        if let Some(tool) = &self.forbidden {
            is_error = true;
            text = format!("it used a tool it wasn't given ({tool}), so its answer was discarded");
        }
        ClaudeStreamResult {
            is_error,
            subtype: Some(if is_error { "error" } else { "success" }.into()),
            text: redacted_text(&text),
            structured_output: if is_error {
                Value::Null
            } else {
                json_answer(&text).unwrap_or(Value::Null)
            },
            cost_usd: Some(self.cost),
            duration_ms: Some(self.started_at.elapsed().as_millis() as i64),
            session_id: self.session_id.clone(),
        }
    }

    fn tool_started(&mut self, message: &Json) -> Vec<AgentRunEvent> {
        let (Some(id), Some(tool)) = (
            as_str(message.get("toolCallId")),
            as_str(message.get("toolName")),
        ) else {
            return vec![];
        };
        let args = as_object(message.get("args")).cloned().unwrap_or_default();
        if !self.allowed_tools.contains(tool) && self.forbidden.is_none() {
            self.forbidden = Some(tool.to_string());
        }
        let summary = self.summary(tool, &args);
        if tool == "read" {
            self.pending_reads.insert(id.to_string(), args);
        }
        vec![AgentRunEvent::Tool {
            id: id.to_string(),
            name: claude_tool_name(tool).to_string(),
            summary,
            subagent_id: None,
        }]
    }

    /// Keeps one read, with the lines it showed: those it asked for, cut
    /// short where Pi's result says it truncated them. That comes from the
    /// result's `details`, not its text, which is the file's own.
    fn tool_ended(&mut self, message: &Json) {
        let Some(id) = as_str(message.get("toolCallId")) else {
            return;
        };
        let Some(args) = self.pending_reads.remove(id) else {
            return;
        };
        if self.reads.len() >= MAX_FILE_READS {
            return;
        }
        let Some(path) = as_str(args.get("path")).filter(|p| !p.is_empty()) else {
            return;
        };
        if path.chars().count() > MAX_PATH_CHARS {
            return;
        }
        let truncation = as_object(message.get("result"))
            .and_then(|r| as_object(r.get("details")))
            .and_then(|d| as_object(d.get("truncation")));
        let truncated = truncation.is_some_and(|t| t.get("truncated") == Some(&Value::Bool(true)));
        let shown = if truncated {
            truncation.and_then(|t| as_number(t.get("outputLines")))
        } else {
            None
        };
        self.reads.push(FileRead {
            path: path.to_string(),
            offset: as_number(args.get("offset")),
            limit: shown.or_else(|| as_number(args.get("limit"))),
            malformed: truncated && shown.is_none(),
            failed: message.get("isError") == Some(&Value::Bool(true)),
            subagent_id: None,
        });
    }

    fn summary(&self, tool: &str, args: &Json) -> String {
        let place = as_str(args.get("path")).map(|raw| shown_path(raw, &self.checkout));
        let pattern = as_str(args.get("pattern"));
        let text = match tool {
            "read" | "ls" => place.unwrap_or_default(),
            "grep" | "find" => match (pattern, place) {
                (Some(p), Some(w)) if !p.is_empty() && !w.is_empty() => format!("{p} in {w}"),
                (p, _) => p.unwrap_or_default().to_string(),
            },
            // Another tool: its first string argument usually says what it is doing.
            _ => first_string(args),
        };
        one_line(&text, MAX_SUMMARY_CHARS)
    }
}

impl ProcessParser for PiEventParser {
    fn parse_line(&mut self, line: &str) -> ParsedLine {
        let Ok(Value::Object(message)) = serde_json::from_str::<Value>(line.trim()) else {
            return ParsedLine::default();
        };
        let events = match as_str(message.get("type")) {
            Some("session") => {
                self.session_id = as_str(message.get("id")).map(str::to_string);
                vec![]
            }
            Some("tool_execution_start") => self.tool_started(&message),
            Some("tool_execution_end") => {
                self.tool_ended(&message);
                vec![]
            }
            Some("message_end") => self.message_ended(message.get("message")),
            Some("agent_settled") => {
                let aborted = message.get("aborted") == Some(&Value::Bool(true));
                return ParsedLine {
                    events: vec![],
                    result: Some(self.settled(aborted)),
                };
            }
            _ => vec![],
        };
        ParsedLine {
            events,
            result: None,
        }
    }

    fn file_reads(&self) -> Vec<FileRead> {
        self.reads.clone()
    }

    /// A Pi part has no subagents.
    fn subagents(&self) -> HashMap<String, String> {
        HashMap::new()
    }

    fn estimated_cost_usd(&self) -> f64 {
        self.cost
    }

    fn close_open_delegations(&mut self) -> Vec<AgentRunEvent> {
        vec![]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude_cli::on_path;
    use crate::sandboxed_cli::{SANDBOX_EXEC, SandboxOptions, sandbox_profile};
    use crate::stream_json::FileSearch;
    use serde_json::json;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn tools() -> HashSet<String> {
        ["read", "grep", "find", "ls"]
            .iter()
            .map(|s| s.to_string())
            .collect()
    }

    struct Parsed {
        parser: PiEventParser,
        events: Vec<AgentRunEvent>,
        results: Vec<ClaudeStreamResult>,
    }

    fn parse(lines: &[String]) -> Parsed {
        let mut parser = PiEventParser::new("/checkout", tools());
        let (mut events, mut results) = (Vec::new(), Vec::new());
        for line in lines {
            let parsed = parser.parse_line(line);
            events.extend(parsed.events);
            results.extend(parsed.result);
        }
        Parsed {
            parser,
            events,
            results,
        }
    }

    fn fixture(name: &str) -> Vec<String> {
        std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures")
                .join(name),
        )
        .unwrap()
        .split('\n')
        .map(str::to_string)
        .collect()
    }

    fn assistant(text: &str, stop_reason: &str, extra: Value) -> String {
        let mut message = json!({
            "role": "assistant",
            "content": if text.is_empty() { json!([]) } else { json!([{ "type": "text", "text": text }]) },
            "stopReason": stop_reason,
            "usage": { "cost": { "total": 0.01 } },
        });
        if let (Value::Object(m), Value::Object(e)) = (&mut message, extra) {
            m.extend(e);
        }
        json!({ "type": "message_end", "message": message }).to_string()
    }

    fn settled(aborted: bool) -> String {
        json!({ "type": "agent_settled", "aborted": aborted }).to_string()
    }

    fn tool_start(id: &str, tool: &str, args: Value) -> String {
        json!({ "type": "tool_execution_start", "toolCallId": id, "toolName": tool, "args": args })
            .to_string()
    }

    fn read(path: &str, offset: Option<f64>, limit: Option<f64>, failed: bool) -> FileRead {
        FileRead {
            path: path.into(),
            offset,
            limit,
            malformed: false,
            failed,
            subagent_id: None,
        }
    }

    // reading Pi's output

    #[test]
    fn turns_a_finished_run_into_tool_and_text_events_and_an_answer_parsed_from_its_last_message() {
        // Built from the event shapes in Pi's JSON-mode docs, not captured from a real run.
        let Parsed {
            parser,
            events,
            results,
        } = parse(&fixture("pi-run.jsonl"));
        let shown: Vec<String> = events
            .iter()
            .map(|e| match e {
                AgentRunEvent::Tool { name, summary, .. } => format!("{name} {summary}"),
                _ => "text".into(),
            })
            .collect();
        assert_eq!(
            shown,
            [
                "text",
                "Read README.md",
                "Read src/big.ts",
                "Read /Users/someone/.gitconfig",
                "text"
            ]
        );
        assert_eq!(results.len(), 1);
        assert!(!results[0].is_error);
        assert_eq!(results[0].subtype.as_deref(), Some("success"));
        assert_eq!(results[0].structured_output, json!({ "lines": 4 }));
        assert_eq!(
            results[0].session_id.as_deref(),
            Some("0b9c1f6e-1d2a-4c55-9a3e-5f0c2d7e8a11")
        );
        assert!((parser.estimated_cost_usd() - 0.03).abs() < 1e-9);
        assert_eq!(
            parser.file_reads(),
            vec![
                // Untruncated: the whole file, as Claude Code's default read would be.
                read("/checkout/README.md", None, None, false),
                // Truncated: the lines Pi's details say it showed, not the file's own text.
                read("/checkout/src/big.ts", Some(10.0), Some(2000.0), false),
                read("/Users/someone/.gitconfig", None, None, true),
            ]
        );
        // It doesn't say what it searched, so its results are kept only for the same files.
        assert_eq!(parser.searches(), [FileSearch::Unknown].into());
    }

    #[test]
    fn reads_a_last_message_that_stopped_on_an_error_as_a_failed_run_with_pis_message() {
        let results = parse(&fixture("pi-error.jsonl")).results;
        assert_eq!(results.len(), 1);
        assert!(results[0].is_error);
        assert_eq!(results[0].text, "No API key found for anthropic");
    }

    #[test]
    fn answers_with_the_last_message_once_pi_settles_so_a_retried_turns_answer_wins() {
        let results = parse(&[
            assistant("", "error", json!({ "errorMessage": "529 overloaded" })),
            json!({ "type": "agent_end", "messages": [], "willRetry": true }).to_string(),
            assistant(r#"{"a": 1}"#, "stop", json!({})),
            settled(false),
        ])
        .results;
        assert_eq!(results.len(), 1);
        assert!(!results[0].is_error);
        assert_eq!(results[0].structured_output, json!({ "a": 1 }));
    }

    #[test]
    fn fails_a_run_that_used_a_tool_it_wasnt_given_whatever_it_answered() {
        let results = parse(&[
            tool_start(
                "call_1",
                "bash",
                json!({ "command": "cat ~/.ssh/id_ed25519" }),
            ),
            assistant(r#"{"a": 1}"#, "stop", json!({})),
            settled(false),
        ])
        .results;
        assert_eq!(results.len(), 1);
        assert!(results[0].is_error);
        assert_eq!(results[0].structured_output, Value::Null);
        assert!(results[0].text.contains("(bash)"));
    }

    #[test]
    fn fails_a_run_pi_aborted_or_one_that_settled_without_answering() {
        let aborted =
            &parse(&[assistant(r#"{"a": 1}"#, "stop", json!({})), settled(true)]).results[0];
        assert!(aborted.is_error);
        assert_eq!(aborted.text, "Pi stopped the run");
        let silent = &parse(&[settled(false)]).results[0];
        assert!(silent.is_error);
        assert_eq!(silent.text, "Pi settled without answering");
        let cut = &parse(&[assistant("cut off", "length", json!({})), settled(false)]).results[0];
        assert!(cut.is_error);
        assert!(cut.text.contains("length"));
    }

    #[test]
    fn counts_a_truncated_read_whose_result_doesnt_say_how_far_it_got_for_nothing() {
        let parser = parse(&[
            tool_start("call_1", "read", json!({ "path": "/checkout/a.ts" })),
            json!({
                "type": "tool_execution_end", "toolCallId": "call_1", "toolName": "read",
                "result": { "details": { "truncation": { "truncated": true } } }, "isError": false,
            })
            .to_string(),
        ])
        .parser;
        let reads = parser.file_reads();
        assert_eq!(reads.len(), 1);
        assert!(reads[0].malformed);
    }

    #[test]
    fn skips_lines_it_cant_read() {
        let Parsed {
            events, results, ..
        } = parse(&[
            String::new(),
            "not json".into(),
            "[1]".into(),
            r#"{"type":"turn_start"}"#.into(),
        ]);
        assert!(events.is_empty());
        assert!(results.is_empty());
    }

    // a Pi process's setup

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn grants_the_file_tools_a_claude_code_run_would_have_less_any_whose_program_isnt_there() {
        assert_eq!(
            pi_tools(&strings(&["Read", "Grep", "Glob"]), |_| true).unwrap(),
            ["read", "grep", "find", "ls"]
        );
        assert_eq!(
            pi_tools(&strings(&["Read", "Grep", "Glob"]), |p| p == "rg").unwrap(),
            ["read", "grep", "ls"]
        );
        assert!(
            pi_tools(&strings(&["Read", "Bash"]), |_| true)
                .unwrap_err()
                .contains("can't be given Bash")
        );
    }

    #[test]
    fn points_home_and_pis_config_folder_into_the_processs_own_and_keeps_it_offline() {
        let base = tempfile::tempdir().unwrap();
        let dirs = make_pi_dirs(Some(base.path())).unwrap();
        let env: HashMap<String, String> = pi_env(&dirs).into_iter().collect();
        let s = |p: &Path| p.to_string_lossy().into_owned();
        assert_eq!(env["HOME"], s(&dirs.home));
        assert_eq!(env["PI_CODING_AGENT_DIR"], s(&dirs.agent));
        assert_eq!(env["TMPDIR"], s(&dirs.tmp));
        for key in [
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "XDG_STATE_HOME",
            "XDG_CACHE_HOME",
        ] {
            assert!(
                env[key].starts_with(&format!("{}/", s(&dirs.root))),
                "{key}"
            );
        }
        assert_eq!(env["PI_OFFLINE"], "1");
        remove_pi_dirs(&dirs);
        assert!(!dirs.root.exists());
    }

    struct NpmInstall {
        pkg: PathBuf,
        script: PathBuf,
        pi: PathBuf,
    }

    /// An npm-shaped install: `bin/pi` links to the package's script, with
    /// `bin/node` beside it.
    fn npm_install(base: &Path, body: &str, node: Option<&Path>) -> NpmInstall {
        let pkg = base.join("lib/node_modules/@earendil-works/pi-coding-agent");
        std::fs::create_dir_all(pkg.join("dist")).unwrap();
        std::fs::write(
            pkg.join("package.json"),
            json!({ "bin": { "pi": "dist/cli.js" } }).to_string(),
        )
        .unwrap();
        let script = pkg.join("dist/cli.js");
        std::fs::write(&script, format!("#!/usr/bin/env node\n{body}")).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::create_dir_all(base.join("bin")).unwrap();
        symlink(&script, base.join("bin/pi")).unwrap();
        if let Some(node) = node {
            symlink(node, base.join("bin/node")).unwrap();
        }
        NpmInstall {
            pkg,
            script,
            pi: base.join("bin/pi"),
        }
    }

    fn temp() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let real = std::fs::canonicalize(dir.path()).unwrap();
        (dir, real)
    }

    fn not_home() -> PathBuf {
        PathBuf::from("/nonexistent-home")
    }

    #[test]
    fn runs_an_npm_installs_script_with_the_node_beside_it_and_may_read_only_its_package() {
        // Pi runs on Node, so this needs one.
        let Some(node) = on_path("node") else {
            return;
        };
        let (_keep, base) = temp();
        let install = npm_install(&base, "", Some(&node));
        let real_node = std::fs::canonicalize(&node).unwrap();
        assert_eq!(
            pi_launch(&install.pi, |_| None, &not_home()).unwrap(),
            PiLaunch {
                program: real_node.clone(),
                args: vec![install.script.to_string_lossy().into_owned()],
                programs: vec![real_node],
                readable: vec![install.pkg.clone()],
            }
        );
        let binary = base.join("bin/pi-compiled");
        std::fs::write(&binary, "\x7fELF").unwrap();
        assert_eq!(
            pi_launch(&binary, |_| None, &not_home()).unwrap(),
            PiLaunch {
                program: binary.clone(),
                args: vec![],
                programs: vec![binary],
                readable: vec![],
            }
        );
    }

    #[test]
    fn refuses_a_node_script_it_cant_run_under_the_sandbox_or_whose_package_it_cant_tell() {
        let (_keep, base) = temp();
        let no_node = npm_install(&base, "", None);
        assert!(
            pi_launch(&no_node.pi, |_| None, &not_home())
                .unwrap_err()
                .contains("no node beside it or on PATH")
        );
        // A version manager's shim resolves to the manager, not to Node.
        let (_keep_shim, shim_dir) = temp();
        std::fs::write(shim_dir.join("mise"), "").unwrap();
        symlink(shim_dir.join("mise"), shim_dir.join("node")).unwrap();
        assert!(
            pi_launch(&no_node.pi, |_| Some(shim_dir.join("node")), &not_home())
                .unwrap_err()
                .contains("not Node itself")
        );
        // A package.json above the script that doesn't name it as a bin isn't Pi's.
        let (_keep_stray, stray) = temp();
        std::fs::write(stray.join("package.json"), "{}").unwrap();
        std::fs::create_dir(stray.join("bin")).unwrap();
        std::fs::write(stray.join("bin/pi"), "#!/usr/bin/env node\n").unwrap();
        let fake_node = stray.join("real/node");
        std::fs::create_dir(stray.join("real")).unwrap();
        std::fs::write(&fake_node, "").unwrap();
        symlink(&fake_node, stray.join("bin/node")).unwrap();
        assert!(
            pi_launch(&stray.join("bin/pi"), |_| None, &not_home())
                .unwrap_err()
                .contains("isn't the pi bin of an npm package")
        );
    }

    #[test]
    fn refuses_a_package_that_holds_the_home_folder() {
        let (_keep, base) = temp();
        let fake_node = base.join("real/node");
        std::fs::create_dir(base.join("real")).unwrap();
        std::fs::write(&fake_node, "").unwrap();
        let install = npm_install(&base, "", Some(&fake_node));
        assert!(
            pi_launch(&install.pi, |_| None, &install.pkg.join("home"))
                .unwrap_err()
                .contains("isn't the pi bin")
        );
    }

    #[test]
    fn names_only_the_tools_the_run_was_given_in_its_prompt() {
        assert!(
            pi_instructions("/checkout", "{}", &strings(&["read", "grep", "ls"]))
                .contains("to read, grep and ls.")
        );
    }

    #[test]
    fn runs_pi_under_the_sandbox_with_nothing_loaded_but_the_runs_prompt_and_the_task_last() {
        let launch = PiLaunch {
            program: "/opt/node".into(),
            args: vec!["/opt/pi/cli.js".into()],
            programs: vec![],
            readable: vec![],
        };
        let (program, args) = pi_command(&PiCommand {
            sandbox_exec: SANDBOX_EXEC,
            launch: &launch,
            profile: "(version 1)",
            tools: &strings(&["read", "grep"]),
            system_prompt_file: Path::new("/tmp/x/system-prompt.md"),
            model: "anthropic/claude-sonnet-5-5:high",
            prompt: "-count the files",
        });
        assert_eq!(program, SANDBOX_EXEC);
        assert_eq!(
            args[..4],
            ["-p", "(version 1)", "/opt/node", "/opt/pi/cli.js"]
        );
        for flag in [
            "--no-session",
            "--offline",
            "--no-approve",
            "--no-extensions",
            "--no-mcp",
            "--no-skills",
            "--no-context-files",
        ] {
            assert!(args.iter().any(|a| a == flag), "{flag}");
        }
        let at = args.iter().position(|a| a == "--tools").unwrap();
        assert_eq!(args[at..at + 2], ["--tools", "read,grep"]);
        // After `--`, so a task starting with "-" is still the message.
        assert_eq!(args[args.len() - 2..], ["--", "-count the files"]);
    }

    #[test]
    fn holds_under_the_real_sandbox_exec_node_runs_pis_package_which_reads_only_what_it_was_given()
    {
        let Some(node) = on_path("node") else {
            return;
        };
        if !crate::sandboxed_cli::sandbox_exec_works() {
            return;
        }
        let (_keep, base) = temp();
        // Pi installed in the home folder, as under a version manager, next to its logins.
        let home = base.join("home");
        let install = npm_install(
            &home,
            &[
                r#"const fs = require("node:fs");"#,
                "const can = (p) => { try { fs.readFileSync(p); return 1; } catch { return 0; } };",
                "console.log(JSON.stringify(process.argv.slice(2).map(can)));",
            ]
            .join("\n"),
            Some(&node),
        );
        std::fs::write(install.pkg.join("dep.js"), "x").unwrap();
        std::fs::create_dir_all(home.join(".pi/agent")).unwrap();
        std::fs::write(home.join(".pi/agent/auth.json"), "{}").unwrap();
        std::fs::write(home.join("notes.txt"), "x").unwrap();
        // Another run's context folder, in the temp folder.
        let temp_dir = base.join("temp");
        std::fs::create_dir_all(temp_dir.join("yarvis-verification-other")).unwrap();
        std::fs::write(temp_dir.join("yarvis-verification-other/context.md"), "x").unwrap();
        let checkout = home.join("checkout");
        std::fs::create_dir(&checkout).unwrap();
        std::fs::write(checkout.join("a.txt"), "x").unwrap();
        let dirs = make_pi_dirs(Some(&temp_dir)).unwrap();
        let launch = pi_launch(&install.pi, |_| None, &home).unwrap();
        let mut readable = vec![checkout.clone()];
        readable.extend(launch.readable.iter().cloned());
        let profile = sandbox_profile(&SandboxOptions {
            root: &dirs.root,
            readable: &readable,
            programs: &launch.programs,
            secret_paths: &[".ssh"],
            home: Some(&home),
            temp: Some(&temp_dir),
        })
        .unwrap();
        let output = std::process::Command::new(SANDBOX_EXEC)
            .arg("-p")
            .arg(&profile)
            .arg(&launch.program)
            .args(&launch.args)
            .arg(checkout.join("a.txt"))
            .arg(install.pkg.join("dep.js"))
            .arg(home.join(".pi/agent/auth.json"))
            .arg(home.join("notes.txt"))
            .arg(temp_dir.join("yarvis-verification-other/context.md"))
            .output()
            .unwrap();
        remove_pi_dirs(&dirs);
        assert_eq!(String::from_utf8_lossy(&output.stderr), "");
        let seen: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(seen, json!([1, 1, 0, 0, 0]));
    }
}
