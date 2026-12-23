//! A run with several tickets: an accepted plan for two repos, planned once,
//! then built, reviewed and shipped a ticket at a time.

use axum::http::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;
use yarvis_server::factory_lines::MAX_FACTORY_IN_FLIGHT;
use yarvis_server::features::factory::engine::tick;
use yarvis_server::features::factory::store::{
    FactoryRun, NewRun, NewTicket, TicketSummary, enqueue,
};

use crate::agent_runs::{fake_claude, lines, result_line};
use crate::common::features::Api;
use crate::common::until;
use crate::factory::{
    add_repo_named, line_json, no_background_ticks, run, set_lines, tick_to_build, until_run,
};
use crate::factory_pr_review::{Forge, HEAD};
use crate::factory_shaping::shaping_on;
use crate::factory_steps::call_factory_tool;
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
                r#"cat > /dev/null; cat "{}/answer.jsonl""#,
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

    // Its own wording doesn't replace what the user accepted.
    assert_eq!(plan.complete(planning, "done", refined()).await, None);
    let run = plan.run().await;
    assert_eq!(run.gate_a_passed_by.as_deref(), Some("user"));
    assert_eq!(run.stage.as_deref(), Some("build_queued"));

    plan.tick().await;
    let widget = plan.hold_build("widget").await;
    let gadget = plan.hold_build("gadget").await;
    assert_ne!(widget, gadget);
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
    let queue = async |number: i32, repos: &[Uuid]| {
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
                line: &line,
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
    };
    assert!(repos.len() * 2 > MAX_FACTORY_IN_FLIGHT as usize);
    let first = queue(1, &repos).await;
    let second = queue(2, &repos).await;
    let small = queue(3, &repos[..1]).await;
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
