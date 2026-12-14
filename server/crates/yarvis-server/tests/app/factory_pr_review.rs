//! Tests for the PR reviewer, its fix rounds, and shipping: the read-only
//! Claude Code run that reviews a built PR against the criteria, then the
//! ship stream the run follows. A fake `claude`, set as the agent command,
//! records its argv, prompt and diff and prints the answers each test queues,
//! one per run. A fake git answers the diff the reviewer reads.

use std::path::PathBuf;
use std::sync::Arc;

use axum::http::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;
use yarvis_git::FakeGitRunner;
use yarvis_git::runner::{exit, stdout};
use yarvis_server::features::factory::engine::tick;
use yarvis_server::features::factory::report::{CompleteInput, ReportError, complete_step};
use yarvis_server::features::factory::steps::{StepOutcome, bound_step};
use yarvis_server::features::factory::store::FactoryRun;
use yarvis_server::features::workspaces::State;

use crate::agent_runs::{fake_claude, lines, result_line};
use crate::common::features::Api;
use crate::common::until;
use crate::factory::{add_repo, issue_json, no_background_ticks, queue, run, tick_to_build};
use crate::github::{Fake, json_reply, setup};

/// What a reviewer run answers.
enum Reply {
    Answer(Value),
    /// Exits 1 with nothing printed, as a crash does.
    Crash,
}

fn pass() -> Reply {
    Reply::Answer(answer("pass", json!([]), false))
}

fn fix() -> Reply {
    Reply::Answer(answer(
        "fix",
        json!([{ "criterion": 1, "kind": "unmet", "location": "src/a.rs:3", "detail": "The page doesn't list devices." }]),
        false,
    ))
}

fn answer(verdict: &str, findings: Value, needs_human: bool) -> Value {
    json!({
        "verdict": verdict,
        "needsHuman": needs_human,
        "needsHumanReason": needs_human.then_some("It edits the CI workflow."),
        "findings": findings,
        "criteria": [{ "n": 1, "met": verdict == "pass", "evidence": "src/a.rs" }],
    })
}

/// A run whose build reported its PR, on a line with `fix_rounds`, the fake
/// claude its reviewer uses and the folder the fake writes to.
struct Review {
    api: Api,
    github: Fake,
    run_id: Uuid,
    workspace: Uuid,
    dir: tempfile::TempDir,
    _root: tempfile::TempDir,
}

impl Review {
    async fn start(fix_rounds: u32, replies: Vec<Reply>) -> Self {
        let (mut api, github) = setup(Some("ghp_test")).await;
        no_background_ticks(&mut api);
        let root = tempfile::tempdir().unwrap();
        api.state.workspaces = State::with_root(root.path())
            .with_git(Arc::new(FakeGitRunner::new(|args| {
                match args.first().map(String::as_str) {
                    Some("rev-parse") => stdout("abc123\n"),
                    Some("merge-base") => stdout("base000\n"),
                    Some("diff") => stdout("diff --git a/src/a.rs b/src/a.rs\n+devices\n"),
                    Some("status") => stdout(""),
                    _ => exit(1, "offline"),
                }
            })))
            .with_starter(|_| Box::pin(async { Err("no sessions in tests".to_string()) }));
        let repo = add_repo(&api).await;
        let (status, body) = api
            .core(
                "set_factory_lines",
                json!({ "lines": [{
                    "id": "main",
                    "name": "Main",
                    "priority": "normal",
                    "repos": [repo],
                    "harness": "claude",
                    "merge": "ask",
                    "inFlight": { "limit": 1, "mode": "hold" },
                    "criteriaReview": "skip",
                    "fixRounds": fix_rounds,
                }] }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let queued = queue(&api, repo, 7).await;
        let workspace = tick_to_build(&api, queued.id).await;
        let review = Self {
            api,
            github,
            run_id: queued.id,
            workspace,
            dir: tempfile::tempdir().unwrap(),
            _root: root,
        };
        review.hold_workspace_active().await;
        let worktree: String =
            sqlx::query_scalar("SELECT worktree_path FROM workspace_repos WHERE workspace_id = $1")
                .bind(workspace)
                .fetch_one(review.db())
                .await
                .unwrap();
        std::fs::create_dir_all(&worktree).unwrap();
        review.link_pr(41).await;
        review.install_fake();
        review.queue_replies(replies);
        review.report_done(None).await.unwrap();
        review
    }

    fn db(&self) -> &sqlx::PgPool {
        self.api.db()
    }

    async fn hold_workspace_active(&self) {
        until("provisioning to finish", || async {
            let status: String =
                sqlx::query_scalar("SELECT status::text FROM workspaces WHERE id = $1")
                    .bind(self.workspace)
                    .fetch_one(self.db())
                    .await
                    .unwrap();
            (status != "creating").then_some(())
        })
        .await;
        sqlx::query("UPDATE workspaces SET status = 'active', error = NULL WHERE id = $1")
            .bind(self.workspace)
            .execute(self.db())
            .await
            .unwrap();
    }

    async fn link_pr(&self, number: i32) {
        sqlx::query(
            "INSERT INTO workspace_repo_pr
                (workspace_repo_id, pr_number, pr_url, pr_state, head_sha)
             SELECT id, $2, 'https://github.com/acme/widget/pull/' || $2, 'open', 'abc123'
             FROM workspace_repos WHERE workspace_id = $1",
        )
        .bind(self.workspace)
        .bind(number)
        .execute(self.db())
        .await
        .unwrap();
    }

    /// Writes the fake's answers for its next runs, numbered on from those
    /// it already has.
    fn queue_replies(&self, replies: Vec<Reply>) {
        let d = std::fs::canonicalize(self.dir.path()).unwrap();
        let first = (1..)
            .find(|n| {
                !d.join(format!("answer-{n}.jsonl")).exists()
                    && !d.join(format!("crash-{n}")).exists()
            })
            .unwrap();
        for (i, reply) in replies.iter().enumerate() {
            let n = first + i;
            match reply {
                Reply::Answer(answer) => std::fs::write(
                    d.join(format!("answer-{n}.jsonl")),
                    lines(&[result_line(json!({ "structured_output": answer }))]),
                )
                .unwrap(),
                Reply::Crash => std::fs::write(d.join(format!("crash-{n}")), "").unwrap(),
            }
        }
    }

    /// Sets the fake claude, which answers from the files [`Self::queue_replies`]
    /// writes, as the agent command.
    fn install_fake(&self) {
        let d = std::fs::canonicalize(self.dir.path()).unwrap();
        let dd = d.display();
        let program = fake_claude(
            self.dir.path(),
            "claude",
            &format!(
                r#"n=$(cat "{dd}/count" 2>/dev/null || echo 0); n=$((n+1)); echo $n > "{dd}/count"
cat > "{dd}/prompt.tmp"; mv "{dd}/prompt.tmp" "{dd}/prompt-$n.txt"
printf '%s\n' "$@" > "{dd}/argv.tmp"; mv "{dd}/argv.tmp" "{dd}/argv-$n.txt"
prev=; for a in "$@"; do [ "$prev" = "--add-dir" ] && cp "$a/pr.diff" "{dd}/diff-$n.txt"; prev=$a; done
[ -e "{dd}/crash-$n" ] && exit 1
cat "{dd}/answer-$n.jsonl""#
            ),
        );
        self.api
            .state
            .settings
            .set_agent(None, Some(program))
            .unwrap();
    }

    fn read(&self, name: &str) -> String {
        let path: PathBuf = std::fs::canonicalize(self.dir.path()).unwrap().join(name);
        std::fs::read_to_string(path).unwrap()
    }

    /// Reports the live build step done, as the builder's MCP call does.
    async fn report_done(&self, pr: Option<i32>) -> Result<Value, ReportError> {
        let key = format!("ws-claude:{}", self.workspace);
        let step = bound_step(self.db(), &key)
            .await
            .unwrap()
            .expect("a live build step");
        complete_step(
            &self.api.state,
            step,
            &key,
            CompleteInput {
                outcome: StepOutcome::Done,
                summary: "Built it.".into(),
                data: pr.map(|n| json!({ "prNumber": n })),
            },
        )
        .await
    }

    async fn run(&self) -> FactoryRun {
        run(&self.api, self.run_id).await
    }

    async fn tick(&self) {
        tick(&self.api.state).await.unwrap();
    }

    /// Ticks, which starts the reviewer, then waits until `done` holds.
    async fn tick_until(&self, what: &str, done: impl Fn(&FactoryRun) -> bool) {
        self.tick().await;
        until(what, || async {
            let run = self.run().await;
            done(&run).then_some(())
        })
        .await;
    }

    async fn review_until_stage(&self, stage: &str) {
        self.tick_until(&format!("the run to reach {stage}"), |r| {
            r.stage.as_deref() == Some(stage)
        })
        .await;
    }

    async fn review_until_shipping(&self) {
        self.tick_until("the run to ship", |r| {
            r.status == "pr_open" && r.work_stream_id.is_some()
        })
        .await;
    }

    async fn open_request(&self) -> Option<Value> {
        let (status, body) = self.api.get("/api/factory/requests").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["requests"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["runId"] == json!(self.run_id))
            .cloned()
    }

    async fn request_until(&self, purpose: &str) -> Value {
        self.tick().await;
        until(&format!("a {purpose} request"), || async {
            self.open_request()
                .await
                .filter(|r| r["purpose"] == purpose)
        })
        .await
    }

    async fn answer(&self, request: &Value, body: Value) -> (StatusCode, Value) {
        self.api
            .call(
                "POST",
                &format!(
                    "/api/factory/requests/{}/answer",
                    request["id"].as_str().unwrap()
                ),
                Some(body),
            )
            .await
    }

    async fn run_json(&self) -> Value {
        let (status, body) = self.api.get("/api/factory/runs").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["runs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == json!(self.run_id))
            .unwrap()
            .clone()
    }

    async fn build_steps(&self) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT status::text FROM factory_steps WHERE run_id = $1 AND kind = 'build'
             ORDER BY created_at, id",
        )
        .bind(self.run_id)
        .fetch_all(self.db())
        .await
        .unwrap()
    }

    async fn stream_status(&self) -> String {
        let stream = self.run().await.work_stream_id.expect("a ship stream");
        sqlx::query_scalar("SELECT status::text FROM work_streams WHERE id = $1")
            .bind(stream)
            .fetch_one(self.db())
            .await
            .unwrap()
    }

    async fn has_bell(&self, title: &str) -> bool {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM attention_items WHERE title = $1 AND status = 'pending')",
        )
        .bind(title)
        .fetch_one(self.db())
        .await
        .unwrap()
    }

    async fn set_pr_state(&self, state: &str) {
        sqlx::query(
            "UPDATE workspace_repo_pr SET pr_state = $2
             WHERE pr_number = 41 AND workspace_repo_id IN
                (SELECT id FROM workspace_repos WHERE workspace_id = $1)",
        )
        .bind(self.workspace)
        .bind(state)
        .execute(self.db())
        .await
        .unwrap();
    }
}

// ---- the review ----

#[tokio::test]
async fn a_pass_hands_the_pr_to_a_ship_stream_and_rings() {
    let review = Review::start(2, vec![pass()]).await;
    assert_eq!(review.run().await.stage.as_deref(), Some("pr_review"));
    review.review_until_shipping().await;

    let argv = review.read("argv-1.txt");
    assert!(argv.contains("--restricted"), "{argv}");
    assert!(argv.contains("--add-dir"), "{argv}");
    assert!(
        review.read("diff-1.txt").contains("+devices"),
        "the reviewer gets the PR's diff"
    );
    let prompt = review.read("prompt-1.txt");
    assert!(prompt.contains("pull request #41"), "{prompt}");
    assert!(prompt.contains("pr.diff"), "{prompt}");

    let shipped = review.run().await;
    assert_eq!(shipped.stage, None);
    assert_eq!(shipped.ship_stage.as_deref(), Some("ci"));
    let stream = shipped.work_stream_id.expect("a ship stream");
    let (title, ship_pr): (String, i64) =
        sqlx::query_as("SELECT title, (ship->>'number')::bigint FROM work_streams WHERE id = $1")
            .bind(stream)
            .fetch_one(review.db())
            .await
            .unwrap();
    assert_eq!((title.as_str(), ship_pr), ("Ship acme/widget#41", 41));
    let sources: Vec<String> = sqlx::query_scalar(
        "SELECT created_by::text FROM work_stream_links WHERE stream_id = $1 ORDER BY kind",
    )
    .bind(stream)
    .fetch_all(review.db())
    .await
    .unwrap();
    assert_eq!(
        sources,
        ["factory", "factory"],
        "a PR link and a workspace link"
    );
    assert!(review.has_bell("Factory PR ready: acme/widget#41").await);

    let reviews = review.run_json().await["prReviews"].clone();
    assert_eq!(reviews[0]["verdict"], "pass");
    assert_eq!(reviews[0]["headSha"], "abc123");
    assert_eq!(reviews[0]["checkoutOffHead"], false);

    // A second tick doesn't open another stream.
    review.tick().await;
    assert_eq!(review.run().await.work_stream_id, Some(stream));
}

#[tokio::test]
async fn a_fix_goes_back_to_the_builder_then_its_next_report_is_reviewed() {
    let review = Review::start(2, vec![fix(), pass()]).await;
    review.review_until_stage("build").await;
    assert_eq!(review.build_steps().await, ["done", "running"]);
    let sent: Option<String> = sqlx::query_scalar(
        "SELECT detail FROM factory_events WHERE run_id = $1 AND kind = 'pr_sent_back'",
    )
    .bind(review.run_id)
    .fetch_optional(review.db())
    .await
    .unwrap();
    assert!(sent.is_some(), "the send-back is recorded");

    // A fix round reports on the run's own PR.
    review.link_pr(42).await;
    let refused = review.report_done(Some(42)).await;
    assert!(
        matches!(&refused, Err(ReportError::Caller(text)) if text.contains("#41")),
        "{refused:?}"
    );
    review.report_done(None).await.unwrap();
    assert_eq!(review.run().await.pr_number, Some(41));
    review.review_until_shipping().await;
    let reviews = review.run_json().await["prReviews"].clone();
    assert_eq!(reviews.as_array().unwrap().len(), 2);
    assert_eq!(reviews[1]["round"], 2);
}

#[tokio::test]
async fn a_fix_past_the_lines_rounds_asks_the_user_who_can_ship_it() {
    let review = Review::start(0, vec![fix()]).await;
    let request = review.request_until("pr_review_unresolved").await;
    assert_eq!(review.run().await.stage.as_deref(), Some("pr_review"));
    let options: Vec<&str> = request["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["label"].as_str().unwrap())
        .collect();
    assert_eq!(options, ["Fix again", "Ship it as is", "Fail the run"]);
    assert!(
        request["checkerNotes"]
            .as_str()
            .unwrap()
            .contains("The page doesn't list devices."),
        "{request}"
    );

    let (status, reply) = review
        .answer(&request, json!({ "choice": "Ship it as is" }))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["shipped"], true);
    let shipped = review.run().await;
    assert_eq!(shipped.status, "pr_open");
    assert!(shipped.work_stream_id.is_some());
}

#[tokio::test]
async fn fix_again_gives_the_reviewer_its_rounds_again() {
    let review = Review::start(1, vec![fix(), fix()]).await;
    review.review_until_stage("build").await;
    review.report_done(None).await.unwrap();
    let request = review.request_until("pr_review_unresolved").await;

    let (status, body) = review
        .answer(&request, json!({ "choice": "Fix again" }))
        .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "Fix again needs words: {body}"
    );
    let (status, reply) = review
        .answer(
            &request,
            json!({ "choice": "Fix again", "answer": "List the devices in a table." }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(review.run().await.stage.as_deref(), Some("build"));

    // The next review is round 1 again, so its fix goes to the builder.
    review.queue_replies(vec![fix()]);
    review.report_done(None).await.unwrap();
    review.review_until_stage("build").await;
    assert!(review.open_request().await.is_none());
    assert_eq!(review.build_steps().await.len(), 4);
}

#[tokio::test]
async fn a_reviewer_wanting_a_person_asks_even_on_a_pass() {
    let review = Review::start(2, vec![Reply::Answer(answer("pass", json!([]), true))]).await;
    let request = review.request_until("pr_review_unresolved").await;
    assert!(
        request["checkerNotes"]
            .as_str()
            .unwrap()
            .contains("It edits the CI workflow."),
        "{request}"
    );
    assert_eq!(request["options"][1]["recommended"], true, "{request}");
}

#[tokio::test]
async fn two_failures_ask_the_user_who_can_review_again() {
    let review = Review::start(2, vec![Reply::Crash, Reply::Crash, pass()]).await;
    let request = review.request_until("pr_review_failed").await;
    assert!(
        request["body"].as_str().unwrap().contains("the run failed"),
        "{request}"
    );
    let (status, reply) = review
        .answer(&request, json!({ "choice": "Review again" }))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    review.review_until_shipping().await;
}

// ---- shipping ----

#[tokio::test]
async fn a_merged_pr_ends_the_run() {
    let review = Review::start(2, vec![pass()]).await;
    review.review_until_shipping().await;
    review.set_pr_state("merged").await;
    review.tick().await;
    assert_eq!(review.run().await.status, "merged");
}

#[tokio::test]
async fn the_run_follows_the_streams_stage() {
    let review = Review::start(2, vec![pass()]).await;
    review.review_until_shipping().await;
    let stream = review.run().await.work_stream_id.unwrap();
    sqlx::query(
        "UPDATE work_streams SET ship = jsonb_set(ship, '{stage}', '\"reviewer\"') WHERE id = $1",
    )
    .bind(stream)
    .execute(review.db())
    .await
    .unwrap();
    review.tick().await;
    assert_eq!(review.run().await.ship_stage.as_deref(), Some("reviewer"));

    sqlx::query("UPDATE work_streams SET status = 'done' WHERE id = $1")
        .bind(stream)
        .execute(review.db())
        .await
        .unwrap();
    review.tick().await;
    assert_eq!(review.run().await.status, "merged");
}

#[tokio::test]
async fn a_closed_pr_asks_and_accepting_drops_the_stream() {
    let review = Review::start(2, vec![pass()]).await;
    review.review_until_shipping().await;
    review.set_pr_state("closed").await;
    let request = review.request_until("pr_closed").await;
    let (status, reply) = review
        .answer(&request, json!({ "choice": "Accept the close" }))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(review.run().await.status, "closed");
    assert_eq!(review.stream_status().await, "dropped");
}

#[tokio::test]
async fn queueing_a_closed_prs_ticket_again_goes_through_the_queue() {
    let review = Review::start(2, vec![pass()]).await;
    review.review_until_shipping().await;
    review.set_pr_state("closed").await;
    let request = review.request_until("pr_closed").await;

    // A refused queue leaves the request open.
    let (status, body) = review
        .answer(&request, json!({ "choice": "Queue it again" }))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(review.run().await.status, "pr_open");

    review.github.answer(|seen| match seen.path.as_str() {
        "/repos/acme/widget" => json_reply(200, &json!({ "private": true })),
        "/repos/acme/widget/issues/7" => json_reply(200, &issue_json(7, "open")),
        "/repos/acme/widget/issues/7/comments" => json_reply(200, &json!([])),
        _ => json_reply(500, &json!({ "message": "use REST" })),
    });
    let (status, reply) = review
        .answer(&request, json!({ "choice": "Queue it again" }))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let again: Uuid = reply["requeuedRunId"].as_str().unwrap().parse().unwrap();
    assert_eq!(run(&review.api, again).await.status, "queued");
    assert_eq!(review.run().await.status, "closed");
    assert_eq!(review.stream_status().await, "dropped");
}

#[tokio::test]
async fn a_stalled_stream_asks_and_keep_waiting_restarts_the_clock() {
    let review = Review::start(2, vec![pass()]).await;
    review.review_until_shipping().await;
    sqlx::query(
        "UPDATE factory_runs SET ship_stage_changed_at = now() - interval '49 hours' WHERE id = $1",
    )
    .bind(review.run_id)
    .execute(review.db())
    .await
    .unwrap();
    let request = review.request_until("ship_stalled").await;
    let (status, reply) = review
        .answer(&request, json!({ "choice": "Keep waiting" }))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["keptWaiting"], true);
    review.tick().await;
    assert!(review.open_request().await.is_none());
    assert_eq!(review.run().await.status, "pr_open");
}

#[tokio::test]
async fn a_dropped_stream_asks_and_the_user_can_take_the_pr() {
    let review = Review::start(2, vec![pass()]).await;
    review.review_until_shipping().await;
    let stream = review.run().await.work_stream_id.unwrap();
    sqlx::query("UPDATE work_streams SET status = 'dropped' WHERE id = $1")
        .bind(stream)
        .execute(review.db())
        .await
        .unwrap();
    let request = review.request_until("stream_dropped").await;
    let (status, reply) = review
        .answer(&request, json!({ "choice": "Leave the PR to me" }))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(review.run().await.status, "handed_off");
}

#[tokio::test]
async fn a_deleted_stream_counts_as_dropped() {
    let review = Review::start(2, vec![pass()]).await;
    review.review_until_shipping().await;
    let stream = review.run().await.work_stream_id.unwrap();
    sqlx::query("DELETE FROM work_streams WHERE id = $1")
        .bind(stream)
        .execute(review.db())
        .await
        .unwrap();
    review.request_until("stream_dropped").await;
    assert_eq!(review.run().await.work_stream_id, None);
}

#[tokio::test]
async fn cancelling_a_shipping_run_drops_its_stream() {
    let review = Review::start(2, vec![pass()]).await;
    review.review_until_shipping().await;
    let (status, body) = review
        .api
        .call(
            "POST",
            &format!("/api/factory/runs/{}/cancel", review.run_id),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(review.run().await.status, "cancelled");
    assert_eq!(review.stream_status().await, "dropped");
}

#[tokio::test]
async fn a_shipping_run_is_outside_the_lines_limit() {
    let review = Review::start(2, vec![pass()]).await;
    review.review_until_shipping().await;
    // The line holds one build; the shipping run doesn't take it.
    let next = queue(&review.api, review.run().await.repo_id, 8).await;
    review.tick().await;
    assert_eq!(run(&review.api, next.id).await.status, "building");
}
