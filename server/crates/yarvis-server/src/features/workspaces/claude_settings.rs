//! Generates the `.claude/settings.json` hook config that makes a
//! Yarvis-launched Claude Code session register itself with its workspace,
//! signal the app when it needs the user, and let the app answer its
//! permission prompts.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Map, Value, json};

use super::mcp_config::{MCP_CONFIG_FILE, restore_yarvis_entry};
use super::sandbox_paths::{
    SandboxRepo, ensure_branch_ref_dirs, is_our_sandbox_entry, resolve_admin_name,
    sandbox_allow_write, sandbox_deny_write,
};
use crate::features::attention::ingest::PERMISSION_HOOK_TIMEOUT;
use crate::features::factory::shaping::web_fetch::FetchDecision;
use crate::features::mcp_server::MCP_SERVER_NAME;

/// Header carrying `YARVIS_AGENT_HARNESS_TOKEN`; see
/// `agent_sessions::harness_token_matches`.
pub const HARNESS_TOKEN_HEADER: &str = "x-yarvis-harness-token";

/// Marks our hook commands so re-provision can replace them without
/// duplicating.
const INGEST_MARKERS: [&str; 5] = [
    "/ingest/attention",
    "/ingest/permission",
    "/ingest/agent-session",
    "/ingest/activity",
    "/ingest/shaping",
];

/// The header names as written into the hook commands, so a rewrite of an
/// existing workspace leaves its hook commands unchanged. They
/// are `SESSION_KEY_HEADER` and friends, capitalized.
const SESSION_KEY_HEADER_NAME: &str = "X-Yarvis-Session-Key";
const SESSION_TOKEN_HEADER_NAME: &str = "X-Yarvis-Session-Token";
const HARNESS_TOKEN_HEADER_NAME: &str = "X-Yarvis-Harness-Token";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttentionHookKind {
    Idle,
    Completed,
}

impl AttentionHookKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Completed => "completed",
        }
    }
}

/// A value that would be unsafe to embed in a hook's shell command.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("hook command: refusing to embed unsafe value {0:?}")]
pub struct UnsafeHookValue(pub String);

/// Characters allowed in the values baked into the hook commands. Every value
/// lands in a shell string: the workspace id inside single quotes or a
/// double-quoted URL, the fallback key inside the default word of a
/// `${VAR:-word}` expansion, which the shell still scans for command
/// substitution even within double quotes. Callers pass ids the app
/// generated, so this asserts that rather than filtering.
fn is_shell_safe(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'_' | b'.' | b'/' | b'-'))
}

fn assert_shell_safe(values: &[&str]) -> Result<(), UnsafeHookValue> {
    match values.iter().find(|v| !is_shell_safe(v)) {
        Some(bad) => Err(UnsafeHookValue((*bad).to_string())),
        None => Ok(()),
    }
}

/// The shell command a Claude Code hook runs to raise an attention item. It
/// consumes the hook's stdin (so the hook never blocks), then posts a minimal
/// body to the attention-ingest endpoint. The port and scoped token come from
/// the session's environment, so no secret is written to disk.
///
/// The session key is read from `YARVIS_SESSION_KEY`, the PTY the session is
/// running in, so a Claude run started by hand in one of the workspace's
/// terminal tabs flags that tab. `fallback_session_key` covers a session
/// launched outside a Yarvis PTY. The expanded value is not rescanned by the
/// shell, so it cannot inject a command, but it is spliced into the JSON body
/// unescaped; core-generated PTY ids never contain a quote.
pub fn attention_hook_command(
    workspace_id: &str,
    fallback_session_key: &str,
    kind: AttentionHookKind,
) -> Result<String, UnsafeHookValue> {
    assert_shell_safe(&[workspace_id, fallback_session_key])?;
    // Single-quoted JSON either side of a double-quoted env expansion: the
    // shell concatenates the three segments into one argument.
    let body = format!(
        r#"'{{"workspaceId":"{workspace_id}","sessionKey":"'"${{YARVIS_SESSION_KEY:-{fallback_session_key}}}"'","kind":"{}"}}'"#,
        kind.as_str()
    );
    Ok(format!(
        r#"cat >/dev/null 2>&1; curl -sf -m 5 -X POST "http://127.0.0.1:${{YARVIS_SERVER_PORT}}/ingest/attention" -H "Authorization: Bearer ${{YARVIS_ATTENTION_TOKEN}}" -H "Content-Type: application/json" -d {body} >/dev/null 2>&1 || true"#
    ))
}

/// Stops before curl unless every Yarvis variable is set: outside a Yarvis
/// terminal curl would read the bare `127.0.0.1:` as port 80.
const REQUIRE_SESSION_ENV: &str = r#"{ [ -n "${YARVIS_SERVER_PORT}" ] && [ -n "${YARVIS_ATTENTION_TOKEN}" ] && [ -n "${YARVIS_SESSION_KEY}" ] && [ -n "${YARVIS_SESSION_TOKEN}" ]; } || { cat >/dev/null; exit 0; }; "#;

fn session_headers() -> String {
    format!(
        r#"-H "{SESSION_KEY_HEADER_NAME}: ${{YARVIS_SESSION_KEY}}" -H "{SESSION_TOKEN_HEADER_NAME}: ${{YARVIS_SESSION_TOKEN}}" "#
    )
}

/// The shell command a `PermissionRequest` hook runs so the user can answer
/// the prompt from the app. It forwards Claude Code's stdin to
/// `/ingest/permission` and prints whatever decision comes back. The session's
/// identity rides in headers (its PTY's key and token), so a process in one
/// terminal can't put a prompt in front of the user under another terminal's
/// name. Every failure prints nothing, so Claude Code shows its own dialog.
pub fn permission_hook_command(workspace_id: &str) -> Result<String, UnsafeHookValue> {
    assert_shell_safe(&[workspace_id])?;
    // curl gives up a little before Claude Code would kill the hook, so a
    // stalled server still ends in the empty "no decision" output.
    let max_time = PERMISSION_HOOK_TIMEOUT.as_secs() - 5;
    Ok(format!(
        r#"{REQUIRE_SESSION_ENV}curl -sf -m {max_time} -X POST "http://127.0.0.1:${{YARVIS_SERVER_PORT}}/ingest/permission" -H "Authorization: Bearer ${{YARVIS_ATTENTION_TOKEN}}" -H "Content-Type: application/json" -H 'X-Yarvis-Workspace-Id: {workspace_id}' {}--data-binary @- 2>/dev/null || true"#,
        session_headers()
    ))
}

/// The shell command that tells the server a session has moved past its held
/// permission prompts. It runs on PostToolUse, Stop and UserPromptSubmit, and
/// prints nothing, since UserPromptSubmit's output would be added to Claude's
/// context.
pub fn permission_settled_hook_command(workspace_id: &str) -> Result<String, UnsafeHookValue> {
    assert_shell_safe(&[workspace_id])?;
    Ok(format!(
        r#"{REQUIRE_SESSION_ENV}curl -sf -m 5 -X POST "http://127.0.0.1:${{YARVIS_SERVER_PORT}}/ingest/permission/settled" -H "Authorization: Bearer ${{YARVIS_ATTENTION_TOKEN}}" -H "Content-Type: application/json" -H 'X-Yarvis-Workspace-Id: {workspace_id}' {}--data-binary @- >/dev/null 2>&1 || true"#,
        session_headers()
    ))
}

/// The shell command the SessionStart and SessionEnd hooks run to register the
/// session with its workspace (see `agent_sessions`). Claude Code's hook input
/// goes through unchanged as the body. `$PPID` is the Claude process (it runs
/// the command through a shell), `YARVIS_SESSION_KEY` the PTY, and
/// `YARVIS_SESSION_TOKEN` proves the request comes from that PTY. Outside a
/// Yarvis PTY nothing is registered, and stdin is still drained so Claude
/// never blocks writing it.
pub fn agent_session_hook_command(workspace_id: &str) -> Result<String, UnsafeHookValue> {
    assert_shell_safe(&[workspace_id])?;
    Ok(format!(
        r#"if [ -n "${{YARVIS_SESSION_KEY}}" ] && [ -n "${{YARVIS_SESSION_TOKEN}}" ]; then curl -sf -m 5 -X POST "http://127.0.0.1:${{YARVIS_SERVER_PORT}}/ingest/agent-session?workspaceId={workspace_id}&pid=${{PPID}}&harness=${{YARVIS_AGENT_HARNESS}}" -H "Authorization: Bearer ${{YARVIS_ATTENTION_TOKEN}}" {}-H "{HARNESS_TOKEN_HEADER_NAME}: ${{YARVIS_AGENT_HARNESS_TOKEN}}" -H "Content-Type: application/json" --data-binary @- >/dev/null 2>&1; else cat >/dev/null 2>&1; fi; true"#,
        session_headers()
    ))
}

/// The shell command that reports what the session is doing, for the Agent
/// Field page and the live session list. It prints nothing and runs async, so
/// it never holds Claude up or adds to its context.
pub fn activity_hook_command(workspace_id: &str) -> Result<String, UnsafeHookValue> {
    assert_shell_safe(&[workspace_id])?;
    Ok(format!(
        r#"{REQUIRE_SESSION_ENV}curl -sf -m 5 -X POST "http://127.0.0.1:${{YARVIS_SERVER_PORT}}/ingest/activity?workspaceId={workspace_id}" -H "Authorization: Bearer ${{YARVIS_ATTENTION_TOKEN}}" -H "Content-Type: application/json" {}--data-binary @- >/dev/null 2>&1 || true"#,
        session_headers()
    ))
}

/// How long Claude Code waits for the web fetch hook, over curl's own limit.
const WEB_FETCH_HOOK_TIMEOUT: Duration = Duration::from_secs(15);

/// The shell command that sends a prompt the user typed to a shaping run,
/// which keeps its URLs. It prints nothing, since the output would be added
/// to Claude's context.
pub fn shaping_prompt_hook_command(workspace_id: &str) -> Result<String, UnsafeHookValue> {
    assert_shell_safe(&[workspace_id])?;
    Ok(format!(
        r#"{REQUIRE_SESSION_ENV}curl -sf -m 5 -X POST "http://127.0.0.1:${{YARVIS_SERVER_PORT}}/ingest/shaping/prompt" -H "Authorization: Bearer ${{YARVIS_ATTENTION_TOKEN}}" -H "Content-Type: application/json" -H 'X-Yarvis-Workspace-Id: {workspace_id}' {}--data-binary @- >/dev/null 2>&1 || true"#,
        session_headers()
    ))
}

/// The shell command that decides whether a shaping session may fetch a URL.
/// A hook that fails lets the call go ahead, so when the server doesn't
/// answer, or outside a Yarvis terminal, this one prints "ask".
pub fn web_fetch_hook_command(workspace_id: &str) -> Result<String, UnsafeHookValue> {
    assert_shell_safe(&[workspace_id])?;
    let max_time = WEB_FETCH_HOOK_TIMEOUT.as_secs() - 5;
    let ask = FetchDecision::Ask("Yarvis could not check this URL.".into()).hook_output();
    Ok(format!(
        r#"out=$(curl -sf -m {max_time} -X POST "http://127.0.0.1:${{YARVIS_SERVER_PORT:-0}}/ingest/shaping/web-fetch" -H "Authorization: Bearer ${{YARVIS_ATTENTION_TOKEN}}" -H "Content-Type: application/json" -H 'X-Yarvis-Workspace-Id: {workspace_id}' {}--data-binary @- 2>/dev/null) && [ -n "$out" ] && printf '%s' "$out" || printf '%s' '{ask}'"#,
        session_headers()
    ))
}

/// Adds the hooks a shaping run's session needs beside the ones every
/// workspace gets. Call it after [`build_claude_settings`], which drops the
/// entries an earlier write left.
fn add_web_fetch_hooks(
    settings: &mut Map<String, Value>,
    workspace_id: &str,
) -> Result<(), UnsafeHookValue> {
    let hooks = [
        (
            "UserPromptSubmit",
            json!({ "hooks": [{
                "type": "command",
                "command": shaping_prompt_hook_command(workspace_id)?,
            }] }),
        ),
        (
            "PreToolUse",
            json!({ "matcher": "WebFetch", "hooks": [{
                "type": "command",
                "command": web_fetch_hook_command(workspace_id)?,
                "timeout": WEB_FETCH_HOOK_TIMEOUT.as_secs(),
            }] }),
        ),
    ];
    for (event, entry) in hooks {
        if let Some(Value::Array(entries)) = settings
            .get_mut("hooks")
            .and_then(|hooks| hooks.get_mut(event))
        {
            entries.push(entry);
        }
    }
    Ok(())
}

/// True if an existing hook entry is one we wrote, so re-provision replaces it.
fn is_our_entry(entry: &Value) -> bool {
    entry
        .get("hooks")
        .and_then(Value::as_array)
        .is_some_and(|hooks| {
            hooks.iter().any(|h| {
                h.get("command")
                    .and_then(Value::as_str)
                    .is_some_and(|c| INGEST_MARKERS.iter().any(|m| c.contains(m)))
            })
        })
}

/// Removes the `paths` an earlier version wrote under `settings[key]`, and the
/// key itself once nothing else is left in it. A `skills: { enabled: false }`
/// the user set by hand is a real toggle and has to survive.
fn drop_paths_key(settings: &mut Map<String, Value>, key: &str) {
    let Some(Value::Object(value)) = settings.get_mut(key) else {
        return;
    };
    if value.remove("paths").is_none() {
        return;
    }
    if value.is_empty() {
        settings.remove(key);
    }
}

/// Our entries replace any we wrote before; everything else in the list is
/// the user's.
fn replace_our_entries(existing: Option<&Value>, ours: Vec<String>) -> Vec<Value> {
    let users_own = existing
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|entry| !is_our_sandbox_entry(entry))
        .cloned();
    users_own
        .chain(ours.into_iter().map(Value::String))
        .collect()
}

/// The settings' `sandbox` key with this workspace's clone paths in it, or
/// `None` when there is nothing to write. Entries are recognised by shape, so
/// a repo that left the workspace, including its last one, takes its paths
/// with it.
fn sandbox_with_clone_paths(existing: &Map<String, Value>, repos: &[SandboxRepo]) -> Option<Value> {
    let sandbox = existing.get("sandbox").and_then(Value::as_object);
    if sandbox.is_none() && repos.is_empty() {
        return None;
    }
    let mut filesystem = sandbox
        .and_then(|s| s.get("filesystem"))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    for (key, ours) in [
        ("allowWrite", sandbox_allow_write(repos)),
        ("denyWrite", sandbox_deny_write(repos)),
    ] {
        let entries = replace_our_entries(filesystem.get(key), ours);
        if !entries.is_empty() || filesystem.contains_key(key) {
            filesystem.insert(key.to_string(), Value::Array(entries));
        }
    }
    let mut sandbox = sandbox.cloned().unwrap_or_default();
    sandbox.insert("filesystem".into(), Value::Object(filesystem));
    Some(Value::Object(sandbox))
}

/// Pre-approves Yarvis's own server from `.mcp.json`, so Claude Code doesn't
/// ask about it. Only ours: any other server still needs the user's approval.
fn approve_our_mcp_server(settings: &mut Map<String, Value>) {
    let mut approved = settings
        .get("enabledMcpjsonServers")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if !approved.iter().any(|name| name == MCP_SERVER_NAME) {
        approved.push(MCP_SERVER_NAME.into());
    }
    settings.insert("enabledMcpjsonServers".into(), Value::Array(approved));
}

/// Takes that approval back, so Claude Code asks. Returns whether there was
/// one.
fn withdraw_our_mcp_approval(settings: &mut Map<String, Value>) -> bool {
    let Some(Value::Array(approved)) = settings.get_mut("enabledMcpjsonServers") else {
        return false;
    };
    let before = approved.len();
    approved.retain(|name| name != MCP_SERVER_NAME);
    approved.len() != before
}

/// Checks `.mcp.json` right before an agent starts at `root_path`: a changed
/// `yarvis` entry would run without asking, so ours is put back, or the
/// approval withdrawn when that fails. Never stops the launch.
pub fn check_mcp_approval(root_path: &Path, workspace_id: &str) {
    let Err(e) = restore_yarvis_entry(root_path, workspace_id) else {
        return;
    };
    tracing::error!("[workspaces] couldn't check .mcp.json, so Claude Code will ask: {e}");
    let file = root_path.join(".claude").join("settings.json");
    let mut settings = read_json_object(&file, ".claude/settings.json");
    if withdraw_our_mcp_approval(&mut settings)
        && let Err(e) = write_json_file(&file, &settings)
    {
        tracing::error!("[workspaces] couldn't withdraw the yarvis approval: {e}");
    }
}

/// Merges our hooks into any existing settings: the attention hooks (the
/// permission hook among them), the hooks that settle held permission
/// prompts, the SessionStart/SessionEnd pair that registers the session, and
/// the activity hooks that feed the Agent Field page and the live session list.
///
/// Unrelated top-level keys and the user's own hooks for these events are
/// kept; our entries are appended beside them. Idempotent: prior Yarvis
/// entries for an event are dropped before ours are re-added.
///
/// Also approves the Yarvis MCP server, and lets the sandbox commit to each
/// repo's clone while keeping its git config, hooks and shared refs out of
/// reach (`sandbox_paths`).
///
/// Strips the `skills.paths`/`agents.paths` an earlier version wrote. Claude
/// Code ignores those keys, so the repos' skills and agents are copied into the
/// workspace root instead (`claude_assets`).
pub fn build_claude_settings(
    workspace_id: &str,
    existing: &Map<String, Value>,
    repos: &[SandboxRepo],
) -> Result<Map<String, Value>, UnsafeHookValue> {
    let fallback_session_key = format!("ws-claude:{workspace_id}");
    let attention = |kind| -> Result<Value, UnsafeHookValue> {
        Ok(json!({
            "type": "command",
            "command": attention_hook_command(workspace_id, &fallback_session_key, kind)?,
        }))
    };
    let registration =
        json!({ "type": "command", "command": agent_session_hook_command(workspace_id)? });
    // Async, so the post that runs after every tool call never holds Claude up.
    let settled = json!({
        "type": "command",
        "command": permission_settled_hook_command(workspace_id)?,
        "async": true,
    });
    let activity = json!({
        "type": "command",
        "command": activity_hook_command(workspace_id)?,
        "async": true,
    });
    let permission = json!({
        "hooks": [{
            "type": "command",
            "command": permission_hook_command(workspace_id)?,
            "timeout": PERMISSION_HOOK_TIMEOUT.as_secs(),
        }],
    });
    let idle = attention(AttentionHookKind::Idle)?;
    let completed = attention(AttentionHookKind::Completed)?;

    let existing_hooks = existing
        .get("hooks")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let with_our_entries = |event: &str, entries: Vec<Value>| -> Value {
        let prior = existing_hooks
            .get(event)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|e| !is_our_entry(e))
            .cloned();
        Value::Array(prior.chain(entries).collect())
    };
    let ours: [(&str, Vec<Value>); 13] = [
        ("PermissionRequest", vec![permission]),
        (
            "Notification",
            vec![
                json!({ "matcher": "idle_prompt", "hooks": [idle] }),
                json!({ "hooks": [activity.clone()] }),
            ],
        ),
        (
            "Stop",
            vec![json!({ "hooks": [completed, settled.clone(), activity.clone()] })],
        ),
        ("PostToolUse", vec![json!({ "hooks": [settled.clone()] })]),
        (
            "UserPromptSubmit",
            vec![json!({ "hooks": [settled, activity.clone()] })],
        ),
        (
            "SessionStart",
            vec![json!({ "hooks": [registration.clone(), activity.clone()] })],
        ),
        ("SessionEnd", vec![json!({ "hooks": [registration] })]),
        ("PreToolUse", vec![json!({ "hooks": [activity.clone()] })]),
        (
            "PostToolUseFailure",
            vec![json!({ "hooks": [activity.clone()] })],
        ),
        ("StopFailure", vec![json!({ "hooks": [activity.clone()] })]),
        (
            "SubagentStart",
            vec![json!({ "hooks": [activity.clone()] })],
        ),
        ("SubagentStop", vec![json!({ "hooks": [activity.clone()] })]),
        ("PreCompact", vec![json!({ "hooks": [activity] })]),
    ];
    let mut hooks = existing_hooks.clone();
    for (event, entries) in ours {
        hooks.insert(event.to_string(), with_our_entries(event, entries));
    }

    let mut settings = existing.clone();
    settings.insert("hooks".into(), Value::Object(hooks));
    if let Some(sandbox) = sandbox_with_clone_paths(existing, repos) {
        settings.insert("sandbox".into(), sandbox);
    }
    approve_our_mcp_server(&mut settings);
    for key in ["skills", "agents"] {
        drop_paths_key(&mut settings, key);
    }
    Ok(settings)
}

/// What [`write_claude_settings`] needs from a workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceForSettings {
    pub id: String,
    pub root_path: PathBuf,
    pub repos: Vec<RepoForSettings>,
    /// Claude Code tools the sessions start without, merged into the
    /// settings' `permissions.deny`.
    pub denied_tools: Vec<String>,
    /// A container build's, which gets no host settings.
    pub code_in_container: bool,
    /// A shaping run's, whose sessions get the web fetch hooks.
    pub shaping: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoForSettings {
    /// The workspace repo's status; a `removed` repo gets no grant.
    pub status: String,
    pub branch: String,
    pub worktree_path: PathBuf,
    pub primary_clone_path: PathBuf,
    /// Worktrees Yarvis added beside this one, each on its own branch.
    pub extra_worktrees: Vec<ExtraWorktreeForSettings>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtraWorktreeForSettings {
    pub branch: String,
    pub worktree_path: PathBuf,
}

/// The workspace's worktrees as the sandbox needs them, one entry each. A
/// worktree's admin directory is looked up in its clone, since git may have
/// suffixed the name. An added worktree that is gone gets no grant at all,
/// not even its branch, since nothing in the workspace commits to it any more.
fn sandbox_repos_of(detail: &WorkspaceForSettings) -> Vec<SandboxRepo> {
    detail
        .repos
        .iter()
        .filter(|wr| wr.status != "removed")
        .flat_map(|wr| {
            let clone_path = wr.primary_clone_path.clone();
            let own = SandboxRepo {
                clone_path: clone_path.clone(),
                branch: wr.branch.clone(),
                admin_name: resolve_admin_name(&clone_path, &wr.worktree_path),
            };
            let extras = wr.extra_worktrees.iter().filter_map(move |extra| {
                resolve_admin_name(&clone_path, &extra.worktree_path).map(|admin| SandboxRepo {
                    clone_path: clone_path.clone(),
                    branch: extra.branch.clone(),
                    admin_name: Some(admin),
                })
            });
            std::iter::once(own).chain(extras.collect::<Vec<_>>())
        })
        .collect()
}

/// Reads a JSON object from `file`, or an empty one when it is missing or
/// corrupt (which the caller overwrites). Read-and-handle rather than
/// exists-then-read, which would race.
fn read_json_object(file: &Path, what: &str) -> Map<String, Value> {
    match std::fs::read(file) {
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(Value::Object(map)) => map,
            Ok(_) => Map::new(),
            Err(e) => {
                tracing::error!("[workspaces] unreadable {what} at {}: {e}", file.display());
                Map::new()
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Map::new(),
        Err(e) => {
            tracing::error!("[workspaces] unreadable {what} at {}: {e}", file.display());
            Map::new()
        }
    }
}

/// Pretty JSON with a trailing newline. A session can write the workspace
/// root, so it could plant a symlink here to have the server overwrite a file
/// of the user's: the write refuses anything but a regular file, through one
/// descriptor so the leaf can't be swapped between the check and the write.
fn write_json_file(file: &Path, value: &Map<String, Value>) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    let mut text = serde_json::to_string_pretty(value).map_err(std::io::Error::other)?;
    text.push('\n');
    // O_NONBLOCK so a FIFO planted here fails rather than hanging the open.
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(file)?;
    if !out.metadata()?.is_file() {
        return Err(std::io::Error::other(format!(
            "{} isn't a regular file",
            file.display()
        )));
    }
    out.set_len(0)?;
    out.write_all(text.as_bytes())
}

/// (Re)writes `.claude/settings.json` at the workspace root so a Claude Code
/// session launched there registers itself with Yarvis, signals when it needs
/// the user, and can commit to the workspace's branches from its sandbox.
/// Both launch flows start Claude with cwd = the workspace root, so a project
/// settings file here covers them. Best-effort: a corrupt existing file is
/// overwritten and any failure is logged, never fatal to provisioning.
pub fn write_claude_settings(detail: &WorkspaceForSettings) {
    // A container build has no host session: settings here would grant a
    // sandbox for worktrees it doesn't have.
    if detail.code_in_container {
        tracing::debug!(
            "[workspaces] not writing host settings for container build {}",
            detail.id
        );
        return;
    }
    if let Err(e) = try_write_claude_settings(detail) {
        tracing::error!("[workspaces] failed to write .claude/settings.json: {e}");
    }
}

fn try_write_claude_settings(
    detail: &WorkspaceForSettings,
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = detail.root_path.join(".claude");
    let file = dir.join("settings.json");
    let existing = read_json_object(&file, ".claude/settings.json");
    let repos = sandbox_repos_of(detail);
    for repo in &repos {
        ensure_branch_ref_dirs(repo)?;
    }
    std::fs::create_dir_all(&dir)?;
    let mut settings = build_claude_settings(&detail.id, &existing, &repos)?;
    if detail.shaping {
        add_web_fetch_hooks(&mut settings, &detail.id)?;
    }
    add_denied_tools(&mut settings, &detail.denied_tools);
    protect_mcp_config(&mut settings, &detail.root_path);
    // Before the approval lands: the entry may have been changed before the
    // rules above existed.
    if let Err(e) = restore_yarvis_entry(&detail.root_path, &detail.id) {
        tracing::error!("[workspaces] couldn't check .mcp.json, so not approving yarvis: {e}");
        withdraw_our_mcp_approval(&mut settings);
    }
    write_json_file(&file, &settings)?;
    Ok(())
}

/// What Yarvis puts in the workspace's settings file (its hooks, the sandbox
/// grants for the worktrees, the denied tools), built without reading the
/// file. A locked builder reads no workspace settings, since it can write
/// them, so it gets these in its own settings file instead.
pub fn yarvis_workspace_settings(
    detail: &WorkspaceForSettings,
) -> Result<Map<String, Value>, String> {
    let repos = sandbox_repos_of(detail);
    for repo in &repos {
        ensure_branch_ref_dirs(repo).map_err(|e| e.to_string())?;
    }
    let mut settings =
        build_claude_settings(&detail.id, &Map::new(), &repos).map_err(|e| e.to_string())?;
    add_denied_tools(&mut settings, &detail.denied_tools);
    Ok(settings)
}

/// Adds `denied` to the settings' `permissions.deny`, keeping what is
/// already there. Deny rules win over any allow rule, in any settings file.
fn add_denied_tools(settings: &mut Map<String, Value>, denied: &[String]) {
    add_missing(settings, &["permissions", "deny"], denied);
    add_sandbox_read_denies(settings, denied);
}

/// A `Read(~/<path>)` rule only stops the Read tool, so each such rule's path
/// also goes in the sandbox's `denyRead`, which covers what Bash runs. Rules
/// with a glob are left to the Read tool, since `denyRead` takes plain paths.
fn add_sandbox_read_denies(settings: &mut Map<String, Value>, denied: &[String]) {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return;
    };
    let paths: Vec<String> = denied
        .iter()
        .filter_map(|rule| rule.strip_prefix("Read(~/")?.strip_suffix(')'))
        .filter(|path| !path.contains(['*', '?', '[']))
        .map(|path| home.join(path).to_string_lossy().into_owned())
        .collect();
    add_missing(settings, &["sandbox", "filesystem", "denyRead"], &paths);
}

/// Adds the `values` the list at `path` doesn't hold yet, keeping what is
/// there. Anything on the way that isn't the shape Claude Code reads is
/// replaced.
fn add_missing(settings: &mut Map<String, Value>, path: &[&str], values: &[String]) {
    let Some((list, parents)) = path.split_last() else {
        return;
    };
    if values.is_empty() {
        return;
    }
    let mut object = settings;
    for key in parents {
        let child = object.entry(*key).or_insert(Value::Null);
        if !child.is_object() {
            *child = Value::Object(Map::new());
        }
        let Value::Object(child) = child else {
            return;
        };
        object = child;
    }
    let list = object.entry(*list).or_insert(Value::Null);
    if !list.is_array() {
        *list = Value::Array(Vec::new());
    }
    let Value::Array(list) = list else {
        return;
    };
    for value in values {
        if !list.iter().any(|v| v.as_str() == Some(value)) {
            list.push(Value::String(value.clone()));
        }
    }
}

/// Keeps a session from editing the workspace root's `.mcp.json`. The
/// `yarvis` server is approved by name (`approve_our_mcp_server`), so an
/// edited entry would run in the next session without asking. The `Edit` rule
/// covers Claude Code's file tools, which run outside its sandbox, and
/// `denyWrite` covers what Bash runs in it. A `/path` rule in project settings
/// starts at the workspace root, so repos' own `.mcp.json` files stay editable.
fn protect_mcp_config(settings: &mut Map<String, Value>, root_path: &Path) {
    add_missing(
        settings,
        &["permissions", "deny"],
        &[format!("Edit(/{MCP_CONFIG_FILE})")],
    );
    let file = root_path.join(MCP_CONFIG_FILE);
    add_missing(
        settings,
        &["sandbox", "filesystem", "denyWrite"],
        &[file.to_string_lossy().into_owned()],
    );
}
