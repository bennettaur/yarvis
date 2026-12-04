//! The in-process `Core` facade, held to what `tests/control_socket.rs`
//! checks of the socket methods it replaces: the two secret writes reach one
//! key each, the harness gate runs on every spawn, and the session methods
//! act on a real `/bin/sh`. The PTY tests open PTYs, which Claude Code's
//! sandbox refuses. `resume_agent_session` is covered where its
//! `ResumeGrant` is built, in `workspaces`.

use std::sync::Arc;

use serde_json::{Value, json};
use yarvis_server::features::core::{Core, CoreError, SpawnAgentSession, SpawnReviewSession};
use yarvis_server::pty::session::{Session, Size};
use yarvis_server::secret_store::SecretBackend;
use yarvis_server::secret_store::memory::MemoryBackend;

use crate::common::pty::{Server, Setup, output_of, serve_with};
use crate::common::until;

const WORKSPACE: &str = "0b6a3f1e-9c1d-4e55-8a5b-2f3c4d5e6f70";

async fn start_with(setup: Setup) -> (Server, Core) {
    let server = serve_with(setup).await;
    let core = Core::new(&server.state);
    (server, core)
}

async fn start() -> (Server, Core) {
    start_with(Setup::default()).await
}

fn refusal(result: Result<(), CoreError>) -> String {
    match result {
        Err(CoreError::Refused(why)) => why,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

/// A store already holding other secrets, so a write that replaced the whole
/// blob instead of its one key would show.
fn seeded() -> (Arc<MemoryBackend>, Value) {
    let blob = json!({
        "anthropic_api_key": "sk-ant",
        "mcpServers": {
            "srv-1": {"headers": {"X-Key": "h1"}},
            "srv-2": {"headers": {"X-Key": "h2"}, "oauth": {"access_token": "old"}},
        },
    });
    (MemoryBackend::holding(&blob.to_string()), blob)
}

fn stored(server: &Server) -> Value {
    serde_json::from_str(&server.secrets.read_root().unwrap().unwrap()).unwrap()
}

#[tokio::test]
async fn save_github_token_writes_only_that_key() {
    let (store, mut expected) = seeded();
    let (server, core) = start_with(Setup {
        secrets: Some(store),
        ..Setup::default()
    })
    .await;
    core.save_github_token("gho_abc123").await.unwrap();
    expected["github_token"] = json!("gho_abc123");
    assert_eq!(stored(&server), expected);

    assert!(core.save_github_token("has space").await.is_err());
    assert_eq!(stored(&server), expected);
}

#[tokio::test]
async fn save_mcp_oauth_writes_one_servers_oauth_subtree() {
    let (store, mut expected) = seeded();
    let (server, core) = start_with(Setup {
        secrets: Some(store),
        ..Setup::default()
    })
    .await;
    core.save_mcp_oauth("srv-1", Some(json!({"access_token": "at"})))
        .await
        .unwrap();
    expected["mcpServers"]["srv-1"]["oauth"] = json!({"access_token": "at"});
    assert_eq!(stored(&server), expected);

    // An id that could reach a sibling key is refused, and nothing changes.
    assert!(
        core.save_mcp_oauth("../github_token", Some(json!({"x": 1})))
            .await
            .is_err()
    );
    // So is a bundle that isn't an object.
    assert!(
        core.save_mcp_oauth("srv-1", Some(json!("at")))
            .await
            .is_err()
    );
    assert_eq!(stored(&server), expected);

    // `None` forgets only that server's bundle.
    core.save_mcp_oauth("srv-2", None).await.unwrap();
    let after = stored(&server);
    assert!(after["mcpServers"]["srv-2"].get("oauth").is_none());
    assert_eq!(
        after["mcpServers"]["srv-2"]["headers"],
        json!({"X-Key": "h2"})
    );
    assert_eq!(
        after["mcpServers"]["srv-1"],
        expected["mcpServers"]["srv-1"]
    );
}

#[tokio::test]
async fn harness_run_env_refuses_a_blank_or_unknown_harness() {
    let (_server, core) = start().await;
    match core.harness_run_env("").await {
        Err(CoreError::Refused(why)) => assert_eq!(why, "invalid harness id"),
        _ => panic!("a blank id must be refused"),
    }
    assert!(core.harness_run_env("nope").await.is_err());
}

fn spawn(harness: Option<&str>, workspace_id: &str) -> SpawnAgentSession {
    SpawnAgentSession {
        workspace_id: workspace_id.into(),
        cwd: "/tmp".into(),
        name: "n".into(),
        remote_control: false,
        instruction: None,
        harness: harness.map(str::to_string),
    }
}

#[tokio::test]
async fn spawn_refuses_a_harness_the_assistant_may_not_start() {
    let (server, core) = start().await;
    let why = refusal(
        core.spawn_agent_session(spawn(Some("nope"), WORKSPACE))
            .await,
    );
    assert_eq!(why, "no agent harness named \"nope\"");

    // A saved harness the user hasn't let the assistant start is refused by
    // the gate. `cat` stands in for the agent, so nothing real launches.
    let yolo = |assistant_may_use: bool| {
        json!({
            "agentHarnesses": [{
                "id": "yolo",
                "name": "Yolo",
                "kind": "claude-code",
                "command": "cat",
                "assistantMayUse": assistant_may_use,
            }],
        })
    };
    let session = format!("ws-claude:{WORKSPACE}");
    server.write_settings(yolo(false));
    let why = refusal(
        core.spawn_agent_session(spawn(Some("yolo"), WORKSPACE))
            .await,
    );
    assert_eq!(
        why,
        "the assistant may not start the \"Yolo\" harness; the user can allow it in Settings"
    );
    assert!(!server.state.pty.exists(&session));

    // The same harness starts once the user allows it, so the gate was the
    // only thing in the way.
    server.write_settings(yolo(true));
    core.spawn_agent_session(spawn(Some("yolo"), WORKSPACE))
        .await
        .unwrap();
    assert!(server.state.pty.exists(&session));
    core.kill_agent_session(WORKSPACE).await.unwrap();

    let why = refusal(core.spawn_agent_session(spawn(None, "a/b")).await);
    assert_eq!(why, "invalid workspaceId");
}

#[tokio::test]
async fn every_session_method_checks_the_workspace_id() {
    let (_server, core) = start().await;
    for bad in ["", "a/b", "../etc", &"a".repeat(65)] {
        assert_eq!(
            refusal(core.kill_agent_session(bad).await),
            "invalid workspaceId"
        );
        assert_eq!(
            refusal(core.kill_review_session(bad).await),
            "invalid workspaceId"
        );
        assert_eq!(
            refusal(core.send_instruction(bad, "hi", &[]).await),
            "invalid workspaceId"
        );
        assert_eq!(
            refusal(core.send_slash_command(bad, "compact", None, &[]).await),
            "invalid workspaceId"
        );
        let review = SpawnReviewSession {
            workspace_id: bad.into(),
            cwd: "/tmp".into(),
            add_dirs: vec![],
            settings: "{}".into(),
            context: String::new(),
            load_repo_config: false,
        };
        assert_eq!(
            refusal(core.spawn_review_session(review).await),
            "invalid workspaceId"
        );
    }
}

/// A plain shell under the agent session's id, standing in for a workspace's
/// agent session.
async fn agent_shell(server: &Server) -> Arc<Session> {
    let pty = server.state.pty.clone();
    let cwd = server.dir.path().to_string_lossy().into_owned();
    tokio::task::spawn_blocking(move || {
        pty.attach_or_spawn(
            &format!("ws-claude:{WORKSPACE}"),
            Size { cols: 80, rows: 24 },
            Some(cwd),
        )
    })
    .await
    .unwrap()
    .unwrap()
}

/// Starts `cat` in the session under a pid it prints first, and returns that
/// pid once `cat` leads the terminal's foreground.
async fn stand_in_agent(session: &Arc<Session>) -> u32 {
    // `exec` keeps the pid it printed, so `cat` leads the foreground under it.
    session
        .write(None, b"sh -c 'echo agent-pid=$$; exec cat'\n".to_vec())
        .await
        .unwrap();
    until("the stand-in agent to start", || {
        let session = session.clone();
        async move {
            // The last match is the output; the echoed command line comes
            // before it.
            let out = output_of(&session);
            let pid = out
                .rsplit("agent-pid=")
                .next()?
                .split_whitespace()
                .next()?
                .parse()
                .ok()?;
            (session.foreground_pid() == Some(pid)).then_some(pid)
        }
    })
    .await
}

#[tokio::test]
async fn send_types_only_at_the_registered_agent() {
    let (server, core) = start().await;
    let session = agent_shell(&server).await;

    // The bare shell holds the prompt, so nothing is typed.
    let why = refusal(core.send_instruction(WORKSPACE, "echo hi", &[]).await);
    assert!(why.contains("not what is reading"), "{why}");

    let pid = stand_in_agent(&session).await;

    // Still refused for a pid that isn't the one in the foreground.
    let why = refusal(
        core.send_instruction(WORKSPACE, "hello there", &[pid + 100_000])
            .await,
    );
    assert!(why.contains("not what is reading"), "{why}");
    let why = refusal(core.send_instruction(WORKSPACE, "!rm -rf /", &[pid]).await);
    assert!(why.contains("may not start with"), "{why}");

    core.send_instruction(WORKSPACE, "hello\nthere", &[pid])
        .await
        .unwrap();
    // `cat` prints the submitted line after the terminal's own echo of it,
    // with the newline turned into a space.
    until("cat to echo the instruction", || {
        let session = session.clone();
        async move { (output_of(&session).matches("hello there").count() >= 2).then_some(()) }
    })
    .await;

    // A slash command off the allowlist is refused; one on it is typed.
    let why = refusal(
        core.send_slash_command(WORKSPACE, "permissions", None, &[pid])
            .await,
    );
    assert!(why.contains("never sends it"), "{why}");
    core.send_slash_command(WORKSPACE, "compact", None, &[pid])
        .await
        .unwrap();
    until("cat to echo the slash command", || {
        let session = session.clone();
        async move { (output_of(&session).matches("/compact").count() >= 2).then_some(()) }
    })
    .await;

    core.kill_agent_session(WORKSPACE).await.unwrap();
    assert!(!server.state.pty.exists(&format!("ws-claude:{WORKSPACE}")));
}

/// A review workspace's Ask Claude session, started and ended through the
/// facade. A fake `claude` prints its arguments and waits for a line.
#[tokio::test]
async fn spawn_review_starts_a_session_and_kill_review_ends_it() {
    let (server, core) = start().await;
    // Real paths, since the core compares the folders as real paths.
    let root = std::fs::canonicalize(server.dir.path()).unwrap();
    let cwd = root.join(".review-sessions").join(WORKSPACE);
    let checkout = root.join(".review").join(WORKSPACE).join("pr1");
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::create_dir_all(&checkout).unwrap();
    let bin = root.join("bin");
    std::fs::create_dir(&bin).unwrap();
    let claude = bin.join("claude");
    std::fs::write(
        &claude,
        "#!/bin/sh\necho \"fake-claude $*\"\nread -r line\n",
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    let id = format!("review-claude:{WORKSPACE}");
    let review = || SpawnReviewSession {
        workspace_id: WORKSPACE.into(),
        cwd: cwd.to_string_lossy().into_owned(),
        add_dirs: vec![checkout.to_string_lossy().into_owned()],
        settings: "{\"disableAllHooks\":true}".into(),
        context: "github/o/r/1 in pr1.".into(),
        load_repo_config: false,
    };

    // The lockdown is made of Claude Code flags, so another agent is refused.
    server.write_settings(json!({ "agentCommand": "cat" }));
    let why = refusal(core.spawn_review_session(review()).await);
    assert!(why.contains("not Claude Code"), "{why}");
    assert!(!server.state.pty.exists(&id));

    server.write_settings(json!({ "agentCommand": claude.to_string_lossy() }));
    core.spawn_review_session(review()).await.unwrap();
    assert!(server.state.pty.exists(&id));

    core.kill_review_session(WORKSPACE).await.unwrap();
    assert!(!server.state.pty.exists(&id));
}
