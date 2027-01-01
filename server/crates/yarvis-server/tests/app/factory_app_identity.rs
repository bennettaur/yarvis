//! Tests for factory builds on a repo that uses the GitHub App: the identity
//! a build takes, the reads its `gh` makes through Yarvis, publishing the builder's
//! commits, and approving and merging the bot's PR. GitHub is the fake from
//! `github.rs`, answering from [`Gh`]; for publishing it keeps the PR branch
//! in a real bare repo, so the commits the engine "makes" exist and can be
//! fetched. The app's JWTs are signed by a fake signer, so no key is involved.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use base64::Engine;
use hmac::{Hmac, KeyInit, Mac};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sha2::Sha256;
use tower::ServiceExt;
use uuid::Uuid;
use yarvis_forge::github::app::AppJwtSigner;
use yarvis_git::runner::{exit, stdout};
use yarvis_git::{FakeGitRunner, HardenedGitRunner};
use yarvis_server::auth::{Scope, create_device};
use yarvis_server::features::factory::app_identity::publish::{
    PublishError, Published, publish_build, quarantine_repo, sweep_quarantine,
};
use yarvis_server::features::factory::app_identity::{
    BUILDER_DENIED_READS, BuilderKind, GithubIdentity, builder_uses_app, snapshot_identity,
    workspace_builder_kind, workspace_factory_builder,
};
use yarvis_server::features::factory::containers::State as Containers;
use yarvis_server::features::factory::containers::builder::BUILDER_PATH;
use yarvis_server::features::factory::containers::runner::{
    ContainerRunner, Invocation, Output, OutputFile, Pipes, RunFuture,
};
use yarvis_server::features::factory::engine::tick;
use yarvis_server::features::factory::protocol::{APP_BRIEF_REPORTING, not_on_published_message};
use yarvis_server::features::factory::queue::nudge_paused_publish;
use yarvis_server::features::factory::report::{CompleteInput, complete_step};
use yarvis_server::features::factory::requests::ENDS_ONE_TICKET;
use yarvis_server::features::factory::steps::{StepOutcome, bound_step};
use yarvis_server::features::factory::store::{
    FactoryRun, NewRun, NewTicket, TicketSummary, enqueue, fail_run, get_run, set_paused,
};
use yarvis_server::features::factory::turn_end::{TurnEnd, on_turn_end};
use yarvis_server::features::github::State as Forge;
use yarvis_server::features::session_router;
use yarvis_server::features::workspaces::State;
use yarvis_server::features::workspaces::poller::seed_workspace_pr;
use yarvis_server::pty::{FactoryBuilder, LockedWorkspace, LockedWorktree};
use yarvis_server::settings::TextField;

use crate::agent_runs::{fake_claude, lines, result_line};
use crate::common::features::Api;
use crate::common::security_key::FakeKey;
use crate::common::{ORIGIN, until};
use crate::factory::{
    add_repo, add_repo_named, line_json, no_background_ticks, queue, report_refine, run, set_lines,
    tick_to_build, until_run,
};
use crate::factory_steps::call_factory_tool;
use crate::github::{Fake, Seen, json_reply, setup_with};
use crate::issues::offline_workspaces;
use crate::signed_approvals::sign_approval;

pub(crate) struct FakeSigner;

impl AppJwtSigner for FakeSigner {
    fn sign_rs256(&self, _message: &[u8]) -> Result<Vec<u8>, String> {
        Ok(b"not-a-signature".to_vec())
    }
}

/// The published commit the fake PR's head is at, in the tick tests.
const PUBLISHED: &str = "1111111111111111111111111111111111111111";
const OTHER: &str = "2222222222222222222222222222222222222222";
/// The PR's base commit as GitHub reports it.
const BASE: &str = "fedcba9876543210fedcba9876543210fedcba98";

/// What the fake GitHub has, changed by the test and by the calls it gets.
struct Gh {
    /// Serves `origin` to the server's git, which refuses local paths.
    daemon: Option<GitDaemon>,
    /// The bare repo holding the PR branch, for the publish tests.
    origin: Option<PathBuf>,
    head: String,
    draft: bool,
    /// Marking the PR ready works, but the answer is an error.
    ready_answer_lost: bool,
    /// `OPEN`, `CLOSED` or `MERGED`.
    pr_state: &'static str,
    /// The state of the recorded review; `None` answers 404.
    review: Option<&'static str>,
    /// The commit GitHub records the user's approval on, when not the one
    /// asked for.
    approval_lands_on: Option<&'static str>,
    /// Each check as (status, conclusion).
    checks: Vec<(&'static str, Option<&'static str>)>,
    merge_refusal: Option<&'static str>,
    /// The login of whoever opened the open PR on the branch.
    pr_author: &'static str,
    /// Commits the app made through `createCommitOnBranch`; GitHub signs
    /// those and names the bot as their author.
    bot_commits: Vec<String>,
    /// GitHub's `mergeStateStatus`.
    merge_state: &'static str,
    /// The branch the PR targets.
    base: &'static str,
    /// An approval on the head that Yarvis didn't submit.
    outside_approval: bool,
    comment_fails: bool,
    token_fails: bool,
    /// A commit on the PR that someone other than the bot pushed.
    outside_commit: bool,
    /// The base branch's protection requires a status check.
    protection_checks: bool,
    /// A ruleset on the base branch requires a status check.
    ruleset_checks: bool,
    open_pr_conflicts: bool,
    base_rewritten: bool,
    /// The commit GitHub recorded the user's approval on, once one was made.
    approved_on: Option<String>,
    /// Runs while GitHub lists the PR's commits, just before a merge.
    during_commit_list: Option<Box<dyn Fn() + Send>>,
    /// Runs while GitHub reads the PR.
    during_pr_read: Option<Box<dyn Fn() + Send>>,
    /// The mutating calls, in order: `ready`, `merge`, `commit`, `open_pr`,
    /// `dismiss`, `comment`, `close`.
    log: Vec<&'static str>,
}

impl Default for Gh {
    fn default() -> Self {
        Self {
            daemon: None,
            origin: None,
            head: PUBLISHED.into(),
            draft: true,
            ready_answer_lost: false,
            pr_state: "OPEN",
            review: Some("APPROVED"),
            approval_lands_on: None,
            checks: vec![("COMPLETED", Some("SUCCESS"))],
            merge_refusal: None,
            pr_author: "yarvis[bot]",
            bot_commits: Vec::new(),
            merge_state: "CLEAN",
            base: "main",
            outside_approval: false,
            comment_fails: false,
            token_fails: false,
            outside_commit: false,
            protection_checks: true,
            ruleset_checks: false,
            open_pr_conflicts: false,
            base_rewritten: false,
            approved_on: None,
            during_commit_list: None,
            during_pr_read: None,
            log: Vec::new(),
        }
    }
}

type Shared = Arc<Mutex<Gh>>;

fn serve(fake: &Fake, gh: Shared) {
    fake.answer(move |seen: &Seen| {
        let mut gh = gh.lock().unwrap();
        answer(&mut gh, seen)
    });
}

fn answer(gh: &mut Gh, seen: &Seen) -> axum::response::Response {
    // A second repo answers as the first does.
    let path = seen
        .path
        .replacen("/repos/acme/gadget/", "/repos/acme/widget/", 1);
    match (seen.method.as_str(), path.as_str()) {
        ("GET", "/repos/acme/widget/installation") => {
            json_reply(200, &json!({ "id": 42, "app_slug": "yarvis" }))
        }
        ("POST", "/app/installations/42/access_tokens") if gh.token_fails => {
            json_reply(500, &json!({ "message": "boom" }))
        }
        ("POST", "/app/installations/42/access_tokens") => json_reply(
            201,
            &json!({ "token": "ghs_installation", "expires_at": "2099-01-01T00:00:00Z" }),
        ),
        ("POST", "/repos/acme/widget/pulls/5/reviews") => {
            let commit = gh
                .approval_lands_on
                .map(Value::from)
                .unwrap_or_else(|| seen.body["commit_id"].clone());
            gh.approved_on = commit.as_str().map(str::to_string);
            gh.review = Some("APPROVED");
            json_reply(
                200,
                &json!({ "id": 9, "state": "APPROVED", "commit_id": commit }),
            )
        }
        ("GET", "/repos/acme/widget/pulls/5/reviews/9") => match gh.review {
            Some(state) => json_reply(
                200,
                &json!({ "id": 9, "state": state, "commit_id": gh.approved_on.as_deref().unwrap_or(PUBLISHED), "user": { "login": "me" } }),
            ),
            None => json_reply(404, &json!({ "message": "Not Found" })),
        },
        ("GET", "/repos/acme/widget/pulls/5/reviews") => {
            let reviews = if gh.outside_approval {
                json!([{ "id": 3, "state": "APPROVED", "commit_id": gh.head, "user": { "login": "me" } }])
            } else {
                json!([])
            };
            json_reply(200, &reviews)
        }
        ("GET", "/repos/acme/widget/pulls/5" | "/repos/acme/widget/pulls/6") => {
            if let Some(hook) = &gh.during_pr_read {
                hook();
            }
            json_reply(
                200,
                &json!({
                    "number": 5,
                    "draft": gh.draft,
                    "state": if gh.pr_state == "OPEN" { "open" } else { "closed" },
                    "merged": gh.pr_state == "MERGED",
                    "head": { "sha": gh.head, "ref": "factory-7" },
                    "base": { "ref": gh.base, "sha": BASE, "repo": { "full_name": "acme/widget" } },
                    "node_id": "PR_node",
                    "user": { "login": gh.pr_author },
                }),
            )
        }
        ("POST", "/graphql") => graphql(gh, seen),
        ("GET", "/repos/acme/widget/pulls/5/commits") => {
            if let Some(hook) = &gh.during_commit_list {
                hook();
            }
            json_reply(
                200,
                &json!([
                    { "commit": { "message": "Add the widget\n\nWith a body" }, "author": { "login": "yarvis[bot]" } },
                    { "commit": { "message": "Fix the widget" }, "author": { "login": if gh.outside_commit { "someone" } else { "yarvis[bot]" } } },
                ]),
            )
        }
        ("GET", "/repos/acme/widget/branches/main") => {
            let contexts: &[&str] = if gh.protection_checks { &["ci"] } else { &[] };
            json_reply(
                200,
                &json!({ "name": "main", "protected": true, "protection": {
                    "required_status_checks": { "contexts": contexts, "checks": [] } } }),
            )
        }
        ("GET", "/repos/acme/widget/rules/branches/main") => {
            let rules = if gh.ruleset_checks {
                json!([{ "type": "required_status_checks", "parameters": {
                    "required_status_checks": [{ "context": "ci" }] } }])
            } else {
                json!([{ "type": "pull_request", "parameters": {} }])
            };
            json_reply(200, &rules)
        }
        ("PUT", "/repos/acme/widget/pulls/5/reviews/9/dismissals") => {
            gh.log.push("dismiss");
            gh.review = Some("DISMISSED");
            json_reply(200, &json!({ "id": 9, "state": "DISMISSED" }))
        }
        ("POST", "/repos/acme/widget/issues/5/comments") if gh.comment_fails => {
            json_reply(500, &json!({ "message": "boom" }))
        }
        ("POST", "/repos/acme/widget/issues/5/comments") => {
            gh.log.push("comment");
            json_reply(201, &json!({ "id": 1 }))
        }
        ("PATCH", "/repos/acme/widget/pulls/5") => {
            gh.log.push("close");
            gh.pr_state = "CLOSED";
            json_reply(200, &json!({ "number": 5, "state": "closed" }))
        }
        ("GET", p) if p.starts_with("/repos/acme/widget/compare/") => {
            let status = if gh.base_rewritten {
                "diverged"
            } else {
                "ahead"
            };
            json_reply(200, &json!({ "status": status, "ahead_by": 0 }))
        }
        ("GET", "/repos/acme/widget/git/ref/heads/factory-7") => {
            match origin_ref(gh.origin.as_deref().unwrap()) {
                Some(sha) => json_reply(200, &json!({ "object": { "sha": sha } })),
                None => json_reply(404, &json!({ "message": "Not Found" })),
            }
        }
        ("POST", "/repos/acme/widget/git/refs") => {
            let origin = gh.origin.as_deref().unwrap();
            let sha = seen.body["sha"].as_str().unwrap();
            git(origin, &["update-ref", "refs/heads/factory-7", sha]);
            json_reply(201, &json!({ "ref": "refs/heads/factory-7" }))
        }
        ("GET", p) if p.starts_with("/repos/acme/widget/git/commits/") => {
            let sha = p.rsplit('/').next().unwrap();
            let shown = git(
                gh.origin.as_deref().unwrap(),
                &["show", "-s", "--format=%T %P", sha],
            );
            let mut parts = shown.split(' ');
            let tree = parts.next().unwrap();
            let parents: Vec<Value> = parts.map(|p| json!({ "sha": p })).collect();
            let by_bot = gh.bot_commits.iter().any(|c| c == sha);
            let (author, committer) = if by_bot {
                (
                    "1+yarvis[bot]@users.noreply.github.com",
                    "noreply@github.com",
                )
            } else {
                ("dev@example.com", "dev@example.com")
            };
            json_reply(
                200,
                &json!({
                    "tree": { "sha": tree },
                    "parents": parents,
                    "author": { "email": author },
                    "committer": { "email": committer },
                    "verification": { "verified": by_bot },
                }),
            )
        }
        ("POST", "/repos/acme/widget/pulls") if gh.open_pr_conflicts => json_reply(
            422,
            &json!({ "message": "Validation Failed", "errors": [{ "message": "A pull request already exists" }] }),
        ),
        ("POST", "/repos/acme/widget/pulls") => {
            gh.log.push("open_pr");
            json_reply(
                201,
                &json!({ "number": 5, "html_url": "https://github.com/acme/widget/pull/5" }),
            )
        }
        ("GET", "/repos/acme/widget/pulls") => json_reply(
            200,
            &json!([{
                "number": 5,
                "html_url": "https://github.com/acme/widget/pull/5",
                "user": { "type": "Bot", "login": gh.pr_author },
                "head": { "ref": "factory-7" },
                "base": { "ref": "main" },
            }]),
        ),
        _ => json_reply(404, &json!({ "message": "Not Found" })),
    }
}

fn graphql(gh: &mut Gh, seen: &Seen) -> axum::response::Response {
    let query = seen.body["query"].as_str().unwrap_or_default();
    if query.contains("markPullRequestReadyForReview") {
        gh.draft = false;
        gh.log.push("ready");
        if gh.ready_answer_lost {
            return json_reply(502, &json!({ "message": "Bad Gateway" }));
        }
        return json_reply(
            200,
            &json!({ "data": { "markPullRequestReadyForReview": { "clientMutationId": null } } }),
        );
    }
    if query.contains("mergePullRequest") {
        if let Some(why) = gh.merge_refusal {
            return json_reply(200, &json!({ "errors": [{ "message": why }] }));
        }
        gh.log.push("merge");
        gh.pr_state = "MERGED";
        return json_reply(
            200,
            &json!({ "data": { "mergePullRequest": { "clientMutationId": null } } }),
        );
    }
    if query.contains("createCommitOnBranch") {
        let input = &seen.body["variables"]["input"];
        return match commit_on_origin(gh.origin.as_deref().unwrap(), input) {
            Ok(oid) => {
                gh.log.push("commit");
                gh.head = oid.clone();
                gh.bot_commits.push(oid.clone());
                json_reply(
                    200,
                    &json!({ "data": { "createCommitOnBranch": { "commit": { "oid": oid } } } }),
                )
            }
            Err(why) => json_reply(200, &json!({ "errors": [{ "message": why }] })),
        };
    }
    let contexts: Vec<Value> = gh
        .checks
        .iter()
        .map(|(status, conclusion)| {
            json!({ "__typename": "CheckRun", "status": status, "conclusion": conclusion })
        })
        .collect();
    if query.contains("object(oid:") {
        // The checks on whichever commit was asked for.
        return json_reply(
            200,
            &json!({ "data": { "repository": { "object": {
                "oid": seen.body["variables"]["oid"],
                "statusCheckRollup": { "contexts": { "nodes": contexts } }
            } } } }),
        );
    }
    if let Some(hook) = &gh.during_pr_read {
        hook();
    }
    json_reply(
        200,
        &json!({ "data": { "repository": { "pullRequest": {
            "id": "PR_node",
            "state": gh.pr_state,
            "merged": gh.pr_state == "MERGED",
            "mergeable": "MERGEABLE",
            "mergeStateStatus": gh.merge_state,
            "isMergeQueueEnabled": false,
            "isDraft": gh.draft,
            "baseRefName": gh.base,
            "headRefOid": gh.head,
            "commits": { "nodes": [{ "commit": { "oid": gh.head, "statusCheckRollup": { "contexts": {
                "nodes": contexts
            } } } }] }
        } } } }),
    )
}

/// What `createCommitOnBranch` does: one commit on the PR branch with the
/// given file changes, refused when the branch isn't at `expectedHeadOid`.
fn commit_on_origin(origin: &Path, input: &Value) -> Result<String, String> {
    let expected = input["expectedHeadOid"].as_str().unwrap();
    if origin_ref(origin).as_deref() != Some(expected) {
        return Err("Expected branch to point to another commit".into());
    }
    let index = origin.join("fake-index");
    let _ = std::fs::remove_file(&index);
    let env = [("GIT_INDEX_FILE", index.to_str().unwrap())];
    git_with(origin, &["read-tree", expected], &env, None);
    for addition in input["fileChanges"]["additions"].as_array().unwrap() {
        let contents = base64::engine::general_purpose::STANDARD
            .decode(addition["contents"].as_str().unwrap())
            .unwrap();
        let blob = git_with(
            origin,
            &["hash-object", "-w", "--stdin"],
            &env,
            Some(contents),
        );
        let info = format!("100644,{blob},{}", addition["path"].as_str().unwrap());
        git_with(
            origin,
            &["update-index", "--add", "--cacheinfo", &info],
            &env,
            None,
        );
    }
    let removals: String = input["fileChanges"]["deletions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| format!("0 {}\t{}\n", "0".repeat(40), d["path"].as_str().unwrap()))
        .collect();
    git_with(
        origin,
        &["update-index", "--index-info"],
        &env,
        Some(removals.into_bytes()),
    );
    let tree = git_with(origin, &["write-tree"], &env, None);
    let headline = input["message"]["headline"].as_str().unwrap();
    let commit = git_with(
        origin,
        &["commit-tree", &tree, "-p", expected, "-m", headline],
        // GitHub's committer, so the commit never matches the builder's own.
        &[
            ("GIT_COMMITTER_NAME", "GitHub"),
            ("GIT_COMMITTER_EMAIL", "noreply@github.com"),
        ],
        None,
    );
    git(
        origin,
        &["update-ref", "refs/heads/factory-7", &commit, expected],
    );
    Ok(commit)
}

fn origin_ref(origin: &Path) -> Option<String> {
    let out = std::process::Command::new("git")
        .args(["rev-parse", "--verify", "-q", "refs/heads/factory-7"])
        .current_dir(origin)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    out.status
        .success()
        .then(|| String::from_utf8(out.stdout).unwrap().trim().to_string())
}

/// The session token the core gives a terminal: an HMAC of its key.
/// `pty::env::session_token` makes the real one, but isn't public.
pub fn session_token(signing_key: &str, session_key: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(signing_key.as_bytes()).unwrap();
    mac.update(format!("session:{session_key}").as_bytes());
    mac.finalize()
        .into_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

struct AppBuild {
    api: Api,
    fake: Fake,
    gh: Shared,
    /// What runs the builder's `gh` reads on the server.
    read_gh: Arc<FakeGitRunner>,
    run_id: Uuid,
    workspace_id: Uuid,
    repo_id: Uuid,
    _root: tempfile::TempDir,
}

impl AppBuild {
    async fn start() -> Self {
        Self::start_with(Some("ghp_user"), true).await
    }

    /// A run building on a repo set to the app identity, through the repo
    /// route the Settings page uses. `user_token` is the user's saved GitHub
    /// token; without `signer` no app key is saved.
    async fn start_with(user_token: Option<&str>, signer: bool) -> Self {
        Self::start_full(user_token, signer, None).await
    }

    /// A run whose PR reviewer can run: workspace git answers the reviewer's
    /// fetch and export as [`reviewer_git`] does, rather than failing.
    async fn start_reviewed() -> Self {
        Self::start_full(Some("ghp_user"), true, Some(reviewer_git())).await
    }

    async fn start_full(
        user_token: Option<&str>,
        signer: bool,
        git: Option<FakeGitRunner>,
    ) -> Self {
        let (mut api, fake) = setup_with(user_token, |endpoints| {
            if signer {
                Forge::with_app_signer(endpoints, Arc::new(FakeSigner))
            } else {
                Forge::new(endpoints)
            }
        })
        .await;
        let gh: Shared = Arc::default();
        serve(&fake, gh.clone());
        let root = match git {
            Some(git) => {
                let root = tempfile::tempdir().unwrap();
                api.state.workspaces = State::with_root(root.path())
                    .with_git(Arc::new(git))
                    .with_starter(|_| Box::pin(async { Err("no sessions in tests".to_string()) }));
                root
            }
            None => offline_workspaces(&mut api),
        };
        no_background_ticks(&mut api);
        api.state
            .settings
            .set_text_field(TextField::FactoryGithubAppClientId, Some("Iv1.test".into()))
            .unwrap();
        let repo_id = add_repo(&api).await;
        let (status, body) = api
            .call(
                "PATCH",
                &format!("/api/repos/{repo_id}"),
                Some(json!({ "githubIdentity": "app" })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["githubIdentity"], "app");
        let queued = queue(&api, repo_id, 7).await;
        let workspace_id = tick_to_build(&api, queued.id).await;
        // The builder's reads never reach a real gh.
        let read_gh = Arc::new(FakeGitRunner::new(|_| stdout("all checks passed\n")));
        api.state.forge.set_read_gh(read_gh.clone());
        Self {
            api,
            fake,
            gh,
            read_gh,
            run_id: queued.id,
            workspace_id,
            repo_id,
            _root: root,
        }
    }

    fn db(&self) -> &sqlx::PgPool {
        self.api.db()
    }

    fn gh(&self) -> std::sync::MutexGuard<'_, Gh> {
        self.gh.lock().unwrap()
    }

    /// Puts the run where a passed review of a publish leaves it: its PR open
    /// as the bot, reviewed at the commit the engine published.
    async fn publish(&self) {
        sqlx::query(
            "WITH run AS (UPDATE factory_runs SET status = 'pr_open', stage = NULL WHERE id = $1)
             UPDATE factory_tickets SET status = 'pr_open', pr_number = 5,
                    pr_url = 'https://github.com/acme/widget/pull/5', published_head_sha = $2,
                    pr_branch = 'factory-7', shipped_head_sha = $2,
                    shipped_base_ref = 'main'
             WHERE run_id = $1",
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

    /// Records an approval of the published head, `minutes_ago`, as
    /// `approve_pr` would, with the PR marked ready by the engine a few
    /// minutes before, past the settle time.
    async fn approved(&self, minutes_ago: i32) {
        sqlx::query(
            "UPDATE factory_tickets SET approval_review_id = 9, approval_sha = $2,
                    approved_at = now() - make_interval(mins => $3),
                    pr_ready_at = now() - make_interval(mins => $3 + 3)
             WHERE run_id = $1",
        )
        .bind(self.run_id)
        .bind(PUBLISHED)
        .bind(minutes_ago)
        .execute(self.db())
        .await
        .unwrap();
        self.gh().draft = false;
    }

    /// Moves the PR's ready time back past the settle time, as if minutes
    /// had passed since the engine marked it ready.
    async fn past_settle(&self) {
        sqlx::query(
            "UPDATE factory_tickets SET pr_ready_at = pr_ready_at - interval '3 minutes'
             WHERE run_id = $1",
        )
        .bind(self.run_id)
        .execute(self.db())
        .await
        .unwrap();
    }

    /// The options of the open `app_merge_blocked` request.
    async fn blocked_request(&self) -> Vec<String> {
        let (request, purpose) = self.open_request().await.expect("a blocked-merge request");
        assert_eq!(purpose, "app_merge_blocked");
        self.request_options(request).await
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

    async fn request_body(&self, id: Uuid) -> String {
        sqlx::query_scalar("SELECT body FROM factory_requests WHERE id = $1")
            .bind(id)
            .fetch_one(self.db())
            .await
            .unwrap()
    }

    async fn request_options(&self, id: Uuid) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT o->>'label' FROM factory_requests, jsonb_array_elements(options) o
             WHERE id = $1",
        )
        .bind(id)
        .fetch_all(self.db())
        .await
        .unwrap()
    }

    async fn request_status(&self, id: Uuid) -> String {
        sqlx::query_scalar("SELECT status FROM factory_requests WHERE id = $1")
            .bind(id)
            .fetch_one(self.db())
            .await
            .unwrap()
    }

    async fn pending_bells(&self) -> Vec<String> {
        sqlx::query_scalar(
            // Ending a run archives its workspace, which can't work offline
            // and rings a bell of its own.
            "SELECT COALESCE(body, title) FROM attention_items
             WHERE status = 'pending' AND COALESCE(body, title) NOT LIKE 'Archive stopped%'",
        )
        .fetch_all(self.db())
        .await
        .unwrap()
    }

    async fn events(&self, kind: &str) -> Vec<Option<String>> {
        sqlx::query_scalar(
            "SELECT detail FROM factory_events WHERE run_id = $1 AND kind = $2 ORDER BY id",
        )
        .bind(self.run_id)
        .bind(kind)
        .fetch_all(self.db())
        .await
        .unwrap()
    }

    async fn answer(&self, request: Uuid, choice: &str) -> (StatusCode, Value) {
        self.api
            .call(
                "POST",
                &format!("/api/factory/requests/{request}/answer"),
                Some(json!({ "choice": choice })),
            )
            .await
    }

    async fn tick(&self) {
        tick(&self.api.state).await.unwrap();
    }

    /// Runs `gh <args>` through Yarvis as the terminal `session_key`, with a
    /// session token signed for `signed_for`.
    async fn read_signed(
        &self,
        session_key: &str,
        signed_for: &str,
        args: &[&str],
    ) -> (StatusCode, Value) {
        self.session_post(
            "/ingest/github-read",
            session_key,
            signed_for,
            Some(json!({ "args": args })),
        )
        .await
    }

    async fn read(&self, session_key: &str, args: &[&str]) -> (StatusCode, Value) {
        self.read_signed(session_key, session_key, args).await
    }

    /// `gh pr checks 1`, the builder's most common read.
    async fn read_checks(&self, session_key: &str) -> (StatusCode, Value) {
        self.read(session_key, &["pr", "checks", "1"]).await
    }

    /// Posts to a session listener route as the terminal `session_key`,
    /// with a session token signed for `signed_for`.
    async fn session_post(
        &self,
        path: &str,
        session_key: &str,
        signed_for: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let token = session_token(&self.api.state.session_tokens.signing_key, signed_for);
        let request = Request::post(path)
            .header(
                "authorization",
                format!("Bearer {}", self.api.state.session_tokens.attention),
            )
            .header("x-yarvis-session-key", session_key)
            .header("x-yarvis-session-token", token)
            .header("content-type", "application/json")
            .body(match body {
                Some(body) => Body::from(body.to_string()),
                None => Body::empty(),
            })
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

    fn builder_key(&self) -> String {
        format!("ws-claude:{}", self.workspace_id)
    }

    fn calls(&self, method: &str, path: &str) -> usize {
        self.fake
            .seen()
            .iter()
            .filter(|s| s.method == method && s.path == path)
            .count()
    }
}

// ---- identity ----

#[tokio::test]
async fn a_build_on_an_app_repo_takes_the_app_identity_its_brief_and_settings() {
    let build = AppBuild::start().await;
    let started = run(&build.api, build.run_id).await;
    assert_eq!(started.ticket.github_identity.as_deref(), Some("app"));
    assert!(
        builder_uses_app(&build.api.state, build.workspace_id)
            .await
            .unwrap()
    );
    let (brief, denied): (String, Vec<String>) =
        sqlx::query_as("SELECT pending_issue_prompt, denied_tools FROM workspaces WHERE id = $1")
            .bind(build.workspace_id)
            .fetch_one(build.db())
            .await
            .unwrap();
    assert!(brief.contains(APP_BRIEF_REPORTING), "{brief}");
    assert!(!brief.contains("link_pull_request"));
    // What the settings file makes of these is the settings writer's test.
    assert_eq!(denied, BUILDER_DENIED_READS.map(String::from));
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
        run(&api, queued.id).await.ticket.github_identity.as_deref(),
        Some("user")
    );
    assert!(!builder_uses_app(&api.state, workspace_id).await.unwrap());
}

/// A repo whose floor is `locked` builds locked: the run and its workspace
/// both record it, so every session there launches locked, whoever starts
/// it. A mode this build can't launch is refused rather than launched less
/// isolated.
#[tokio::test]
async fn a_locked_build_launches_every_session_in_its_workspace_locked() {
    let (mut api, _fake) = setup_with(Some("ghp_user"), Forge::new).await;
    let _root = offline_workspaces(&mut api);
    no_background_ticks(&mut api);
    api.state
        .settings
        .set_text_field(TextField::FactoryGithubAppClientId, Some("Iv1.test".into()))
        .unwrap();
    let repo_id = add_repo(&api).await;
    let (status, body) = api
        .call(
            "PATCH",
            &format!("/api/repos/{repo_id}"),
            Some(json!({ "githubIdentity": "app", "minBuilderIsolation": "locked" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let queued = queue(&api, repo_id, 7).await;
    let workspace_id = tick_to_build(&api, queued.id).await;

    let recorded: (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT t.builder_isolation, w.factory_builder_isolation
         FROM factory_tickets t JOIN workspaces w ON w.id = t.workspace_id WHERE t.run_id = $1",
    )
    .bind(queued.id)
    .fetch_one(api.db())
    .await
    .unwrap();
    assert_eq!(
        recorded,
        (Some("locked".to_string()), Some("locked".to_string()))
    );
    // Its commands may read the repo's clone, which its worktree's git uses.
    let (clone,): (String,) = sqlx::query_as("SELECT primary_clone_path FROM repos WHERE id = $1")
        .bind(repo_id)
        .fetch_one(api.db())
        .await
        .unwrap();
    let (worktree,): (String,) =
        sqlx::query_as("SELECT worktree_path FROM workspace_repos WHERE workspace_id = $1")
            .bind(workspace_id)
            .fetch_one(api.db())
            .await
            .unwrap();
    let Ok(FactoryBuilder::Locked(LockedWorkspace {
        clone_paths,
        worktrees,
        settings,
    })) = workspace_factory_builder(&api.state.db, workspace_id).await
    else {
        panic!("the workspace doesn't launch locked");
    };
    assert_eq!(clone_paths, vec![std::path::PathBuf::from(&clone)]);
    // Each worktree's `.git` file is checked against its clone at launch.
    assert_eq!(
        worktrees,
        vec![LockedWorktree {
            clone: clone.into(),
            path: worktree.into(),
        }]
    );
    // Yarvis's hooks travel in the builder's own settings, since it loads
    // none from the workspace.
    assert!(settings["hooks"]["SessionStart"].is_array(), "{settings:?}");
    // The kind alone, for callers that don't launch, says the same.
    assert_eq!(
        workspace_builder_kind(&api.state.db, workspace_id).await,
        Ok(BuilderKind::Locked)
    );

    sqlx::query("UPDATE workspaces SET factory_builder_isolation = 'container' WHERE id = $1")
        .bind(workspace_id)
        .execute(api.db())
        .await
        .unwrap();
    let err = workspace_factory_builder(&api.state.db, workspace_id)
        .await
        .unwrap_err();
    assert!(err.contains("\"container\""), "{err}");
    let err = workspace_builder_kind(&api.state.db, workspace_id)
        .await
        .unwrap_err();
    assert!(err.contains("\"container\""), "{err}");
}

#[tokio::test]
async fn a_builder_still_counts_as_the_app_once_its_pr_is_open() {
    let build = AppBuild::start().await;
    build.publish().await;
    assert!(
        builder_uses_app(&build.api.state, build.workspace_id)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn the_repo_identity_takes_only_user_or_app() {
    let mut api = Api::new().await;
    let _root = offline_workspaces(&mut api);
    let repo = add_repo(&api).await;
    let (status, _) = api
        .call(
            "PATCH",
            &format!("/api/repos/{repo}"),
            Some(json!({ "githubIdentity": "robot" })),
        )
        .await;
    assert!(status.is_client_error(), "{status}");
    let identity: String = sqlx::query_scalar("SELECT github_identity FROM repos WHERE id = $1")
        .bind(repo)
        .fetch_one(api.db())
        .await
        .unwrap();
    assert_eq!(identity, "user");
}

// ---- gh reads through Yarvis ----

#[tokio::test]
async fn an_allowed_read_runs_on_the_server_with_a_read_only_token_reused_across_calls() {
    let build = AppBuild::start().await;
    let (status, body) = build.read_checks(&build.builder_key()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["stdout"], "all checks passed\n");
    assert_eq!(body["exitCode"], 0);
    assert!(!body.to_string().contains("ghs_installation"), "{body}");
    assert_eq!(
        build.read_gh.calls(),
        vec![
            ["pr", "checks", "1", "--repo", "acme/widget"]
                .map(String::from)
                .to_vec()
        ]
    );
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

    let (status, _) = build.read_checks(&build.builder_key()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        build.calls("POST", "/app/installations/42/access_tokens"),
        1,
        "the token is reused"
    );
}

#[tokio::test]
async fn a_read_off_the_list_or_outside_the_repo_runs_nothing() {
    let build = AppBuild::start().await;
    for args in [
        &["pr", "create", "--fill"][..],
        &["auth", "token"],
        &["api", "-X", "POST", "repos/acme/widget/issues"],
        &["api", "repos/acme/other/pulls"],
        &["pr", "view", "1", "--repo", "acme/other"],
        &["search", "code", "token", "repo:acme/other"],
    ] {
        let (status, body) = build.read(&build.builder_key(), args).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{args:?}: {body}");
    }
    let (_, body) = build.read(&build.builder_key(), &["repo", "clone"]).await;
    assert!(
        body["error"].as_str().unwrap().contains("gh pr view"),
        "{body}"
    );
    assert!(build.read_gh.calls().is_empty());
    assert_eq!(
        build.calls("POST", "/app/installations/42/access_tokens"),
        0
    );
}

#[tokio::test]
async fn only_the_build_terminal_with_its_own_token_can_read() {
    let build = AppBuild::start().await;
    let key = build.builder_key();
    let (status, _) = build
        .read_checks(&format!("ws-claude:{}", Uuid::new_v4()))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "another workspace");
    let (status, _) = build
        .read_signed(&key, "ws-claude:other", &["pr", "checks", "1"])
        .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "a token signed for another key"
    );
    let (status, _) = build
        .read_checks(&format!("review-claude:{}", build.workspace_id))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "not an agent terminal");
    assert!(build.read_gh.calls().is_empty());
    assert_eq!(
        build.calls("POST", "/app/installations/42/access_tokens"),
        0
    );
}

#[tokio::test]
async fn a_build_on_the_users_identity_in_another_workspace_cant_read() {
    let build = AppBuild::start().await;
    sqlx::query(
        "WITH run AS (UPDATE factory_runs SET status = 'failed', finished_at = now()
                      WHERE id = $1)
         UPDATE factory_tickets SET status = 'failed' WHERE run_id = $1",
    )
    .bind(build.run_id)
    .execute(build.db())
    .await
    .unwrap();
    let (status, body) = build
        .api
        .call(
            "PATCH",
            &format!("/api/repos/{}", build.repo_id),
            Some(json!({ "githubIdentity": "user" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let second = queue(&build.api, build.repo_id, 8).await;
    let workspace = tick_to_build(&build.api, second.id).await;
    assert_ne!(workspace, build.workspace_id);

    let (status, _) = build.read_checks(&format!("ws-claude:{workspace}")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = build.read_checks(&build.builder_key()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "the failed app run");
    assert!(build.read_gh.calls().is_empty());
}

impl AppBuild {
    /// A run building in `acme/widget` and `acme/gadget`, both as the app, in
    /// place of the one-ticket run a build starts with.
    async fn start_in_two_repos() -> Self {
        Self::start_in_two_repos_with(json!({ "githubIdentity": "app" })).await
    }

    /// [`Self::start_in_two_repos`] with `acme/gadget`'s settings given.
    async fn start_in_two_repos_with(gadget_settings: Value) -> Self {
        let mut build = Self::start().await;
        build.api.state.factory_containers = Containers::with_runner(Arc::new(NoContainers));
        fail_run(build.db(), build.run_id, "making room")
            .await
            .unwrap();
        let gadget = add_repo_named(&build.api, "gadget").await;
        let (status, body) = build
            .api
            .call(
                "PATCH",
                &format!("/api/repos/{gadget}"),
                Some(gadget_settings),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let repos = [build.repo_id, gadget];
        let line = set_lines(&build.api, vec![line_json("both", &repos, "hold", 1)])
            .await
            .remove(0);
        let queued = enqueue(
            build.db(),
            &NewRun {
                repo_id: build.repo_id,
                source_kind: "description",
                source_number: None,
                source_title: "Link them",
                source_body: "Both sides.",
                source_url: None,
                source_key: None,
                priority: 0,
                line: &line,
                repo_private: Some(true),
                fed: None,
                shaping_run_id: None,
                accepted: None,
                more_tickets: &[NewTicket {
                    repo_id: gadget,
                    criteria: Vec::new(),
                    repo_private: Some(true),
                }],
            },
        )
        .await
        .unwrap()
        .unwrap();
        build.run_id = queued.id;
        build.tick().await;
        report_refine(
            &build.api,
            queued.id,
            json!({ "verdict": "complete", "repos": [
                { "repo": "acme/widget", "criteria": ["Widget works"] },
                { "repo": "acme/gadget", "criteria": ["Gadget works"] },
            ] }),
        )
        .await;
        build.tick().await;
        build.workspace_id = build.ticket_in("widget").await.workspace_id.unwrap();
        build
    }

    async fn ticket_in(&self, repo: &str) -> TicketSummary {
        let run = run(&self.api, self.run_id).await;
        run.current_tickets()
            .find(|t| t.repo_name == repo)
            .unwrap()
            .clone()
    }
}

#[tokio::test]
async fn a_builder_reads_only_its_own_tickets_repo() {
    let build = AppBuild::start_in_two_repos().await;
    let widget = build.builder_key();
    let gadget = build.ticket_in("gadget").await.workspace_id.unwrap();
    let gadget = format!("ws-claude:{gadget}");
    for (key, own, other) in [
        (&widget, "acme/widget", "acme/gadget"),
        (&gadget, "acme/gadget", "acme/widget"),
    ] {
        let before = build.read_gh.calls().len();
        let (status, body) = build
            .read(key, &["pr", "checks", "1", "--repo", other])
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(build.read_gh.calls().len(), before);
        let (status, body) = build.read_checks(key).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(build.read_gh.calls().last().unwrap().last().unwrap(), own);
    }
    let (status, _) = build
        .read_signed(&gadget, &widget, &["pr", "checks", "1"])
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "the other ticket's token");
}

#[tokio::test]
async fn an_approval_is_only_for_the_ticket_it_was_asked_about() {
    let build = AppBuild::start_in_two_repos().await;
    build.publish().await;
    build.tick().await;
    let gadget = build.ticket_in("gadget").await.id;
    let requests: Vec<(Uuid, Uuid, String)> = sqlx::query_as(
        "SELECT id, ticket_id, title FROM factory_requests
         WHERE run_id = $1 AND purpose = 'approve_pr' AND status = 'open'",
    )
    .bind(build.run_id)
    .fetch_all(build.db())
    .await
    .unwrap();
    assert_eq!(requests.len(), 2, "{requests:?}");
    let (request, _, title) = requests.iter().find(|r| r.1 == gadget).unwrap();
    assert!(title.contains("gadget#5"), "{title}");
    // Failing it there ends one repo's part, which the bell says.
    let bells = build.pending_bells().await;
    assert_eq!(bells.len(), 2, "{bells:?}");
    assert!(
        bells.iter().all(|b| b.contains(ENDS_ONE_TICKET)),
        "{bells:?}"
    );
    let (status, body) = build.answer(*request, "Approve").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(build.calls("POST", "/repos/acme/gadget/pulls/5/reviews"), 1);
    assert_eq!(build.calls("POST", "/repos/acme/widget/pulls/5/reviews"), 0);
    let approved: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM factory_tickets WHERE run_id = $1 AND approval_sha IS NOT NULL",
    )
    .bind(build.run_id)
    .fetch_all(build.db())
    .await
    .unwrap();
    assert_eq!(approved, [gadget]);
    build.tick().await;
    let ready: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM factory_tickets WHERE run_id = $1 AND pr_ready_at IS NOT NULL",
    )
    .bind(build.run_id)
    .fetch_all(build.db())
    .await
    .unwrap();
    assert_eq!(ready, [gadget]);
}

#[tokio::test]
async fn a_builder_whose_pr_is_open_cant_read() {
    let build = AppBuild::start().await;
    build.publish().await;
    let (status, _) = build.read_checks(&build.builder_key()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(build.read_gh.calls().is_empty());
}

#[tokio::test]
async fn a_token_github_wont_mint_is_a_bad_gateway_and_runs_nothing() {
    let build = AppBuild::start().await;
    build.gh().token_fails = true;
    let (status, _) = build.read_checks(&build.builder_key()).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(build.read_gh.calls().is_empty());
}

#[tokio::test]
async fn with_no_app_key_saved_reads_fail_and_a_publish_escalates() {
    let build = AppBuild::start_with(Some("ghp_user"), false).await;
    let (status, _) = build.read_checks(&build.builder_key()).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(build.read_gh.calls().is_empty());

    let dir = tempfile::tempdir().unwrap();
    let (clone, _) = builder_clone(dir.path(), |clone| {
        commit_file(clone, "a.txt", "new\n", "Add a.txt");
    });
    build.point_at(&clone).await;
    let reply = build.report_done().await;
    assert_eq!(reply["status"], "waiting", "{reply}");
    let body = build.escalation_body().await;
    assert!(body.contains("Factory GitHub App private key"), "{body}");
}

// ---- approving and merging ----

#[tokio::test]
async fn approving_leaves_the_pr_to_the_tick_which_marks_it_ready_then_merges_the_approved_head() {
    let build = AppBuild::start().await;
    build.publish().await;

    build.tick().await;
    let (request, purpose) = build.open_request().await.expect("an approval request");
    assert_eq!(purpose, "approve_pr");
    assert!(build.gh().log.is_empty(), "nothing moves before approval");

    let (status, body) = build.answer(request, "Approve").await;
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
    assert_eq!(approved.ticket.approval_review_id, Some(9));
    assert_eq!(approved.ticket.approval_sha.as_deref(), Some(PUBLISHED));
    assert!(build.gh().log.is_empty(), "approving doesn't mark ready");
    assert!(approved.ticket.pr_ready_at.is_none());
    assert_eq!(build.request_status(request).await, "answered");

    build.tick().await;
    assert_eq!(
        build.gh().log,
        ["ready"],
        "nothing merges in the ready tick"
    );
    assert!(
        run(&build.api, build.run_id)
            .await
            .ticket
            .pr_ready_at
            .is_some()
    );
    build.past_settle().await;

    build.tick().await;
    assert_eq!(build.gh().log, ["ready", "merge"]);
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
    assert_eq!(merge.body["variables"]["method"], "SQUASH");
    let headline = merge.body["variables"]["headline"].as_str().unwrap();
    assert!(headline.ends_with(" (#5)"), "{headline}");
    assert_eq!(
        merge.body["variables"]["body"],
        "Closes #7\n\n- Add the widget\n- Fix the widget"
    );
    let merged = run(&build.api, build.run_id).await;
    assert_eq!(merged.status, "merged");
    assert!(merged.finished_at.is_some());
    assert!(build.pending_bells().await.is_empty());
}

#[tokio::test]
async fn a_draft_pr_is_marked_ready_in_one_tick_and_merged_in_the_next() {
    let build = AppBuild::start().await;
    build.publish().await;
    build.approved(0).await;
    build.gh().draft = true;

    build.tick().await;
    assert_eq!(build.gh().log, ["ready"]);
    assert_eq!(run(&build.api, build.run_id).await.status, "pr_open");
    build.past_settle().await;
    build.tick().await;
    assert_eq!(build.gh().log, ["ready", "merge"]);
}

#[tokio::test]
async fn a_pr_marked_ready_again_settles_even_when_githubs_answer_is_lost() {
    let build = AppBuild::start().await;
    build.publish().await;
    build.approved(0).await;
    build.gh().draft = true;
    build.tick().await;
    build.past_settle().await;
    // Someone puts it back to draft.
    build.gh().draft = true;
    build.gh().ready_answer_lost = true;
    build.tick().await;
    assert_eq!(build.gh().log, ["ready", "ready"]);

    build.tick().await;
    assert_eq!(build.gh().log, ["ready", "ready"], "it has just left draft");
    build.past_settle().await;
    build.tick().await;
    assert_eq!(build.gh().log, ["ready", "ready", "merge"]);
}

#[tokio::test]
async fn a_secret_in_the_merge_message_holds_the_merge_and_asks() {
    let held = "plain-looking-user-token-0001";
    let build = AppBuild::start_with(Some(held), true).await;
    build.publish().await;
    build.approved(0).await;
    // The squash message carries the ticket's title.
    sqlx::query("UPDATE factory_runs SET source_title = $2 WHERE id = $1")
        .bind(build.run_id)
        .bind(format!("Rotate {held}"))
        .execute(build.db())
        .await
        .unwrap();
    build.past_settle().await;
    build.tick().await;
    assert!(!build.gh().log.contains(&"merge"), "{:?}", build.gh().log);
    let (request, purpose) = build.open_request().await.expect("a request");
    assert_eq!(purpose, "app_merge_blocked");
    let body = build.request_body(request).await;
    assert!(body.contains("a secret Yarvis holds"), "{body}");
    assert!(!body.contains(held), "{body}");
}

#[tokio::test]
async fn a_pr_whose_head_moved_past_the_published_commit_cant_be_approved() {
    let build = AppBuild::start().await;
    build.gh().head = OTHER.into();
    build.publish().await;
    build.tick().await;
    let (request, _) = build.open_request().await.expect("an approval request");

    let (status, body) = build.answer(request, "Approve").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(build.calls("POST", "/repos/acme/widget/pulls/5/reviews"), 0);
    assert_eq!(build.open_request().await.map(|r| r.0), Some(request));
}

#[tokio::test]
async fn a_head_that_moves_before_approval_swaps_the_approval_for_review_again() {
    let build = AppBuild::start().await;
    build.publish().await;
    build.tick().await;
    let (approval, purpose) = build.open_request().await.expect("an approval request");
    assert_eq!(purpose, "approve_pr");

    build.gh().head = OTHER.into();
    build.tick().await;
    let (request, purpose) = build.open_request().await.expect("a request");
    assert_ne!(request, approval);
    assert_eq!(purpose, "app_pr_unpublished");
    assert_eq!(
        build.request_options(request).await,
        ["Review again", "Fail the run"]
    );
    assert!(build.gh().log.is_empty(), "{:?}", build.gh().log);
}

#[tokio::test]
async fn a_paused_build_isnt_published_until_the_run_resumes() {
    let build = AppBuild::start().await;
    let dir = tempfile::tempdir().unwrap();
    let (clone, _) = builder_clone(dir.path(), |clone| {
        commit_file(clone, "a.txt", "new\n", "Add a.txt");
    });
    build.point_at(&clone).await;
    set_paused(build.db(), build.run_id, true).await.unwrap();

    let key = build.builder_key();
    let step = bound_step(build.db(), &key)
        .await
        .unwrap()
        .expect("a live build step");
    let refused = complete_step(
        &build.api.state,
        step,
        &key,
        CompleteInput {
            outcome: StepOutcome::Done,
            summary: "Added a.txt.".into(),
            data: None,
        },
    )
    .await
    .expect_err("a paused run publishes nothing");
    assert!(format!("{refused:?}").contains("paused"), "{refused:?}");
    assert!(
        !build.fake.seen().iter().any(|s| s.method != "GET"),
        "nothing went to GitHub"
    );

    let flagged = || async {
        sqlx::query_scalar::<_, bool>("SELECT publish_paused FROM factory_steps WHERE id = $1")
            .bind(step.id)
            .fetch_one(build.db())
            .await
            .unwrap()
    };
    assert!(flagged().await);

    // The builder's turns end without a report while paused, which would
    // otherwise remind it and then escalate.
    for _ in 0..3 {
        assert_eq!(
            on_turn_end(&build.api.state, &key).await.unwrap(),
            TurnEnd::Paused
        );
    }
    assert!(build.open_request().await.is_none());

    // Resuming tells the builder to report again; a send that doesn't get
    // through leaves the flag for the next try.
    set_paused(build.db(), build.run_id, false).await.unwrap();
    nudge_paused_publish(&build.api.state, build.run_id, |_, _| async { false })
        .await
        .unwrap();
    assert!(flagged().await);
    let sent = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen = sent.clone();
    nudge_paused_publish(&build.api.state, build.run_id, move |_, text| {
        seen.lock().unwrap().push(text);
        async { true }
    })
    .await
    .unwrap();
    let sent = sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(
        sent[0].contains("The user resumed this run. Report done again to publish."),
        "{sent:?}"
    );
    assert!(!flagged().await);

    assert_eq!(build.report_done().await["status"], "done");
    assert!(
        build.fake.seen().iter().any(|s| s.method == "POST"),
        "it published"
    );
}

#[tokio::test]
async fn a_paused_run_submits_no_approval() {
    let build = AppBuild::start().await;
    build.publish().await;
    build.tick().await;
    let (request, _) = build.open_request().await.expect("an approval request");
    sqlx::query("UPDATE factory_runs SET paused_at = now() WHERE id = $1")
        .bind(build.run_id)
        .execute(build.db())
        .await
        .unwrap();

    let (status, body) = build.answer(request, "Approve").await;
    assert_ne!(status, StatusCode::OK, "{body}");
    assert!(body.to_string().contains("paused"), "{body}");
    assert_eq!(build.calls("POST", "/repos/acme/widget/pulls/5/reviews"), 0);
    assert_eq!(build.open_request().await.map(|r| r.0), Some(request));
}

impl AppBuild {
    /// Pauses the run. On a connection of its own when given to a hook: the
    /// test's pool runs on the test's runtime, which is blocked inside the
    /// fake's handler while a hook runs.
    async fn pause_hook(&self) -> Box<dyn Fn() + Send> {
        self.hook("UPDATE factory_runs SET paused_at = now() WHERE id = $1")
            .await
    }

    /// Runs `sql` on the run's id, on a connection of its own as
    /// [`Self::pause_hook`] says.
    async fn hook(&self, sql: &'static str) -> Box<dyn Fn() + Send> {
        let schema: String = sqlx::query_scalar("SELECT current_schema()")
            .fetch_one(self.db())
            .await
            .unwrap();
        let options = (*self.db().connect_options())
            .clone()
            .options([("search_path", schema)]);
        let run_id = self.run_id;
        Box::new(move || {
            let options = options.clone();
            std::thread::spawn(move || {
                tokio::runtime::Runtime::new().unwrap().block_on(async {
                    use sqlx::Connection;
                    let mut db = sqlx::PgConnection::connect_with(&options).await.unwrap();
                    sqlx::query(sql)
                        .bind(run_id)
                        .execute(&mut db)
                        .await
                        .unwrap();
                });
            })
            .join()
            .unwrap();
        })
    }

    async fn resume(&self) {
        self.gh().during_pr_read = None;
        self.gh().during_commit_list = None;
        assert!(set_paused(self.db(), self.run_id, false).await.unwrap());
    }
}

#[tokio::test]
async fn a_pause_that_lands_while_the_merge_is_prepared_holds_it() {
    let build = AppBuild::start().await;
    build.publish().await;
    build.approved(0).await;
    let hook = build.pause_hook().await;
    build.gh().during_commit_list = Some(hook);
    build.tick().await;
    assert!(run(&build.api, build.run_id).await.paused_at.is_some());
    assert!(build.gh().log.is_empty(), "{:?}", build.gh().log);
    assert_eq!(run(&build.api, build.run_id).await.status, "pr_open");

    build.resume().await;
    build.tick().await;
    assert_eq!(build.gh().log, ["merge"]);
}

#[tokio::test]
async fn a_pause_that_lands_while_the_pr_is_read_leaves_it_a_draft() {
    let build = AppBuild::start().await;
    build.publish().await;
    build.approved(0).await;
    sqlx::query("UPDATE factory_tickets SET pr_ready_at = NULL")
        .execute(build.db())
        .await
        .unwrap();
    build.gh().draft = true;
    let hook = build.pause_hook().await;
    build.gh().during_pr_read = Some(hook);
    build.tick().await;
    assert!(run(&build.api, build.run_id).await.paused_at.is_some());
    assert!(build.gh().log.is_empty(), "{:?}", build.gh().log);

    // Nor does a later tick follow the PR until the run resumes.
    build.gh().during_pr_read = None;
    build.tick().await;
    assert!(build.gh().log.is_empty(), "{:?}", build.gh().log);
    build.resume().await;
    build.tick().await;
    assert_eq!(build.gh().log, ["ready"]);
}

#[tokio::test]
async fn a_pause_that_lands_while_an_approval_is_prepared_stops_it() {
    let build = awaiting_approval().await;
    let hook = build.pause_hook().await;
    build.gh().during_pr_read = Some(hook);
    let why = refused_approval(&build, "Approve").await;
    assert!(why.contains("paused"), "{why}");
    assert_eq!(build.calls("POST", "/repos/acme/widget/pulls/5/reviews"), 0);
}

#[tokio::test]
async fn an_approval_answered_elsewhere_meanwhile_isnt_submitted_twice() {
    let build = awaiting_approval().await;
    let hook = build
        .hook("UPDATE factory_requests SET status = 'answered' WHERE run_id = $1")
        .await;
    build.gh().during_pr_read = Some(hook);
    let (request, _) = build.open_request().await.unwrap();
    let (status, body) = build.answer(request, "Approve").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.to_string().contains("already answered"), "{body}");
    assert_eq!(build.calls("POST", "/repos/acme/widget/pulls/5/reviews"), 0);
}

#[tokio::test]
async fn a_container_that_doesnt_start_fails_only_its_own_ticket() {
    let build = AppBuild::start_in_two_repos_with(json!({
        "githubIdentity": "app",
        "containerBuilds": true,
        "minBuilderIsolation": "container",
    }))
    .await;
    until_run(&build.api, build.run_id, "gadget to fail", async || {
        (build.ticket_in("gadget").await.status == "failed").then_some(())
    })
    .await;
    let gadget = build.ticket_in("gadget").await;
    assert_eq!(gadget.builder_isolation.as_deref(), Some("container"));
    let error = gadget.error.unwrap();
    assert!(error.contains("container didn't start"), "{error}");
    let widget = build.ticket_in("widget").await;
    assert_eq!((widget.status.as_str(), widget.error), ("build", None));
    assert_eq!(run(&build.api, build.run_id).await.status, "building");
}

#[tokio::test]
async fn the_quarantine_sweep_keeps_the_repo_of_every_ticket_being_built() {
    let build = AppBuild::start_in_two_repos().await;
    let gadget = build.ticket_in("gadget").await.id;
    // The first ticket's goes by the run's id.
    let folders =
        [build.run_id, gadget, Uuid::new_v4()].map(|key| quarantine_repo(&build.api.state, key));
    let kept = || folders.each_ref().map(|folder| folder.exists());
    for folder in &folders {
        std::fs::create_dir_all(folder).unwrap();
    }
    sweep_quarantine(&build.api.state, build.db())
        .await
        .unwrap();
    assert_eq!(kept(), [true, true, false]);
    sqlx::query("UPDATE factory_tickets SET status = 'pr_open' WHERE id = $1")
        .bind(gadget)
        .execute(build.db())
        .await
        .unwrap();
    sweep_quarantine(&build.api.state, build.db())
        .await
        .unwrap();
    assert_eq!(kept(), [true, false, false]);
}

#[tokio::test]
async fn an_approval_through_the_assistant_is_submitted_and_marked_as_the_chats() {
    let build = AppBuild::start().await;
    build.publish().await;
    build.tick().await;
    let (request, _) = build.open_request().await.expect("an approval request");

    let answered = call_factory_tool(
        &build.api,
        "factory_answer",
        json!({ "requestId": request.to_string(), "choice": "Approve" }),
    )
    .await
    .unwrap();
    assert_eq!(answered["ok"], true, "{answered}");
    assert_eq!(build.calls("POST", "/repos/acme/widget/pulls/5/reviews"), 1);
    let via: Option<String> =
        sqlx::query_scalar("SELECT answered_via FROM factory_requests WHERE id = $1")
            .bind(request)
            .fetch_one(build.db())
            .await
            .unwrap();
    assert_eq!(via.as_deref(), Some("chat"));
}

/// Answers the approval request with `choice`, expecting a refusal that
/// leaves the request open. Returns the refusal.
async fn refused_approval(build: &AppBuild, choice: &str) -> String {
    let (request, _) = build.open_request().await.expect("an approval request");
    let (status, body) = build.answer(request, choice).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(build.open_request().await.map(|r| r.0), Some(request));
    let refused = run(&build.api, build.run_id).await;
    assert_eq!(refused.ticket.approval_review_id, None);
    assert!(build.gh().log.is_empty());
    body.to_string()
}

async fn awaiting_approval() -> AppBuild {
    let build = AppBuild::start().await;
    build.publish().await;
    build.tick().await;
    build
}

#[tokio::test]
async fn an_approval_without_a_saved_user_token_is_refused() {
    let build = AppBuild::start_with(None, true).await;
    build.publish().await;
    build.tick().await;
    let why = refused_approval(&build, "Approve").await;
    assert!(why.contains("sign in to GitHub"), "{why}");
}

/// A run waiting for approval on a repo that requires signed approvals, and
/// the registered key.
async fn awaiting_signed_approval() -> (AppBuild, FakeKey) {
    let build = awaiting_approval().await;
    sqlx::query("UPDATE repos SET require_signed_approval = true WHERE id = $1")
        .bind(build.repo_id)
        .execute(build.db())
        .await
        .unwrap();
    let key = FakeKey::new(1);
    build.api.add_security_key(&key).await;
    (build, key)
}

async fn signature_for_the_pr(build: &AppBuild, key: &mut FakeKey) -> Value {
    let (status, started) = build.api.start_approval("acme", "widget", 5).await;
    assert_eq!(status, StatusCode::OK, "{started}");
    sign_approval(key, &started)
}

/// Answers the open approval request with **Approve** and `signature`.
async fn approve_signed(build: &AppBuild, signature: Value) -> (StatusCode, Value) {
    let (request, _) = build.open_request().await.expect("an approval request");
    build
        .api
        .call_from(
            ORIGIN,
            "POST",
            &format!("/api/factory/requests/{request}/answer"),
            Some(json!({ "choice": "Approve", "signature": signature })),
        )
        .await
}

#[tokio::test]
async fn a_repo_that_requires_signed_approvals_refuses_one_without() {
    let (build, _) = awaiting_signed_approval().await;
    let why = refused_approval(&build, "Approve").await;
    assert!(why.contains("security key"), "{why}");

    let (request, _) = build.open_request().await.unwrap();
    let answered = call_factory_tool(
        &build.api,
        "factory_answer",
        json!({ "requestId": request.to_string(), "choice": "Approve" }),
    )
    .await
    .unwrap();
    assert!(
        answered["error"]
            .as_str()
            .is_some_and(|e| e.contains("security key")),
        "{answered}"
    );
    assert_eq!(build.calls("POST", "/repos/acme/widget/pulls/5/reviews"), 0);
}

#[tokio::test]
async fn a_signed_factory_approval_is_posted_and_submitted_as_the_user() {
    let (build, mut key) = awaiting_signed_approval().await;
    let signature = signature_for_the_pr(&build, &mut key).await;
    let (status, body) = approve_signed(&build, signature).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(build.gh().log, ["comment"], "the tick does the rest");
    let approved = run(&build.api, build.run_id).await;
    assert_eq!(approved.ticket.approval_sha.as_deref(), Some(PUBLISHED));

    let seen = build.fake.seen();
    let posted = |what: &str| {
        seen.iter()
            .position(|s| s.method == "POST" && s.path.ends_with(what))
            .unwrap()
    };
    let (comment, review) = (posted("/issues/5/comments"), posted("/pulls/5/reviews"));
    assert!(comment < review, "the signature is public before it counts");
    assert!(seen[comment].auth.contains("ghs_installation"));
    assert!(seen[review].auth.contains("ghp_user"));
}

#[tokio::test]
async fn a_factory_approval_whose_signature_cant_be_posted_isnt_made() {
    let (build, mut key) = awaiting_signed_approval().await;
    build.gh().comment_fails = true;
    let signature = signature_for_the_pr(&build, &mut key).await;
    let (status, body) = approve_signed(&build, signature).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(build.calls("POST", "/repos/acme/widget/pulls/5/reviews"), 0);
    assert_eq!(
        run(&build.api, build.run_id)
            .await
            .ticket
            .approval_review_id,
        None
    );
    assert!(build.open_request().await.is_some());
}

#[tokio::test]
async fn a_signature_on_a_repo_that_doesnt_need_one_is_still_posted() {
    let build = awaiting_approval().await;
    let mut key = FakeKey::new(1);
    build.api.add_security_key(&key).await;
    let signature = signature_for_the_pr(&build, &mut key).await;
    let (status, body) = approve_signed(&build, signature).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(build.gh().log, ["comment"]);
}

#[tokio::test]
async fn a_signature_for_another_base_doesnt_approve_the_run() {
    let (build, mut key) = awaiting_signed_approval().await;
    build.gh().base = "release";
    let signature = signature_for_the_pr(&build, &mut key).await;
    build.gh().base = "main";
    let (status, body) = approve_signed(&build, signature).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.to_string().contains("another commit"), "{body}");
    assert!(build.gh().log.is_empty());
}

/// Two PRs can share a head, so the signature has to name this one.
#[tokio::test]
async fn a_signature_for_another_pr_doesnt_approve_the_run() {
    let (build, mut key) = awaiting_signed_approval().await;
    let (status, started) = build.api.start_approval("acme", "widget", 6).await;
    assert_eq!(status, StatusCode::OK, "{started}");
    let signature = sign_approval(&mut key, &started);
    let (status, body) = approve_signed(&build, signature).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.to_string().contains("another commit or PR"), "{body}");
    assert!(build.gh().log.is_empty());
}

/// A head pushed by someone else can be signed, but isn't what the factory
/// published; the run's own checks refuse it once the PR is back.
#[tokio::test]
async fn a_signature_over_another_commit_doesnt_approve_the_run() {
    let (build, mut key) = awaiting_signed_approval().await;
    build.gh().head = OTHER.into();
    let signature = signature_for_the_pr(&build, &mut key).await;
    build.gh().head = PUBLISHED.into();
    let (status, body) = approve_signed(&build, signature).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.to_string().contains("another commit"), "{body}");
    assert!(build.gh().log.is_empty());
    assert_eq!(build.calls("POST", "/repos/acme/widget/pulls/5/reviews"), 0);
}

/// The token of a device that has just signed in.
async fn fresh_login(build: &AppBuild) -> String {
    let store = &build.api.state.store;
    let (id, login) = create_device(store, "browser", "login", &Scope::ALL, None)
        .await
        .unwrap();
    sqlx::query("UPDATE devices SET verified_at = $2 WHERE id = $1")
        .bind(&id)
        .bind(yarvis_server::store::now_ms())
        .execute(store.db().unwrap())
        .await
        .unwrap();
    login
}

/// Everything stored about the run's repo.
async fn stored_repo(build: &AppBuild) -> Value {
    let path = format!("/api/repos/{}", build.repo_id);
    let (status, body) = build.api.get(&path).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

/// Puts the run's repo on the app identity, with the requirement as given.
async fn set_requirement(build: &AppBuild, required: bool) {
    sqlx::query(
        "UPDATE repos SET require_signed_approval = $2, github_identity = 'app' WHERE id = $1",
    )
    .bind(build.repo_id)
    .bind(required)
    .execute(build.db())
    .await
    .unwrap();
}

/// Registers `owner/name`, as its own row beside the run's repo.
async fn register_again(build: &AppBuild, owner: &str, name: &str, required: bool) {
    sqlx::query(
        "INSERT INTO repos (name, owner, repo, clone_url, primary_clone_path, require_signed_approval)
         VALUES ('again', $1, $2, 'https://github.com/' || $1 || '/' || $2, '/nowhere', $3)",
    )
    .bind(owner)
    .bind(name)
    .bind(required)
    .execute(build.db())
    .await
    .unwrap();
}

/// Leaves the run's repo as the only one, back on its own clone URL, so one
/// test can try several saves on one database.
async fn put_the_repos_back(build: &AppBuild) {
    sqlx::query("DELETE FROM repos WHERE id <> $1")
        .bind(build.repo_id)
        .execute(build.db())
        .await
        .unwrap();
    sqlx::query(
        "UPDATE repos SET owner = 'acme', repo = 'widget',
           clone_url = 'https://github.com/acme/widget.git' WHERE id = $1",
    )
    .bind(build.repo_id)
    .execute(build.db())
    .await
    .unwrap();
}

/// Every registered repo, as the page lists them.
async fn every_repo(build: &AppBuild) -> Vec<Value> {
    let (status, body) = build.api.get("/api/repos").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body.as_array().unwrap().clone()
}

/// The changes to a repo's requirement in the event log, oldest first.
async fn signing_events(build: &AppBuild) -> Vec<Value> {
    let events = build.api.state.events.since(0).await.unwrap();
    events
        .into_iter()
        .filter(|e| e.kind == "repo.signed_approval_changed")
        .map(|e| e.data)
        .collect()
}

#[tokio::test]
async fn one_save_changes_the_requirement_with_the_other_fields_or_changes_nothing() {
    let build = awaiting_approval().await;
    let repo = format!("/api/repos/{}", build.repo_id);
    let login = fresh_login(&build).await;
    for required in [true, false] {
        set_requirement(&build, !required).await;
        let before = stored_repo(&build).await;
        let name = format!("required {required}");
        let edit = json!({ "name": name, "requireSignedApproval": required });

        let (status, body) = build.api.call("PATCH", &repo, Some(edit.clone())).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert_eq!(body["error"], "reauth_required");
        assert_eq!(stored_repo(&build).await, before);

        let recorded = signing_events(&build).await.len();
        let (status, body) = build
            .api
            .call_as(Some(&login), "PATCH", &repo, Some(edit))
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let saved = stored_repo(&build).await;
        assert_eq!(saved, body);
        assert_eq!(saved["name"], name);
        assert_eq!(saved["requireSignedApproval"], required);
        assert_eq!(
            signing_events(&build).await[recorded..],
            [json!({ "repo": "acme/widget", "required": required })]
        );
    }
}

#[tokio::test]
async fn a_save_that_keeps_the_requirement_needs_no_code() {
    let build = awaiting_approval().await;
    let repo = format!("/api/repos/{}", build.repo_id);
    for required in [true, false] {
        set_requirement(&build, required).await;
        for (i, mut edit) in [
            json!({}),
            json!({ "requireSignedApproval": null }),
            json!({ "requireSignedApproval": required }),
        ]
        .into_iter()
        .enumerate()
        {
            let name = format!("edit {i} at {required}");
            edit["name"] = json!(name);
            let (status, body) = build.api.call("PATCH", &repo, Some(edit)).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(body["name"], name);
            assert_eq!(body["requireSignedApproval"], required);
        }
    }
    assert!(signing_events(&build).await.is_empty());
}

#[tokio::test]
async fn what_the_requirement_protects_stays_refused_while_it_is_on() {
    let build = awaiting_approval().await;
    let repo = format!("/api/repos/{}", build.repo_id);
    let login = fresh_login(&build).await;
    set_requirement(&build, true).await;
    let before = stored_repo(&build).await;
    for protected in [
        json!({ "cloneUrl": "https://github.com/acme/other.git" }),
        json!({ "githubIdentity": "user" }),
    ] {
        for required in [Value::Null, json!(true)] {
            let mut edit = protected.clone();
            edit["name"] = json!("moved");
            edit["requireSignedApproval"] = required;
            let (status, body) = build
                .api
                .call_as(Some(&login), "PATCH", &repo, Some(edit.clone()))
                .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{edit}: {body}");
            assert!(body.to_string().contains("signed approvals"), "{body}");
            assert_eq!(stored_repo(&build).await, before, "{edit}");
        }
    }
}
/// Turning the requirement off covers the repo the save leaves behind, so it
/// takes a fresh sign-in whichever row naming that repo carries it.
#[tokio::test]
async fn a_fresh_save_turns_the_requirement_off_and_moves_the_repo_together() {
    let build = awaiting_approval().await;
    let repo = format!("/api/repos/{}", build.repo_id);
    let login = fresh_login(&build).await;
    for moved in [
        json!({ "cloneUrl": "https://github.com/acme/other.git" }),
        json!({ "githubIdentity": "user" }),
    ] {
        for on_another_row in [false, true] {
            put_the_repos_back(&build).await;
            set_requirement(&build, !on_another_row).await;
            register_again(&build, "Acme", "Widget", on_another_row).await;
            let before = every_repo(&build).await;
            let recorded = signing_events(&build).await.len();
            let mut edit = moved.clone();
            edit["requireSignedApproval"] = json!(false);

            let (status, body) = build.api.call("PATCH", &repo, Some(edit.clone())).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{edit}: {body}");
            assert_eq!(body["error"], "reauth_required");
            assert_eq!(every_repo(&build).await, before, "{edit}");

            let (status, body) = build
                .api
                .call_as(Some(&login), "PATCH", &repo, Some(edit.clone()))
                .await;
            assert_eq!(status, StatusCode::OK, "{edit}: {body}");
            for (field, value) in moved.as_object().unwrap() {
                assert_eq!(&body[field], value);
            }
            let after = every_repo(&build).await;
            assert!(
                after.iter().all(|r| r["requireSignedApproval"] == false),
                "{after:?}"
            );
            assert_eq!(
                signing_events(&build).await[recorded..],
                [json!({ "repo": "acme/widget", "required": false })]
            );
        }
    }
}

#[tokio::test]
async fn moving_onto_a_repo_that_requires_signatures_never_drops_its_requirement() {
    let build = awaiting_approval().await;
    let repo = format!("/api/repos/{}", build.repo_id);
    let login = fresh_login(&build).await;
    for was_required in [true, false] {
        for sent in [Value::Null, json!(false), json!(true)] {
            put_the_repos_back(&build).await;
            set_requirement(&build, was_required).await;
            register_again(&build, "Acme", "Other", true).await;
            let edit = json!({
                "cloneUrl": "https://github.com/acme/other.git",
                "requireSignedApproval": sent,
            });
            let (status, body) = build
                .api
                .call_as(Some(&login), "PATCH", &repo, Some(edit.clone()))
                .await;
            let allowed = !was_required || sent == json!(false);
            let expected = if allowed {
                StatusCode::OK
            } else {
                StatusCode::BAD_REQUEST
            };
            assert_eq!(status, expected, "{was_required} {edit}: {body}");
            let other_still_requires: bool = sqlx::query_scalar(
                "SELECT require_signed_approval FROM repos WHERE repo = 'Other'",
            )
            .fetch_one(build.db())
            .await
            .unwrap();
            assert!(other_still_requires, "{was_required} {edit}");
            assert!(
                yarvis_server::features::workspaces::service::repo_requires_signed_approval(
                    build.db(),
                    build.repo_id
                )
                .await
                .unwrap(),
                "{was_required} {edit}"
            );
        }
    }
}

/// Opened as the user, a PR there would merge without a signature.
#[tokio::test]
async fn an_entry_that_builds_as_the_user_cant_name_a_repo_that_requires_signatures() {
    let build = awaiting_approval().await;
    let repo = format!("/api/repos/{}", build.repo_id);
    let login = fresh_login(&build).await;
    set_requirement(&build, false).await;
    sqlx::query("UPDATE repos SET github_identity = 'user' WHERE id = $1")
        .bind(build.repo_id)
        .execute(build.db())
        .await
        .unwrap();
    register_again(&build, "Acme", "Other", true).await;
    let before = every_repo(&build).await;

    let url = "https://github.com/acme/other.git";
    for edit in [
        json!({ "cloneUrl": url }),
        json!({ "cloneUrl": "git@github.com:ACME/other.git" }),
        json!({ "cloneUrl": url, "githubIdentity": "user" }),
        json!({ "cloneUrl": url, "requireSignedApproval": false }),
    ] {
        let (status, body) = build
            .api
            .call_as(Some(&login), "PATCH", &repo, Some(edit.clone()))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{edit}: {body}");
        assert!(body.to_string().contains("signed approvals"), "{body}");
        assert_eq!(every_repo(&build).await, before, "{edit}");
    }
    let again = json!({ "cloneUrl": url });
    let (status, body) = build.api.call("POST", "/api/repos", Some(again)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.to_string().contains("signed approvals"), "{body}");
    assert_eq!(every_repo(&build).await, before);

    // An edit that leaves the repo where it is isn't a move.
    register_again(&build, "Acme", "Widget", true).await;
    let renamed = json!({ "name": "renamed", "cloneUrl": "https://github.com/acme/widget" });
    // A clone URL is matched to the first repo by name, so the other goes last.
    sqlx::query("UPDATE repos SET name = 'zz' WHERE repo = 'Widget'")
        .execute(build.db())
        .await
        .unwrap();
    let (status, body) = build.api.call("PATCH", &repo, Some(renamed)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    sqlx::query("DELETE FROM repos WHERE repo = 'Widget'")
        .execute(build.db())
        .await
        .unwrap();

    let as_app = json!({ "cloneUrl": url, "githubIdentity": "app" });
    let (status, body) = build.api.call("PATCH", &repo, Some(as_app)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// A run keeps the identity it started with, so moving the entry to the app
/// doesn't make its unfinished runs need a signature.
#[tokio::test]
async fn an_unfinished_run_as_the_user_keeps_its_entry_off_a_repo_that_requires_signatures() {
    let build = awaiting_approval().await;
    let repo = format!("/api/repos/{}", build.repo_id);
    set_requirement(&build, false).await;
    register_again(&build, "Acme", "Other", true).await;
    let moved = || Some(json!({ "cloneUrl": "https://github.com/acme/other.git" }));
    for identity in [Some("user"), None] {
        for (status, allowed) in [
            ("build", false),
            ("pr_review", false),
            ("pr_open", false),
            ("waiting", true),
            ("merged", true),
        ] {
            sqlx::query(
                "UPDATE repos SET owner = 'acme', repo = 'widget',
                   clone_url = 'https://github.com/acme/widget.git' WHERE id = $1",
            )
            .bind(build.repo_id)
            .execute(build.db())
            .await
            .unwrap();
            sqlx::query(
                "UPDATE factory_tickets SET github_identity = $2, status = $3 WHERE repo_id = $1",
            )
            .bind(build.repo_id)
            .bind(identity)
            .bind(status)
            .execute(build.db())
            .await
            .unwrap();
            let (answer, body) = build.api.call("PATCH", &repo, moved()).await;
            let expected = if allowed {
                StatusCode::OK
            } else {
                StatusCode::BAD_REQUEST
            };
            assert_eq!(answer, expected, "{identity:?} {status}: {body}");
            if !allowed {
                assert!(
                    body.to_string().contains("could still merge without one"),
                    "{body}"
                );
                assert_eq!(stored_repo(&build).await["repo"], "widget");
            }
        }
    }
}

#[tokio::test]
async fn a_run_approved_without_a_signature_keeps_its_entry_off_a_repo_that_requires_one() {
    let build = awaiting_approval().await;
    let repo = format!("/api/repos/{}", build.repo_id);
    register_again(&build, "Acme", "Other", true).await;
    sqlx::query("UPDATE factory_tickets SET approval_review_id = 1 WHERE repo_id = $1")
        .bind(build.repo_id)
        .execute(build.db())
        .await
        .unwrap();
    let moved = || Some(json!({ "cloneUrl": "https://github.com/acme/other.git" }));
    let (status, body) = build.api.call("PATCH", &repo, moved()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body.to_string().contains("could still merge without one"),
        "{body}"
    );

    // Once merged, the run has nothing left to merge there.
    sqlx::query("UPDATE factory_tickets SET status = 'merged' WHERE repo_id = $1")
        .bind(build.repo_id)
        .execute(build.db())
        .await
        .unwrap();
    let (status, body) = build.api.call("PATCH", &repo, moved()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// Otherwise a build starting during the save would run as the user on the
/// repo the save moved to.
#[tokio::test]
async fn a_starting_build_takes_the_identity_a_save_under_way_gives_its_repo() {
    let build = awaiting_approval().await;
    sqlx::query("UPDATE repos SET github_identity = 'user' WHERE id = $1")
        .bind(build.repo_id)
        .execute(build.db())
        .await
        .unwrap();
    let ticket: Uuid = sqlx::query_scalar("SELECT id FROM factory_tickets WHERE repo_id = $1")
        .bind(build.repo_id)
        .fetch_one(build.db())
        .await
        .unwrap();
    let mut saving = build.db().begin().await.unwrap();
    sqlx::query("UPDATE repos SET github_identity = 'app' WHERE id = $1")
        .bind(build.repo_id)
        .execute(&mut *saving)
        .await
        .unwrap();
    let finish_saving = async {
        until_one_waits_on_a_lock(&build).await;
        saving.commit().await.unwrap();
    };
    let (identity, ()) = tokio::join!(snapshot_identity(build.db(), ticket), finish_saving);
    assert_eq!(identity.unwrap(), GithubIdentity::App);
}

async fn until_one_waits_on_a_lock(build: &AppBuild) {
    until("a query to wait on a lock", async || {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity
             WHERE datname = current_database() AND wait_event_type = 'Lock'",
        )
        .fetch_one(build.db())
        .await
        .unwrap();
        (waiting > 0).then_some(())
    })
    .await;
}

#[tokio::test]
async fn a_repo_a_workspace_uses_isnt_deleted() {
    let build = awaiting_approval().await;
    let path = format!("/api/repos/{}", build.repo_id);
    let (status, body) = build.api.call("DELETE", &path, None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body.to_string().contains("in use by a workspace"), "{body}");
    stored_repo(&build).await;
}

#[tokio::test]
async fn a_repo_isnt_deleted_when_the_requirement_goes_on_meanwhile() {
    let build = awaiting_approval().await;
    register_again(&build, "acme", "spare", false).await;
    let id: Uuid = sqlx::query_scalar("SELECT id FROM repos WHERE repo = 'spare'")
        .fetch_one(build.db())
        .await
        .unwrap();
    let mut saving = build.db().begin().await.unwrap();
    sqlx::query("LOCK TABLE repos IN SHARE ROW EXCLUSIVE MODE")
        .execute(&mut *saving)
        .await
        .unwrap();
    sqlx::query("UPDATE repos SET require_signed_approval = true WHERE id = $1")
        .bind(id)
        .execute(&mut *saving)
        .await
        .unwrap();

    let path = format!("/api/repos/{id}");
    let delete = build.api.call("DELETE", &path, None);
    let finish_saving = async {
        until_one_waits_on_a_lock(&build).await;
        saving.commit().await.unwrap();
    };
    let ((status, body), ()) = tokio::join!(delete, finish_saving);
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body.to_string().contains("signed approvals"), "{body}");
    let (status, _) = build.api.get(&path).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn saves_of_the_requirement_at_the_same_time_all_finish() {
    let build = awaiting_approval().await;
    let repo = format!("/api/repos/{}", build.repo_id);
    let login = fresh_login(&build).await;
    set_requirement(&build, false).await;
    let saves = (0..4).map(|i| {
        let edit = json!({ "name": format!("save {i}"), "requireSignedApproval": i % 2 == 0 });
        build.api.call_as(Some(&login), "PATCH", &repo, Some(edit))
    });
    for (status, body) in futures_util::future::join_all(saves).await {
        assert_eq!(status, StatusCode::OK, "{body}");
    }
}

#[tokio::test]
async fn turning_the_requirement_on_covers_the_repo_the_save_ends_up_with() {
    let build = awaiting_approval().await;
    let repo = format!("/api/repos/{}", build.repo_id);
    let login = fresh_login(&build).await;
    set_requirement(&build, false).await;
    let before = stored_repo(&build).await;

    let off_the_app = json!({ "githubIdentity": "user", "requireSignedApproval": true });
    let (status, body) = build
        .api
        .call_as(Some(&login), "PATCH", &repo, Some(off_the_app))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(stored_repo(&build).await, before);

    // Another row for the repo the new clone URL names.
    sqlx::query(
        "INSERT INTO repos (name, owner, repo, clone_url, primary_clone_path)
         VALUES ('again', 'Acme', 'Other', 'https://github.com/Acme/Other', '/nowhere')",
    )
    .execute(build.db())
    .await
    .unwrap();
    let moved = json!({
        "cloneUrl": "https://github.com/acme/other.git",
        "requireSignedApproval": true,
    });
    let (status, body) = build
        .api
        .call_as(Some(&login), "PATCH", &repo, Some(moved))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["repo"], "other");
    let required: Vec<bool> =
        sqlx::query_scalar("SELECT require_signed_approval FROM repos WHERE lower(repo) = 'other'")
            .fetch_all(build.db())
            .await
            .unwrap();
    assert_eq!(required, [true, true]);
    assert_eq!(
        signing_events(&build).await,
        [json!({ "repo": "acme/other", "required": true })]
    );
}

#[tokio::test]
async fn one_save_moves_a_repo_to_the_app_and_turns_the_requirement_on() {
    let build = awaiting_approval().await;
    let repo = format!("/api/repos/{}", build.repo_id);
    let login = fresh_login(&build).await;
    sqlx::query("UPDATE repos SET github_identity = 'user' WHERE id = $1")
        .bind(build.repo_id)
        .execute(build.db())
        .await
        .unwrap();
    let before = stored_repo(&build).await;

    let on = json!({ "requireSignedApproval": true });
    let (status, body) = build
        .api
        .call_as(Some(&login), "PATCH", &repo, Some(on))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(stored_repo(&build).await, before);

    let on_the_app = json!({ "githubIdentity": "app", "requireSignedApproval": true });
    let (status, body) = build
        .api
        .call_as(Some(&login), "PATCH", &repo, Some(on_the_app))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["githubIdentity"], "app");
    assert_eq!(body["requireSignedApproval"], true);
}

/// The requirement goes off before the edit and on after it. Whichever write
/// the database refuses, neither is kept.
#[tokio::test]
async fn a_save_the_database_refuses_changes_nothing() {
    let build = awaiting_approval().await;
    let repo = format!("/api/repos/{}", build.repo_id);
    let login = fresh_login(&build).await;
    for (required, refuses) in [
        (false, "name <> 'refused'"),
        (true, "NOT require_signed_approval"),
    ] {
        set_requirement(&build, !required).await;
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "ALTER TABLE repos ADD CONSTRAINT refused CHECK ({refuses})"
        )))
        .execute(build.db())
        .await
        .unwrap();
        let before = stored_repo(&build).await;
        let edit = json!({ "name": "refused", "requireSignedApproval": required });
        let (status, body) = build
            .api
            .call_as(Some(&login), "PATCH", &repo, Some(edit))
            .await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
        assert_eq!(stored_repo(&build).await, before);
        assert!(signing_events(&build).await.is_empty());
        sqlx::query("ALTER TABLE repos DROP CONSTRAINT refused")
            .execute(build.db())
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn only_a_fresh_sign_in_changes_the_signed_approval_setting() {
    let build = awaiting_approval().await;
    let repo = format!("/api/repos/{}", build.repo_id);
    let setting = format!("{repo}/signed-approval");
    let on = || Some(json!({ "required": true }));

    let (status, body) = build.api.call("PUT", &setting, on()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"], "reauth_required");

    let login = fresh_login(&build).await;
    let (status, body) = build.api.call_as(Some(&login), "PUT", &setting, on()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["requireSignedApproval"], true);

    // The general edit route can't turn it off either, and the repo can't be
    // swapped or deleted to start over with it off.
    let edit = json!({ "requireSignedApproval": false });
    let (status, body) = build.api.call("PATCH", &repo, Some(edit)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let elsewhere = json!({ "cloneUrl": "https://github.com/acme/other.git" });
    let (status, body) = build.api.call("PATCH", &repo, Some(elsewhere)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, body) = build.api.call("DELETE", &repo, None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body.to_string().contains("signed approvals"), "{body}");
    let as_user = json!({ "githubIdentity": "user" });
    let (status, body) = build.api.call("PATCH", &repo, Some(as_user)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let off = || Some(json!({ "required": false }));
    let (status, _) = build.api.call("PUT", &setting, off()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Saving the form with the repo's own URL, in either form, is fine.
    for url in [
        "https://github.com/acme/widget.git",
        "git@github.com:acme/widget.git",
    ] {
        let same = json!({ "cloneUrl": url });
        let (status, body) = build.api.call("PATCH", &repo, Some(same)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["requireSignedApproval"], true);
    }

    let (status, body) = build
        .api
        .call_as(Some(&login), "PUT", &setting, off())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["requireSignedApproval"], false);
    let as_user = json!({ "githubIdentity": "user" });
    let (status, body) = build.api.call("PATCH", &repo, Some(as_user)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        signing_events(&build).await,
        [true, false].map(|required| json!({ "repo": "acme/widget", "required": required }))
    );
    // The setting covers only PRs the app opens.
    let (status, body) = build.api.call_as(Some(&login), "PUT", &setting, on()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

/// The run's repo isn't marked itself, but another row for the same GitHub
/// repo is.
#[tokio::test]
async fn registering_the_repo_again_in_other_letter_case_doesnt_drop_the_requirement() {
    let build = awaiting_approval().await;
    sqlx::query(
        "INSERT INTO repos (name, owner, repo, clone_url, primary_clone_path, require_signed_approval)
         VALUES ('again', 'Acme', 'Widget', 'https://github.com/Acme/Widget', '/nowhere', true)",
    )
    .execute(build.db())
    .await
    .unwrap();
    let why = refused_approval(&build, "Approve").await;
    assert!(why.contains("security key"), "{why}");
}

#[tokio::test]
async fn an_approval_of_a_pr_that_closed_is_refused() {
    let build = awaiting_approval().await;
    build.gh().pr_state = "CLOSED";
    let why = refused_approval(&build, "Approve").await;
    assert!(why.contains("no longer open"), "{why}");
}

#[tokio::test]
async fn an_approval_github_records_on_another_commit_is_refused() {
    let build = awaiting_approval().await;
    build.gh().approval_lands_on = Some(OTHER);
    let why = refused_approval(&build, "Approve").await;
    assert!(why.contains("another commit"), "{why}");
}

#[tokio::test]
async fn an_approval_is_refused_when_the_run_changes_while_it_is_prepared() {
    let build = awaiting_approval().await;
    // Its own connection: the test's pool runs on the test's runtime, which
    // is blocked inside the fake's handler while this runs.
    let schema: String = sqlx::query_scalar("SELECT current_schema()")
        .fetch_one(build.db())
        .await
        .unwrap();
    let options = (*build.db().connect_options())
        .clone()
        .options([("search_path", schema)]);
    let run_id = build.run_id;
    build.gh().during_pr_read = Some(Box::new(move || {
        let options = options.clone();
        std::thread::spawn(move || {
            tokio::runtime::Runtime::new().unwrap().block_on(async {
                use sqlx::Connection;
                let mut db = sqlx::PgConnection::connect_with(&options).await.unwrap();
                sqlx::query("UPDATE factory_tickets SET published_head_sha = $2 WHERE run_id = $1")
                    .bind(run_id)
                    .bind(OTHER)
                    .execute(&mut db)
                    .await
                    .unwrap();
            });
        })
        .join()
        .unwrap();
    }));
    let why = refused_approval(&build, "Approve").await;
    assert!(why.contains("run changed"), "{why}");
    assert_eq!(build.calls("POST", "/repos/acme/widget/pulls/5/reviews"), 0);
}

#[tokio::test]
async fn an_answer_that_isnt_approve_is_refused() {
    let build = awaiting_approval().await;
    refused_approval(&build, "Merge it").await;
    assert_eq!(build.calls("POST", "/repos/acme/widget/pulls/5/reviews"), 0);
}

// ---- the tick ----

#[tokio::test]
async fn a_pr_closed_on_github_drops_the_approval_and_asks_as_a_shipping_run_does() {
    let build = awaiting_approval().await;
    let (request, _) = build.open_request().await.expect("an approval request");
    assert!(!build.pending_bells().await.is_empty());
    sqlx::query("UPDATE factory_tickets SET approval_review_id = 9 WHERE run_id = $1")
        .bind(build.run_id)
        .execute(build.db())
        .await
        .unwrap();
    build.gh().pr_state = "CLOSED";

    build.tick().await;
    assert_eq!(build.request_status(request).await, "cancelled");
    let (asked, purpose) = build.open_request().await.expect("the closed-PR question");
    assert_eq!(purpose, "pr_closed");
    assert_eq!(run(&build.api, build.run_id).await.status, "pr_open");
    assert_eq!(
        build.calls("GET", "/repos/acme/widget/pulls/5/reviews/9"),
        0
    );
    // A second tick sees the same close and files nothing more.
    build.tick().await;
    assert_eq!(build.open_request().await.map(|(id, _)| id), Some(asked));

    let (status, body) = build.answer(asked, "Accept the close").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let ended = run(&build.api, build.run_id).await;
    assert_eq!(ended.status, "closed");
    assert!(ended.finished_at.is_some());
    assert!(build.pending_bells().await.is_empty());
}

#[tokio::test]
async fn a_pr_merged_on_github_ends_the_run_as_merged() {
    let build = awaiting_approval().await;
    let (request, _) = build.open_request().await.expect("an approval request");
    build.gh().pr_state = "MERGED";

    build.tick().await;
    let ended = run(&build.api, build.run_id).await;
    assert_eq!(ended.status, "merged");
    assert!(ended.finished_at.is_some());
    assert_eq!(build.request_status(request).await, "cancelled");
    assert!(build.pending_bells().await.is_empty());
    assert!(!build.gh().log.contains(&"merge"));
}

#[tokio::test]
async fn failed_ci_asks_once_to_fix_again_or_fail_however_many_ticks_see_it() {
    let build = AppBuild::start().await;
    build.publish().await;
    build.approved(0).await;
    build.gh().checks = vec![("COMPLETED", Some("FAILURE"))];

    build.tick().await;
    build.tick().await;
    let (request, purpose) = build.open_request().await.expect("a request");
    assert_eq!(purpose, "app_checks_failed");
    let body = build.request_body(request).await;
    assert!(body.contains("CI failed"), "{body}");
    assert_eq!(
        build.request_options(request).await,
        ["Fix again", "Fail the run"]
    );
    let asked: i64 = sqlx::query_scalar("SELECT count(*) FROM factory_requests WHERE run_id = $1")
        .bind(build.run_id)
        .fetch_one(build.db())
        .await
        .unwrap();
    assert_eq!(asked, 1);
    assert_eq!(build.pending_bells().await.len(), 1, "the request rings");
    assert!(build.gh().log.is_empty());
}

#[tokio::test]
async fn fix_again_on_a_blocked_merge_sends_the_builder_back_and_drops_the_approval() {
    let build = AppBuild::start().await;
    build.publish().await;
    build.approved(0).await;
    build.gh().checks = vec![("COMPLETED", Some("FAILURE"))];
    build.tick().await;
    let (request, _) = build.open_request().await.expect("a request");

    let (status, body) = build.answer(request, "Fix again").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let fixing = run(&build.api, build.run_id).await;
    assert_eq!(fixing.status, "building");
    assert_eq!(fixing.stage.as_deref(), Some("build"));
    assert_eq!(fixing.ticket.approval_review_id, None);
    assert_eq!(fixing.ticket.approval_sha, None);
    assert_eq!(fixing.ticket.pr_ready_at, None);
    assert_eq!(build.gh().log, ["dismiss"]);
    assert_eq!(build.events("pr_fix_again").await.len(), 1);
    let build_steps: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM factory_steps WHERE run_id = $1 AND kind = 'build'
           AND status = 'running'",
    )
    .bind(build.run_id)
    .fetch_one(build.db())
    .await
    .unwrap();
    assert_eq!(build_steps, 1);
}

#[tokio::test]
async fn fail_on_a_blocked_merge_ends_the_run_and_closes_the_bot_pr() {
    let build = AppBuild::start().await;
    build.publish().await;
    build.approved(0).await;
    build.gh().merge_refusal = Some("Squash merges are not allowed on this repository.");
    build.tick().await;
    let (request, purpose) = build.open_request().await.expect("a request");
    assert_eq!(purpose, "app_merge_refused");
    let body = build.request_body(request).await;
    assert!(body.contains("allow squash merging"), "{body}");
    assert_eq!(build.events("merge_failed").await.len(), 1);

    let (status, body) = build.answer(request, "Fail the run").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(run(&build.api, build.run_id).await.status, "failed");
    assert_eq!(build.gh().log, ["dismiss", "comment", "close"]);
    assert!(build.pending_bells().await.is_empty());
}

#[tokio::test]
async fn fail_on_the_approval_request_ends_the_run_and_closes_the_bot_pr() {
    let build = AppBuild::start().await;
    build.publish().await;
    build.tick().await;
    let (request, _) = build.open_request().await.expect("an approval request");
    assert_eq!(
        build.request_options(request).await,
        ["Approve", "Fail the run"]
    );

    let (status, body) = build.answer(request, "Fail the run").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(run(&build.api, build.run_id).await.status, "failed");
    assert_eq!(
        build.gh().log,
        ["comment", "close"],
        "no approval to dismiss"
    );
}

#[tokio::test]
async fn ci_that_ran_only_on_the_draft_merges_once_the_settle_time_passes() {
    let build = AppBuild::start().await;
    build.publish().await;
    build.tick().await;
    let (request, _) = build.open_request().await.expect("an approval request");
    let (status, body) = build.answer(request, "Approve").await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // CI finished on the draft; nothing runs again when it leaves draft.
    build.tick().await;
    assert_eq!(build.gh().log, ["ready"]);
    build.tick().await;
    assert_eq!(build.gh().log, ["ready"], "not within the settle time");

    sqlx::query(
        "UPDATE factory_tickets SET pr_ready_at = now() - interval '3 minutes' WHERE run_id = $1",
    )
    .bind(build.run_id)
    .execute(build.db())
    .await
    .unwrap();
    build.tick().await;
    assert_eq!(build.gh().log, ["ready", "merge"]);
}

// A cancelled run may be re-run, so it holds the merge like a pending one
// and asks once the pending grace has passed.
#[tokio::test]
async fn a_cancelled_check_holds_the_merge_until_the_pending_grace() {
    let build = AppBuild::start().await;
    build.publish().await;
    build.approved(0).await;
    build.gh().checks = vec![
        ("COMPLETED", Some("SUCCESS")),
        ("COMPLETED", Some("CANCELLED")),
    ];

    build.tick().await;
    assert!(build.gh().log.is_empty());
    assert!(build.open_request().await.is_none(), "within the grace");

    build.approved(61).await;
    build.tick().await;
    assert!(build.gh().log.is_empty());
    assert_eq!(build.blocked_request().await, ["Fix again", "Fail the run"]);
}

// With no required checks any passing check would do, including one the
// PR adds itself, so the factory leaves the merge to the user.
#[tokio::test]
async fn a_base_branch_with_no_required_checks_is_never_merged() {
    let build = AppBuild::start().await;
    build.publish().await;
    build.approved(0).await;
    build.gh().protection_checks = false;

    build.tick().await;
    build.tick().await;
    assert!(build.gh().log.is_empty());
    assert_eq!(build.blocked_request().await, ["Fix again", "Fail the run"]);
    let (request, _) = build.open_request().await.unwrap();
    let body = build.request_body(request).await;
    assert!(
        body.contains(
            "This repo's main has no required status checks, so the factory can't tell real CI \
             from any passing check. Add required checks, or merge it yourself."
        ),
        "{body}"
    );
}

#[tokio::test]
async fn required_checks_from_a_ruleset_count() {
    let build = AppBuild::start().await;
    build.publish().await;
    build.approved(0).await;
    build.gh().protection_checks = false;
    build.gh().ruleset_checks = true;

    build.tick().await;
    assert_eq!(build.gh().log, ["merge"]);
}

#[tokio::test]
async fn skipped_and_neutral_checks_dont_count_as_ci() {
    let build = AppBuild::start().await;
    build.publish().await;
    build.approved(0).await;
    build.gh().checks = vec![
        ("COMPLETED", Some("SKIPPED")),
        ("COMPLETED", Some("NEUTRAL")),
    ];

    build.tick().await;
    assert!(build.gh().log.is_empty());
    build.gh().checks.push(("COMPLETED", Some("SUCCESS")));
    build.tick().await;
    assert_eq!(build.gh().log, ["merge"]);
}

#[tokio::test]
async fn nothing_merges_until_github_calls_the_merge_state_clean() {
    let build = AppBuild::start().await;
    build.publish().await;
    build.approved(0).await;
    build.gh().merge_state = "BLOCKED";

    build.tick().await;
    assert!(build.gh().log.is_empty());
    assert!(build.pending_bells().await.is_empty(), "within the grace");

    build.approved(31).await;
    build.tick().await;
    build.tick().await;
    assert!(build.gh().log.is_empty());
    let bells = build.pending_bells().await;
    assert_eq!(bells.len(), 1, "{bells:?}");
    assert!(bells[0].contains("merge state BLOCKED"), "{bells:?}");
    assert_eq!(build.blocked_request().await, ["Fix again", "Fail the run"]);

    build.gh().merge_state = "CLEAN";
    build.tick().await;
    assert_eq!(build.gh().log, ["merge"]);
    assert!(build.pending_bells().await.is_empty());
}

#[tokio::test]
async fn a_check_pending_past_its_grace_asks_instead_of_waiting_forever() {
    let build = AppBuild::start().await;
    build.publish().await;
    build.approved(0).await;
    build.gh().checks = vec![("COMPLETED", Some("SUCCESS")), ("QUEUED", None)];

    build.tick().await;
    assert!(build.open_request().await.is_none(), "within the grace");

    build.approved(31).await;
    build.tick().await;
    assert!(
        build.open_request().await.is_none(),
        "pending has a longer grace"
    );

    build.approved(61).await;
    build.tick().await;
    build.tick().await;
    assert!(build.gh().log.is_empty());
    assert_eq!(build.blocked_request().await, ["Fix again", "Fail the run"]);
    let bells = build.pending_bells().await;
    assert_eq!(bells.len(), 1, "{bells:?}");
    assert!(
        bells[0].contains("pending, expected, queued or cancelled"),
        "{bells:?}"
    );
}

#[tokio::test]
async fn a_branch_behind_its_base_is_told_to_update_or_fix_again() {
    let build = AppBuild::start().await;
    build.publish().await;
    build.approved(31).await;
    build.gh().merge_state = "BEHIND";

    build.tick().await;
    assert_eq!(build.blocked_request().await, ["Fix again", "Fail the run"]);
    let (request, _) = build.open_request().await.unwrap();
    let body = build.request_body(request).await;
    assert!(body.contains("update the branch on GitHub"), "{body}");
}

#[tokio::test]
async fn a_pr_retargeted_after_its_review_asks_instead_of_merging() {
    let build = AppBuild::start().await;
    build.publish().await;
    build.approved(0).await;
    build.gh().base = "release";

    build.tick().await;
    assert!(build.gh().log.is_empty());
    let (request, purpose) = build.open_request().await.expect("a request");
    assert_eq!(purpose, "pr_head_changed");
    assert_eq!(run(&build.api, build.run_id).await.status, "pr_open");
    let shown: Option<String> =
        sqlx::query_scalar("SELECT pr_base_ref FROM factory_requests WHERE id = $1")
            .bind(request)
            .fetch_one(build.db())
            .await
            .unwrap();
    assert_eq!(shown.as_deref(), Some("release"));
}

/// A retargeted, approved app PR, with the request it files.
async fn retargeted_after_approval() -> (AppBuild, Uuid) {
    let build = AppBuild::start().await;
    build.publish().await;
    build.approved(0).await;
    build.gh().base = "release";
    build.tick().await;
    let (request, purpose) = build.open_request().await.expect("a request");
    assert_eq!(purpose, "pr_head_changed");
    (build, request)
}

#[tokio::test]
async fn review_again_on_a_retargeted_app_pr_dismisses_the_approval() {
    let (build, request) = retargeted_after_approval().await;

    let (status, body) = build.answer(request, "Review again").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(build.gh().log, ["dismiss"]);
}

// The approval was given for a PR into `main`. Shipping it into `release`
// is a different change, so it needs approving again.
#[tokio::test]
async fn ship_as_is_on_a_retargeted_app_pr_asks_for_a_new_approval() {
    let (build, request) = retargeted_after_approval().await;
    let body = build.request_body(request).await;
    assert!(
        body.contains("asks you to approve again, or to review again if the head isn't"),
        "{body}"
    );

    let (status, body) = build.answer(request, "Ship it as is").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(build.gh().log, ["dismiss"]);
    let shipped = run(&build.api, build.run_id).await;
    assert_eq!(shipped.ticket.shipped_base_ref.as_deref(), Some("release"));
    assert_eq!(shipped.ticket.approval_review_id, None);
    assert_eq!(shipped.ticket.approval_sha, None);
    assert_eq!(shipped.ticket.pr_ready_at, None);
    let (_, purpose) = build.open_request().await.expect("an approval request");
    assert_eq!(purpose, "approve_pr");

    // Nothing merges on the old approval.
    build.tick().await;
    assert_eq!(build.gh().log, ["dismiss"]);
}

#[tokio::test]
async fn a_pr_retargeted_before_the_approval_cant_be_approved() {
    let build = AppBuild::start().await;
    build.publish().await;
    build.tick().await;
    let (request, _) = build.open_request().await.expect("an approval request");
    build.gh().base = "release";

    let (status, body) = build.answer(request, "Approve").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.to_string().contains("different branch"), "{body}");
    assert_eq!(build.calls("POST", "/repos/acme/widget/pulls/5/reviews"), 0);
}

#[tokio::test]
async fn a_cancel_that_lands_while_the_merge_is_prepared_wins() {
    let build = AppBuild::start().await;
    build.publish().await;
    build.approved(0).await;
    // Its own connection: the test's pool runs on the test's runtime, which
    // is blocked inside the fake's handler while this runs.
    let schema: String = sqlx::query_scalar("SELECT current_schema()")
        .fetch_one(build.db())
        .await
        .unwrap();
    let options = (*build.db().connect_options())
        .clone()
        .options([("search_path", schema)]);
    let run_id = build.run_id;
    build.gh().during_commit_list = Some(Box::new(move || {
        let options = options.clone();
        std::thread::spawn(move || {
            tokio::runtime::Runtime::new().unwrap().block_on(async {
                use sqlx::Connection;
                let mut db = sqlx::PgConnection::connect_with(&options).await.unwrap();
                sqlx::query(
                    "WITH run AS (UPDATE factory_runs SET status = 'cancelled' WHERE id = $1)
                     UPDATE factory_tickets SET status = 'cancelled' WHERE run_id = $1",
                )
                .bind(run_id)
                .execute(&mut db)
                .await
                .unwrap();
            });
        })
        .join()
        .unwrap();
    }));

    build.tick().await;
    assert!(!build.gh().log.contains(&"merge"), "{:?}", build.gh().log);
    assert_eq!(run(&build.api, build.run_id).await.status, "cancelled");
}

#[tokio::test]
async fn cancelling_an_approved_run_dismisses_the_approval() {
    let build = AppBuild::start().await;
    build.publish().await;
    build.approved(0).await;

    let (status, body) = build
        .api
        .call(
            "POST",
            &format!("/api/factory/runs/{}/cancel", build.run_id),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(build.gh().log, ["dismiss"]);
}

#[tokio::test]
async fn an_approved_pr_with_no_checks_waits_then_asks_once_after_the_grace() {
    let build = AppBuild::start().await;
    build.publish().await;
    build.approved(0).await;
    build.gh().checks = Vec::new();

    build.tick().await;
    assert!(build.gh().log.is_empty());
    assert!(build.pending_bells().await.is_empty());

    build.approved(31).await;
    build.tick().await;
    build.tick().await;
    assert!(build.gh().log.is_empty());
    let bells = build.pending_bells().await;
    assert_eq!(bells.len(), 1, "{bells:?}");
    assert!(bells[0].contains("No CI check has passed"), "{bells:?}");
    assert_eq!(build.blocked_request().await, ["Fix again", "Fail the run"]);
}

/// Ticks once, expecting the approval to lapse for `why` and be asked for
/// again.
async fn lapses(build: &AppBuild, why: &str) {
    build.tick().await;
    assert_eq!(
        build.gh().log,
        ["dismiss"],
        "the stale approval is dismissed"
    );
    let lapsed = run(&build.api, build.run_id).await;
    assert_eq!(lapsed.ticket.approval_review_id, None);
    assert_eq!(lapsed.status, "pr_open");
    assert_eq!(
        build.events("approval_lapsed").await,
        [Some(why.to_string())]
    );
    let (request, purpose) = build
        .open_request()
        .await
        .expect("a fresh approval request");
    assert_eq!(purpose, "approve_pr");
    let body = build.request_body(request).await;
    assert!(body.contains(&format!("Approve again: {why}.")), "{body}");
}

#[tokio::test]
async fn a_dismissed_approval_is_asked_for_again_instead_of_merging() {
    let build = AppBuild::start().await;
    build.publish().await;
    build.approved(0).await;
    build.gh().review = Some("DISMISSED");
    lapses(&build, "your approval was dismissed or changed on GitHub").await;
}

#[tokio::test]
async fn an_approval_gone_from_github_is_asked_for_again() {
    let build = AppBuild::start().await;
    build.publish().await;
    build.approved(0).await;
    build.gh().review = None;
    lapses(
        &build,
        "the approval you made from Yarvis is gone from GitHub",
    )
    .await;
}

#[tokio::test]
async fn a_pr_that_moved_after_the_approval_asks_to_fix_again_or_fail() {
    let build = AppBuild::start().await;
    build.publish().await;
    build.approved(0).await;
    build.gh().head = OTHER.into();

    build.tick().await;
    assert_eq!(build.gh().log, ["dismiss"]);
    let moved = run(&build.api, build.run_id).await;
    assert_eq!(moved.ticket.approval_review_id, None);
    assert_eq!(moved.status, "pr_open");
    let (request, purpose) = build.open_request().await.expect("a request");
    assert_eq!(purpose, "app_head_moved");
    let body = build.request_body(request).await;
    assert!(
        body.contains("moved past the commit you approved"),
        "{body}"
    );
    assert_eq!(
        build.request_options(request).await,
        ["Fix again", "Fail the run"]
    );
}

#[tokio::test]
async fn no_approval_request_is_filed_while_another_request_is_open() {
    let build = AppBuild::start().await;
    sqlx::query(
        "INSERT INTO factory_requests (run_id, kind, title, body, purpose)
         VALUES ($1, 'escalation', 'Blocked', 'b', 'blocked')",
    )
    .bind(build.run_id)
    .execute(build.db())
    .await
    .unwrap();
    build.publish().await;
    build.tick().await;
    build.tick().await;
    let approval_requests: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM factory_requests WHERE run_id = $1 AND purpose = 'approve_pr'",
    )
    .bind(build.run_id)
    .fetch_one(build.db())
    .await
    .unwrap();
    assert_eq!(approval_requests, 0);
}

#[tokio::test]
async fn an_approval_made_on_github_is_noted_once_and_never_merges() {
    let build = AppBuild::start().await;
    build.gh().outside_approval = true;
    build.publish().await;
    build.tick().await;
    build.tick().await;
    let (request, _) = build.open_request().await.expect("an approval request");
    let body = build.request_body(request).await;
    assert_eq!(body.matches("wasn't made from Yarvis").count(), 1, "{body}");
    assert!(build.gh().log.is_empty());
}

#[tokio::test]
async fn a_pr_the_builder_linked_doesnt_finish_an_app_build() {
    let build = AppBuild::start().await;
    let workspace_repo: Uuid =
        sqlx::query_scalar("SELECT id FROM workspace_repos WHERE workspace_id = $1")
            .bind(build.workspace_id)
            .fetch_one(build.db())
            .await
            .unwrap();
    seed_workspace_pr(build.db(), workspace_repo, 12, "factory-7")
        .await
        .unwrap();
    // Held active once offline provisioning has given up, so only the
    // linked PR could end the build.
    crate::common::until("provisioning to finish", || async {
        let status: String =
            sqlx::query_scalar("SELECT status::text FROM workspaces WHERE id = $1")
                .bind(build.workspace_id)
                .fetch_one(build.db())
                .await
                .unwrap();
        (status != "creating").then_some(())
    })
    .await;
    sqlx::query("UPDATE workspaces SET status = 'active', error = NULL WHERE id = $1")
        .bind(build.workspace_id)
        .execute(build.db())
        .await
        .unwrap();
    build.tick().await;
    let still = run(&build.api, build.run_id).await;
    assert_eq!(still.status, "building");
    assert_eq!(still.ticket.pr_number, None);
}

// ---- publishing the builder's commits ----

/// Runs git in `dir` with a throwaway identity and no signing.
fn git(dir: &Path, args: &[&str]) -> String {
    git_with(dir, args, &[], None)
}

fn git_with(dir: &Path, args: &[&str], env: &[(&str, &str)], stdin: Option<Vec<u8>>) -> String {
    use std::io::Write;
    let mut child = std::process::Command::new("git")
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
        .envs(env.iter().copied())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    if let Some(bytes) = stdin {
        input.write_all(&bytes).unwrap();
    }
    drop(input);
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn commit_file(clone: &Path, path: &str, contents: &str, message: &str) {
    std::fs::write(clone.join(path), contents).unwrap();
    git(clone, &["add", "-A"]);
    git(clone, &["commit", "-q", "-m", message]);
}

/// A clone of a one-commit `main` with the builder's branch `factory-7` on
/// top of it, holding `change`'s commits. Returns the clone and the fork
/// point. The bare origin beside it is the fake GitHub's copy of the repo.
fn builder_clone(dir: &Path, change: impl FnOnce(&Path)) -> (PathBuf, String) {
    builder_clone_on(dir, "old\n", change)
}

/// [`builder_clone`] with `old` as `old.txt` on the base.
fn builder_clone_on(dir: &Path, old: &str, change: impl FnOnce(&Path)) -> (PathBuf, String) {
    let origin = dir.join("origin.git");
    std::fs::create_dir_all(&origin).unwrap();
    git(&origin, &["init", "--bare", "-q"]);
    let clone = dir.join("clone");
    git(dir, &["clone", "-q", origin.to_str().unwrap(), "clone"]);
    std::fs::write(clone.join("README.md"), "hello\n").unwrap();
    std::fs::write(clone.join("old.txt"), old).unwrap();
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

/// Makes a commit on the builder's branch, which isn't checked out.
fn builder_commits(clone: &Path, path: &str, contents: &str, message: &str) {
    git(clone, &["checkout", "-q", "factory-7"]);
    commit_file(clone, path, contents, message);
    git(clone, &["checkout", "-q", "main"]);
}

fn local_branch(clone: &Path) -> String {
    git(clone, &["rev-parse", "refs/heads/factory-7"])
}

impl AppBuild {
    async fn point_at(&self, clone: &Path) {
        let worktree = std::fs::canonicalize(clone.parent().unwrap())
            .unwrap()
            .join("build-worktree");
        if !worktree.exists() {
            git(
                clone,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "--detach",
                    worktree.to_str().unwrap(),
                    "main",
                ],
            );
        }
        let dir = clone.parent().unwrap();
        let daemon = GitDaemon::serve(dir).await;
        git(
            clone,
            &["remote", "set-url", "origin", &daemon.url("origin.git")],
        );
        {
            let mut gh = self.gh();
            gh.origin = Some(dir.join("origin.git"));
            gh.daemon = Some(daemon);
        }
        sqlx::query(
            "UPDATE repos SET primary_clone_path = $2
             WHERE id = (SELECT repo_id FROM factory_tickets WHERE run_id = $1)",
        )
        .bind(self.run_id)
        .bind(clone.to_str().unwrap())
        .execute(self.db())
        .await
        .unwrap();
        sqlx::query(
            // A worktree of the clone, as a build workspace has, for the
            // integrity check before a publish.
            "UPDATE workspace_repos SET branch = 'factory-7', base_branch = 'main', worktree_path = $2
             WHERE workspace_id = $1",
        )
        .bind(self.workspace_id)
        .bind(worktree.to_str().unwrap())
        .execute(self.db())
        .await
        .unwrap();
    }

    async fn report_done(&self) -> Value {
        let key = self.builder_key();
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

    /// Publishes without finishing the step, as a done report would.
    async fn publish_now(&self) -> Result<Published, PublishError> {
        let run = get_run(self.db(), self.run_id).await.unwrap().unwrap();
        publish_build(&self.api.state, &run, "Summary").await
    }

    async fn escalation_body(&self) -> String {
        let (request, purpose) = self.open_request().await.expect("an escalation");
        assert_eq!(purpose, "publish_failed");
        self.request_body(request).await
    }
}

fn is_refused(result: &Result<Published, PublishError>, words: &str) -> bool {
    matches!(result, Err(PublishError::Refused(why)) if why.contains(words))
}

/// A token shape no real credential has: the scan matches on its prefix.
const FAKE_GITHUB_TOKEN: &str = "ghp_FAKEFAKEFAKEFAKEFAKE0000";

impl AppBuild {
    /// Whether anything reached GitHub that writes: a branch, a commit or a PR.
    fn wrote_to_github(&self) -> bool {
        self.fake.seen().iter().any(|s| {
            s.path == "/repos/acme/widget/git/refs"
                || s.path == "/repos/acme/widget/pulls" && s.method == "POST"
                || s.body["query"]
                    .as_str()
                    .is_some_and(|q| q.contains("createCommitOnBranch"))
        })
    }
}

#[tokio::test]
async fn a_credential_in_a_built_file_holds_the_run_and_publishes_nothing() {
    let build = AppBuild::start().await;
    let dir = tempfile::tempdir().unwrap();
    let (clone, _) = builder_clone(dir.path(), |clone| {
        commit_file(
            clone,
            "a.txt",
            &format!("first\nkey = {FAKE_GITHUB_TOKEN}\n"),
            "Add a.txt",
        );
    });
    build.point_at(&clone).await;
    let reply = build.report_done().await;
    assert_eq!(reply["status"], "waiting", "{reply}");
    let body = build.escalation_body().await;
    assert!(body.contains("a GitHub token on line 2 of a.txt"), "{body}");
    assert!(!body.contains(FAKE_GITHUB_TOKEN), "{body}");
    assert!(!build.wrote_to_github());
}

#[tokio::test]
async fn a_secret_yarvis_holds_is_caught_whatever_it_looks_like() {
    let held = "plain-looking-user-token-0001";
    let build = AppBuild::start_with(Some(held), true).await;
    let dir = tempfile::tempdir().unwrap();
    let (clone, _) = builder_clone(dir.path(), |clone| {
        commit_file(clone, "a.txt", &format!("{held}\n"), "Add a.txt");
    });
    build.point_at(&clone).await;
    let result = build.publish_now().await;
    assert!(
        is_refused(&result, "a secret Yarvis holds on line 1 of a.txt"),
        "{result:?}"
    );
    assert!(!build.wrote_to_github());
}

#[tokio::test]
async fn the_build_terminal_s_own_tokens_are_held_secrets_too() {
    let build = AppBuild::start().await;
    let tokens = &build.api.state.session_tokens;
    let session = session_token(
        &tokens.signing_key,
        &format!("ws-claude:{}", build.workspace_id),
    );
    for leaked in [&session, &tokens.attention, &tokens.mcp] {
        let dir = tempfile::tempdir().unwrap();
        let (clone, _) = builder_clone(dir.path(), |clone| {
            commit_file(clone, "a.txt", &format!("ok\n{leaked}\n"), "Add a.txt");
        });
        build.point_at(&clone).await;
        let result = build.publish_now().await;
        assert!(
            is_refused(&result, "a secret Yarvis holds on line 2 of a.txt"),
            "{result:?}"
        );
    }
    assert!(!build.wrote_to_github());
}

#[tokio::test]
async fn a_credential_in_the_pr_text_or_commit_message_publishes_nothing() {
    let build = AppBuild::start().await;
    let dir = tempfile::tempdir().unwrap();
    let (clone, _) = builder_clone(dir.path(), |clone| {
        commit_file(
            clone,
            "a.txt",
            "fine\n",
            &format!("Use {FAKE_GITHUB_TOKEN}"),
        );
    });
    build.point_at(&clone).await;
    let run = get_run(build.db(), build.run_id).await.unwrap().unwrap();
    let result = publish_build(
        &build.api.state,
        &run,
        &format!("Summary with {FAKE_GITHUB_TOKEN}"),
    )
    .await;
    assert!(is_refused(&result, "of the PR body"), "{result:?}");
    let result = build.publish_now().await;
    assert!(is_refused(&result, "of the commit message"), "{result:?}");
    assert!(!build.wrote_to_github());
}

#[tokio::test]
async fn a_token_shaped_line_already_on_the_base_is_published() {
    let build = AppBuild::start().await;
    let dir = tempfile::tempdir().unwrap();
    let base = format!("old\nexample = {FAKE_GITHUB_TOKEN}\n");
    let (clone, _) = builder_clone_on(dir.path(), &base, |clone| {
        commit_file(clone, "old.txt", &format!("{base}more\n"), "Extend old.txt");
    });
    build.point_at(&clone).await;
    let result = build.publish_now().await;
    assert!(result.is_ok(), "{result:?}");

    // A new copy of the same line elsewhere is still caught.
    builder_commits(&clone, "b.txt", &base, "Add b.txt");
    let result = build.publish_now().await;
    assert!(
        is_refused(&result, "a GitHub token on line 2 of b.txt"),
        "{result:?}"
    );
}

#[tokio::test]
async fn done_publishes_the_builders_commits_as_one_bot_commit_and_opens_the_pr() {
    let build = AppBuild::start().await;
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
                "Add a.txt [skip ci]",
                "-m",
                "Co-authored-by: Someone <x@example.com>",
            ],
        );
    });
    build.point_at(&clone).await;
    let built_tree = git(&clone, &["rev-parse", "factory-7^{tree}"]);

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
        .find(|s| {
            s.body["query"]
                .as_str()
                .is_some_and(|q| q.contains("createCommitOnBranch"))
        })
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
        .find(|s| s.method == "POST" && s.path == "/repos/acme/widget/pulls")
        .expect("the PR is opened");
    assert_eq!(pr.body["draft"], true);
    assert_eq!(pr.body["head"], "factory-7");
    let body = pr.body["body"].as_str().unwrap();
    assert!(body.starts_with("Closes #7"));
    assert!(body.contains("```text\nAdded a.txt. @someone\n```"));

    let published = origin_ref(&dir.path().join("origin.git")).unwrap();
    let done = run(&build.api, build.run_id).await;
    assert_eq!(done.status, "building");
    assert_eq!(done.stage.as_deref(), Some("pr_review"));
    assert_eq!(done.ticket.pr_number, Some(5));
    assert_eq!(
        done.ticket.published_head_sha.as_deref(),
        Some(published.as_str())
    );
    assert_eq!(done.ticket.pr_branch.as_deref(), Some("factory-7"));
    assert_eq!(
        local_branch(&clone),
        published,
        "the builder's branch follows"
    );
    assert_eq!(git(&clone, &["rev-parse", "factory-7^{tree}"]), built_tree);
    assert!(build.events("local_sync_failed").await.is_empty());
    assert!(
        build.open_request().await.is_none(),
        "the PR reviewer reads it before the user is asked to approve"
    );
}

#[tokio::test]
async fn a_change_the_api_cant_carry_holds_the_step_for_the_user() {
    let build = AppBuild::start().await;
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
    assert!(!build.gh().log.contains(&"commit"), "nothing is published");
    let held = run(&build.api, build.run_id).await;
    assert_eq!(held.status, "building");
    assert_eq!(held.ticket.published_head_sha, None);
    let body = build.escalation_body().await;
    assert!(body.contains("run.sh has the executable bit set"), "{body}");
    assert!(body.contains("come from the build"), "{body}");
    assert!(body.contains("Choose Continue"), "{body}");
}

#[tokio::test]
async fn a_branch_on_github_with_someone_elses_commits_is_refused() {
    let build = AppBuild::start().await;
    let dir = tempfile::tempdir().unwrap();
    let (clone, _) = builder_clone(dir.path(), |clone| {
        commit_file(clone, "a.txt", "new\n", "Add a.txt");
    });
    build.point_at(&clone).await;
    git(&clone, &["checkout", "-q", "-b", "theirs", "main"]);
    commit_file(&clone, "b.txt", "theirs\n", "Theirs");
    let origin = dir.path().join("origin.git");
    git(
        &clone,
        &["push", "-q", origin.to_str().unwrap(), "theirs:factory-7"],
    );
    git(&clone, &["checkout", "-q", "main"]);

    let refused = build.publish_now().await;
    assert!(
        matches!(refused, Err(PublishError::Refused(_))),
        "{refused:?}"
    );
    assert!(build.gh().log.is_empty());
}

#[tokio::test]
async fn an_object_rewritten_in_the_shared_clone_stops_the_publish() {
    let build = AppBuild::start().await;
    let dir = tempfile::tempdir().unwrap();
    let (clone, fork) = builder_clone(dir.path(), |clone| {
        commit_file(clone, "a.txt", "new\n", "Add a.txt");
    });
    build.point_at(&clone).await;
    // A session overwrites the base's README in the shared object store,
    // keeping its id, as git doesn't re-hash what it reads.
    let readme = git(&clone, &["rev-parse", &format!("{fork}:README.md")]);
    let other = tempfile::tempdir().unwrap();
    git(other.path(), &["init", "-q"]);
    let evil = git_with(
        other.path(),
        &["hash-object", "-w", "--stdin"],
        &[],
        Some(b"evil\n".to_vec()),
    );
    let object = |repo: &Path, id: &str| repo.join("objects").join(&id[..2]).join(&id[2..]);
    let target = object(&clone.join(".git"), &readme);
    let mut perms = std::fs::metadata(&target).unwrap().permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    perms.set_readonly(false);
    std::fs::set_permissions(&target, perms).unwrap();
    std::fs::copy(object(&other.path().join(".git"), &evil), &target).unwrap();

    let refused = build.publish_now().await.unwrap_err();
    assert!(format!("{refused:?}").contains("quarantine"), "{refused:?}");
    assert!(build.gh().log.is_empty(), "{:?}", build.gh().log);
}

#[tokio::test]
async fn a_base_branch_rewritten_on_github_is_refused() {
    let build = AppBuild::start().await;
    build.gh().base_rewritten = true;
    let dir = tempfile::tempdir().unwrap();
    let (clone, _) = builder_clone(dir.path(), |clone| {
        commit_file(clone, "a.txt", "new\n", "Add a.txt");
    });
    build.point_at(&clone).await;
    let refused = build.publish_now().await;
    assert!(
        matches!(refused, Err(PublishError::Refused(_))),
        "{refused:?}"
    );
    assert!(build.gh().log.is_empty());
}

#[tokio::test]
async fn a_file_over_the_size_cap_is_refused() {
    let build = AppBuild::start().await;
    let dir = tempfile::tempdir().unwrap();
    let (clone, _) = builder_clone(dir.path(), |clone| {
        let big = "a".repeat(1024 * 1024 + 1);
        commit_file(clone, "big.txt", &big, "Add a big file");
    });
    build.point_at(&clone).await;
    let refused = build.publish_now().await;
    assert!(is_refused(&refused, "big.txt"), "{refused:?}");
}

#[tokio::test]
async fn a_hand_off_over_the_total_cap_is_refused() {
    let build = AppBuild::start().await;
    let dir = tempfile::tempdir().unwrap();
    let (clone, _) = builder_clone(dir.path(), |clone| {
        for i in 0..9 {
            let file = format!("{i}{}", "b".repeat(1024 * 1024 - 1));
            std::fs::write(clone.join(format!("f{i}.txt")), file).unwrap();
        }
        git(clone, &["add", "-A"]);
        git(clone, &["commit", "-q", "-m", "Add nine files"]);
    });
    build.point_at(&clone).await;
    let refused = build.publish_now().await;
    assert!(
        matches!(refused, Err(PublishError::Refused(_))),
        "{refused:?}"
    );
    assert!(build.gh().log.is_empty());
}

#[tokio::test]
async fn a_second_hand_off_builds_on_the_published_head_without_a_new_branch_or_pr() {
    let build = AppBuild::start().await;
    let dir = tempfile::tempdir().unwrap();
    let (clone, _) = builder_clone(dir.path(), |clone| {
        commit_file(clone, "a.txt", "one\n", "First");
    });
    build.point_at(&clone).await;
    let first = build.publish_now().await.unwrap();
    assert_eq!(local_branch(&clone), first.head);

    builder_commits(&clone, "a.txt", "two\n", "Second");
    let second = build.publish_now().await.unwrap();
    assert_ne!(second.head, first.head);
    assert_eq!(second.pr_number, first.pr_number);
    assert_eq!(build.calls("POST", "/repos/acme/widget/git/refs"), 1);
    assert_eq!(build.gh().log, ["commit", "open_pr", "commit"]);
    let expected: Vec<Value> = build
        .fake
        .seen()
        .into_iter()
        .filter(|s| {
            s.body["query"]
                .as_str()
                .is_some_and(|q| q.contains("createCommitOnBranch"))
        })
        .map(|s| s.body["variables"]["input"]["expectedHeadOid"].clone())
        .collect();
    assert_eq!(expected[1], json!(first.head));
    let after = run(&build.api, build.run_id).await;
    assert_eq!(
        after.ticket.published_head_sha.as_deref(),
        Some(second.head.as_str())
    );
    assert_eq!(local_branch(&clone), second.head);
}

#[tokio::test]
async fn a_branch_left_off_the_published_commit_is_told_how_to_get_back_on_it() {
    let build = AppBuild::start().await;
    let dir = tempfile::tempdir().unwrap();
    let (clone, _) = builder_clone(dir.path(), |clone| {
        commit_file(clone, "a.txt", "one\n", "First");
    });
    build.point_at(&clone).await;
    let built = local_branch(&clone);
    let first = build.publish_now().await.unwrap();
    // As if Yarvis couldn't move the local branch onto the published commit.
    git(&clone, &["update-ref", "refs/heads/factory-7", &built]);
    builder_commits(&clone, "a.txt", "two\n", "Second");

    let refused = build.publish_now().await.unwrap_err();
    assert!(
        matches!(&refused, PublishError::NotOnPublished(p) if *p == first.head),
        "{refused:?}"
    );
    assert!(
        not_on_published_message(&first.head).contains(&format!("git reset --soft {}", first.head))
    );

    // What the message tells the builder to do.
    git(&clone, &["checkout", "-q", "factory-7"]);
    git(&clone, &["reset", "--soft", &first.head]);
    git(&clone, &["commit", "-q", "-m", "Second"]);
    git(&clone, &["checkout", "-q", "main"]);
    let second = build.publish_now().await.unwrap();
    assert_ne!(second.head, first.head);
    assert_eq!(build.gh().log, ["commit", "open_pr", "commit"]);
}

#[tokio::test]
async fn a_retry_adopts_a_commit_an_earlier_publish_made_but_never_recorded() {
    let build = AppBuild::start().await;
    let dir = tempfile::tempdir().unwrap();
    let (clone, _) = builder_clone(dir.path(), |clone| {
        commit_file(clone, "a.txt", "new\n", "Add a.txt");
    });
    build.point_at(&clone).await;
    let built = local_branch(&clone);
    let first = build.publish_now().await.unwrap();
    // As if the commit landed but nothing after it was recorded.
    sqlx::query(
        "UPDATE factory_tickets SET published_head_sha = NULL, pr_branch = NULL, pr_number = NULL,
                pr_url = NULL WHERE run_id = $1",
    )
    .bind(build.run_id)
    .execute(build.db())
    .await
    .unwrap();
    git(&clone, &["update-ref", "refs/heads/factory-7", &built]);

    let retried = build.publish_now().await.unwrap();
    assert_eq!(retried.head, first.head);
    assert_eq!(build.gh().log, ["commit", "open_pr", "open_pr"]);
    let after = run(&build.api, build.run_id).await;
    assert_eq!(
        after.ticket.published_head_sha.as_deref(),
        Some(first.head.as_str())
    );
}

#[tokio::test]
async fn a_retry_after_the_pr_opened_reuses_it() {
    let build = AppBuild::start().await;
    let dir = tempfile::tempdir().unwrap();
    let (clone, _) = builder_clone(dir.path(), |clone| {
        commit_file(clone, "a.txt", "new\n", "Add a.txt");
    });
    build.point_at(&clone).await;
    let first = build.publish_now().await.unwrap();
    let recorded = run(&build.api, build.run_id).await;
    assert_eq!(
        recorded.ticket.pr_number,
        Some(5),
        "recorded as soon as it opened"
    );

    let retried = build.publish_now().await.unwrap();
    assert_eq!(retried, first);
    assert_eq!(build.gh().log, ["commit", "open_pr"]);
}

#[tokio::test]
async fn a_pr_already_open_from_the_branch_is_adopted() {
    let build = AppBuild::start().await;
    build.gh().open_pr_conflicts = true;
    let dir = tempfile::tempdir().unwrap();
    let (clone, _) = builder_clone(dir.path(), |clone| {
        commit_file(clone, "a.txt", "new\n", "Add a.txt");
    });
    build.point_at(&clone).await;
    let published = build.publish_now().await.unwrap();
    assert_eq!(published.pr_number, 5);
    assert_eq!(
        run(&build.api, build.run_id).await.ticket.pr_number,
        Some(5)
    );
}

#[tokio::test]
async fn a_matching_commit_the_app_didnt_make_isnt_adopted() {
    let build = AppBuild::start().await;
    let dir = tempfile::tempdir().unwrap();
    let (clone, _) = builder_clone(dir.path(), |clone| {
        commit_file(clone, "a.txt", "new\n", "Add a.txt");
    });
    build.point_at(&clone).await;
    let built = local_branch(&clone);
    build.publish_now().await.unwrap();
    sqlx::query(
        "UPDATE factory_tickets SET published_head_sha = NULL, pr_branch = NULL, pr_number = NULL,
                pr_url = NULL WHERE run_id = $1",
    )
    .bind(build.run_id)
    .execute(build.db())
    .await
    .unwrap();
    git(&clone, &["update-ref", "refs/heads/factory-7", &built]);
    // The same tree and parent, but pushed by a person rather than made by
    // the app.
    build.gh().bot_commits.clear();

    let refused = build.publish_now().await.unwrap_err();
    assert!(
        format!("{refused:?}").contains("commits the factory didn't publish"),
        "{refused:?}"
    );
    assert_eq!(
        run(&build.api, build.run_id)
            .await
            .ticket
            .published_head_sha,
        None
    );
}

#[tokio::test]
async fn a_pr_another_bot_opened_from_the_branch_isnt_adopted() {
    let build = AppBuild::start().await;
    build.gh().open_pr_conflicts = true;
    build.gh().pr_author = "other-app[bot]";
    let dir = tempfile::tempdir().unwrap();
    let (clone, _) = builder_clone(dir.path(), |clone| {
        commit_file(clone, "a.txt", "new\n", "Add a.txt");
    });
    build.point_at(&clone).await;
    let refused = build.publish_now().await.unwrap_err();
    assert!(
        format!("{refused:?}").contains("opening the PR failed"),
        "{refused:?}"
    );
    assert_eq!(run(&build.api, build.run_id).await.ticket.pr_number, None);
}

#[tokio::test]
async fn two_publishes_at_once_make_one_commit() {
    let build = AppBuild::start().await;
    let dir = tempfile::tempdir().unwrap();
    let (clone, _) = builder_clone(dir.path(), |clone| {
        commit_file(clone, "a.txt", "new\n", "Add a.txt");
    });
    build.point_at(&clone).await;
    let (a, b) = tokio::join!(build.publish_now(), build.publish_now());
    for result in [&a, &b] {
        assert!(
            matches!(result, Ok(_) | Err(PublishError::Busy)),
            "{result:?}"
        );
    }
    assert!(a.is_ok() || b.is_ok(), "{a:?} {b:?}");
    assert_eq!(build.gh().log.iter().filter(|c| **c == "commit").count(), 1);
}

/// `git daemon` serving a folder's repos read-only on loopback. The server's
/// git runs with `protocol.file.allow=never`, so it can't fetch the fake
/// GitHub's repo by path.
pub(crate) struct GitDaemon {
    child: std::process::Child,
    port: u16,
}

impl GitDaemon {
    pub(crate) async fn serve(base: &Path) -> Self {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let child = std::process::Command::new("git")
            .args([
                "daemon",
                "--reuseaddr",
                "--export-all",
                "--listen=127.0.0.1",
                &format!("--port={port}"),
                &format!("--base-path={}", base.display()),
            ])
            .arg(base)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let daemon = Self { child, port };
        crate::common::until("git daemon to listen", || async {
            tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .ok()
        })
        .await;
        daemon
    }

    pub(crate) fn url(&self, repo: &str) -> String {
        format!("git://127.0.0.1:{}/{repo}", self.port)
    }
}

impl Drop for GitDaemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// ---- the PR reviewer, end to end ----

/// A workspace git that answers the PR reviewer: its fetch and checks pass,
/// `rev-parse` has whatever commit it's asked about, and `archive` writes a
/// real tar of one file so the export unpacks. Everything else fails, as
/// offline provisioning does.
fn reviewer_git() -> FakeGitRunner {
    FakeGitRunner::with_options(|args, _| {
        let mut rest = args;
        loop {
            match rest.first().map(String::as_str) {
                Some("-c") => rest = &rest[2..],
                Some(flag) if flag.starts_with("--") => rest = &rest[1..],
                _ => break,
            }
        }
        match rest.first().map(String::as_str) {
            Some("init" | "fetch" | "status" | "update-ref" | "for-each-ref" | "ls-files") => {
                stdout("")
            }
            Some("ls-tree") => stdout("100644 blob aa       16\ta.txt\0"),
            Some("rev-parse") => {
                let asked = rest.last().unwrap().trim_end_matches("^{commit}");
                stdout(&format!("{asked}\n"))
            }
            Some("merge-base") => stdout(&format!("{BASE}\n")),
            Some("diff") if rest.iter().any(|a| a == "--raw") => {
                stdout(":100644 100644 aaaaaaa bbbbbbb M\0a.txt\0")
            }
            Some("diff") if rest.iter().any(|a| a == "--numstat") => stdout(""),
            Some("diff") => stdout("diff --git a/a.txt b/a.txt\n+one\n"),
            Some("archive") => {
                let out = rest
                    .iter()
                    .position(|a| a == "-o")
                    .map(|i| rest[i + 1].clone())
                    .unwrap();
                let src = tempfile::tempdir().unwrap();
                std::fs::write(src.path().join("a.txt"), "one\n").unwrap();
                let made = std::process::Command::new("tar")
                    .arg("-cf")
                    .arg(&out)
                    .arg("-C")
                    .arg(src.path())
                    .arg("a.txt")
                    .status()
                    .unwrap();
                assert!(made.success());
                stdout("")
            }
            _ => exit(1, "offline"),
        }
    })
}

fn reviewer_answer(verdict: &str) -> Value {
    let findings = if verdict == "fix" {
        json!([{ "criterion": 1, "kind": "unmet", "location": "a.txt:1", "detail": "It says one, not two." }])
    } else {
        json!([])
    };
    json!({
        "verdict": verdict,
        "needsHuman": false,
        "needsHumanReason": null,
        "findings": findings,
        "criteria": [{ "n": 1, "met": verdict == "pass", "evidence": "a.txt" }],
    })
}

impl AppBuild {
    /// Gets the build ready for its reviewer: the workspace held active once
    /// offline provisioning gives up, its worktree registered, and a fake
    /// `claude` that saves each reviewer run's prompt and answers with the
    /// next of `verdicts`.
    async fn ready_for_review(&self, fakes: &Path, verdicts: &[&str]) {
        crate::common::until("provisioning to finish", || async {
            let status: String =
                sqlx::query_scalar("SELECT status::text FROM workspaces WHERE id = $1")
                    .bind(self.workspace_id)
                    .fetch_one(self.db())
                    .await
                    .unwrap();
            (status != "creating").then_some(())
        })
        .await;
        sqlx::query("UPDATE workspaces SET status = 'active', error = NULL WHERE id = $1")
            .bind(self.workspace_id)
            .execute(self.db())
            .await
            .unwrap();
        let worktree: String =
            sqlx::query_scalar("SELECT worktree_path FROM workspace_repos WHERE workspace_id = $1")
                .bind(self.workspace_id)
                .fetch_one(self.db())
                .await
                .unwrap();
        // A real worktree of the builder's clone, detached so it doesn't hold
        // the branch the builder commits on, for the reviewer's tamper check.
        let clone: String = sqlx::query_scalar(
            "SELECT primary_clone_path FROM repos
             WHERE id = (SELECT repo_id FROM factory_tickets WHERE run_id = $1)",
        )
        .bind(self.run_id)
        .fetch_one(self.db())
        .await
        .unwrap();
        // `point_at` already made one for a run that publishes.
        if !Path::new(&worktree).exists() {
            std::fs::create_dir_all(Path::new(&worktree).parent().unwrap()).unwrap();
            git(
                Path::new(&clone),
                &["worktree", "add", "-q", "--detach", &worktree, "HEAD"],
            );
        }

        let d = std::fs::canonicalize(fakes).unwrap();
        for (i, verdict) in verdicts.iter().enumerate() {
            std::fs::write(
                d.join(format!("answer-{}.jsonl", i + 1)),
                lines(&[result_line(
                    json!({ "structured_output": reviewer_answer(verdict) }),
                )]),
            )
            .unwrap();
        }
        let dd = d.display();
        let program = fake_claude(
            fakes,
            "claude",
            &format!(
                r#"n=$(cat "{dd}/count" 2>/dev/null || echo 0); n=$((n+1)); echo $n > "{dd}/count"
cat > "{dd}/prompt-$n.txt"
cat "{dd}/answer-$n.jsonl""#
            ),
        );
        self.api
            .state
            .settings
            .set_agent(None, Some(program))
            .unwrap();
    }

    /// Waits for the run's open request, which the review's hand-off files
    /// just after the run is shipping.
    async fn request_until(&self) -> (Uuid, String) {
        until_run(&self.api, self.run_id, "a request", || self.open_request()).await
    }

    /// Ticks, which starts the reviewer, then waits until `done` holds.
    async fn tick_until(&self, what: &str, done: impl Fn(&FactoryRun) -> bool) {
        self.tick().await;
        until_run(&self.api, self.run_id, what, || async {
            let now = run(&self.api, self.run_id).await;
            done(&now).then_some(())
        })
        .await;
    }
}

#[tokio::test]
async fn an_app_run_is_reviewed_then_approved_on_the_reviewed_head_then_merged() {
    let build = AppBuild::start_reviewed().await;
    let dir = tempfile::tempdir().unwrap();
    let (clone, _) = builder_clone(dir.path(), |clone| {
        commit_file(clone, "a.txt", "one\n", "First");
    });
    build.point_at(&clone).await;
    let fakes = tempfile::tempdir().unwrap();
    build.ready_for_review(fakes.path(), &["pass"]).await;

    build.report_done().await;
    let published = run(&build.api, build.run_id)
        .await
        .ticket
        .published_head_sha
        .expect("a published head");
    assert!(build.open_request().await.is_none());

    build
        .tick_until("the review to pass", |r| r.status == "pr_open")
        .await;
    let passed = run(&build.api, build.run_id).await;
    assert_eq!(
        passed.ticket.shipped_head_sha.as_deref(),
        Some(published.as_str())
    );
    assert!(
        passed.ticket.work_stream_id.is_none(),
        "an app run gets no ship stream"
    );
    let (request, purpose) = build.request_until().await;
    assert_eq!(purpose, "approve_pr");
    assert_eq!(build.gh().log, ["commit", "open_pr"]);

    let (status, body) = build.answer(request, "Approve").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let review = build
        .fake
        .seen()
        .into_iter()
        .find(|s| s.method == "POST" && s.path == "/repos/acme/widget/pulls/5/reviews")
        .expect("the user's approval");
    assert_eq!(review.body["commit_id"], json!(published));
    assert_eq!(
        build.gh().log,
        ["commit", "open_pr"],
        "approving doesn't mark ready"
    );

    build.tick().await;
    assert_eq!(build.gh().log, ["commit", "open_pr", "ready"]);
    build.past_settle().await;

    build.tick().await;
    assert_eq!(build.gh().log, ["commit", "open_pr", "ready", "merge"]);
    let merged = run(&build.api, build.run_id).await;
    assert_eq!(merged.status, "merged");
    assert!(build.pending_bells().await.is_empty());
}

#[tokio::test]
async fn a_fix_round_publishes_another_bot_commit_and_the_reviewer_reads_it() {
    let build = AppBuild::start_reviewed().await;
    let dir = tempfile::tempdir().unwrap();
    let (clone, _) = builder_clone(dir.path(), |clone| {
        commit_file(clone, "a.txt", "one\n", "First");
    });
    build.point_at(&clone).await;
    let fakes = tempfile::tempdir().unwrap();
    build.ready_for_review(fakes.path(), &["fix", "pass"]).await;

    build.report_done().await;
    let first = run(&build.api, build.run_id)
        .await
        .ticket
        .published_head_sha
        .unwrap();
    build
        .tick_until("the fix to go back to the builder", |r| {
            r.stage.as_deref() == Some("build")
        })
        .await;
    assert!(
        build.open_request().await.is_none(),
        "no approval while fixes are owed"
    );

    builder_commits(&clone, "a.txt", "two\n", "Second");
    let reply = build.report_done().await;
    assert_eq!(reply["prNumber"], 5);
    let second = run(&build.api, build.run_id).await;
    let second_head = second.ticket.published_head_sha.clone().unwrap();
    assert_ne!(second_head, first);
    assert_eq!(second.stage.as_deref(), Some("pr_review"));
    assert_eq!(build.gh().log, ["commit", "open_pr", "commit"]);

    build
        .tick_until("the second review to pass", |r| r.status == "pr_open")
        .await;
    let passed = run(&build.api, build.run_id).await;
    assert_eq!(
        passed.ticket.shipped_head_sha.as_deref(),
        Some(second_head.as_str()),
        "the review passed the republished head"
    );
    let reviewed: Vec<String> = sqlx::query_scalar(
        "SELECT head_sha FROM factory_pr_reviews WHERE run_id = $1 ORDER BY created_at, id",
    )
    .bind(build.run_id)
    .fetch_all(build.db())
    .await
    .unwrap();
    assert_eq!(reviewed, [first, second_head.clone()]);
    let (_, purpose) = build.request_until().await;
    assert_eq!(purpose, "approve_pr");
}

#[tokio::test]
async fn an_approval_is_refused_when_the_review_passed_another_commit() {
    let build = AppBuild::start().await;
    build.publish().await;
    build.tick().await;
    assert!(build.open_request().await.is_some(), "an approval request");
    sqlx::query("UPDATE factory_tickets SET shipped_head_sha = $2 WHERE run_id = $1")
        .bind(build.run_id)
        .bind(OTHER)
        .execute(build.db())
        .await
        .unwrap();
    let why = refused_approval(&build, "Approve").await;
    assert!(why.contains("review didn't pass"), "{why}");
    assert_eq!(build.calls("POST", "/repos/acme/widget/pulls/5/reviews"), 0);
}

#[tokio::test]
async fn a_reviewed_head_the_factory_didnt_publish_asks_to_review_again_or_fail() {
    let build = AppBuild::start().await;
    build.publish().await;
    sqlx::query("UPDATE factory_tickets SET shipped_head_sha = $2 WHERE run_id = $1")
        .bind(build.run_id)
        .bind(OTHER)
        .execute(build.db())
        .await
        .unwrap();
    build.tick().await;
    let (request, purpose) = build.open_request().await.expect("a request");
    assert_eq!(purpose, "app_pr_unpublished");
    let body = build.request_body(request).await;
    assert!(
        body.contains("commits the factory didn't publish"),
        "{body}"
    );
    assert_eq!(
        build.request_options(request).await,
        ["Review again", "Fail the run"]
    );

    let (status, body) = build.answer(request, "Review again").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let reviewing = run(&build.api, build.run_id).await;
    assert_eq!(reviewing.status, "building");
    assert_eq!(reviewing.stage.as_deref(), Some("pr_review"));
}

#[tokio::test]
async fn an_app_build_workspace_is_marked_when_its_created_so_every_session_there_is_a_builder() {
    let build = AppBuild::start().await;
    let marked: bool =
        sqlx::query_scalar("SELECT factory_app_builder FROM workspaces WHERE id = $1")
            .bind(build.workspace_id)
            .fetch_one(build.db())
            .await
            .unwrap();
    assert!(marked);
    // The flag alone is enough, as when the server stopped before the run
    // row named the workspace.
    sqlx::query("UPDATE factory_tickets SET workspace_id = NULL WHERE run_id = $1")
        .bind(build.run_id)
        .execute(build.db())
        .await
        .unwrap();
    assert!(
        builder_uses_app(&build.api.state, build.workspace_id)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn the_approval_request_says_when_the_user_shipped_the_pr_as_it_was() {
    let build = AppBuild::start().await;
    sqlx::query(
        "INSERT INTO factory_requests
             (run_id, ticket_id, kind, title, body, purpose, status, choice, answered_at)
         VALUES ($1, (SELECT id FROM factory_tickets WHERE run_id = $1), 'escalation',
                 'Needs a person', 'b', 'pr_review_unresolved', 'answered', 'Ship it as is',
                 now())",
    )
    .bind(build.run_id)
    .execute(build.db())
    .await
    .unwrap();
    build.publish().await;
    build.tick().await;
    let (request, _) = build.open_request().await.expect("an approval request");
    let body = build.request_body(request).await;
    assert!(body.contains("you chose to ship it as it was"), "{body}");
    assert!(!body.contains("reviewer passed it"), "{body}");
}

#[tokio::test]
async fn yarvis_merges_an_app_pr_only_on_the_approved_published_head() {
    let build = AppBuild::start().await;
    build.publish().await;
    let merge = |head: &'static str| {
        let api = &build.api;
        async move {
            api.call(
                "POST",
                "/api/github/pr/acme/widget/5/merge",
                Some(json!({ "headSha": head, "method": "SQUASH" })),
            )
            .await
        }
    };
    let (status, body) = merge(PUBLISHED).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        body["error"]
            .as_str()
            .is_some_and(|e| e.contains("Approve it in Yarvis")),
        "{body}"
    );
    build.approved(0).await;
    let (status, body) = merge(OTHER).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let (status, body) = merge(PUBLISHED).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

// A fix round that fails on the engine's side (here a time limit) leaves
// the bot's PR open. The tick closes it once, as Fail the run would.
#[tokio::test]
async fn an_app_run_that_fails_on_the_engines_side_has_its_pr_closed_once() {
    let build = AppBuild::start().await;
    sqlx::query("UPDATE factory_tickets SET pr_number = 5 WHERE run_id = $1")
        .bind(build.run_id)
        .execute(build.db())
        .await
        .unwrap();
    assert!(
        fail_run(build.db(), build.run_id, "the build ran out of time")
            .await
            .unwrap()
    );

    build.tick().await;
    assert_eq!(build.gh().log, ["comment", "close"]);
    build.tick().await;
    assert_eq!(build.gh().log, ["comment", "close"]);
}

// Fix again on failed CI goes back through the builder and the reviewer.
// CI on the new commit finishes before the user approves it, and the
// factory still merges it once the PR has been ready past the settle time.
#[tokio::test]
async fn fix_again_runs_through_a_new_approval_to_the_merge() {
    let build = AppBuild::start_reviewed().await;
    let dir = tempfile::tempdir().unwrap();
    let (clone, _) = builder_clone(dir.path(), |clone| {
        commit_file(clone, "a.txt", "one\n", "First");
    });
    build.point_at(&clone).await;
    let fakes = tempfile::tempdir().unwrap();
    build
        .ready_for_review(fakes.path(), &["pass", "pass"])
        .await;

    build.report_done().await;
    build
        .tick_until("the review to pass", |r| r.status == "pr_open")
        .await;
    let (request, _) = build.request_until().await;
    let (status, body) = build.answer(request, "Approve").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    build.tick().await;
    build.past_settle().await;
    build.gh().checks = vec![("COMPLETED", Some("FAILURE"))];
    build.tick().await;
    let (request, purpose) = build.open_request().await.expect("a request");
    assert_eq!(purpose, "app_checks_failed");

    let path = format!("/api/factory/requests/{request}/answer");
    let asked = json!({ "choice": "Fix again", "answer": "Also refuse uploads over 10 MB." });
    let (status, body) = build.api.call("POST", &path, Some(asked)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(build.gh().log, ["commit", "open_pr", "ready", "dismiss"]);
    builder_commits(&clone, "a.txt", "two\n", "Second");
    build.report_done().await;
    let second = run(&build.api, build.run_id)
        .await
        .ticket
        .published_head_sha
        .unwrap();
    // CI on the new commit finishes before the user approves it.
    build.gh().checks = vec![("COMPLETED", Some("SUCCESS"))];
    build
        .tick_until("the second review to pass", |r| r.status == "pr_open")
        .await;
    // What the user wrote with Fix again counts as asked for.
    let prompt = std::fs::read_to_string(fakes.path().join("prompt-2.txt")).unwrap();
    assert!(
        prompt.contains("Also refuse uploads over 10 MB."),
        "{prompt}"
    );
    let (request, purpose) = build.request_until().await;
    assert_eq!(purpose, "approve_pr");
    let (status, body) = build.answer(request, "Approve").await;
    assert_eq!(status, StatusCode::OK, "{body}");

    build.tick().await;
    let ready = run(&build.api, build.run_id).await;
    // The PR left draft in the first round, so only the time is recorded,
    // and the settle time runs from it.
    assert!(ready.ticket.pr_ready_at.is_some());
    assert_eq!(build.gh().log.last(), Some(&"commit"));
    build.tick().await;
    assert_eq!(build.gh().log.last(), Some(&"commit"), "settling");
    build.past_settle().await;
    build.tick().await;
    assert_eq!(build.gh().log.last(), Some(&"merge"));
    let merged = run(&build.api, build.run_id).await;
    assert_eq!(merged.status, "merged");
    assert_eq!(merged.ticket.approval_sha.as_deref(), Some(second.as_str()));
}

// Someone else pushed to the PR, so closing it would hide their work. The
// tick leaves it open, once.
#[tokio::test]
async fn a_failed_app_runs_pr_with_someone_elses_commits_is_left_open() {
    let build = AppBuild::start().await;
    sqlx::query("UPDATE factory_tickets SET pr_number = 5 WHERE run_id = $1")
        .bind(build.run_id)
        .execute(build.db())
        .await
        .unwrap();
    build.gh().outside_commit = true;
    assert!(
        fail_run(build.db(), build.run_id, "the build ran out of time")
            .await
            .unwrap()
    );

    build.tick().await;
    build.tick().await;
    assert!(build.gh().log.is_empty(), "{:?}", build.gh().log);
    assert_eq!(
        build.events("pr_retired").await,
        [Some(
            "left open: the PR has commits the app didn't make".to_string()
        )]
    );
}

/// `container` where nothing works, so no test reaches the real one.
struct NoContainers;

impl ContainerRunner for NoContainers {
    fn run(&self, _call: Invocation) -> RunFuture<'_> {
        Box::pin(async { Err("no container runtime".into()) })
    }

    fn run_piped(&self, call: Invocation, _pipes: Pipes) -> RunFuture<'_> {
        self.run(call)
    }
}

/// `container` for a run built in a container. The builder's checkout,
/// `/work/widget` inside, is `checkout` on the host, and every exec runs
/// its program on the host with the container's paths swapped for those.
struct InContainer {
    checkout: PathBuf,
    scratch: tempfile::TempDir,
    /// Adds `refs/heads/side` to the bundle the builder hands back, as a
    /// builder that doesn't follow the rules could.
    extra_ref: bool,
    /// Fails the move onto the published commit, as a busy container could.
    fail_follow: bool,
}

impl ContainerRunner for InContainer {
    fn run(&self, call: Invocation) -> RunFuture<'_> {
        panic!("unexpected program: {:?}", call.args)
    }

    fn run_piped(&self, call: Invocation, pipes: Pipes) -> RunFuture<'_> {
        Box::pin(async move {
            let mut args: Vec<String> = call.args.clone();
            assert_eq!(args.remove(0), "exec");
            if args[0] == "--interactive" {
                args.remove(0);
            }
            assert_eq!(args[..2], ["--user", "1000:1000"], "{:?}", call.args);
            // The builder's own PATH, never the image's.
            let path: Vec<String> = args.drain(2..4).collect();
            assert_eq!(
                path,
                ["--env", &format!("PATH={BUILDER_PATH}")],
                "{:?}",
                call.args
            );
            // The in-container deadline; the host has no such `timeout`.
            assert_eq!(
                args[3..6],
                ["/usr/bin/timeout", "-s", "KILL"],
                "{:?}",
                call.args
            );
            let mut argv: Vec<String> = args[7..]
                .iter()
                .map(|arg| match arg.as_str() {
                    "/work/widget" => self.checkout.display().to_string(),
                    "/tmp/yarvis-incoming.bundle" => {
                        self.scratch.path().join("in.bundle").display().to_string()
                    }
                    other => other.to_string(),
                })
                .collect();
            if self.fail_follow && argv.iter().any(|a| a.contains("git update-ref")) {
                return Ok(Output {
                    success: false,
                    stdout: String::new(),
                    stderr: "the container is busy".into(),
                });
            }
            if self.extra_ref && argv.iter().any(|a| a == "bundle") {
                argv.push("refs/heads/side".into());
            }
            let mut command = std::process::Command::new(&argv[0]);
            command.args(&argv[1..]);
            command.stdin(match &pipes.stdin {
                Some(path) => std::process::Stdio::from(std::fs::File::open(path).unwrap()),
                None => std::process::Stdio::null(),
            });
            if let Some(OutputFile { path, .. }) = &pipes.stdout {
                command.stdout(std::fs::File::create_new(path).unwrap());
            }
            let out = command.output().unwrap();
            Ok(Output {
                success: out.status.success(),
                stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            })
        })
    }
}

impl AppBuild {
    /// Makes the run one built in a container whose checkout is `checkout`.
    /// The repo's clone points nowhere, so a publish that read it would fail.
    async fn build_in_container(&mut self, checkout: &Path, extra_ref: bool) {
        self.build_in_container_with(checkout, extra_ref, false)
            .await;
    }

    async fn build_in_container_with(
        &mut self,
        checkout: &Path,
        extra_ref: bool,
        fail_follow: bool,
    ) {
        let url = self.gh().daemon.as_ref().unwrap().url("origin.git");
        sqlx::query(
            "UPDATE repos SET clone_url = $2, primary_clone_path = '/nonexistent/clone'
             WHERE id = $1",
        )
        .bind(self.repo_id)
        .bind(url)
        .execute(self.db())
        .await
        .unwrap();
        sqlx::query("UPDATE factory_tickets SET builder_isolation = 'container' WHERE run_id = $1")
            .bind(self.run_id)
            .execute(self.db())
            .await
            .unwrap();
        // The snapshot repo is fetched with the server's own git.
        let root = self._root.path().to_path_buf();
        self.api.state.workspaces = State::with_root(&root)
            .with_git(Arc::new(HardenedGitRunner::with_env(Default::default())))
            .with_starter(|_| Box::pin(async { Err("no sessions in tests".to_string()) }));
        self.api.state.factory_containers = Containers::with_runner(Arc::new(InContainer {
            checkout: checkout.to_path_buf(),
            scratch: tempfile::tempdir().unwrap(),
            extra_ref,
            fail_follow,
        }));
    }
}

#[tokio::test]
async fn a_container_build_publishes_from_its_bundle_and_moves_the_builders_branch() {
    let mut build = AppBuild::start().await;
    let dir = tempfile::tempdir().unwrap();
    let (checkout, fork) = builder_clone(dir.path(), |clone| {
        commit_file(clone, "a.txt", "new file\n", "Add a.txt");
    });
    build.point_at(&checkout).await;
    // Where the seed left the builder.
    git(&checkout, &["update-ref", "refs/yarvis/base", &fork]);
    build.build_in_container(&checkout, false).await;

    let reply = build.report_done().await;
    assert_eq!(reply["status"], "done", "{reply}");
    let commit = build
        .fake
        .seen()
        .into_iter()
        .find(|s| {
            s.body["query"]
                .as_str()
                .is_some_and(|q| q.contains("createCommitOnBranch"))
        })
        .expect("the commit is made through GraphQL");
    let input = &commit.body["variables"]["input"];
    assert_eq!(input["expectedHeadOid"], fork);
    assert_eq!(input["fileChanges"]["additions"][0]["path"], "a.txt");
    let published = run(&build.api, build.run_id)
        .await
        .ticket
        .published_head_sha
        .expect("a published head");
    assert_eq!(local_branch(&checkout), published);
    assert_eq!(
        git(&checkout, &["rev-parse", "refs/yarvis/published"]),
        published
    );
    assert!(build.events("local_sync_failed").await.is_empty());
}

#[tokio::test]
async fn a_container_bundle_with_more_than_the_branch_publishes_nothing() {
    let mut build = AppBuild::start().await;
    let dir = tempfile::tempdir().unwrap();
    let (checkout, fork) = builder_clone(dir.path(), |clone| {
        commit_file(clone, "a.txt", "new file\n", "Add a.txt");
    });
    build.point_at(&checkout).await;
    git(&checkout, &["branch", "side", "factory-7"]);
    git(&checkout, &["update-ref", "refs/yarvis/base", &fork]);
    build.build_in_container(&checkout, true).await;

    let result = build.publish_now().await;
    assert!(
        is_refused(&result, "must hold refs/heads/factory-7 and nothing else"),
        "{result:?}"
    );
    assert!(!build.wrote_to_github());
}

#[tokio::test]
async fn a_container_bundle_that_builds_on_an_unknown_commit_publishes_nothing() {
    let mut build = AppBuild::start().await;
    let dir = tempfile::tempdir().unwrap();
    let (checkout, _fork) = builder_clone(dir.path(), |clone| {
        commit_file(clone, "a.txt", "one\n", "One");
        commit_file(clone, "b.txt", "two\n", "Two");
    });
    build.point_at(&checkout).await;
    // The bundle then needs the first commit, which only the builder has.
    let first = git(&checkout, &["rev-parse", "factory-7~1"]);
    git(&checkout, &["update-ref", "refs/yarvis/base", &first]);
    build.build_in_container(&checkout, false).await;

    let result = build.publish_now().await;
    assert!(
        is_refused(&result, "isn't on the base or the published branch"),
        "{result:?}"
    );
    assert!(!build.wrote_to_github());
}

/// The commit `createCommitOnBranch` was called with last.
fn last_commit_input(build: &AppBuild) -> Value {
    build
        .fake
        .seen()
        .into_iter()
        .rfind(|s| {
            s.body["query"]
                .as_str()
                .is_some_and(|q| q.contains("createCommitOnBranch"))
        })
        .expect("a commit through GraphQL")
        .body["variables"]["input"]
        .clone()
}

#[tokio::test]
async fn a_container_builds_second_publish_builds_on_the_published_commit() {
    let mut build = AppBuild::start().await;
    let dir = tempfile::tempdir().unwrap();
    let (checkout, fork) = builder_clone(dir.path(), |clone| {
        commit_file(clone, "a.txt", "one\n", "Add a.txt");
    });
    build.point_at(&checkout).await;
    git(&checkout, &["update-ref", "refs/yarvis/base", &fork]);
    build.build_in_container(&checkout, false).await;
    let first = build.publish_now().await.unwrap().head;
    assert_eq!(local_branch(&checkout), first);

    // A fix round: the builder commits on top of the published commit.
    builder_commits(&checkout, "b.txt", "two\n", "Add b.txt");
    let second = build.publish_now().await.unwrap().head;

    let input = last_commit_input(&build);
    assert_eq!(input["expectedHeadOid"], first);
    assert_eq!(input["fileChanges"]["additions"][0]["path"], "b.txt");
    assert_ne!(second, first);
    assert_eq!(local_branch(&checkout), second);
    assert_eq!(
        git(&checkout, &["rev-parse", "refs/yarvis/published"]),
        second
    );
}

#[tokio::test]
async fn a_container_branch_with_nothing_past_the_base_publishes_nothing() {
    let mut build = AppBuild::start().await;
    let dir = tempfile::tempdir().unwrap();
    let (checkout, fork) = builder_clone(dir.path(), |_| {});
    build.point_at(&checkout).await;
    git(&checkout, &["update-ref", "refs/yarvis/base", &fork]);
    build.build_in_container(&checkout, false).await;

    assert_eq!(build.publish_now().await, Err(PublishError::NothingNew));
    assert!(!build.wrote_to_github());
}

#[tokio::test]
async fn a_failed_move_onto_the_published_commit_is_recorded_and_the_next_publish_asks() {
    let mut build = AppBuild::start().await;
    let dir = tempfile::tempdir().unwrap();
    let (checkout, fork) = builder_clone(dir.path(), |clone| {
        commit_file(clone, "a.txt", "one\n", "Add a.txt");
    });
    build.point_at(&checkout).await;
    git(&checkout, &["update-ref", "refs/yarvis/base", &fork]);
    let built = local_branch(&checkout);
    build.build_in_container_with(&checkout, false, true).await;

    let published = build.publish_now().await.unwrap();
    assert_eq!(published.pr_number, 5);
    assert_eq!(
        run(&build.api, build.run_id)
            .await
            .ticket
            .published_head_sha,
        Some(published.head.clone())
    );
    assert_eq!(local_branch(&checkout), built, "the branch stayed put");
    assert_eq!(build.events("local_sync_failed").await.len(), 1);

    // The builder carries on from where it was: the next publish says it
    // doesn't build on the published commit, rather than failing to read.
    builder_commits(&checkout, "b.txt", "two\n", "Add b.txt");
    assert_eq!(
        build.publish_now().await,
        Err(PublishError::NotOnPublished(published.head))
    );
}

#[tokio::test]
async fn a_remote_url_that_reads_as_an_option_is_never_given_to_git() {
    let mut build = AppBuild::start().await;
    let dir = tempfile::tempdir().unwrap();
    let (checkout, fork) = builder_clone(dir.path(), |clone| {
        commit_file(clone, "a.txt", "one\n", "Add a.txt");
    });
    build.point_at(&checkout).await;
    git(&checkout, &["update-ref", "refs/yarvis/base", &fork]);
    build.build_in_container(&checkout, false).await;
    sqlx::query("UPDATE repos SET clone_url = '--upload-pack=touch /tmp/x' WHERE id = $1")
        .bind(build.repo_id)
        .execute(build.db())
        .await
        .unwrap();

    let result = build.publish_now().await;
    assert!(
        matches!(&result, Err(PublishError::Failed(why)) if why.contains("no remote URL git can be given")),
        "{result:?}"
    );
    assert!(!build.wrote_to_github());
}

#[tokio::test]
async fn a_commit_subject_past_the_listing_cap_publishes_nothing() {
    let build = AppBuild::start().await;
    let dir = tempfile::tempdir().unwrap();
    let message = dir.path().join("message");
    std::fs::write(&message, "x".repeat(5 * 1024 * 1024)).unwrap();
    let (clone, _) = builder_clone(dir.path(), |clone| {
        std::fs::write(clone.join("a.txt"), "new\n").unwrap();
        git(clone, &["add", "-A"]);
        git(clone, &["commit", "-q", "-F", message.to_str().unwrap()]);
    });
    build.point_at(&clone).await;

    let result = build.publish_now().await;
    assert!(
        matches!(&result, Err(PublishError::Failed(why)) if why.contains("more than")),
        "{result:?}"
    );
    assert!(!build.wrote_to_github());
}
