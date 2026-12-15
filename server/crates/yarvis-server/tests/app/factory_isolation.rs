//! Tests for builder isolation: the line setting, the repo floor, and the
//! mode a run records when its build starts.

use axum::http::StatusCode;
use serde_json::json;
use uuid::Uuid;
use yarvis_server::features::factory::engine::tick;

use crate::common::features::Api;
use crate::common::until;
use crate::factory::{
    add_repo, line_json, no_background_ticks, queue, report_refine, run, tick_to_build,
};
use crate::issues::offline_workspaces;

async fn recorded_isolation(api: &Api, run_id: Uuid) -> Option<String> {
    sqlx::query_scalar("SELECT builder_isolation FROM factory_runs WHERE id = $1")
        .bind(run_id)
        .fetch_one(api.db())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_line_can_only_ask_for_the_host_builder_yet() {
    let api = Api::new().await;
    let repo = add_repo(&api).await;
    for mode in ["locked", "container"] {
        let mut line = line_json("main", &[repo], "hold", 1);
        line["builderIsolation"] = json!(mode);
        let (status, body) = api
            .core("set_factory_lines", json!({ "lines": [line] }))
            .await;
        assert!(status.is_client_error(), "{mode}: {status} {body}");
        assert!(body.to_string().contains("isn't available yet"), "{body}");
    }
    let mut line = line_json("main", &[repo], "hold", 1);
    line["builderIsolation"] = json!("host");
    let (status, body) = api
        .core("set_factory_lines", json!({ "lines": [line] }))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn the_repo_floor_takes_only_the_host_yet_and_can_be_cleared() {
    let mut api = Api::new().await;
    let _root = offline_workspaces(&mut api);
    let repo = add_repo(&api).await;
    let path = format!("/api/repos/{repo}");

    let (status, _) = api
        .call(
            "PATCH",
            &path,
            Some(json!({ "minBuilderIsolation": "locked" })),
        )
        .await;
    assert!(status.is_client_error(), "{status}");

    let (status, body) = api
        .call(
            "PATCH",
            &path,
            Some(json!({ "minBuilderIsolation": "host", "containerBuilds": true })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["minBuilderIsolation"], "host");
    assert_eq!(body["containerBuilds"], true);

    // Leaving them out keeps them; null clears the floor.
    let (_, body) = api
        .call("PATCH", &path, Some(json!({ "name": "renamed" })))
        .await;
    assert_eq!(body["minBuilderIsolation"], "host");
    let (_, body) = api
        .call("PATCH", &path, Some(json!({ "minBuilderIsolation": null })))
        .await;
    assert!(body["minBuilderIsolation"].is_null(), "{body}");
    assert_eq!(body["containerBuilds"], true);
}

#[tokio::test]
async fn a_host_build_records_its_mode() {
    let mut api = Api::new().await;
    let _root = offline_workspaces(&mut api);
    let repo = add_repo(&api).await;
    let queued = queue(&api, repo, 3).await;
    assert_eq!(recorded_isolation(&api, queued.id).await, None);
    tick_to_build(&api, queued.id).await;
    assert_eq!(
        recorded_isolation(&api, queued.id).await.as_deref(),
        Some("host")
    );
}

#[tokio::test]
async fn a_floor_this_build_cannot_honour_fails_the_run_before_its_workspace() {
    let mut api = Api::new().await;
    let _root = offline_workspaces(&mut api);
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    let queued = queue(&api, repo, 3).await;
    tick(&api.state).await.unwrap();
    // Raised behind the route's back, as a newer build of the app could.
    sqlx::query("UPDATE repos SET min_builder_isolation = 'locked' WHERE id = $1")
        .bind(repo)
        .execute(api.db())
        .await
        .unwrap();
    report_refine(
        &api,
        queued.id,
        json!({ "verdict": "complete", "criteria": ["It works"] }),
    )
    .await;
    tick(&api.state).await.unwrap();
    let failed = until("the run to fail", || async {
        let r = run(&api, queued.id).await;
        (r.status == "failed").then_some(r)
    })
    .await;
    let error = failed.error.unwrap_or_default();
    assert!(error.contains("GitHub App"), "{error}");
    assert_eq!(failed.workspace_id, None);
}
