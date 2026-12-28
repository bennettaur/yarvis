//! Tests for workspace activity and the agent-busy reason.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

use uuid::Uuid;
use yarvis_server::features::activity::classify::ClaudeHook;
use yarvis_server::features::attention::service::{
    AttentionCategory, AttentionKind, AttentionSource, NewAttention, create_attention,
};
use yarvis_server::features::cc::{RecentActivity, cc_project_dir_for};
use yarvis_server::features::workspaces::activity::*;
use yarvis_server::features::workspaces::agent_busy::*;

use crate::common::features::Api;

const ROOT: &str = "/Users/me/dev/yarvis-workspaces/fix.the_bug";

struct Home {
    dir: tempfile::TempDir,
}

impl Home {
    fn new() -> Self {
        let home = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        fs::create_dir_all(home.project(ROOT)).unwrap();
        home
    }

    fn path(&self) -> PathBuf {
        self.dir.path().to_path_buf()
    }

    fn project(&self, root: &str) -> PathBuf {
        self.dir
            .path()
            .join("projects")
            .join(cc_project_dir_for(root))
    }

    fn write_session(&self, root: &str, id: &str, body: &str, mtime: Option<SystemTime>) {
        let file = self.project(root).join(format!("{id}.jsonl"));
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, body).unwrap();
        if let Some(mtime) = mtime {
            fs::File::options()
                .write(true)
                .open(&file)
                .unwrap()
                .set_modified(mtime)
                .unwrap();
        }
    }
}

fn line(role: &str, text: &str, minute: u32) -> String {
    let content = if role == "user" {
        serde_json::json!(text)
    } else {
        serde_json::json!([{ "type": "text", "text": text }])
    };
    format!(
        "{}\n",
        serde_json::json!({
            "type": role,
            "timestamp": format!("2026-05-01T10:{minute:02}:00Z"),
            "message": { "role": role, "content": content },
        })
    )
}

fn at(rfc3339: &str) -> SystemTime {
    chrono::DateTime::parse_from_rfc3339(rfc3339)
        .unwrap()
        .into()
}

/// Counts its calls and answers with a fixed recap, keeping what it was given.
#[derive(Clone, Default)]
struct Recapper {
    calls: Arc<AtomicUsize>,
    seen: Arc<std::sync::Mutex<Vec<RecentActivity>>>,
}

impl Recapper {
    fn answering(
        &self,
        answer: &'static str,
    ) -> impl FnOnce(RecentActivity) -> std::future::Ready<Result<String, String>> + Send + 'static
    {
        let calls = self.calls.clone();
        let seen = self.seen.clone();
        move |activity| {
            calls.fetch_add(1, Ordering::SeqCst);
            seen.lock().unwrap().push(activity);
            std::future::ready(Ok(answer.to_string()))
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

const ANSWER: &str = "Adding a login page; the agent finished and opened a PR.";

#[test]
fn encodes_a_path_the_way_claude_code_names_its_project_directories() {
    assert_eq!(
        cc_project_dir_for("/Users/me/dev/yarvis-workspaces/.repos/a_b"),
        "-Users-me-dev-yarvis-workspaces--repos-a-b"
    );
}

#[tokio::test]
async fn recaps_the_newest_session_from_its_prompts_and_last_reply() {
    let home = Home::new();
    home.write_session(
        ROOT,
        "old",
        &line("user", "an older session", 0),
        Some(at("2026-04-01T00:00:00Z")),
    );
    home.write_session(
        ROOT,
        "new",
        &(line("user", "add a login page", 1) + &line("assistant", "Done, PR is open.", 2)),
        None,
    );
    let recapper = Recapper::default();

    let activity = recap_workspace_session_with(&home.path(), ROOT, recapper.answering(ANSWER))
        .await
        .unwrap();

    assert_eq!(
        activity,
        Some(WorkspaceSessionRecap {
            session_id: "new".into(),
            last_activity_at: Some("2026-05-01T10:02:00Z".into()),
            recap: Some(ANSWER.into()),
        })
    );
    let seen = recapper.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    let prompts: Vec<_> = seen[0].prompts.iter().map(|p| p.text.as_str()).collect();
    assert_eq!(prompts, vec!["add a login page"]);
    assert_eq!(
        seen[0].last_reply.as_ref().map(|r| r.text.as_str()),
        Some("Done, PR is open.")
    );
}

#[tokio::test]
async fn reuses_the_recap_until_the_session_changes() {
    let home = Home::new();
    home.write_session(
        ROOT,
        "s1",
        &line("user", "add a login page", 0),
        Some(at("2026-05-01T10:05:00Z")),
    );
    let recapper = Recapper::default();
    for _ in 0..2 {
        recap_workspace_session_with(&home.path(), ROOT, recapper.answering(ANSWER))
            .await
            .unwrap();
    }
    assert_eq!(recapper.calls(), 1);

    home.write_session(
        ROOT,
        "s1",
        &(line("user", "add a login page", 0) + &line("user", "and a logout button", 1)),
        Some(at("2026-05-01T10:06:00Z")),
    );
    recap_workspace_session_with(&home.path(), ROOT, recapper.answering(ANSWER))
        .await
        .unwrap();
    assert_eq!(recapper.calls(), 2);
}

#[tokio::test]
async fn shares_one_model_call_between_asks_made_while_it_runs() {
    let home = Home::new();
    home.write_session(ROOT, "s1", &line("user", "add a login page", 0), None);
    let calls = Arc::new(AtomicUsize::new(0));
    let (finish, finished) = tokio::sync::oneshot::channel::<String>();
    let finished = Arc::new(tokio::sync::Mutex::new(Some(finished)));
    let recapper = || {
        let calls = calls.clone();
        let finished = finished.clone();
        move |_| async move {
            calls.fetch_add(1, Ordering::SeqCst);
            let rx = finished.lock().await.take().unwrap();
            Ok(rx.await.unwrap())
        }
    };

    let path = home.path();
    let first = recap_workspace_session_with(&path, ROOT, recapper());
    let second = recap_workspace_session_with(&path, ROOT, recapper());
    let release = async {
        // Both asks have to reach the cache before the recap finishes.
        tokio::time::sleep(Duration::from_millis(20)).await;
        finish.send("Working on the login page.".into()).unwrap();
    };
    let (first, second, ()) = tokio::join!(first, second, release);

    assert_eq!(
        first.unwrap().unwrap().recap.as_deref(),
        Some("Working on the login page.")
    );
    assert_eq!(
        second.unwrap().unwrap().recap.as_deref(),
        Some("Working on the login page.")
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn tries_again_after_a_failed_recap() {
    let home = Home::new();
    home.write_session(ROOT, "s1", &line("user", "add a login page", 0), None);
    let failed = recap_workspace_session_with(&home.path(), ROOT, |_| async {
        Err("provider down".to_string())
    })
    .await;
    assert_eq!(failed, Err("provider down".into()));
    let retried = recap_workspace_session_with(&home.path(), ROOT, |_| async {
        Ok("Working on the login page.".to_string())
    })
    .await
    .unwrap();
    assert_eq!(
        retried.unwrap().recap.as_deref(),
        Some("Working on the login page.")
    );
}

#[tokio::test]
async fn reports_an_empty_recap_as_none() {
    let home = Home::new();
    home.write_session(ROOT, "s1", &line("user", "add a login page", 0), None);
    let recap = recap_workspace_session_with(&home.path(), ROOT, Recapper::default().answering(""))
        .await
        .unwrap();
    assert_eq!(recap.unwrap().recap, None);
}

#[tokio::test]
async fn skips_the_model_when_nothing_was_typed_yet() {
    let home = Home::new();
    home.write_session(
        ROOT,
        "s1",
        &line("assistant", "Ready when you are.", 0),
        None,
    );
    let recapper = Recapper::default();
    let recap = recap_workspace_session_with(&home.path(), ROOT, recapper.answering(ANSWER))
        .await
        .unwrap();
    assert_eq!(recap.unwrap().recap, None);
    assert_eq!(recapper.calls(), 0);
}

#[tokio::test]
async fn returns_none_when_no_session_ran_at_the_workspace_root() {
    let home = Home::new();
    fs::remove_dir_all(home.project(ROOT)).unwrap();
    let recap =
        recap_workspace_session_with(&home.path(), ROOT, Recapper::default().answering(ANSWER))
            .await
            .unwrap();
    assert_eq!(recap, None);
}

#[tokio::test]
async fn reads_only_the_end_of_a_long_transcript() {
    let home = Home::new();
    // A prompt that only exists past the 4 MB tail must not be picked up, and
    // the cut mid-line must not break parsing of what follows.
    let filler = line("assistant", &"x".repeat(5 * 1024 * 1024), 0);
    home.write_session(
        ROOT,
        "s1",
        &(line("user", "from the start", 0) + &filler + &line("user", "from the end", 9)),
        None,
    );
    let recapper = Recapper::default();
    recap_workspace_session_with(&home.path(), ROOT, recapper.answering(ANSWER))
        .await
        .unwrap();
    let seen = recapper.seen.lock().unwrap();
    let prompts: Vec<_> = seen[0].prompts.iter().map(|p| p.text.as_str()).collect();
    assert_eq!(prompts, vec!["from the end"]);
}

// ---- workspaceAgentBusyReason ----

#[tokio::test]
async fn reads_the_workspaces_hook_items_and_its_roots_transcript() {
    let home = Home::new();
    let mut api = Api::new().await;
    api.state.claude_home = home.path();
    let ws = Uuid::new_v4();
    let root = format!("/tmp/yarvis-busy/{ws}");
    sqlx::query(
        "INSERT INTO workspaces (id, name, slug, status, root_path)
         VALUES ($1, 'Busy', 'busy', 'active', $2)",
    )
    .bind(ws)
    .bind(&root)
    .execute(api.db())
    .await
    .unwrap();
    let busy = || workspace_agent_busy_reason(&api.state, api.db(), ws, &root);
    let hook_item = |kind: AttentionKind| {
        create_attention(
            api.db(),
            NewAttention {
                session_key: Some(format!("ws-claude:{ws}")),
                workspace_id: Some(ws),
                ..NewAttention::new(
                    AttentionSource::ClaudeHook,
                    kind,
                    AttentionCategory::Build,
                    format!("{kind:?}"),
                )
            },
        )
    };

    assert_eq!(busy().await.unwrap(), None);

    home.write_session(&root, "s-1", "{}\n", Some(SystemTime::now()));
    assert_eq!(busy().await.unwrap(), Some(AGENT_WORKING_REASON));

    // The turn ended after the transcript was last written.
    home.write_session(
        &root,
        "s-1",
        "{}\n",
        Some(SystemTime::now() - Duration::from_secs(60)),
    );
    hook_item(AttentionKind::Completed).await.unwrap();
    assert_eq!(busy().await.unwrap(), None);

    hook_item(AttentionKind::Permission).await.unwrap();
    assert_eq!(busy().await.unwrap(), Some(AGENT_PERMISSION_REASON));
}

// ---- /workspaces/agent-activity ----

#[tokio::test]
async fn lists_only_workspaces_whose_running_agent_is_working_or_blocked() {
    let home = Home::new();
    let mut api = Api::new().await;
    api.state.claude_home = home.path();
    let me = i32::try_from(std::process::id()).unwrap();
    // No process has a pid this high, so its registration reads as gone.
    let dead = i32::MAX;

    // name, status, registered session key suffix ("" is the agent tab), pid,
    // and whether its transcript was just written.
    let cases = [
        ("working", "active", "", me, true),
        ("blocked", "active", "", me, false),
        ("idle", "active", "", me, false),
        ("pane-only", "active", "/tab/pane", me, true),
        ("killed", "active", "", dead, true),
        ("archived", "archived", "", me, true),
    ];
    let mut ids = std::collections::HashMap::new();
    for (name, status, suffix, pid, fresh) in cases {
        let ws = Uuid::new_v4();
        let root = format!("/tmp/yarvis-activity/{ws}");
        sqlx::query(
            "INSERT INTO workspaces (id, name, slug, status, root_path)
             VALUES ($1, $2, $2, $3::workspace_status, $4)",
        )
        .bind(ws)
        .bind(name)
        .bind(status)
        .bind(&root)
        .execute(api.db())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO workspace_agent_sessions (workspace_id, session_key, claude_session_id, pid)
             VALUES ($1, $2, $3, $4)",
        )
        .bind(ws)
        .bind(format!("ws-claude:{ws}{suffix}"))
        .bind(Uuid::new_v4().to_string())
        .bind(pid)
        .execute(api.db())
        .await
        .unwrap();
        if fresh {
            home.write_session(&root, "s-1", "{}\n", Some(SystemTime::now()));
        }
        ids.insert(name, ws);
    }
    create_attention(
        api.db(),
        NewAttention {
            session_key: Some(format!("ws-claude:{}", ids["blocked"])),
            workspace_id: Some(ids["blocked"]),
            ..NewAttention::new(
                AttentionSource::ClaudeHook,
                AttentionKind::Permission,
                AttentionCategory::Build,
                "Allow Bash?",
            )
        },
    )
    .await
    .unwrap();

    let (status, body) = api.get("/api/workspaces/agent-activity").await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(
        body,
        serde_json::json!({
            ids["working"].to_string(): "working",
            ids["blocked"].to_string(): "blocked",
        })
    );
    // The poll leaves a dead session's row open for the startup resume sweep.
    let open: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM workspace_agent_sessions WHERE workspace_id = $1 AND ended_at IS NULL",
    )
    .bind(ids["killed"])
    .fetch_one(api.db())
    .await
    .unwrap();
    assert_eq!(open, 1);
}

// ---- /workspaces/live-sessions ----

#[tokio::test]
async fn lists_every_live_session_with_what_it_is_doing() {
    let home = Home::new();
    let mut api = Api::new().await;
    api.state.claude_home = home.path();
    let me = i32::try_from(std::process::id()).unwrap();
    let [alpha, beta, archived] = [(); 3].map(|()| Uuid::new_v4());
    let root = |ws: Uuid| format!("/tmp/yarvis-live/{ws}");
    for (ws, name, status) in [
        (beta, "beta", "active"),
        (alpha, "alpha", "active"),
        (archived, "gone", "archived"),
    ] {
        sqlx::query(
            "INSERT INTO workspaces (id, name, slug, status, root_path)
             VALUES ($1, $2, $2, $3::workspace_status, $4)",
        )
        .bind(ws)
        .bind(name)
        .bind(status)
        .bind(root(ws))
        .execute(api.db())
        .await
        .unwrap();
    }
    for (ws, suffix, session, pid) in [
        (alpha, "", "s-agent", me),
        (alpha, "/tab/pane", "s-pane", me),
        (alpha, "/tab/dead", "s-dead", i32::MAX),
        (beta, "", "s-beta", me),
        (archived, "", "s-gone", me),
    ] {
        sqlx::query(
            "INSERT INTO workspace_agent_sessions (workspace_id, session_key, claude_session_id, pid)
             VALUES ($1, $2, $3, $4)",
        )
        .bind(ws)
        .bind(format!("ws-claude:{ws}{suffix}"))
        .bind(session)
        .bind(pid)
        .execute(api.db())
        .await
        .unwrap();
    }

    let key = format!("ws-claude:{alpha}");
    for hook in [
        serde_json::json!({
            "hook_event_name": "PreToolUse", "session_id": "s-agent", "tool_name": "Bash",
            "tool_input": { "command": "cargo test --token hunter2" },
            "model": "claude-sonnet-5", "context_window": { "context_window_size": 200_000 },
        }),
        serde_json::json!({
            "hook_event_name": "SessionStart", "session_id": "s-pane", "model": "claude-haiku-4-5",
        }),
        serde_json::json!({
            "hook_event_name": "SubagentStart", "session_id": "s-agent",
            "agent_id": "a1", "agent_type": "Explore",
        }),
    ] {
        let hook = ClaudeHook::parse(hook.to_string().as_bytes()).unwrap();
        let suffix = if hook.session_id.as_deref() == Some("s-pane") {
            "/tab/pane"
        } else {
            ""
        };
        api.state
            .activity
            .sessions
            .apply(&format!("{key}{suffix}"), &hook);
    }
    // Longer than the first read of the file's end, so it takes the second.
    let transcript = format!(
        "{}\n{}\n",
        serde_json::json!({
            "type": "assistant",
            "message": { "model": "claude-opus-5-5", "usage": { "input_tokens": 50_000 } },
        }),
        serde_json::json!({ "type": "user", "message": { "content": "x".repeat(300 * 1024) } }),
    );
    home.write_session(&root(alpha), "s-agent", &transcript, None);
    // Only a pending permission prompt blocks: not an answered one, nor a
    // finished turn.
    for (ws, kind, status) in [
        (alpha, AttentionKind::Permission, "resolved"),
        (alpha, AttentionKind::Completed, "pending"),
        (beta, AttentionKind::Permission, "pending"),
    ] {
        create_attention(
            api.db(),
            NewAttention {
                session_key: Some(format!("ws-claude:{ws}")),
                workspace_id: Some(ws),
                ..NewAttention::new(
                    AttentionSource::ClaudeHook,
                    kind,
                    AttentionCategory::Build,
                    "From the session",
                )
            },
        )
        .await
        .unwrap();
        sqlx::query(
            "UPDATE attention_items SET status = $1::attention_status
             WHERE workspace_id = $2 AND kind = $3",
        )
        .bind(status)
        .bind(ws)
        .bind(kind)
        .execute(api.db())
        .await
        .unwrap();
    }

    let (status, body) = api.get("/api/workspaces/live-sessions").await;
    assert_eq!(status, axum::http::StatusCode::OK);
    let bare = |ws: Uuid, name: &str, suffix: &str, session: &str, blocked: bool| {
        serde_json::json!({
            "workspaceId": ws, "workspaceName": name,
            "sessionKey": format!("ws-claude:{ws}{suffix}"), "claudeSessionId": session,
            "blocked": blocked, "work": null, "lastAction": null, "model": null,
            "contextTokens": null, "contextWindow": null, "subagents": [],
        })
    };
    let mut agent = bare(alpha, "alpha", "", "s-agent", false);
    agent["work"] = "testing".into();
    agent["lastAction"] = "Bash cargo".into();
    // The hook's, not the older one in the transcript.
    agent["model"] = "claude-sonnet-5".into();
    agent["contextTokens"] = 50_000.into();
    agent["contextWindow"] = 200_000.into();
    agent["subagents"] = serde_json::json!([{
        "id": "a1", "agentType": "Explore", "work": "research",
        "lastAction": null, "model": null,
    }]);
    let mut pane = bare(alpha, "alpha", "/tab/pane", "s-pane", false);
    pane["work"] = "idle".into();
    pane["model"] = "claude-haiku-4-5".into();
    let beta_session = bare(beta, "beta", "", "s-beta", true);
    assert_eq!(
        body,
        serde_json::json!([agent.clone(), pane.clone(), beta_session])
    );

    let (_, one) = api
        .get(&format!(
            "/api/workspaces/live-sessions?workspaceId={alpha}"
        ))
        .await;
    assert_eq!(one, serde_json::json!([agent, pane]));
    let (status, _) = api
        .get("/api/workspaces/live-sessions?workspaceId=nope")
        .await;
    assert_eq!(status, axum::http::StatusCode::BAD_REQUEST);

    // None of these sessions leads a team. The ones that do are covered with a
    // real tmux in `tests/pty_ws/tmux.rs`.
    let (status, none) = api.get(&format!("/api/workspaces/{alpha}/teammates")).await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(
        none,
        serde_json::json!({ "teammates": [], "tmuxMissing": false })
    );
}
