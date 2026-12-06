//! list_repos, get_repo_playbook, register_repo, list_repo_issues and
//! start_work_on_issue.

use std::sync::{Arc, Mutex};

use axum::http::Method;
use serde_json::{Value, json};
use yarvis_git::runner::{GitFuture, GitRunOptions, GitRunner};
use yarvis_git::{FakeGitRunner, GitError, GitRunResult};
use yarvis_server::features::workspaces::playbooks::{PlaybookInput, normalize_playbooks};
use yarvis_server::features::workspaces::service::{self, CreateRepoInput};
use yarvis_server::features::workspaces::tools::WorkspaceToolSeams;

use super::{Ctx, fake_github, id_of, ok_git};
use crate::common::features::fenced_under;

async fn repo_with(ctx: &Ctx, input: CreateRepoInput) -> service::Repo {
    service::create_repo(ctx.api.db(), ctx.root.path(), input)
        .await
        .unwrap()
}

async fn repo_count(ctx: &Ctx) -> usize {
    service::list_repos(ctx.api.db()).await.unwrap().len()
}

#[tokio::test]
async fn list_repos_returns_registered_repos() {
    let ctx = Ctx::new().await;
    ctx.repo("https://github.com/acme/widget.git").await;

    let result = ctx.run("list_repos", json!({})).await;

    assert_eq!(result.as_array().unwrap().len(), 1);
    assert_eq!(result[0]["name"], "widget");
}

#[tokio::test]
async fn get_repo_playbook_returns_the_filled_prompts_by_repo_name_or_owner_repo() {
    let ctx = Ctx::new().await;
    let playbooks: PlaybookInput = serde_json::from_value(json!({
        "deploy": "  Run the deploy workflow.  ",
        "reviewBeforeMerge": "Two approvals.",
        "revert": "",
        "pickReviewer": null,
    }))
    .unwrap();
    repo_with(
        &ctx,
        CreateRepoInput {
            clone_url: "https://github.com/acme/widget.git".into(),
            playbooks: Some(normalize_playbooks(&playbooks)),
            ..CreateRepoInput::default()
        },
    )
    .await;
    ctx.repo("https://github.com/acme/gadget.git").await;

    let by_name = ctx
        .run("get_repo_playbook", json!({ "repo": "Widget" }))
        .await;
    let by_full_name = ctx
        .run("get_repo_playbook", json!({ "repo": "acme/widget" }))
        .await;
    let empty = ctx
        .run("get_repo_playbook", json!({ "repo": "gadget" }))
        .await;

    assert_eq!(
        by_name,
        json!({
            "repo": "acme/widget",
            "playbook": { "deploy": "Run the deploy workflow.", "reviewBeforeMerge": "Two approvals." },
        })
    );
    assert_eq!(by_full_name, by_name);
    assert_eq!(empty, json!({ "repo": "acme/gadget", "playbook": {} }));
}

#[tokio::test]
async fn get_repo_playbook_says_so_for_an_unknown_repo_and_asks_for_owner_repo_when_a_name_is_shared()
 {
    let ctx = Ctx::new().await;
    for url in [
        "https://github.com/acme/widget.git",
        "https://github.com/other/widget.git",
    ] {
        repo_with(
            &ctx,
            CreateRepoInput {
                clone_url: url.into(),
                name: Some("app".into()),
                ..CreateRepoInput::default()
            },
        )
        .await;
    }

    let missing = ctx
        .run("get_repo_playbook", json!({ "repo": "nope" }))
        .await;
    let shared = ctx.run("get_repo_playbook", json!({ "repo": "app" })).await;

    assert!(missing["error"].as_str().unwrap().contains("not found"));
    assert!(shared["error"].as_str().unwrap().contains("owner/repo"));
    let mut candidates: Vec<&str> = shared["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_str().unwrap())
        .collect();
    candidates.sort();
    assert_eq!(candidates, ["acme/widget", "other/widget"]);
}

#[tokio::test]
async fn list_repos_says_which_tracker_each_repos_tickets_go_to() {
    let ctx = Ctx::new().await;
    repo_with(
        &ctx,
        CreateRepoInput {
            clone_url: "https://github.com/acme/widget.git".into(),
            tracker: Some(
                serde_json::from_value(json!({ "provider": "jira", "projectKey": "WID" })).unwrap(),
            ),
            ..CreateRepoInput::default()
        },
    )
    .await;
    ctx.repo("https://github.com/acme/gadget.git").await;

    let result = ctx.run("list_repos", json!({})).await;

    let tracker = |name: &str| {
        result
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["name"] == name)
            .unwrap()["tracker"]
            .clone()
    };
    assert_eq!(
        tracker("widget"),
        json!({ "provider": "jira", "projectKey": "WID" })
    );
    assert_eq!(tracker("gadget"), Value::Null);
}

#[tokio::test]
async fn list_repos_and_create_workspace_session_name_register_repo_in_their_descriptions() {
    let ctx = Ctx::new().await;
    let family = ctx.family(WorkspaceToolSeams::default(), false);
    for name in ["list_repos", "create_workspace_session"] {
        let tool = family
            .tools
            .iter()
            .find(|t| t.tool.spec().name == name)
            .unwrap();
        let description = tool.tool.spec().description.clone().unwrap();
        assert!(description.contains("register_repo"), "{name}");
    }
}

/// A GitHub issue as the REST API returns one.
fn issue(number: i64, title: &str) -> Value {
    json!({
        "number": number,
        "title": title,
        "body": "The widget is broken.",
        "state": "open",
        "html_url": format!("https://github.com/acme/widget/issues/{number}"),
        "user": { "login": "octocat" },
        "assignees": [],
        "labels": [{ "name": "bug", "color": null }],
        "comments": 0,
        "created_at": "2026-07-01T00:00:00Z",
        "updated_at": "2026-07-01T00:00:00Z",
    })
}

/// The sidecar's `fakeGitHub`: one open issue, #99, and every write accepted.
/// `fail` names a path fragment to answer with `(status, message)`.
fn github_answer(
    fail: Option<(&'static str, u16, &'static str)>,
) -> impl Fn(&Method, &str, &str) -> (u16, String) + Send + Sync + 'static {
    move |method, path, _| {
        if let Some((fragment, status, message)) = fail
            && path.contains(fragment)
        {
            return (status, json!({ "message": message }).to_string());
        }
        let bare = path.split('?').next().unwrap_or(path);
        match (method.as_str(), bare) {
            ("GET", "/user") => (200, json!({ "login": "octocat", "id": 1 }).to_string()),
            ("GET", "/repos/acme/widget/issues") => {
                (200, json!([issue(99, "Fix the widget")]).to_string())
            }
            ("GET", p) if p.ends_with("/comments") => (200, "[]".into()),
            ("GET", p) if p.starts_with("/repos/acme/widget/issues/") => {
                let number = p.rsplit('/').next().unwrap().parse().unwrap();
                (200, issue(number, "Fix the widget").to_string())
            }
            ("GET", p) if p.contains("/labels/") => {
                (200, json!({ "name": "in progress" }).to_string())
            }
            _ => (200, "{}".into()),
        }
    }
}

/// What the tools wrote to GitHub: the assignees and the labels.
fn writes(calls: &fake_github::Calls) -> (Vec<Value>, Vec<Value>) {
    let lines = calls.lines();
    let posted: Vec<(String, Value)> = lines
        .iter()
        .filter(|l| l.starts_with("POST "))
        .cloned()
        .zip(calls.bodies("POST"))
        .collect();
    let assigned = posted
        .iter()
        .filter(|(l, _)| l.ends_with("/assignees"))
        .map(|(_, b)| b["assignees"].clone())
        .collect();
    let labeled = posted
        .iter()
        .filter(|(l, _)| l.ends_with("/issues/99/labels"))
        .map(|(_, b)| b["labels"].clone())
        .collect();
    (assigned, labeled)
}

async fn with_github(ctx: &mut Ctx) -> fake_github::Calls {
    ctx.configure_github();
    fake_github::install(&mut ctx.api, github_answer(None)).await
}

mod list_repo_issues {
    use super::*;

    #[tokio::test]
    async fn returns_a_repos_open_issues() {
        let mut ctx = Ctx::new().await;
        with_github(&mut ctx).await;
        let repo = ctx.repo("https://github.com/acme/widget.git").await;

        let result = ctx
            .run("list_repo_issues", json!({ "repoId": repo.id }))
            .await;

        let issues = result["issues"].as_array().unwrap();
        assert_eq!(issues.len(), 1, "{result}");
        assert_eq!(issues[0]["number"], 99);
        // The title is the filer's text, so it comes back fenced as data.
        assert_eq!(
            issues[0]["title"],
            fenced_under(&result["warning"], "ticket-text", "Fix the widget")
        );
    }

    #[tokio::test]
    async fn errors_without_a_github_client() {
        let ctx = Ctx::new().await;
        let repo = ctx.repo("https://github.com/acme/widget.git").await;

        let result = ctx
            .run("list_repo_issues", json!({ "repoId": repo.id }))
            .await;

        assert!(
            result["error"]
                .as_str()
                .unwrap()
                .contains("GitHub token not configured")
        );
    }

    #[tokio::test]
    async fn forwards_the_viewer_login_when_assigned_to_me_is_set() {
        let mut ctx = Ctx::new().await;
        let calls = with_github(&mut ctx).await;
        let repo = ctx.repo("https://github.com/acme/widget.git").await;

        ctx.run(
            "list_repo_issues",
            json!({ "repoId": repo.id, "assignedToMe": true }),
        )
        .await;

        let listed = calls
            .lines()
            .into_iter()
            .find(|l| l.starts_with("GET /repos/acme/widget/issues?"))
            .unwrap();
        assert!(listed.contains("assignee=octocat"), "{listed}");
    }

    #[tokio::test]
    async fn surfaces_a_github_error_as_a_tool_error() {
        let mut ctx = Ctx::new().await;
        ctx.configure_github();
        fake_github::install(
            &mut ctx.api,
            github_answer(Some(("/issues", 502, "github /issues -> 502"))),
        )
        .await;
        let repo = ctx.repo("https://github.com/acme/widget.git").await;

        let result = ctx
            .run("list_repo_issues", json!({ "repoId": repo.id }))
            .await;

        assert!(
            result["error"].as_str().unwrap().contains("502"),
            "{result}"
        );
    }
}

mod start_work_on_issue {
    use super::*;

    fn start(repo_id: impl ToString) -> Value {
        json!({
            "repoId": repo_id.to_string(),
            "issueNumber": 99,
            "assignSelf": true,
            "applyLabel": true,
        })
    }

    async fn links(ctx: &Ctx) -> Vec<(String, Option<uuid::Uuid>, String)> {
        sqlx::query_as("SELECT external_id, workspace_id, local_status::text FROM issue_links")
            .fetch_all(ctx.api.db())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn provisions_links_the_issue_assigns_and_starts_a_session() {
        let mut ctx = Ctx::new().await;
        let calls = with_github(&mut ctx).await;
        let repo = ctx.repo("https://github.com/acme/widget.git").await;

        let result = ctx.run("start_work_on_issue", start(repo.id)).await;

        assert!(result.get("error").is_none(), "{result}");
        assert_eq!(result["status"], "active");
        let started = ctx.started();
        assert_eq!(started.len(), 1);
        assert_eq!(
            result["sessionKey"],
            format!("ws-claude:{}", started[0].workspace_id)
        );
        assert_eq!(result["issue"]["number"], 99);
        assert_eq!(result["warnings"], json!([]));
        // The session launches at the workspace root, where .yarvis/brief.md is
        // seeded, not inside the lone repo's worktree.
        let workspace_id = id_of(&result["workspaceId"]);
        let detail = ctx.detail(workspace_id).await;
        assert_eq!(started[0].cwd, detail.root_path);
        // The seeded prompt is readable by the relative path the session opens.
        let brief =
            std::fs::read_to_string(std::path::Path::new(&started[0].cwd).join(".yarvis/brief.md"))
                .unwrap();
        assert!(brief.contains("The widget is broken."));
        let (assigned, labeled) = writes(&calls);
        assert_eq!(assigned, [json!(["octocat"])]);
        assert_eq!(labeled, [json!(["in progress"])]);
        assert_eq!(
            links(&ctx).await,
            [(
                "99".to_string(),
                Some(workspace_id),
                "in_progress".to_string()
            )]
        );
    }

    #[tokio::test]
    async fn keeps_a_failed_github_write_as_a_warning_and_still_starts() {
        let mut ctx = Ctx::new().await;
        ctx.configure_github();
        fake_github::install(
            &mut ctx.api,
            github_answer(Some(("/assignees", 403, "read-only token"))),
        )
        .await;
        let repo = ctx.repo("https://github.com/acme/widget.git").await;

        let result = ctx.run("start_work_on_issue", start(repo.id)).await;

        // The GitHub write failed but the workspace and session still succeeded.
        assert_eq!(result["status"], "active", "{result}");
        assert!(result["sessionKey"].is_string());
        assert!(
            result["warnings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|w| w.as_str().unwrap().contains("could not assign issue")),
            "{result}"
        );
    }

    #[tokio::test]
    async fn does_not_link_or_touch_github_when_provisioning_fails() {
        let mut ctx = Ctx::new().await;
        let calls = with_github(&mut ctx).await;
        ctx.use_git(Arc::new(FakeGitRunner::new(|args| {
            if args[0] == "worktree" && args.get(1).map(String::as_str) == Some("add") {
                return yarvis_git::runner::exit(1, "boom");
            }
            ok_git(args)
        })));
        let repo = ctx.repo("https://github.com/acme/widget.git").await;

        let result = ctx.run("start_work_on_issue", start(repo.id)).await;

        assert!(result["error"].is_string(), "{result}");
        assert_eq!(result["status"], "error");
        assert!(ctx.started().is_empty());
        assert!(links(&ctx).await.is_empty());
        assert_eq!(writes(&calls), (vec![], vec![]));
    }

    #[tokio::test]
    async fn errors_without_a_github_client() {
        let ctx = Ctx::new().await;
        let repo = ctx.repo("https://github.com/acme/widget.git").await;

        let result = ctx.run("start_work_on_issue", start(repo.id)).await;

        assert!(
            result["error"]
                .as_str()
                .unwrap()
                .contains("GitHub token not configured")
        );
    }

    #[tokio::test]
    async fn refuses_a_harness_the_assistant_may_not_start_before_touching_anything() {
        let mut ctx = Ctx::new().await;
        ctx.use_harness_settings(json!({}));
        let calls = with_github(&mut ctx).await;
        let repo = ctx.repo("https://github.com/acme/widget.git").await;
        let mut input = start(repo.id);
        input["harness"] = json!("locked");

        let result = ctx.run("start_work_on_issue", input).await;

        assert!(
            result["error"]
                .as_str()
                .unwrap()
                .contains("not a harness you may start"),
            "{result}"
        );
        assert!(ctx.started().is_empty());
        assert!(calls.lines().is_empty());
        let workspaces: i64 = sqlx::query_scalar("SELECT count(*) FROM workspaces")
            .fetch_one(ctx.api.db())
            .await
            .unwrap();
        assert_eq!(workspaces, 0);
    }

    #[tokio::test]
    async fn launches_the_harness_the_user_named() {
        let mut ctx = Ctx::new().await;
        ctx.use_harness_settings(json!({}));
        with_github(&mut ctx).await;
        let repo = ctx.repo("https://github.com/acme/widget.git").await;

        let result = ctx
            .run(
                "start_work_on_issue",
                json!({
                    "repoId": repo.id,
                    "issueNumber": 99,
                    "assignSelf": false,
                    "applyLabel": false,
                    "harness": "pi",
                }),
            )
            .await;

        assert!(result.get("error").is_none(), "{result}");
        assert_eq!(ctx.started()[0].harness.as_deref(), Some("pi"));
    }
}

mod register_repo {
    use super::*;

    /// Records every git call and answers ls-remote with `ls_remote`; the
    /// rest as [`ok_git`] does. An `Err` is a command that couldn't finish,
    /// such as a timeout.
    struct RemoteRunner {
        ls_remote: Box<dyn Fn() -> Result<GitRunResult, String> + Send + Sync>,
        calls: Mutex<Vec<Vec<String>>>,
    }

    impl RemoteRunner {
        fn new(
            ls_remote: impl Fn() -> Result<GitRunResult, String> + Send + Sync + 'static,
        ) -> Arc<Self> {
            Arc::new(Self {
                ls_remote: Box::new(ls_remote),
                calls: Mutex::default(),
            })
        }

        fn calls(&self) -> Vec<Vec<String>> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl GitRunner for RemoteRunner {
        fn run(&self, args: Vec<String>, _opts: GitRunOptions) -> GitFuture<'_> {
            self.calls.lock().unwrap().push(args.clone());
            let result = if args[0] == "ls-remote" {
                (self.ls_remote)().map_err(GitError::Refused)
            } else {
                Ok(ok_git(&args))
            };
            Box::pin(async move { result })
        }
    }

    fn reachable() -> Arc<RemoteRunner> {
        RemoteRunner::new(|| Ok(GitRunResult::default()))
    }

    async fn register(ctx: &mut Ctx, runner: &Arc<RemoteRunner>, repo: &str) -> Value {
        ctx.api.state.workspaces = ctx.api.state.workspaces.with_git(runner.clone());
        ctx.run("register_repo", json!({ "repo": repo })).await
    }

    fn error(result: &Value) -> &str {
        result["error"]
            .as_str()
            .unwrap_or_else(|| panic!("no error: {result}"))
    }

    #[tokio::test]
    async fn builds_the_ssh_url_from_owner_repo() {
        let mut ctx = Ctx::new().await;
        let runner = reachable();
        let result = register(&mut ctx, &runner, "acme/widget").await;
        assert_eq!(result["cloneUrl"], "git@github.com:acme/widget.git");
        assert_eq!(result["alreadyRegistered"], false);
        assert!(result["note"].as_str().unwrap().contains("Settings"));
        assert!(runner.calls().contains(&vec![
            "ls-remote".to_string(),
            "git@github.com:acme/widget.git".to_string()
        ]));
    }

    #[tokio::test]
    async fn drops_a_trailing_git_from_the_shorthand() {
        let mut ctx = Ctx::new().await;
        let result = register(&mut ctx, &reachable(), "acme/widget.git").await;
        assert_eq!(result["cloneUrl"], "git@github.com:acme/widget.git");
    }

    #[tokio::test]
    async fn refuses_dot_or_dot_dot_in_the_shorthand() {
        let mut ctx = Ctx::new().await;
        let runner = reachable();
        for bad in ["../widget", "acme/..", "./x"] {
            let result = register(&mut ctx, &runner, bad).await;
            assert!(
                error(&result).contains("unsafe owner or repo name"),
                "{bad}"
            );
        }
        assert!(runner.calls().is_empty());
        assert_eq!(repo_count(&ctx).await, 0);
    }

    #[tokio::test]
    async fn refuses_a_full_url_whose_owner_or_repo_is_dot_or_dot_dot() {
        let mut ctx = Ctx::new().await;
        let runner = reachable();
        for bad in [
            "git@evil.example:../widget.git",
            "https://evil.example/acme/..",
        ] {
            let result = register(&mut ctx, &runner, bad).await;
            assert!(
                error(&result).contains("unsafe owner or repo name"),
                "{bad}"
            );
        }
        assert!(runner.calls().is_empty());
        assert_eq!(repo_count(&ctx).await, 0);
    }

    #[tokio::test]
    async fn uses_a_clone_url_as_given() {
        let mut ctx = Ctx::new().await;
        let result = register(
            &mut ctx,
            &reachable(),
            "  https://gitlab.example/team/tool.git ",
        )
        .await;
        assert_eq!(result["cloneUrl"], "https://gitlab.example/team/tool.git");
    }

    #[tokio::test]
    async fn refuses_an_unsafe_transport() {
        let mut ctx = Ctx::new().await;
        let runner = reachable();
        let result = register(&mut ctx, &runner, "ext::sh -c touch% /tmp/pwned").await;
        assert!(
            error(&result).contains("unsupported clone URL transport"),
            "{result}"
        );
        assert!(runner.calls().is_empty());
    }

    #[tokio::test]
    async fn refuses_an_scp_style_url_whose_user_starts_with_a_dash() {
        let mut ctx = Ctx::new().await;
        let runner = reachable();
        let result = register(&mut ctx, &runner, "-ox@github.com:acme/widget.git").await;
        assert!(
            error(&result).contains("unsupported clone URL transport"),
            "{result}"
        );
        assert!(runner.calls().is_empty());
        assert_eq!(repo_count(&ctx).await, 0);
    }

    #[tokio::test]
    async fn finds_a_github_com_repo_under_another_url_form() {
        let mut ctx = Ctx::new().await;
        let existing = ctx.repo("git@github.com:Acme/Widget.git").await;
        let runner = reachable();
        let result = register(&mut ctx, &runner, "https://github.com/acme/widget").await;
        assert_eq!(result["id"], json!(existing.id));
        assert_eq!(result["alreadyRegistered"], true);
        assert!(runner.calls().is_empty());
    }

    #[tokio::test]
    async fn matches_another_host_only_on_the_exact_trimmed_url() {
        let mut ctx = Ctx::new().await;
        ctx.repo("https://gitlab.example/team/tool.git").await;
        let runner = reachable();
        let same = register(&mut ctx, &runner, " https://gitlab.example/team/tool.git ").await;
        assert_eq!(same["alreadyRegistered"], true);
        // The same owner/repo under another URL is not a lookup match; the
        // unique index (exact owner and repo) still refuses it, by name.
        let other = register(&mut ctx, &runner, "https://gitlab.example/team/tool").await;
        assert!(
            error(&other).contains("already registered: tool"),
            "{other}"
        );
        assert_eq!(repo_count(&ctx).await, 1);
    }

    #[tokio::test]
    async fn registers_nothing_when_ls_remote_fails() {
        let mut ctx = Ctx::new().await;
        let runner = RemoteRunner::new(|| {
            Ok(yarvis_git::runner::exit(
                128,
                "ERROR: Repository not found.",
            ))
        });
        let result = register(&mut ctx, &runner, "acme/nope").await;
        assert!(error(&result).contains("repo not found or no access"));
        assert!(error(&result).contains("Repository not found"));
        assert_eq!(repo_count(&ctx).await, 0);
    }

    #[tokio::test]
    async fn registers_nothing_when_ls_remote_times_out() {
        let mut ctx = Ctx::new().await;
        let runner =
            RemoteRunner::new(|| Err("command timed out after 30000ms: git ls-remote x".into()));
        let result = register(&mut ctx, &runner, "acme/slow").await;
        assert!(error(&result).contains("repo not found or no access"));
        assert_eq!(repo_count(&ctx).await, 0);
    }

    #[tokio::test]
    async fn strips_credentials_from_the_git_error() {
        let mut ctx = Ctx::new().await;
        let runner = RemoteRunner::new(|| {
            Ok(yarvis_git::runner::exit(
                128,
                "fatal: Authentication failed for 'https://user:ghp_secret@github.com/acme/x.git/'",
            ))
        });
        let result = register(
            &mut ctx,
            &runner,
            "https://user:ghp_secret@github.com/acme/x.git",
        )
        .await;
        assert!(!result.to_string().contains("ghp_secret"), "{result}");
    }
}
