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
use yarvis_server::features::factory::engine::tick;
use yarvis_server::features::factory::shaping::SHAPING_KICKOFF_INSTRUCTION;
use yarvis_server::features::session_router;
use yarvis_server::features::workspaces::State;

use crate::common::features::Api;
use crate::common::until;
use crate::factory::{add_repo_named, no_background_ticks};
use crate::factory_app_identity::session_token;
use yarvis_git::runner::exit;

/// A public address, so a check needs no DNS.
const PUBLIC: &str = "http://93.184.216.34";

pub(crate) struct Shaping {
    pub(crate) api: Api,
    pub(crate) id: String,
    workspace_id: Uuid,
    root: PathBuf,
    /// What each session was told first.
    started: Arc<Mutex<Vec<Option<String>>>>,
    pub(crate) _workspaces: tempfile::TempDir,
}

/// A started run whose session "launched" and whose workspace is ready.
async fn shaping(pitch: &str) -> Shaping {
    let git = FakeGitRunner::new(|args| {
        let reachable = args.first().is_some_and(|a| a == "ls-remote")
            && !args.iter().any(|a| a.contains("missing"));
        if reachable {
            exit(0, "")
        } else {
            exit(1, "offline")
        }
    });
    shaping_on(Api::new().await, git, pitch).await
}

/// [`shaping`] on `api`, with `git` answering every workspace's git.
pub(crate) async fn shaping_on(mut api: Api, git: FakeGitRunner, pitch: &str) -> Shaping {
    no_background_ticks(&mut api);
    let workspaces = tempfile::tempdir().unwrap();
    let started = Arc::new(Mutex::new(Vec::new()));
    let seen = started.clone();
    api.state.workspaces = State::with_root(workspaces.path())
        .with_git(Arc::new(git))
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

    pub(crate) fn write_doc(&self, text: &str) {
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
async fn finishing_twice_right_after_a_refused_archive_archives_once() {
    let run = shaping("x").await;
    run.write_doc("# Requirements");
    // Holds the refused archive at raising its alert, after it saved why.
    let mut held = run.api.db().begin().await.unwrap();
    sqlx::query("LOCK TABLE attention_items IN EXCLUSIVE MODE")
        .execute(&mut *held)
        .await
        .unwrap();
    let archive = format!("/api/workspaces/{}/archive", run.workspace_id);
    let body = Some(json!({ "force": false }));
    run.api.call("POST", &archive, body).await;
    until("the archive to be refused", async || {
        run.detail().await["run"]["workspaceError"]
            .is_string()
            .then_some(())
    })
    .await;

    let finish = format!("{}/finish", run.path());
    let release = async {
        // Long enough for a finish that doesn't wait to have answered.
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        held.rollback().await.unwrap();
    };
    let (first, second, ()) = tokio::join!(
        run.api.call("POST", &finish, None),
        run.api.call("POST", &finish, None),
        release
    );
    for (status, body) in [first, second] {
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    until("the run to finish", async || {
        (run.detail().await["run"]["status"] == "done").then_some(())
    })
    .await;
    let archived = until("the archive to be logged", async || {
        let events: i64 =
            sqlx::query_scalar("SELECT count(*) FROM events WHERE type = 'workspace.archived'")
                .fetch_one(run.api.db())
                .await
                .unwrap();
        (events > 0).then_some(events)
    })
    .await;
    assert_eq!(archived, 1);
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

fn plan(repos: Value) -> String {
    json!({ "title": "Faster refunds", "repos": repos }).to_string()
}

const WIDGET: &str = "git@github.com:acme/widget.git";

impl Shaping {
    fn write_plan(&self, text: &str) {
        std::fs::create_dir_all(self.root.join("docs")).unwrap();
        std::fs::write(self.root.join("docs/plan.json"), text).unwrap();
    }

    pub(crate) async fn plan(&self) -> Value {
        let (status, body) = self.api.get(&format!("{}/plan", self.path())).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }

    /// Accepts version `hash` for `repos` on `line`.
    pub(crate) async fn accept(
        &self,
        hash: &Value,
        line: &str,
        repos: Value,
    ) -> (StatusCode, Value) {
        self.api
            .call(
                "POST",
                &format!("{}/accept", self.path()),
                Some(json!({
                    "hash": hash,
                    "title": "Faster refunds",
                    "lineId": line,
                    "repos": repos,
                })),
            )
            .await
    }

    /// Accepts the version there now, on the built-in line.
    async fn accept_now(&self, repos: Value) -> (StatusCode, Value) {
        let hash = self.plan().await["hash"].clone();
        self.accept(&hash, "_default", repos).await
    }

    async fn counts(&self) -> (i64, i64) {
        sqlx::query_as("SELECT (SELECT count(*) FROM repos), (SELECT count(*) FROM factory_runs)")
            .fetch_one(self.api.db())
            .await
            .unwrap()
    }
}

fn repo_plan(clone_url: &str) -> Value {
    json!({
        "cloneUrl": clone_url,
        "criteria": ["Refunds post the same day"],
        "buildAndTest": " bun test ",
        "tooling": "",
    })
}

/// A repo's part with no build notes, as the page sends for a repo Yarvis has.
fn plain_plan(clone_url: &str) -> Value {
    json!({ "cloneUrl": clone_url, "criteria": ["Refunds post the same day"] })
}

#[tokio::test]
async fn accepting_a_plan_registers_new_repos_and_queues_one_run_with_a_ticket_for_each() {
    let shaping = shaping("Refunds take days.").await;
    let known = add_repo_named(&shaping.api, "api").await;
    let api_url = "https://github.com/Acme/api";
    shaping.write_doc("# Problem\nRefunds are slow.");
    shaping.write_plan(&plan(json!([repo_plan(WIDGET), repo_plan(api_url)])));

    let review = shaping.plan().await;
    assert_eq!(review["doc"], "# Problem\nRefunds are slow.");
    assert_eq!(review["repos"][0]["registered"], Value::Null);
    assert_eq!(review["repos"][1]["registered"], "acme/api");
    assert_eq!(review["problem"], Value::Null);

    let (status, body) = shaping
        .accept(
            &review["hash"],
            "_default",
            json!([repo_plan(WIDGET), plain_plan(api_url)]),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["builds"].as_array().unwrap().len(), 2, "{body}");
    assert_eq!(body["builds"][0]["id"], body["builds"][1]["id"], "{body}");
    assert_eq!(shaping.counts().await, (2, 1));
    assert_eq!(shaping.detail().await["builds"], body["builds"]);

    let (id, playbooks): (Uuid, Value) =
        sqlx::query_as("SELECT id, playbooks FROM repos WHERE owner = 'acme' AND repo = 'widget'")
            .fetch_one(shaping.api.db())
            .await
            .unwrap();
    assert_eq!(playbooks, json!({ "buildAndTest": "bun test" }));
    // A registered repo keeps its own settings.
    let kept: Value = sqlx::query_scalar("SELECT playbooks FROM repos WHERE id = $1")
        .bind(known)
        .fetch_one(shaping.api.db())
        .await
        .unwrap();
    assert_eq!(kept, json!({}));

    let (body, criteria, accepted, line): (String, Value, bool, Value) = sqlx::query_as(
        "SELECT f.source_body, t.criteria, f.criteria_accepted, f.line_config
         FROM factory_tickets t JOIN factory_runs f ON f.id = t.run_id
         WHERE t.repo_id = $1 AND f.status = 'queued'",
    )
    .bind(id)
    .fetch_one(shaping.api.db())
    .await
    .unwrap();
    assert_eq!(body, "# Problem\nRefunds are slow.");
    assert_eq!(criteria, json!(["Refunds post the same day"]));
    assert!(accepted);
    assert_eq!(line["id"], "_default");
    assert_eq!(line["gateA"], "ask");
    assert_eq!(line["merge"], "ask");
}

#[tokio::test]
async fn a_plan_the_session_changed_since_it_was_reviewed_is_refused() {
    let shaping = shaping("Refunds take days.").await;
    shaping.write_doc("one");
    shaping.write_plan(&plan(json!([repo_plan(WIDGET)])));
    let reviewed = shaping.plan().await["hash"].clone();

    shaping.write_doc("two");
    let (status, body) = shaping
        .accept(&reviewed, "_default", json!([repo_plan(WIDGET)]))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");

    shaping.write_doc("one");
    shaping.write_plan(&plan(json!([])));
    let (status, _) = shaping
        .accept(&reviewed, "_default", json!([repo_plan(WIDGET)]))
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(shaping.counts().await, (0, 0));
}

#[tokio::test]
async fn a_plan_that_cant_be_built_registers_and_queues_nothing() {
    let shaping = shaping("Refunds take days.").await;
    shaping.write_doc("# Problem");
    let mut empty = repo_plan(WIDGET);
    empty["criteria"] = json!([]);
    for (repos, why) in [
        (json!([]), "1 to 10 repos"),
        (json!([empty]), "acceptance criterion"),
        (json!([repo_plan("ext::sh -c x/y/z")]), "GitHub"),
        (
            json!([repo_plan("https://user:secret@dev.azure.com/o/p/_git/r")]),
            "GitHub",
        ),
        // Git reads this one's host as evil.test.
        (
            json!([repo_plan("https://github.com\\@evil.test/acme/widget")]),
            "GitHub",
        ),
        (json!([repo_plan("https://github.com/acme/..")]), "GitHub"),
        (
            json!([
                repo_plan(WIDGET),
                repo_plan("git@github.com:acme/missing.git")
            ]),
            "can't be reached",
        ),
        (
            json!([
                repo_plan(WIDGET),
                repo_plan("https://github.com/Acme/Widget")
            ]),
            "twice",
        ),
    ] {
        let (status, body) = shaping.accept_now(repos).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body["error"].as_str().unwrap().contains(why), "{body}");
    }
    assert_eq!(shaping.counts().await, (0, 0));
}

#[tokio::test]
async fn a_new_repo_never_takes_over_a_folder_that_is_already_there() {
    let shaping = shaping("Refunds take days.").await;
    shaping.write_doc("# Problem");
    let folder = shaping._workspaces.path().join(".repos/acme-widget");
    std::fs::create_dir_all(&folder).unwrap();
    let (status, body) = shaping.accept_now(json!([repo_plan(WIDGET)])).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body["error"].as_str().unwrap().contains("already exists"));
    assert_eq!(shaping.counts().await, (0, 0));
}

#[tokio::test]
async fn a_line_takes_a_plan_only_when_it_builds_in_every_repo() {
    let shaping = shaping("Refunds take days.").await;
    let api_repo = add_repo_named(&shaping.api, "api").await;
    let (status, body) = shaping
        .api
        .core(
            "set_factory_lines",
            json!({ "lines": [{
                "id": "main",
                "name": "Main",
                "priority": "high",
                "repos": [api_repo],
                "harness": "claude",
                "merge": "ask",
                "inFlight": { "limit": 1, "mode": "hold" },
            }] }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    shaping.write_doc("# Problem");
    let review = shaping.plan().await;
    assert_eq!(
        review["lines"],
        json!([
            { "id": "_default", "name": "Default", "repos": null },
            { "id": "main", "name": "Main", "repos": ["acme/api"] },
        ])
    );
    let api_plan = plain_plan("git@github.com:acme/api.git");
    let (status, body) = shaping
        .accept(
            &review["hash"],
            "main",
            json!([api_plan, repo_plan(WIDGET)]),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(shaping.counts().await, (1, 0));

    let (status, body) = shaping
        .accept(&review["hash"], "main", json!([api_plan]))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let priority: i32 = sqlx::query_scalar("SELECT priority FROM factory_runs")
        .fetch_one(shaping.api.db())
        .await
        .unwrap();
    assert_eq!(priority, 1);
}

#[tokio::test]
async fn a_plan_is_built_once_at_a_time() {
    let shaping = shaping("Refunds take days.").await;
    shaping.write_doc("# Problem");
    let (status, body) = shaping.accept_now(json!([repo_plan(WIDGET)])).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    // The second repo isn't queued either.
    let (status, body) = shaping
        .accept_now(json!([
            repo_plan("git@github.com:acme/api.git"),
            plain_plan(WIDGET)
        ]))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(shaping.counts().await, (1, 1));
}

#[tokio::test]
async fn a_plan_file_that_isnt_a_plan_says_so_and_names_no_repos() {
    let shaping = shaping("Refunds take days.").await;
    assert_eq!(
        shaping.plan().await["problem"],
        "there is no requirements doc yet"
    );
    shaping.write_doc("# Problem");
    shaping.write_plan("not json");
    let review = shaping.plan().await;
    assert!(
        review["problem"].as_str().unwrap().contains("isn't a plan"),
        "{review}"
    );
    assert_eq!(review["repos"], json!([]));
    assert_eq!(review["title"], "Faster refunds");
}

#[tokio::test]
async fn a_clone_url_with_a_password_is_refused_without_repeating_it() {
    let shaping = shaping("Refunds take days.").await;
    shaping.write_doc("# Problem");
    let url = "https://x-access-token:hunter2@github.com/acme/widget";
    let (status, body) = shaping.accept_now(json!([repo_plan(url)])).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(!body.to_string().contains("hunter2"), "{body}");
    assert_eq!(shaping.counts().await, (0, 0));
}

#[tokio::test]
async fn build_notes_for_a_repo_yarvis_already_has_are_refused_not_dropped() {
    let shaping = shaping("Refunds take days.").await;
    add_repo_named(&shaping.api, "widget").await;
    shaping.write_doc("# Problem");
    let (status, body) = shaping.accept_now(json!([repo_plan(WIDGET)])).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body["error"].as_str().unwrap().contains("keeps its own"));
    assert_eq!(shaping.counts().await, (1, 0));
}

#[tokio::test]
async fn a_plan_too_big_to_build_says_so_in_the_review() {
    let shaping = shaping("Refunds take days.").await;
    let repos: Vec<Value> = (0..11)
        .map(|n| repo_plan(&format!("git@github.com:acme/r{n}.git")))
        .collect();
    shaping.write_doc("# Problem");
    shaping.write_plan(&plan(json!(repos)));
    let review = shaping.plan().await;
    assert_eq!(review["repos"].as_array().unwrap().len(), 11);
    assert!(review["problem"].as_str().unwrap().contains("10 repos"));

    shaping.write_doc(&"x".repeat(65_537));
    let review = shaping.plan().await;
    assert!(review["problem"].as_str().unwrap().contains("shorten it"));
    let (status, body) = shaping.accept_now(json!([repo_plan(WIDGET)])).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(shaping.counts().await, (0, 0));
}

#[tokio::test]
async fn a_finished_run_has_no_plan_to_accept() {
    let shaping = shaping("Refunds take days.").await;
    shaping.write_doc("# Problem");
    let hash = shaping.plan().await["hash"].clone();
    sqlx::query("UPDATE factory_shaping_runs SET status = 'done'")
        .execute(shaping.api.db())
        .await
        .unwrap();
    let (status, _) = shaping
        .accept(&hash, "_default", json!([repo_plan(WIDGET)]))
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(shaping.counts().await, (0, 0));
}

#[tokio::test]
async fn an_accepted_plan_reaches_its_planner_with_the_criteria_to_keep() {
    let shaping = shaping("Refunds take days.").await;
    shaping.write_doc("# Problem");
    let (status, body) = shaping.accept_now(json!([repo_plan(WIDGET)])).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    tick(&shaping.api.state).await.unwrap();
    // The planning workspace fails to clone offline, but keeps its brief.
    let brief: String = sqlx::query_scalar(
        "SELECT w.pending_issue_prompt FROM factory_runs f
         JOIN workspaces w ON w.id = f.planning_workspace_id",
    )
    .fetch_one(shaping.api.db())
    .await
    .unwrap();
    assert!(brief.contains("The accepted criteria"), "{brief}");
    assert!(brief.contains("1. Refunds post the same day"), "{brief}");
    assert!(brief.contains("may cover several repos"), "{brief}");
    assert!(!brief.contains("Write acceptance criteria"), "{brief}");
}

#[tokio::test]
async fn the_review_finds_a_registered_repo_however_its_url_is_written() {
    let shaping = shaping("Refunds take days.").await;
    add_repo_named(&shaping.api, "widget").await;
    shaping.write_doc("# Problem");
    shaping.write_plan(&plan(json!([
        plain_plan("https://github.com/acme/widget/"),
        plain_plan("https://someone@github.com/acme/widget.git"),
        plain_plan("https://github.com/jane_acme/tool"),
    ])));
    let review = shaping.plan().await;
    assert_eq!(review["repos"][0]["registered"], "acme/widget");
    // Accepting would refuse this one, so the page has to let the user fix it.
    assert_eq!(review["repos"][1]["registered"], Value::Null);
    let repos = json!([
        plain_plan("https://github.com/jane_acme/tool"),
        plain_plan("https://someone@github.com/acme/widget.git"),
    ]);
    let (status, body) = shaping.accept_now(repos).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("repo 2's clone URL"),
        "{body}"
    );
}

#[tokio::test]
async fn a_plan_can_name_repos_in_azure_devops() {
    let shaping = shaping("Refunds take days.").await;
    let web = "https://dev.azure.com/acme/My%20Shop/_git/web";
    let api = "git@ssh.dev.azure.com:v3/acme/Shop/api";
    shaping.write_doc("# Problem");
    // As Azure's own clone button gives it.
    let (status, body) = shaping
        .accept_now(json!([
            repo_plan("https://acme@dev.azure.com/acme/My%20Shop/_git/web"),
            repo_plan(api)
        ]))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let urls: Vec<String> = sqlx::query_scalar("SELECT clone_url FROM repos ORDER BY repo")
        .fetch_all(shaping.api.db())
        .await
        .unwrap();
    assert_eq!(urls, [api, web]);

    // The same repo by its other URL, and one that isn't.
    shaping.write_plan(&plan(json!([
        plain_plan("git@ssh.dev.azure.com:v3/Acme/My%20Shop/Web"),
        plain_plan("https://dev.azure.com/acme/Other/_git/web"),
    ])));
    let review = shaping.plan().await;
    assert_eq!(review["repos"][0]["registered"], "_git/web");
    assert_eq!(review["repos"][1]["registered"], Value::Null);
}

#[tokio::test]
async fn two_azure_repos_that_would_share_a_clone_folder_are_refused() {
    let shaping = shaping("Refunds take days.").await;
    shaping.write_doc("# Problem");
    let (status, body) = shaping
        .accept_now(json!([
            repo_plan("https://dev.azure.com/acme/Shop/_git/web"),
            repo_plan("https://dev.azure.com/acme/Other/_git/web"),
        ]))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("clone folder"),
        "{body}"
    );
    assert_eq!(shaping.counts().await, (0, 0));

    let web = "https://dev.azure.com/acme/Shop/_git/web";
    let (status, body) = shaping.accept_now(json!([repo_plan(web)])).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    sqlx::query("UPDATE factory_runs SET status = 'cancelled'")
        .execute(shaping.api.db())
        .await
        .unwrap();
    // A later plan, with the first repo registered but not cloned.
    let other = json!([repo_plan("https://dev.azure.com/acme/Other/_git/web")]);
    let (status, body) = shaping.accept_now(other).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let ssh = json!([repo_plan("git@ssh.dev.azure.com:v3/acme/Other/web")]);
    let (status, body) = shaping.accept_now(ssh).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
}
