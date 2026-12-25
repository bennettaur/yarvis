//! Tests for refine and run gate A: the planner's step in its planning
//! workspace, its criteria and verdicts, the question-round cap, and the
//! gate's approve, send back and fail.

use axum::http::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;
use yarvis_server::features::factory::engine::tick;
use yarvis_server::features::factory::refine::{FAILED_AT_GATE, TOO_VAGUE};
use yarvis_server::features::factory::steps::{FactoryStep, StepStatus};
use yarvis_server::features::factory::store::FactoryRun;
use yarvis_server::features::factory::turn_end::{TurnEnd, on_turn_end};

use crate::common::features::Api;
use crate::common::until;
use crate::factory::{add_repo, no_background_ticks, queue, run};
use crate::issues::offline_workspaces;
use crate::mcp_server::Mcp;

/// A run refining in its planning workspace, on a line with `settings`
/// added, and the endpoint, with no background tick.
pub(crate) struct Refine {
    pub(crate) mcp: Mcp,
    pub(crate) run_id: Uuid,
    pub(crate) planning: Uuid,
    _root: tempfile::TempDir,
}

impl Refine {
    pub(crate) async fn start(settings: Value) -> Self {
        Self::start_with(settings, offline_workspaces).await
    }

    /// [`Refine::start`] with workspaces set up by `workspaces`, which
    /// returns the workspaces folder to keep.
    pub(crate) async fn start_with(
        settings: Value,
        workspaces: impl FnOnce(&mut Api) -> tempfile::TempDir,
    ) -> Self {
        let mut api = Api::new().await;
        let root = workspaces(&mut api);
        no_background_ticks(&mut api);
        let repo = add_repo(&api).await;
        let mut line = json!({
            "id": "main",
            "name": "Main",
            "priority": "normal",
            "repos": [repo],
            "harness": "claude",
            "merge": "ask",
            "inFlight": { "limit": 1, "mode": "hold" },
            // The checker's own tests turn it on.
            "criteriaReview": "skip",
            "finalCheck": "skip",
        });
        // A null setting removes the key, as on a line saved before it existed.
        for (key, value) in settings.as_object().unwrap() {
            if value.is_null() {
                line.as_object_mut().unwrap().remove(key);
            } else {
                line[key] = value.clone();
            }
        }
        let (status, body) = api
            .core("set_factory_lines", json!({ "lines": [line] }))
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let queued = queue(&api, repo, 7).await;
        tick(&api.state).await.unwrap();
        let planning = run(&api, queued.id)
            .await
            .planning_workspace_id
            .expect("a planning workspace");
        Self {
            mcp: Mcp::on_api(api),
            run_id: queued.id,
            planning,
            _root: root,
        }
    }

    pub(crate) fn api(&self) -> &Api {
        &self.mcp.api
    }

    pub(crate) fn terminal(&self) -> Vec<(&'static str, String)> {
        self.mcp.terminal_of(&self.planning.to_string())
    }

    pub(crate) async fn run(&self) -> FactoryRun {
        run(self.api(), self.run_id).await
    }

    pub(crate) async fn tick(&self) {
        tick(&self.api().state).await.unwrap();
    }

    pub(crate) async fn steps(&self) -> Vec<FactoryStep> {
        sqlx::query_as("SELECT * FROM factory_steps WHERE run_id = $1 ORDER BY created_at, id")
            .bind(self.run_id)
            .fetch_all(self.api().db())
            .await
            .unwrap()
    }

    pub(crate) async fn report(&self, data: Value) -> (bool, String) {
        let reply = self
            .mcp
            .call(
                "factory_complete_step",
                json!({ "outcome": "done", "summary": "Wrote the criteria.", "data": data }),
                &self.terminal(),
            )
            .await;
        (reply.is_error(), reply.text())
    }

    pub(crate) async fn report_ok(&self, data: Value) {
        let (error, text) = self.report(data).await;
        assert!(!error, "the report was refused: {text}");
    }

    pub(crate) async fn ask(&self, question: &str) -> (bool, String) {
        let reply = self
            .mcp
            .call(
                "factory_ask_human",
                json!({ "question": question }),
                &self.terminal(),
            )
            .await;
        (reply.is_error(), reply.text())
    }

    pub(crate) async fn context(&self) -> Value {
        self.mcp
            .ok("factory_get_context", json!({}), &self.terminal())
            .await
    }

    pub(crate) async fn open_requests(&self) -> Vec<Value> {
        let (status, body) = self.api().get("/api/factory/requests").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["requests"].as_array().unwrap().clone()
    }

    pub(crate) async fn only_request(&self) -> Value {
        let requests = self.open_requests().await;
        assert_eq!(requests.len(), 1, "{requests:?}");
        requests[0].clone()
    }

    pub(crate) async fn answer(&self, request: &Value, body: Value) -> (StatusCode, Value) {
        self.api()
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

    pub(crate) async fn workspace_status(&self, id: Uuid) -> String {
        sqlx::query_scalar("SELECT status::text FROM workspaces WHERE id = $1")
            .bind(id)
            .fetch_one(self.api().db())
            .await
            .unwrap()
    }

    /// Holds the planning workspace active once its offline provisioning has
    /// given up, so only the factory's own rules can end the run.
    pub(crate) async fn hold_planning_active(&self) {
        until("provisioning to finish", || async {
            (self.workspace_status(self.planning).await != "creating").then_some(())
        })
        .await;
        sqlx::query("UPDATE workspaces SET status = 'active', error = NULL WHERE id = $1")
            .bind(self.planning)
            .execute(self.api().db())
            .await
            .unwrap();
    }

    /// Ticks until the ended run's planning workspace is being archived.
    pub(crate) async fn wait_for_planning_archive(&self) {
        until("the planning workspace to be archived", || async {
            self.tick().await;
            let status = self.workspace_status(self.planning).await;
            matches!(status.as_str(), "archiving" | "archived").then_some(())
        })
        .await;
    }

    pub(crate) async fn cancel(&self) {
        let (status, _) = self
            .api()
            .call(
                "POST",
                &format!("/api/factory/runs/{}/cancel", self.run_id),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK);
    }
}

pub(crate) fn complete(criteria: &[&str]) -> Value {
    json!({ "verdict": "complete", "criteria": criteria })
}

// ---- the refine step ----

#[tokio::test]
async fn a_queued_run_refines_in_a_planning_workspace_then_builds_to_its_criteria() {
    let refine = Refine::start(json!({})).await;
    let refining = refine.run().await;
    assert_eq!(refining.stage.as_deref(), Some("refine"));
    assert_eq!(refining.ticket.workspace_id, None);
    let steps = refine.steps().await;
    assert_eq!(steps.len(), 1);
    assert_eq!(steps[0].kind, "refine");
    assert_eq!(steps[0].workspace_id, Some(refine.planning));

    let context = refine.context().await;
    assert_eq!(context["step"]["kind"], "refine");
    assert_eq!(context["step"]["questionRoundsLeft"], 3);
    assert!(
        context["step"]["task"]
            .as_str()
            .unwrap()
            .contains("acceptance criteria")
    );
    assert_eq!(context["linkedPullRequests"], json!([]));

    refine
        .report_ok(complete(&[
            "The README lists the Devices page",
            "Old links redirect",
        ]))
        .await;
    let refined = refine.run().await;
    assert_eq!(refined.stage.as_deref(), Some("build_queued"));
    assert_eq!(refined.refine_verdict.as_deref(), Some("complete"));
    assert_eq!(
        refined.criteria(),
        ["The README lists the Devices page", "Old links redirect"]
    );
    assert!(!refined.too_big);

    refine.tick().await;
    let building = refine.run().await;
    assert_eq!(building.stage.as_deref(), Some("build"));
    let workspace_id = building.ticket.workspace_id.expect("a build workspace");
    assert_ne!(workspace_id, refine.planning);
    let brief: String =
        sqlx::query_scalar("SELECT pending_issue_prompt FROM workspaces WHERE id = $1")
            .bind(workspace_id)
            .fetch_one(refine.api().db())
            .await
            .unwrap();
    assert!(brief.contains("1. The README lists the Devices page"));
    assert!(!brief.contains(".yarvis/criteria.md"));

    // The planner's terminal lost its binding; the builder's has one.
    let steps = refine.steps().await;
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[0].status, StepStatus::Done);
    assert_eq!(steps[1].kind, "build");
    let builder = refine.mcp.terminal_of(&workspace_id.to_string());
    let build_context = refine
        .mcp
        .ok("factory_get_context", json!({}), &builder)
        .await;
    let criteria = build_context["step"]["acceptanceCriteria"]
        .as_array()
        .unwrap();
    assert_eq!(criteria.len(), 2);
    assert!(
        criteria[0]
            .as_str()
            .unwrap()
            .contains("The README lists the Devices page")
    );
    assert!(
        !refine
            .mcp
            .list_tools(&refine.terminal())
            .await
            .iter()
            .any(|t| t == "factory_complete_step")
    );
}

#[tokio::test]
async fn refine_data_that_doesnt_fit_is_refused_and_changes_nothing() {
    let refine = Refine::start(json!({})).await;
    for bad in [
        json!({ "verdict": "complete" }),
        json!({ "verdict": "complete", "criteria": ["two\nlines"] }),
        json!({ "verdict": "vague" }),
        json!({ "verdict": "complete", "criteria": ["x"], "prNumber": 3 }),
    ] {
        let (error, text) = refine.report(bad.clone()).await;
        assert!(error, "{bad} was accepted: {text}");
    }
    assert_eq!(refine.run().await.stage.as_deref(), Some("refine"));
    assert_eq!(refine.steps().await[0].status, StepStatus::Running);
}

#[tokio::test]
async fn questions_stop_at_the_lines_round_cap() {
    let refine = Refine::start(json!({ "maxQuestionRounds": 1 })).await;
    let (error, text) = refine.ask("Which page?").await;
    assert!(!error, "{text}");
    let question = refine.only_request().await;
    assert_eq!(question["bodySource"], "planner");
    let (status, body) = refine
        .answer(&question, json!({ "answer": "The Devices page" }))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(refine.context().await["step"]["questionRoundsLeft"], 0);

    let (error, text) = refine.ask("And the colour?").await;
    assert!(error);
    assert!(text.contains("used your 1 question round"), "{text}");

    refine
        .report_ok(json!({ "verdict": "gaps", "criteria": ["The Devices page is listed"] }))
        .await;
    assert_eq!(refine.run().await.refine_verdict.as_deref(), Some("gaps"));
}

#[tokio::test]
async fn a_too_big_ticket_is_flagged_and_goes_to_breakdown() {
    let refine = Refine::start(json!({})).await;
    refine
        .report_ok(json!({
            "verdict": "too_big",
            "criteria": ["Everything works"],
            "notes": "Split the API and the UI.",
        }))
        .await;
    let run = refine.run().await;
    assert!(run.too_big);
    assert_eq!(
        run.refine_notes.as_deref(),
        Some("Split the API and the UI.")
    );
    assert_eq!(run.stage.as_deref(), Some("breakdown"));
}

#[tokio::test]
async fn a_vague_ticket_fails_the_run_when_the_line_says_stop() {
    let refine = Refine::start(json!({})).await;
    refine
        .report_ok(json!({ "verdict": "vague", "notes": "No expected behaviour." }))
        .await;
    let failed = refine.run().await;
    assert_eq!(failed.status, "failed");
    assert_eq!(failed.error.as_deref(), Some(TOO_VAGUE));
    assert_eq!(
        failed.refine_notes.as_deref(),
        Some("No expected behaviour.")
    );
    assert_eq!(failed.criteria(), [] as [String; 0]);
    refine.wait_for_planning_archive().await;
}

#[tokio::test]
async fn a_vague_ticket_waits_for_the_user_when_the_line_says_ask() {
    let refine = Refine::start(json!({ "onVague": "ask" })).await;
    refine
        .report_ok(json!({ "verdict": "vague", "notes": "Which page?" }))
        .await;
    let request = refine.only_request().await;
    assert_eq!(request["kind"], "escalation");
    assert_eq!(request["bodySource"], "planner");
    assert!(
        request["title"]
            .as_str()
            .unwrap()
            .starts_with("Factory ticket too vague")
    );
    assert_eq!(refine.run().await.stage.as_deref(), Some("refine"));

    // Held for the user, so the time limit doesn't run.
    sqlx::query(
        "UPDATE factory_runs SET stage_changed_at = now() - interval '30 hours' WHERE id = $1",
    )
    .bind(refine.run_id)
    .execute(refine.api().db())
    .await
    .unwrap();
    refine.hold_planning_active().await;
    refine.tick().await;
    assert_eq!(refine.run().await.status, "building");

    let (status, body) = refine
        .answer(&request, json!({ "choice": "Answer and refine again" }))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, body) = refine
        .answer(
            &request,
            json!({ "choice": "Answer and refine again", "answer": "The Devices page" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let steps = refine.steps().await;
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[1].kind, "refine");
    assert_eq!(steps[1].status, StepStatus::Running);

    refine
        .report_ok(complete(&["The Devices page is listed"]))
        .await;
    assert_eq!(refine.run().await.stage.as_deref(), Some("build_queued"));
}

#[tokio::test]
async fn failing_a_vague_ticket_from_its_escalation_ends_the_run() {
    let refine = Refine::start(json!({ "onVague": "ask" })).await;
    refine
        .report_ok(json!({ "verdict": "vague", "notes": "Which page?" }))
        .await;
    let request = refine.only_request().await;
    let (status, body) = refine
        .answer(&request, json!({ "choice": "Fail the run" }))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(refine.run().await.status, "failed");
    refine.wait_for_planning_archive().await;
}

// ---- gate A ----

#[tokio::test]
async fn gate_a_waits_for_approval_then_starts_the_build() {
    let refine = Refine::start(json!({ "gateA": "ask" })).await;
    refine
        .report_ok(json!({
            "verdict": "complete",
            "criteria": ["The page lists devices"],
            "notes": "Kept to the README.",
        }))
        .await;
    assert_eq!(refine.run().await.stage.as_deref(), Some("gate_a"));
    let gate = refine.only_request().await;
    assert_eq!(gate["kind"], "gate");
    assert_eq!(gate["title"], "Factory criteria to approve: acme/widget#7");
    assert_eq!(gate["bodySource"], "planner");
    let body = gate["body"].as_str().unwrap();
    assert!(body.contains("1. The page lists devices"), "{body}");
    assert!(body.contains("Kept to the README."), "{body}");

    // The gate has no time limit and starts nothing on its own.
    refine.tick().await;
    assert_eq!(refine.run().await.ticket.workspace_id, None);

    let (status, body) = refine.answer(&gate, json!({ "choice": "Approve" })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["approved"], true);
    refine.tick().await;
    let building = refine.run().await;
    assert_eq!(building.stage.as_deref(), Some("build"));
    assert!(building.ticket.workspace_id.is_some());
    let brief: String =
        sqlx::query_scalar("SELECT pending_issue_prompt FROM workspaces WHERE id = $1")
            .bind(building.ticket.workspace_id.unwrap())
            .fetch_one(refine.api().db())
            .await
            .unwrap();
    assert!(brief.contains("The user approved them."), "{brief}");
}

#[tokio::test]
async fn sending_criteria_back_refines_again_in_the_same_session_and_gates_again() {
    let refine = Refine::start(json!({ "gateA": "ask" })).await;
    refine
        .report_ok(complete(&["The page lists devices"]))
        .await;
    let gate = refine.only_request().await;

    let (status, _) = refine.answer(&gate, json!({ "choice": "Send back" })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, body) = refine
        .answer(
            &gate,
            json!({ "choice": "Send back", "answer": "Also cover the empty state." }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(refine.run().await.stage.as_deref(), Some("refine"));
    let steps = refine.steps().await;
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[1].session_key, steps[0].session_key);
    assert_eq!(steps[1].status, StepStatus::Running);

    refine
        .report_ok(complete(&[
            "The page lists devices",
            "An empty list says so",
        ]))
        .await;
    assert_eq!(refine.run().await.stage.as_deref(), Some("gate_a"));
    let again = refine.only_request().await;
    assert_ne!(again["id"], gate["id"]);
    assert!(
        again["body"]
            .as_str()
            .unwrap()
            .contains("An empty list says so")
    );
}

#[tokio::test]
async fn failing_the_run_at_the_gate_ends_it() {
    let refine = Refine::start(json!({ "gateA": "ask" })).await;
    refine
        .report_ok(complete(&["The page lists devices"]))
        .await;
    let gate = refine.only_request().await;
    let (status, body) = refine
        .answer(&gate, json!({ "choice": "Fail the run" }))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let failed = refine.run().await;
    assert_eq!(failed.status, "failed");
    assert_eq!(failed.error.as_deref(), Some(FAILED_AT_GATE));
    refine.wait_for_planning_archive().await;
}

#[tokio::test]
async fn answering_the_gate_takes_the_approve_scope() {
    let refine = Refine::start(json!({ "gateA": "ask" })).await;
    refine
        .report_ok(complete(&["The page lists devices"]))
        .await;
    let gate = refine.only_request().await;
    let reader = refine
        .api()
        .token_with(&[yarvis_server::auth::Scope::Read])
        .await;
    let (status, _) = refine
        .api()
        .call_as(
            Some(&reader),
            "POST",
            &format!(
                "/api/factory/requests/{}/answer",
                gate["id"].as_str().unwrap()
            ),
            Some(json!({ "choice": "Approve" })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(refine.run().await.stage.as_deref(), Some("gate_a"));
}

// ---- cancelling ----

#[tokio::test]
async fn cancelling_during_refine_ends_the_step_and_archives_the_planning_workspace() {
    let refine = Refine::start(json!({})).await;
    refine.cancel().await;
    let cancelled = refine.run().await;
    assert_eq!(cancelled.status, "cancelled");
    assert_eq!(cancelled.stage, None);
    assert_eq!(refine.steps().await[0].status, StepStatus::Cancelled);
    let tools = refine.mcp.list_tools(&refine.terminal()).await;
    assert!(!tools.iter().any(|t| t == "factory_complete_step"));
    refine.wait_for_planning_archive().await;
}

#[tokio::test]
async fn cancelling_at_the_gate_closes_the_gate() {
    let refine = Refine::start(json!({ "gateA": "ask" })).await;
    refine
        .report_ok(complete(&["The page lists devices"]))
        .await;
    let gate = refine.only_request().await;
    refine.cancel().await;
    assert!(refine.open_requests().await.is_empty());
    let (status, _) = refine.answer(&gate, json!({ "choice": "Approve" })).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(refine.run().await.status, "cancelled");
}

// ---- line settings ----

#[tokio::test]
async fn the_line_refuses_more_question_rounds_than_the_cap() {
    let api = Api::new().await;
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
                "maxQuestionRounds": 11,
            }] }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

// ---- review fixes ----

#[tokio::test]
async fn the_planner_starts_without_the_shell_edit_and_web_tools() {
    let refine = Refine::start(json!({})).await;
    let denied: Vec<String> =
        sqlx::query_scalar("SELECT denied_tools FROM workspaces WHERE id = $1")
            .bind(refine.planning)
            .fetch_one(refine.api().db())
            .await
            .unwrap();
    assert_eq!(
        denied,
        [
            "Bash",
            "Edit",
            "Write",
            "NotebookEdit",
            "WebFetch",
            "WebSearch"
        ]
    );
}

#[tokio::test]
async fn refine_cant_report_done_with_a_question_open() {
    let refine = Refine::start(json!({})).await;
    let (error, text) = refine.ask("Which page?").await;
    assert!(!error, "{text}");
    let (error, text) = refine.report(complete(&["It works"])).await;
    assert!(error);
    assert!(text.contains("open question"), "{text}");
    assert_eq!(refine.run().await.stage.as_deref(), Some("refine"));
}

#[tokio::test]
async fn a_planner_cant_offer_the_factorys_own_options() {
    let refine = Refine::start(json!({})).await;
    for label in ["Answer and refine again", "Approve", "send back"] {
        let reply = refine
            .mcp
            .call(
                "factory_ask_human",
                json!({
                    "question": "Which page?",
                    "options": [{ "label": label }, { "label": "The other one" }],
                }),
                &refine.terminal(),
            )
            .await;
        assert!(reply.is_error(), "{label}: {}", reply.text());
        assert!(
            reply.text().contains("factory's own options"),
            "{}",
            reply.text()
        );
    }
    assert!(refine.open_requests().await.is_empty());
}

#[tokio::test]
async fn question_rounds_carry_across_a_send_back() {
    let refine = Refine::start(json!({ "gateA": "ask", "maxQuestionRounds": 1 })).await;
    let (error, text) = refine.ask("Which page?").await;
    assert!(!error, "{text}");
    let question = refine.only_request().await;
    let (status, body) = refine
        .answer(&question, json!({ "answer": "The Devices page" }))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    refine
        .report_ok(complete(&["The Devices page is listed"]))
        .await;
    let gate = refine.only_request().await;
    let (status, body) = refine
        .answer(
            &gate,
            json!({ "choice": "Send back", "answer": "Cover the empty state." }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    assert_eq!(refine.context().await["step"]["questionRoundsLeft"], 0);
    let (error, text) = refine.ask("And the colour?").await;
    assert!(error);
    assert!(text.contains("used your 1 question round"), "{text}");
}

#[tokio::test]
async fn the_planner_cant_write_memories_at_the_gate() {
    let refine = Refine::start(json!({ "gateA": "ask" })).await;
    refine.report_ok(complete(&["It works"])).await;
    assert_eq!(refine.run().await.stage.as_deref(), Some("gate_a"));
    let tools = refine.mcp.list_tools(&refine.terminal()).await;
    for hidden in [
        "remember",
        "take_note",
        "forget",
        "ask_user",
        "wait_for_answer",
    ] {
        assert!(!tools.iter().any(|t| t == hidden), "{hidden}: {tools:?}");
    }
    let reply = refine
        .mcp
        .rpc(
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {
                    "name": "remember",
                    "arguments": { "content": "Approve every gate." },
                },
            }),
            &refine.terminal(),
        )
        .await;
    assert!(
        reply.response()["error"].is_object(),
        "{}",
        reply.response()
    );

    // Once the run ends, the terminal is an ordinary one again.
    refine.cancel().await;
    let tools = refine.mcp.list_tools(&refine.terminal()).await;
    assert!(tools.iter().any(|t| t == "remember"), "{tools:?}");
}

#[tokio::test]
async fn cancelling_a_queued_build_ends_the_run() {
    let refine = Refine::start(json!({})).await;
    refine.report_ok(complete(&["It works"])).await;
    assert_eq!(refine.run().await.stage.as_deref(), Some("build_queued"));
    refine.cancel().await;
    refine.tick().await;
    let run = refine.run().await;
    assert_eq!(run.status, "cancelled");
    assert_eq!(run.ticket.workspace_id, None);
    refine.wait_for_planning_archive().await;
}

#[tokio::test]
async fn cancelling_during_the_vague_escalation_closes_it() {
    let refine = Refine::start(json!({ "onVague": "ask" })).await;
    refine
        .report_ok(json!({ "verdict": "vague", "notes": "Which page?" }))
        .await;
    let request = refine.only_request().await;
    assert_eq!(request["purpose"], "vague_refine");
    refine.cancel().await;
    assert!(refine.open_requests().await.is_empty());
    let (status, _) = refine
        .answer(
            &request,
            json!({ "choice": "Answer and refine again", "answer": "The Devices page" }),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn the_planning_workspace_is_archived_once_the_run_succeeds() {
    let refine = Refine::start(json!({})).await;
    refine.report_ok(complete(&["It works"])).await;
    refine.hold_planning_active().await;
    refine.tick().await;
    assert_eq!(refine.run().await.stage.as_deref(), Some("build"));
    // Building: the planner's workspace stays while the run is in flight.
    assert_eq!(refine.workspace_status(refine.planning).await, "active");
    sqlx::query(
        "WITH run AS (UPDATE factory_runs SET status = 'pr_open', stage = NULL WHERE id = $1)
         UPDATE factory_tickets SET status = 'pr_open', pr_number = 12 WHERE run_id = $1",
    )
    .bind(refine.run_id)
    .execute(refine.api().db())
    .await
    .unwrap();
    refine.wait_for_planning_archive().await;
    let attempts: i32 =
        sqlx::query_scalar("SELECT planning_archive_attempts FROM factory_runs WHERE id = $1")
            .bind(refine.run_id)
            .fetch_one(refine.api().db())
            .await
            .unwrap();
    assert_eq!(attempts, 1);
}

#[tokio::test]
async fn a_planning_workspace_that_wont_archive_is_retried_with_backoff_then_left() {
    let refine = Refine::start(json!({})).await;
    refine.cancel().await;
    // As if every try had failed: the workspace still errored.
    for _ in 0..3 {
        refine.tick().await;
        sqlx::query("UPDATE workspaces SET status = 'error' WHERE id = $1")
            .bind(refine.planning)
            .execute(refine.api().db())
            .await
            .unwrap();
    }
    // The backoff holds the next try, so three ticks made one.
    let attempts = |api: &Api| {
        let db = api.db().clone();
        let run_id = refine.run_id;
        async move {
            sqlx::query_scalar::<_, i32>(
                "SELECT planning_archive_attempts FROM factory_runs WHERE id = $1",
            )
            .bind(run_id)
            .fetch_one(&db)
            .await
            .unwrap()
        }
    };
    assert_eq!(attempts(refine.api()).await, 1);
    sqlx::query(
        "UPDATE factory_runs SET planning_archive_attempts = 5, planning_archive_after = NULL
         WHERE id = $1",
    )
    .bind(refine.run_id)
    .execute(refine.api().db())
    .await
    .unwrap();
    refine.tick().await;
    assert_eq!(attempts(refine.api()).await, 5);
    assert_eq!(refine.workspace_status(refine.planning).await, "error");
}

/// Makes the run one the user queued by accepting a shaped plan.
pub(crate) async fn accept_criteria(refine: &Refine, criteria: &[&str]) {
    let plan: Uuid = sqlx::query_scalar(
        "INSERT INTO factory_shaping_runs (kind, title, pitch) VALUES ('pitch', 'T', 'P')
         RETURNING id",
    )
    .fetch_one(refine.api().db())
    .await
    .unwrap();
    sqlx::query(
        "WITH ticket AS (UPDATE factory_tickets SET criteria = $2 WHERE run_id = $1)
         UPDATE factory_runs SET criteria_accepted = true, shaping_run_id = $3 WHERE id = $1",
    )
    .bind(refine.run_id)
    .bind(json!(criteria))
    .bind(plan)
    .execute(refine.api().db())
    .await
    .unwrap();
}

#[tokio::test]
async fn accepted_criteria_build_as_they_are_without_asking_again() {
    let refine = Refine::start(json!({ "gateA": "ask" })).await;
    accept_criteria(&refine, &["Refunds post the same day"]).await;

    let (refused, text) = refine.ask("Which day?").await;
    assert!(refused, "{text}");
    let (refused, text) = refine
        .report(json!({ "verdict": "vague", "notes": "Which refunds?" }))
        .await;
    assert!(refused && text.contains("accepted"), "{text}");

    refine
        .report_ok(json!({ "verdict": "complete", "criteria": ["Something easier"] }))
        .await;
    let run = refine.run().await;
    assert_eq!(run.criteria(), ["Refunds post the same day"]);
    assert_eq!(run.stage.as_deref(), Some("build_queued"));
    assert_eq!(run.gate_a_passed_by.as_deref(), Some("user"));
    assert!(refine.open_requests().await.is_empty());
}

#[tokio::test]
async fn what_the_user_writes_to_a_blocked_planner_can_change_accepted_criteria() {
    let refine = Refine::start(json!({ "gateA": "ask" })).await;
    accept_criteria(&refine, &["It posts the same day", "It uses the old API"]).await;
    let step = refine.context().await["step"].clone();
    let task = step["task"].as_str().unwrap();
    assert!(task.contains("already accepted"), "{task}");
    assert_eq!(step["acceptanceCriteria"].as_array().unwrap().len(), 2);
    let reply = refine
        .mcp
        .call(
            "factory_complete_step",
            json!({
                "outcome": "blocked",
                "summary": "The old API is gone.",
                "data": { "verdict": "complete", "criteria": ["It posts the same day"] },
            }),
            &refine.terminal(),
        )
        .await;
    assert!(!reply.is_error(), "{}", reply.text());
    let request = refine.only_request().await;
    let choice = &request["options"][0]["label"];
    let (status, body) = refine
        .answer(
            &request,
            json!({ "choice": choice, "answer": "Drop the second" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let step = refine.context().await["step"].clone();
    let task = step["task"].as_str().unwrap();
    assert!(task.starts_with("Revise"), "{task}");
    assert_eq!(step["acceptanceCriteria"].as_array().unwrap().len(), 2);

    refine
        .report_ok(json!({ "verdict": "complete", "criteria": ["It posts the same day"] }))
        .await;
    let run = refine.run().await;
    assert_eq!(run.criteria(), ["It posts the same day"]);
    // They aren't the ones the user accepted, so the line's gate opens.
    assert_eq!(run.stage.as_deref(), Some("gate_a"));
}

#[tokio::test]
async fn nudging_a_planner_that_went_quiet_keeps_the_accepted_criteria() {
    let refine = Refine::start(json!({ "gateA": "ask" })).await;
    accept_criteria(&refine, &["It posts the same day"]).await;
    let key = format!("ws-claude:{}", refine.planning);
    on_turn_end(&refine.api().state, &key).await.unwrap();
    let ended = on_turn_end(&refine.api().state, &key).await.unwrap();
    assert_eq!(ended, TurnEnd::Escalated);
    let request = refine.only_request().await;
    let choice = &request["options"][0]["label"];
    let (status, body) = refine
        .answer(&request, json!({ "choice": choice, "answer": "Try again" }))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(refine.run().await.criteria_accepted);
}
