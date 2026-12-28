//! Maps Claude Code hooks and tool names onto the event kinds the Agent Field
//! page draws.

use std::sync::LazyLock;

use regex::Regex;
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::features::cc::MAX_CONTEXT_TOKENS;

use super::state::{ActivityEvent, ActivityOrigin, ActivityType, clip_label};

fn table(rows: &[(&str, ActivityType)]) -> Vec<(Regex, ActivityType)> {
    rows.iter()
        .map(|(re, kind)| (Regex::new(re).expect("classify pattern"), *kind))
        .collect()
}

static CLAUDE_TOOL_TYPES: LazyLock<Vec<(Regex, ActivityType)>> = LazyLock::new(|| {
    table(&[
        (r"^(Edit|Write|MultiEdit|NotebookEdit)$", ActivityType::Edit),
        (r"^(Read|Glob|Grep|LS|NotebookRead)$", ActivityType::Read),
        (r"^(WebSearch|WebFetch)$", ActivityType::Search),
        (r"^Bash$", ActivityType::Bash),
        (r"^(Task|Agent)$", ActivityType::Spawn),
    ])
});

/// Yarvis tools are classed by their name's verb, so a new tool lands
/// somewhere sensible without being listed. Order matters: `read_web_page` is
/// a search before it is a read.
static YARVIS_TOOL_TYPES: LazyLock<Vec<(Regex, ActivityType)>> = LazyLock::new(|| {
    table(&[
        (r"^delegate$", ActivityType::Spawn),
        (
            r"^(read_web_page|recall|consult_decisions)$|search|^find_",
            ActivityType::Search,
        ),
        (
            r"^(list|get|read|inspect)_|_status$|_summary$",
            ActivityType::Read,
        ),
        (r"^(start|send|click|navigate|scroll)_", ActivityType::Bash),
        (
            r"^(create|update|delete|complete|set|cancel|comment|upsert|register|track|untrack|link|unlink|schedule|post|archive|rollover|dismiss|restore|correct|forget|confirm|record)_|^(remember|take_note)$|_(comment|assign|transition)_|_(create|update)_",
            ActivityType::Edit,
        ),
    ])
});

fn classify(table: &[(Regex, ActivityType)], name: &str) -> ActivityType {
    table
        .iter()
        .find(|(re, _)| re.is_match(name))
        .map_or(ActivityType::Tool, |(_, kind)| *kind)
}

pub fn claude_tool_type(name: &str) -> ActivityType {
    classify(&CLAUDE_TOOL_TYPES, name)
}

pub fn yarvis_tool_type(name: &str) -> ActivityType {
    classify(&YARVIS_TOOL_TYPES, name)
}

/// The fields read from a Claude Code hook's stdin. Everything else,
/// including the full tool input of a Write, is dropped by the parse.
#[derive(Debug, Default, Deserialize)]
pub struct ClaudeHook {
    pub hook_event_name: String,
    #[serde(default)]
    pub session_id: Option<String>,
    /// Set only on a hook that fired inside a subagent.
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub agent_type: Option<String>,
    #[serde(default)]
    pub tool_name: Option<String>,
    #[serde(default)]
    pub tool_input: Option<Map<String, Value>>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub notification_type: Option<String>,
    /// Why a session started.
    #[serde(default)]
    pub source: Option<String>,
    // Not every Claude Code version sends these, so they are read leniently:
    // one of another shape counts as missing rather than failing the hook.
    #[serde(default)]
    model: Value,
    #[serde(default)]
    context_window: Value,
}

impl ClaudeHook {
    /// Parses a hook body, holding it to length caps.
    pub fn parse(body: &[u8]) -> Result<Self, String> {
        let hook: Self = serde_json::from_slice(body).map_err(|e| e.to_string())?;
        let over =
            |v: &Option<String>, max: usize| v.as_ref().is_some_and(|v| v.chars().count() > max);
        if hook.hook_event_name.chars().count() > 64 {
            return Err("hook_event_name must be at most 64 characters".into());
        }
        if over(&hook.session_id, 128)
            || over(&hook.agent_id, 128)
            || over(&hook.agent_type, 128)
            || over(&hook.tool_name, 256)
        {
            return Err("the hook input is malformed".into());
        }
        Ok(hook)
    }

    pub fn model(&self) -> Option<&str> {
        self.model.as_str().filter(|m| !m.is_empty())
    }

    /// The model's window in tokens. Hooks carry its size, never how full it is.
    pub fn context_window_size(&self) -> Option<u64> {
        self.context_window
            .get("context_window_size")?
            .as_u64()
            .filter(|size| (1..=MAX_CONTEXT_TOKENS).contains(size))
    }

    pub fn is_idle_prompt(&self) -> bool {
        self.hook_event_name == "Notification"
            && self.notification_type.as_deref() == Some("idle_prompt")
    }

    /// The main agent's turn ended in an API error, which fires no Stop.
    pub fn is_failed_turn_end(&self) -> bool {
        self.hook_event_name == "StopFailure" && self.agent_id.as_deref().is_none_or(str::is_empty)
    }

    /// Compaction also reports a SessionStart, in the middle of a turn.
    pub fn is_compaction_start(&self) -> bool {
        self.source.as_deref() == Some("compact")
    }
}

/// Leading `NAME=value` assignments, as in `PGPASSWORD=… psql`. The value is
/// often a secret. Only plain values are matched: a quote, escape, expansion
/// or operator the pattern can't follow ends the match, so the rest stays in
/// the program token, which is then dropped.
static ENV_ASSIGNMENTS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"^(?:[A-Za-z_][A-Za-z0-9_]*=(?:'[^']*'|"[^"\\$`]*"|[^\s"'\\$`(){}\[\];&|<>])*\s+)*"#,
    )
    .expect("env assignment pattern")
});

/// The last segment of a `/` path, as `path.basename` gives it.
fn basename(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    trimmed.rsplit('/').next().unwrap_or("")
}

/// A command's program, without the env assignments before it.
fn command_program(command: &str) -> String {
    let rest = ENV_ASSIGNMENTS.replace(command, "");
    let program = rest.split(char::is_whitespace).next().unwrap_or("");
    // Anything left of an assignment the pattern couldn't follow still holds
    // its `=`, so none of the command is shown.
    if program.contains(['=', '"', '\'', '\\', '$', '`', '(', ')', '{', '}', '[', ']']) {
        String::new()
    } else {
        basename(program).to_string()
    }
}

fn input_text<'a>(input: Option<&'a Map<String, Value>>, key: &str) -> &'a str {
    input
        .and_then(|i| i.get(key))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
}

/// The file's name, the command's program or the URL's host a tool call was
/// aimed at. A command's arguments and a URL's path and credentials are left
/// out.
fn named_target(input: Option<&Map<String, Value>>) -> String {
    let text = |key: &str| input_text(input, key);
    let file = [text("file_path"), text("notebook_path")]
        .into_iter()
        .find(|v| !v.is_empty());
    if let Some(file) = file {
        return basename(file).to_string();
    }
    let command = text("command");
    if !command.is_empty() {
        return command_program(command);
    }
    let url = text("url");
    if !url.is_empty() {
        return url::Url::parse(url)
            .ok()
            .and_then(|u| {
                let host = u.host_str()?.to_string();
                Some(match u.port() {
                    Some(port) => format!("{host}:{port}"),
                    None => host,
                })
            })
            .unwrap_or_default();
    }
    String::new()
}

/// What a tool call was aimed at, for the page's log: its [`named_target`],
/// or else a pattern.
fn tool_target(input: Option<&Map<String, Value>>) -> String {
    let named = named_target(input);
    if !named.is_empty() {
        return named;
    }
    ["pattern", "query", "subagent_type", "description"]
        .into_iter()
        .map(|key| input_text(input, key))
        .find(|v| !v.is_empty())
        .unwrap_or("")
        .to_string()
}

/// A tool call as the live session list keeps it. Unlike the page's log it
/// leaves out search text and descriptions, since it stays on screen. Callers
/// clip it with `clip_label`.
pub fn tool_action(tool: &str, input: Option<&Map<String, Value>>) -> String {
    let named = named_target(input);
    let target = if named.is_empty() {
        input_text(input, "subagent_type")
    } else {
        &named
    };
    format!("{tool} {target}")
}

/// Maps a Claude Code hook onto a page event, or `None` for one the page
/// doesn't draw. `workspace` names the node, with the session's first
/// characters so two sessions in one workspace orbit separately.
pub fn from_claude_hook(hook: &ClaudeHook, workspace: &str) -> Option<ActivityEvent> {
    let session = hook
        .session_id
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(|s| format!(":{}", s.chars().take(4).collect::<String>()))
        .unwrap_or_default();
    let subagent = hook
        .agent_type
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(|s| format!("/{s}"))
        .unwrap_or_default();
    let source = clip_label(&format!("{workspace}{session}{subagent}"));
    let event = |kind: ActivityType, label: &str| ActivityEvent {
        origin: ActivityOrigin::Claude,
        kind,
        source: source.clone(),
        label: clip_label(label),
    };
    let tool = hook.tool_name.as_deref().unwrap_or("");
    Some(match hook.hook_event_name.as_str() {
        "UserPromptSubmit" => event(ActivityType::Prompt, "prompt"),
        "PreToolUse" if !tool.is_empty() => event(
            claude_tool_type(tool),
            &format!("{tool} {}", tool_target(hook.tool_input.as_ref())),
        ),
        "PostToolUseFailure" => event(
            ActivityType::Error,
            &format!("{} failed", if tool.is_empty() { "tool" } else { tool }),
        ),
        "SubagentStop" => event(ActivityType::SubagentDone, "subagent done"),
        "Stop" => event(ActivityType::Done, "turn complete"),
        "Notification" => event(
            ActivityType::Notify,
            hook.message.as_deref().unwrap_or("notification"),
        ),
        "SessionStart" => event(ActivityType::Spawn, "session start"),
        "PreCompact" => event(ActivityType::Notify, "compacting"),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn hook(value: Value) -> ClaudeHook {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn classes_claude_codes_tools_the_way_the_page_draws_them() {
        assert_eq!(claude_tool_type("Edit"), ActivityType::Edit);
        assert_eq!(claude_tool_type("Grep"), ActivityType::Read);
        assert_eq!(claude_tool_type("WebFetch"), ActivityType::Search);
        assert_eq!(claude_tool_type("Bash"), ActivityType::Bash);
        assert_eq!(claude_tool_type("Agent"), ActivityType::Spawn);
        assert_eq!(claude_tool_type("mcp__yarvis__recall"), ActivityType::Tool);
    }

    #[test]
    fn classes_yarvis_tools_by_their_verb() {
        assert_eq!(yarvis_tool_type("delegate"), ActivityType::Spawn);
        assert_eq!(yarvis_tool_type("read_web_page"), ActivityType::Search);
        assert_eq!(yarvis_tool_type("jira_search_issues"), ActivityType::Search);
        assert_eq!(yarvis_tool_type("recall"), ActivityType::Search);
        assert_eq!(yarvis_tool_type("list_tasks"), ActivityType::Read);
        assert_eq!(yarvis_tool_type("get_workspace_status"), ActivityType::Read);
        assert_eq!(yarvis_tool_type("create_task"), ActivityType::Edit);
        assert_eq!(yarvis_tool_type("remember"), ActivityType::Edit);
        assert_eq!(
            yarvis_tool_type("jira_comment_on_issue"),
            ActivityType::Edit
        );
        assert_eq!(
            yarvis_tool_type("send_workspace_instruction"),
            ActivityType::Bash
        );
        assert_eq!(yarvis_tool_type("ask_user"), ActivityType::Tool);
    }

    const SESSION: &str = "d8cb83ea-8ef9-42b0-95b2-bf4602c282bc";

    #[test]
    fn names_the_node_after_the_workspace_and_session_with_any_subagent() {
        assert_eq!(
            from_claude_hook(
                &hook(json!({ "hook_event_name": "UserPromptSubmit", "session_id": SESSION })),
                "visualizer"
            ),
            Some(ActivityEvent {
                origin: ActivityOrigin::Claude,
                kind: ActivityType::Prompt,
                source: "visualizer:d8cb".into(),
                label: "prompt".into(),
            })
        );
        let subagent = from_claude_hook(
            &hook(
                json!({ "hook_event_name": "SubagentStop", "session_id": SESSION, "agent_type": "Explore" }),
            ),
            "visualizer",
        );
        assert_eq!(subagent.unwrap().source, "visualizer:d8cb/Explore");
    }

    fn pre_tool_use(tool: &str, input: Value) -> ActivityEvent {
        from_claude_hook(
            &hook(
                json!({ "hook_event_name": "PreToolUse", "tool_name": tool, "tool_input": input }),
            ),
            "ws",
        )
        .unwrap()
    }

    #[test]
    fn labels_a_tool_call_with_the_files_name_not_its_path() {
        let event = pre_tool_use(
            "Write",
            json!({ "file_path": "/Users/me/repo/src/secret/plan.md", "content": "the whole file" }),
        );
        assert_eq!(
            (event.kind, event.label.as_str()),
            (ActivityType::Edit, "Write plan.md")
        );
    }

    #[test]
    fn labels_a_command_with_its_program_only() {
        let event = pre_tool_use(
            "Bash",
            json!({ "command": "/usr/bin/curl -H 'X-Auth: abc123' https://api.example.com" }),
        );
        assert_eq!(
            (event.kind, event.label.as_str()),
            (ActivityType::Bash, "Bash curl")
        );
    }

    #[test]
    fn leaves_out_env_assignments_before_a_command_whose_values_may_be_secrets() {
        let label = |command: &str| pre_tool_use("Bash", json!({ "command": command })).label;
        assert_eq!(label("PGPASSWORD=hunter2 psql -h db"), "Bash psql");
        assert_eq!(
            label("AWS_SECRET_ACCESS_KEY=wJalr/K7MDENG/bPxRfiCY aws s3 ls"),
            "Bash aws"
        );
        assert_eq!(
            label(r#"TOKEN="two words" KEY='a b' /usr/bin/node run.js"#),
            "Bash node"
        );
        // Shapes the pattern can't follow show no part of the command at all.
        for command in [
            r#"PGPASSWORD="hunter2 psql"#,
            r#"PGPASSWORD='hun ter2" psql"#,
            r#"PGPASSWORD="abc\" hunter2" psql"#,
            r"PGPASSWORD=abc\ hunter2 psql",
            r"PGPASSWORD=$'abc\' hunter2' psql",
            "PGPASSWORD=$(echo hunter2 x) psql",
            "PGPASSWORD=`echo hunter2` psql",
            "PGPASSWORD=${X:-hunter2 two} psql",
            "A=[a b] psql",
            "A=b;psql",
        ] {
            assert_eq!(label(command), "Bash", "{command}");
        }
    }

    #[test]
    fn labels_a_fetch_with_the_urls_host_not_its_path_or_credentials() {
        let event = pre_tool_use(
            "WebFetch",
            json!({ "url": "https://user:pass@docs.example.com/private?token=x" }),
        );
        assert_eq!(
            (event.kind, event.label.as_str()),
            (ActivityType::Search, "WebFetch docs.example.com")
        );
    }

    #[test]
    fn maps_the_rest_of_the_hooks_the_page_draws() {
        let kind = |value: Value| from_claude_hook(&hook(value), "ws").map(|e| e.kind);
        assert_eq!(
            kind(json!({ "hook_event_name": "PostToolUseFailure", "tool_name": "Bash" })),
            Some(ActivityType::Error)
        );
        assert_eq!(
            kind(json!({ "hook_event_name": "Stop" })),
            Some(ActivityType::Done)
        );
        assert_eq!(
            kind(
                json!({ "hook_event_name": "Notification", "message": "Claude needs your permission" })
            ),
            Some(ActivityType::Notify)
        );
        assert_eq!(
            kind(json!({ "hook_event_name": "SessionStart" })),
            Some(ActivityType::Spawn)
        );
        assert_eq!(
            kind(json!({ "hook_event_name": "PreCompact" })),
            Some(ActivityType::Notify)
        );
    }

    #[test]
    fn ignores_hooks_the_page_doesnt_draw() {
        assert_eq!(
            from_claude_hook(&hook(json!({ "hook_event_name": "SessionEnd" })), "ws"),
            None
        );
        assert_eq!(
            from_claude_hook(&hook(json!({ "hook_event_name": "PreToolUse" })), "ws"),
            None
        );
    }
}
