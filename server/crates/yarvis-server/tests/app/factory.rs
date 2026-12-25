//! Tests for the factory's queue, engine and routes. Most queue through the
//! store; the enqueue route's own tests answer GitHub with the fake in
//! `github.rs`.

use axum::http::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;
use yarvis_server::auth::Scope;
use yarvis_server::factory_lines::FactoryLine;
use yarvis_server::factory_lines::{MAX_FACTORY_IN_FLIGHT, WARN_MAX_IN_FLIGHT};
use yarvis_server::features::attention::service::{AttentionStatus, ListAttention, list_attention};
use yarvis_server::features::factory::config::{
    FactoryConfig, get_factory_config, save_factory_config,
};
use yarvis_server::features::factory::engine::tick;
use yarvis_server::features::factory::queue::{
    QueueDescription, QueueError, QueueTicket, queue_description, queue_ticket,
};
use yarvis_server::features::factory::report::{CompleteInput, complete_step};
use yarvis_server::features::factory::retro::gather_retro;
use yarvis_server::features::factory::steps::{StepOutcome, bound_step};
use yarvis_server::features::factory::store::{FactoryRun, NewRun, enqueue, get_run};
use yarvis_server::features::factory::turn_end::on_turn_end;
use yarvis_server::harness::{AgentHarness, HarnessKind};

use crate::common::features::{Api, clone_path};
use crate::common::{until, until_or_explain};
use crate::factory_steps::{call_factory_tool, fenced};
use crate::github::{json_reply, setup};
use crate::issues::offline_workspaces;

/// Turns off the tick a route starts in the background, so a test's own
/// `tick` is the only one claiming runs.
pub(crate) fn no_background_ticks(api: &mut Api) {
    api.state.instance.background_workers = false;
}

/// [`until`] for something a factory run does. A timeout says where the run
/// stood, since the engine logs its errors rather than failing the test.
pub(crate) async fn until_run<T, F, Fut>(api: &Api, run_id: Uuid, what: &str, check: F) -> T
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Option<T>>,
{
    until_or_explain(what, check, async || {
        let state: Value = sqlx::query_scalar(
            "SELECT jsonb_build_object(
                'run', (SELECT jsonb_build_object('status', status, 'stage', stage, 'error', error)
                        FROM factory_runs WHERE id = $1),
                'tickets', (SELECT jsonb_agg(jsonb_build_object('status', t.status,
                                                                'error', t.error)
                                             ORDER BY t.position)
                            FROM factory_tickets t WHERE t.run_id = $1),
                'latestStep', (SELECT jsonb_build_object('kind', kind, 'status', status,
                                                         'summary', summary)
                               FROM factory_steps WHERE run_id = $1
                               ORDER BY created_at DESC, id DESC LIMIT 1),
                'latestReview', (SELECT jsonb_build_object('verdict', r.verdict, 'error', r.error,
                                                           'agentRun', a.status,
                                                           'agentRunError', a.error)
                                 FROM (SELECT verdict, error, agent_run_id, created_at
                                       FROM factory_criteria_reviews WHERE run_id = $1
                                       UNION ALL
                                       SELECT verdict, error, agent_run_id, created_at
                                       FROM factory_pr_reviews WHERE run_id = $1) r
                                 LEFT JOIN agent_runs a ON a.id = r.agent_run_id
                                 ORDER BY r.created_at DESC LIMIT 1),
                'openRequests', (SELECT jsonb_agg(jsonb_build_object('purpose', purpose,
                                                                     'title', title, 'body', body))
                                 FROM factory_requests WHERE run_id = $1 AND status = 'open'))",
        )
        .bind(run_id)
        .fetch_one(api.db())
        .await
        .unwrap_or_else(|e| json!(format!("unknown: {e}")));
        format!("; the run is at {state:#}")
    })
    .await
}

pub(crate) async fn add_repo(api: &Api) -> Uuid {
    add_repo_named(api, "widget").await
}

pub(crate) async fn add_repo_named(api: &Api, name: &str) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO repos (name, owner, repo, clone_url, primary_clone_path)
         VALUES ($1, 'acme', $1, 'git@github.com:acme/' || $1 || '.git', $2)
         RETURNING id",
    )
    .bind(name)
    .bind(clone_path(api.db(), name))
    .fetch_one(api.db())
    .await
    .unwrap()
}

/// A line as Settings sends it.
pub(crate) fn line_json(id: &str, repos: &[Uuid], mode: &str, limit: u32) -> Value {
    json!({
        "id": id,
        "name": format!("Line {id}"),
        "priority": "normal",
        "repos": repos,
        "harness": "claude",
        "merge": "ask",
        "inFlight": { "limit": limit, "mode": mode },
        // The checker has tests of its own; here it would start a real claude.
        "criteriaReview": "skip",
        "finalCheck": "skip",
    })
}

/// Saves `lines` through the core command, as Settings does, and returns them.
pub(crate) async fn set_lines(api: &Api, lines: Vec<Value>) -> Vec<FactoryLine> {
    let (status, body) = api
        .core("set_factory_lines", json!({ "lines": lines }))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // An empty list is stored as unset, which the view sends as null.
    serde_json::from_value::<Option<Vec<FactoryLine>>>(body["factoryLines"].clone())
        .unwrap()
        .unwrap_or_default()
}

/// One line, `main`, holding at one build, for tests about something else.
async fn one_line(api: &Api, repo: Uuid) -> FactoryLine {
    set_lines(api, vec![line_json("main", &[repo], "hold", 1)])
        .await
        .remove(0)
}

pub(crate) async fn queue(api: &Api, repo_id: Uuid, number: i32) -> FactoryRun {
    queue_at(api, repo_id, number, 0).await
}

/// Queues on the `main` line, saving it first when it isn't there yet.
async fn queue_at(api: &Api, repo_id: Uuid, number: i32, priority: i32) -> FactoryRun {
    let saved = api
        .state
        .settings
        .snapshot()
        .factory_lines
        .unwrap_or_default();
    let line = match saved.into_iter().find(|l| l.id == "main") {
        Some(line) => line,
        None => one_line(api, repo_id).await,
    };
    queue_on(api, &line, repo_id, number, priority).await
}

async fn queue_on(
    api: &Api,
    line: &FactoryLine,
    repo_id: Uuid,
    number: i32,
    priority: i32,
) -> FactoryRun {
    enqueue(
        api.db(),
        &NewRun {
            repo_id,
            source_kind: "github_issue",
            source_number: Some(number),
            source_title: &format!("Ticket {number}"),
            source_body: "Do the thing.",
            source_url: Some(&format!("https://github.com/acme/widget/issues/{number}")),
            source_key: None,
            priority,
            line,
            repo_private: None,
            fed: None,
            shaping_run_id: None,
            accepted: None,
            more_tickets: &[],
        },
    )
    .await
    .unwrap()
    .expect("queued")
}

pub(crate) async fn run(api: &Api, id: Uuid) -> FactoryRun {
    get_run(api.db(), id).await.unwrap().unwrap()
}

/// Reports the run's live refine step with `data`, through the same code the
/// planner's MCP call reaches.
pub(crate) async fn report_refine(api: &Api, run_id: Uuid, data: Value) -> Value {
    let planning = run(api, run_id)
        .await
        .planning_workspace_id
        .expect("a planning workspace");
    let key = format!("ws-claude:{planning}");
    let step = bound_step(api.db(), &key)
        .await
        .unwrap()
        .expect("a live refine step");
    complete_step(
        &api.state,
        step,
        &key,
        CompleteInput {
            outcome: StepOutcome::Done,
            summary: "Wrote the criteria.".into(),
            data: Some(data),
        },
    )
    .await
    .unwrap()
}

/// Ticks a queued run through refine to its build, with one criterion and
/// the line's default auto gate, and returns the build's workspace.
pub(crate) async fn tick_to_build(api: &Api, run_id: Uuid) -> Uuid {
    tick(&api.state).await.unwrap();
    tick_to_build_from_refine(api, run_id).await
}

/// [`tick_to_build`] for a run whose refine has already started.
async fn tick_to_build_from_refine(api: &Api, run_id: Uuid) -> Uuid {
    report_refine(
        api,
        run_id,
        json!({ "verdict": "complete", "criteria": ["It works"] }),
    )
    .await;
    tick(&api.state).await.unwrap();
    // Without `no_background_ticks`, the report's own tick may be the one
    // that starts the build.
    until("the build's workspace", || async {
        run(api, run_id).await.ticket.workspace_id
    })
    .await
}

async fn pending_brief(api: &Api, workspace_id: Uuid) -> String {
    sqlx::query_scalar("SELECT pending_issue_prompt FROM workspaces WHERE id = $1")
        .bind(workspace_id)
        .fetch_one(api.db())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_ticket_can_only_be_queued_once_while_live() {
    let api = Api::new().await;
    let repo = add_repo(&api).await;
    let line = one_line(&api, repo).await;
    queue(&api, repo, 1).await;
    let again = enqueue(
        api.db(),
        &NewRun {
            repo_id: repo,
            source_kind: "github_issue",
            source_number: Some(1),
            source_title: "Ticket 1",
            source_body: "",
            source_url: Some("https://github.com/acme/widget/issues/1"),
            source_key: None,
            priority: 0,
            line: &line,
            repo_private: None,
            fed: None,
            shaping_run_id: None,
            accepted: None,
            more_tickets: &[],
        },
    )
    .await
    .unwrap();
    assert!(again.is_none());
}

#[tokio::test]
async fn a_tick_starts_only_as_many_builds_as_the_limit() {
    let mut api = Api::new().await;
    let _root = offline_workspaces(&mut api);
    let repo = add_repo(&api).await;
    let first = queue(&api, repo, 1).await;
    let second = queue(&api, repo, 2).await;

    let summary = tick(&api.state).await.unwrap();
    assert_eq!(summary.started, 1);
    let refining = run(&api, first.id).await;
    assert_eq!(refining.status, "building");
    assert_eq!(refining.stage.as_deref(), Some("refine"));
    assert_eq!(refining.ticket.workspace_id, None);
    let planner = pending_brief(&api, refining.planning_workspace_id.unwrap()).await;
    assert!(planner.contains("Ticket 1"));
    assert!(planner.contains("You are the planner"));
    assert!(planner.contains("3 question round(s)"));
    assert_eq!(run(&api, second.id).await.status, "queued");

    // Refining holds the line's one slot, and so does the build after it.
    let workspace_id = tick_to_build_from_refine(&api, first.id).await;
    assert_eq!(run(&api, second.id).await.status, "queued");
    let brief = pending_brief(&api, workspace_id).await;
    assert!(brief.contains("Ticket 1"));
    assert!(brief.contains("Closes #1"));
    assert!(brief.contains("link_pull_request"));
    assert!(brief.contains("## The acceptance criteria"));
    assert!(brief.contains("1. It works"));
}

#[tokio::test]
async fn a_paused_factory_starts_nothing() {
    let mut api = Api::new().await;
    let _root = offline_workspaces(&mut api);
    let repo = add_repo(&api).await;
    let queued = queue(&api, repo, 1).await;
    save_factory_config(
        &api.state,
        FactoryConfig {
            paused: true,
            ..FactoryConfig::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(tick(&api.state).await.unwrap().started, 0);
    assert_eq!(run(&api, queued.id).await.status, "queued");
}

#[tokio::test]
async fn a_linked_pr_finishes_the_build_and_sends_it_to_review() {
    let mut api = Api::new().await;
    no_background_ticks(&mut api);
    let _root = offline_workspaces(&mut api);
    let repo = add_repo(&api).await;
    let queued = queue(&api, repo, 3).await;
    let workspace_id = tick_to_build(&api, queued.id).await;

    sqlx::query(
        "INSERT INTO workspace_repo_pr (workspace_repo_id, pr_number, pr_url)
         SELECT id, 41, 'https://github.com/acme/widget/pull/41'
         FROM workspace_repos WHERE workspace_id = $1",
    )
    .bind(workspace_id)
    .execute(api.db())
    .await
    .unwrap();
    // The PR settles the build only once the session ends a turn without
    // reporting the build itself.
    on_turn_end(&api.state, &format!("ws-claude:{workspace_id}"))
        .await
        .unwrap();

    let summary = tick(&api.state).await.unwrap();
    assert_eq!(summary.built, 1);
    let built = run(&api, queued.id).await;
    assert_eq!(built.status, "building");
    assert_eq!(built.stage.as_deref(), Some("pr_review"));
    assert_eq!(built.ticket.pr_number, Some(41));

    // The PR-ready bell waits for the review to pass.
    let items = list_attention(
        api.db(),
        &ListAttention {
            status: Some(AttentionStatus::Pending),
            ..ListAttention::default()
        },
    )
    .await
    .unwrap();
    assert!(
        !items
            .iter()
            .any(|i| i.title.starts_with("Factory PR ready")),
        "{items:?}"
    );
}

#[tokio::test]
async fn the_list_route_shows_live_runs_in_queue_order() {
    let api = Api::new().await;
    let repo = add_repo(&api).await;
    let first = queue(&api, repo, 1).await;
    let second = queue(&api, repo, 2).await;

    let (status, body) = api
        .call(
            "POST",
            &format!("/api/factory/runs/{}/move", second.id),
            Some(json!({ "direction": "up" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["moved"], true);

    let (status, body) = api.call("GET", "/api/factory/runs", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let ids: Vec<&str> = body["runs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, [second.id.to_string(), first.id.to_string()]);
    // The ticket body is copied for the builder, not sent to clients.
    assert!(body["runs"][0].get("sourceBody").is_none());
}

#[tokio::test]
async fn a_queued_run_can_be_cancelled_once() {
    let api = Api::new().await;
    let repo = add_repo(&api).await;
    let queued = queue(&api, repo, 1).await;
    let path = format!("/api/factory/runs/{}/cancel", queued.id);
    let (status, _) = api.call("POST", &path, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(run(&api, queued.id).await.status, "cancelled");
    let (status, _) = api.call("POST", &path, None).await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (status, body) = api
        .call("GET", &format!("/api/factory/runs/{}", queued.id), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    let kinds: Vec<&str> = body["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["queued", "cancelled"]);
}

#[tokio::test]
async fn the_config_defaults_to_running_with_a_two_hour_limit() {
    let api = Api::new().await;
    assert_eq!(
        get_factory_config(&api.state).await.unwrap(),
        FactoryConfig {
            paused: false,
            build_timeout_minutes: 120,
        }
    );
    let (status, body) = api
        .call(
            "PUT",
            "/api/factory/config",
            Some(json!({ "paused": true, "buildTimeoutMinutes": 60 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        get_factory_config(&api.state).await.unwrap(),
        FactoryConfig {
            paused: true,
            build_timeout_minutes: 60,
        }
    );
}

#[tokio::test]
async fn enqueueing_refuses_a_bad_issue_number() {
    let api = Api::new().await;
    let repo = add_repo(&api).await;
    one_line(&api, repo).await;
    let (status, _) = api
        .call(
            "POST",
            "/api/factory/runs",
            Some(json!({ "lineId": "main", "repoId": repo.to_string(), "number": 0 })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn the_config_refuses_a_time_limit_under_five_minutes() {
    let api = Api::new().await;
    let (status, _) = api
        .call(
            "PUT",
            "/api/factory/config",
            Some(json!({ "paused": false, "buildTimeoutMinutes": 1 })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        get_factory_config(&api.state).await.unwrap(),
        FactoryConfig::default()
    );
}

/// The issue GitHub's REST API returns, for the fake to answer with.
pub(crate) fn issue_json(number: i64, state: &str) -> serde_json::Value {
    json!({
        "number": number,
        "title": "Add the Devices page to the README",
        "body": "The table is missing a row.",
        "state": state,
        "html_url": format!("https://github.com/acme/widget/issues/{number}"),
        "user": { "login": "someone" },
        "labels": [],
        "comments": 0,
        "created_at": "2026-12-01T00:00:00Z",
        "updated_at": "2026-12-01T00:00:00Z"
    })
}

#[tokio::test]
async fn queueing_an_issue_copies_it_and_refuses_it_twice() {
    let (mut api, fake) = setup(Some("ghp_test")).await;
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    set_lines(
        &api,
        vec![json!({
            "id": "main",
            "name": "Main",
            "priority": "high",
            "repos": [repo],
            "harness": "claude",
            "merge": "ask",
            "inFlight": { "limit": 1, "mode": "hold" }
        })],
    )
    .await;
    fake.answer(|seen| match seen.path.as_str() {
        "/repos/acme/widget" => json_reply(200, &json!({ "private": true })),
        "/repos/acme/widget/issues/5" => json_reply(200, &issue_json(5, "open")),
        "/repos/acme/widget/issues/5/comments" => json_reply(200, &json!([])),
        _ => json_reply(500, &json!({ "message": "use REST" })),
    });
    let body = json!({ "lineId": "main", "repoId": repo.to_string(), "number": 5 });

    let (status, reply) = api
        .call("POST", "/api/factory/runs", Some(body.clone()))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let id: Uuid = reply["run"]["id"].as_str().unwrap().parse().unwrap();
    let queued = run(&api, id).await;
    assert_eq!(queued.status, "queued");
    assert_eq!(queued.source_title, "Add the Devices page to the README");
    assert_eq!(queued.source_body, "The table is missing a row.");
    assert_eq!(
        queued.source_url.as_deref(),
        Some("https://github.com/acme/widget/issues/5")
    );
    assert_eq!(queued.line_id.as_deref(), Some("main"));
    assert_eq!(queued.line_name.as_deref(), Some("Main"));
    // A high line's run outranks the normal default.
    assert_eq!(queued.priority, 1);
    assert_eq!(repo_private(&api, id).await, Some(true));

    let (status, _) = api.call("POST", "/api/factory/runs", Some(body)).await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn the_assistant_queues_an_issue_by_repo_name_once() {
    let (mut api, fake) = setup(Some("ghp_test")).await;
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    // Known to Yarvis, but not on the line.
    add_repo_named(&api, "gadget").await;
    one_line(&api, repo).await;
    fake.answer(|seen| match seen.path.as_str() {
        "/repos/acme/widget" => json_reply(200, &json!({ "private": true })),
        "/repos/acme/widget/issues/5" => json_reply(200, &issue_json(5, "open")),
        "/repos/acme/widget/issues/5/comments" => json_reply(200, &json!([])),
        _ => json_reply(500, &json!({ "message": "use REST" })),
    });
    let enqueue = |repo: &str, number: i64| {
        let api = &api;
        let input = json!({ "lineId": "main", "repo": repo, "number": number });
        async move { call_factory_tool(api, "factory_enqueue", input).await }
    };

    let queued = enqueue("Acme/Widget", 5).await.unwrap();
    assert_eq!(queued["queued"]["ticket"], "acme/widget#5", "{queued}");
    assert_eq!(queued["queued"]["status"], "queued");
    let again = enqueue("acme/widget", 5).await.unwrap();
    assert!(
        again["error"].as_str().unwrap().contains("already"),
        "{again}"
    );

    let off_line = enqueue("acme/gadget", 5).await.unwrap();
    assert_eq!(
        off_line["error"],
        "acme/gadget isn't one of line main's repos"
    );
    let bad_name = enqueue("gadget", 5).await.unwrap();
    assert!(bad_name["error"].as_str().unwrap().contains("owner/name"));
    let too_big = enqueue("acme/widget", i64::from(i32::MAX) + 1)
        .await
        .unwrap_err();
    assert!(too_big.to_string().contains("2147483647"), "{too_big}");
}

async fn repo_private(api: &Api, run_id: Uuid) -> Option<bool> {
    sqlx::query_scalar("SELECT repo_private FROM factory_tickets WHERE run_id = $1")
        .bind(run_id)
        .fetch_one(api.db())
        .await
        .unwrap()
}

#[tokio::test]
async fn queueing_leaves_visibility_unknown_when_github_wont_say() {
    let (mut api, fake) = setup(Some("ghp_test")).await;
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    one_line(&api, repo).await;
    fake.answer(|seen| match seen.path.as_str() {
        "/repos/acme/widget/issues/5" => json_reply(200, &issue_json(5, "open")),
        "/repos/acme/widget/issues/5/comments" => json_reply(200, &json!([])),
        _ => json_reply(500, &json!({ "message": "down" })),
    });
    let body = json!({ "lineId": "main", "repoId": repo.to_string(), "number": 5 });
    let (status, reply) = api.call("POST", "/api/factory/runs", Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let id: Uuid = reply["run"]["id"].as_str().unwrap().parse().unwrap();
    assert_eq!(repo_private(&api, id).await, None);
}

#[tokio::test]
async fn queueing_refuses_a_closed_issue() {
    let (mut api, fake) = setup(Some("ghp_test")).await;
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    one_line(&api, repo).await;
    fake.answer(|seen| match seen.path.as_str() {
        "/repos/acme/widget/issues/6" => json_reply(200, &issue_json(6, "closed")),
        "/repos/acme/widget/issues/6/comments" => json_reply(200, &json!([])),
        _ => json_reply(500, &json!({ "message": "use REST" })),
    });
    let (status, reply) = api
        .call(
            "POST",
            "/api/factory/runs",
            Some(json!({ "lineId": "main", "repoId": repo.to_string(), "number": 6 })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{reply}");
}

/// Waits for a workspace's background provisioning to finish. It ends by
/// writing the workspace's status and error, which would overwrite any a test
/// set before then.
async fn provisioned(api: &Api, workspace_id: Uuid) {
    until("the workspace's provisioning to finish", || async {
        let status: String =
            sqlx::query_scalar("SELECT status::text FROM workspaces WHERE id = $1")
                .bind(workspace_id)
                .fetch_one(api.db())
                .await
                .unwrap();
        (status != "creating").then_some(())
    })
    .await;
}

#[tokio::test]
async fn a_failed_workspace_fails_the_run_and_frees_its_slot() {
    let mut api = Api::new().await;
    let _root = offline_workspaces(&mut api);
    // Only this test's ticks settle the run, so it fails with the error set
    // below rather than the offline provisioning's own.
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    let first = queue(&api, repo, 1).await;
    let second = queue(&api, repo, 2).await;
    let workspace_id = tick_to_build(&api, first.id).await;
    provisioned(&api, workspace_id).await;
    sqlx::query("UPDATE workspaces SET status = 'error', error = 'clone failed' WHERE id = $1")
        .bind(workspace_id)
        .execute(api.db())
        .await
        .unwrap();

    let summary = tick(&api.state).await.unwrap();
    assert_eq!((summary.failed, summary.started), (1, 1));
    let failed = run(&api, first.id).await;
    assert_eq!(failed.status, "failed");
    assert!(failed.error.unwrap().contains("clone failed"));
    assert_eq!(run(&api, second.id).await.status, "building");
}

#[tokio::test]
async fn a_build_past_its_time_limit_fails() {
    let mut api = Api::new().await;
    let _root = offline_workspaces(&mut api);
    let repo = add_repo(&api).await;
    let queued = queue(&api, repo, 1).await;
    let workspace_id = tick_to_build(&api, queued.id).await;
    // Held active once offline provisioning has given up, so only the clock
    // can end the build.
    provisioned(&api, workspace_id).await;
    sqlx::query("UPDATE workspaces SET status = 'active', error = NULL WHERE id = $1")
        .bind(workspace_id)
        .execute(api.db())
        .await
        .unwrap();
    sqlx::query("UPDATE factory_runs SET started_at = now() - interval '3 hours' WHERE id = $1")
        .bind(queued.id)
        .execute(api.db())
        .await
        .unwrap();
    // The limit counts from when the build step last started running.
    sqlx::query(
        "UPDATE factory_steps SET running_since = now() - interval '3 hours' WHERE run_id = $1",
    )
    .bind(queued.id)
    .execute(api.db())
    .await
    .unwrap();

    assert_eq!(tick(&api.state).await.unwrap().failed, 1);
    let failed = run(&api, queued.id).await;
    assert_eq!(failed.status, "failed");
    assert_eq!(
        failed.error.as_deref(),
        Some("no PR was linked within 120 minutes")
    );
}

#[tokio::test]
async fn a_cancelled_build_ignores_a_later_pr() {
    let mut api = Api::new().await;
    let _root = offline_workspaces(&mut api);
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    let queued = queue(&api, repo, 1).await;
    let workspace_id = tick_to_build(&api, queued.id).await;

    let (status, _) = api
        .call(
            "POST",
            &format!("/api/factory/runs/{}/cancel", queued.id),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    sqlx::query(
        "INSERT INTO workspace_repo_pr (workspace_repo_id, pr_number, pr_url)
         SELECT id, 41, 'https://github.com/acme/widget/pull/41'
         FROM workspace_repos WHERE workspace_id = $1",
    )
    .bind(workspace_id)
    .execute(api.db())
    .await
    .unwrap();

    assert_eq!(tick(&api.state).await.unwrap().built, 0);
    let cancelled = run(&api, queued.id).await;
    assert_eq!(cancelled.status, "cancelled");
    assert_eq!(cancelled.ticket.workspace_id, Some(workspace_id));
}

#[tokio::test]
async fn a_higher_priority_ticket_builds_first() {
    let mut api = Api::new().await;
    let _root = offline_workspaces(&mut api);
    let repo = add_repo(&api).await;
    let low = queue_at(&api, repo, 1, 0).await;
    let high = queue_at(&api, repo, 2, 5).await;
    tick(&api.state).await.unwrap();
    assert_eq!(run(&api, high.id).await.status, "building");
    assert_eq!(run(&api, low.id).await.status, "queued");
}

#[tokio::test]
async fn a_finished_ticket_can_be_queued_again() {
    let mut api = Api::new().await;
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    let first = queue(&api, repo, 1).await;
    let (status, _) = api
        .call(
            "POST",
            &format!("/api/factory/runs/{}/cancel", first.id),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let again = queue(&api, repo, 1).await;
    assert_ne!(again.id, first.id);
}

#[tokio::test]
async fn enqueueing_needs_a_line() {
    let api = Api::new().await;
    let repo = add_repo(&api).await;
    let (status, body) = api
        .call(
            "POST",
            "/api/factory/runs",
            Some(json!({ "lineId": "main", "repoId": repo.to_string(), "number": 5 })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.to_string().contains("add one in Settings"), "{body}");
}

#[tokio::test]
async fn enqueueing_refuses_a_repo_the_line_does_not_build_in() {
    let api = Api::new().await;
    let in_line = add_repo(&api).await;
    let other = add_repo_named(&api, "gadget").await;
    one_line(&api, in_line).await;
    let (status, body) = api
        .call(
            "POST",
            "/api/factory/runs",
            Some(json!({ "lineId": "main", "repoId": other.to_string(), "number": 5 })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, _) = api
        .call(
            "POST",
            "/api/factory/runs",
            Some(json!({ "lineId": "nope", "repoId": in_line.to_string(), "number": 5 })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_held_line_waits_at_its_limit_while_another_line_starts() {
    let mut api = Api::new().await;
    let _root = offline_workspaces(&mut api);
    let repo = add_repo(&api).await;
    let lines = set_lines(
        &api,
        vec![
            line_json("held", &[repo], "hold", 1),
            line_json("other", &[repo], "hold", 1),
        ],
    )
    .await;
    let first = queue_on(&api, &lines[0], repo, 1, 0).await;
    let waiting = queue_on(&api, &lines[0], repo, 2, 0).await;
    let other = queue_on(&api, &lines[1], repo, 3, 0).await;

    assert_eq!(tick(&api.state).await.unwrap().started, 2);
    assert_eq!(run(&api, first.id).await.status, "building");
    assert_eq!(run(&api, waiting.id).await.status, "queued");
    assert_eq!(run(&api, other.id).await.status, "building");
}

#[tokio::test]
async fn a_warn_line_starts_past_its_limit() {
    let mut api = Api::new().await;
    let _root = offline_workspaces(&mut api);
    let repo = add_repo(&api).await;
    let lines = set_lines(&api, vec![line_json("busy", &[repo], "warn", 1)]).await;
    let first = queue_on(&api, &lines[0], repo, 1, 0).await;
    let second = queue_on(&api, &lines[0], repo, 2, 0).await;

    assert_eq!(tick(&api.state).await.unwrap().started, 2);
    assert_eq!(run(&api, first.id).await.status, "building");
    assert_eq!(run(&api, second.id).await.status, "building");
}

#[tokio::test]
async fn a_warn_line_never_builds_more_than_the_hard_cap() {
    let mut api = Api::new().await;
    let _root = offline_workspaces(&mut api);
    let repo = add_repo(&api).await;
    let lines = set_lines(&api, vec![line_json("busy", &[repo], "warn", 1)]).await;
    let cap = WARN_MAX_IN_FLIGHT as i32;
    let mut queued = Vec::new();
    for number in 1..=cap + 1 {
        queued.push(queue_on(&api, &lines[0], repo, number, 0).await);
    }

    assert_eq!(tick(&api.state).await.unwrap().started, cap as usize);
    let last = queued.last().unwrap();
    assert_eq!(run(&api, last.id).await.status, "queued");
}

#[tokio::test]
async fn raising_a_held_lines_limit_frees_its_queue() {
    let mut api = Api::new().await;
    let _root = offline_workspaces(&mut api);
    let repo = add_repo(&api).await;
    let lines = set_lines(&api, vec![line_json("held", &[repo], "hold", 1)]).await;
    queue_on(&api, &lines[0], repo, 1, 0).await;
    let waiting = queue_on(&api, &lines[0], repo, 2, 0).await;
    assert_eq!(tick(&api.state).await.unwrap().started, 1);
    assert_eq!(run(&api, waiting.id).await.status, "queued");

    set_lines(&api, vec![line_json("held", &[repo], "hold", 2)]).await;
    assert_eq!(tick(&api.state).await.unwrap().started, 1);
    assert_eq!(run(&api, waiting.id).await.status, "building");
}

/// A second harness the assistant may start, so a line can switch to it.
fn allow_second_harness(api: &Api) {
    api.state
        .settings
        .set_agent_harnesses(
            &api.state.secrets,
            vec![AgentHarness {
                id: "other-agent".into(),
                name: "Other agent".into(),
                kind: HarnessKind::Custom,
                command: "other-agent".into(),
                assistant_may_use: true,
                ..AgentHarness::default()
            }],
            None,
        )
        .unwrap();
}

#[tokio::test]
async fn a_run_keeps_the_line_it_was_queued_on() {
    let mut api = Api::new().await;
    let _root = offline_workspaces(&mut api);
    allow_second_harness(&api);
    let repo = add_repo(&api).await;
    let lines = set_lines(&api, vec![line_json("main", &[repo], "hold", 1)]).await;
    let queued = queue_on(&api, &lines[0], repo, 1, 0).await;

    let mut edited = line_json("main", &[repo], "hold", 1);
    edited["name"] = json!("Renamed");
    edited["harness"] = json!("other-agent");
    set_lines(&api, vec![edited]).await;

    let kept = run(&api, queued.id).await;
    assert_eq!(kept.line_name.as_deref(), Some("Line main"));
    assert_eq!(kept.line().unwrap().harness, "claude");

    let workspace_id = tick_to_build(&api, queued.id).await;
    let planning = run(&api, queued.id).await.planning_workspace_id.unwrap();
    for workspace in [planning, workspace_id] {
        assert_eq!(
            pending_harness(&api, workspace).await.as_deref(),
            Some("claude")
        );
    }
}

async fn pending_harness(api: &Api, workspace_id: Uuid) -> Option<String> {
    sqlx::query_scalar("SELECT pending_harness FROM workspaces WHERE id = $1")
        .bind(workspace_id)
        .fetch_one(api.db())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_deleted_lines_runs_use_their_snapshot_to_start() {
    let mut api = Api::new().await;
    let _root = offline_workspaces(&mut api);
    let repo = add_repo(&api).await;
    let lines = set_lines(&api, vec![line_json("gone", &[repo], "warn", 1)]).await;
    let first = queue_on(&api, &lines[0], repo, 1, 0).await;
    let second = queue_on(&api, &lines[0], repo, 2, 0).await;
    set_lines(&api, vec![]).await;

    assert_eq!(tick(&api.state).await.unwrap().started, 2);
    assert_eq!(run(&api, first.id).await.status, "building");
    assert_eq!(run(&api, second.id).await.status, "building");
}

#[tokio::test]
async fn the_core_refuses_an_invalid_line_and_saves_nothing() {
    let api = Api::new().await;
    let repo = add_repo(&api).await;
    api.state
        .settings
        .set_agent_harnesses(
            &api.state.secrets,
            vec![AgentHarness {
                id: "unticked".into(),
                name: "Unticked".into(),
                kind: HarnessKind::Custom,
                command: "unticked".into(),
                assistant_may_use: false,
                ..AgentHarness::default()
            }],
            None,
        )
        .unwrap();
    let good = line_json("main", &[repo], "hold", 1);
    let with = |key: &str, value: Value| {
        let mut line = good.clone();
        line[key] = value;
        line
    };
    let cases = [
        (
            "isn't registered",
            vec![with("repos", json!([Uuid::new_v4()]))],
        ),
        ("at least one repo", vec![with("repos", json!([]))]),
        ("may not start", vec![with("harness", json!("unticked"))]),
        ("no agent harness", vec![with("harness", json!("missing"))]),
        ("bad arguments", vec![with("merge", json!("always"))]),
        ("needs a name", vec![with("name", json!(" "))]),
        ("isn't a line id", vec![with("id", json!("Main Line"))]),
        ("share the id", vec![good.clone(), good.clone()]),
        (
            "between 1 and 8",
            vec![with("inFlight", json!({ "limit": 9, "mode": "hold" }))],
        ),
        ("bad arguments", vec![with("priority", json!("whenever"))]),
    ];
    for (message, lines) in cases {
        let (status, body) = api
            .core("set_factory_lines", json!({ "lines": lines }))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{message}: {body}");
        assert!(body.to_string().contains(message), "{message}: {body}");
    }
    assert!(api.state.settings.snapshot().factory_lines.is_none());
}

#[tokio::test]
async fn the_warning_threshold_is_saved_and_refuses_zero() {
    let api = Api::new().await;
    let (status, body) = api
        .core("set_factory_in_flight_warning", json!({ "value": 4 }))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["factoryInFlightWarning"], 4);
    let (status, _) = api
        .core("set_factory_in_flight_warning", json!({ "value": 0 }))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        api.state.settings.snapshot().factory_in_flight_warning,
        Some(4)
    );
}

/// Writes `lines` into settings.json as a hand edit would, skipping every check.
fn write_lines_by_hand(api: &Api, lines: Value) {
    let path = api.state.settings.path();
    let mut doc: Value = std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_else(|| json!({}));
    doc["factoryLines"] = lines;
    std::fs::write(path, doc.to_string()).unwrap();
}

async fn count_status(api: &Api, status: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM factory_runs WHERE status = $1")
        .bind(status)
        .fetch_one(api.db())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_hand_edited_limit_is_clamped_at_admission() {
    let mut api = Api::new().await;
    let _root = offline_workspaces(&mut api);
    let repo = add_repo(&api).await;
    write_lines_by_hand(
        &api,
        json!([
            line_json("huge", &[repo], "hold", 500),
            line_json("zero", &[repo], "hold", 0),
        ]),
    );
    let lines = api.state.settings.snapshot().factory_lines.unwrap();
    assert_eq!(lines[0].in_flight.limit, 500);
    for number in 1..=10 {
        queue_on(&api, &lines[0], repo, number, 0).await;
    }
    let zero_first = queue_on(&api, &lines[1], repo, 11, 0).await;
    let zero_second = queue_on(&api, &lines[1], repo, 12, 0).await;

    // 8 from the huge line (the highest limit), 1 from the zero line.
    assert_eq!(tick(&api.state).await.unwrap().started, 9);
    assert_eq!(run(&api, zero_first.id).await.status, "building");
    assert_eq!(run(&api, zero_second.id).await.status, "queued");
}

#[tokio::test]
async fn runs_queued_before_lines_build_one_at_a_time() {
    let mut api = Api::new().await;
    let _root = offline_workspaces(&mut api);
    let repo = add_repo(&api).await;
    for number in [1, 2] {
        sqlx::query(
            "WITH run AS (
                INSERT INTO factory_runs
                    (repo_id, source_kind, source_number, source_title, source_body,
                     source_url, position)
                VALUES ($1, 'github_issue', $2, 'Old ticket', 'Do it.',
                    'https://github.com/acme/widget/issues/' || $2, $2)
                RETURNING id, repo_id)
             INSERT INTO factory_tickets (run_id, repo_id) SELECT id, repo_id FROM run",
        )
        .bind(repo)
        .bind(number)
        .execute(api.db())
        .await
        .unwrap();
    }
    let line = one_line(&api, repo).await;
    let lined = queue_on(&api, &line, repo, 3, 0).await;

    assert_eq!(tick(&api.state).await.unwrap().started, 2);
    assert_eq!(run(&api, lined.id).await.status, "building");
    let old_building: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM factory_runs WHERE line_id IS NULL AND status = 'building'",
    )
    .fetch_one(api.db())
    .await
    .unwrap();
    assert_eq!(old_building, 1);
}

#[tokio::test]
async fn the_factory_never_builds_more_than_its_global_cap() {
    let mut api = Api::new().await;
    let _root = offline_workspaces(&mut api);
    let repo = add_repo(&api).await;
    let lines = set_lines(
        &api,
        vec![
            line_json("a", &[repo], "warn", 1),
            line_json("b", &[repo], "warn", 1),
            line_json("c", &[repo], "warn", 1),
        ],
    )
    .await;
    // Six per line stays under each line's warn cap but passes the global one.
    let mut number = 0;
    for line in &lines {
        for _ in 0..6 {
            number += 1;
            queue_on(&api, line, repo, number, 0).await;
        }
    }

    tick(&api.state).await.unwrap();
    assert_eq!(
        count_status(&api, "building").await,
        i64::from(MAX_FACTORY_IN_FLIGHT)
    );
    assert_eq!(count_status(&api, "queued").await, 2);
}

#[tokio::test]
async fn a_deleted_lines_run_builds_with_the_snapshots_harness() {
    let mut api = Api::new().await;
    let _root = offline_workspaces(&mut api);
    allow_second_harness(&api);
    let repo = add_repo(&api).await;
    let mut line = line_json("gone", &[repo], "hold", 1);
    line["harness"] = json!("other-agent");
    let lines = set_lines(&api, vec![line]).await;
    let queued = queue_on(&api, &lines[0], repo, 1, 0).await;
    set_lines(&api, vec![]).await;

    let workspace_id = tick_to_build(&api, queued.id).await;
    let planning = run(&api, queued.id).await.planning_workspace_id.unwrap();
    for workspace in [planning, workspace_id] {
        assert_eq!(
            pending_harness(&api, workspace).await.as_deref(),
            Some("other-agent")
        );
    }
}

#[tokio::test]
async fn a_rejected_save_keeps_the_lines_saved_before() {
    let api = Api::new().await;
    let repo = add_repo(&api).await;
    let saved = one_line(&api, repo).await;
    let mut bad = line_json("main", &[repo], "hold", 1);
    bad["merge"] = json!("always");
    let (status, _) = api
        .core("set_factory_lines", json!({ "lines": [bad] }))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        api.state.settings.snapshot().factory_lines,
        Some(vec![saved])
    );
}

#[tokio::test]
async fn a_read_only_device_cannot_change_the_lines() {
    let api = Api::new().await;
    let repo = add_repo(&api).await;
    let saved = one_line(&api, repo).await;
    let reader = api.token_with(&[Scope::Read]).await;
    let (status, _) = api
        .core_as(&reader, "set_factory_lines", json!({ "lines": [] }))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = api
        .core_as(
            &reader,
            "set_factory_in_flight_warning",
            json!({ "value": 3 }),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let settings = api.state.settings.snapshot();
    assert_eq!(settings.factory_lines, Some(vec![saved]));
    assert_eq!(settings.factory_in_flight_warning, None);
}

#[tokio::test]
async fn the_brief_carries_the_repos_build_and_test_playbook() {
    let mut api = Api::new().await;
    let _root = offline_workspaces(&mut api);
    let repo = add_repo(&api).await;
    sqlx::query("UPDATE repos SET playbooks = $2 WHERE id = $1")
        .bind(repo)
        .bind(json!({
            "buildAndTest": "Run `just ci` before pushing.",
            "testEnvironment": "Try it on the demo server.",
        }))
        .execute(api.db())
        .await
        .unwrap();
    let queued = queue(&api, repo, 1).await;
    let workspace_id = tick_to_build(&api, queued.id).await;
    let brief = pending_brief(&api, workspace_id).await;
    assert!(
        brief.contains("## How to build and test this repo"),
        "{brief}"
    );
    assert!(brief.contains("Run `just ci` before pushing."), "{brief}");
    assert!(brief.contains("## Test environment"), "{brief}");
    assert!(brief.contains("Try it on the demo server."), "{brief}");
    assert!(!brief.contains("## Tools for this repo"));
}

#[tokio::test]
async fn an_explicit_priority_overrides_the_lines_within_its_range() {
    let (mut api, fake) = setup(Some("ghp_test")).await;
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    let mut high = line_json("main", &[repo], "hold", 1);
    high["priority"] = json!("high");
    set_lines(&api, vec![high]).await;
    fake.answer(|seen| {
        let number = seen
            .path
            .strip_prefix("/repos/acme/widget/issues/")
            .and_then(|rest| rest.parse::<i64>().ok());
        match number {
            Some(n) => json_reply(200, &issue_json(n, "open")),
            None if seen.path.ends_with("/comments") => json_reply(200, &json!([])),
            None => json_reply(500, &json!({ "message": "use REST" })),
        }
    });
    for (number, asked, stored) in [(7, -1, -1), (8, 0, 0), (9, 99, 2), (10, -50, -1)] {
        let (status, reply) = api
            .call(
                "POST",
                "/api/factory/runs",
                Some(json!({
                    "lineId": "main",
                    "repoId": repo.to_string(),
                    "number": number,
                    "priority": asked,
                })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert_eq!(reply["run"]["priority"], stored, "asked for {asked}");
    }
}

async fn issue_links_of(api: &Api, workspace_id: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM issue_links WHERE workspace_id = $1")
        .bind(workspace_id)
        .fetch_one(api.db())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_description_queues_and_builds_with_no_issue() {
    let mut api = Api::new().await;
    no_background_ticks(&mut api);
    let _root = offline_workspaces(&mut api);
    let repo = add_repo(&api).await;
    one_line(&api, repo).await;
    let body = json!({
        "lineId": "main",
        "repoId": repo.to_string(),
        "title": "  Add a dark theme  ",
        "description": "People read at night.",
    });

    let (status, reply) = api.call("POST", "/api/factory/runs", Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let id: Uuid = reply["run"]["id"].as_str().unwrap().parse().unwrap();
    let queued = run(&api, id).await;
    assert_eq!(queued.source_kind, "description");
    assert_eq!(queued.source_number, None);
    assert_eq!(queued.source_url, None);
    assert_eq!(queued.source_title, "Add a dark theme");
    assert_eq!(queued.source_body, "People read at night.");

    let workspace_id = tick_to_build(&api, id).await;
    let brief = pending_brief(&api, workspace_id).await;
    assert!(
        brief.contains("A description queued in Yarvis for acme/widget"),
        "{brief}"
    );
    assert!(brief.contains("People read at night."), "{brief}");
    assert!(!brief.contains("Closes #"), "{brief}");
    assert_eq!(issue_links_of(&api, workspace_id).await, 0);
}

#[tokio::test]
async fn a_problem_with_merged_work_is_queued_with_what_the_work_was() {
    let mut api = Api::new().await;
    no_background_ticks(&mut api);
    let _root = offline_workspaces(&mut api);
    let repo = add_repo(&api).await;
    one_line(&api, repo).await;
    let earlier = queue(&api, repo, 7).await;
    let path = format!(
        "/api/factory/runs/{}/tickets/{}/problem",
        earlier.id, earlier.ticket.id
    );
    let report = json!({ "title": "Saving twice loses text", "details": "Press Save quickly." });

    for unmerged in [
        "waiting",
        "build",
        "pr_open",
        "handed_off",
        "closed",
        "failed",
        "cancelled",
    ] {
        sqlx::query("UPDATE factory_tickets SET status = $2 WHERE run_id = $1")
            .bind(earlier.id)
            .bind(unmerged)
            .execute(api.db())
            .await
            .unwrap();
        let (status, reply) = api.call("POST", &path, Some(report.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{unmerged}: {reply}");
    }

    sqlx::query(
        "WITH ended AS (UPDATE factory_runs SET status = 'merged', finished_at = now()
                        WHERE id = $1)
         UPDATE factory_tickets SET status = 'merged', pr_number = 41,
             pr_url = 'https://github.com/acme/widget/pull/41',
             criteria = '[\"Saves the text\"]'
         WHERE run_id = $1",
    )
    .bind(earlier.id)
    .execute(api.db())
    .await
    .unwrap();
    let other = format!(
        "/api/factory/runs/{}/tickets/{}/problem",
        Uuid::new_v4(),
        earlier.ticket.id
    );
    let (status, _) = api.call("POST", &other, Some(report.clone())).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "another run's ticket");

    let (status, reply) = api.call("POST", &path, Some(report)).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let id: Uuid = reply["run"]["id"].as_str().unwrap().parse().unwrap();
    let fix = run(&api, id).await;
    assert_eq!(fix.source_title, "Saving twice loses text");
    assert_eq!(fix.line_id, earlier.line_id);
    assert_eq!(fix.ticket.repo_id, repo);
    let body = &fix.source_body;
    assert!(body.starts_with("Press Save quickly."), "{body}");
    assert!(body.contains("\"Ticket 7\""), "{body}");
    assert!(body.contains("acme/widget#41"), "{body}");
    assert!(body.contains("1. Saves the text"), "{body}");

    let events: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT run_id, detail FROM factory_events
         WHERE kind IN ('problem_reported', 'follows_up') ORDER BY kind DESC",
    )
    .fetch_all(api.db())
    .await
    .unwrap();
    assert_eq!(
        events,
        [
            (earlier.id, "Saving twice loses text".to_string()),
            (id, "Ticket 7 (acme/widget#41)".to_string()),
        ]
    );
}

/// A step of `run_id` that started `ago` minutes ago and took `took` minutes,
/// or is still running.
async fn timed_step(api: &Api, run_id: Uuid, kind: &str, ago: i32, took: Option<i32>) {
    sqlx::query(
        "INSERT INTO factory_steps (run_id, ticket_id, kind, status, created_at, finished_at)
         SELECT $1, CASE WHEN $2 IN ('build', 'pr_review') THEN t.id END, $2,
                (CASE WHEN $4::int IS NULL THEN 'running' ELSE 'done' END)::factory_step_status,
                now() - make_interval(mins => $3), now() - make_interval(mins => $3 - $4)
         FROM factory_tickets t WHERE t.run_id = $1",
    )
    .bind(run_id)
    .bind(kind)
    .bind(ago)
    .bind(took)
    .execute(api.db())
    .await
    .unwrap();
}

#[tokio::test]
async fn timing_sums_up_each_stage_and_flags_what_outlasts_every_stay_before_it() {
    let mut api = Api::new().await;
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    one_line(&api, repo).await;
    let past = queue(&api, repo, 1).await;
    for took in [10, 20, 30, 40] {
        timed_step(&api, past.id, "refine", 600, Some(took)).await;
    }
    timed_step(&api, past.id, "pr_review", 300, Some(60)).await;
    sqlx::query(
        "WITH ended AS (UPDATE factory_runs SET status = 'merged', finished_at = now()
                        WHERE id = $1)
         UPDATE factory_tickets SET status = 'merged', status_changed_at = now() WHERE run_id = $1",
    )
    .bind(past.id)
    .execute(api.db())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO factory_requests
             (run_id, ticket_id, kind, title, purpose, status, created_at, answered_at)
         SELECT $1, t.id, 'escalation', 'Asked', q.purpose, 'answered',
                now() - make_interval(mins => q.asked), now() - make_interval(mins => q.answered)
         FROM factory_tickets t, (VALUES ('gate', 550, 545),
                                         ('pr_review_unresolved', 240, 60)) q (purpose, asked, answered)
         WHERE t.run_id = $1",
    )
    .bind(past.id)
    .execute(api.db())
    .await
    .unwrap();
    let live = queue(&api, repo, 2).await;
    sqlx::query("UPDATE factory_runs SET status = 'building', stage = 'refine' WHERE id = $1")
        .bind(live.id)
        .execute(api.db())
        .await
        .unwrap();
    timed_step(&api, live.id, "refine", 50, None).await;

    let (_, timing) = api.call("GET", "/api/factory/timing", None).await;
    assert_eq!(timing["slow"], json!([]), "four stays say too little");
    let stages: Vec<_> = timing["stages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            (
                s["stage"].as_str().unwrap(),
                s["stays"].as_i64().unwrap(),
                s["medianSeconds"].as_f64().unwrap().round(),
                s["longestSeconds"].as_f64().unwrap().round(),
            )
        })
        .collect();
    assert_eq!(
        stages,
        [
            ("your_answer", 2, 5550.0, 10800.0),
            ("pr_review", 1, 3600.0, 3600.0),
            ("shipping", 1, 3600.0, 3600.0),
            ("refine", 4, 1500.0, 2400.0),
            ("gate_a", 1, 300.0, 300.0),
        ],
        "shipping starts once the user settled the review"
    );

    timed_step(&api, past.id, "refine", 600, Some(45)).await;
    let (_, timing) = api.call("GET", "/api/factory/timing", None).await;
    let slow = timing["slow"].as_array().unwrap();
    assert_eq!(slow.len(), 1, "{slow:?}");
    assert_eq!(slow[0]["runId"], json!(live.id));
    assert_eq!(slow[0]["stage"], "refine");

    let (status, _) = api
        .call(
            "POST",
            &format!("/api/factory/runs/{}/pause", live.id),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, timing) = api.call("GET", "/api/factory/timing", None).await;
    assert_eq!(timing["slow"], json!([]), "a paused run isn't slow");
    let (status, _) = api
        .call(
            "POST",
            &format!("/api/factory/runs/{}/resume", live.id),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, timing) = api.call("GET", "/api/factory/timing", None).await;
    assert_eq!(
        timing["slow"],
        json!([]),
        "the pause would count as time in the stage"
    );
}

#[tokio::test]
async fn the_retro_gathers_what_needed_correcting() {
    let mut api = Api::new().await;
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    let queued = queue(&api, repo, 7).await;
    timed_step(&api, queued.id, "pr_review", 30, Some(5)).await;
    sqlx::query("UPDATE factory_tickets SET pr_number = 41 WHERE run_id = $1")
        .bind(queued.id)
        .execute(api.db())
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO factory_requests (run_id, kind, title, purpose, status, choice, answer, answered_at)
         VALUES ($1, 'escalation', 'Gate A', 'gate', 'answered', 'Send back', 'Cover the empty list', now()),
                ($1, 'escalation', 'Gate A', 'gate', 'answered', 'Approve', NULL, now())",
    )
    .bind(queued.id)
    .execute(api.db())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO factory_pr_reviews
             (run_id, step_id, ticket_id, round, pr_number, criteria, verdict, findings, finished_at)
         SELECT $1, s.id, s.ticket_id, r.round, 41, '[]', r.verdict, r.findings, now()
         FROM factory_steps s, (VALUES (1, 'fix', '[{\"kind\": \"bug\", \"detail\": \"No test for retries\"}]'::jsonb),
                                       (2, 'pass', '[]'::jsonb)) r (round, verdict, findings)
         WHERE s.run_id = $1",
    )
    .bind(queued.id)
    .execute(api.db())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO factory_events (run_id, kind, detail, created_at)
         VALUES ($1, 'user_note', 'Use the v2 API', now()),
                ($1, 'user_note', 'An old note', now() - interval '20 days'),
                ($1, 'failed', 'The build timed out', now()),
                ($1, 'building', 'not a correction', now())",
    )
    .bind(queued.id)
    .execute(api.db())
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO factory_criteria_reviews
             (run_id, step_id, round, criteria, subject, verdict, problems, finished_at)
         SELECT $1, s.id, r.round, '[]', r.subject, r.verdict, '[]', now()
         FROM factory_steps s, (VALUES (1, 'criteria', 'revise'), (2, 'criteria', 'pass'),
                                       (1, 'breakdown', 'revise'),
                                       (1, 'integration', 'revise')) r (round, subject, verdict)
         WHERE s.run_id = $1",
    )
    .bind(queued.id)
    .execute(api.db())
    .await
    .unwrap();
    sqlx::query("UPDATE factory_runs SET status = 'failed', finished_at = now() WHERE id = $1")
        .bind(queued.id)
        .execute(api.db())
        .await
        .unwrap();

    let retro = gather_retro(api.db(), 7).await.unwrap();
    let mut found: Vec<(&str, Option<&str>, &str)> = retro
        .corrections
        .iter()
        .map(|c| (c.kind.as_str(), c.pr.as_deref(), c.detail.as_str()))
        .collect();
    found.sort_unstable();
    assert_eq!(
        found,
        [
            ("criteria_sent_back", None, "[]"),
            ("final_check_failed", None, "[]"),
            (
                "pr_sent_back",
                Some("acme/widget#41"),
                "[{\"kind\": \"bug\", \"detail\": \"No test for retries\"}]"
            ),
            ("run_failed", None, "The build timed out"),
            ("tickets_sent_back", None, "[]"),
            ("user_answer", None, "Send back: Cover the empty list"),
            ("user_note", None, "Use the v2 API"),
        ]
    );
    assert!(!retro.truncated);

    let reply = call_factory_tool(&api, "gather_factory_retro", json!({}))
        .await
        .unwrap();
    assert_eq!(
        reply["outcomes"],
        json!([{ "outcome": "failed", "runs": 1 }])
    );
    for correction in reply["corrections"].as_array().unwrap() {
        assert!(
            fenced(&correction["runTitle"], &reply["warning"]),
            "{correction}"
        );
        assert!(
            fenced(&correction["detail"], &reply["warning"]),
            "{correction}"
        );
    }
    let finished = call_factory_tool(&api, "factory_queue", json!({ "includeFinished": true }))
        .await
        .unwrap();
    assert!(finished["runs"][0]["finishedAt"].is_string(), "{finished}");
}

#[tokio::test]
async fn the_enqueue_route_takes_an_issue_or_a_description_not_both() {
    let api = Api::new().await;
    let repo = add_repo(&api).await;
    one_line(&api, repo).await;
    let repo = repo.to_string();
    for body in [
        json!({ "lineId": "main", "repoId": repo, "number": 5, "title": "Both" }),
        json!({ "lineId": "main", "repoId": repo, "number": 5, "description": "Lost text" }),
        json!({ "lineId": "main", "repoId": repo }),
        json!({ "lineId": "main", "repoId": repo, "title": "   " }),
        json!({ "lineId": "main", "repoId": repo, "title": "Two\nlines" }),
        json!({ "lineId": "main", "repoId": repo, "title": "x".repeat(257) }),
    ] {
        let (status, reply) = api
            .call("POST", "/api/factory/runs", Some(body.clone()))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body} -> {reply}");
        assert!(reply["error"].is_string(), "{body} -> {reply}");
    }
    let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM factory_runs")
        .fetch_one(api.db())
        .await
        .unwrap();
    assert_eq!(runs, 0);
}

#[tokio::test]
async fn a_description_source_has_one_live_run_at_a_time() {
    let api = Api::new().await;
    let repo = add_repo(&api).await;
    one_line(&api, repo).await;
    let queue_keyed = || {
        queue_description(
            &api.state,
            QueueDescription {
                line_id: "main",
                repo_id: repo,
                title: "Fix the flaky test",
                body: "",
                source_key: Some("slack:C1/123.456"),
                shaping_run_id: None,
                accepted: None,
                priority: None,
            },
        )
    };

    let first = queue_keyed().await.unwrap();
    assert_eq!(first.source_key.as_deref(), Some("slack:C1/123.456"));
    assert!(matches!(
        queue_keyed().await,
        Err(QueueError::AlreadyQueued(_))
    ));
    // Descriptions with no key never collide.
    for _ in 0..2 {
        queue_description(
            &api.state,
            QueueDescription {
                line_id: "main",
                repo_id: repo,
                title: "Fix the flaky test",
                body: "",
                source_key: None,
                shaping_run_id: None,
                accepted: None,
                priority: None,
            },
        )
        .await
        .unwrap();
    }

    sqlx::query("UPDATE factory_runs SET status = 'cancelled' WHERE id = $1")
        .bind(first.id)
        .execute(api.db())
        .await
        .unwrap();
    queue_keyed().await.unwrap();
}

#[tokio::test]
async fn the_assistant_queues_a_description() {
    let mut api = Api::new().await;
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    one_line(&api, repo).await;
    let input = json!({
        "lineId": "main",
        "repo": "acme/widget",
        "title": "Add a dark theme",
        "description": "People read at night.",
    });

    let queued = call_factory_tool(&api, "factory_enqueue", input)
        .await
        .unwrap();
    let ticket = queued["queued"]["ticket"].as_str().unwrap();
    assert!(ticket.starts_with("acme/widget description "), "{queued}");
    let (kind, title, body): (String, String, String) =
        sqlx::query_as("SELECT source_kind, source_title, source_body FROM factory_runs")
            .fetch_one(api.db())
            .await
            .unwrap();
    assert_eq!(kind, "description");
    assert_eq!(title, "Add a dark theme");
    assert_eq!(body, "People read at night.");
    // The run's title never names it in the app's own words.
    assert!(!ticket.contains("dark theme"), "{ticket}");
    for refused in [
        json!({ "lineId": "main", "repo": "acme/widget", "number": 5, "title": "x" }),
        json!({ "lineId": "main", "repo": "acme/widget", "number": 5, "description": "x" }),
        json!({ "lineId": "main", "repo": "acme/widget" }),
    ] {
        assert!(
            call_factory_tool(&api, "factory_enqueue", refused.clone())
                .await
                .is_err(),
            "{refused}"
        );
    }
}

#[tokio::test]
async fn an_issue_cant_be_queued_on_an_azure_devops_repo() {
    let api = Api::new().await;
    let repo = add_repo(&api).await;
    sqlx::query("UPDATE repos SET owner = '_git', clone_url = 'https://dev.azure.com/acme/Shop/_git/widget'")
        .execute(api.db())
        .await
        .unwrap();
    let line = one_line(&api, repo).await;
    let refused = queue_ticket(
        &api.state,
        QueueTicket {
            line_id: &line.id,
            repo_id: repo,
            number: 7,
            priority: None,
        },
    )
    .await
    .unwrap_err();
    assert!(
        matches!(&refused, QueueError::Refused(why) if why.contains("describe the work")),
        "{refused:?}"
    );
}

#[tokio::test]
async fn a_config_file_is_checked_for_a_pasted_credential() {
    let api = Api::new().await;
    for (text, found) in [
        ("Use mise.\nThen run the tests.", json!(null)),
        (
            "Log in with\nghp_ABCDEFGHIJKLMNOPQRSTUV",
            json!("a GitHub token on line 2 of the CI playbook"),
        ),
    ] {
        let (status, body) = api
            .call(
                "POST",
                "/api/factory/config-file/scan",
                Some(json!({ "texts": [{ "place": "the CI playbook", "text": text }] })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["found"], found);
    }
}
