//! Tests for the factory's queue, engine and routes. Queueing through the
//! route needs GitHub, so these queue through the store and test the route's
//! other paths.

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
use crate::issues::offline_workspaces;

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
    enqueue(
        api.db(),
        &NewRun {
            repo_id,
            source_kind: "github_issue",
            source_number: number,
            source_title: &format!("Ticket {number}"),
            source_body: "Do the thing.",
            source_url: &format!("https://github.com/acme/widget/issues/{number}"),
            priority: 0,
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
    assert!(brief.contains("# Ticket 1"));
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
            max_in_flight: 1,
            paused: true,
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
    assert_eq!(summary.pr_open, 1);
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
        }
    );
    let (status, body) = api
        .call(
            "PUT",
            "/api/factory/config",
            Some(json!({ "maxInFlight": 3, "paused": false })),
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
