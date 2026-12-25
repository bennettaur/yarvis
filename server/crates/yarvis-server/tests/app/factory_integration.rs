//! Tests for the final check and run gate C: once every ticket of a split run
//! has merged, a checker reads the merged code, and the user signs the run off
//! or has what it found fixed.

use std::sync::Arc;

use axum::http::StatusCode;
use serde_json::{Value, json};
use yarvis_server::features::factory::integration::advance;
use yarvis_server::features::factory::store::{ShipEnd, end_shipping_in};
use yarvis_server::features::workspaces::state::State;

use crate::factory::until_run;
use crate::factory_criteria_review::{Reply, fake_checker};
use crate::factory_pr_review::Forge;
use crate::factory_refine::Refine;
use crate::github::{Fake, json_reply, setup};

/// A run split into two tickets, whose builds are skipped, and the fake claude
/// its final check uses.
struct Split {
    refine: Refine,
    github: Fake,
    dir: tempfile::TempDir,
}

fn ticket(title: &str, covers: u32) -> Value {
    json!({
        "title": title,
        "scope": format!("Only {title}."),
        "covers": [covers],
        "dependsOn": [],
        "expectedPaths": [title],
    })
}

/// The check's answer about the two criteria and the planner's one check.
/// `broken` is what is wrong with the second.
fn answer(broken: Option<&str>) -> Reply {
    let evidence: Vec<Value> = (1..=3)
        .map(|n| json!({ "n": n, "ok": n != 2 || broken.is_none(), "evidence": "src/a.rs" }))
        .collect();
    let problems: Vec<Value> = broken
        .iter()
        .map(|detail| {
            json!({ "kind": "missing", "criterion": 2, "repo": "acme/widget", "detail": detail })
        })
        .collect();
    Reply::Answer(json!({ "problems": problems, "evidence": evidence }))
}

impl Split {
    async fn start(settings: Value, replies: Vec<Reply>) -> Self {
        let (with_github, github) = setup(Some("ghp_test")).await;
        github.answer(|_| json_reply(200, &json!({})));
        let mut line = json!({ "breakdown": "always", "finalCheck": "on" });
        for (key, value) in settings.as_object().unwrap() {
            line[key] = value.clone();
        }
        let refine = Refine::start_with(line, |api| {
            *api = with_github;
            let root = tempfile::tempdir().unwrap();
            api.state.workspaces = State::with_root(root.path())
                .with_git(Arc::new(Forge::new().git()))
                .with_starter(|_| Box::pin(async { Err("no sessions in tests".to_string()) }));
            root
        })
        .await;
        refine.hold_planning_active().await;
        let dir = tempfile::tempdir().unwrap();
        let program = fake_checker(dir.path(), &replies);
        let settings = &refine.api().state.settings;
        settings.set_agent(None, Some(program)).unwrap();
        sqlx::query("UPDATE repos SET default_branch = 'main'")
            .execute(refine.api().db())
            .await
            .unwrap();

        refine
            .report_ok(json!({ "verdict": "complete", "criteria": ["Saves", "Loads"] }))
            .await;
        refine
            .report_ok(json!({
                "tickets": [ticket("store", 1), ticket("page", 2)],
                "checks": ["Save, then reload"],
            }))
            .await;
        let split = Self {
            refine,
            github,
            dir,
        };
        split.merge_all().await;
        split
    }

    /// Merges every ticket that hasn't, as shipping would.
    async fn merge_all(&self) {
        let db = self.refine.api().db();
        for ticket in self.refine.run().await.current_tickets() {
            if ticket.status == "merged" {
                continue;
            }
            sqlx::query("UPDATE factory_tickets SET status = 'pr_open' WHERE id = $1")
                .bind(ticket.id)
                .execute(db)
                .await
                .unwrap();
            let mut conn = db.acquire().await.unwrap();
            end_shipping_in(&mut conn, ticket.id, ShipEnd::Merged, None)
                .await
                .unwrap()
                .expect("a shipping ticket");
        }
    }

    /// Where the run is: its stage, or its status once it ended.
    async fn place(&self) -> String {
        let run = self.refine.run().await;
        run.stage.unwrap_or(run.status)
    }

    async fn check_until(&self, place: &str) {
        advance(&self.refine.api().state, self.refine.run_id)
            .await
            .unwrap();
        let what = format!("the run to reach {place}");
        until_run(self.refine.api(), self.refine.run_id, &what, || async {
            (self.place().await == place).then_some(())
        })
        .await;
    }

    async fn choose(&self, choice: &str) {
        let gate = self.refine.only_request().await;
        assert_eq!(gate["purpose"], "gate_c");
        let (status, body) = self.refine.answer(&gate, json!({ "choice": choice })).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    /// The edits made to the run's issue on GitHub.
    fn issue_edits(&self) -> Vec<Value> {
        let seen = self.github.seen();
        let edits = seen
            .iter()
            .filter(|s| s.method == "PATCH" && s.path == "/repos/acme/widget/issues/7");
        edits.map(|s| s.body.clone()).collect()
    }
}

#[tokio::test]
async fn a_split_run_is_checked_once_merged_then_closes_its_issue() {
    let split = Split::start(json!({}), vec![answer(None)]).await;
    assert_eq!(split.place().await, "integration");
    assert_eq!(split.refine.run().await.status, "building");

    split.check_until("merged").await;
    assert!(split.refine.run().await.finished_at.is_some());
    let prompt = std::fs::read_to_string(split.dir.path().join("prompt-1.txt")).unwrap();
    for item in [
        "1. (acme/widget) Saves",
        "2. (acme/widget) Loads",
        "3. (the whole change) Save, then reload",
    ] {
        assert!(prompt.contains(item), "{prompt}");
    }

    split.refine.tick().await;
    split.refine.tick().await;
    assert_eq!(split.issue_edits(), [json!({ "state": "closed" })]);
}

#[tokio::test]
async fn problems_wait_at_gate_c_and_a_fix_is_built_then_checked_again() {
    let split = Split::start(
        json!({}),
        vec![answer(Some("Nothing loads it")), answer(None)],
    )
    .await;
    split.check_until("gate_c").await;
    let gate = split.refine.only_request().await;
    assert_eq!(
        gate["checkerNotes"],
        "acme/widget, item 2: Nothing loads it"
    );

    split.choose("Build a fix").await;
    let run = split.refine.run().await;
    assert_eq!(run.status, "building");
    let fix = run.current_tickets().last().unwrap().clone();
    assert_eq!(fix.number, Some(3));
    assert_eq!(fix.status, "build_queued");
    assert_eq!(fix.criteria, ["Loads"]);
    assert!(fix.scope.unwrap().contains("- Nothing loads it"));
    split.refine.tick().await;
    let run = split.refine.run().await;
    assert_eq!(run.current_tickets().last().unwrap().status, "build");
    assert_eq!(split.issue_edits(), [] as [Value; 0]);

    split.merge_all().await;
    assert_eq!(split.place().await, "integration");
    split.check_until("merged").await;
}

#[tokio::test]
async fn a_problem_about_no_item_keeps_the_checkers_words_out_of_the_criteria() {
    let evidence: Vec<Value> = (1..=3)
        .map(|n| json!({ "n": n, "ok": true, "evidence": "src/a.rs" }))
        .collect();
    let loose = json!({ "kind": "other", "repo": "acme/widget", "detail": "Two routes clash" });
    let found = Reply::Answer(json!({ "problems": [loose], "evidence": evidence }));
    let split = Split::start(json!({}), vec![found]).await;
    split.check_until("gate_c").await;
    split.choose("Build a fix").await;

    let run = split.refine.run().await;
    let fix = run.current_tickets().last().unwrap();
    assert_eq!(
        fix.criteria,
        ["The other problems the final check found are fixed"]
    );
    assert!(fix.scope.as_ref().unwrap().contains("- Two routes clash"));
}

#[tokio::test]
async fn an_ask_line_waits_for_the_sign_off_without_holding_the_line_up() {
    let split = Split::start(json!({ "gateC": "ask" }), vec![answer(None)]).await;
    split.check_until("gate_c").await;
    let gate = split.refine.only_request().await;
    assert_eq!(gate["options"].as_array().unwrap().len(), 1);

    // The line builds one run at a time.
    let api = split.refine.api();
    let next = crate::factory::queue(api, split.refine.run().await.repo_id, 8).await;
    split.refine.tick().await;
    assert_eq!(crate::factory::run(api, next.id).await.status, "building");

    split.choose("Sign off").await;
    assert_eq!(split.place().await, "merged");
}

#[tokio::test]
async fn a_check_that_fails_twice_asks_and_can_run_again() {
    let split = Split::start(json!({}), vec![Reply::Crash, Reply::Crash, answer(None)]).await;
    split.check_until("gate_c").await;
    let gate = split.refine.only_request().await;
    assert!(gate["body"].as_str().unwrap().contains("failed twice"));

    split.choose("Check again").await;
    split.check_until("merged").await;
}

#[tokio::test]
async fn a_line_with_the_check_off_ends_the_run_or_only_asks() {
    let off = Split::start(json!({ "finalCheck": "skip" }), vec![]).await;
    assert_eq!(off.place().await, "merged");

    let asks = json!({ "finalCheck": "skip", "gateC": "ask" });
    let asked = Split::start(asks, vec![]).await;
    asked.check_until("gate_c").await;
    asked.choose("Sign off").await;
    assert_eq!(asked.place().await, "merged");
}

#[tokio::test]
async fn cancelling_a_run_stops_its_final_check() {
    let split = Split::start(json!({}), vec![Reply::Hang]).await;
    advance(&split.refine.api().state, split.refine.run_id)
        .await
        .unwrap();
    let path = format!("/api/factory/runs/{}/cancel", split.refine.run_id);
    let (status, body) = split.refine.api().call("POST", &path, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(split.place().await, "cancelled");
    // The one attempt is closed, not left to run on.
    let open: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM factory_criteria_reviews WHERE run_id = $1 AND error IS NULL",
    )
    .bind(split.refine.run_id)
    .fetch_one(split.refine.api().db())
    .await
    .unwrap();
    assert_eq!(open, 0);
    split.refine.tick().await;
    assert_eq!(split.issue_edits(), [] as [Value; 0]);
}
