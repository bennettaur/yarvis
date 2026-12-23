//! Tests for shaping runs: starting one, the requirements doc in its
//! workspace, what ends it, and the checks on its web fetches.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;
use yarvis_git::FakeGitRunner;
use yarvis_server::features::factory::shaping::SHAPING_KICKOFF_INSTRUCTION;
use yarvis_server::features::session_router;
use yarvis_server::features::workspaces::State;

use crate::common::features::Api;
use crate::common::until;
use crate::factory_app_identity::session_token;
use yarvis_git::runner::exit;

/// A public address, so a check needs no DNS.
const PUBLIC: &str = "http://93.184.216.34";

struct Shaping {
    api: Api,
    id: String,
    workspace_id: Uuid,
    root: PathBuf,
    /// What each session was told first.
    started: Arc<Mutex<Vec<Option<String>>>>,
    _workspaces: tempfile::TempDir,
}

/// A started run whose session "launched" and whose workspace is ready.
async fn shaping(pitch: &str) -> Shaping {
    let mut api = Api::new().await;
    let workspaces = tempfile::tempdir().unwrap();
    let started = Arc::new(Mutex::new(Vec::new()));
    let seen = started.clone();
    api.state.workspaces = State::with_root(workspaces.path())
        .with_git(Arc::new(FakeGitRunner::new(|_| exit(1, "offline"))))
        .with_starter(move |request| {
            seen.lock().unwrap().push(request.instruction);
            Box::pin(async { Ok(()) })
        });
    let (status, body) = api
        .call(
            "POST",
            "/api/factory/shaping",
            Some(json!({ "kind": "pitch", "title": "Faster refunds", "pitch": pitch })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let run = &body["run"];
    let workspace_id = Uuid::parse_str(run["workspaceId"].as_str().unwrap()).unwrap();
    let root: String = until("the workspace to be ready", async || {
        sqlx::query_scalar(
            "SELECT root_path FROM workspaces
             WHERE id = $1 AND status = 'active' AND pending_issue_prompt IS NULL",
        )
        .bind(workspace_id)
        .fetch_optional(api.db())
        .await
        .unwrap()
    })
    .await;
    until("the set-up to end", async || {
        (!api.state.workspaces.is_provisioning(workspace_id)).then_some(())
    })
    .await;
    Shaping {
        id: run["id"].as_str().unwrap().to_string(),
        workspace_id,
        root: root.into(),
        started,
        api,
        _workspaces: workspaces,
    }
}

impl Shaping {
    fn path(&self) -> String {
        format!("/api/factory/shaping/{}", self.id)
    }

    async fn detail(&self) -> Value {
        let (status, body) = self.api.get(&self.path()).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }

    fn write_doc(&self, text: &str) {
        std::fs::create_dir_all(self.root.join("docs")).unwrap();
        std::fs::write(self.root.join("docs/requirements.md"), text).unwrap();
    }

    async fn save(&self, content: &str, hash: &Value) -> (StatusCode, Value) {
        self.api
            .call(
                "PUT",
                &format!("{}/doc", self.path()),
                Some(json!({ "content": content, "hash": hash })),
            )
            .await
    }

    /// Posts a hook's input as the terminal `session_key`.
    async fn hook_as(&self, session_key: &str, route: &str, input: Value) -> (StatusCode, Value) {
        let tokens = &self.api.state.session_tokens;
        let request = Request::post(format!("/ingest/shaping/{route}"))
            .header("authorization", format!("Bearer {}", tokens.attention))
            .header("x-yarvis-session-key", session_key)
            .header(
                "x-yarvis-session-token",
                session_token(&tokens.signing_key, session_key),
            )
            .header("x-yarvis-workspace-id", self.workspace_id.to_string())
            .header("content-type", "application/json")
            .body(Body::from(input.to_string()))
            .unwrap();
        let router = session_router(&self.api.state).with_state(self.api.state.clone());
        let response = router.oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn hook(&self, route: &str, input: Value) -> (StatusCode, Value) {
        let key = format!("ws-claude:{}", self.workspace_id);
        self.hook_as(&key, route, input).await
    }

    async fn types(&self, prompt: &str) {
        let (status, _) = self.hook("prompt", json!({ "prompt": prompt })).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
    }

    /// The decision on fetching `url`.
    async fn fetch(&self, url: &str) -> String {
        let input = json!({ "tool_name": "WebFetch", "tool_input": { "url": url } });
        let (status, body) = self.hook("web-fetch", input).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["hookSpecificOutput"]["permissionDecision"]
            .as_str()
            .unwrap()
            .to_string()
    }
}

#[tokio::test]
async fn starts_one_session_in_a_workspace_with_no_repos_on_the_users_words() {
    let run = shaping("Refunds take days. See https://a.test/refunds.").await;
    assert_eq!(
        *run.started.lock().unwrap(),
        [Some(SHAPING_KICKOFF_INSTRUCTION.to_string())]
    );
    let brief = std::fs::read_to_string(run.root.join(".yarvis/brief.md")).unwrap();
    assert!(brief.contains("Refunds take days."));
    let settings = std::fs::read_to_string(run.root.join(".claude/settings.json")).unwrap();
    assert!(settings.contains("/ingest/shaping/web-fetch"));
    let repos: i64 =
        sqlx::query_scalar("SELECT count(*) FROM workspace_repos WHERE workspace_id = $1")
            .bind(run.workspace_id)
            .fetch_one(run.api.db())
            .await
            .unwrap();
    assert_eq!(repos, 0);

    let (_, listed) = run.api.get("/api/factory/shaping").await;
    assert_eq!(listed["runs"][0]["id"], json!(run.id));
    // The page has no use for these.
    assert!(listed["runs"][0].get("rootPath").is_none());
    assert_eq!(
        run.detail().await["doc"],
        json!({ "content": null, "hash": null, "problem": null })
    );
}

#[tokio::test]
async fn refuses_a_run_without_a_title_or_pitch() {
    let api = Api::new().await;
    for body in [
        json!({ "kind": "pitch", "title": " ", "pitch": "x" }),
        json!({ "kind": "pitch", "title": "x", "pitch": " " }),
        json!({ "kind": "other", "title": "x", "pitch": "x" }),
    ] {
        let (status, _) = api.call("POST", "/api/factory/shaping", Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    let made: i64 = sqlx::query_scalar("SELECT count(*) FROM workspaces")
        .fetch_one(api.db())
        .await
        .unwrap();
    assert_eq!(made, 0);
}

#[tokio::test]
async fn an_edit_never_overwrites_a_newer_doc() {
    let run = shaping("x").await;
    run.write_doc("first");
    let hash = run.detail().await["doc"]["hash"].clone();
    assert_eq!(run.save("mine", &hash).await.0, StatusCode::OK);
    assert_eq!(run.detail().await["doc"]["content"], "mine");

    run.write_doc("the session's");
    assert_eq!(run.save("mine again", &hash).await.0, StatusCode::CONFLICT);
    assert_eq!(run.detail().await["doc"]["content"], "the session's");
}

#[tokio::test]
async fn a_doc_linked_from_outside_the_workspace_is_not_shown() {
    let run = shaping("x").await;
    let outside = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(outside.path(), "secret").unwrap();
    std::fs::create_dir_all(run.root.join("docs")).unwrap();
    std::os::unix::fs::symlink(outside.path(), run.root.join("docs/requirements.md")).unwrap();
    let doc = run.detail().await["doc"].clone();
    assert_eq!(doc["content"], Value::Null);
    assert!(doc["problem"].is_string(), "{doc}");
}

#[tokio::test]
async fn finishing_deletes_the_workspace_and_keeps_the_doc() {
    let run = shaping("x").await;
    run.write_doc("# Requirements");
    let hash = run.detail().await["doc"]["hash"].clone();
    let finish = format!("{}/finish", run.path());
    let (status, body) = run.api.call("POST", &finish, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let detail = until("the workspace to be archived", async || {
        let detail = run.detail().await;
        (detail["run"]["workspaceStatus"] == "archived").then_some(detail)
    })
    .await;
    assert_eq!(detail["run"]["status"], "done");
    assert_eq!(
        detail["doc"],
        json!({ "content": "# Requirements", "hash": null, "problem": null })
    );
    assert!(!run.root.exists());

    assert_eq!(run.save("late", &hash).await.0, StatusCode::CONFLICT);
    let (again, _) = run.api.call("POST", &finish, None).await;
    assert_eq!(again, StatusCode::CONFLICT);
}

#[tokio::test]
async fn a_refused_archive_leaves_the_run_open() {
    let run = shaping("x").await;
    run.write_doc("# Requirements");
    let archive = format!("/api/workspaces/{}/archive", run.workspace_id);
    let (_, body) = run
        .api
        .call("POST", &archive, Some(json!({ "force": false })))
        .await;
    let detail = until("the archive to be refused", async || {
        let detail = run.detail().await;
        detail["run"]["workspaceError"]
            .is_string()
            .then_some(detail)
    })
    .await;
    assert_eq!(detail["run"]["status"], "active", "{body}");
    assert!(run.root.join("docs/requirements.md").exists());

    // The folder can go without the archive finishing. The copy still shows.
    std::fs::remove_dir_all(&run.root).unwrap();
    assert_eq!(run.detail().await["doc"]["content"], "# Requirements");
    let finish = format!("{}/finish", run.path());
    assert_eq!(run.api.call("POST", &finish, None).await.0, StatusCode::OK);
    until("the run to finish", async || {
        (run.detail().await["run"]["status"] == "done").then_some(())
    })
    .await;
    assert_eq!(run.detail().await["doc"]["content"], "# Requirements");
}

#[tokio::test]
async fn an_unreadable_doc_is_never_taken_for_a_missing_one() {
    let run = shaping("x").await;
    std::fs::create_dir_all(run.root.join("docs")).unwrap();
    // The link's target is missing, so opening it fails as "not found".
    std::os::unix::fs::symlink("gone.md", run.root.join("docs/requirements.md")).unwrap();
    assert!(run.detail().await["doc"]["problem"].is_string());
    let finish = format!("{}/finish", run.path());
    assert_eq!(run.api.call("POST", &finish, None).await.0, StatusCode::OK);
    until("the archive to fail", async || {
        run.detail().await["run"]["workspaceError"]
            .is_string()
            .then_some(())
    })
    .await;
    assert_eq!(run.detail().await["run"]["status"], "active");
}

#[tokio::test]
async fn a_doc_that_cant_be_kept_stops_the_archive() {
    let run = shaping("x").await;
    run.write_doc("binary\0");
    let finish = format!("{}/finish", run.path());
    assert_eq!(run.api.call("POST", &finish, None).await.0, StatusCode::OK);
    let error = until("the archive to fail", async || {
        run.detail().await["run"]["workspaceError"]
            .as_str()
            .map(str::to_string)
    })
    .await;
    assert!(error.contains("isn't plain text"), "{error}");
    assert_eq!(run.detail().await["run"]["status"], "active");
    assert!(run.root.join("docs/requirements.md").exists());

    // Once the file is fixed, finishing again works.
    run.write_doc("fixed");
    assert_eq!(run.api.call("POST", &finish, None).await.0, StatusCode::OK);
    until("the run to finish", async || {
        (run.detail().await["run"]["status"] == "done").then_some(())
    })
    .await;
    assert_eq!(run.detail().await["doc"]["content"], "fixed");
}

#[tokio::test]
async fn fetches_only_the_exact_urls_the_user_typed_without_asking() {
    let run = shaping(&format!("See {PUBLIC}/pitch.")).await;
    assert_eq!(run.fetch(&format!("{PUBLIC}/pitch")).await, "allow");
    assert_eq!(run.fetch(&format!("{PUBLIC}/typed")).await, "ask");
    run.types(&format!("now read {PUBLIC}/typed, please")).await;
    assert_eq!(run.fetch(&format!("{PUBLIC}/typed#part")).await, "allow");
    assert_eq!(run.fetch(&format!("{PUBLIC}/typed?q=secret")).await, "ask");
    // The first is still there after the second prompt.
    assert_eq!(run.fetch(&format!("{PUBLIC}/pitch")).await, "allow");
}

#[tokio::test]
async fn asks_about_a_typed_url_it_cant_look_up() {
    let run = shaping("x").await;
    // A name this long is refused before any DNS query.
    let url = format!("http://{}.test/", "a".repeat(64));
    run.types(&url).await;
    assert_eq!(run.fetch(&url).await, "ask");
}

#[tokio::test]
async fn refuses_a_private_address_even_when_typed() {
    let run = shaping("x").await;
    for url in [
        "http://localhost:8080/",
        "http://10.1.2.3/",
        "http://169.254.169.254/latest",
        "http://100.64.0.1/",
        "http://[::ffff:127.0.0.1]/",
        "file:///etc/hosts",
    ] {
        run.types(url).await;
        assert_eq!(run.fetch(url).await, "deny", "{url}");
    }
}

#[tokio::test]
async fn another_workspaces_terminal_cant_add_urls_or_ask() {
    let run = shaping("x").await;
    let other = format!("ws-claude:{}", Uuid::new_v4());
    let url = format!("{PUBLIC}/planted");
    let (status, _) = run
        .hook_as(&other, "prompt", json!({ "prompt": url }))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let input = json!({ "tool_input": { "url": url } });
    let (status, _) = run.hook_as(&other, "web-fetch", input).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(run.fetch(&url).await, "ask");
}
