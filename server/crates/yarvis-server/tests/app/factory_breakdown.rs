//! Tests for breakdown and run gate B: the planner splits work too big for
//! one PR, the user or the line approves the tickets, and they build in an
//! order that respects what they depend on and which files they share.

use axum::http::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;
use yarvis_server::factory_lines::MAX_FACTORY_IN_FLIGHT;
use yarvis_server::features::factory::breakdown::FAILED_AT_GATE_B;
use yarvis_server::features::factory::queue::retry_ticket;
use yarvis_server::features::factory::requests::open_requests;
use yarvis_server::features::factory::store::{TicketSummary, claim_build_start, fail_ticket};

use crate::common::until;
use crate::factory_criteria_review::{Checker, flagged, pass, revise};
use crate::factory_many_tickets::fill_factory;
use crate::factory_refine::Refine;

fn too_big() -> Value {
    json!({ "verdict": "too_big", "criteria": ["Saves", "Loads", "Exports"] })
}

fn ticket(title: &str, covers: &[u32], depends_on: &[u32], paths: &[&str]) -> Value {
    json!({
        "title": title,
        "scope": format!("Only the {title} part."),
        "covers": covers,
        "dependsOn": depends_on,
        "expectedPaths": paths,
    })
}

/// Three tickets, the second building on the first.
fn split() -> Value {
    json!({
        "tickets": [
            ticket("Store", &[1], &[], &["server/store"]),
            ticket("Page", &[2], &[1], &["src/page"]),
            ticket("Export", &[3], &[], &["server/export"]),
        ],
        "checks": ["Save, reload, then export"],
    })
}

/// A run whose planner is about to split its work.
async fn breaking_down(settings: Value) -> Refine {
    let refine = Refine::start(settings).await;
    refine.hold_planning_active().await;
    refine.report_ok(too_big()).await;
    assert_eq!(refine.run().await.stage.as_deref(), Some("breakdown"));
    refine
}

async fn numbered(refine: &Refine, number: i32) -> TicketSummary {
    let run = refine.run().await;
    run.current_tickets()
        .find(|t| t.number == Some(number))
        .unwrap_or_else(|| panic!("no ticket {number}"))
        .clone()
}

/// What the builder of a ticket was started with.
async fn brief_of(refine: &Refine, number: i32) -> String {
    sqlx::query_scalar("SELECT pending_issue_prompt FROM workspaces WHERE id = $1")
        .bind(numbered(refine, number).await.workspace_id)
        .fetch_one(refine.api().db())
        .await
        .unwrap()
}

/// The status of each ticket, by number.
async fn statuses(refine: &Refine) -> Vec<String> {
    let run = refine.run().await;
    let mut tickets: Vec<_> = run.current_tickets().collect();
    tickets.sort_by_key(|t| t.number);
    tickets.iter().map(|t| t.status.clone()).collect()
}

/// A tick, with each build's workspace then held active, since offline
/// provisioning fails and a later tick would fail the ticket for it.
async fn tick(refine: &Refine) {
    refine.tick().await;
    for ticket in refine.run().await.current_tickets() {
        let Some(workspace) = ticket.workspace_id else {
            continue;
        };
        until("provisioning to finish", || async {
            (refine.workspace_status(workspace).await != "creating").then_some(())
        })
        .await;
        sqlx::query("UPDATE workspaces SET status = 'active', error = NULL WHERE id = $1")
            .bind(workspace)
            .execute(refine.api().db())
            .await
            .unwrap();
    }
}

async fn set_status(refine: &Refine, ticket: Uuid, status: &str) {
    sqlx::query("UPDATE factory_tickets SET status = $2, status_changed_at = now() WHERE id = $1")
        .bind(ticket)
        .bind(status)
        .execute(refine.api().db())
        .await
        .unwrap();
}

#[tokio::test]
async fn work_too_big_for_one_pr_is_split_and_built_in_order() {
    let refine = breaking_down(json!({})).await;
    let context = refine.context().await;
    assert_eq!(context["step"]["kind"], "breakdown");
    let criteria = context["step"]["acceptanceCriteria"].as_str().unwrap();
    assert!(criteria.contains("2. Loads"), "{criteria}");

    let (refused, why) = refine
        .report(json!({ "tickets": [ticket("Store", &[1], &[], &["server"])] }))
        .await;
    assert!(refused && why.contains("criteria 2, 3"), "{why}");
    assert_eq!(refine.run().await.stage.as_deref(), Some("breakdown"));

    refine.report_ok(split()).await;
    let run = refine.run().await;
    assert_eq!(run.gate_b_passed_by.as_deref(), Some("auto"));
    assert_eq!(statuses(&refine).await, ["build_queued"; 3]);
    let page = numbered(&refine, 2).await;
    assert_eq!(page.title.as_deref(), Some("Page"));
    assert_eq!(page.criteria, ["Loads"]);
    assert_eq!(page.depends_on, [1]);

    tick(&refine).await;
    assert_eq!(
        statuses(&refine).await,
        ["build", "build_queued", "build"],
        "the page waits for the store, and nothing holds the export"
    );
    let store = numbered(&refine, 1).await;
    let (name, brief): (String, String) =
        sqlx::query_as("SELECT name, pending_issue_prompt FROM workspaces WHERE id = $1")
            .bind(store.workspace_id)
            .fetch_one(refine.api().db())
            .await
            .unwrap();
    assert_eq!(name, "Store");
    for said in [
        "You build only ticket 1.",
        "Only the Store part.",
        "2. Page (acme/widget)",
        "Part of #7",
    ] {
        assert!(brief.contains(said), "no {said:?} in {brief}");
    }
    assert!(!brief.contains("Closes #7"), "{brief}");

    set_status(&refine, store.id, "pr_open").await;
    tick(&refine).await;
    assert_eq!(statuses(&refine).await[1], "build_queued");
    // The page holds none of the factory's places while it only waits.
    fill_factory(refine.api().db(), MAX_FACTORY_IN_FLIGHT - 1).await;
    let export = numbered(&refine, 3).await.id;
    fail_ticket(refine.api().db(), export, "it broke")
        .await
        .unwrap();
    retry_ticket(&refine.api().state, export).await.unwrap();
    sqlx::query("UPDATE factory_runs SET status = 'cancelled' WHERE id <> $1")
        .bind(refine.run_id)
        .execute(refine.api().db())
        .await
        .unwrap();
    set_status(&refine, store.id, "merged").await;
    tick(&refine).await;
    assert_eq!(statuses(&refine).await[1], "build");
    let brief = brief_of(&refine, 2).await;
    assert!(
        brief.contains("It builds on ticket 1, already merged into the base branch."),
        "{brief}"
    );
}

#[tokio::test]
async fn tickets_that_change_the_same_files_build_one_after_the_other() {
    let refine = breaking_down(json!({})).await;
    let own_criterion = |title: &str, after: &[u32], paths: &[&str]| {
        let mut ticket = ticket(title, &[], after, paths);
        ticket["criteria"] = json!([format!("{title} works")]);
        ticket
    };
    refine
        .report_ok(json!({ "tickets": [
            ticket("Store", &[1], &[], &["server/store"]),
            ticket("Schema", &[2], &[], &["server/store/schema.rs"]),
            ticket("Stores", &[3], &[], &["server/stores"]),
            own_criterion("Server", &[], &["server"]),
            own_criterion("Schema docs", &[], &["server/store/schema.rs"]),
        ] }))
        .await;
    let waits = "build_queued";
    tick(&refine).await;
    assert_eq!(
        statuses(&refine).await,
        ["build", waits, "build", waits, waits],
        "a folder overlaps what is in it, a longer name doesn't"
    );
    let first = numbered(&refine, 1).await.id;
    for under_way in ["pr_review", "pr_open"] {
        set_status(&refine, first, under_way).await;
        tick(&refine).await;
        assert_eq!(statuses(&refine).await[1], waits, "{under_way}");
    }
    set_status(&refine, first, "merged").await;
    tick(&refine).await;
    assert_eq!(
        statuses(&refine).await,
        ["merged", "build", "build", waits, waits],
        "the same path overlaps, and a folder waits for what is in it"
    );
}

#[tokio::test]
async fn a_full_factory_starts_no_more_of_a_split() {
    let refine = breaking_down(json!({})).await;
    refine.report_ok(split()).await;
    let db = refine.api().db();
    fill_factory(db, MAX_FACTORY_IN_FLIGHT - 1).await;
    sqlx::query("UPDATE factory_tickets SET status = 'build' WHERE run_id <> $1")
        .bind(refine.run_id)
        .execute(db)
        .await
        .unwrap();
    let started = claim_build_start(db)
        .await
        .unwrap()
        .expect("one place left");
    assert_eq!(started.ticket.number, Some(1));
    assert!(claim_build_start(db).await.unwrap().is_none());
}

/// Moves the live step and stage `minutes` into the past.
async fn age(refine: &Refine, minutes: i32) {
    for sql in [
        "UPDATE factory_runs SET stage_changed_at = now() - make_interval(mins => $2)
         WHERE id = $1",
        "UPDATE factory_steps SET running_since = now() - make_interval(mins => $2)
         WHERE run_id = $1 AND status = 'running'",
    ] {
        sqlx::query(sql)
            .bind(refine.run_id)
            .bind(minutes)
            .execute(refine.api().db())
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn a_long_split_carries_on_until_the_time_limit() {
    let refine = breaking_down(json!({})).await;
    age(&refine, 30).await;
    refine.tick().await;
    assert_eq!(refine.run().await.stage.as_deref(), Some("breakdown"));
    age(&refine, 24 * 60).await;
    refine.tick().await;
    let run = refine.run().await;
    assert_eq!(run.status, "failed");
    let error = run.error.unwrap();
    assert!(error.contains("wasn't split into tickets"), "{error}");
}

#[tokio::test]
async fn an_archived_planner_can_t_be_asked_to_split_the_work() {
    let refine = Refine::start(json!({ "gateA": "ask" })).await;
    refine.hold_planning_active().await;
    refine.report_ok(too_big()).await;
    let gate = refine.only_request().await;
    let set = |status: &'static str| {
        sqlx::query("UPDATE workspaces SET status = $2::workspace_status WHERE id = $1")
            .bind(refine.planning)
            .bind(status)
            .execute(refine.api().db())
    };
    set("archived").await.unwrap();
    let (status, body) = refine.answer(&gate, json!({ "choice": "Approve" })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body.to_string().contains("planning workspace is gone"),
        "{body}"
    );
    assert_eq!(refine.run().await.stage.as_deref(), Some("gate_a"));
    set("active").await.unwrap();
    let (status, _) = refine.answer(&gate, json!({ "choice": "Approve" })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(refine.run().await.stage.as_deref(), Some("breakdown"));
}

#[tokio::test]
async fn questions_while_splitting_count_toward_the_lines_limit() {
    let refine = breaking_down(json!({ "maxQuestionRounds": 1 })).await;
    let (error, text) = refine.ask("One table or two?").await;
    assert!(!error, "{text}");
    let (error, text) = refine.report(split()).await;
    assert!(error, "a question is open: {text}");
    let question = refine.only_request().await;
    let (status, _) = refine.answer(&question, json!({ "answer": "One" })).await;
    assert_eq!(status, StatusCode::OK);
    let (error, text) = refine.ask("And the colour?").await;
    assert!(
        error && text.contains("used your 1 question round"),
        "{text}"
    );
}

#[tokio::test]
async fn a_ticket_built_on_one_that_failed_fails_too_and_can_be_built_again() {
    let refine = breaking_down(json!({})).await;
    refine.report_ok(split()).await;
    tick(&refine).await;
    let db = refine.api().db();
    fail_ticket(db, numbered(&refine, 1).await.id, "it broke")
        .await
        .unwrap();
    tick(&refine).await;
    assert_eq!(statuses(&refine).await, ["failed", "failed", "build"]);
    let page = numbered(&refine, 2).await;
    let error = page.error.as_deref().unwrap();
    assert!(error.contains("ticket 1, which failed"), "{error}");

    let state = &refine.api().state;
    retry_ticket(state, numbered(&refine, 1).await.id)
        .await
        .unwrap();
    retry_ticket(state, page.id).await.unwrap();
    tick(&refine).await;
    assert_eq!(statuses(&refine).await, ["build", "build_queued", "build"]);
    let again = numbered(&refine, 2).await;
    assert_eq!(again.scope, page.scope);
    assert_eq!(again.depends_on, [1]);
}

#[tokio::test]
async fn a_failed_ticket_strands_everything_after_it_unless_the_run_is_paused() {
    let refine = breaking_down(json!({})).await;
    refine
        .report_ok(json!({ "tickets": [
            ticket("One", &[1], &[], &["a"]),
            ticket("Two", &[2], &[1], &["b"]),
            ticket("Three", &[3], &[2], &["c"]),
        ] }))
        .await;
    tick(&refine).await;
    let db = refine.api().db();
    let pause = |paused: bool| {
        sqlx::query("UPDATE factory_runs SET paused_at = CASE WHEN $2 THEN now() END WHERE id = $1")
            .bind(refine.run_id)
            .bind(paused)
            .execute(db)
    };
    fail_ticket(db, numbered(&refine, 1).await.id, "it broke")
        .await
        .unwrap();
    pause(true).await.unwrap();
    refine.tick().await;
    let queued = "build_queued";
    assert_eq!(statuses(&refine).await, ["failed", queued, queued]);
    pause(false).await.unwrap();
    refine.tick().await;
    assert_eq!(statuses(&refine).await, ["failed"; 3]);
    assert_eq!(refine.run().await.status, "failed");
}

#[tokio::test]
async fn the_user_builds_a_ticket_whose_dependency_they_dealt_with() {
    let refine = breaking_down(json!({})).await;
    refine.report_ok(split()).await;
    tick(&refine).await;
    set_status(&refine, numbered(&refine, 1).await.id, "handed_off").await;
    tick(&refine).await;
    assert_eq!(statuses(&refine).await[1], "failed");
    retry_ticket(&refine.api().state, numbered(&refine, 2).await.id)
        .await
        .unwrap();
    tick(&refine).await;
    assert_eq!(statuses(&refine).await[1], "build");
    let brief = brief_of(&refine, 2).await;
    assert!(
        brief.contains("ticket 1, whose pull request didn't merge"),
        "{brief}"
    );
    assert!(!brief.contains("already merged"), "{brief}");
}

#[tokio::test]
async fn a_builder_is_told_which_criteria_the_user_saw() {
    for (gate_b, approved) in [("auto", false), ("ask", true)] {
        let refine = Refine::start(json!({ "gateA": "ask", "gateB": gate_b })).await;
        refine.hold_planning_active().await;
        refine.report_ok(too_big()).await;
        let gate = refine.only_request().await;
        refine.answer(&gate, json!({ "choice": "Approve" })).await;
        let mut tickets = split();
        tickets["tickets"][0]["criteria"] = json!(["No login is needed"]);
        refine.report_ok(tickets).await;
        if approved {
            let gate = refine.only_request().await;
            let body = gate["body"].as_str().unwrap();
            assert!(
                body.contains("- No login is needed (added by the split)"),
                "{body}"
            );
            assert!(body.contains("- Saves\n"), "{body}");
            refine.answer(&gate, json!({ "choice": "Approve" })).await;
        }
        tick(&refine).await;
        let brief = brief_of(&refine, 1).await;
        assert_eq!(
            brief.contains("The user approved them."),
            approved,
            "{brief}"
        );
        assert_eq!(
            brief.contains("the user didn't see any the planner added"),
            !approved,
            "{brief}"
        );
    }
}

#[tokio::test]
async fn the_user_sends_the_tickets_back_then_approves_them_at_gate_b() {
    let refine = breaking_down(json!({ "gateB": "ask" })).await;
    refine.report_ok(split()).await;
    assert_eq!(refine.run().await.stage.as_deref(), Some("gate_b"));
    let gate = refine.only_request().await;
    assert_eq!(gate["purpose"], "gate_b");
    // The tickets it proposes, though none exists yet.
    assert_eq!(gate["holdsUp"], 3);
    assert_eq!(gate["bodySource"], "planner");
    assert!(gate["body"].as_str().unwrap().contains("Page"), "{gate}");

    let (status, _) = refine.answer(&gate, json!({ "choice": "Send back" })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "it needs the user's words");
    let (status, body) = refine
        .answer(
            &gate,
            json!({ "choice": "Send back", "answer": "Two are enough" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(refine.run().await.stage.as_deref(), Some("breakdown"));
    let last = refine.context().await["step"]["lastTickets"].to_string();
    assert!(last.contains("Export"), "{last}");

    refine
        .report_ok(json!({ "tickets": [
            ticket("Store", &[1, 2], &[], &["server"]),
            ticket("Export", &[3], &[], &["src"]),
        ] }))
        .await;
    let gate = refine.only_request().await;
    let (status, body) = refine.answer(&gate, json!({ "choice": "Approve" })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(refine.run().await.gate_b_passed_by.as_deref(), Some("user"));
    assert_eq!(statuses(&refine).await, ["build_queued"; 2]);
}

#[tokio::test]
async fn a_run_failed_at_gate_b_never_builds() {
    let refine = breaking_down(json!({ "gateB": "ask" })).await;
    refine.report_ok(split()).await;
    let gate = refine.only_request().await;
    let (status, _) = refine
        .answer(&gate, json!({ "choice": "Fail the run" }))
        .await;
    assert_eq!(status, StatusCode::OK);
    let run = refine.run().await;
    assert_eq!(run.status, "failed");
    assert_eq!(run.error.as_deref(), Some(FAILED_AT_GATE_B));
    assert_eq!(run.gate_b_passed_by, None);
    refine.tick().await;
    assert_eq!(refine.run().await.ticket.workspace_id, None);
}

#[tokio::test]
async fn gate_b_follows_gate_a_and_approving_the_criteria_starts_the_split() {
    let refine = Refine::start(json!({ "gateA": "ask", "breakdown": "always" })).await;
    refine.hold_planning_active().await;
    refine
        .report_ok(json!({ "verdict": "complete", "criteria": ["It works"] }))
        .await;
    let gate = refine.only_request().await;
    assert_eq!(gate["purpose"], "gate");
    let (status, body) = refine.answer(&gate, json!({ "choice": "Approve" })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(refine.run().await.stage.as_deref(), Some("breakdown"));

    // One ticket is a fine answer, and its PR closes the issue as usual.
    refine
        .report_ok(json!({ "tickets": [ticket("All of it", &[1], &[], &["src"])] }))
        .await;
    let gate = refine.only_request().await;
    assert_eq!(gate["purpose"], "gate_b");
    let (status, _) = refine.answer(&gate, json!({ "choice": "Approve" })).await;
    assert_eq!(status, StatusCode::OK);
    let run = refine.run().await;
    assert!(!run.has_many_tickets() && !run.is_split());
    assert_eq!(run.stage.as_deref(), Some("build_queued"));
    tick(&refine).await;
    let brief = brief_of(&refine, 1).await;
    assert!(brief.contains("Closes #7"), "{brief}");
}

#[tokio::test]
async fn the_checker_reviews_the_tickets_and_sends_them_back() {
    let checker = Checker::start(
        json!({}),
        vec![
            pass(3),
            revise(2, "The page needs the store first."),
            pass(2),
        ],
    )
    .await;
    let refine = &checker.refine;
    refine.report_ok(too_big()).await;
    checker.review_until_stage("breakdown").await;

    // Fewer tickets than criteria, since the checker answers for each ticket.
    let split = json!({ "tickets": [
        ticket("Store", &[1], &[], &["server"]),
        ticket("Page", &[2, 3], &[1], &["src"]),
    ] });
    refine.report_ok(split.clone()).await;
    assert_eq!(checker.stage().await.as_deref(), Some("breakdown_review"));
    checker.review_until_stage("breakdown").await;
    let prompt = checker.read("prompt-2.txt");
    for said in [
        "Judge whether the split is right",
        "1. Saves",
        "Ticket 2 (acme/widget): Page",
    ] {
        assert!(prompt.contains(said), "no {said:?} in {prompt}");
    }

    refine.report_ok(split).await;
    checker.review_until_stage("build_queued").await;
    assert_eq!(
        refine.run().await.gate_b_passed_by.as_deref(),
        Some("auto_after_checker")
    );
    let reviews = checker.reviews().await;
    let of: Vec<_> = reviews
        .iter()
        .map(|r| (r["subject"].as_str().unwrap(), r["round"].as_i64().unwrap()))
        .collect();
    assert_eq!(of, [("criteria", 1), ("breakdown", 1), ("breakdown", 2)]);
}

#[tokio::test]
async fn a_checker_that_wants_a_person_opens_gate_b_on_an_auto_line() {
    let checker = Checker::start(
        json!({}),
        vec![pass(3), flagged("pass", "The first ticket changes CI.")],
    )
    .await;
    let refine = &checker.refine;
    refine.report_ok(too_big()).await;
    checker.review_until_stage("breakdown").await;
    refine
        .report_ok(json!({ "tickets": [ticket("All", &[1, 2, 3], &[], &["src"])] }))
        .await;
    checker.review_until_stage("gate_b").await;
    let gate = refine.only_request().await;
    assert!(
        gate["title"]
            .as_str()
            .unwrap()
            .contains("wants a person to look"),
        "{gate}"
    );
    assert!(
        gate["checkerNotes"].to_string().contains("changes CI"),
        "{gate}"
    );
}

#[tokio::test]
async fn requests_are_listed_by_how_many_tickets_they_hold_up() {
    let refine = breaking_down(json!({})).await;
    refine.report_ok(split()).await;
    let ask = async |number: Option<i32>, title: &str| {
        let ticket = match number {
            Some(n) => Some(numbered(&refine, n).await.id),
            None => None,
        };
        sqlx::query(
            "INSERT INTO factory_requests (run_id, ticket_id, kind, title, body_source, purpose)
             VALUES ($1, $2, 'escalation', $3, 'app', 'pr_closed')",
        )
        .bind(refine.run_id)
        .bind(ticket)
        .bind(title)
        .execute(refine.api().db())
        .await
        .unwrap();
    };
    ask(Some(3), "export").await;
    ask(Some(2), "page").await;
    ask(Some(1), "store").await;
    ask(None, "run").await;
    let listed = async || -> Vec<(String, i64)> {
        open_requests(refine.api().db())
            .await
            .unwrap()
            .into_iter()
            .map(|r| (r.title, r.holds_up))
            .collect()
    };
    let row = |title: &str, held: i64| (title.to_string(), held);
    // The page builds on the store, so the store's request holds up both.
    assert_eq!(
        listed().await,
        [
            row("run", 3),
            row("store", 2),
            row("export", 1),
            row("page", 1)
        ]
    );

    set_status(&refine, numbered(&refine, 2).await.id, "merged").await;
    assert_eq!(
        listed().await,
        [
            row("run", 2),
            row("export", 1),
            row("store", 1),
            row("page", 0)
        ]
    );

    // The export builds on the page, which builds on the store.
    sqlx::query("UPDATE factory_tickets SET depends_on = '{2}' WHERE run_id = $1 AND number = 3")
        .bind(refine.run_id)
        .execute(refine.api().db())
        .await
        .unwrap();
    assert!(listed().await.contains(&row("store", 2)));
}
