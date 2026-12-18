//! Tests for the factory's queue, engine and routes. Most queue through the
//! store; the enqueue route's own tests answer GitHub with the fake in
//! `github.rs`.

use axum::http::StatusCode;
use serde_json::json;
use uuid::Uuid;
use yarvis_server::features::attention::service::{AttentionStatus, ListAttention, list_attention};
use yarvis_server::features::factory::config::{
    FactoryConfig, get_factory_config, save_factory_config,
};
use yarvis_server::features::factory::engine::tick;
use yarvis_server::features::factory::store::{FactoryRun, NewRun, enqueue, get_run};

use crate::common::features::Api;
use crate::common::until;
use crate::github::{json_reply, setup};
use crate::issues::offline_workspaces;

/// Turns off the tick a route starts in the background, so a test's own
/// `tick` is the only one claiming runs.
fn no_background_ticks(api: &mut Api) {
    api.state.instance.background_workers = false;
}

async fn add_repo(api: &Api) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO repos (name, owner, repo, clone_url, primary_clone_path)
         VALUES ('widget', 'acme', 'widget', 'git@github.com:acme/widget.git', '/tmp/widget')
         RETURNING id",
    )
    .fetch_one(api.db())
    .await
    .unwrap()
}

async fn queue(api: &Api, repo_id: Uuid, number: i32) -> FactoryRun {
    queue_at(api, repo_id, number, 0).await
}

async fn queue_at(api: &Api, repo_id: Uuid, number: i32, priority: i32) -> FactoryRun {
    enqueue(
        api.db(),
        &NewRun {
            repo_id,
            source_kind: "github_issue",
            source_number: number,
            source_title: &format!("Ticket {number}"),
            source_body: "Do the thing.",
            source_url: &format!("https://github.com/acme/widget/issues/{number}"),
            priority,
        },
    )
    .await
    .unwrap()
    .expect("queued")
}

async fn run(api: &Api, id: Uuid) -> FactoryRun {
    get_run(api.db(), id).await.unwrap().unwrap()
}

#[tokio::test]
async fn a_ticket_can_only_be_queued_once_while_live() {
    let api = Api::new().await;
    let repo = add_repo(&api).await;
    queue(&api, repo, 1).await;
    let again = enqueue(
        api.db(),
        &NewRun {
            repo_id: repo,
            source_kind: "github_issue",
            source_number: 1,
            source_title: "Ticket 1",
            source_body: "",
            source_url: "https://github.com/acme/widget/issues/1",
            priority: 0,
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
    let first = run(&api, first.id).await;
    assert_eq!(first.status, "building");
    let workspace_id = first.workspace_id.expect("a workspace");
    assert_eq!(run(&api, second.id).await.status, "queued");

    let brief: String =
        sqlx::query_scalar("SELECT pending_issue_prompt FROM workspaces WHERE id = $1")
            .bind(workspace_id)
            .fetch_one(api.db())
            .await
            .unwrap();
    assert!(brief.contains("Ticket 1"));
    assert!(brief.contains("Closes #1"));
    assert!(brief.contains("link_pull_request"));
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
async fn a_linked_pr_finishes_the_build_and_rings_the_bell() {
    let mut api = Api::new().await;
    let _root = offline_workspaces(&mut api);
    let repo = add_repo(&api).await;
    let queued = queue(&api, repo, 3).await;
    tick(&api.state).await.unwrap();
    let workspace_id = run(&api, queued.id).await.workspace_id.unwrap();

    sqlx::query(
        "INSERT INTO workspace_repo_pr (workspace_repo_id, pr_number, pr_url)
         SELECT id, 41, 'https://github.com/acme/widget/pull/41'
         FROM workspace_repos WHERE workspace_id = $1",
    )
    .bind(workspace_id)
    .execute(api.db())
    .await
    .unwrap();

    let summary = tick(&api.state).await.unwrap();
    assert_eq!(summary.pr_opened, 1);
    let done = run(&api, queued.id).await;
    assert_eq!(done.status, "pr_open");
    assert_eq!(done.pr_number, Some(41));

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
        items
            .iter()
            .any(|i| i.title == "Factory PR ready: acme/widget#41"),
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
        .call(
            "GET",
            &format!("/api/factory/runs/{}/events", queued.id),
            None,
        )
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
async fn the_config_defaults_to_one_build_at_a_time() {
    let api = Api::new().await;
    assert_eq!(
        get_factory_config(&api.state).await.unwrap(),
        FactoryConfig {
            max_in_flight: 1,
            paused: false,
            build_timeout_minutes: 120,
        }
    );
    let (status, body) = api
        .call(
            "PUT",
            "/api/factory/config",
            Some(json!({ "maxInFlight": 3, "paused": false, "buildTimeoutMinutes": 60 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        get_factory_config(&api.state).await.unwrap().max_in_flight,
        3
    );
}

#[tokio::test]
async fn enqueueing_refuses_a_bad_issue_number() {
    let api = Api::new().await;
    let repo = add_repo(&api).await;
    let (status, _) = api
        .call(
            "POST",
            "/api/factory/runs",
            Some(json!({ "repoId": repo.to_string(), "number": 0 })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn the_config_refuses_more_builds_than_the_cap() {
    let api = Api::new().await;
    let (status, _) = api
        .call(
            "PUT",
            "/api/factory/config",
            Some(json!({ "maxInFlight": 50, "paused": false, "buildTimeoutMinutes": 60 })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        get_factory_config(&api.state).await.unwrap().max_in_flight,
        1
    );
}

/// The issue GitHub's REST API returns, for the fake to answer with.
fn issue_json(number: i64, state: &str) -> serde_json::Value {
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
    fake.answer(|seen| match seen.path.as_str() {
        "/repos/acme/widget/issues/5" => json_reply(200, &issue_json(5, "open")),
        "/repos/acme/widget/issues/5/comments" => json_reply(200, &json!([])),
        _ => json_reply(500, &json!({ "message": "use REST" })),
    });
    let body = json!({ "repoId": repo.to_string(), "number": 5 });

    let (status, reply) = api
        .call("POST", "/api/factory/runs", Some(body.clone()))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let id: Uuid = reply["run"]["id"].as_str().unwrap().parse().unwrap();
    let queued = run(&api, id).await;
    assert_eq!(queued.status, "queued");
    assert_eq!(queued.source_title, "Add the Devices page to the README");
    assert_eq!(queued.source_body, "The table is missing a row.");
    assert_eq!(queued.source_url, "https://github.com/acme/widget/issues/5");

    let (status, _) = api.call("POST", "/api/factory/runs", Some(body)).await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn queueing_refuses_a_closed_issue() {
    let (mut api, fake) = setup(Some("ghp_test")).await;
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    fake.answer(|seen| match seen.path.as_str() {
        "/repos/acme/widget/issues/6" => json_reply(200, &issue_json(6, "closed")),
        "/repos/acme/widget/issues/6/comments" => json_reply(200, &json!([])),
        _ => json_reply(500, &json!({ "message": "use REST" })),
    });
    let (status, reply) = api
        .call(
            "POST",
            "/api/factory/runs",
            Some(json!({ "repoId": repo.to_string(), "number": 6 })),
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
    let repo = add_repo(&api).await;
    let first = queue(&api, repo, 1).await;
    let second = queue(&api, repo, 2).await;
    tick(&api.state).await.unwrap();
    let workspace_id = run(&api, first.id).await.workspace_id.unwrap();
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
    tick(&api.state).await.unwrap();
    let workspace_id = run(&api, queued.id).await.workspace_id.unwrap();
    // Held active, so only the clock can end the build.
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
    tick(&api.state).await.unwrap();
    let workspace_id = run(&api, queued.id).await.workspace_id.unwrap();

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

    assert_eq!(tick(&api.state).await.unwrap().pr_opened, 0);
    let cancelled = run(&api, queued.id).await;
    assert_eq!(cancelled.status, "cancelled");
    assert_eq!(cancelled.workspace_id, Some(workspace_id));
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
