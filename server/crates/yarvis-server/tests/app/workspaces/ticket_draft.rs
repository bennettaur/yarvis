//! Drafting, filing and linking a ticket from a workspace. Every tracker and
//! the model are fakes on this machine, so nothing here files a real ticket.

use std::sync::Mutex;

use axum::body::Bytes;
use axum::http::Method;
use yarvis_forge::github::GithubEndpoints;
use yarvis_git::{GitFuture, GitRunOptions, GitRunner};
use yarvis_llm::catalog::{ModelCapability, ModelInfo};
use yarvis_llm::registry::CustomProviderApiKind;
use yarvis_server::features::cc::cc_project_dir_for;
use yarvis_server::features::custom_providers::{CustomProviderInput, create_custom_provider};
use yarvis_server::settings::{SectionUpdate, TextField};

use super::*;
use crate::azure_boards::fake_azure;
use crate::issues::fake_github;
use crate::jira::fake_jira;

type Bodies = Arc<Mutex<Vec<Value>>>;

/// A git where each repo's branch has one commit and one changed file, both
/// named after the repo.
struct BranchGit;

impl GitRunner for BranchGit {
    fn run(&self, args: Vec<String>, options: GitRunOptions) -> GitFuture<'_> {
        let folder = options
            .cwd
            .as_ref()
            .and_then(|c| c.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let has = |flag: &str| args.iter().any(|a| a == flag);
        let result = match args.first().map(String::as_str) {
            Some("log") => stdout(&format!("- Fix the {folder} timeout\n")),
            Some("diff") if has("--name-status") => stdout(&format!("M\0src/{folder}.rs\0")),
            Some("diff") if has("--numstat") => stdout(&format!("3\t1\tsrc/{folder}.rs\0")),
            // With no list to go by, each repo has only its own worktree.
            Some("worktree") => exit(1, ""),
            _ => GitRunResult::default(),
        };
        Box::pin(async move { Ok(result) })
    }
}

struct Env {
    api: Api,
    _root: tempfile::TempDir,
    claude: tempfile::TempDir,
}

/// An app with no Claude Code sessions, whose GitHub token is a fake.
async fn env() -> Env {
    let (api, root) = api().await;
    let claude = tempfile::tempdir().unwrap();
    let api = api.with_claude_home(claude.path());
    api.state
        .secrets
        .set_secret("github_token", "ghp_test".into())
        .unwrap();
    Env {
        api,
        _root: root,
        claude,
    }
}

impl Env {
    /// A workspace on `clone_urls`, with each repo's row id in the same order.
    async fn workspace(&self, clone_urls: &[&str]) -> (Uuid, Vec<Uuid>) {
        let ws = active_with(&self.api, "Login work", clone_urls).await;
        let mut ids = Vec::new();
        for url in clone_urls {
            let row: (Uuid,) = sqlx::query_as(
                "SELECT wr.id FROM workspace_repos wr JOIN repos r ON r.id = wr.repo_id
                 WHERE wr.workspace_id = $1 AND r.clone_url = $2",
            )
            .bind(ws.id)
            .bind(url)
            .fetch_one(self.api.db())
            .await
            .unwrap();
            ids.push(row.0);
        }
        (ws.id, ids)
    }

    async fn set_tracker(&self, tracker: Value) {
        sqlx::query("UPDATE repos SET tracker = $1")
            .bind(tracker)
            .execute(self.api.db())
            .await
            .unwrap();
    }

    /// Writes the brief file provisioning leaves in the workspace.
    async fn write_brief(&self, workspace: Uuid, brief: &str) {
        let (root,): (String,) = sqlx::query_as("SELECT root_path FROM workspaces WHERE id = $1")
            .bind(workspace)
            .fetch_one(self.api.db())
            .await
            .unwrap();
        let folder = Path::new(&root).join(".yarvis");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("brief.md"), brief).unwrap();
    }

    /// Leaves a Claude Code session at the workspace's root whose user typed
    /// `prompt`.
    async fn write_session(&self, workspace: Uuid, prompt: &str) {
        self.write_session_at(workspace, prompt, chrono::Utc::now())
            .await;
    }

    async fn write_session_at(
        &self,
        workspace: Uuid,
        prompt: &str,
        at: chrono::DateTime<chrono::Utc>,
    ) {
        let (root,): (String,) = sqlx::query_as("SELECT root_path FROM workspaces WHERE id = $1")
            .bind(workspace)
            .fetch_one(self.api.db())
            .await
            .unwrap();
        let folder = self
            .claude
            .path()
            .join("projects")
            .join(cc_project_dir_for(&root));
        std::fs::create_dir_all(&folder).unwrap();
        let line = json!({
            "type": "user",
            "timestamp": at.to_rfc3339(),
            "message": { "role": "user", "content": prompt },
        });
        std::fs::write(
            folder.join(format!("{}.jsonl", Uuid::new_v4())),
            format!("{line}\n"),
        )
        .unwrap();
    }

    async fn file(&self, workspace: Uuid, body: &Value) -> (StatusCode, Value) {
        self.api
            .call(
                "POST",
                &format!("/api/workspaces/{workspace}/ticket"),
                Some(body.clone()),
            )
            .await
    }

    async fn draft(&self, workspace: Uuid, repo: Uuid) -> (StatusCode, Value) {
        self.api
            .call(
                "POST",
                &format!("/api/workspaces/{workspace}/ticket-draft"),
                Some(json!({ "workspaceRepoId": repo })),
            )
            .await
    }

    async fn targets(&self, workspace: Uuid) -> Value {
        let (status, body) = self
            .api
            .get(&format!("/api/workspaces/{workspace}/ticket-targets"))
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }

    /// The tickets linked to the workspace, as provider, source and id.
    async fn links(&self, workspace: Uuid) -> Vec<(String, String, String)> {
        sqlx::query_as(
            "SELECT provider, source_key, external_id FROM issue_links
             WHERE workspace_id = $1 ORDER BY external_id",
        )
        .bind(workspace)
        .fetch_all(self.api.db())
        .await
        .unwrap()
    }

    /// Makes the recap and draft specialists run on a fake model that
    /// answers `reply`, and returns the request bodies it gets.
    async fn model(&self, reply: &str) -> Bodies {
        let bodies = Bodies::default();
        let (log, reply) = (bodies.clone(), reply.to_string());
        let router = axum::Router::new().fallback(move |body: Bytes| {
            let (log, reply) = (log.clone(), reply.clone());
            async move {
                log.lock()
                    .unwrap()
                    .push(serde_json::from_slice(&body).unwrap());
                axum::Json(json!({
                    "id": "c1", "object": "chat.completion", "created": 0, "model": "m1",
                    "choices": [{
                        "index": 0,
                        "message": { "role": "assistant", "content": reply },
                        "finish_reason": "stop",
                    }],
                }))
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

        let settings = &self.api.state.settings;
        let input = CustomProviderInput {
            name: "fake".into(),
            base_url: format!("http://{addr}/v1"),
            api_kind: CustomProviderApiKind::OpenaiChat,
            models: vec![ModelInfo {
                id: "m1".into(),
                capabilities: vec![ModelCapability::Chat],
                compact_at_tokens: None,
            }],
            header_names: vec![],
        };
        let row = create_custom_provider(settings, input).await.unwrap();
        let model = json!({ "provider": format!("custom:{}", row.id), "model": "m1" });
        let tiers = json!({ "low": model, "medium": model });
        settings
            .with_section_async::<Value, _, _>("complexityModels", move |_| {
                (SectionUpdate::Save(tiers), ())
            })
            .await
            .unwrap();
        bodies
    }
}

const WIDGET: &str = "git@github.com:acme/widget.git";
const GADGET: &str = "git@github.com:acme/gadget.git";

fn ticket(repo: Uuid) -> Value {
    json!({
        "requestId": Uuid::new_v4(),
        "workspaceRepoId": repo,
        "provider": "github",
        "destination": "acme/widget",
        "title": "Fix login",
        "body": "It times out.",
    })
}

fn created_issue() -> String {
    json!({
        "number": 12,
        "title": "Fix login",
        "state": "open",
        "html_url": "https://github.com/acme/widget/issues/12",
    })
    .to_string()
}

/// A GitHub that files issue 12 every time it is asked.
async fn filing_github(api: &mut Api) -> fake_github::Calls {
    fake_github::install(api, |method, _, _| {
        if *method == Method::POST {
            (201, created_issue())
        } else {
            (200, json!({ "private": false }).to_string())
        }
    })
    .await
}

/// A key in GitHub's shape. Put together here so the file holds no credential.
fn token() -> String {
    format!("ghp_{}", "a1B2".repeat(9))
}

#[tokio::test]
async fn files_the_users_ticket_in_the_repos_own_issues_and_links_it() {
    let mut env = env().await;
    let calls = filing_github(&mut env.api).await;
    let (ws, repos) = env.workspace(&[WIDGET]).await;

    let (status, body) = env.file(ws, &ticket(repos[0])).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["linkError"], Value::Null);
    assert_eq!(body["issue"]["externalId"], "12");
    assert_eq!(calls.lines(), ["POST /repos/acme/widget/issues"]);
    let sent = &calls.bodies("POST")[0];
    assert_eq!(sent["title"], "Fix login");
    assert_eq!(sent["body"], "It times out.");
    assert_eq!(
        env.links(ws).await,
        [("github".into(), "acme/widget".into(), "12".into())]
    );
}

#[tokio::test]
async fn a_retry_after_linking_failed_links_the_filed_ticket_without_filing_again() {
    let mut env = env().await;
    let calls = filing_github(&mut env.api).await;
    let (ws, repos) = env.workspace(&[WIDGET]).await;
    let ticket = ticket(repos[0]);
    sqlx::query("ALTER TABLE issue_links ADD CONSTRAINT no_links CHECK (false)")
        .execute(env.api.db())
        .await
        .unwrap();

    let (status, body) = env.file(ws, &ticket).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(
        body["linkError"],
        "couldn't link the ticket to this workspace"
    );
    assert_eq!(body["issue"]["externalId"], "12");
    assert!(env.links(ws).await.is_empty());

    sqlx::query("ALTER TABLE issue_links DROP CONSTRAINT no_links")
        .execute(env.api.db())
        .await
        .unwrap();
    let (status, body) = env.file(ws, &ticket).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["linkError"], Value::Null);
    assert_eq!(body["changesNotFiled"], false);
    assert_eq!(env.links(ws).await.len(), 1);
    assert_eq!(calls.bodies("POST").len(), 1);
}

#[tokio::test]
async fn a_retry_with_edits_says_they_are_not_in_the_filed_ticket() {
    let mut env = env().await;
    let calls = filing_github(&mut env.api).await;
    let (ws, repos) = env.workspace(&[WIDGET]).await;
    let mut ticket = ticket(repos[0]);
    env.file(ws, &ticket).await;
    ticket["body"] = json!("A private detail taken out.");
    let (status, body) = env.file(ws, &ticket).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["changesNotFiled"], true);
    assert_eq!(calls.bodies("POST").len(), 1);
}

#[tokio::test]
async fn a_client_that_disconnects_mid_filing_finds_its_ticket_on_a_retry() {
    let mut env = env().await;
    let received = Arc::new(tokio::sync::Semaphore::new(0));
    let release = Arc::new(tokio::sync::Semaphore::new(0));
    let (arrived, held) = (received.clone(), release.clone());
    let router = axum::Router::new().fallback(move || {
        let (arrived, held) = (arrived.clone(), held.clone());
        async move {
            arrived.add_permits(1);
            let _go = held.acquire().await.unwrap();
            (StatusCode::CREATED, created_issue())
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    env.api.state.forge = yarvis_server::features::github::State::new(
        GithubEndpoints::loopback(&base, &format!("{base}/graphql")).unwrap(),
    );
    let (ws, repos) = env.workspace(&[WIDGET]).await;
    let ticket = ticket(repos[0]);

    tokio::select! {
        _ = env.file(ws, &ticket) => panic!("answered before the tracker did"),
        // The request's future is dropped here, as when a client goes away.
        arrived = received.acquire() => arrived.unwrap().forget(),
    }
    release.add_permits(1);
    let (status, body) = env.file(ws, &ticket).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(env.links(ws).await.len(), 1);
    assert_eq!(received.available_permits(), 0, "filed a second time");
}

#[tokio::test]
async fn one_request_sent_twice_at_once_files_one_ticket() {
    let mut env = env().await;
    let calls = filing_github(&mut env.api).await;
    let (ws, repos) = env.workspace(&[WIDGET]).await;
    let ticket = ticket(repos[0]);
    let (first, second) = tokio::join!(env.file(ws, &ticket), env.file(ws, &ticket));
    assert_eq!(first.0, StatusCode::CREATED);
    assert_eq!(second.0, StatusCode::CREATED);
    assert_eq!(calls.bodies("POST").len(), 1);
}

#[tokio::test]
async fn a_filing_the_tracker_refused_can_be_tried_again() {
    let mut env = env().await;
    let refused = Arc::new(Mutex::new(false));
    let seen = refused.clone();
    let calls = fake_github::install(&mut env.api, move |_, _, _| {
        if std::mem::replace(&mut *seen.lock().unwrap(), true) {
            (201, created_issue())
        } else {
            (403, json!({ "message": "no write access" }).to_string())
        }
    })
    .await;
    let (ws, repos) = env.workspace(&[WIDGET]).await;
    let ticket = ticket(repos[0]);
    let (status, _) = env.file(ws, &ticket).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(env.links(ws).await.is_empty());
    let (status, _) = env.file(ws, &ticket).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(calls.bodies("POST").len(), 2);
}

#[tokio::test]
async fn refuses_a_ticket_that_holds_a_credential() {
    let mut env = env().await;
    let calls = filing_github(&mut env.api).await;
    let (ws, repos) = env.workspace(&[WIDGET]).await;
    for field in ["title", "body"] {
        let mut ticket = ticket(repos[0]);
        ticket[field] = json!(format!("Use {}", token()));
        let (status, body) = env.file(ws, &ticket).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{field}");
        let error = body["error"].as_str().unwrap();
        assert!(error.contains("Take it out"), "{error}");
        assert!(!error.contains(&token()), "{error}");
    }
    assert!(calls.lines().is_empty());
}

#[tokio::test]
async fn refuses_a_secret_yarvis_holds_whatever_its_shape() {
    let mut env = env().await;
    let calls = filing_github(&mut env.api).await;
    env.api
        .state
        .secrets
        .set_secret("jira_api_token", "plainwordsecret".into())
        .unwrap();
    let (ws, repos) = env.workspace(&[WIDGET]).await;
    let mut ticket = ticket(repos[0]);
    ticket["body"] = json!("The value is plainwordsecret here.");
    let (status, _) = env.file(ws, &ticket).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(calls.lines().is_empty());
}

#[tokio::test]
async fn refuses_to_file_somewhere_the_user_was_not_shown() {
    let mut env = env().await;
    let calls = filing_github(&mut env.api).await;
    let (ws, repos) = env.workspace(&[WIDGET]).await;
    let ticket = ticket(repos[0]);
    env.set_tracker(json!({ "provider": "jira", "projectKey": "WID" }))
        .await;
    let (status, body) = env.file(ws, &ticket).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(body["error"].as_str().unwrap().contains("WID"), "{body}");
    assert!(calls.lines().is_empty());
}

#[tokio::test]
async fn refuses_a_ticket_with_no_title_or_for_another_workspaces_repo() {
    let mut env = env().await;
    let calls = filing_github(&mut env.api).await;
    let (ws, repos) = env.workspace(&[WIDGET]).await;
    let mut untitled = ticket(repos[0]);
    untitled["title"] = json!("   ");
    assert_eq!(env.file(ws, &untitled).await.0, StatusCode::BAD_REQUEST);
    let elsewhere = ticket(Uuid::new_v4());
    assert_eq!(env.file(ws, &elsewhere).await.0, StatusCode::NOT_FOUND);
    assert!(calls.lines().is_empty());
}

#[tokio::test]
async fn files_in_jira_when_the_repos_tickets_go_there() {
    let mut env = env().await;
    let settings = env.api.state.secrets.settings();
    for (field, value) in [
        (TextField::JiraBaseUrl, "https://acme.atlassian.net"),
        (TextField::JiraEmail, "me@acme.com"),
    ] {
        settings.set_text_field(field, Some(value.into())).unwrap();
    }
    env.api
        .state
        .secrets
        .set_secret("jira_api_token", "token".into())
        .unwrap();
    // Reading the new issue back isn't routed, so it fails. The ticket exists
    // by then, so that must not look like a failed filing.
    let sent = fake_jira::install(
        &mut env.api,
        vec![
            (
                "GET /project/WID",
                Ok(json!({ "issueTypes": [
                    { "id": "1", "name": "Bug" },
                    { "id": "2", "name": "Task" },
                    { "id": "3", "name": "Sub-task", "subtask": true },
                ]})),
            ),
            ("POST /issue", Ok(json!({ "key": "WID-7" }))),
        ],
    );
    let (ws, repos) = env.workspace(&[WIDGET]).await;
    env.set_tracker(json!({ "provider": "jira", "projectKey": "WID" }))
        .await;

    let target = &env.targets(ws).await[0];
    assert_eq!(target["provider"], "jira");
    assert_eq!(target["destination"], "WID");
    assert_eq!(target["types"], json!(["Bug", "Task"]));
    assert_eq!(target["defaultType"], "Task");
    assert_eq!(target["problem"], Value::Null);

    let mut ticket = ticket(repos[0]);
    ticket["provider"] = json!("jira");
    ticket["destination"] = json!("WID");
    let (status, _) = env.file(ws, &ticket).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "a type is required");
    ticket["issueType"] = json!("Task");
    let (status, body) = env.file(ws, &ticket).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["issue"]["title"], "Fix login");

    let writes = fake_jira::writes(&sent);
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].1["fields"]["project"]["key"], "WID");
    assert_eq!(writes[0].1["fields"]["issuetype"]["name"], "Task");
    let links = env.links(ws).await;
    assert_eq!(links.len(), 1);
    assert_eq!(
        (links[0].0.as_str(), links[0].2.as_str()),
        ("jira", "WID-7")
    );
}

#[tokio::test]
async fn files_in_azure_boards_under_the_repos_area() {
    let mut env = env().await;
    crate::azure_boards::configure(&env.api, "https://dev.azure.com/acme");
    let sent = fake_azure::install_routes(
        &mut env.api,
        vec![(
            "POST /Web/_apis/wit/workitems/$Bug",
            Ok(json!({ "id": 7, "fields": {
                "System.Title": "Fix login",
                "System.State": "New",
                "System.WorkItemType": "Bug",
                "System.TeamProject": "Web",
            }})),
        )],
    );
    let (ws, repos) = env.workspace(&[WIDGET]).await;
    env.set_tracker(
        json!({ "provider": "azure-boards", "project": "Web", "areaPath": "Web\\Payments" }),
    )
    .await;

    let target = &env.targets(ws).await[0];
    assert_eq!(target["provider"], "azure");
    // The types couldn't be listed, which leaves the user to type one.
    assert_eq!(target["types"], json!([]));
    assert_eq!(target["defaultType"], "Task");

    let mut ticket = ticket(repos[0]);
    ticket["provider"] = json!("azure");
    ticket["destination"] = target["destination"].clone();
    ticket["issueType"] = json!("Bug");
    let (status, body) = env.file(ws, &ticket).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["linkError"], Value::Null);
    let sent = sent.lock().unwrap().clone();
    let ops = &sent.iter().find(|(m, _, _)| m == "POST").unwrap().2;
    assert!(
        ops.as_array().unwrap().iter().any(|op| {
            op["path"] == "/fields/System.AreaPath" && op["value"] == "Web\\Payments"
        }),
        "{ops}"
    );
    let links = env.links(ws).await;
    assert_eq!((links[0].0.as_str(), links[0].2.as_str()), ("azure", "7"));
}

#[tokio::test]
async fn targets_say_which_repos_are_public_and_which_have_nowhere_to_file() {
    let mut env = env().await;
    fake_github::install(&mut env.api, |_, path, _| match path {
        "/repos/acme/widget" => (200, json!({ "private": false }).to_string()),
        _ => (404, "{}".into()),
    })
    .await;
    let elsewhere = "git@gitlab.com:acme/thing.git";
    let (ws, repos) = env.workspace(&[WIDGET, GADGET, elsewhere]).await;
    let targets = env.targets(ws).await;
    let target = |id: Uuid| {
        targets
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["workspaceRepoId"] == id.to_string())
            .unwrap()
    };
    assert_eq!(target(repos[0])["private"], false);
    assert_eq!(target(repos[0])["destination"], "acme/widget");
    assert_eq!(target(repos[1])["private"], Value::Null);
    assert_eq!(target(repos[1])["problem"], Value::Null);
    assert_eq!(target(repos[2])["provider"], Value::Null);
    assert!(
        target(repos[2])["problem"]
            .as_str()
            .unwrap()
            .contains("Settings → Repositories")
    );
}

#[tokio::test]
async fn never_files_a_repo_hosted_elsewhere_in_github_issues() {
    let mut env = env().await;
    let calls = filing_github(&mut env.api).await;
    let (ws, repos) = env.workspace(&["git@gitlab.com:acme/widget.git"]).await;
    env.set_tracker(json!({ "provider": "github" })).await;
    let target = &env.targets(ws).await[0];
    assert_eq!(target["provider"], Value::Null);
    assert!(
        target["problem"]
            .as_str()
            .unwrap()
            .contains("isn't on github.com")
    );
    let (status, _) = env.file(ws, &ticket(repos[0])).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(calls.lines().is_empty());
}

#[tokio::test]
async fn masks_a_token_before_the_brief_is_cut_through_it() {
    let env = env().await;
    let bodies = env.model("Fix it").await;
    let (ws, repos) = env.workspace(&[WIDGET]).await;
    // The 8,000 character limit falls ten characters into the token.
    env.write_brief(ws, &format!("{} {}", "x".repeat(7_989), token()))
        .await;
    let (status, body) = env.draft(ws, repos[0]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let sent = bodies.lock().unwrap()[0].to_string();
    assert!(!sent.contains(&token()[..8]), "part of the token was sent");
}

#[tokio::test]
async fn masks_a_held_secret_before_the_session_is_recapped() {
    let env = env().await;
    env.api
        .state
        .secrets
        .set_secret("jira_api_token", "plainwordsecret".into())
        .unwrap();
    let bodies = env.model("Fix it").await;
    let (ws, repos) = env.workspace(&[WIDGET]).await;
    env.write_session(ws, "The value is plainwordsecret, use it.")
        .await;
    let (status, body) = env.draft(ws, repos[0]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let sent = bodies.lock().unwrap().clone();
    assert_eq!(sent.len(), 2, "a recap, then the draft");
    assert!(sent[0].to_string().contains("The value is"));
    assert!(!json!(sent).to_string().contains("plainwordsecret"));
}

#[tokio::test]
async fn drafts_from_the_brief_and_the_branch_and_files_nothing() {
    let mut env = env().await;
    let calls = filing_github(&mut env.api).await;
    let (ws, repos) = env.workspace(&[WIDGET]).await;
    env.api.state.workspaces = env
        .api
        .state
        .workspaces
        .clone()
        .with_git(Arc::new(BranchGit));
    env.write_brief(ws, &format!("Login is slow. Key: {}", token()))
        .await;
    let bodies = env
        .model(&format!(
            "# Fix slow login\n\nIt takes too long. {}",
            token()
        ))
        .await;

    let (status, body) = env.draft(ws, repos[0]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["title"], "Fix slow login");
    let text = body["body"].as_str().unwrap();
    assert!(text.starts_with("It takes too long."), "{text}");
    assert!(!text.contains(&token()), "{text}");

    let sent = bodies.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    let messages = sent[0]["messages"].as_array().unwrap();
    let prompt = messages.last().unwrap()["content"].to_string();
    assert!(!prompt.contains(&token()), "{prompt}");
    let (_, material) = prompt.split_once("<material-").expect("a fenced block");
    for expected in [
        "Login is slow.",
        "Fix the widget timeout",
        "modified src/widget.rs (+3 -1)",
    ] {
        assert!(material.contains(expected), "{expected}: {material}");
    }
    assert!(sent[0].get("tools").is_none_or(|t| t == &json!([])));

    assert!(calls.lines().is_empty());
    assert!(env.links(ws).await.is_empty());
}

/// Drafts for the first repo of a workspace holding a brief and a session, and
/// returns every request the model got.
async fn sent_when_drafting(clone_urls: &[&str]) -> Vec<Value> {
    let mut env = env().await;
    let (ws, repos) = env.workspace(clone_urls).await;
    env.api.state.workspaces = env
        .api
        .state
        .workspaces
        .clone()
        .with_git(Arc::new(BranchGit));
    env.write_brief(ws, "Written in the brief.").await;
    env.write_session(ws, "Typed in the session.").await;
    let bodies = env.model("Recapped from the session").await;
    let (status, body) = env.draft(ws, repos[0]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    bodies.lock().unwrap().clone()
}

#[tokio::test]
async fn a_one_repo_draft_is_given_the_brief_and_the_session_recap() {
    let sent = sent_when_drafting(&[WIDGET]).await;
    assert_eq!(sent.len(), 2, "a recap, then the draft");
    assert!(sent[0].to_string().contains("Typed in the session."));
    let draft = sent[1].to_string();
    for expected in [
        "Written in the brief.",
        "Recapped from the session",
        "Workspace: Login work",
        "Fix the widget timeout",
    ] {
        assert!(draft.contains(expected), "{expected}: {draft}");
    }
}

#[tokio::test]
async fn leaves_out_the_session_of_an_archived_workspace_that_had_the_same_folder() {
    let env = env().await;
    let (ws, repos) = env.workspace(&[WIDGET]).await;
    env.write_brief(ws, "Written in the brief.").await;
    let before = chrono::Utc::now() - chrono::Duration::days(1);
    env.write_session_at(ws, "Typed long ago.", before).await;
    let bodies = env.model("Recapped from the session").await;
    let (status, body) = env.draft(ws, repos[0]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let draft = bodies.lock().unwrap().last().unwrap().to_string();
    assert!(draft.contains("Written in the brief."), "{draft}");
    assert!(!draft.contains("Recapped from the session"), "{draft}");
}

#[tokio::test]
async fn a_draft_in_a_workspace_with_several_repos_is_given_only_the_chosen_repos_branch() {
    let sent = sent_when_drafting(&[WIDGET, GADGET]).await;
    assert_eq!(sent.len(), 1, "the session is not even recapped");
    let draft = sent[0].to_string();
    for expected in ["Fix the widget timeout", "modified src/widget.rs (+3 -1)"] {
        assert!(draft.contains(expected), "{expected}: {draft}");
    }
    for left_out in [
        "Written in the brief.",
        "Typed in the session.",
        "Login work",
        "gadget",
    ] {
        assert!(!draft.contains(left_out), "{left_out}: {draft}");
    }
}

#[tokio::test]
async fn a_one_repo_build_of_a_plan_for_several_is_given_only_its_branch() {
    let mut env = env().await;
    env.api.state.workspaces = env
        .api
        .state
        .workspaces
        .clone()
        .with_git(Arc::new(BranchGit));
    let (ws, repos) = env.workspace(&[WIDGET]).await;
    let (other, _) = env.workspace(&[GADGET]).await;
    env.write_brief(ws, "Written in the brief.").await;
    env.write_session(ws, "Typed in the session.").await;
    assert_eq!(env.targets(ws).await[0]["branchOnly"], false);
    sqlx::query(
        "WITH run AS (
             INSERT INTO factory_runs
                 (repo_id, source_kind, source_number, source_title, source_body, source_url, position)
             SELECT repo_id, 'github_issue', 1, 'Plan', 'Both repos.', 'u', 1
             FROM workspace_repos WHERE workspace_id = $1
             RETURNING id)
         INSERT INTO factory_tickets (run_id, repo_id, workspace_id, position)
         SELECT run.id, wr.repo_id, wr.workspace_id, CASE WHEN wr.workspace_id = $1 THEN 0 ELSE 1 END
         FROM run, workspace_repos wr WHERE wr.workspace_id IN ($1, $2)",
    )
    .bind(ws)
    .bind(other)
    .execute(env.api.db())
    .await
    .unwrap();
    assert_eq!(env.targets(ws).await[0]["branchOnly"], true);

    let bodies = env.model("Fix it").await;
    let (status, body) = env.draft(ws, repos[0]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let sent = bodies.lock().unwrap().clone();
    assert_eq!(sent.len(), 1, "the session is not even recapped");
    let draft = sent[0].to_string();
    assert!(draft.contains("Fix the widget timeout"), "{draft}");
    for left_out in [
        "Written in the brief.",
        "Typed in the session.",
        "Login work",
    ] {
        assert!(!draft.contains(left_out), "{left_out}: {draft}");
    }
}

#[tokio::test]
async fn a_brief_alone_is_nothing_to_draft_from_with_several_repos() {
    let env = env().await;
    let bodies = env.model("Made up").await;
    let (ws, repos) = env.workspace(&[WIDGET, GADGET]).await;
    env.write_brief(ws, "Written in the brief.").await;
    let (status, body) = env.draft(ws, repos[0]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("no commits or changed files in this repo")
    );
    assert!(bodies.lock().unwrap().is_empty());
}

#[tokio::test]
async fn says_so_when_there_is_nothing_to_draft_from() {
    let env = env().await;
    let bodies = env.model("Made up").await;
    let (ws, repos) = env.workspace(&[WIDGET]).await;
    let (status, body) = env.draft(ws, repos[0]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body["error"].as_str().unwrap().contains("nothing to draft"));
    assert!(bodies.lock().unwrap().is_empty());
}

#[tokio::test]
async fn answers_502_when_the_model_returns_nothing() {
    let env = env().await;
    env.model("  ").await;
    let (ws, repos) = env.workspace(&[WIDGET]).await;
    env.write_brief(ws, "Login is slow.").await;
    let (status, body) = env.draft(ws, repos[0]).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(body["error"], "the model returned no draft");
}
