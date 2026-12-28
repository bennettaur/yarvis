//! A run with several tickets: an accepted plan for two repos, planned once,
//! then built, reviewed and shipped a ticket at a time.

use axum::http::StatusCode;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_server::factory_lines::{FactoryLine, MAX_FACTORY_IN_FLIGHT};
use yarvis_server::features::factory::app_identity::publish::quarantine_repo;
use yarvis_server::features::factory::containers::builder::container_name;
use yarvis_server::features::factory::engine::tick;
use yarvis_server::features::factory::notes::{NoteOutcome, add_note_with, unread_note_ids};
use yarvis_server::features::factory::queue::retry_ticket;
use yarvis_server::features::factory::steps::lock_run;
use yarvis_server::features::factory::store::{
    FactoryRun, NewRun, NewTicket, TicketSummary, claim_next, enqueue, fail_run, fail_ticket,
    get_ticket_run, ticket_of_build,
};

use crate::agent_runs::{fake_claude, lines, result_line};
use crate::common::features::Api;
use crate::common::until;
use crate::factory::{
    add_repo_named, line_json, no_background_ticks, run, set_lines, tick_to_build, until_run,
};
use crate::factory_pr_review::{Forge, HEAD, fake_blind_reader};
use crate::factory_shaping::shaping_on;
use crate::factory_steps::call_factory_tool;
use crate::factory_tickets::until_waiting;
use crate::github::{json_reply, setup};
use crate::issues::offline_workspaces;
use crate::mcp_server::Mcp;

const WIDGET_PR: i32 = 41;
const GADGET_PR: i32 = 9;

/// A run started by accepting a plan for `acme/widget` and `acme/gadget`,
/// each with a criterion of its own, and a PR reviewer that passes any PR.
struct Plan {
    mcp: Mcp,
    run_id: Uuid,
    _claude: tempfile::TempDir,
    _root: tempfile::TempDir,
}

/// What a planner reports, in words of its own.
fn refined() -> Value {
    json!({ "verdict": "complete", "repos": [
        { "repo": "acme/widget", "criteria": ["Easier"] },
        { "repo": "acme/gadget", "criteria": ["Easier"] },
    ] })
}

impl Plan {
    async fn accepted() -> Self {
        let (api, github) = setup(Some("ghp_test")).await;
        let forge = Forge::new();
        let shaping = shaping_on(api, forge.git(), "Refunds take days.").await;
        let api = &shaping.api;
        github.answer(move |seen| match seen.path.as_str() {
            "/repos/acme/widget/pulls/41" => forge.pr_reply(WIDGET_PR),
            "/repos/acme/gadget/pulls/9" => forge.pr_reply(GADGET_PR),
            "/repos/acme/widget" | "/repos/acme/gadget" => {
                json_reply(200, &json!({ "private": true }))
            }
            _ => json_reply(500, &json!({ "message": "use REST" })),
        });
        let claude = tempfile::tempdir().unwrap();
        std::fs::write(
            claude.path().join("answer.jsonl"),
            lines(&[result_line(json!({ "structured_output": {
                "verdict": "pass",
                "needsHuman": false,
                "needsHumanReason": null,
                "findings": [],
                "criteria": [{ "n": 1, "met": true, "evidence": "src/a.rs" }],
            } }))]),
        )
        .unwrap();
        let program = fake_claude(
            claude.path(),
            "claude",
            &format!(
                r#"{}
cat > /dev/null; cat "{}/answer.jsonl""#,
                fake_blind_reader(claude.path()),
                claude.path().display()
            ),
        );
        api.state.settings.set_agent(None, Some(program)).unwrap();

        let widget = add_repo_named(api, "widget").await;
        let gadget = add_repo_named(api, "gadget").await;
        set_lines(api, vec![line_json("main", &[widget, gadget], "hold", 1)]).await;
        shaping.write_doc("# Problem\nRefunds are slow.");
        let hash = shaping.plan().await["hash"].clone();
        let (status, body) = shaping
            .accept(
                &hash,
                "main",
                json!([
                    { "cloneUrl": "git@github.com:acme/widget.git",
                      "criteria": ["The widget shows the refund"] },
                    { "cloneUrl": "git@github.com:acme/gadget.git",
                      "criteria": ["The gadget posts the refund"] },
                ]),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let run_id = body["builds"][0]["id"].as_str().unwrap().parse().unwrap();
        Self {
            run_id,
            mcp: Mcp::on_api(shaping.api),
            _claude: claude,
            _root: shaping._workspaces,
        }
    }

    /// [`Self::accepted`] once its one planner has reported.
    async fn planned() -> Self {
        let plan = Self::accepted().await;
        plan.tick().await;
        let planning = plan.run().await.planning_workspace_id.unwrap();
        assert_eq!(plan.complete(planning, "done", refined()).await, None);
        plan
    }

    /// [`Self::planned`] with both builds started.
    async fn building() -> Self {
        let plan = Self::planned().await;
        plan.tick().await;
        for repo in ["widget", "gadget"] {
            plan.hold_build(repo).await;
        }
        plan
    }

    fn api(&self) -> &Api {
        &self.mcp.api
    }

    async fn run(&self) -> FactoryRun {
        run(self.api(), self.run_id).await
    }

    async fn tick(&self) {
        tick(&self.api().state).await.unwrap();
    }

    /// The ticket of `repo` that counts.
    async fn ticket(&self, repo: &str) -> TicketSummary {
        let run = self.run().await;
        run.current_tickets()
            .find(|t| t.repo_name == repo)
            .unwrap()
            .clone()
    }

    async fn status_of(&self, repo: &str) -> String {
        self.ticket(repo).await.status
    }

    /// Ticks, then waits for `repo`'s ticket to reach `status`.
    async fn tick_until(&self, repo: &str, status: &str) {
        self.tick().await;
        until_run(
            self.api(),
            self.run_id,
            &format!("{repo} to be {status}"),
            || async { (self.status_of(repo).await == status).then_some(()) },
        )
        .await;
    }

    /// Holds the build workspace of `repo` active, with a checkout folder,
    /// since nothing can be cloned here.
    async fn hold_build(&self, repo: &str) -> Uuid {
        let workspace = until("the build's workspace", || async {
            self.ticket(repo).await.workspace_id
        })
        .await;
        until("provisioning to finish", || async {
            let status: String =
                sqlx::query_scalar("SELECT status::text FROM workspaces WHERE id = $1")
                    .bind(workspace)
                    .fetch_one(self.api().db())
                    .await
                    .unwrap();
            (status != "creating").then_some(())
        })
        .await;
        sqlx::query("UPDATE workspaces SET status = 'active', error = NULL WHERE id = $1")
            .bind(workspace)
            .execute(self.api().db())
            .await
            .unwrap();
        let worktree: String =
            sqlx::query_scalar("SELECT worktree_path FROM workspace_repos WHERE workspace_id = $1")
                .bind(workspace)
                .fetch_one(self.api().db())
                .await
                .unwrap();
        std::fs::create_dir_all(worktree).unwrap();
        workspace
    }

    async fn repos_in(&self, workspace: Uuid) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT r.repo FROM workspace_repos w JOIN repos r ON r.id = w.repo_id
             WHERE w.workspace_id = $1 ORDER BY r.repo",
        )
        .bind(workspace)
        .fetch_all(self.api().db())
        .await
        .unwrap()
    }

    /// What the session in `workspace` reads about its step.
    async fn context(&self, workspace: Uuid) -> Value {
        self.mcp
            .ok(
                "factory_get_context",
                json!({}),
                &self.mcp.terminal_of(&workspace.to_string()),
            )
            .await
    }

    /// Reports the step of the session in `workspace`. The refusal, if any.
    async fn complete(&self, workspace: Uuid, outcome: &str, data: Value) -> Option<String> {
        let reply = self
            .mcp
            .call(
                "factory_complete_step",
                json!({ "outcome": outcome, "summary": "It is so.", "data": data }),
                &self.mcp.terminal_of(&workspace.to_string()),
            )
            .await;
        reply.is_error().then(|| reply.text())
    }

    async fn link_pr(&self, repo: &str, number: i32) {
        sqlx::query(
            "INSERT INTO workspace_repo_pr
                (workspace_repo_id, pr_number, pr_url, pr_state, head_sha)
             SELECT id, $2, 'https://github.com/acme/' || $3 || '/pull/' || $2, 'open', $4
             FROM workspace_repos WHERE workspace_id = $1",
        )
        .bind(self.ticket(repo).await.workspace_id)
        .bind(number)
        .bind(repo)
        .bind(HEAD)
        .execute(self.api().db())
        .await
        .unwrap();
    }

    /// Links `repo`'s PR, reports its build done and lets the reviewer pass it.
    async fn ship(&self, repo: &str, number: i32) {
        self.link_pr(repo, number).await;
        let workspace = self.ticket(repo).await.workspace_id.unwrap();
        assert_eq!(self.complete(workspace, "done", json!({})).await, None);
        self.tick_until(repo, "pr_open").await;
        let ticket = self.ticket(repo).await.id;
        until("the ship stream", || async {
            sqlx::query_scalar::<_, Option<Uuid>>(
                "SELECT work_stream_id FROM factory_tickets WHERE id = $1",
            )
            .bind(ticket)
            .fetch_one(self.api().db())
            .await
            .unwrap()
        })
        .await;
        assert_eq!(self.ticket(repo).await.pr_number, Some(number));
    }

    async fn merge(&self, number: i32) {
        sqlx::query("UPDATE workspace_repo_pr SET pr_state = 'merged' WHERE pr_number = $1")
            .bind(number)
            .execute(self.api().db())
            .await
            .unwrap();
    }

    fn db(&self) -> &PgPool {
        self.api().db()
    }

    /// The builder of `repo` gives up on its ticket.
    async fn fail(&self, repo: &str) {
        let workspace = self.ticket(repo).await.workspace_id.unwrap();
        assert_eq!(self.complete(workspace, "failed", json!({})).await, None);
        assert_eq!(self.status_of(repo).await, "failed");
    }

    async fn retry(&self, ticket: Uuid) -> (StatusCode, Value) {
        self.post(&format!("tickets/{ticket}/retry")).await
    }

    /// Closes a PR and waits for the request that asks about it.
    async fn close(&self, number: i32) -> Value {
        sqlx::query("UPDATE workspace_repo_pr SET pr_state = 'closed' WHERE pr_number = $1")
            .bind(number)
            .execute(self.db())
            .await
            .unwrap();
        self.closed_request().await
    }

    /// Ticks, then waits for the request about a closed PR.
    async fn closed_request(&self) -> Value {
        self.tick().await;
        until_run(
            self.api(),
            self.run_id,
            "the closed PR's request",
            || async {
                let open = self.open_requests().await;
                open.into_iter().find(|r| r["purpose"] == "pr_closed")
            },
        )
        .await
    }

    async fn answer(&self, request: &Value, choice: &str) -> (StatusCode, Value) {
        let path = format!(
            "/api/factory/requests/{}/answer",
            request["id"].as_str().unwrap()
        );
        self.api()
            .call("POST", &path, Some(json!({ "choice": choice })))
            .await
    }

    async fn branch(&self, repo: &str) -> String {
        sqlx::query_scalar("SELECT branch FROM workspace_repos WHERE workspace_id = $1")
            .bind(self.ticket(repo).await.workspace_id)
            .fetch_one(self.db())
            .await
            .unwrap()
    }

    /// Whether the session in `workspace` is offered the user's memories.
    async fn has_recall(&self, workspace: Uuid) -> bool {
        let terminal = self.mcp.terminal_of(&workspace.to_string());
        let tools = self.mcp.list_tools(&terminal).await;
        tools.iter().any(|t| t == "recall")
    }

    async fn post(&self, action: &str) -> (StatusCode, Value) {
        self.api()
            .call(
                "POST",
                &format!("/api/factory/runs/{}/{action}", self.run_id),
                None,
            )
            .await
    }

    async fn open_requests(&self) -> Vec<Value> {
        let (status, body) = self.api().get("/api/factory/requests").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["requests"].as_array().unwrap().clone()
    }
}

#[tokio::test]
async fn an_accepted_plan_is_planned_once_then_becomes_a_pr_in_each_repo() {
    let plan = Plan::accepted().await;
    plan.tick().await;
    let run = plan.run().await;
    let planning = run.planning_workspace_id.unwrap();
    assert_eq!(plan.repos_in(planning).await, ["gadget", "widget"]);
    let brief: String =
        sqlx::query_scalar("SELECT pending_issue_prompt FROM workspaces WHERE id = $1")
            .bind(planning)
            .fetch_one(plan.api().db())
            .await
            .unwrap();
    let at = |text: &str| {
        brief
            .find(text)
            .unwrap_or_else(|| panic!("no {text} in {brief}"))
    };
    let widget_part = at("The widget shows the refund");
    assert!(at("acme/widget:") < widget_part && widget_part < at("acme/gadget:"));
    assert!(at("acme/gadget:") < at("The gadget posts the refund"));
    // Numbered through every repo, as the run page and the checker do.
    at("1. The widget shows the refund");
    at("2. The gadget posts the refund");

    // Its own wording doesn't replace what the user accepted.
    assert_eq!(plan.complete(planning, "done", refined()).await, None);
    let run = plan.run().await;
    assert_eq!(run.gate_a_passed_by.as_deref(), Some("user"));
    assert_eq!(run.stage.as_deref(), Some("build_queued"));

    plan.tick().await;
    let widget = plan.hold_build("widget").await;
    let gadget = plan.hold_build("gadget").await;
    assert_ne!(widget, gadget);
    for (workspace, told) in [(widget, false), (gadget, true)] {
        let brief: String =
            sqlx::query_scalar("SELECT pending_issue_prompt FROM workspaces WHERE id = $1")
                .bind(workspace)
                .fetch_one(plan.db())
                .await
                .unwrap();
        let numbering = brief.contains("your criterion 1 is criterion 2.");
        assert_eq!(numbering, told, "{brief}");
    }
    for (workspace, repo, own, other) in [
        (widget, "widget", "The widget shows", "The gadget posts"),
        (gadget, "gadget", "The gadget posts", "The widget shows"),
    ] {
        assert_eq!(plan.repos_in(workspace).await, [repo]);
        let criteria = plan.context(workspace).await["step"]["acceptanceCriteria"].to_string();
        assert!(
            criteria.contains(own) && !criteria.contains(other),
            "{criteria}"
        );
    }
    let refines: i64 =
        sqlx::query_scalar("SELECT count(*) FROM factory_steps WHERE kind = 'refine'")
            .fetch_one(plan.api().db())
            .await
            .unwrap();
    assert_eq!(refines, 1);

    plan.ship("widget", WIDGET_PR).await;
    // One ticket ships while the other is still being built.
    assert_eq!(plan.status_of("gadget").await, "build");
    assert_eq!(plan.run().await.status, "building");
    plan.ship("gadget", GADGET_PR).await;
    assert_eq!(plan.run().await.status, "pr_open");
    let streams: i64 = sqlx::query_scalar(
        "SELECT count(DISTINCT work_stream_id) FROM factory_tickets WHERE run_id = $1",
    )
    .bind(plan.run_id)
    .fetch_one(plan.api().db())
    .await
    .unwrap();
    assert_eq!(streams, 2);

    plan.merge(WIDGET_PR).await;
    plan.tick_until("widget", "merged").await;
    assert_eq!(plan.run().await.status, "pr_open");
    assert!(plan.run().await.finished_at.is_none());
    plan.merge(GADGET_PR).await;
    plan.tick_until("gadget", "merged").await;
    let run = plan.run().await;
    assert_eq!(run.status, "merged");
    assert!(run.finished_at.is_some());
}

/// A plan whose planner is splitting its work.
async fn plan_being_split() -> (Plan, Uuid) {
    let plan = Plan::accepted().await;
    sqlx::query(
        "UPDATE factory_runs
         SET line_config = jsonb_set(line_config, '{breakdown}', '\"always\"')",
    )
    .execute(plan.db())
    .await
    .unwrap();
    // One of the two is public, which decides what its builders may recall.
    sqlx::query(
        "UPDATE factory_tickets SET repo_private = (repo_id = (SELECT id FROM repos WHERE repo = 'gadget'))",
    )
    .execute(plan.db())
    .await
    .unwrap();
    plan.tick().await;
    let planning = plan.run().await.planning_workspace_id.unwrap();
    assert_eq!(plan.complete(planning, "done", refined()).await, None);
    assert_eq!(plan.run().await.stage.as_deref(), Some("breakdown"));
    (plan, planning)
}

#[tokio::test]
async fn a_split_plan_keeps_each_ticket_in_its_own_repo() {
    let (plan, planning) = plan_being_split().await;
    let ticket = |repo: &str, title: &str, covers: &[u32]| {
        json!({ "repo": repo, "title": title, "scope": "Do it.", "covers": covers,
                "criteria": ["It works"], "expectedPaths": ["src"] })
    };
    let wrong = json!({ "tickets": [ticket("acme/widget", "Both", &[1, 2])] });
    let refused = plan.complete(planning, "done", wrong).await.unwrap();
    assert!(
        refused.contains("criterion 2 is about acme/gadget"),
        "{refused}"
    );
    let split = json!({ "tickets": [
        ticket("acme/gadget", "Post it", &[2]),
        ticket("acme/widget", "Show it", &[1]),
        ticket("acme/widget", "Polish it", &[]),
    ] });
    assert_eq!(plan.complete(planning, "done", split).await, None);

    let rows: Vec<(i32, String, Option<bool>)> = sqlx::query_as(
        "SELECT t.number, r.repo, t.repo_private FROM factory_tickets t
         JOIN repos r ON r.id = t.repo_id WHERE t.run_id = $1 ORDER BY t.number",
    )
    .bind(plan.run_id)
    .fetch_all(plan.db())
    .await
    .unwrap();
    let row = |n, repo: &str, private| (n, repo.to_string(), Some(private));
    assert_eq!(
        rows,
        [
            row(1, "gadget", true),
            row(2, "widget", false),
            row(3, "widget", false)
        ]
    );
    // All three change `src`, but only two of them in the same repo.
    plan.tick().await;
    let started: Vec<i32> = sqlx::query_scalar(
        "SELECT number FROM factory_tickets WHERE run_id = $1 AND status = 'build' ORDER BY number",
    )
    .bind(plan.run_id)
    .fetch_all(plan.db())
    .await
    .unwrap();
    assert_eq!(started, [1, 2]);
}

#[tokio::test]
async fn a_run_that_failed_while_being_split_has_nothing_to_retry() {
    let (plan, _) = plan_being_split().await;
    fail_run(plan.db(), plan.run_id, "it broke").await.unwrap();
    let widget = plan.ticket("widget").await;
    assert_eq!(widget.status, "failed");
    let (status, body) = plan.retry(widget.id).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

#[tokio::test]
async fn queueing_a_closed_pr_again_never_strands_what_waits_for_it() {
    let plan = Plan::building().await;
    plan.ship("widget", WIDGET_PR).await;
    // Stands in for a split whose second ticket builds on the first.
    sqlx::query(
        "UPDATE factory_tickets t SET number = p.n,
             depends_on = CASE WHEN p.n = 2 THEN ARRAY[1] ELSE '{}' END,
             status = CASE WHEN p.n = 2 THEN 'build_queued' ELSE t.status END
         FROM (SELECT x.id, CASE WHEN r.repo = 'widget' THEN 1 ELSE 2 END
               FROM factory_tickets x JOIN repos r ON r.id = x.repo_id) p(id, n)
         WHERE p.id = t.id",
    )
    .execute(plan.db())
    .await
    .unwrap();
    let request = plan.close(WIDGET_PR).await;
    let (status, body) = plan.answer(&request, "Queue it again").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    plan.tick().await;
    assert_eq!(plan.status_of("gadget").await, "build_queued");
}

#[tokio::test]
async fn a_failed_ticket_leaves_the_others_alone_and_can_be_built_again() {
    let plan = Plan::building().await;
    let failed = plan.ticket("gadget").await;
    let refusal = plan
        .complete(failed.workspace_id.unwrap(), "failed", json!({}))
        .await;
    assert_eq!(refusal, None);
    assert_eq!(plan.status_of("gadget").await, "failed");
    assert_eq!(plan.run().await.status, "building");

    plan.ship("widget", WIDGET_PR).await;
    let run = plan.run().await;
    assert_eq!((run.status.as_str(), run.error), ("pr_open", None));
    plan.merge(WIDGET_PR).await;
    plan.tick_until("widget", "merged").await;
    let run = plan.run().await;
    assert_eq!(run.status, "failed");
    assert!(run.error.is_some());

    // The assistant reads each ticket apart.
    let read = call_factory_tool(
        plan.api(),
        "factory_run_status",
        json!({ "runId": plan.run_id }),
    )
    .await
    .unwrap();
    let tickets: Vec<_> = read["tickets"]
        .as_array()
        .unwrap_or_else(|| panic!("no tickets in {read}"))
        .iter()
        .map(|t| (t["repo"].as_str().unwrap(), t["status"].as_str().unwrap()))
        .collect();
    assert_eq!(
        tickets,
        [("acme/widget", "merged"), ("acme/gadget", "failed")]
    );

    let merged = plan.ticket("widget").await.id;
    let (status, body) = plan.post(&format!("tickets/{merged}/retry")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, body) = plan
        .post(&format!("tickets/{}/retry", Uuid::new_v4()))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (status, body) = plan.post(&format!("tickets/{}/retry", failed.id)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let run = plan.run().await;
    assert_eq!(
        (run.status.as_str(), run.error, run.finished_at.is_none()),
        ("building", None, true)
    );
    let (status, body) = plan.post(&format!("tickets/{}/retry", failed.id)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    plan.tick().await;
    let again = plan.hold_build("gadget").await;
    assert_ne!(Some(again), failed.workspace_id);
    assert_eq!(plan.status_of("widget").await, "merged");
    plan.ship("gadget", GADGET_PR).await;
    plan.merge(GADGET_PR).await;
    plan.tick_until("gadget", "merged").await;
    let run = plan.run().await;
    // The failed ticket stays on the run's page, but no longer counts.
    assert_eq!(run.status, "merged");
    let all: Vec<_> = run
        .tickets
        .iter()
        .map(|t| (t.repo_name.as_str(), t.status.as_str(), t.replaced))
        .collect();
    assert_eq!(
        all,
        [
            ("widget", "merged", false),
            ("gadget", "failed", true),
            ("gadget", "merged", false)
        ]
    );
}

#[tokio::test]
async fn a_pause_holds_every_ticket() {
    let plan = Plan::planned().await;
    let (status, body) = plan.post("pause").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    plan.tick().await;
    for repo in ["widget", "gadget"] {
        assert_eq!(plan.status_of(repo).await, "build_queued");
    }
    let (status, body) = plan.post("resume").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    plan.tick().await;
    for repo in ["widget", "gadget"] {
        plan.hold_build(repo).await;
    }

    // A built PR waits too, while the other ticket carries on.
    plan.link_pr("widget", WIDGET_PR).await;
    let widget = plan.ticket("widget").await.workspace_id.unwrap();
    assert_eq!(plan.complete(widget, "done", json!({})).await, None);
    plan.post("pause").await;
    plan.tick().await;
    assert_eq!(plan.status_of("widget").await, "pr_review");
    let reviews: i64 = sqlx::query_scalar("SELECT count(*) FROM factory_pr_reviews")
        .fetch_one(plan.api().db())
        .await
        .unwrap();
    assert_eq!(reviews, 0);
    plan.post("resume").await;
    plan.tick_until("widget", "pr_open").await;
}

#[tokio::test]
async fn a_cancel_ends_every_ticket_and_its_requests() {
    let plan = Plan::building().await;
    plan.ship("widget", WIDGET_PR).await;
    let gadget = plan.ticket("gadget").await.workspace_id.unwrap();
    let reply = plan
        .mcp
        .call(
            "factory_ask_human",
            json!({ "question": "Which day?" }),
            &plan.mcp.terminal_of(&gadget.to_string()),
        )
        .await;
    assert!(!reply.is_error(), "{}", reply.text());
    let requests = plan.open_requests().await;
    assert_eq!(requests.len(), 1, "{requests:?}");
    // It names the ticket's repo, not the run's first.
    assert_eq!(requests[0]["repoName"], "gadget");
    assert_eq!(
        requests[0]["ticketId"],
        json!(plan.ticket("gadget").await.id)
    );
    let title = requests[0]["title"].as_str().unwrap();
    assert!(title.contains("acme/gadget"), "{title}");

    let (status, body) = plan.post("cancel").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(plan.run().await.status, "cancelled");
    for repo in ["widget", "gadget"] {
        assert_eq!(plan.status_of(repo).await, "cancelled");
    }
    assert!(plan.open_requests().await.is_empty());
    let live: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM factory_steps WHERE status IN ('running', 'waiting')",
    )
    .fetch_one(plan.api().db())
    .await
    .unwrap();
    assert_eq!(live, 0);
    let failed = plan.ticket("gadget").await.id;
    let (status, _) = plan.post(&format!("tickets/{failed}/retry")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_builder_acts_only_on_its_own_ticket() {
    let plan = Plan::building().await;
    let widget = plan.ticket("widget").await.workspace_id.unwrap();
    plan.link_pr("gadget", GADGET_PR).await;
    // Gadget's PR is no evidence that widget is built.
    let refusal = plan
        .complete(widget, "done", json!({ "prNumber": GADGET_PR }))
        .await;
    assert!(refusal.is_some());
    assert_eq!(plan.status_of("widget").await, "build");

    // Another terminal's token doesn't open this one's step.
    let gadget = plan.ticket("gadget").await.workspace_id.unwrap();
    let mut forged = plan.mcp.terminal_of(&widget.to_string());
    forged[1].1 = format!("ws-claude:{gadget}");
    let tools = plan.mcp.list_tools(&forged).await;
    assert!(
        !tools.iter().any(|t| t == "factory_complete_step"),
        "{tools:?}"
    );

    assert_eq!(plan.complete(widget, "failed", json!({})).await, None);
    assert_eq!(plan.status_of("widget").await, "failed");
    assert_eq!(plan.status_of("gadget").await, "build");
    let tools = plan
        .mcp
        .list_tools(&plan.mcp.terminal_of(&gadget.to_string()))
        .await;
    assert!(
        tools.iter().any(|t| t == "factory_complete_step"),
        "{tools:?}"
    );
}

/// Queues a run on `line` for an issue of `acme/r0`, with a ticket in each of
/// `repos`.
async fn queue_in(api: &Api, line: &FactoryLine, number: i32, repos: &[Uuid]) -> Uuid {
    let more: Vec<NewTicket> = repos[1..]
        .iter()
        .map(|repo_id| NewTicket {
            repo_id: *repo_id,
            criteria: vec!["It works".into()],
            repo_private: None,
        })
        .collect();
    let url = format!("https://github.com/acme/r0/issues/{number}");
    enqueue(
        api.db(),
        &NewRun {
            repo_id: repos[0],
            source_kind: "github_issue",
            source_number: Some(number),
            source_title: "Ticket",
            source_body: "Do the thing.",
            source_url: Some(&url),
            source_key: None,
            priority: 0,
            line,
            repo_private: None,
            fed: None,
            shaping_run_id: None,
            accepted: None,
            more_tickets: &more,
        },
    )
    .await
    .unwrap()
    .unwrap()
    .id
}

#[tokio::test]
async fn a_lines_limit_admits_that_many_runs_however_many_repos_each_has() {
    // Two runs of two repos on a line of two, then two that fill the factory.
    for (repos, limit) in [(2, 2), (MAX_FACTORY_IN_FLIGHT as usize / 2, 3)] {
        let mut api = Api::new().await;
        no_background_ticks(&mut api);
        let mut ids = Vec::new();
        for n in 0..repos {
            ids.push(add_repo_named(&api, &format!("r{n}")).await);
        }
        let lines = set_lines(&api, vec![line_json("main", &ids, "hold", limit)]).await;
        let first = queue_in(&api, &lines[0], 1, &ids).await;
        let second = queue_in(&api, &lines[0], 2, &ids).await;
        queue_in(&api, &lines[0], 3, &ids[..1]).await;
        let mut claimed = Vec::new();
        while let Some(run) = claim_next(api.db(), &lines).await.unwrap() {
            claimed.push(run.id);
        }
        assert_eq!(claimed, [first, second], "{repos} repos, limit {limit}");
    }
}

#[tokio::test]
async fn the_factorys_limit_counts_tickets_and_a_lines_counts_runs() {
    let mut api = Api::new().await;
    let _root = offline_workspaces(&mut api);
    no_background_ticks(&mut api);
    let mut repos = Vec::new();
    for n in 0..9 {
        repos.push(add_repo_named(&api, &format!("r{n}")).await);
    }
    let line = set_lines(&api, vec![line_json("main", &repos, "hold", 3)])
        .await
        .remove(0);
    assert!(repos.len() * 2 > MAX_FACTORY_IN_FLIGHT as usize);
    let first = queue_in(&api, &line, 1, &repos).await;
    let second = queue_in(&api, &line, 2, &repos).await;
    let small = queue_in(&api, &line, 3, &repos[..1]).await;
    tick(&api.state).await.unwrap();
    let mut statuses = Vec::new();
    for id in [first, second, small] {
        statuses.push(run(&api, id).await.status);
    }
    // The second has no room, and the third doesn't jump ahead of it.
    assert_eq!(statuses, ["building", "queued", "queued"]);
}

#[tokio::test]
async fn a_run_with_one_ticket_has_nothing_to_retry() {
    let mut api = Api::new().await;
    let _root = offline_workspaces(&mut api);
    no_background_ticks(&mut api);
    let repo = add_repo_named(&api, "widget").await;
    let queued = crate::factory::queue(&api, repo, 7).await;
    tick_to_build(&api, queued.id).await;
    sqlx::query(
        "WITH run AS (UPDATE factory_runs SET status = 'failed')
         UPDATE factory_tickets SET status = 'failed'",
    )
    .execute(api.db())
    .await
    .unwrap();
    let path = format!(
        "/api/factory/runs/{}/tickets/{}/retry",
        queued.id, queued.ticket.id
    );
    let (status, body) = api.call("POST", &path, None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

#[tokio::test]
async fn a_build_that_cant_start_fails_only_its_own_ticket() {
    let plan = Plan::planned().await;
    // Its repo can't be built the way it asks to be.
    sqlx::query("UPDATE repos SET min_builder_isolation = 'container' WHERE repo = 'widget'")
        .execute(plan.db())
        .await
        .unwrap();
    plan.tick().await;
    plan.hold_build("gadget").await;
    let widget = plan.ticket("widget").await;
    assert_eq!(widget.status, "failed");
    assert!(widget.error.unwrap().contains("container"));
    assert_eq!(plan.status_of("gadget").await, "build");
    let run = plan.run().await;
    assert_eq!((run.status.as_str(), run.error), ("building", None));
}

#[tokio::test]
async fn a_pause_outlasts_the_last_build_and_holds_what_ships() {
    let plan = Plan::building().await;
    plan.ship("widget", WIDGET_PR).await;
    let (status, body) = plan.post("pause").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    plan.fail("gadget").await;
    let run = plan.run().await;
    assert_eq!(run.status, "pr_open");
    assert!(run.paused_at.is_some());

    // The closed PR would be asked about, and the answer refused.
    sqlx::query("UPDATE workspace_repo_pr SET pr_state = 'closed'")
        .execute(plan.db())
        .await
        .unwrap();
    plan.tick().await;
    assert_eq!(plan.status_of("widget").await, "pr_open");
    assert!(plan.open_requests().await.is_empty());

    let (status, body) = plan.post("resume").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(plan.run().await.paused_at.is_none());
    // With only a PR left, there is nothing a new pause could hold.
    let (status, body) = plan.post("pause").await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    plan.closed_request().await;
}

#[tokio::test]
async fn the_runs_end_lifts_its_pause() {
    let plan = Plan::building().await;
    plan.post("pause").await;
    for repo in ["widget", "gadget"] {
        plan.fail(repo).await;
    }
    let run = plan.run().await;
    assert_eq!(run.status, "failed");
    assert!(run.paused_at.is_none());
}

#[tokio::test]
async fn findings_the_user_reads_number_criteria_as_the_run_page_does() {
    let plan = Plan::building().await;
    std::fs::write(
        plan._claude.path().join("answer.jsonl"),
        lines(&[result_line(json!({ "structured_output": {
            "verdict": "fix",
            "needsHuman": true,
            "needsHumanReason": "It is unclear.",
            "findings": [{ "kind": "unmet", "criterion": 1, "location": null,
                           "detail": "No refund." }],
            "criteria": [{ "n": 1, "met": false, "evidence": "none" }],
        } }))]),
    )
    .unwrap();
    plan.link_pr("gadget", GADGET_PR).await;
    let gadget = plan.ticket("gadget").await.workspace_id.unwrap();
    assert_eq!(plan.complete(gadget, "done", json!({})).await, None);
    plan.tick().await;
    let request = until_run(plan.api(), plan.run_id, "the findings", || async {
        plan.open_requests().await.into_iter().next()
    })
    .await;
    // The gadget's only criterion is the plan's second.
    let request = request.to_string();
    assert!(request.contains("(criterion 2): No refund."), "{request}");
}

#[tokio::test]
async fn a_first_ticket_built_again_shares_nothing_with_its_old_build() {
    let plan = Plan::building().await;
    let old = plan.ticket("widget").await;
    let old_branch = plan.branch("widget").await;
    plan.fail("widget").await;
    // Frees the workspace's name, while its branch may still be on GitHub.
    sqlx::query("UPDATE workspaces SET status = 'archived' WHERE id = $1")
        .bind(old.workspace_id)
        .execute(plan.db())
        .await
        .unwrap();
    let (status, body) = plan.retry(old.id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // The gadget's builder was told its criterion is the plan's second.
    let run = plan.run().await;
    let gadget = plan.ticket("gadget").await.id;
    assert_eq!(run.criteria_before(gadget), 1);
    assert_eq!(run.criteria_before(plan.ticket("widget").await.id), 0);
    plan.tick().await;
    plan.hold_build("widget").await;
    let new = plan.ticket("widget").await;
    assert_ne!(plan.branch("widget").await, old_branch);

    let key = async |ticket: Uuid| {
        let run = get_ticket_run(plan.db(), ticket).await.unwrap();
        run.unwrap().build_key()
    };
    let (before, after) = (key(old.id).await, key(new.id).await);
    // The published ref is named by the key alone, as these are.
    assert_eq!((before, after), (plan.run_id, new.id));
    assert_ne!(container_name(before), container_name(after));
    let state = &plan.api().state;
    assert_ne!(
        quarantine_repo(state, before),
        quarantine_repo(state, after)
    );
    for (key, ticket) in [(before, old.id), (after, new.id)] {
        let found = ticket_of_build(plan.db(), key).await.unwrap();
        assert_eq!(found, Some(ticket));
    }
}

#[tokio::test]
async fn a_closed_pr_is_queued_again_in_the_same_run() {
    let plan = Plan::building().await;
    let gadget = plan.ticket("gadget").await;
    plan.ship("widget", WIDGET_PR).await;
    let old = plan.ticket("widget").await.id;
    let request = plan.close(WIDGET_PR).await;
    let (status, body) = plan.answer(&request, "Queue it again").await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM factory_runs")
        .fetch_one(plan.db())
        .await
        .unwrap();
    assert_eq!(runs, 1);
    let run = plan.run().await;
    assert_eq!(run.status, "building");
    let replaced: Vec<Uuid> = run
        .tickets
        .iter()
        .filter(|t| t.replaced)
        .map(|t| t.id)
        .collect();
    assert_eq!(replaced, [old]);
    assert_eq!(plan.status_of("widget").await, "build_queued");
    let sibling = plan.ticket("gadget").await;
    assert_eq!(
        (sibling.id, sibling.status.as_str(), sibling.workspace_id),
        (gadget.id, "build", gadget.workspace_id)
    );
}

/// Adds a building run with `count` tickets to the factory.
pub(crate) async fn fill_factory(db: &PgPool, count: u32) {
    sqlx::query(
        "WITH repo AS (
            INSERT INTO repos (name, owner, repo, clone_url, primary_clone_path)
            SELECT 'f' || n, 'acme', 'f' || n, 'git@github.com:acme/f' || n || '.git', '/tmp/f' || n
            FROM generate_series(1, $1) n RETURNING id),
         run AS (
            INSERT INTO factory_runs
                (repo_id, source_kind, source_number, source_title, source_body, source_url,
                 position, status, stage)
            SELECT id, 'github_issue', 99, 't', 'b', 'u', 99, 'building', 'gate_a'
            FROM repo LIMIT 1 RETURNING id)
         INSERT INTO factory_tickets (run_id, repo_id, position)
         SELECT run.id, repo.id, row_number() OVER () - 1 FROM run, repo",
    )
    .bind(count as i32)
    .execute(db)
    .await
    .unwrap();
}

#[tokio::test]
async fn a_full_factory_refuses_a_retry_and_says_so_on_the_ticket() {
    let plan = Plan::building().await;
    plan.ship("widget", WIDGET_PR).await;
    let closed = plan.close(WIDGET_PR).await;
    // The gadget is still being built, so this takes every place left.
    fill_factory(plan.db(), MAX_FACTORY_IN_FLIGHT - 1).await;
    let (_, body) = plan.answer(&closed, "Queue it again").await;
    assert!(body.to_string().contains("as much as it can"), "{body}");
    let widget = plan.ticket("widget").await;
    assert_eq!(widget.status, "closed");
    let error = widget.error.unwrap();
    assert!(
        error.starts_with("Couldn't queue the ticket again"),
        "{error}"
    );
    assert_eq!(plan.run().await.error, None);

    let (status, body) = plan.retry(widget.id).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // The run says why it failed, not why the closed ticket wasn't queued.
    plan.fail("gadget").await;
    let run = plan.run().await;
    let gadget = plan.ticket("gadget").await;
    assert_eq!((run.status.as_str(), &run.error), ("failed", &gadget.error));
    assert!(run.error.is_some());
    sqlx::query(
        "UPDATE factory_tickets SET status = 'failed'
         WHERE id = (SELECT id FROM factory_tickets WHERE run_id <> $1 LIMIT 1)",
    )
    .bind(plan.run_id)
    .execute(plan.db())
    .await
    .unwrap();
    let (status, body) = plan.retry(widget.id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn a_cancelled_run_or_one_whose_planning_failed_has_nothing_to_retry() {
    let plan = Plan::building().await;
    plan.fail("widget").await;
    let failed = plan.ticket("widget").await.id;
    plan.post("cancel").await;
    let (status, body) = plan.retry(failed).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(plan.run().await.status, "cancelled");

    let plan = Plan::accepted().await;
    plan.tick().await;
    assert!(
        fail_run(plan.db(), plan.run_id, "the planner gave up")
            .await
            .unwrap()
    );
    let failed = plan.ticket("widget").await;
    assert_eq!(failed.status, "failed");
    let (status, body) = plan.retry(failed.id).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(plan.run().await.status, "failed");
}

#[tokio::test]
async fn each_builder_recalls_only_when_its_own_repo_is_private() {
    let plan = Plan::accepted().await;
    let visibility = async |repo: &str, private: Option<bool>| {
        sqlx::query("UPDATE factory_tickets SET repo_private = $2 WHERE id = $1")
            .bind(plan.ticket(repo).await.id)
            .bind(private)
            .execute(plan.db())
            .await
            .unwrap();
    };
    visibility("gadget", Some(false)).await;
    plan.tick().await;
    let planning = plan.run().await.planning_workspace_id.unwrap();
    assert!(
        !plan.has_recall(planning).await,
        "a public repo in the plan"
    );
    visibility("gadget", None).await;
    assert!(!plan.has_recall(planning).await, "one that may be public");
    assert_eq!(plan.complete(planning, "done", refined()).await, None);

    plan.tick().await;
    let widget = plan.hold_build("widget").await;
    let gadget = plan.hold_build("gadget").await;
    for shipping in [false, true] {
        if shipping {
            plan.ship("widget", WIDGET_PR).await;
            plan.ship("gadget", GADGET_PR).await;
        }
        for private in [Some(false), None] {
            visibility("gadget", private).await;
            assert!(plan.has_recall(widget).await, "shipping: {shipping}");
            assert!(!plan.has_recall(gadget).await, "shipping: {shipping}");
        }
    }
}

#[tokio::test]
async fn two_tickets_that_end_at_once_end_the_run() {
    let plan = Plan::building().await;
    let mut tx = plan.db().begin().await.unwrap();
    lock_run(&mut tx, plan.run_id).await.unwrap();
    let mut ends = Vec::new();
    for repo in ["widget", "gadget"] {
        let (pool, ticket) = (plan.db().clone(), plan.ticket(repo).await.id);
        ends.push(tokio::spawn(async move {
            fail_ticket(&pool, ticket, "it broke").await
        }));
    }
    until_waiting(plan.db(), 2).await;
    tx.commit().await.unwrap();
    for end in ends {
        assert!(end.await.unwrap().unwrap());
    }
    let run = plan.run().await;
    assert_eq!(run.status, "failed");
    assert!(run.finished_at.is_some());
}

#[tokio::test]
async fn two_retries_of_one_ticket_at_once_build_it_once() {
    let plan = Plan::building().await;
    plan.fail("widget").await;
    let failed = plan.ticket("widget").await.id;
    let mut tx = plan.db().begin().await.unwrap();
    lock_run(&mut tx, plan.run_id).await.unwrap();
    let mut retries = Vec::new();
    for _ in 0..2 {
        let state = plan.api().state.clone();
        retries.push(tokio::spawn(
            async move { retry_ticket(&state, failed).await },
        ));
    }
    until_waiting(plan.db(), 2).await;
    tx.commit().await.unwrap();
    let mut queued = 0;
    for retry in retries {
        queued += usize::from(retry.await.unwrap().is_ok());
    }
    assert_eq!(queued, 1);
    assert_eq!(plan.run().await.tickets.len(), 3);
}

#[tokio::test]
async fn a_note_reaches_each_builder_once_and_counts_when_all_have_it() {
    let plan = Plan::building().await;
    let widget = plan.ticket("widget").await.workspace_id.unwrap();
    let gadget = plan.ticket("gadget").await.workspace_id.unwrap();
    let sent = std::sync::Mutex::new(Vec::new());
    let note = async |text: &str, refuses: Option<Uuid>| {
        let send = |workspace, message: String| {
            let takes = Some(workspace) != refuses;
            if takes {
                sent.lock().unwrap().push((workspace, message));
            }
            std::future::ready(takes)
        };
        let state = &plan.api().state;
        add_note_with(state, plan.run_id, text, send).await.unwrap()
    };
    let unread = async || {
        let ids = unread_note_ids(plan.db(), plan.run_id).await;
        ids.unwrap().len()
    };

    assert_eq!(note("Use v2.", Some(gadget)).await, NoteOutcome::Saved);
    assert_eq!(unread().await, 1, "the gadget's builder hasn't had it");
    assert_eq!(note("Skip docs.", None).await, NoteOutcome::Delivered);
    assert_eq!(unread().await, 0);

    // A builder with a question open isn't sent notes, so it hasn't had this.
    sqlx::query(
        "INSERT INTO factory_requests (run_id, ticket_id, step_id, kind, title, purpose)
         SELECT run_id, ticket_id, id, 'question', 'q', 'question' FROM factory_steps
         WHERE workspace_id = $1 AND status = 'running'",
    )
    .bind(gadget)
    .execute(plan.db())
    .await
    .unwrap();
    assert_eq!(note("Hold on.", None).await, NoteOutcome::Saved);
    assert_eq!(unread().await, 1);
    let delivered: Vec<(Option<Uuid>, i64)> = sqlx::query_as(
        "SELECT e.ticket_id, count(*) FROM factory_events e JOIN factory_tickets t
             ON t.id = e.ticket_id
         WHERE e.kind = 'note_delivered' GROUP BY e.ticket_id, t.position ORDER BY t.position",
    )
    .fetch_all(plan.db())
    .await
    .unwrap();
    let (first, second) = (plan.ticket("widget").await, plan.ticket("gadget").await);
    assert_eq!(delivered, [(Some(first.id), 3), (Some(second.id), 1)]);

    let sent = sent.lock().unwrap();
    for workspace in [widget, gadget] {
        let got: String = sent
            .iter()
            .filter(|(to, _)| *to == workspace)
            .map(|(_, message)| message.as_str())
            .collect();
        for text in ["Use v2.", "Skip docs."] {
            assert_eq!(got.matches(text).count(), 1, "{got}");
        }
    }
}

#[tokio::test]
async fn a_cancel_drops_the_shipping_stream_and_leaves_a_merged_ticket_merged() {
    let plan = Plan::building().await;
    plan.ship("widget", WIDGET_PR).await;
    plan.ship("gadget", GADGET_PR).await;
    plan.merge(WIDGET_PR).await;
    plan.tick_until("widget", "merged").await;
    let (status, body) = plan.post("cancel").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(plan.run().await.status, "cancelled");
    assert_eq!(plan.status_of("widget").await, "merged");
    assert_eq!(plan.status_of("gadget").await, "cancelled");
    let stream: String = sqlx::query_scalar(
        "SELECT s.status::text FROM work_streams s JOIN factory_tickets t
             ON t.work_stream_id = s.id
         WHERE t.id = $1",
    )
    .bind(plan.ticket("gadget").await.id)
    .fetch_one(plan.db())
    .await
    .unwrap();
    assert_eq!(stream, "dropped");
}

#[tokio::test]
async fn a_request_about_a_run_in_two_repos_holds_up_both_tickets() {
    let plan = Plan::building().await;
    sqlx::query(
        "INSERT INTO factory_requests (run_id, kind, title, purpose)
         VALUES ($1, 'escalation', 't', 'gate')",
    )
    .bind(plan.run_id)
    .execute(plan.db())
    .await
    .unwrap();
    assert_eq!(plan.open_requests().await[0]["holdsUp"], 2);
}

#[tokio::test]
async fn the_list_names_the_request_that_has_waited_longest() {
    let plan = Plan::building().await;
    for (repo, purpose, minutes) in [("widget", "question", 1), ("gadget", "blocked", 5)] {
        sqlx::query(
            "INSERT INTO factory_requests (run_id, ticket_id, kind, title, purpose, created_at)
             VALUES ($1, $2, 'question', 't', $3, now() - make_interval(mins => $4))",
        )
        .bind(plan.run_id)
        .bind(plan.ticket(repo).await.id)
        .bind(purpose)
        .bind(minutes)
        .execute(plan.db())
        .await
        .unwrap();
    }
    let (_, body) = plan.api().get("/api/factory/runs").await;
    assert_eq!(body["runs"][0]["openRequestPurpose"], "blocked", "{body}");

    let read = call_factory_tool(
        plan.api(),
        "factory_run_status",
        json!({ "runId": plan.run_id }),
    )
    .await
    .unwrap();
    assert_eq!(read["where"], "building 2 tickets: see tickets", "{read}");
    assert!(read.to_string().contains("(and 1 more repo)"), "{read}");
}
