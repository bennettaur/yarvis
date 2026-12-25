//! Tests for approving a pull request with a hardware security key, for PRs
//! the factory didn't open. The factory's own are in
//! `factory_app_identity.rs`.

use std::sync::{Arc, Mutex};

use axum::http::StatusCode;
use serde_json::{Value, json};
use yarvis_server::features::github::State as Forge;
use yarvis_server::settings::TextField;

use crate::common::ORIGIN;
use crate::common::features::Api;
use crate::common::security_key::{FakeKey, unb64};
use crate::factory_app_identity::FakeSigner;
use crate::github::{Fake, Seen, json_reply, setup_with};
use crate::merge_queue::{add_factory_pr, return_to_first_build, run_blocking};

const HEAD: &str = "1111111111111111111111111111111111111111";
const OTHER: &str = "2222222222222222222222222222222222222222";

struct Gh {
    head: &'static str,
    base: &'static str,
    state: &'static str,
    author: &'static str,
    draft: bool,
    /// GitHub's refusal to arm auto-merge.
    auto_merge_refusal: Option<&'static str>,
    comment_fails: bool,
    /// The commit GitHub records the bot's approval on, when not the one
    /// asked for.
    approval_lands_on: Option<&'static str>,
    /// The base branch's ruleset dismisses approvals of earlier commits.
    dismisses_stale: bool,
    /// The base branch's ruleset requires a status check.
    requires_checks: bool,
    /// The base branch once the bot has approved.
    base_after_approval: Option<&'static str>,
    /// The calls that changed something, in order.
    log: Vec<&'static str>,
}

fn answer(gh: &mut Gh, seen: &Seen) -> axum::response::Response {
    match (seen.method.as_str(), seen.path.as_str()) {
        ("GET", "/repos/acme/widget/installation") => {
            json_reply(200, &json!({ "id": 42, "app_slug": "yarvis" }))
        }
        ("POST", "/app/installations/42/access_tokens") => json_reply(
            201,
            &json!({ "token": "ghs_installation", "expires_at": "2099-01-01T00:00:00Z" }),
        ),
        ("GET", "/repos/acme/widget/pulls/5") => json_reply(
            200,
            &json!({
                "number": 5,
                "node_id": "PR_node",
                "title": "Add a widget",
                "html_url": "https://github.com/acme/widget/pull/5",
                "state": gh.state,
                "draft": gh.draft,
                "user": { "login": gh.author },
                "head": { "sha": gh.head, "ref": "widget" },
                "base": { "ref": gh.base, "repo": { "full_name": "acme/widget" } },
            }),
        ),
        ("POST", "/repos/acme/widget/issues/5/comments") if gh.comment_fails => {
            json_reply(500, &json!({ "message": "boom" }))
        }
        ("POST", "/repos/acme/widget/issues/5/comments") => {
            gh.log.push("comment");
            json_reply(201, &json!({ "id": 1 }))
        }
        ("POST", "/repos/acme/widget/pulls/5/reviews") => {
            gh.log.push("approve");
            if let Some(base) = gh.base_after_approval {
                gh.base = base;
            }
            let commit = gh
                .approval_lands_on
                .map(Value::from)
                .unwrap_or_else(|| seen.body["commit_id"].clone());
            json_reply(
                200,
                &json!({ "id": 9, "state": "APPROVED", "commit_id": commit }),
            )
        }
        ("GET", "/repos/acme/widget/branches/main") => json_reply(200, &json!({ "name": "main" })),
        ("GET", "/repos/acme/widget/rules/branches/main") => {
            let mut rules = vec![json!({ "type": "pull_request", "parameters": {
                "required_approving_review_count": 1,
                "dismiss_stale_reviews_on_push": gh.dismisses_stale,
                "require_last_push_approval": false,
            } })];
            if gh.requires_checks {
                rules.push(json!({ "type": "required_status_checks", "parameters": {
                    "required_status_checks": [{ "context": "ci" }] } }));
            }
            json_reply(200, &Value::from(rules))
        }
        ("POST", "/graphql") => {
            let query = seen.body["query"].as_str().unwrap_or_default();
            if query.contains("markPullRequestReadyForReview") {
                gh.log.push("ready");
            } else if query.contains("enablePullRequestAutoMerge") {
                if let Some(why) = gh.auto_merge_refusal {
                    return json_reply(200, &json!({ "errors": [{ "message": why }] }));
                }
                gh.log.push("arm");
            } else if query.contains("mergePullRequest") {
                gh.log.push("merge");
            }
            json_reply(
                200,
                &json!({ "data": { "repository": { "pullRequest": { "id": "PR_node" } } } }),
            )
        }
        _ => json_reply(404, &json!({ "message": "Not Found" })),
    }
}

struct Approval {
    api: Api,
    fake: Fake,
    gh: Arc<Mutex<Gh>>,
    key: FakeKey,
}

impl Approval {
    async fn new() -> Self {
        let (api, fake) = setup_with(Some("ghp_user"), |endpoints| {
            Forge::with_app_signer(endpoints, Arc::new(FakeSigner))
        })
        .await;
        api.state
            .settings
            .set_text_field(TextField::FactoryGithubAppClientId, Some("Iv1.test".into()))
            .unwrap();
        let gh = Arc::new(Mutex::new(Gh {
            head: HEAD,
            base: "main",
            state: "open",
            author: "me",
            draft: false,
            auto_merge_refusal: None,
            comment_fails: false,
            approval_lands_on: None,
            dismisses_stale: true,
            requires_checks: true,
            base_after_approval: None,
            log: Vec::new(),
        }));
        let shared = gh.clone();
        fake.answer(move |seen| answer(&mut shared.lock().unwrap(), seen));
        let key = FakeKey::new(1);
        api.add_security_key(&key).await;
        Self { api, fake, gh, key }
    }

    fn gh(&self) -> std::sync::MutexGuard<'_, Gh> {
        self.gh.lock().unwrap()
    }

    async fn start(&self) -> (StatusCode, Value) {
        self.api.start_approval("acme", "widget", 5).await
    }

    /// Starts an approval and signs it with the key.
    async fn signed(&mut self) -> Value {
        let (status, started) = self.start().await;
        assert_eq!(status, StatusCode::OK, "{started}");
        sign_approval(&mut self.key, &started)
    }

    /// Signs and sends an approval that the bot makes but that isn't set to
    /// merge. Returns why.
    async fn refused_merge(&mut self) -> String {
        let signature = self.signed().await;
        let (status, body) = self.send(signature).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["merge"]["state"], "refused");
        let log = &self.gh().log;
        assert!(log.contains(&"approve"), "{log:?}");
        assert!(!log.contains(&"arm") && !log.contains(&"merge"), "{log:?}");
        body["merge"]["reason"].as_str().unwrap().to_string()
    }

    async fn send(&self, signature: Value) -> (StatusCode, Value) {
        self.api
            .call_from(ORIGIN, "POST", "/api/signed-approvals", Some(signature))
            .await
    }
}

/// The body a page sends back for what `/challenge` answered.
pub(crate) fn sign_approval(key: &mut FakeKey, started: &Value) -> Value {
    let challenge = unb64(started["publicKey"]["challenge"].as_str().unwrap());
    let assertion = key.sign("localhost", ORIGIN, &challenge).body();
    json!({
        "challengeId": started["challengeId"],
        "statement": started["statement"],
        "assertion": assertion,
    })
}

#[tokio::test]
async fn a_signed_approval_is_posted_then_approved_and_set_to_merge() {
    let mut a = Approval::new().await;
    a.gh().draft = true;
    let (status, started) = a.start().await;
    assert_eq!(status, StatusCode::OK, "{started}");
    assert_eq!(started["pullRequest"]["title"], "Add a widget");
    assert_eq!(started["pullRequest"]["author"], "me");
    let statement: Value = serde_json::from_str(started["statement"].as_str().unwrap()).unwrap();
    assert_eq!(statement["repo"], "acme/widget");
    assert_eq!(statement["pr"], 5);
    assert_eq!(statement["head"], HEAD);
    assert_eq!(statement["base"], "main");
    let expires: chrono::DateTime<chrono::Utc> =
        statement["expires"].as_str().unwrap().parse().unwrap();
    let left = (expires - chrono::Utc::now()).num_seconds();
    assert!((60..=120).contains(&left), "{left}s left");
    assert!(a.gh().log.is_empty(), "nothing moves before the signature");

    let signature = sign_approval(&mut a.key, &started);
    let (status, body) = a.send(signature.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["head"], HEAD);
    assert_eq!(body["merge"]["state"], "armed");
    assert_eq!(a.gh().log, ["comment", "ready", "approve", "arm"]);

    let seen = a.fake.seen();
    let review = seen
        .iter()
        .find(|s| s.path.ends_with("/reviews"))
        .expect("the bot's review");
    assert_eq!(review.body["commit_id"], HEAD);
    assert!(review.auth.contains("ghs_installation"), "{}", review.auth);
    let armed = seen
        .iter()
        .find(|s| s.body.to_string().contains("enablePullRequestAutoMerge"))
        .unwrap();
    assert_eq!(armed.body["variables"]["head"], HEAD);
    assert_eq!(armed.body["variables"]["method"], "SQUASH");

    // The comment carries the signed text and the assertion unchanged.
    let comment = seen
        .iter()
        .find(|s| s.path.ends_with("/comments"))
        .and_then(|s| s.body["body"].as_str())
        .unwrap();
    assert!(comment.starts_with("<!-- yarvis-signed-approval -->\n"));
    let payload = comment
        .split("```json\n")
        .nth(1)
        .and_then(|rest| rest.split("\n```").next())
        .unwrap();
    let payload: Value = serde_json::from_str(payload).unwrap();
    assert_eq!(payload["statement"], started["statement"]);
    assert_eq!(payload["assertion"], signature["assertion"]);

    let recorded: Vec<Value> = sqlx::query_scalar(
        "SELECT data::jsonb FROM events WHERE kind = 'pull_request.approval_signed'",
    )
    .fetch_all(a.api.state.store.db().unwrap())
    .await
    .unwrap();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0]["keyId"], "key-1");
    assert_eq!(recorded[0]["head"], HEAD);
}

#[tokio::test]
async fn a_signature_works_once() {
    let mut a = Approval::new().await;
    let signature = a.signed().await;
    assert_eq!(a.send(signature.clone()).await.0, StatusCode::OK);
    let (status, body) = a.send(signature).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.to_string().contains("already used"), "{body}");
    assert_eq!(a.gh().log, ["comment", "approve", "arm"]);
}

#[tokio::test]
async fn a_statement_changed_after_signing_is_refused() {
    let mut a = Approval::new().await;
    let mut signature = a.signed().await;
    let changed = signature["statement"]
        .as_str()
        .unwrap()
        .replace("\"pr\":5", "\"pr\":6");
    signature["statement"] = json!(changed);
    let (status, body) = a.send(signature).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body.to_string().contains("different approval"),
        "refused for the statement: {body}"
    );
    assert!(a.gh().log.is_empty());
}

#[tokio::test]
async fn a_pr_that_changed_since_the_signature_is_refused() {
    for change in [
        (|gh: &mut Gh| gh.head = OTHER) as fn(&mut Gh),
        |gh| gh.base = "release",
        |gh| gh.state = "closed",
    ] {
        let mut a = Approval::new().await;
        let signature = a.signed().await;
        change(&mut a.gh());
        let (status, body) = a.send(signature).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert!(a.gh().log.is_empty(), "{:?}", a.gh().log);
    }
}

#[tokio::test]
async fn another_key_cant_sign() {
    let a = Approval::new().await;
    let (_, started) = a.start().await;
    let signature = sign_approval(&mut FakeKey::new(2), &started);
    let (status, body) = a.send(signature).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(a.gh().log.is_empty());
}

#[tokio::test]
async fn nothing_is_approved_when_the_signature_cant_be_posted() {
    let mut a = Approval::new().await;
    a.gh().comment_fails = true;
    let signature = a.signed().await;
    let (status, body) = a.send(signature).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert!(a.gh().log.is_empty());
}

#[tokio::test]
async fn a_pr_with_nothing_left_to_wait_for_merges_at_once() {
    let mut a = Approval::new().await;
    a.gh().auto_merge_refusal = Some("Pull request Pull request is in clean status");
    let signature = a.signed().await;
    let (status, body) = a.send(signature).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["merge"]["state"], "merged");
    assert_eq!(a.gh().log, ["comment", "approve", "merge"]);
    let seen = a.fake.seen();
    let merge = seen
        .iter()
        .find(|s| s.body.to_string().contains("mergePullRequest"))
        .unwrap();
    assert_eq!(merge.body["variables"]["head"], HEAD);
    assert_eq!(merge.body["variables"]["method"], "SQUASH");
}

const CLEAN: Option<&str> = Some("Pull request Pull request is in clean status");

#[tokio::test]
async fn a_refused_auto_merge_is_reported_and_not_forced() {
    let mut a = Approval::new().await;
    a.gh().auto_merge_refusal = Some("Pull request is in unstable status");
    let why = a.refused_merge().await;
    assert!(why.contains("unstable"), "{why}");
}

/// GitHub pins the head only when auto-merge is turned on.
#[tokio::test]
async fn auto_merge_stays_off_when_a_later_push_would_keep_the_approval() {
    let mut a = Approval::new().await;
    a.gh().dismisses_stale = false;
    let why = a.refused_merge().await;
    assert!(why.contains("later push"), "{why}");
}

/// Its CI may not have registered yet, which GitHub also calls clean.
#[tokio::test]
async fn a_pr_that_just_left_draft_isnt_merged_at_once() {
    let mut a = Approval::new().await;
    a.gh().draft = true;
    a.gh().auto_merge_refusal = CLEAN;
    let why = a.refused_merge().await;
    assert!(why.contains("just left draft"), "{why}");
}

#[tokio::test]
async fn a_base_with_no_required_checks_isnt_merged_into_at_once() {
    let mut a = Approval::new().await;
    a.gh().requires_checks = false;
    a.gh().auto_merge_refusal = CLEAN;
    let why = a.refused_merge().await;
    assert!(why.contains("no required status checks"), "{why}");
}

#[tokio::test]
async fn a_pr_retargeted_during_the_approval_isnt_merged() {
    let mut a = Approval::new().await;
    a.gh().base_after_approval = Some("release");
    a.gh().auto_merge_refusal = CLEAN;
    let why = a.refused_merge().await;
    assert!(why.contains("changed while"), "{why}");
}

#[tokio::test]
async fn an_approval_github_records_on_another_commit_isnt_merged() {
    let mut a = Approval::new().await;
    a.gh().approval_lands_on = Some(OTHER);
    let signature = a.signed().await;
    let (status, body) = a.send(signature).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(a.gh().log, ["comment", "approve"]);
}

#[tokio::test]
async fn a_page_on_another_port_cant_ask_the_key_to_sign() {
    let a = Approval::new().await;
    let pr = json!({ "owner": "acme", "repo": "widget", "number": 5 });
    let (status, body) = a
        .api
        .call_from(
            "http://localhost:3000",
            "POST",
            "/api/signed-approvals/challenge",
            Some(pr),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.to_string().contains("localhost:3000"), "{body}");
}

#[tokio::test]
async fn the_bots_own_pr_is_sent_to_its_factory_request() {
    let mut a = Approval::new().await;
    a.gh().author = "yarvis[bot]";
    let signature = a.signed().await;
    let (status, body) = a.send(signature).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.to_string().contains("factory request"), "{body}");
    assert!(a.gh().log.is_empty());
}

const PR: (&str, &str, i32) = ("acme", "widget", 5);

#[tokio::test]
async fn a_factory_pr_the_factory_holds_back_isnt_offered_for_signing() {
    for (status, shipped, why) in [
        ("build", HEAD, "still building or reviewing"),
        ("pr_review", HEAD, "still building or reviewing"),
        ("pr_open", OTHER, "changed after its review"),
    ] {
        let a = Approval::new().await;
        add_factory_pr(&a.api, PR, status, shipped).await;
        let (code, body) = a.start().await;
        assert_eq!(code, StatusCode::CONFLICT, "{status}: {body}");
        assert!(body.to_string().contains(why), "{status}: {body}");
        assert!(a.gh().log.is_empty(), "{status}");
    }
}

/// The builder has opened and linked the PR but not reported done yet.
#[tokio::test]
async fn a_factory_pr_in_its_first_build_isnt_offered_for_signing() {
    let a = Approval::new().await;
    add_factory_pr(&a.api, PR, "build", HEAD).await;
    return_to_first_build(&a.api).await;
    let (code, body) = a.start().await;
    assert_eq!(code, StatusCode::CONFLICT, "{body}");
    assert!(body.to_string().contains("still building"), "{body}");
}

#[tokio::test]
async fn a_factory_pr_held_back_after_signing_is_refused_before_anything_is_posted() {
    for (change, why) in [
        (
            "UPDATE factory_tickets SET status = 'pr_review'",
            "still building or reviewing",
        ),
        (
            "UPDATE factory_tickets SET shipped_head_sha = 'another'",
            "changed after its review",
        ),
    ] {
        let mut a = Approval::new().await;
        a.gh().draft = true;
        add_factory_pr(&a.api, PR, "pr_open", HEAD).await;
        let signature = a.signed().await;
        sqlx::query(change).execute(a.api.db()).await.unwrap();
        let (status, body) = a.send(signature).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert!(body.to_string().contains(why), "{body}");
        assert!(a.gh().log.is_empty(), "{:?}", a.gh().log);
    }
}

#[tokio::test]
async fn a_factory_pr_is_approved_at_the_commit_its_review_read() {
    let mut a = Approval::new().await;
    add_factory_pr(&a.api, PR, "pr_open", HEAD).await;
    let signature = a.signed().await;
    let (status, body) = a.send(signature).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["merge"]["state"], "armed");
    assert_eq!(a.gh().log, ["comment", "approve", "arm"]);
}

// Multi-threaded so the fake GitHub can wait for the database as it answers.
#[tokio::test(flavor = "multi_thread")]
async fn a_factory_run_that_moves_on_or_cant_be_read_during_the_approval_isnt_merged() {
    // The bot's review comes before auto-merge is tried, and the refused
    // auto-merge before the merge. Only the second case has that refusal, so
    // the first can't be caught by the check before the merge instead.
    let moves_on = "UPDATE factory_tickets SET status = 'pr_review'";
    let breaks = "ALTER TABLE factory_tickets RENAME TO unreadable";
    for (at, auto_merge_refusal, change, expected) in [
        ("/reviews", None, moves_on, "still building"),
        ("/reviews", None, breaks, "couldn't check"),
        (
            "enablePullRequestAutoMerge",
            CLEAN,
            moves_on,
            "still building",
        ),
        (
            "enablePullRequestAutoMerge",
            CLEAN,
            breaks,
            "couldn't check",
        ),
    ] {
        let mut a = Approval::new().await;
        a.gh().auto_merge_refusal = auto_merge_refusal;
        add_factory_pr(&a.api, PR, "pr_open", HEAD).await;
        let (gh, db) = (a.gh.clone(), a.api.db().clone());
        a.fake.answer(move |seen| {
            if seen.path.ends_with(at) || seen.body.to_string().contains(at) {
                run_blocking(&db, change);
            }
            answer(&mut gh.lock().unwrap(), seen)
        });
        let why = a.refused_merge().await;
        assert!(why.contains(expected), "{at}: {why}");
    }
}

#[tokio::test]
async fn approving_needs_the_approve_scope_and_this_servers_page() {
    use yarvis_server::auth::Scope;
    let a = Approval::new().await;
    let pr = json!({ "owner": "acme", "repo": "widget", "number": 5 });
    let chat = a.api.token_with(&[Scope::Read, Scope::Chat]).await;
    let (status, _) = a
        .api
        .call_as(
            Some(&chat),
            "POST",
            "/api/signed-approvals/challenge",
            Some(pr.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = a
        .api
        .call("POST", "/api/signed-approvals/challenge", Some(pr))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "no Origin");
}
