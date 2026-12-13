//! Tests for a factory run's steps and requests: the factory's MCP tools, the
//! turn-end reminder and escalation, and answering from the Factory page.

use axum::http::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;
use yarvis_server::auth::Scope;
use yarvis_server::features::attention::service::{
    AttentionItem, AttentionStatus, ListAttention, list_attention,
};
use yarvis_server::features::factory::engine::tick;
use yarvis_server::features::factory::report::{TurnEnd, on_turn_end};
use yarvis_server::features::factory::steps::FactoryStep;

use crate::common::features::Api;
use crate::common::until;
use crate::factory::{add_repo, no_background_ticks, queue, run};
use crate::issues::offline_workspaces;
use crate::mcp_server::Mcp;

const FACTORY_TOOLS: [&str; 3] = [
    "factory_get_context",
    "factory_complete_step",
    "factory_ask_human",
];
const HIDDEN_WHILE_BOUND: [&str; 5] = [
    "remember",
    "take_note",
    "forget",
    "ask_user",
    "wait_for_answer",
];

/// A building run, its workspace, and the endpoint, with no background tick.
struct Build {
    mcp: Mcp,
    run_id: Uuid,
    workspace_id: Uuid,
    _root: tempfile::TempDir,
}

impl Build {
    async fn start() -> Self {
        let mut api = Api::new().await;
        let root = offline_workspaces(&mut api);
        no_background_ticks(&mut api);
        let repo = add_repo(&api).await;
        let queued = queue(&api, repo, 7).await;
        tick(&api.state).await.unwrap();
        let workspace_id = run(&api, queued.id).await.workspace_id.unwrap();
        Self {
            mcp: Mcp::on_api(api),
            run_id: queued.id,
            workspace_id,
            _root: root,
        }
    }

    fn api(&self) -> &Api {
        &self.mcp.api
    }

    fn terminal(&self) -> Vec<(&'static str, String)> {
        self.mcp.terminal_of(&self.workspace_id.to_string())
    }

    fn session_key(&self) -> String {
        format!("ws-claude:{}", self.workspace_id)
    }

    async fn tools(&self) -> Vec<String> {
        self.mcp.list_tools(&self.terminal()).await
    }

    async fn step(&self) -> FactoryStep {
        sqlx::query_as("SELECT * FROM factory_steps WHERE run_id = $1")
            .bind(self.run_id)
            .fetch_one(self.api().db())
            .await
            .unwrap()
    }

    async fn run_status(&self) -> String {
        run(self.api(), self.run_id).await.status
    }

    async fn link_pr(&self, number: i32) {
        sqlx::query(
            "INSERT INTO workspace_repo_pr (workspace_repo_id, pr_number, pr_url)
             SELECT id, $2, 'https://github.com/acme/widget/pull/' || $2
             FROM workspace_repos WHERE workspace_id = $1",
        )
        .bind(self.workspace_id)
        .bind(number)
        .execute(self.api().db())
        .await
        .unwrap();
    }

    async fn complete(&self, args: Value) -> (bool, String) {
        let reply = self
            .mcp
            .call("factory_complete_step", args, &self.terminal())
            .await;
        (reply.is_error(), reply.text())
    }

    async fn open_requests(&self) -> Vec<Value> {
        let (status, body) = self.api().get("/api/factory/requests").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["requests"].as_array().unwrap().clone()
    }

    async fn answer(&self, id: &str, body: Value) -> (StatusCode, Value) {
        self.api()
            .call(
                "POST",
                &format!("/api/factory/requests/{id}/answer"),
                Some(body),
            )
            .await
    }

    async fn pending_bells(&self) -> Vec<AttentionItem> {
        list_attention(
            self.api().db(),
            &ListAttention {
                status: Some(AttentionStatus::Pending),
                ..ListAttention::default()
            },
        )
        .await
        .unwrap()
    }
}

fn has(names: &[String], name: &str) -> bool {
    names.iter().any(|n| n == name)
}

#[tokio::test]
async fn a_build_starts_a_running_step_bound_to_its_agent_terminal() {
    let build = Build::start().await;
    let step = build.step().await;
    assert_eq!(
        (step.kind.as_str(), step.status.as_str()),
        ("build", "running")
    );
    assert_eq!(step.workspace_id, Some(build.workspace_id));
}

#[tokio::test]
async fn only_the_bound_terminal_is_offered_the_factory_tools() {
    let build = Build::start().await;
    let bound = build.tools().await;
    for tool in FACTORY_TOOLS {
        assert!(has(&bound, tool), "{tool} missing: {bound:?}");
    }

    let other = Uuid::new_v4().to_string();
    let strangers = [vec![], build.mcp.terminal_of(&other), {
        let mut forged = build.terminal();
        forged[0].1 = "0".repeat(64);
        forged
    }];
    for headers in strangers {
        let tools = build.mcp.list_tools(&headers).await;
        for tool in FACTORY_TOOLS {
            assert!(!has(&tools, tool), "{tool} offered to {headers:?}");
        }
    }
    // Listing isn't authorization: the call is refused too.
    let refused = build
        .mcp
        .rpc(
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "factory_complete_step",
                            "arguments": { "outcome": "failed", "summary": "x" } },
            }),
            &[],
        )
        .await;
    assert!(refused.response()["error"].is_object());
    assert_eq!(build.step().await.status, "running");
}

#[tokio::test]
async fn a_bound_session_loses_the_memory_writes_and_blocking_asks_until_its_step_ends() {
    let build = Build::start().await;
    let bound = build.tools().await;
    for tool in HIDDEN_WHILE_BOUND {
        assert!(!has(&bound, tool), "{tool} offered while bound");
    }
    assert!(has(&bound, "recall"));
    let refused = build
        .mcp
        .rpc(
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "remember", "arguments": { "content": "a ticket said so" } },
            }),
            &build.terminal(),
        )
        .await;
    assert!(refused.response()["error"].is_object());

    let (error, text) = build
        .complete(json!({ "outcome": "failed", "summary": "The repo doesn't build." }))
        .await;
    assert!(!error, "{text}");
    let after = build.tools().await;
    for tool in HIDDEN_WHILE_BOUND {
        assert!(has(&after, tool), "{tool} still hidden: {after:?}");
    }
    for tool in FACTORY_TOOLS {
        assert!(
            !has(&after, tool),
            "{tool} still offered after the step ended"
        );
    }
}

#[tokio::test]
async fn done_needs_a_linked_pr_then_finishes_the_run() {
    let build = Build::start().await;
    let (error, text) = build
        .complete(json!({ "outcome": "done", "summary": "Fixed it." }))
        .await;
    assert!(error);
    assert!(text.contains("link_pull_request"), "{text}");
    assert_eq!(build.step().await.status, "running");

    build.link_pr(41).await;
    let (error, text) = build
        .complete(json!({ "outcome": "done", "summary": "Fixed it.", "data": { "prNumber": 99 } }))
        .await;
    assert!(error, "a PR that isn't linked is refused");
    assert!(text.contains("#99"), "{text}");

    let (error, text) = build
        .complete(json!({ "outcome": "done", "summary": "Fixed it.", "data": { "prNumber": 41 } }))
        .await;
    assert!(!error, "{text}");
    let step = build.step().await;
    assert_eq!(step.status, "done");
    assert_eq!(step.outcome.as_deref(), Some("done"));
    assert_eq!(step.summary.as_deref(), Some("Fixed it."));
    let finished = run(build.api(), build.run_id).await;
    assert_eq!(
        (finished.status.as_str(), finished.pr_number),
        ("pr_open", Some(41))
    );
    assert!(
        build
            .pending_bells()
            .await
            .iter()
            .any(|i| i.title == "Factory PR ready: acme/widget#41")
    );
    // The step's binding ended with it, so a second report isn't offered.
    let again = build
        .mcp
        .rpc(
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "factory_complete_step",
                            "arguments": { "outcome": "failed", "summary": "again" } },
            }),
            &build.terminal(),
        )
        .await;
    assert!(again.response()["error"].is_object());
    assert_eq!(build.run_status().await, "pr_open");
}

#[tokio::test]
async fn data_that_doesnt_fit_the_steps_schema_is_refused() {
    let build = Build::start().await;
    build.link_pr(41).await;
    for data in [json!({ "prNumber": "41" }), json!({ "branch": "main" })] {
        let (error, text) = build
            .complete(json!({ "outcome": "done", "summary": "Done.", "data": data }))
            .await;
        assert!(error, "{data} was accepted");
        assert!(!text.is_empty());
    }
    assert_eq!(build.step().await.status, "running");
    assert_eq!(build.run_status().await, "building");
}

#[tokio::test]
async fn failed_ends_the_step_and_the_run() {
    let build = Build::start().await;
    let (error, text) = build
        .complete(json!({ "outcome": "failed", "summary": "The repo doesn't build." }))
        .await;
    assert!(!error, "{text}");
    assert_eq!(build.step().await.status, "failed");
    let failed = run(build.api(), build.run_id).await;
    assert_eq!(failed.status, "failed");
    assert_eq!(
        failed.error.as_deref(),
        Some("the builder reported that it failed")
    );
}

#[tokio::test]
async fn the_context_names_the_ticket_fenced_and_the_steps_task() {
    let build = Build::start().await;
    let context = build
        .mcp
        .ok("factory_get_context", json!({}), &build.terminal())
        .await;
    assert_eq!(context["run"]["repo"], "acme/widget");
    assert_eq!(context["run"]["ticket"]["number"], 7);
    assert!(
        context["run"]["ticket"]["body"]
            .as_str()
            .unwrap()
            .contains("Do the thing.")
    );
    assert!(
        context["run"]["ticket"]["body"]
            .as_str()
            .unwrap()
            .contains("<ticket")
    );
    assert_eq!(context["step"]["kind"], "build");
    assert!(
        context["step"]["task"]
            .as_str()
            .unwrap()
            .contains("factory_complete_step")
    );
}

#[tokio::test]
async fn a_question_waits_for_the_users_answer_and_resumes_the_step() {
    let build = Build::start().await;
    let (error, text) = build
        .complete(json!({ "outcome": "waiting_for_human", "summary": "Need a call." }))
        .await;
    assert!(error, "waiting needs a question first");
    assert!(text.contains("factory_ask_human"), "{text}");

    let asked = build
        .mcp
        .ok(
            "factory_ask_human",
            json!({
                "question": "Keep the old table or drop it?",
                "options": [{ "label": "Keep it", "recommended": true }, { "label": "Drop it" }],
            }),
            &build.terminal(),
        )
        .await;
    let request_id = asked["requestId"].as_str().unwrap().to_string();
    let second = build
        .mcp
        .call(
            "factory_ask_human",
            json!({ "question": "Another?" }),
            &build.terminal(),
        )
        .await;
    assert!(second.is_error(), "one open question per step");

    let (error, text) = build
        .complete(json!({ "outcome": "waiting_for_human", "summary": "Asked about the table." }))
        .await;
    assert!(!error, "{text}");
    assert_eq!(build.step().await.status, "waiting");
    assert!(!has(&build.tools().await, "factory_complete_step"));

    let open = build.open_requests().await;
    assert_eq!(open.len(), 1);
    assert_eq!(open[0]["title"], "Factory question: acme/widget#7");
    assert_eq!(open[0]["body"], "Keep the old table or drop it?");
    let bell = build
        .pending_bells()
        .await
        .into_iter()
        .find(|i| i.title == "Factory question: acme/widget#7")
        .expect("the question rings the bell");
    assert_eq!(
        bell.nav_target,
        Some(json!({ "type": "factory", "runId": build.run_id.to_string() }))
    );

    let (status, body) = build.answer(&request_id, json!({ "choice": "Nope" })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, body) = build
        .answer(
            &request_id,
            json!({ "choice": "Keep it", "answer": "and add an index" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let step = build.step().await;
    assert_eq!(
        (step.status.as_str(), step.unreported_turns),
        ("running", 0)
    );
    assert!(build.open_requests().await.is_empty());
    assert!(
        !build
            .pending_bells()
            .await
            .iter()
            .any(|i| i.title.starts_with("Factory question"))
    );
    assert!(has(&build.tools().await, "factory_complete_step"));
    let (status, _) = build
        .answer(&request_id, json!({ "answer": "again" }))
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn answering_takes_the_approve_scope() {
    let build = Build::start().await;
    let asked = build
        .mcp
        .ok(
            "factory_ask_human",
            json!({ "question": "Which?" }),
            &build.terminal(),
        )
        .await;
    let id = asked["requestId"].as_str().unwrap();
    let path = format!("/api/factory/requests/{id}/answer");
    let chat_only = build.api().token_with(&[Scope::Read, Scope::Chat]).await;
    let (status, _) = build
        .api()
        .call_as(
            Some(&chat_only),
            "POST",
            &path,
            Some(json!({ "answer": "A" })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let approver = build.api().token_with(&[Scope::Read, Scope::Approve]).await;
    let (status, body) = build
        .api()
        .call_as(
            Some(&approver),
            "POST",
            &path,
            Some(json!({ "answer": "A" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn a_turn_without_a_report_is_reminded_once_then_escalated() {
    let build = Build::start().await;
    let state = &build.api().state;
    assert!(matches!(
        on_turn_end(state, &build.session_key()).await.unwrap(),
        TurnEnd::Reminded { .. }
    ));
    assert_eq!(build.step().await.status, "running");
    assert!(build.open_requests().await.is_empty());

    assert_eq!(
        on_turn_end(state, &build.session_key()).await.unwrap(),
        TurnEnd::Escalated
    );
    assert_eq!(build.step().await.status, "waiting");
    let open = build.open_requests().await;
    assert_eq!(open.len(), 1);
    assert_eq!(open[0]["kind"], "escalation");
    assert_eq!(open[0]["title"], "Factory build needs you: acme/widget#7");
    // A held step is bound to nothing, so a third turn end does nothing.
    assert_eq!(
        on_turn_end(state, &build.session_key()).await.unwrap(),
        TurnEnd::NotBound
    );

    let id = open[0]["id"].as_str().unwrap();
    let (status, body) = build
        .answer(id, json!({ "choice": "Remind and continue" }))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let step = build.step().await;
    assert_eq!(
        (step.status.as_str(), step.unreported_turns),
        ("running", 0)
    );
}

#[tokio::test]
async fn failing_the_run_from_an_escalation_cancels_it() {
    let build = Build::start().await;
    let state = &build.api().state;
    on_turn_end(state, &build.session_key()).await.unwrap();
    on_turn_end(state, &build.session_key()).await.unwrap();
    let open = build.open_requests().await;
    let id = open[0]["id"].as_str().unwrap();

    let (status, body) = build.answer(id, json!({ "answer": "no option" })).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "an escalation needs a choice: {body}"
    );
    let (status, body) = build.answer(id, json!({ "choice": "Fail the run" })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["cancelled"], true);
    assert_eq!(build.run_status().await, "cancelled");
    assert_eq!(build.step().await.status, "cancelled");
    assert!(build.open_requests().await.is_empty());
}

#[tokio::test]
async fn blocked_holds_the_step_and_asks_the_user() {
    let build = Build::start().await;
    let (error, text) = build
        .complete(json!({ "outcome": "blocked", "summary": "The CI secrets are missing." }))
        .await;
    assert!(!error, "{text}");
    assert_eq!(build.step().await.status, "waiting");
    let open = build.open_requests().await;
    assert_eq!(open[0]["kind"], "escalation");
    assert_eq!(open[0]["title"], "Factory build blocked: acme/widget#7");
    assert!(
        open[0]["body"]
            .as_str()
            .unwrap()
            .contains("The CI secrets are missing.")
    );
}

#[tokio::test]
async fn cancelling_a_run_closes_its_requests_and_clears_their_bells() {
    let build = Build::start().await;
    build
        .mcp
        .ok(
            "factory_ask_human",
            json!({ "question": "Which?" }),
            &build.terminal(),
        )
        .await;
    let (status, _) = build
        .api()
        .call(
            "POST",
            &format!("/api/factory/runs/{}/cancel", build.run_id),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(build.open_requests().await.is_empty());
    assert_eq!(build.step().await.status, "cancelled");
    assert!(
        !build
            .pending_bells()
            .await
            .iter()
            .any(|i| i.title.starts_with("Factory question"))
    );
}

#[tokio::test]
async fn a_pr_linked_without_a_report_still_finishes_the_build() {
    let build = Build::start().await;
    build.link_pr(41).await;
    assert_eq!(tick(&build.api().state).await.unwrap().pr_opened, 1);
    let step = build.step().await;
    assert_eq!(step.status, "done");
    assert_eq!(step.outcome, None);
    assert_eq!(
        step.summary.as_deref(),
        Some("A PR was linked, but the builder didn't report the build.")
    );
}

#[tokio::test]
async fn a_step_waiting_on_the_user_never_times_out() {
    let build = Build::start().await;
    let db = build.api().db();
    // Provisioning fails offline; wait for it to finish so it can't overwrite
    // the status set next.
    until("provisioning to finish", || async {
        let status: String =
            sqlx::query_scalar("SELECT status::text FROM workspaces WHERE id = $1")
                .bind(build.workspace_id)
                .fetch_one(db)
                .await
                .unwrap();
        (status != "provisioning").then_some(())
    })
    .await;
    sqlx::query("UPDATE workspaces SET status = 'active', error = NULL WHERE id = $1")
        .bind(build.workspace_id)
        .execute(db)
        .await
        .unwrap();
    build
        .complete(json!({ "outcome": "blocked", "summary": "Stuck." }))
        .await;
    sqlx::query("UPDATE factory_steps SET running_since = now() - interval '3 hours'")
        .execute(db)
        .await
        .unwrap();
    tick(&build.api().state).await.unwrap();
    let after = run(build.api(), build.run_id).await;
    assert_eq!(after.status, "building", "{:?}", after.error);
}

#[tokio::test]
async fn the_runs_list_carries_each_runs_steps() {
    let build = Build::start().await;
    let (status, body) = build.api().get("/api/factory/runs").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let ours = body["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == build.run_id.to_string())
        .unwrap()
        .clone();
    assert_eq!(ours["steps"][0]["kind"], "build");
    assert_eq!(ours["steps"][0]["status"], "running");
    assert!(ours["steps"][0].get("sessionKey").is_none());
}
