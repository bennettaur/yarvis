use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::http::StatusCode;
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use uuid::Uuid;
use yarvis_server::features::agent_runs::service::RunDeps;
use yarvis_server::features::pr::models::{RereviewRunConfig, VerificationModel};
use yarvis_server::features::pr::review_marks::{
    ReviewMarkInput, ReviewMarkSource, record_review_mark,
};
use yarvis_server::features::pr::types::{PrRef, ReviewThread};
use yarvis_server::features::review_prep::seen::note_since_review_tab_opened;
use yarvis_server::features::review_prep::updates::{
    PrUpdateDeps, PrUpdateResult, ProviderHead, ProviderHeads, REFRESH_WAIT, run_pr_update_watch,
};
use yarvis_server::features::review_workspaces::rereview::run::RereviewDeps;
use yarvis_server::features::review_workspaces::rereview::{
    ProviderIdentity, REREVIEW_RUN_KIND, RereviewDetail,
};
use yarvis_server::features::review_workspaces::service::{
    ReviewDeps, create_review_workspace, get_review_pr,
};

use super::{PrepEnv, github};
use crate::common::pty::{open_review_terminal, use_plain_shell};
use crate::review_workspaces_core::kickoff::fake_claude;

fn thread(id: &str, path: &str, resolved: bool, author: &str) -> ReviewThread {
    serde_json::from_value(json!({
        "id": id,
        "path": path,
        "line": 1,
        "side": "RIGHT",
        "isResolved": resolved,
        "isOutdated": false,
        "canReply": true,
        "canResolve": true,
        "canUnresolve": false,
        "comments": [{ "id": "c", "author": author, "body": "Why 2?", "createdAt": "2026-01-01T00:00:00Z" }],
    }))
    .unwrap()
}

/// What the fake "What's changed" agent answers: it leaves the open thread
/// out, so the server adds it and overrules the verdict.
fn answer() -> Value {
    json!({
        "summary": "The author changed a.ts.",
        "verdict": "ready_to_approve",
        "verdictReason": "Looks done.",
        "comments": [],
        "newChanges": [],
    })
}

struct FakeRereview {
    _dir: tempfile::TempDir,
    program: Mutex<String>,
    broken_program: String,
    threads: Mutex<Vec<ReviewThread>>,
    max_budget_usd: Mutex<Option<f64>>,
    reader_budget_bytes: AtomicUsize,
}

impl FakeRereview {
    fn new() -> Self {
        let dir = tempfile::Builder::new()
            .prefix("yarvis-pr-updates-fake-")
            .tempdir()
            .unwrap();
        let result = json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "result": "done",
            "total_cost_usd": 0.01,
            "duration_ms": 1000,
            "session_id": "session-1",
            "structured_output": answer(),
        });
        let file = dir.path().join("result.jsonl");
        std::fs::write(&file, format!("{result}\n")).unwrap();
        let program = fake_claude(
            dir.path(),
            "claude",
            &format!("cat > /dev/null\ncat \"{}\"", file.display()),
        );
        let broken_program = fake_claude(dir.path(), "broken", "exit 1");
        Self {
            _dir: dir,
            program: Mutex::new(program),
            broken_program,
            threads: Mutex::default(),
            max_budget_usd: Mutex::default(),
            reader_budget_bytes: AtomicUsize::new(
                yarvis_server::features::review_workspaces::patch_files::READER_BUDGET_BYTES,
            ),
        }
    }
}

#[async_trait]
impl RereviewDeps for FakeRereview {
    async fn load_detail(&self, _pr_ref: &PrRef) -> Result<RereviewDetail, String> {
        Ok(RereviewDetail {
            title: "Feature work".into(),
            body: "Changes a.".into(),
            author: "octocat".into(),
            review_threads: self.threads.lock().unwrap().clone(),
            ..RereviewDetail::default()
        })
    }

    async fn viewer(&self, _pr_ref: &PrRef) -> Result<ProviderIdentity, String> {
        Ok(ProviderIdentity::login("me"))
    }

    async fn settings(&self) -> Result<RereviewRunConfig, String> {
        Ok(RereviewRunConfig {
            model: VerificationModel::Haiku,
            max_budget_usd: *self.max_budget_usd.lock().unwrap(),
            auto_start: false,
        })
    }

    fn run_deps(&self) -> RunDeps {
        RunDeps {
            program: Some(self.program.lock().unwrap().clone()),
            instance: Some("test".into()),
            ..RunDeps::default()
        }
    }

    fn reader_budget_bytes(&self) -> usize {
        self.reader_budget_bytes.load(Ordering::SeqCst)
    }
}

#[derive(Default)]
struct FakeHeads(Mutex<HashMap<String, ProviderHead>>);

#[async_trait]
impl ProviderHeads for FakeHeads {
    async fn provider_heads(
        &self,
        _refs: &[PrRef],
    ) -> Result<HashMap<String, ProviderHead>, String> {
        Ok(self.0.lock().unwrap().clone())
    }
}

struct UpdatesEnv {
    env: PrepEnv,
    rereview: Arc<FakeRereview>,
    heads: Arc<FakeHeads>,
    deps: PrUpdateDeps,
    clock: Mutex<DateTime<Utc>>,
}

impl UpdatesEnv {
    async fn new() -> Self {
        let env = PrepEnv::new().await;
        let rereview = Arc::new(FakeRereview::new());
        let heads = Arc::new(FakeHeads::default());
        let review: Arc<dyn ReviewDeps> = env.review.clone();
        let deps = PrUpdateDeps {
            review,
            rereview: rereview.clone(),
            heads: heads.clone(),
            settle: std::time::Duration::from_secs(10 * 60),
            refresh_wait: REFRESH_WAIT,
        };
        Self {
            env,
            rereview,
            heads,
            deps,
            clock: Mutex::new("2026-11-23T10:00:00Z".parse().unwrap()),
        }
    }

    fn later(&self, minutes: i64) {
        *self.clock.lock().unwrap() += Duration::minutes(minutes);
    }

    fn head(&self, sha: &str, open: bool) {
        self.heads.0.lock().unwrap().insert(
            "gh:o/r/1".into(),
            ProviderHead {
                open,
                head_sha: Some(sha.into()),
            },
        );
    }

    async fn watch(&self) -> PrUpdateResult {
        let now = *self.clock.lock().unwrap();
        run_pr_update_watch(&self.env.api.state, &self.deps, now)
            .await
            .unwrap()
    }

    async fn settled(&self) {
        self.env.settled().await;
    }

    /// A workspace holding PR 1, checked out, with a review recorded at its head.
    async fn reviewed_workspace(&self) -> (Uuid, Uuid, String) {
        let state = &self.env.api.state;
        let ws =
            create_review_workspace(state, "r#1", &[github(1)], Some("user"), &self.deps.review)
                .await
                .unwrap();
        let (ws_id, pr_id) = (ws.workspace.id, ws.prs[0].id);
        let db = self.env.db();
        self.env
            .until("the checkout", || async {
                let pr = get_review_pr(db, ws_id, pr_id).await.unwrap();
                pr.status == "ready" && pr.worktree_status == "ready"
            })
            .await;
        let pr = get_review_pr(db, ws_id, pr_id).await.unwrap();
        let head = pr.head_sha.unwrap();
        record_review_mark(
            db,
            &ReviewMarkInput {
                pr_ref: github(1),
                head_sha: head.clone(),
                base_sha: None,
                merge_base_sha: None,
                source: ReviewMarkSource::Review,
            },
        )
        .await
        .unwrap();
        (ws_id, pr_id, head)
    }

    async fn items(&self) -> Vec<Value> {
        self.env.attention().await
    }

    async fn runs(&self) -> Vec<(String, String)> {
        sqlx::query_as("SELECT kind, status FROM agent_runs ORDER BY started_at")
            .fetch_all(self.env.db())
            .await
            .unwrap()
    }

    async fn watches(&self) -> Vec<(Option<String>, Option<DateTime<Utc>>)> {
        sqlx::query_as("SELECT alerted_head_sha, alerted_at FROM pr_update_watches")
            .fetch_all(self.env.db())
            .await
            .unwrap()
    }

    /// Pushes to the reviewed PR and runs the watch until its alert is raised.
    async fn push_and_alert(&self) {
        let pushed = self
            .env
            .remote
            .push_to_pr("src/a.ts", "export const a = 3;\n");
        self.head(&pushed, true);
        self.watch().await;
        self.later(11);
        self.watch().await;
        self.settled().await;
    }

    /// Pushes another commit and runs the watch until its alert is raised.
    async fn push_again(&self, path: &str) {
        let pushed = self
            .env
            .remote
            .push_to_pr(path, &format!("export const x = \"{path}\";\n"));
        self.head(&pushed, true);
        self.watch().await;
        self.later(11);
        assert_eq!(self.watch().await.started, ["gh:o/r/1"]);
        self.settled().await;
    }

    async fn latest_body(&self) -> String {
        let (body,): (Option<String>,) =
            sqlx::query_as("SELECT body FROM attention_items ORDER BY updated_at DESC LIMIT 1")
                .fetch_one(self.env.db())
                .await
                .unwrap();
        body.unwrap_or_default()
    }
}

fn result(started: &[&str], settling: usize) -> PrUpdateResult {
    PrUpdateResult {
        started: started.iter().map(|s| s.to_string()).collect(),
        settling,
    }
}

#[tokio::test]
async fn waits_for_pushes_to_settle_then_fetches_them_and_raises_one_item_on_the_since_last_review_tab()
 {
    let t = UpdatesEnv::new().await;
    let (ws, pr, _) = t.reviewed_workspace().await;
    let first = t.env.remote.push_to_pr("src/a.ts", "export const a = 3;\n");
    t.head(&first, true);
    assert_eq!(t.watch().await, result(&[], 1));

    // A second push inside the settle time starts the wait over.
    t.later(5);
    let second = t.env.remote.push_to_pr("src/b.ts", "export const b = 1;\n");
    t.head(&second, true);
    assert_eq!(t.watch().await, result(&[], 1));
    t.later(9);
    assert_eq!(t.watch().await, result(&[], 1));

    *t.rereview.threads.lock().unwrap() = vec![
        thread("1", "src/a.ts", false, "me"),
        thread("2", "README.md", true, "me"),
        thread("3", "README.md", false, "someone-else"),
    ];
    t.later(2);
    assert_eq!(t.watch().await, result(&["gh:o/r/1"], 0));
    t.settled().await;

    let row = get_review_pr(t.env.db(), ws, pr).await.unwrap();
    assert_eq!(row.head_sha.as_deref(), Some(second.as_str()));
    let raised = t.items().await;
    assert_eq!(raised.len(), 1);
    assert_eq!(raised[0]["kind"], "action");
    assert_eq!(raised[0]["category"], "review");
    assert_eq!(raised[0]["title"], "PR updated since your review");
    assert_eq!(
        raised[0]["nav_target"],
        json!({
            "type": "review-workspace",
            "workspaceId": ws.to_string(),
            "prId": pr.to_string(),
            "tab": "since-review",
        })
    );
    assert_eq!(
        raised[0]["body"],
        [
            "r#1: Feature work",
            "2 new commits and 2 files changed since your review.",
            // The fake agent says ready but gives the open thread no verdict, so the server overrules it.
            "What's changed: needs another look.",
            "Your comments: 0 of 1 addressed or resolved, 1 still open.",
            "Other changes: 2 changes to read.",
        ]
        .join("\n")
    );
    assert_eq!(
        t.runs().await,
        [(REREVIEW_RUN_KIND.to_string(), "succeeded".to_string())]
    );

    // The same head isn't raised again.
    t.later(30);
    assert_eq!(t.watch().await, result(&[], 0));
    assert_eq!(t.items().await.len(), 1);
}

#[tokio::test]
async fn leaves_the_checkout_alone_while_the_user_has_a_terminal_open_in_it() {
    let mut t = UpdatesEnv::new().await;
    use_plain_shell(&mut t.env.api.state);
    let (ws, pr, reviewed) = t.reviewed_workspace().await;
    let args = json!({ "workspaceId": ws, "prId": pr });
    assert_eq!(
        open_review_terminal(&t.env.api.state, &t.env.api.token, args).await,
        StatusCode::NO_CONTENT
    );

    // Left from an earlier refresh, so the item mustn't blame it.
    sqlx::query("UPDATE review_workspace_prs SET error = 'provider is down' WHERE id = $1")
        .bind(pr)
        .execute(t.env.db())
        .await
        .unwrap();

    t.push_and_alert().await;
    let row = get_review_pr(t.env.db(), ws, pr).await.unwrap();
    assert_eq!(row.head_sha, Some(reviewed));
    let body = t.latest_body().await;
    assert!(body.contains("A terminal is open in this PR's checkout"));
    assert!(!body.contains("provider is down"));
    t.env.api.state.pty.kill_all();
}

#[tokio::test]
async fn leaves_alone_a_closed_pr() {
    let t = UpdatesEnv::new().await;
    t.reviewed_workspace().await;
    let pushed = t.env.remote.push_to_pr("src/a.ts", "export const a = 3;\n");
    t.head(&pushed, false);
    assert_eq!(t.watch().await, result(&[], 0));
    assert_eq!(t.env.count("pr_update_watches").await, 0);
}

#[tokio::test]
async fn leaves_alone_a_pr_the_user_hasnt_reviewed() {
    let t = UpdatesEnv::new().await;
    t.reviewed_workspace().await;
    sqlx::query("DELETE FROM pr_review_marks")
        .execute(t.env.db())
        .await
        .unwrap();
    let pushed = t.env.remote.push_to_pr("src/a.ts", "export const a = 3;\n");
    t.head(&pushed, true);
    assert_eq!(t.watch().await, result(&[], 0));
    t.later(11);
    assert_eq!(t.watch().await, result(&[], 0));
}

#[tokio::test]
async fn leaves_alone_a_pr_at_the_commit_the_user_reviewed() {
    let t = UpdatesEnv::new().await;
    let (_, _, head) = t.reviewed_workspace().await;
    t.head(&head, true);
    assert_eq!(t.watch().await, result(&[], 0));
    t.later(11);
    assert_eq!(t.watch().await, result(&[], 0));
}

#[tokio::test]
async fn alerts_once_when_two_instances_run_at_the_same_time() {
    let t = UpdatesEnv::new().await;
    t.reviewed_workspace().await;
    let pushed = t.env.remote.push_to_pr("src/a.ts", "export const a = 3;\n");
    t.head(&pushed, true);
    t.watch().await;
    t.later(11);
    let (a, b) = tokio::join!(t.watch(), t.watch());
    let started: Vec<String> = a.started.into_iter().chain(b.started).collect();
    assert_eq!(started, ["gh:o/r/1"]);
    t.settled().await;
    assert_eq!(t.items().await.len(), 1);
    let watches = t.watches().await;
    assert_eq!(watches[0].0.as_deref(), Some(pushed.as_str()));
    assert!(watches[0].1.is_some());
}

#[tokio::test]
async fn alerts_again_on_a_later_push_updating_the_unread_item() {
    let t = UpdatesEnv::new().await;
    t.reviewed_workspace().await;
    t.push_and_alert().await;

    let second = t.env.remote.push_to_pr("src/b.ts", "export const b = 1;\n");
    t.head(&second, true);
    t.watch().await;
    t.later(11);
    assert_eq!(t.watch().await.started, ["gh:o/r/1"]);
    t.settled().await;
    let raised = t.items().await;
    assert_eq!(raised.len(), 1);
    assert!(
        raised[0]["body"]
            .as_str()
            .unwrap()
            .contains("2 new commits and 2 files changed since your review.")
    );
}

#[tokio::test]
async fn takes_over_a_claim_whose_alert_was_never_raised() {
    let t = UpdatesEnv::new().await;
    t.reviewed_workspace().await;
    let pushed = t.env.remote.push_to_pr("src/a.ts", "export const a = 3;\n");
    t.head(&pushed, true);
    t.watch().await;
    // Another instance claimed it an hour in, then stopped before raising anything.
    let claimed_at = *t.clock.lock().unwrap() + Duration::minutes(60);
    sqlx::query("UPDATE pr_update_watches SET alerted_head_sha = $1, alerting_at = $2")
        .bind(&pushed)
        .bind(claimed_at)
        .execute(t.env.db())
        .await
        .unwrap();
    t.later(90);
    assert!(t.watch().await.started.is_empty());
    t.later(120);
    assert_eq!(t.watch().await.started, ["gh:o/r/1"]);
    t.settled().await;
    assert_eq!(t.items().await.len(), 1);
}

#[tokio::test]
async fn asks_for_a_go_ahead_instead_of_running_whats_changed_over_its_budget() {
    let t = UpdatesEnv::new().await;
    t.reviewed_workspace().await;
    *t.rereview.max_budget_usd.lock().unwrap() = Some(0.01);
    *t.rereview.threads.lock().unwrap() = vec![thread("1", "src/a.ts", false, "me")];
    t.push_and_alert().await;

    let items = t.items().await;
    let body = items[0]["body"].as_str().unwrap();
    // Without an answer, the item falls back to the thread count.
    assert!(
        body.contains("Your threads: 1 of 1 touched by the new commits, 1 still open."),
        "{body}"
    );
    let over = regex::Regex::new(
        r"What's changed didn't run: it needs your go-ahead, since it would cost about \$[\d.]+, over its \$0\.01 budget\.",
    )
    .unwrap();
    assert!(over.is_match(body), "{body}");
    assert!(t.runs().await.is_empty());
}

#[tokio::test]
async fn reuses_a_whats_changed_run_that_already_covers_the_new_commits() {
    let t = UpdatesEnv::new().await;
    t.reviewed_workspace().await;
    *t.rereview.threads.lock().unwrap() = vec![thread("1", "src/a.ts", false, "me")];
    t.push_and_alert().await;
    // The claim is given back, as after a failed alert, so the same head is alerted again.
    sqlx::query("UPDATE pr_update_watches SET alerted_head_sha = NULL")
        .execute(t.env.db())
        .await
        .unwrap();
    t.later(5);
    assert_eq!(t.watch().await.started, ["gh:o/r/1"]);
    t.settled().await;

    assert_eq!(t.runs().await.len(), 1);
    let items = t.items().await;
    assert!(
        items[0]["body"]
            .as_str()
            .unwrap()
            .contains("What's changed: needs another look.")
    );
}

#[tokio::test]
async fn says_so_when_too_much_changed_for_whats_changed_to_read() {
    let t = UpdatesEnv::new().await;
    t.reviewed_workspace().await;
    t.rereview.reader_budget_bytes.store(1, Ordering::SeqCst);
    t.push_and_alert().await;

    let items = t.items().await;
    assert!(items[0]["body"].as_str().unwrap().contains(
        "What's changed didn't run: there's too much to read at once. Read the changes in the Since last review tab."
    ));
    assert!(t.runs().await.is_empty());
}

#[tokio::test]
async fn still_raises_the_item_with_the_thread_count_when_whats_changed_fails() {
    let t = UpdatesEnv::new().await;
    t.reviewed_workspace().await;
    *t.rereview.threads.lock().unwrap() = vec![thread("1", "src/a.ts", false, "me")];
    let broken = t.rereview.broken_program.clone();
    *t.rereview.program.lock().unwrap() = broken;
    t.push_and_alert().await;

    let items = t.items().await;
    let body = items[0]["body"].as_str().unwrap();
    assert!(
        body.contains("Your threads: 1 of 1 touched by the new commits, 1 still open."),
        "{body}"
    );
    assert!(
        body.contains("What's changed failed. See Settings → Diagnostics."),
        "{body}"
    );
}

#[tokio::test]
async fn starts_no_second_run_of_its_own_until_the_user_has_looked() {
    let t = UpdatesEnv::new().await;
    t.reviewed_workspace().await;
    t.push_and_alert().await;
    assert_eq!(t.runs().await.len(), 1);

    t.push_again("src/b.ts").await;
    t.push_again("src/c.ts").await;
    assert_eq!(t.runs().await.len(), 1);
    let body = t.latest_body().await;
    assert!(
        body.contains("2 more commits since the last What's changed. Open it to re-run."),
        "{body}"
    );

    // Opening the Since last review tab lets the next push run it again.
    note_since_review_tab_opened(t.env.db(), "gh:o/r/1")
        .await
        .unwrap();
    t.push_again("src/d.ts").await;
    assert_eq!(t.runs().await.len(), 2);
    let body = t.latest_body().await;
    assert!(
        body.contains("What's changed: needs another look."),
        "{body}"
    );
}

#[tokio::test]
async fn counts_reading_the_item_as_having_looked() {
    let t = UpdatesEnv::new().await;
    t.reviewed_workspace().await;
    t.push_and_alert().await;
    sqlx::query("UPDATE attention_items SET status = 'read', read_at = now()")
        .execute(t.env.db())
        .await
        .unwrap();

    t.push_again("src/b.ts").await;
    assert_eq!(t.runs().await.len(), 2);
}
