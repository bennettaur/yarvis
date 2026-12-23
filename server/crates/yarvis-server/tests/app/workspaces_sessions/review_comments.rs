use std::collections::HashMap;
use std::sync::Arc;

use axum::http::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;
use yarvis_git::runner::{exit, stdout};
use yarvis_git::{FakeGitRunner, GitRunResult};
use yarvis_server::features::workspaces::State;
use yarvis_server::features::workspaces::review_comments::*;
use yarvis_server::features::workspaces::service::{
    self, ArchiveWorkspaceInput, CreateRepoInput, CreateWorkspaceInput, ProvisionEvent,
    ProvisionOptions, WorkspaceStatus,
};

use crate::common::features::Api;

/// Answers the reads this feature makes, and makes or removes worktree
/// folders the way real git would.
fn fake_git() -> FakeGitRunner {
    FakeGitRunner::new(fake_answer)
}

fn fake_answer(args: &[String]) -> GitRunResult {
    let arg = |i: usize| args.get(i).map(String::as_str);
    match (arg(0), arg(1)) {
        (Some("ls-remote"), _) => stdout("ref: refs/heads/main\tHEAD\n"),
        (Some("show-ref"), _) => exit(1, ""),
        (Some("symbolic-ref"), _) if arg(2).is_some_and(|r| r.starts_with("refs/heads/")) => {
            exit(1, "")
        }
        (Some("rev-parse"), _) => stdout("cafebabe1234567\n"),
        (Some("rev-list"), Some("--count")) => stdout("0\n"),
        (Some("worktree"), Some("add")) => {
            let path = if arg(2) == Some("-b") { arg(4) } else { arg(2) };
            if let Some(path) = path {
                std::fs::create_dir_all(path).unwrap();
            }
            GitRunResult::default()
        }
        (Some("worktree"), Some("remove")) => {
            if let Some(path) = args.last() {
                let _ = std::fs::remove_dir_all(path);
            }
            GitRunResult::default()
        }
        _ => GitRunResult::default(),
    }
}

pub(super) struct Ctx {
    pub api: Api,
    _root: tempfile::TempDir,
}

impl Ctx {
    pub async fn new() -> Self {
        Self::with_git(fake_git()).await
    }

    pub async fn with_git(git: FakeGitRunner) -> Self {
        let root = tempfile::tempdir().unwrap();
        let mut api = Api::new().await;
        api.state.workspaces = State::with_root(root.path()).with_git(Arc::new(git));
        Self { api, _root: root }
    }

    /// A provisioned workspace, with its worktree row ids in the order the
    /// repos are named.
    pub async fn workspace_with_repos(&self, name: &str, repos: &[&str]) -> (Uuid, Vec<Uuid>) {
        let mut repo_ids = Vec::new();
        for repo in repos {
            let created = service::create_repo(
                self.api.db(),
                self.api.state.workspaces.root(),
                CreateRepoInput {
                    clone_url: format!("git@github.com:acme/{repo}.git"),
                    ..CreateRepoInput::default()
                },
            )
            .await
            .unwrap();
            repo_ids.push(created.id);
        }
        let ws = service::create_workspace(
            &self.api.state,
            CreateWorkspaceInput {
                name: name.into(),
                repo_ids: repo_ids.clone(),
                existing_branches: HashMap::new(),
                task_id: None,
                brief: None,
                harness: None,
                denied_tools: Vec::new(),
                factory_app_builder: false,
                factory_builder_isolation: None,
                code_in_container: false,
                shaping: false,
            },
        )
        .await
        .unwrap();
        let done =
            service::provision_and_wait(&self.api.state, ws.id, ProvisionOptions::default()).await;
        assert!(
            matches!(done, ProvisionEvent::Done { .. }),
            "provision failed: {done:?}"
        );
        let detail = service::get_workspace(self.api.db(), ws.id)
            .await
            .unwrap()
            .unwrap();
        let ids = repo_ids
            .iter()
            .map(|repo| detail.repos.iter().find(|r| r.repo_id == *repo).unwrap().id)
            .collect();
        (ws.id, ids)
    }

    /// The common case: one repo, and its worktree row id.
    pub async fn workspace_with_repo(&self, name: &str) -> (Uuid, Uuid) {
        let (id, repos) = self.workspace_with_repos(name, &[name]).await;
        (id, repos[0])
    }

    async fn post(&self, workspace: Uuid, body: Value) -> (StatusCode, Value) {
        self.api
            .call(
                "POST",
                &format!("/api/workspaces/{workspace}/review-comments"),
                Some(body),
            )
            .await
    }

    async fn list(&self, workspace: Uuid) -> Vec<Value> {
        let (status, body) = self
            .api
            .get(&format!("/api/workspaces/{workspace}/review-comments"))
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body.as_array().unwrap().clone()
    }

    async fn bodies(&self, workspace: Uuid) -> Vec<String> {
        self.list(workspace)
            .await
            .iter()
            .map(|c| c["body"].as_str().unwrap().to_string())
            .collect()
    }
}

fn at(repo: Uuid, body: &str) -> Value {
    json!({ "workspaceRepoId": repo, "path": "src/a.ts", "startLine": 1, "endLine": 1, "body": body })
}

fn input(repo: Uuid, body: &str, source: Option<&str>) -> CreateReviewCommentInput {
    CreateReviewCommentInput {
        workspace_repo_id: repo,
        path: "src/a.ts".into(),
        start_line: 1,
        end_line: 1,
        body: body.into(),
        source: source.map(str::to_string),
    }
}

#[tokio::test]
async fn requires_authentication() {
    let c = Ctx::new().await;
    let (status, _) = c
        .api
        .call_as(None, "GET", "/api/workspaces/any/review-comments", None)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn records_a_comment_against_the_file_and_its_line_range() {
    let c = Ctx::new().await;
    let (ws, repo) = c.workspace_with_repo("review").await;
    let (status, comment) = c
        .post(
            ws,
            json!({
                "workspaceRepoId": repo,
                "path": "src/a.ts",
                "startLine": 12,
                "endLine": 18,
                "body": "Fold these together.",
            }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{comment}");
    assert_eq!(comment["path"], "src/a.ts");
    assert_eq!(comment["startLine"], 12);
    assert_eq!(comment["endLine"], 18);
    assert_eq!(comment["resolvedAt"], Value::Null);
}

#[tokio::test]
async fn stamps_the_comment_with_the_worktrees_head() {
    let c = Ctx::new().await;
    let (ws, repo) = c.workspace_with_repo("review").await;
    let comment = create_review_comment(
        c.api.db(),
        ws,
        input(repo, "Which commit was this?", None),
        &fake_git(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(comment.commit_sha.as_deref(), Some("cafebabe1234567"));
}

#[tokio::test]
async fn stores_the_source_a_request_names_takes_the_users_by_default_and_refuses_others() {
    let c = Ctx::new().await;
    let (ws, repo) = c.workspace_with_repo("review").await;
    let mut finding = at(repo, "From the report");
    finding["source"] = json!("verification");
    let (status, finding) = c.post(ws, finding).await;
    assert_eq!(status, StatusCode::CREATED);
    let (_, own) = c.post(ws, at(repo, "Mine")).await;
    let mut bogus = at(repo, "x");
    bogus["source"] = json!("bogus");
    assert_eq!(c.post(ws, bogus).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(finding["source"], "verification");
    assert_eq!(own["source"], "user");
    // What the MCP tool reads, which fences by this field.
    let located = list_located_review_comments(c.api.db(), ws).await.unwrap();
    let pairs: Vec<_> = located
        .iter()
        .map(|l| (l.comment.body.as_str(), l.comment.source.as_str()))
        .collect();
    assert_eq!(
        pairs,
        vec![("From the report", "verification"), ("Mine", "user")]
    );
}

#[tokio::test]
async fn keeps_a_report_findings_body_out_of_the_event_log() {
    let c = Ctx::new().await;
    let (ws, repo) = c.workspace_with_repo("review").await;
    let finding = create_review_comment(
        c.api.db(),
        ws,
        input(repo, "Model-written finding", Some("verification")),
        &fake_git(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(finding.source, "verification");
    create_review_comment(
        c.api.db(),
        ws,
        input(repo, "My own note", None),
        &fake_git(),
    )
    .await
    .unwrap();

    let logged: Vec<String> = sqlx::query_scalar(
        "SELECT payload->>'body' FROM events
         WHERE type = 'workspace.comment_added' AND payload->>'workspaceId' = $1",
    )
    .bind(ws.to_string())
    .fetch_all(c.api.db())
    .await
    .unwrap();
    assert_eq!(logged, vec!["My own note"]);
}

#[tokio::test]
async fn records_a_comment_even_when_the_branch_has_no_commits_to_name() {
    let c = Ctx::new().await;
    let (ws, repo) = c.workspace_with_repo("review").await;
    let no_head = FakeGitRunner::new(|args| {
        if args.first().map(String::as_str) == Some("rev-parse") {
            exit(128, "")
        } else {
            fake_answer(args)
        }
    });
    let comment = create_review_comment(
        c.api.db(),
        ws,
        input(repo, "Written before the first commit.", None),
        &no_head,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(comment.commit_sha, None);
    assert_eq!(comment.body, "Written before the first commit.");
}

#[tokio::test]
async fn rejects_a_range_that_runs_backwards() {
    let c = Ctx::new().await;
    let (ws, repo) = c.workspace_with_repo("review").await;
    let mut body = at(repo, "Backwards.");
    body["startLine"] = json!(18);
    body["endLine"] = json!(12);
    assert_eq!(c.post(ws, body).await.0, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn refuses_a_repo_that_belongs_to_another_workspace() {
    let c = Ctx::new().await;
    let (mine, _) = c.workspace_with_repo("mine").await;
    let (_, theirs) = c.workspace_with_repo("theirs").await;
    let (status, _) = c.post(mine, at(theirs, "Not mine to comment on.")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn lists_a_workspaces_comments_and_nobody_elses() {
    let c = Ctx::new().await;
    let (mine, mine_repo) = c.workspace_with_repo("mine").await;
    let (theirs, theirs_repo) = c.workspace_with_repo("theirs").await;
    c.post(mine, at(mine_repo, "Mine.")).await;
    c.post(theirs, at(theirs_repo, "Theirs.")).await;
    assert_eq!(c.bodies(mine).await, vec!["Mine."]);
    assert_eq!(c.bodies(theirs).await, vec!["Theirs."]);
}

// The list spans the workspace, not the repo the side panel happens to have
// selected: a review is read as one list.
#[tokio::test]
async fn lists_comments_from_every_repo_in_the_workspace() {
    let c = Ctx::new().await;
    let (ws, repos) = c.workspace_with_repos("multi", &["web", "api"]).await;
    c.post(ws, at(repos[0], "In the first repo.")).await;
    c.post(ws, at(repos[1], "In the second repo.")).await;
    let comments = c.list(ws).await;
    let bodies: Vec<_> = comments.iter().map(|c| c["body"].clone()).collect();
    assert_eq!(bodies, vec!["In the first repo.", "In the second repo."]);
    let mut seen: Vec<_> = comments
        .iter()
        .map(|c| {
            c["workspaceRepoId"]
                .as_str()
                .unwrap()
                .parse::<Uuid>()
                .unwrap()
        })
        .collect();
    seen.sort();
    let mut expected = repos.clone();
    expected.sort();
    assert_eq!(seen, expected);
}

#[tokio::test]
async fn names_each_comments_repo_and_worktree_for_an_agent_working_from_the_root() {
    let c = Ctx::new().await;
    let (mine, repos) = c.workspace_with_repos("located", &["web", "api"]).await;
    let (theirs, theirs_repo) = c.workspace_with_repo("elsewhere").await;
    c.post(mine, at(repos[0], "In web.")).await;
    c.post(mine, at(repos[1], "In api.")).await;
    c.post(theirs, at(theirs_repo, "Elsewhere.")).await;

    let detail = service::get_workspace(c.api.db(), mine)
        .await
        .unwrap()
        .unwrap();
    let worktree_of = |id: Uuid| {
        detail
            .repos
            .iter()
            .find(|r| r.id == id)
            .unwrap()
            .worktree_path
            .clone()
    };
    let located: Vec<_> = list_located_review_comments(c.api.db(), mine)
        .await
        .unwrap()
        .into_iter()
        .map(|l| (l.comment.body, l.repo_name, l.worktree_path))
        .collect();
    assert_eq!(
        located,
        vec![
            ("In web.".into(), "web".into(), worktree_of(repos[0])),
            ("In api.".into(), "api".into(), worktree_of(repos[1])),
        ]
    );
}

// The copied text numbers entries in list order, so the order is a contract.
#[tokio::test]
async fn lists_comments_oldest_first_in_the_order_they_were_written() {
    let c = Ctx::new().await;
    let (ws, repo) = c.workspace_with_repo("review").await;
    // Descending lines, so an accidental sort by anything but time shows up.
    for (line, body) in [(30, "First."), (20, "Second."), (10, "Third.")] {
        let mut comment = at(repo, body);
        comment["startLine"] = json!(line);
        comment["endLine"] = json!(line);
        c.post(ws, comment).await;
    }
    assert_eq!(c.bodies(ws).await, vec!["First.", "Second.", "Third."]);
}

#[tokio::test]
async fn answers_with_an_empty_list_for_a_workspace_that_has_no_repos() {
    let c = Ctx::new().await;
    let (ws, _) = c.workspace_with_repos("scratch", &[]).await;
    assert!(c.list(ws).await.is_empty());
}

#[tokio::test]
async fn rejects_a_malformed_workspace_id_as_a_bad_request() {
    let c = Ctx::new().await;
    let (status, _) = c
        .api
        .get("/api/workspaces/not-a-uuid/review-comments")
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn rejects_a_malformed_comment_id_as_a_bad_request() {
    let c = Ctx::new().await;
    let (ws, _) = c.workspace_with_repo("review").await;
    let (status, _) = c
        .api
        .call(
            "DELETE",
            &format!("/api/workspaces/{ws}/review-comments/not-a-uuid"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn refuses_a_path_that_points_outside_the_worktree_or_forges_a_line() {
    let c = Ctx::new().await;
    let (ws, repo) = c.workspace_with_repo("review").await;
    for path in ["/etc/hosts", "../secrets.txt", "src/a.ts\n2. and also"] {
        let mut body = at(repo, "Nope.");
        body["path"] = json!(path);
        assert_eq!(c.post(ws, body).await.0, StatusCode::BAD_REQUEST, "{path}");
    }
}

async fn create(c: &Ctx, ws: Uuid, repo: Uuid, body: &str) -> String {
    let (status, created) = c.post(ws, at(repo, body)).await;
    assert_eq!(status, StatusCode::CREATED);
    created["id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn resolves_and_reopens_a_comment() {
    let c = Ctx::new().await;
    let (ws, repo) = c.workspace_with_repo("review").await;
    let id = create(&c, ws, repo, "Rename this.").await;
    let patch = |resolved: bool| {
        let path = format!("/api/workspaces/{ws}/review-comments/{id}");
        let api = &c.api;
        async move {
            api.call("PATCH", &path, Some(json!({ "resolved": resolved })))
                .await
                .1
        }
    };
    assert_ne!(patch(true).await["resolvedAt"], Value::Null);
    assert_eq!(patch(false).await["resolvedAt"], Value::Null);
}

#[tokio::test]
async fn refuses_to_update_a_comment_in_another_workspace() {
    let c = Ctx::new().await;
    let (mine, _) = c.workspace_with_repo("mine").await;
    let (theirs, theirs_repo) = c.workspace_with_repo("theirs").await;
    let id = create(&c, theirs, theirs_repo, "Theirs.").await;
    let (status, _) = c
        .api
        .call(
            "PATCH",
            &format!("/api/workspaces/{mine}/review-comments/{id}"),
            Some(json!({ "resolved": true })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(c.list(theirs).await[0]["resolvedAt"], Value::Null);
}

#[tokio::test]
async fn deletes_a_comment() {
    let c = Ctx::new().await;
    let (ws, repo) = c.workspace_with_repo("review").await;
    let id = create(&c, ws, repo, "Drop this.").await;
    let (status, _) = c
        .api
        .call(
            "DELETE",
            &format!("/api/workspaces/{ws}/review-comments/{id}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(c.list(ws).await.is_empty());
}

#[tokio::test]
async fn drops_every_comment_when_the_workspace_is_archived() {
    let c = Ctx::new().await;
    let (ws, repo) = c.workspace_with_repo("review").await;
    c.post(ws, at(repo, "Only useful until this lands.")).await;
    let result = service::archive_workspace(&c.api.state, ws, ArchiveWorkspaceInput::default())
        .await
        .unwrap();
    assert_eq!(result.status, WorkspaceStatus::Archived);
    assert!(c.list(ws).await.is_empty());
}

// A partial archive stays reopenable, so the review has to survive it too.
#[tokio::test]
async fn keeps_the_comments_when_a_worktree_refuses_to_be_removed() {
    let seen = Arc::new(std::sync::Mutex::new(String::new()));
    let dirty = FakeGitRunner::new(move |args| {
        let arg = |i: usize| args.get(i).map(String::as_str);
        if arg(0) == Some("worktree")
            && arg(1) == Some("remove")
            && !args.iter().any(|a| a == "--force")
        {
            *seen.lock().unwrap() = arg(2).unwrap_or("").to_string();
            return exit(1, "worktree contains modified files");
        }
        // The refused worktree stays listed, since git still has it registered.
        if arg(0) == Some("worktree") && arg(1) == Some("list") {
            return stdout(&format!("worktree {}\0\0", seen.lock().unwrap()));
        }
        fake_answer(args)
    });
    let c = Ctx::with_git(dirty).await;
    let (ws, repo) = c.workspace_with_repo("review").await;
    c.post(ws, at(repo, "Still needed: this archive did not finish."))
        .await;
    let result = service::archive_workspace(&c.api.state, ws, ArchiveWorkspaceInput::default())
        .await
        .unwrap();
    assert_eq!(result.status, WorkspaceStatus::Archiving);
    assert_eq!(
        c.bodies(ws).await,
        vec!["Still needed: this archive did not finish."]
    );
}
