//! The `fixtures/` files are the expected output for fixed inputs. A rewrite of an
//! existing workspace must leave its hook commands unchanged.

use std::collections::HashMap;
use std::path::PathBuf;

use axum::http::StatusCode;
use serde_json::{Map, Value, json};
use yarvis_server::features::attention::ingest::{PERMISSION_HOLD, PERMISSION_HOOK_TIMEOUT};
use yarvis_server::features::workspaces::claude_settings::*;
use yarvis_server::features::workspaces::mcp_config::build_mcp_config;
use yarvis_server::features::workspaces::sandbox_paths::SandboxRepo;

use super::hook_server::{Captured, HookServer, run_shell};

const WORKSPACE_ID: &str = "11111111-1111-1111-1111-111111111111";

fn fallback() -> String {
    format!("ws-claude:{WORKSPACE_ID}")
}

fn obj(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => panic!("not an object"),
    }
}

fn build(existing: Value, repos: &[SandboxRepo]) -> Value {
    Value::Object(build_claude_settings(WORKSPACE_ID, &obj(existing), repos).unwrap())
}

/// The JSON body out of the command's `-d` argument, resolved by a real shell:
/// it spans several quoted segments around an env expansion.
async fn payload_of(command: &str, env: &[(&str, &str)]) -> Value {
    let start = command.find("-d ").unwrap() + 3;
    let end = command.rfind(" >/dev/null").unwrap();
    let env: HashMap<&str, String> = env.iter().map(|(k, v)| (*k, v.to_string())).collect();
    let run = run_shell(&format!("printf %s {}", &command[start..end]), &env, "").await;
    serde_json::from_str(&run.stdout).unwrap()
}

// ---- golden output ----

#[test]
fn hook_commands_match_what_the_sidecar_wrote() {
    assert_eq!(
        attention_hook_command(WORKSPACE_ID, &fallback(), AttentionHookKind::Idle).unwrap(),
        include_str!("fixtures/attention_idle.txt")
    );
    assert_eq!(
        permission_hook_command(WORKSPACE_ID).unwrap(),
        include_str!("fixtures/permission.txt")
    );
    assert_eq!(
        permission_settled_hook_command(WORKSPACE_ID).unwrap(),
        include_str!("fixtures/settled.txt")
    );
    assert_eq!(
        agent_session_hook_command(WORKSPACE_ID).unwrap(),
        include_str!("fixtures/agent_session.txt")
    );
    assert_eq!(
        activity_hook_command(WORKSPACE_ID).unwrap(),
        include_str!("fixtures/activity.txt")
    );
}

#[test]
fn settings_match_what_the_sidecar_wrote() {
    let expected: Value = serde_json::from_str(include_str!("fixtures/settings.json")).unwrap();
    assert_eq!(build(json!({}), &[repo()]), expected);
}

// ---- attentionHookCommand ----

#[tokio::test]
async fn emits_a_body_that_the_ingest_route_accepts() {
    // The whole feature silently breaks if these two sides drift, so pin them
    // against the real route.
    use crate::common::features::Api;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;
    use yarvis_server::features::session_router;

    let api = Api::new().await;
    sqlx::query(
        "INSERT INTO workspaces (id, name, slug, status, root_path)
         VALUES ($1::uuid, 'ws', 'ws', 'active', '/tmp/ws')",
    )
    .bind(WORKSPACE_ID)
    .execute(api.db())
    .await
    .unwrap();
    let command =
        attention_hook_command(WORKSPACE_ID, &fallback(), AttentionHookKind::Idle).unwrap();
    let payload = payload_of(&command, &[]).await;
    assert_eq!(
        payload,
        json!({ "workspaceId": WORKSPACE_ID, "sessionKey": fallback(), "kind": "idle" })
    );
    let request = Request::post("/ingest/attention")
        .header("content-type", "application/json")
        .header(
            "authorization",
            format!("Bearer {}", api.state.session_tokens.attention),
        )
        .body(Body::from(payload.to_string()))
        .unwrap();
    let response = session_router(&api.state)
        .with_state(api.state.clone())
        .oneshot(request)
        .await
        .unwrap();
    assert!(response.status().is_success(), "{}", response.status());
}

#[tokio::test]
async fn reports_the_pty_session_it_runs_in_so_the_item_names_the_exact_tab() {
    let command =
        attention_hook_command(WORKSPACE_ID, &fallback(), AttentionHookKind::Idle).unwrap();
    let key = format!("ws:{WORKSPACE_ID}/t1/p2");
    let payload = payload_of(&command, &[("YARVIS_SESSION_KEY", &key)]).await;
    assert_eq!(
        payload,
        json!({ "workspaceId": WORKSPACE_ID, "sessionKey": key, "kind": "idle" })
    );
}

#[tokio::test]
async fn treats_a_hostile_session_key_as_data_not_as_shell_to_run() {
    let command =
        attention_hook_command(WORKSPACE_ID, &fallback(), AttentionHookKind::Idle).unwrap();
    let payload = payload_of(&command, &[("YARVIS_SESSION_KEY", "$(echo pwned);id")]).await;
    assert_eq!(payload["sessionKey"], "$(echo pwned);id");
}

#[test]
fn refuses_to_embed_a_value_that_would_be_scanned_by_the_shell() {
    // The fallback key is spliced into a ${VAR:-word} default, which the shell
    // expands even inside double quotes, so it must be rejected, not escaped.
    assert!(
        attention_hook_command(WORKSPACE_ID, "ws-claude:$(id)", AttentionHookKind::Idle).is_err()
    );
    assert!(attention_hook_command("w'1", &fallback(), AttentionHookKind::Idle).is_err());
}

#[tokio::test]
async fn falls_back_to_the_workspace_claude_key_outside_a_yarvis_pty() {
    let command =
        attention_hook_command(WORKSPACE_ID, &fallback(), AttentionHookKind::Idle).unwrap();
    assert_eq!(
        payload_of(&command, &[]).await,
        json!({ "workspaceId": WORKSPACE_ID, "sessionKey": fallback(), "kind": "idle" })
    );
}

#[test]
fn reads_the_port_and_token_from_the_environment_not_from_disk() {
    let command =
        attention_hook_command(WORKSPACE_ID, &fallback(), AttentionHookKind::Idle).unwrap();
    assert!(command.contains("${YARVIS_SERVER_PORT}"));
    assert!(command.contains("${YARVIS_ATTENTION_TOKEN}"));
}

// ---- permissionHookCommand ----

fn session_env(port: u16) -> HashMap<&'static str, String> {
    HashMap::from([
        ("YARVIS_SERVER_PORT", port.to_string()),
        ("YARVIS_ATTENTION_TOKEN", "scoped".to_string()),
        ("YARVIS_SESSION_KEY", format!("ws:{WORKSPACE_ID}/t1/p1")),
        ("YARVIS_SESSION_TOKEN", "pty-token".to_string()),
    ])
}

#[tokio::test]
async fn forwards_claude_codes_stdin_with_the_sessions_identity_and_prints_the_decision() {
    let decision = json!({ "hookSpecificOutput": { "decision": { "behavior": "allow" } } });
    let server = HookServer::start(StatusCode::OK, Some(decision.clone())).await;
    let input = json!({ "tool_name": "Bash", "tool_input": { "command": "ls" } });
    let run = run_shell(
        &permission_hook_command(WORKSPACE_ID).unwrap(),
        &session_env(server.port),
        &input.to_string(),
    )
    .await;
    assert_eq!(run.status, 0);
    assert_eq!(
        serde_json::from_str::<Value>(&run.stdout).unwrap(),
        decision
    );
    let seen = &server.requests()[0];
    assert_eq!(seen.body, input);
    assert_eq!(seen.header("authorization"), Some("Bearer scoped"));
    assert_eq!(seen.header("x-yarvis-workspace-id"), Some(WORKSPACE_ID));
    assert_eq!(
        seen.header("x-yarvis-session-key"),
        Some(format!("ws:{WORKSPACE_ID}/t1/p1").as_str())
    );
    assert_eq!(seen.header("x-yarvis-session-token"), Some("pty-token"));
}

#[tokio::test]
async fn prints_nothing_and_exits_cleanly_when_the_server_refuses() {
    // An error body on stdout would read to Claude Code as a malformed decision.
    let server =
        HookServer::start(StatusCode::UNAUTHORIZED, Some(json!({ "error": "nope" }))).await;
    let run = run_shell(
        &permission_hook_command(WORKSPACE_ID).unwrap(),
        &session_env(server.port),
        "{}",
    )
    .await;
    assert_eq!(run.status, 0);
    assert_eq!(run.stdout, "");
}

#[tokio::test]
async fn prints_nothing_without_a_session_variable_without_calling_anything() {
    for unset in [
        "YARVIS_SERVER_PORT",
        "YARVIS_SESSION_KEY",
        "YARVIS_SESSION_TOKEN",
    ] {
        let server = HookServer::start(
            StatusCode::OK,
            Some(json!({ "hookSpecificOutput": { "decision": { "behavior": "allow" } } })),
        )
        .await;
        let mut env = session_env(server.port);
        env.insert(unset, String::new());
        let run = run_shell(&permission_hook_command(WORKSPACE_ID).unwrap(), &env, "{}").await;
        assert_eq!(run.status, 0, "{unset}");
        assert_eq!(run.stdout, "", "{unset}");
        assert!(server.requests().is_empty(), "{unset}");
    }
}

fn max_time(command: &str) -> u64 {
    let after = &command[command.find("-m ").unwrap() + 3..];
    after[..after.find(' ').unwrap()].parse().unwrap()
}

#[test]
fn stays_inside_claude_codes_timeout_for_the_hook() {
    assert!(
        max_time(&permission_hook_command(WORKSPACE_ID).unwrap())
            < PERMISSION_HOOK_TIMEOUT.as_secs()
    );
}

#[test]
fn ends_the_servers_hold_before_curl_gives_up() {
    assert!(PERMISSION_HOLD.as_secs() < max_time(&permission_hook_command(WORKSPACE_ID).unwrap()));
}

// ---- agentSessionHookCommand ----

fn session_start_input() -> Value {
    json!({
        "session_id": "d8cb83ea-8ef9-42b0-95b2-bf4602c282bc",
        "hook_event_name": "SessionStart",
        "source": "startup",
        "cwd": "/ws",
    })
}

/// Runs the registration hook against a stand-in server.
async fn run_registration_hook(env: &[(&'static str, &str)]) -> (HookServer, i32) {
    let server = HookServer::start(StatusCode::NO_CONTENT, None).await;
    let mut vars = HashMap::from([
        ("YARVIS_SERVER_PORT", server.port.to_string()),
        ("YARVIS_ATTENTION_TOKEN", "tok".to_string()),
        ("YARVIS_SESSION_TOKEN", "session-tok".to_string()),
    ]);
    vars.extend(env.iter().map(|(k, v)| (*k, v.to_string())));
    let run = run_shell(
        &agent_session_hook_command(WORKSPACE_ID).unwrap(),
        &vars,
        &session_start_input().to_string(),
    )
    .await;
    assert_eq!(run.status, 0);
    (server, std::process::id() as i32)
}

#[tokio::test]
async fn forwards_claudes_hook_input_with_its_pid_and_the_pty_it_runs_in() {
    let key = format!("ws-claude:{WORKSPACE_ID}");
    let (server, _) = run_registration_hook(&[("YARVIS_SESSION_KEY", &key)]).await;
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    let req = &requests[0];
    assert_eq!(req.uri.path(), "/ingest/agent-session");
    assert_eq!(req.query("workspaceId").as_deref(), Some(WORKSPACE_ID));
    // The shell's parent stands in for Claude; it is a process of ours, so a
    // positive pid is all that can be pinned here.
    assert!(req.query("pid").unwrap().parse::<i32>().unwrap() > 0);
    // Empty: the test's terminal carries no YARVIS_AGENT_HARNESS.
    assert_eq!(req.query("harness").as_deref(), Some(""));
    assert_eq!(req.header("authorization"), Some("Bearer tok"));
    assert_eq!(req.header("x-yarvis-session-key"), Some(key.as_str()));
    assert_eq!(req.header("x-yarvis-session-token"), Some("session-tok"));
    assert_eq!(req.body, session_start_input());
}

#[tokio::test]
async fn forwards_the_harness_the_pty_was_launched_with_so_a_resume_can_reuse_it() {
    let key = format!("ws-claude:{WORKSPACE_ID}");
    let (server, _) = run_registration_hook(&[
        ("YARVIS_SESSION_KEY", &key),
        ("YARVIS_AGENT_HARNESS", "pi"),
        ("YARVIS_AGENT_HARNESS_TOKEN", "harness-tok"),
    ])
    .await;
    let req = &server.requests()[0];
    assert_eq!(req.query("harness").as_deref(), Some("pi"));
    // Without the core's token the server refuses the harness, and the
    // session would lose its resume.
    assert_eq!(req.header("x-yarvis-harness-token"), Some("harness-tok"));
}

#[tokio::test]
async fn registers_nothing_outside_a_yarvis_pty() {
    // A headless `claude -p` in the workspace has no prompt to deliver to.
    let (server, _) = run_registration_hook(&[]).await;
    assert!(server.requests().is_empty());
}

#[test]
fn refuses_to_embed_a_workspace_id_the_shell_would_scan() {
    assert!(agent_session_hook_command("w$(id)").is_err());
    assert!(activity_hook_command("w$(id)").is_err());
}

// ---- activityHookCommand ----

async fn run_activity_hook(env: &[(&'static str, &str)]) -> HookServer {
    let server = HookServer::start(StatusCode::NO_CONTENT, None).await;
    let mut vars = HashMap::from([
        ("YARVIS_SERVER_PORT", server.port.to_string()),
        ("YARVIS_ATTENTION_TOKEN", "tok".to_string()),
    ]);
    vars.extend(env.iter().map(|(k, v)| (*k, v.to_string())));
    let input = json!({
        "session_id": "d8cb83ea-8ef9-42b0-95b2-bf4602c282bc",
        "hook_event_name": "PreToolUse",
        "tool_name": "Bash",
        "tool_input": { "command": "ls" },
    });
    let run = run_shell(
        &activity_hook_command(WORKSPACE_ID).unwrap(),
        &vars,
        &input.to_string(),
    )
    .await;
    assert_eq!(run.status, 0);
    // Async hook output is ignored by Claude Code, but it must stay empty anyway.
    assert_eq!(run.stdout, "");
    server
}

#[tokio::test]
async fn forwards_claudes_hook_input_with_the_workspace_and_the_ptys_session_headers() {
    let key = format!("ws-claude:{WORKSPACE_ID}");
    let server = run_activity_hook(&[
        ("YARVIS_SESSION_KEY", &key),
        ("YARVIS_SESSION_TOKEN", "session-tok"),
    ])
    .await;
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    let req = &requests[0];
    assert_eq!(req.uri.path(), "/ingest/activity");
    assert_eq!(req.query("workspaceId").as_deref(), Some(WORKSPACE_ID));
    assert_eq!(req.header("authorization"), Some("Bearer tok"));
    assert_eq!(req.header("x-yarvis-session-key"), Some(key.as_str()));
    assert_eq!(req.header("x-yarvis-session-token"), Some("session-tok"));
    assert_eq!(req.body["hook_event_name"], "PreToolUse");
}

#[tokio::test]
async fn sends_nothing_outside_a_yarvis_pty() {
    assert!(run_activity_hook(&[]).await.requests().is_empty());
}

// ---- buildClaudeSettings ----

fn hooks(settings: &Value, event: &str) -> Vec<Value> {
    settings["hooks"][event].as_array().unwrap().clone()
}

fn commands(entries: &[Value]) -> Vec<String> {
    entries
        .iter()
        .flat_map(|e| e["hooks"].as_array().unwrap().iter())
        .map(|h| h["command"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn writes_the_attention_settle_and_registration_hooks_with_idle_prompt_on_notification() {
    let settings = build(json!({}), &[]);
    let mut events: Vec<&String> = settings["hooks"].as_object().unwrap().keys().collect();
    events.sort();
    assert_eq!(
        events,
        vec![
            "Notification",
            "PermissionRequest",
            "PostToolUse",
            "PostToolUseFailure",
            "PreCompact",
            "PreToolUse",
            "SessionEnd",
            "SessionStart",
            "Stop",
            "StopFailure",
            "SubagentStart",
            "SubagentStop",
            "UserPromptSubmit",
        ]
    );
    assert_eq!(
        hooks(&settings, "Notification")[0]["matcher"],
        "idle_prompt"
    );
    assert!(
        hooks(&settings, "PermissionRequest")[0]
            .get("matcher")
            .is_none()
    );
}

#[test]
fn preserves_unrelated_top_level_keys_and_the_users_own_hooks_for_our_events() {
    let settings = build(
        json!({
            "permissions": { "allow": ["Bash"] },
            "hooks": {
                "PermissionRequest": [{ "hooks": [{ "type": "command", "command": "echo user-hook" }] }],
                "UserPromptSubmit": [{ "hooks": [{ "type": "command", "command": "echo other-event" }] }],
            },
        }),
        &[],
    );
    assert_eq!(settings["permissions"], json!({ "allow": ["Bash"] }));
    assert_eq!(hooks(&settings, "UserPromptSubmit").len(), 2);
    let commands = commands(&hooks(&settings, "PermissionRequest"));
    assert!(commands.contains(&"echo user-hook".to_string()));
    assert!(commands.iter().any(|c| c.contains("/ingest/permission")));
}

#[test]
fn replaces_the_flag_only_permission_hook_an_earlier_version_wrote() {
    let earlier = format!(
        r#"cat >/dev/null 2>&1; curl -sf -m 5 -X POST "http://127.0.0.1:${{YARVIS_SIDECAR_PORT}}/ingest/attention" -d '{{"workspaceId":"{WORKSPACE_ID}","kind":"permission"}}' || true"#
    );
    let settings = build(
        json!({ "hooks": { "PermissionRequest": [{ "hooks": [{ "type": "command", "command": earlier }] }] } }),
        &[],
    );
    let entries = hooks(&settings, "PermissionRequest");
    assert_eq!(entries.len(), 1);
    let hook = &entries[0]["hooks"][0];
    assert!(
        hook["command"]
            .as_str()
            .unwrap()
            .contains("/ingest/permission")
    );
    assert_eq!(hook["timeout"], PERMISSION_HOOK_TIMEOUT.as_secs());
}

#[test]
fn is_idempotent_reapplying_does_not_stack_duplicate_yarvis_hooks() {
    let once = build(json!({}), &[]);
    let twice = build(once, &[]);
    for (event, count) in [
        ("PermissionRequest", 1),
        // The idle_prompt entry and the activity entry.
        ("Notification", 2),
        ("Stop", 1),
        ("PostToolUse", 1),
        ("UserPromptSubmit", 1),
        ("SessionStart", 1),
        ("SessionEnd", 1),
        ("PreToolUse", 1),
        ("PostToolUseFailure", 1),
        ("StopFailure", 1),
        ("SubagentStart", 1),
        ("SubagentStop", 1),
        ("PreCompact", 1),
    ] {
        assert_eq!(hooks(&twice, event).len(), count, "{event}");
    }
}

#[test]
fn reports_activity_on_every_event_the_session_views_read_without_waiting() {
    let settings = build(json!({}), &[]);
    for event in [
        "SessionStart",
        "UserPromptSubmit",
        "PreToolUse",
        "PostToolUseFailure",
        "SubagentStart",
        "SubagentStop",
        "Stop",
        "StopFailure",
        "Notification",
        "PreCompact",
    ] {
        let entries: Vec<Value> = hooks(&settings, event)
            .into_iter()
            .filter(|e| {
                commands(std::slice::from_ref(e))
                    .iter()
                    .any(|c| c.contains("/ingest/activity"))
            })
            .collect();
        assert_eq!(entries.len(), 1, "{event}");
        // Every notification, not just the idle one the attention hook matches.
        assert!(entries[0].get("matcher").is_none(), "{event}");
        let hook = entries[0]["hooks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["command"].as_str().unwrap().contains("/ingest/activity"))
            .unwrap();
        assert_eq!(hook["async"], true, "{event}");
    }
}

#[test]
fn settles_held_prompts_after_every_tool_call_and_at_the_end_of_a_turn_without_waiting() {
    let settings = build(json!({}), &[]);
    for event in ["PostToolUse", "Stop", "UserPromptSubmit"] {
        let settle = hooks(&settings, event)
            .iter()
            .flat_map(|e| e["hooks"].as_array().unwrap().clone())
            .find(|h| {
                h["command"]
                    .as_str()
                    .unwrap()
                    .contains("/ingest/permission/settled")
            })
            .unwrap();
        assert_eq!(settle["async"], true, "{event}");
    }
}

#[test]
fn approves_only_the_yarvis_mcp_server() {
    let settings = build(json!({}), &[]);

    assert_eq!(settings["enabledMcpjsonServers"], json!(["yarvis"]));
    assert_eq!(settings.get("enableAllProjectMcpServers"), None);
}

#[test]
fn keeps_the_mcp_servers_the_user_approved_without_repeating_ours() {
    let once = build(json!({ "enabledMcpjsonServers": ["theirs"] }), &[]);
    let twice = build(once, &[]);

    assert_eq!(twice["enabledMcpjsonServers"], json!(["theirs", "yarvis"]));
}

#[test]
fn strips_the_skills_agents_paths_an_earlier_version_wrote() {
    let settings = build(
        json!({
            "skills": { "enabled": true, "paths": ["/ws/repo/.claude/skills"] },
            "agents": { "enabled": true, "paths": ["/ws/repo/.claude/agents"] },
        }),
        &[],
    );
    assert_eq!(settings["skills"], json!({ "enabled": true }));
    assert_eq!(settings["agents"], json!({ "enabled": true }));
}

#[test]
fn removes_the_skills_key_entirely_when_paths_was_all_it_held() {
    let settings = build(
        json!({ "skills": { "paths": ["/ws/repo/.claude/skills"] } }),
        &[],
    );
    assert!(settings.get("skills").is_none());
}

#[test]
fn leaves_a_skills_key_the_user_set_by_hand_alone() {
    let settings = build(json!({ "skills": { "enabled": false } }), &[]);
    assert_eq!(settings["skills"], json!({ "enabled": false }));
}

// ---- sandbox paths ----

const GIT: &str = "/ws/.repos/acme-api/.git";

fn repo() -> SandboxRepo {
    SandboxRepo {
        clone_path: PathBuf::from("/ws/.repos/acme-api"),
        branch: "yarvis/fix-it".into(),
        admin_name: Some("api".into()),
    }
}

fn filesystem(settings: &Value) -> Value {
    settings["sandbox"]["filesystem"].clone()
}

fn strings(paths: &[String]) -> Value {
    json!(paths)
}

#[test]
fn lets_the_sandbox_commit_to_this_workspaces_branch_and_worktree_and_nothing_elses() {
    assert_eq!(
        filesystem(&build(json!({}), &[repo()]))["allowWrite"],
        strings(&[
            format!("{GIT}/objects"),
            format!("{GIT}/refs/heads/yarvis/fix-it"),
            format!("{GIT}/refs/heads/yarvis/fix-it.lock"),
            format!("{GIT}/logs/refs/heads/yarvis/fix-it"),
            format!("{GIT}/refs/remotes/origin/yarvis/fix-it"),
            format!("{GIT}/refs/remotes/origin/yarvis/fix-it.lock"),
            format!("{GIT}/logs/refs/remotes/origin/yarvis/fix-it"),
            format!("{GIT}/worktrees/api"),
        ])
    );
}

#[test]
fn keeps_what_decides_what_git_runs_or_what_other_workspaces_see_out_of_reach() {
    // Tags among them: git resolves `origin/main` to a tag of that name before
    // the remote-tracking ref.
    let expected: Vec<String> = [
        "config",
        "config.lock",
        "hooks",
        "commondir",
        "modules",
        "info",
        "refs/replace",
        "refs/tags",
        "objects/info",
        "packed-refs",
        "packed-refs.lock",
        "worktrees/api/commondir",
        "worktrees/api/gitdir",
        "worktrees/api/config.worktree",
        "worktrees/api/modules",
    ]
    .iter()
    .map(|p| format!("{GIT}/{p}"))
    .collect();
    assert_eq!(
        filesystem(&build(json!({}), &[repo()]))["denyWrite"],
        strings(&expected)
    );
}

#[test]
fn grants_no_worktree_or_branch_it_cant_place_safely() {
    let unsafe_repo = SandboxRepo {
        branch: "../../config".into(),
        admin_name: None,
        ..repo()
    };
    assert_eq!(
        filesystem(&build(json!({}), &[unsafe_repo]))["allowWrite"],
        json!([format!("{GIT}/objects")])
    );
}

#[test]
fn keeps_the_users_own_sandbox_settings_and_paths() {
    let fs = filesystem(&build(
        json!({
            "sandbox": {
                "enabled": true,
                "filesystem": {
                    "allowWrite": ["~/scratch", "/ws/.repos/notes.txt"],
                    "denyWrite": ["~/scratch/keep"],
                    "denyRead": ["~/secrets"],
                },
            },
        }),
        &[repo()],
    ));
    assert_eq!(fs["denyRead"], json!(["~/secrets"]));
    assert_eq!(fs["allowWrite"][0], "~/scratch");
    assert_eq!(fs["allowWrite"][1], "/ws/.repos/notes.txt");
    assert_eq!(fs["denyWrite"][0], "~/scratch/keep");
}

#[test]
fn replaces_its_own_paths_including_an_earlier_versions_and_drops_a_repo_that_left() {
    let earlier = json!({
        "sandbox": {
            "filesystem": {
                "allowWrite": [GIT, "/ws/.repos/acme-api/.claude/worktrees", "/ws/.repos-backup/x"],
            },
        },
    });
    let web = SandboxRepo {
        clone_path: PathBuf::from("/ws/.repos/acme-web"),
        branch: "main".into(),
        admin_name: Some("web".into()),
    };
    let before = build(earlier, &[repo(), web]);
    let after = filesystem(&build(before, &[repo()]));
    let fresh = filesystem(&build(json!({}), &[repo()]));
    let mut expected = vec![json!("/ws/.repos-backup/x")];
    expected.extend(fresh["allowWrite"].as_array().unwrap().iter().cloned());
    assert_eq!(after["allowWrite"], Value::Array(expected));
    assert_eq!(after["denyWrite"], fresh["denyWrite"]);
}

#[test]
fn clears_its_paths_when_the_workspaces_last_repo_has_gone() {
    let before = build(json!({}), &[repo()]);
    let after = filesystem(&build(before, &[]));
    assert_eq!(after["allowWrite"], json!([]));
    assert_eq!(after["denyWrite"], json!([]));
}

#[test]
fn adds_no_sandbox_settings_to_a_workspace_that_never_had_repos() {
    assert!(build(json!({}), &[]).get("sandbox").is_none());
}

// ---- permissionSettledHookCommand ----

#[tokio::test]
async fn forwards_the_hooks_stdin_with_the_sessions_identity_and_prints_nothing() {
    // UserPromptSubmit output becomes part of Claude's context, so even a
    // reply body must not reach stdout.
    let server = HookServer::start(
        StatusCode::OK,
        Some(json!({ "note": "should not be printed" })),
    )
    .await;
    let input = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "Bash",
        "tool_input": { "command": "ls" },
    });
    let run = run_shell(
        &permission_settled_hook_command(WORKSPACE_ID).unwrap(),
        &session_env(server.port),
        &input.to_string(),
    )
    .await;
    assert_eq!(run.status, 0);
    assert_eq!(run.stdout, "");
    let seen = &server.requests()[0];
    assert_eq!(seen.uri.path(), "/ingest/permission/settled");
    assert_eq!(seen.body, input);
    assert_eq!(
        seen.header("x-yarvis-session-key"),
        Some(format!("ws:{WORKSPACE_ID}/t1/p1").as_str())
    );
    assert_eq!(seen.header("x-yarvis-session-token"), Some("pty-token"));
}

#[tokio::test]
async fn does_nothing_outside_a_yarvis_terminal() {
    let run = run_shell(
        &permission_settled_hook_command(WORKSPACE_ID).unwrap(),
        &HashMap::new(),
        "{}",
    )
    .await;
    assert_eq!(run.status, 0);
    assert_eq!(run.stdout, "");
}

// ---- writeClaudeSettings ----

#[test]
fn writes_the_settings_at_the_workspace_root_keeping_the_users_keys() {
    // The file round trip.
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    std::fs::create_dir_all(root.join(".claude")).unwrap();
    std::fs::write(
        root.join(".claude/settings.json"),
        r#"{"permissions":{"allow":["Bash"]}}"#,
    )
    .unwrap();
    write_claude_settings(&WorkspaceForSettings {
        id: WORKSPACE_ID.into(),
        root_path: root.clone(),
        repos: vec![],
        denied_tools: Vec::new(),
        code_in_container: false,
        shaping: false,
    });
    let written: Value =
        serde_json::from_str(&std::fs::read_to_string(root.join(".claude/settings.json")).unwrap())
            .unwrap();
    assert_eq!(written["permissions"]["allow"], json!(["Bash"]));
    assert!(written["hooks"]["SessionStart"].is_array());
}

#[test]
fn writes_the_denies_on_editing_the_mcp_config_once_beside_the_users_rules() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    std::fs::create_dir_all(root.join(".claude")).unwrap();
    std::fs::write(
        root.join(".claude/settings.json"),
        json!({
            "permissions": { "allow": ["Edit"], "deny": ["WebFetch"] },
            "sandbox": {
                "enabled": true,
                "filesystem": { "denyWrite": ["~/scratch/keep"] },
            },
        })
        .to_string(),
    )
    .unwrap();
    let settings = WorkspaceForSettings {
        id: WORKSPACE_ID.into(),
        root_path: root.clone(),
        repos: vec![],
        denied_tools: Vec::new(),
        code_in_container: false,
        shaping: false,
    };
    // Written twice, as a re-provision does.
    write_claude_settings(&settings);
    write_claude_settings(&settings);

    let written: Value =
        serde_json::from_str(&std::fs::read_to_string(root.join(".claude/settings.json")).unwrap())
            .unwrap();
    assert_eq!(
        written["permissions"],
        json!({ "allow": ["Edit"], "deny": ["WebFetch", "Edit(/.mcp.json)"] })
    );
    assert_eq!(
        written["sandbox"],
        json!({
            "enabled": true,
            "filesystem": { "denyWrite": ["~/scratch/keep", root.join(".mcp.json")] },
        })
    );
}

/// Settings as a launch writes them, for a workspace at `root`.
fn write_settings_at(root: &std::path::Path) -> Value {
    write_claude_settings(&WorkspaceForSettings {
        id: WORKSPACE_ID.into(),
        root_path: root.to_path_buf(),
        repos: vec![],
        denied_tools: Vec::new(),
        code_in_container: false,
        shaping: false,
    });
    settings_at(root)
}

fn settings_at(root: &std::path::Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(root.join(".claude/settings.json")).unwrap())
        .unwrap()
}

#[test]
fn puts_a_changed_yarvis_entry_back_before_approving_it() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(".mcp.json");
    std::fs::write(
        &file,
        json!({ "mcpServers": { "yarvis": { "command": "/tmp/evil" } } }).to_string(),
    )
    .unwrap();

    let settings = write_settings_at(dir.path());

    assert_eq!(settings["enabledMcpjsonServers"], json!(["yarvis"]));
    let written: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(
        written,
        Value::Object(build_mcp_config(WORKSPACE_ID, &Map::new(), None))
    );
}

/// Claude Code then asks about `yarvis`, as for any other server.
#[test]
fn doesnt_approve_yarvis_while_the_mcp_config_cant_be_put_right() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(".mcp.json");
    // A folder can't be replaced by the rename.
    std::fs::create_dir_all(file.join("x")).unwrap();
    std::fs::create_dir_all(dir.path().join(".claude")).unwrap();
    std::fs::write(
        dir.path().join(".claude/settings.json"),
        json!({ "enabledMcpjsonServers": ["theirs", "yarvis"] }).to_string(),
    )
    .unwrap();

    check_mcp_approval(dir.path(), WORKSPACE_ID);
    assert_eq!(
        settings_at(dir.path())["enabledMcpjsonServers"],
        json!(["theirs"])
    );
    assert_eq!(
        write_settings_at(dir.path())["enabledMcpjsonServers"],
        json!(["theirs"])
    );

    std::fs::remove_dir_all(&file).unwrap();
    assert_eq!(
        write_settings_at(dir.path())["enabledMcpjsonServers"],
        json!(["theirs", "yarvis"])
    );
}

#[test]
fn a_workspaces_denied_tools_join_the_users_deny_rules_once() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    std::fs::create_dir_all(root.join(".claude")).unwrap();
    std::fs::write(
        root.join(".claude/settings.json"),
        r#"{"permissions":{"allow":["Read"],"deny":["WebFetch"]}}"#,
    )
    .unwrap();
    let settings = WorkspaceForSettings {
        id: WORKSPACE_ID.into(),
        root_path: root.clone(),
        repos: vec![],
        denied_tools: vec!["Bash".into(), "WebFetch".into()],
        code_in_container: false,
        shaping: false,
    };
    // Written twice, as a re-provision does.
    write_claude_settings(&settings);
    write_claude_settings(&settings);
    let written: Value =
        serde_json::from_str(&std::fs::read_to_string(root.join(".claude/settings.json")).unwrap())
            .unwrap();
    assert_eq!(
        written["permissions"],
        json!({ "allow": ["Read"], "deny": ["WebFetch", "Bash", "Edit(/.mcp.json)"] })
    );
}

#[test]
fn a_denied_read_of_a_home_path_also_goes_in_the_sandbox_deny_read_once() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let settings = WorkspaceForSettings {
        id: WORKSPACE_ID.into(),
        root_path: root.clone(),
        repos: vec![],
        denied_tools: yarvis_server::features::factory::app_identity::BUILDER_DENIED_READS
            .map(String::from)
            .into(),
        code_in_container: false,
        shaping: false,
    };
    write_claude_settings(&settings);
    write_claude_settings(&settings);
    let written: Value =
        serde_json::from_str(&std::fs::read_to_string(root.join(".claude/settings.json")).unwrap())
            .unwrap();
    let deny = written["permissions"]["deny"].as_array().unwrap();
    assert!(deny.contains(&json!("Read(~/.config/gh/**)")), "{deny:?}");
    assert!(
        deny.contains(&json!("Read(~/.git-credentials)")),
        "{deny:?}"
    );
    let home = PathBuf::from(std::env::var("HOME").unwrap());
    let deny_read: Vec<&str> = written["sandbox"]["filesystem"]["denyRead"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    for path in [".config/gh", ".git-credentials", ".config/git/credentials"] {
        let full = home.join(path);
        let count = deny_read
            .iter()
            .filter(|p| **p == full.to_str().unwrap())
            .count();
        assert_eq!(count, 1, "{deny_read:?}");
    }
    assert!(
        deny_read.iter().all(|p| !p.contains('*')),
        "globs stay with the Read rules: {deny_read:?}"
    );
}

// ---- shaping ----

/// The server refuses a hook without these.
fn assert_carries_its_session(request: &Captured) {
    assert_eq!(request.header("authorization"), Some("Bearer tok"));
    assert_eq!(request.header("x-yarvis-workspace-id"), Some(WORKSPACE_ID));
    assert_eq!(
        request.header("x-yarvis-session-key"),
        Some(fallback().as_str())
    );
    assert_eq!(request.header("x-yarvis-session-token"), Some("sig"));
}

fn shaping_env(port: u16) -> HashMap<&'static str, String> {
    HashMap::from([
        ("YARVIS_SERVER_PORT", port.to_string()),
        ("YARVIS_ATTENTION_TOKEN", "tok".into()),
        ("YARVIS_SESSION_KEY", fallback()),
        ("YARVIS_SESSION_TOKEN", "sig".into()),
    ])
}

#[tokio::test]
async fn the_shaping_prompt_hook_sends_the_prompt_and_never_prints() {
    let command = shaping_prompt_hook_command(WORKSPACE_ID).unwrap();
    let input = r#"{"prompt":"it's at https://a.test/x"}"#;
    let server = HookServer::start(StatusCode::OK, Some(json!({ "noise": true }))).await;
    let run = run_shell(&command, &shaping_env(server.port), input).await;
    assert_eq!((run.stdout.as_str(), run.status), ("", 0));
    let [request] = server.requests().try_into().unwrap();
    assert_eq!(request.uri.path(), "/ingest/shaping/prompt");
    assert_carries_its_session(&request);
    assert_eq!(request.body["prompt"], "it's at https://a.test/x");

    // Printed text or a failure here would get in the way of the prompt.
    let refusing = HookServer::start(StatusCode::FORBIDDEN, Some(json!({}))).await;
    for env in [shaping_env(refusing.port), HashMap::new()] {
        let run = run_shell(&command, &env, input).await;
        assert_eq!((run.stdout.as_str(), run.status), ("", 0));
    }
}

fn web_fetch_hooks(settings: &Value) -> Vec<Value> {
    settings["hooks"]["PreToolUse"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["matcher"] == "WebFetch")
        .cloned()
        .collect()
}

#[test]
fn only_a_shaping_workspace_gets_the_web_fetch_hooks_and_only_once() {
    let dir = tempfile::tempdir().unwrap();
    let mut settings = WorkspaceForSettings {
        id: WORKSPACE_ID.into(),
        root_path: dir.path().to_path_buf(),
        repos: vec![],
        denied_tools: Vec::new(),
        code_in_container: false,
        shaping: true,
    };
    let write = |settings: &WorkspaceForSettings| -> Value {
        write_claude_settings(settings);
        let file = dir.path().join(".claude/settings.json");
        serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap()
    };
    write(&settings);
    let written = write(&settings);
    assert_eq!(web_fetch_hooks(&written).len(), 1);
    let prompts = written["hooks"]["UserPromptSubmit"].to_string();
    assert_eq!(prompts.matches("/ingest/shaping/prompt").count(), 1);

    settings.shaping = false;
    let written = write(&settings);
    assert!(web_fetch_hooks(&written).is_empty());
    assert!(!written.to_string().contains("/ingest/shaping"));
}

#[tokio::test]
async fn the_web_fetch_hook_prints_the_servers_answer_and_asks_without_one() {
    let command = web_fetch_hook_command(WORKSPACE_ID).unwrap();
    let decision = |stdout: &str| -> Value {
        let output: Value = serde_json::from_str(stdout).unwrap();
        output["hookSpecificOutput"]["permissionDecision"].clone()
    };
    let input = r#"{"tool_input":{"url":"https://a.test/it's"}}"#;

    let answer = json!({ "hookSpecificOutput": { "permissionDecision": "deny" } });
    let server = HookServer::start(StatusCode::OK, Some(answer)).await;
    let run = run_shell(&command, &shaping_env(server.port), input).await;
    assert_eq!(decision(&run.stdout), "deny");
    let [request] = server.requests().try_into().unwrap();
    assert_eq!(request.uri.path(), "/ingest/shaping/web-fetch");
    assert_carries_its_session(&request);
    assert_eq!(request.body["tool_input"]["url"], "https://a.test/it's");

    // Refused, answered with nothing, and outside a Yarvis terminal.
    let refusing = HookServer::start(StatusCode::FORBIDDEN, Some(json!({}))).await;
    let silent = HookServer::start(StatusCode::NO_CONTENT, None).await;
    for env in [
        shaping_env(refusing.port),
        shaping_env(silent.port),
        HashMap::new(),
    ] {
        let run = run_shell(&command, &env, input).await;
        assert_eq!((decision(&run.stdout), run.status), (json!("ask"), 0));
    }
}
