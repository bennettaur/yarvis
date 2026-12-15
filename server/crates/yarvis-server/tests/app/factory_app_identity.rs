//! Tests for factory builds on a repo that uses the GitHub App: the identity
//! a build takes, the read-only token its `gh` gets, and approving and
//! merging the bot's PR. GitHub is the fake from `github.rs`; the app's JWTs
//! are signed by a fake signer, so no key is involved.

use std::path::Path;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use hmac::{Hmac, Mac};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sha2::Sha256;
use tower::ServiceExt;
use uuid::Uuid;
use yarvis_forge::github::app::AppJwtSigner;
use yarvis_server::features::factory::app_identity::builder_uses_app;
use yarvis_server::features::factory::engine::tick;
use yarvis_server::features::factory::report::{CompleteInput, complete_step};
use yarvis_server::features::factory::steps::{StepOutcome, bound_step};
use yarvis_server::features::github::State as Forge;
use yarvis_server::features::session_router;
use yarvis_server::settings::TextField;

use crate::common::features::Api;
use crate::factory::{add_repo, no_background_ticks, queue, run, tick_to_build};
use crate::github::{Fake, Seen, json_reply, setup_with};
use crate::issues::offline_workspaces;

struct FakeSigner;

impl AppJwtSigner for FakeSigner {
    fn sign_rs256(&self, _message: &[u8]) -> Result<Vec<u8>, String> {
        Ok(b"not-a-signature".to_vec())
    }
}

/// The published commit the fake PR's head is at.
const PUBLISHED: &str = "1111111111111111111111111111111111111111";

struct AppBuild {
    api: Api,
    fake: Fake,
    run_id: Uuid,
    workspace_id: Uuid,
    _root: tempfile::TempDir,
}

impl AppBuild {
    /// A run building on a repo set to the app identity, through the repo
    /// route the Settings page uses.
    async fn start() -> Self {
        let (mut api, fake) = setup_with(Some("ghp_user"), |endpoints| {
            Forge::with_app_signer(endpoints, Arc::new(FakeSigner))
        })
        .await;
        let root = offline_workspaces(&mut api);
        no_background_ticks(&mut api);
        api.state
            .settings
            .set_text_field(TextField::FactoryGithubAppClientId, Some("Iv1.test".into()))
            .unwrap();
        let repo = add_repo(&api).await;
        let (status, body) = api
            .call(
                "PATCH",
                &format!("/api/repos/{repo}"),
                Some(json!({ "githubIdentity": "app" })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["githubIdentity"], "app");
        let queued = queue(&api, repo, 7).await;
        let workspace_id = tick_to_build(&api, queued.id).await;
        Self {
            api,
            fake,
            run_id: queued.id,
            workspace_id,
            _root: root,
        }
    }

    fn db(&self) -> &sqlx::PgPool {
        self.api.db()
    }

    /// Puts the run where a publish leaves it: its PR open as the bot, at
    /// the commit the engine published.
    async fn publish(&self) {
        sqlx::query(
            "UPDATE factory_runs SET status = 'pr_open', pr_number = 5,
                    pr_url = 'https://github.com/acme/widget/pull/5', published_head_sha = $2,
                    pr_branch = 'factory-7'
             WHERE id = $1",
        )
        .bind(self.run_id)
        .bind(PUBLISHED)
        .execute(self.db())
        .await
        .unwrap();
        sqlx::query("UPDATE factory_steps SET status = 'done' WHERE run_id = $1")
            .bind(self.run_id)
            .execute(self.db())
            .await
            .unwrap();
    }

    async fn open_request(&self) -> Option<(Uuid, String)> {
        sqlx::query_as(
            "SELECT id, purpose FROM factory_requests WHERE run_id = $1 AND status = 'open'",
        )
        .bind(self.run_id)
        .fetch_optional(self.db())
        .await
        .unwrap()
    }

    async fn credential(&self, session_key: &str) -> (StatusCode, Value) {
        let mut mac =
            Hmac::<Sha256>::new_from_slice(self.api.state.session_tokens.signing_key.as_bytes())
                .unwrap();
        mac.update(format!("session:{session_key}").as_bytes());
        let token: String = mac
            .finalize()
            .into_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let request = Request::post("/ingest/github-credential")
            .header(
                "authorization",
                format!("Bearer {}", self.api.state.session_tokens.attention),
            )
            .header("x-yarvis-session-key", session_key)
            .header("x-yarvis-session-token", token)
            .body(Body::empty())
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
}

/// The fake GitHub as the app and the user see it. `head` is the PR's head;
/// `review` is the state GitHub gives the user's recorded review.
fn github(fake: &Fake, head: &'static str, review: &'static str) {
    fake.answer(move |seen: &Seen| match (seen.method.as_str(), seen.path.as_str()) {
        ("GET", "/repos/acme/widget/installation") => json_reply(200, &json!({ "id": 42 })),
        ("POST", "/app/installations/42/access_tokens") => json_reply(
            201,
            &json!({ "token": "ghs_installation", "expires_at": "2026-12-14T13:00:00Z" }),
        ),
        ("POST", "/repos/acme/widget/pulls/5/reviews") => json_reply(
            200,
            &json!({ "id": 9, "state": "APPROVED", "commit_id": seen.body["commit_id"] }),
        ),
        ("GET", "/repos/acme/widget/pulls/5/reviews/9") => json_reply(
            200,
            &json!({ "id": 9, "state": review, "commit_id": PUBLISHED, "user": { "login": "me" } }),
        ),
        ("GET", "/repos/acme/widget/pulls/5/reviews") => json_reply(200, &json!([])),
        ("GET", "/repos/acme/widget/pulls/5") => json_reply(200, &json!({ "draft": true })),
        ("POST", "/graphql") => json_reply(
            200,
            &json!({ "data": { "repository": { "pullRequest": {
                "id": "PR_node",
                "state": "OPEN",
                "merged": false,
                "mergeable": "MERGEABLE",
                "mergeStateStatus": "CLEAN",
                "headRefOid": head,
                "commits": { "nodes": [{ "commit": { "statusCheckRollup": { "contexts": {
                    "nodes": [{ "__typename": "CheckRun", "status": "COMPLETED",
                                "conclusion": "SUCCESS" }]
                } } } }] }
            } } } }),
        ),
        _ => json_reply(404, &json!({ "message": "Not Found" })),
    });
}

fn merged(fake: &Fake) -> bool {
    fake.seen().iter().any(|s| {
        s.path == "/graphql"
            && s.body["query"]
                .as_str()
                .is_some_and(|q| q.contains("mergePullRequest"))
    })
}

#[tokio::test]
async fn a_build_on_an_app_repo_takes_the_app_identity_and_its_brief() {
    let build = AppBuild::start().await;
    let started = run(&build.api, build.run_id).await;
    assert_eq!(started.github_identity.as_deref(), Some("app"));
    assert!(
        builder_uses_app(&build.api.state, build.workspace_id)
            .await
            .unwrap()
    );
    let brief: String =
        sqlx::query_scalar("SELECT pending_issue_prompt FROM workspaces WHERE id = $1")
            .bind(build.workspace_id)
            .fetch_one(build.db())
            .await
            .unwrap();
    assert!(brief.contains("Don't push and don't open a\n   pull request"));
    assert!(!brief.contains("link_pull_request"));
}

#[tokio::test]
async fn a_build_on_a_user_repo_keeps_the_users_identity() {
    let mut api = Api::new().await;
    let _root = offline_workspaces(&mut api);
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    let queued = queue(&api, repo, 7).await;
    let workspace_id = tick_to_build(&api, queued.id).await;
    assert_eq!(
        run(&api, queued.id).await.github_identity.as_deref(),
        Some("user")
    );
    assert!(!builder_uses_app(&api.state, workspace_id).await.unwrap());
}

#[tokio::test]
async fn the_build_terminal_gets_a_read_only_token_for_its_repo_only() {
    let build = AppBuild::start().await;
    github(&build.fake, PUBLISHED, "APPROVED");
    let (status, body) = build
        .credential(&format!("ws-claude:{}", build.workspace_id))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["token"], "ghs_installation");
    let asked = build
        .fake
        .seen()
        .into_iter()
        .find(|s| s.path == "/app/installations/42/access_tokens")
        .expect("a token request");
    assert_eq!(asked.body["repositories"], json!(["widget"]));
    let permissions = asked.body["permissions"].as_object().unwrap();
    assert!(!permissions.is_empty());
    assert!(permissions.values().all(|v| v == "read"), "{permissions:?}");

    // Another terminal, even with its own valid session token, gets nothing.
    let (status, _) = build
        .credential(&format!("ws-claude:{}", Uuid::new_v4()))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn approving_submits_the_users_review_on_the_published_head_and_the_tick_merges() {
    let build = AppBuild::start().await;
    github(&build.fake, PUBLISHED, "APPROVED");
    build.publish().await;

    tick(&build.api.state).await.unwrap();
    let (request, purpose) = build.open_request().await.expect("an approval request");
    assert_eq!(purpose, "approve_pr");
    assert!(
        !merged(&build.fake),
        "nothing merges before the user approves"
    );

    let (status, body) = build
        .api
        .call(
            "POST",
            &format!("/api/factory/requests/{request}/answer"),
            Some(json!({ "choice": "Approve" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let review = build
        .fake
        .seen()
        .into_iter()
        .find(|s| s.method == "POST" && s.path == "/repos/acme/widget/pulls/5/reviews")
        .expect("the user's approval");
    assert_eq!(review.body["event"], "APPROVE");
    assert_eq!(review.body["commit_id"], PUBLISHED);
    let approved = run(&build.api, build.run_id).await;
    assert_eq!(approved.approval_review_id, Some(9));
    assert_eq!(approved.approval_sha.as_deref(), Some(PUBLISHED));

    tick(&build.api.state).await.unwrap();
    assert!(merged(&build.fake));
    let merge = build
        .fake
        .seen()
        .into_iter()
        .find(|s| {
            s.body["query"]
                .as_str()
                .is_some_and(|q| q.contains("mergePullRequest"))
        })
        .unwrap();
    assert_eq!(merge.body["variables"]["head"], PUBLISHED);
    assert_eq!(run(&build.api, build.run_id).await.status, "merged");
}

#[tokio::test]
async fn a_pr_whose_head_moved_past_the_published_commit_cant_be_approved() {
    let build = AppBuild::start().await;
    github(
        &build.fake,
        "2222222222222222222222222222222222222222",
        "APPROVED",
    );
    build.publish().await;
    tick(&build.api.state).await.unwrap();
    let (request, _) = build.open_request().await.expect("an approval request");

    let (status, body) = build
        .api
        .call(
            "POST",
            &format!("/api/factory/requests/{request}/answer"),
            Some(json!({ "choice": "Approve" })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        !build
            .fake
            .seen()
            .iter()
            .any(|s| s.path == "/repos/acme/widget/pulls/5/reviews" && s.method == "POST")
    );
    assert_eq!(build.open_request().await.map(|r| r.0), Some(request));
}

#[tokio::test]
async fn a_dismissed_approval_is_asked_for_again_instead_of_merging() {
    let build = AppBuild::start().await;
    github(&build.fake, PUBLISHED, "DISMISSED");
    build.publish().await;
    sqlx::query("UPDATE factory_runs SET approval_review_id = 9, approval_sha = $2 WHERE id = $1")
        .bind(build.run_id)
        .bind(PUBLISHED)
        .execute(build.db())
        .await
        .unwrap();

    tick(&build.api.state).await.unwrap();
    assert!(!merged(&build.fake));
    let lapsed = run(&build.api, build.run_id).await;
    assert_eq!(lapsed.approval_review_id, None);
    assert_eq!(lapsed.status, "pr_open");
    let (_, purpose) = build
        .open_request()
        .await
        .expect("a fresh approval request");
    assert_eq!(purpose, "approve_pr");
}

// ---- publishing the builder's commits ----

/// Runs git in `dir` with a throwaway identity and no signing.
fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args([
            "-c",
            "user.name=Builder",
            "-c",
            "user.email=builder@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// A clone of a one-commit `main` with the builder's branch `factory-7` on
/// top of it, holding `change`'s commits. Returns the clone and the fork
/// point.
fn builder_clone(dir: &Path, change: impl FnOnce(&Path)) -> (std::path::PathBuf, String) {
    let origin = dir.join("origin.git");
    std::fs::create_dir_all(&origin).unwrap();
    git(&origin, &["init", "--bare", "-q"]);
    let clone = dir.join("clone");
    git(dir, &["clone", "-q", origin.to_str().unwrap(), "clone"]);
    std::fs::write(clone.join("README.md"), "hello\n").unwrap();
    std::fs::write(clone.join("old.txt"), "old\n").unwrap();
    git(&clone, &["add", "."]);
    git(&clone, &["commit", "-q", "-m", "Initial"]);
    git(&clone, &["push", "-q", "origin", "HEAD:main"]);
    git(&clone, &["fetch", "-q", "origin"]);
    let fork = git(&clone, &["rev-parse", "HEAD"]);
    git(&clone, &["checkout", "-q", "-b", "factory-7"]);
    change(&clone);
    git(&clone, &["checkout", "-q", "main"]);
    (clone, fork)
}

impl AppBuild {
    async fn point_at(&self, clone: &Path) {
        sqlx::query(
            "UPDATE repos SET primary_clone_path = $2
             WHERE id = (SELECT repo_id FROM factory_runs WHERE id = $1)",
        )
        .bind(self.run_id)
        .bind(clone.to_str().unwrap())
        .execute(self.db())
        .await
        .unwrap();
        sqlx::query(
            "UPDATE workspace_repos SET branch = 'factory-7', base_branch = 'main'
             WHERE workspace_id = $1",
        )
        .bind(self.workspace_id)
        .execute(self.db())
        .await
        .unwrap();
    }

    async fn report_done(&self) -> Value {
        let key = format!("ws-claude:{}", self.workspace_id);
        let step = bound_step(self.db(), &key)
            .await
            .unwrap()
            .expect("a live build step");
        match complete_step(
            &self.api.state,
            step,
            &key,
            CompleteInput {
                outcome: StepOutcome::Done,
                summary: "Added a.txt. @someone".into(),
                data: None,
            },
        )
        .await
        {
            Ok(reply) => reply,
            Err(e) => panic!("the report was refused: {e:?}"),
        }
    }
}

/// The fake GitHub for a first publish: no PR branch yet, `main` holding the
/// fork point, and the commit and PR made as asked.
fn github_for_publish(fake: &Fake) {
    fake.answer(
        move |seen: &Seen| match (seen.method.as_str(), seen.path.as_str()) {
            ("GET", "/repos/acme/widget/installation") => json_reply(200, &json!({ "id": 42 })),
            ("POST", "/app/installations/42/access_tokens") => json_reply(
                201,
                &json!({ "token": "ghs_installation", "expires_at": "2026-12-14T13:00:00Z" }),
            ),
            ("GET", p) if p.starts_with("/repos/acme/widget/compare/") => {
                json_reply(200, &json!({ "status": "ahead", "ahead_by": 0 }))
            }
            ("POST", "/repos/acme/widget/git/refs") => json_reply(201, &json!({ "ref": "x" })),
            ("POST", "/graphql") => json_reply(
                200,
                &json!({ "data": { "createCommitOnBranch": { "commit": { "oid": PUBLISHED } } } }),
            ),
            ("POST", "/repos/acme/widget/pulls") => json_reply(
                201,
                &json!({ "number": 5, "html_url": "https://github.com/acme/widget/pull/5" }),
            ),
            _ => json_reply(404, &json!({ "message": "Not Found" })),
        },
    );
}

#[tokio::test]
async fn done_publishes_the_builders_commits_as_one_bot_commit_and_opens_the_pr() {
    let build = AppBuild::start().await;
    github_for_publish(&build.fake);
    let dir = tempfile::tempdir().unwrap();
    let (clone, fork) = builder_clone(dir.path(), |clone| {
        std::fs::write(clone.join("a.txt"), "new file\n").unwrap();
        std::fs::write(clone.join("README.md"), "hello again\n").unwrap();
        std::fs::remove_file(clone.join("old.txt")).unwrap();
        git(clone, &["add", "-A"]);
        git(
            clone,
            &[
                "commit",
                "-q",
                "-m",
                "Add a.txt",
                "-m",
                "Co-authored-by: Someone <x@example.com>",
            ],
        );
    });
    build.point_at(&clone).await;

    let reply = build.report_done().await;
    assert_eq!(reply["status"], "done", "{reply}");
    assert_eq!(reply["prNumber"], 5);

    let seen = build.fake.seen();
    let branch = seen
        .iter()
        .find(|s| s.path == "/repos/acme/widget/git/refs")
        .expect("the PR branch is created");
    assert_eq!(branch.body["ref"], "refs/heads/factory-7");
    assert_eq!(branch.body["sha"], fork);
    let commit = seen
        .iter()
        .find(|s| s.path == "/graphql")
        .expect("the commit is made through GraphQL");
    let input = &commit.body["variables"]["input"];
    assert_eq!(input["expectedHeadOid"], fork);
    assert_eq!(input["message"]["headline"], "Add a.txt");
    let additions = input["fileChanges"]["additions"].as_array().unwrap();
    let mut paths: Vec<&str> = additions
        .iter()
        .map(|a| a["path"].as_str().unwrap())
        .collect();
    paths.sort();
    assert_eq!(paths, ["README.md", "a.txt"]);
    assert_eq!(
        input["fileChanges"]["deletions"],
        json!([{ "path": "old.txt" }])
    );
    let pr = seen
        .iter()
        .find(|s| s.path == "/repos/acme/widget/pulls")
        .expect("the PR is opened");
    assert_eq!(pr.body["draft"], true);
    assert_eq!(pr.body["head"], "factory-7");
    let body = pr.body["body"].as_str().unwrap();
    assert!(body.starts_with("Closes #7"));
    assert!(body.contains("```text\nAdded a.txt. @someone\n```"));

    let done = run(&build.api, build.run_id).await;
    assert_eq!(done.status, "pr_open");
    assert_eq!(done.pr_number, Some(5));
    assert_eq!(done.published_head_sha.as_deref(), Some(PUBLISHED));
    assert_eq!(done.pr_branch.as_deref(), Some("factory-7"));
    let (_, purpose) = build.open_request().await.expect("an approval request");
    assert_eq!(purpose, "approve_pr");
}

#[tokio::test]
async fn a_change_the_api_cant_carry_holds_the_step_for_the_user() {
    let build = AppBuild::start().await;
    github_for_publish(&build.fake);
    let dir = tempfile::tempdir().unwrap();
    let (clone, _) = builder_clone(dir.path(), |clone| {
        let script = clone.join("run.sh");
        std::fs::write(&script, "#!/bin/sh\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        git(clone, &["add", "-A"]);
        git(clone, &["commit", "-q", "-m", "Add a script"]);
    });
    build.point_at(&clone).await;

    let reply = build.report_done().await;
    assert_eq!(reply["status"], "waiting", "{reply}");
    assert!(
        !build.fake.seen().iter().any(|s| s.path == "/graphql"),
        "nothing is published"
    );
    let held = run(&build.api, build.run_id).await;
    assert_eq!(held.status, "building");
    assert_eq!(held.published_head_sha, None);
    let (_, purpose) = build.open_request().await.expect("an escalation");
    assert_eq!(purpose, "publish_failed");
    let body: String = sqlx::query_scalar(
        "SELECT body FROM factory_requests WHERE run_id = $1 AND status = 'open'",
    )
    .bind(build.run_id)
    .fetch_one(build.db())
    .await
    .unwrap();
    assert!(body.contains("run.sh has the executable bit set"), "{body}");
}
