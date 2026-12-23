//! What each Claude Code session is doing now: its kind of work, last action,
//! model and running subagents, built from the same hooks the Agent Field
//! page draws. Held in memory only, a few short labels per session, so it is
//! gone after a restart and fills in again from the session's next hook.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use regex::Regex;
use serde::Serialize;
use serde_json::{Map, Value};

use super::classify::{ClaudeHook, claude_tool_type, tool_label, yarvis_tool_type};
use super::state::{ActivityType, clip_label};

/// The kind of work is the most common one among this many recent tool calls.
const RECENT_CALLS: usize = 6;

/// Sessions kept before the one heard from longest ago is dropped.
const MAX_SESSIONS: usize = 256;

const MAX_SUBAGENTS: usize = 64;

/// Finished subagent ids remembered per session. The hooks run in the
/// background, so a subagent's last tool call can arrive after its stop.
const MAX_FINISHED: usize = 64;

/// A subagent killed with its session's turn may never report a stop, so one
/// this quiet is left out. Long enough for a slow build or test run.
const SUBAGENT_QUIET: Duration = Duration::from_secs(30 * 60);

/// How much of a command is searched for a test runner.
const MAX_COMMAND_CHARS: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkKind {
    Research,
    Coding,
    Testing,
    Shell,
    Planning,
    Reviewing,
    Delegating,
    Thinking,
    Idle,
}

/// Matches `programs` where a shell would run them: at the start of a command,
/// after an operator, or behind a wrapper such as `mise exec --`.
fn command_pattern(programs: &str) -> Regex {
    Regex::new(&format!(
        r"(?:^|[;&|(\n]|\s--\s)\s*(?:[A-Za-z_][A-Za-z0-9_]*=\S*\s+)*(?:(?:npx|bunx|rtk|uv run|poetry run|bundle exec|pnpm exec|python3? -m)\s+)*(?:{programs})(?:\s|$|[;&|)])"
    ))
    .expect("command pattern")
}

static TEST_COMMAND: LazyLock<Regex> = LazyLock::new(|| {
    command_pattern(
        r"cargo\s+(?:test|nextest)|(?:go|swift|bun|npm|yarn|pnpm|deno|mix|dotnet|playwright|rails|make)\s+(?:run\s+)?(?:test|e2e)(?::\S+)?|pytest|jest|vitest|rspec|phpunit|ctest|tox|(?:\./)?gradlew?\s+\S*[tT]est\S*|xcodebuild\s+test",
    )
});

static REVIEW_COMMAND: LazyLock<Regex> = LazyLock::new(|| {
    command_pattern(r"git\s+(?:-C\s+\S+\s+)?(?:diff|show)|gh\s+pr\s+(?:diff|view|review)")
});

fn command_kind(command: &str) -> WorkKind {
    let end = command
        .char_indices()
        .nth(MAX_COMMAND_CHARS)
        .map_or(command.len(), |(at, _)| at);
    let command = &command[..end];
    if TEST_COMMAND.is_match(command) {
        WorkKind::Testing
    } else if REVIEW_COMMAND.is_match(command) {
        WorkKind::Reviewing
    } else {
        WorkKind::Shell
    }
}

/// The kind of work a tool call is, or `None` for one that says nothing about it.
fn tool_kind(name: &str, input: Option<&Map<String, Value>>) -> Option<WorkKind> {
    let text = |key: &str| {
        input
            .and_then(|i| i.get(key))
            .and_then(Value::as_str)
            .unwrap_or("")
    };
    match name {
        "TodoWrite" | "TaskCreate" | "TaskUpdate" | "EnterPlanMode" | "ExitPlanMode" => {
            return Some(WorkKind::Planning);
        }
        "ReportFindings" => return Some(WorkKind::Reviewing),
        "Workflow" => return Some(WorkKind::Delegating),
        "Skill" => {
            return text("skill")
                .contains("review")
                .then_some(WorkKind::Reviewing);
        }
        _ => {}
    }
    // An MCP tool is classed by its own name's verb: `mcp__server__tool`.
    let kind = match name.strip_prefix("mcp__") {
        Some(rest) => yarvis_tool_type(rest.split_once("__").map_or(rest, |(_, tool)| tool)),
        None => claude_tool_type(name),
    };
    match kind {
        ActivityType::Read | ActivityType::Search => Some(WorkKind::Research),
        ActivityType::Spawn => Some(WorkKind::Delegating),
        ActivityType::Bash if name == "Bash" => Some(command_kind(text("command"))),
        // An MCP tool that writes edits a ticket or a page, not code.
        ActivityType::Edit if !name.starts_with("mcp__") => Some(WorkKind::Coding),
        _ => None,
    }
}

/// What an agent is taken to be doing before its first tool call.
fn agent_type_kind(agent_type: Option<&str>) -> WorkKind {
    let name = agent_type.unwrap_or("").to_lowercase();
    if name.contains("review") {
        WorkKind::Reviewing
    } else if name.contains("test") {
        WorkKind::Testing
    } else if name.contains("plan") {
        WorkKind::Planning
    } else if name.contains("explore") || name.contains("research") {
        WorkKind::Research
    } else {
        WorkKind::Thinking
    }
}

/// One agent's recent tool calls, whether the session itself or a subagent.
#[derive(Debug, Clone, Default)]
struct AgentWork {
    agent_type: Option<String>,
    recent: VecDeque<WorkKind>,
    last_action: Option<String>,
    model: Option<String>,
}

impl AgentWork {
    fn tool_call(&mut self, tool: &str, input: Option<&Map<String, Value>>) {
        self.last_action = Some(clip_label(&tool_label(tool, input)));
        if let Some(kind) = tool_kind(tool, input) {
            if self.recent.len() == RECENT_CALLS {
                self.recent.pop_front();
            }
            self.recent.push_back(kind);
        }
    }

    fn work(&self) -> WorkKind {
        let count = |kind: WorkKind| self.recent.iter().filter(|k| **k == kind).count();
        // `max_by_key` keeps the last of equals, so a tie goes to the newer kind.
        self.recent
            .iter()
            .copied()
            .max_by_key(|kind| count(*kind))
            .unwrap_or_else(|| agent_type_kind(self.agent_type.as_deref()))
    }
}

struct Subagent {
    id: String,
    work: AgentWork,
    heard_at: Instant,
}

struct Session {
    working: bool,
    main: AgentWork,
    start_model: Option<String>,
    context_window: Option<u64>,
    /// In the order they started.
    subagents: Vec<Subagent>,
    finished: VecDeque<String>,
    heard_at: Instant,
}

impl Session {
    fn new(now: Instant) -> Self {
        Self {
            working: false,
            main: AgentWork::default(),
            start_model: None,
            context_window: None,
            subagents: Vec::new(),
            finished: VecDeque::new(),
            heard_at: now,
        }
    }

    fn subagent(&mut self, id: &str, now: Instant) -> Option<&mut Subagent> {
        if self.finished.iter().any(|f| f == id) {
            return None;
        }
        let at = match self.subagents.iter().position(|s| s.id == id) {
            Some(at) => at,
            None => {
                if self.subagents.len() == MAX_SUBAGENTS {
                    self.subagents.remove(0);
                }
                self.subagents.push(Subagent {
                    id: id.to_string(),
                    work: AgentWork::default(),
                    heard_at: now,
                });
                self.subagents.len() - 1
            }
        };
        Some(&mut self.subagents[at])
    }

    fn apply_subagent(&mut self, id: &str, hook: &ClaudeHook, now: Instant) {
        match hook.hook_event_name.as_str() {
            "SubagentStart" | "PreToolUse" => {
                let Some(subagent) = self.subagent(id, now) else {
                    return;
                };
                subagent.heard_at = now;
                if let Some(agent_type) = hook.agent_type.as_deref().filter(|t| !t.is_empty()) {
                    subagent.work.agent_type = Some(clip_label(agent_type));
                }
                if hook.hook_event_name == "PreToolUse" {
                    if let Some(model) = hook.model() {
                        subagent.work.model = Some(clip_label(model));
                    }
                    if let Some(tool) = hook.tool_name.as_deref() {
                        subagent.work.tool_call(tool, hook.tool_input.as_ref());
                    }
                }
            }
            "SubagentStop" => {
                self.subagents.retain(|s| s.id != id);
                if self.finished.len() == MAX_FINISHED {
                    self.finished.pop_front();
                }
                self.finished.push_back(id.to_string());
            }
            _ => {}
        }
    }

    fn apply_main(&mut self, hook: &ClaudeHook) {
        if let Some(model) = hook.model().map(clip_label) {
            if hook.hook_event_name == "SessionStart" {
                self.start_model = Some(model);
            } else {
                self.main.model = Some(model);
            }
        }
        if let Some(size) = hook.context_window_size() {
            self.context_window = Some(size);
        }
        if let Some(agent_type) = hook.agent_type.as_deref().filter(|t| !t.is_empty()) {
            self.main.agent_type = Some(clip_label(agent_type));
        }
        match hook.hook_event_name.as_str() {
            "UserPromptSubmit" => {
                self.working = true;
                self.main.recent.clear();
                self.main.last_action = None;
            }
            "PreToolUse" => {
                self.working = true;
                if let Some(tool) = hook.tool_name.as_deref() {
                    self.main.tool_call(tool, hook.tool_input.as_ref());
                }
            }
            "Stop" => self.working = false,
            // An interrupted turn fires no Stop.
            "PostToolUseFailure" if hook.interrupted() => self.working = false,
            "Notification" if hook.notification_type.as_deref() == Some("idle_prompt") => {
                self.working = false;
            }
            _ => {}
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubagentSnapshot {
    pub id: String,
    pub agent_type: Option<String>,
    pub work: WorkKind,
    pub last_action: Option<String>,
    pub model: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSnapshot {
    pub work: WorkKind,
    pub last_action: Option<String>,
    /// The model on the latest hook that names one.
    pub model: Option<String>,
    /// The model the session started with, which it may have switched from:
    /// older Claude Code versions name a model on no other hook.
    pub start_model: Option<String>,
    pub context_window: Option<u64>,
    pub subagents: Vec<SubagentSnapshot>,
}

/// Every session's current state, keyed by its terminal as well as its id: the
/// terminal is what a hook proves, so one can't write another's state.
#[derive(Clone, Default)]
pub struct SessionBoard(Arc<Mutex<HashMap<(String, String), Session>>>);

impl SessionBoard {
    pub fn apply(&self, session_key: &str, hook: &ClaudeHook) {
        self.apply_at(session_key, hook, Instant::now());
    }

    fn apply_at(&self, session_key: &str, hook: &ClaudeHook, now: Instant) {
        let Some(session_id) = hook.session_id.as_deref().filter(|s| !s.is_empty()) else {
            return;
        };
        let key = (session_key.to_string(), session_id.to_string());
        let mut sessions = self.0.lock().expect("session board lock");
        // Compaction also reports a SessionStart, in the middle of a turn.
        if hook.hook_event_name == "SessionStart" && hook.source.as_deref() != Some("compact") {
            sessions.remove(&key);
        }
        if !sessions.contains_key(&key) && sessions.len() >= MAX_SESSIONS {
            let quietest = sessions
                .iter()
                .min_by_key(|(_, s)| s.heard_at)
                .map(|(k, _)| k.clone());
            if let Some(quietest) = quietest {
                sessions.remove(&quietest);
            }
        }
        let session = sessions.entry(key).or_insert_with(|| Session::new(now));
        session.heard_at = now;
        match hook.agent_id.as_deref().filter(|id| !id.is_empty()) {
            Some(id) => session.apply_subagent(id, hook, now),
            None => session.apply_main(hook),
        }
    }

    /// `None` when the session has reported nothing since the server started.
    pub fn snapshot(&self, session_key: &str, session_id: &str) -> Option<SessionSnapshot> {
        self.snapshot_at(session_key, session_id, Instant::now())
    }

    fn snapshot_at(
        &self,
        session_key: &str,
        session_id: &str,
        now: Instant,
    ) -> Option<SessionSnapshot> {
        let sessions = self.0.lock().expect("session board lock");
        let session = sessions.get(&(session_key.to_string(), session_id.to_string()))?;
        Some(SessionSnapshot {
            work: if session.working {
                session.main.work()
            } else {
                WorkKind::Idle
            },
            last_action: session.main.last_action.clone(),
            model: session.main.model.clone(),
            start_model: session.start_model.clone(),
            context_window: session.context_window,
            subagents: session
                .subagents
                .iter()
                .filter(|s| now.duration_since(s.heard_at) < SUBAGENT_QUIET)
                .map(|s| SubagentSnapshot {
                    id: s.id.clone(),
                    agent_type: s.work.agent_type.clone(),
                    work: s.work.work(),
                    last_action: s.work.last_action.clone(),
                    model: s.work.model.clone(),
                })
                .collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const KEY: &str = "ws-claude:w1";

    fn send(board: &SessionBoard, mut hook: Value) {
        hook["session_id"] = json!("s1");
        let hook = ClaudeHook::parse(hook.to_string().as_bytes()).unwrap();
        board.apply(KEY, &hook);
    }

    fn call(board: &SessionBoard, tool: &str, input: Value) {
        send(
            board,
            json!({ "hook_event_name": "PreToolUse", "tool_name": tool, "tool_input": input }),
        );
    }

    fn now(board: &SessionBoard) -> SessionSnapshot {
        board.snapshot(KEY, "s1").unwrap()
    }

    fn bash(command: &str) -> Option<WorkKind> {
        tool_kind("Bash", json!({ "command": command }).as_object())
    }

    #[test]
    fn tells_test_runs_and_reviews_from_other_commands() {
        for command in [
            "cargo test -p yarvis-server",
            "cd server && FOO=1 cargo nextest run",
            "mise exec -- bun test src/a.test.ts",
            "bun run test:affected",
            "uv run pytest -q",
            "npx vitest",
            "./gradlew testDebugUnitTest",
        ] {
            assert_eq!(bash(command), Some(WorkKind::Testing), "{command}");
        }
        for command in ["git diff main", "git -C repo show HEAD", "gh pr diff 12"] {
            assert_eq!(bash(command), Some(WorkKind::Reviewing), "{command}");
        }
        for command in ["ls", "grep pytest setup.cfg", "cargo build", "git status"] {
            assert_eq!(bash(command), Some(WorkKind::Shell), "{command}");
        }
    }

    #[test]
    fn classes_tools_by_the_work_they_are() {
        let kind = |name: &str| tool_kind(name, None);
        assert_eq!(kind("Grep"), Some(WorkKind::Research));
        assert_eq!(kind("WebFetch"), Some(WorkKind::Research));
        assert_eq!(kind("Edit"), Some(WorkKind::Coding));
        assert_eq!(kind("Agent"), Some(WorkKind::Delegating));
        assert_eq!(kind("ExitPlanMode"), Some(WorkKind::Planning));
        assert_eq!(kind("mcp__yarvis__recall"), Some(WorkKind::Research));
        assert_eq!(kind("mcp__jira__create_issue"), None);
        assert_eq!(kind("AskUserQuestion"), None);
        let review = json!({ "skill": "team:do-code-review" });
        assert_eq!(
            tool_kind("Skill", review.as_object()),
            Some(WorkKind::Reviewing)
        );
    }

    #[test]
    fn follows_a_turn_from_thinking_through_its_most_common_work_to_idle() {
        let board = SessionBoard::default();
        send(
            &board,
            json!({ "hook_event_name": "SessionStart", "source": "startup", "model": "claude-opus-5-5" }),
        );
        assert_eq!(now(&board).work, WorkKind::Idle);
        assert_eq!(now(&board).start_model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(now(&board).model, None);
        send(&board, json!({ "hook_event_name": "UserPromptSubmit" }));
        assert_eq!(now(&board).work, WorkKind::Thinking);

        for _ in 0..6 {
            call(&board, "Read", json!({ "file_path": "/repo/a.rs" }));
        }
        assert_eq!(now(&board).work, WorkKind::Research);
        // Three of each in the last six: the newer kind wins.
        for _ in 0..3 {
            call(
                &board,
                "Edit",
                json!({ "file_path": "/repo/secret/b.rs", "new_string": "body" }),
            );
        }
        assert_eq!(now(&board).work, WorkKind::Coding);
        assert_eq!(now(&board).last_action.as_deref(), Some("Edit b.rs"));

        send(&board, json!({ "hook_event_name": "Stop" }));
        assert_eq!(now(&board).work, WorkKind::Idle);
    }

    #[test]
    fn an_interrupted_or_waiting_session_is_idle() {
        for end in [
            json!({ "hook_event_name": "PostToolUseFailure", "tool_name": "Bash", "is_interrupt": true }),
            json!({ "hook_event_name": "Notification", "notification_type": "idle_prompt" }),
        ] {
            let board = SessionBoard::default();
            call(&board, "Read", json!({}));
            send(
                &board,
                json!({ "hook_event_name": "PostToolUseFailure", "tool_name": "Read" }),
            );
            assert_eq!(now(&board).work, WorkKind::Research);
            send(&board, end);
            assert_eq!(now(&board).work, WorkKind::Idle);
        }
    }

    #[test]
    fn compacting_doesnt_end_the_turn_but_a_new_start_does() {
        let board = SessionBoard::default();
        call(&board, "Read", json!({}));
        send(
            &board,
            json!({ "hook_event_name": "SessionStart", "source": "compact" }),
        );
        assert_eq!(now(&board).work, WorkKind::Research);
        send(
            &board,
            json!({ "hook_event_name": "SessionStart", "source": "resume" }),
        );
        assert_eq!(now(&board).work, WorkKind::Idle);
    }

    #[test]
    fn tracks_each_subagent_apart_from_the_session_until_it_stops() {
        let board = SessionBoard::default();
        call(&board, "Agent", json!({ "subagent_type": "Explore" }));
        send(
            &board,
            json!({ "hook_event_name": "SubagentStart", "agent_id": "a1", "agent_type": "Explore" }),
        );
        assert_eq!(now(&board).subagents[0].work, WorkKind::Research);
        let step = json!({
            "hook_event_name": "PreToolUse", "agent_id": "a1", "agent_type": "Explore",
            "model": "claude-haiku-4-5", "context_window": { "context_window_size": 100 },
            "tool_name": "Bash", "tool_input": { "command": "cargo test --secret x" },
        });
        send(&board, step.clone());
        let seen = now(&board);
        assert_eq!(seen.work, WorkKind::Delegating);
        // The subagent's model and window are its own, not the session's.
        assert_eq!((seen.model, seen.context_window), (None, None));
        assert_eq!(
            seen.subagents,
            vec![SubagentSnapshot {
                id: "a1".into(),
                agent_type: Some("Explore".into()),
                work: WorkKind::Testing,
                last_action: Some("Bash cargo".into()),
                model: Some("claude-haiku-4-5".into()),
            }]
        );
        send(
            &board,
            json!({ "hook_event_name": "SubagentStop", "agent_id": "a1" }),
        );
        assert!(now(&board).subagents.is_empty());
        send(&board, step);
        assert!(now(&board).subagents.is_empty(), "a late call revived it");
    }

    #[test]
    fn leaves_out_a_subagent_that_went_quiet() {
        let board = SessionBoard::default();
        send(
            &board,
            json!({ "hook_event_name": "SubagentStart", "agent_id": "a1" }),
        );
        let later = Instant::now() + SUBAGENT_QUIET;
        let seen = board.snapshot_at(KEY, "s1", later).unwrap();
        assert!(seen.subagents.is_empty());
    }

    #[test]
    fn reads_the_window_size_and_ignores_fields_of_another_shape() {
        let board = SessionBoard::default();
        send(
            &board,
            json!({ "hook_event_name": "Stop", "model": "m", "context_window": { "context_window_size": 200_000 } }),
        );
        assert_eq!(now(&board).context_window, Some(200_000));
        send(
            &board,
            json!({ "hook_event_name": "Stop", "model": { "id": "x" }, "context_window": 5 }),
        );
        assert_eq!(now(&board).context_window, Some(200_000));
        assert_eq!(now(&board).model.as_deref(), Some("m"));
    }

    #[test]
    fn keeps_terminals_apart_and_drops_the_quietest_session_when_full() {
        let board = SessionBoard::default();
        let start = Instant::now();
        for i in 0..=MAX_SESSIONS {
            let hook = json!({ "hook_event_name": "Stop", "session_id": format!("s{i}") });
            let hook = ClaudeHook::parse(hook.to_string().as_bytes()).unwrap();
            board.apply_at(KEY, &hook, start + Duration::from_secs(i as u64));
        }
        assert!(board.snapshot(KEY, "s0").is_none());
        assert!(board.snapshot(KEY, "s1").is_some());
        assert!(board.snapshot("ws-claude:other", "s1").is_none());
    }
}
