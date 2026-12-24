//! Tests for builder isolation: the line setting, the repo floor, and the
//! mode a run records when its build starts.

use axum::http::StatusCode;
use serde_json::json;
use uuid::Uuid;
use yarvis_server::features::cc::cc_project_dir_for;
use yarvis_server::features::factory::engine::tick;
use yarvis_server::features::factory::metrics::record_run;
use yarvis_server::features::factory::steps::lock_run;
use yarvis_server::features::factory::store::{cancel_run, fail_run};

use crate::common::features::Api;
use crate::common::until;
use crate::factory::{
    add_repo, add_repo_named, line_json, no_background_ticks, queue, report_refine, run, set_lines,
    tick_to_build,
};
use crate::factory_tickets::until_waiting;
use crate::issues::offline_workspaces;

async fn recorded_isolation(api: &Api, run_id: Uuid) -> Option<String> {
    sqlx::query_scalar("SELECT builder_isolation FROM factory_tickets WHERE run_id = $1")
        .bind(run_id)
        .fetch_one(api.db())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_line_can_ask_for_any_builder_isolation() {
    let api = Api::new().await;
    let repo = add_repo(&api).await;
    for mode in ["host", "locked", "container"] {
        let mut line = line_json("main", &[repo], "hold", 1);
        line["builderIsolation"] = json!(mode);
        let (status, body) = api
            .core("set_factory_lines", json!({ "lines": [line] }))
            .await;
        assert_eq!(status, StatusCode::OK, "{mode}: {body}");
    }
}

#[tokio::test]
async fn the_repo_floor_takes_any_mode_and_can_be_cleared() {
    let mut api = Api::new().await;
    let _root = offline_workspaces(&mut api);
    let repo = add_repo(&api).await;
    let path = format!("/api/repos/{repo}");

    for mode in ["locked", "container"] {
        let (status, body) = api
            .call("PATCH", &path, Some(json!({ "minBuilderIsolation": mode })))
            .await;
        assert_eq!(status, StatusCode::OK, "{mode}: {body}");
        assert_eq!(body["minBuilderIsolation"], mode);
    }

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
async fn a_locked_floor_on_a_repo_that_builds_as_the_user_fails_the_run_before_its_workspace() {
    let mut api = Api::new().await;
    let _root = offline_workspaces(&mut api);
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    let queued = queue(&api, repo, 3).await;
    tick(&api.state).await.unwrap();
    // Raised behind the route's back: locked needs the app identity, which
    // this repo doesn't use.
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
    assert_eq!(failed.ticket.workspace_id, None);
}

#[tokio::test]
async fn a_refused_build_fails_only_its_own_run() {
    let mut api = Api::new().await;
    let _root = offline_workspaces(&mut api);
    no_background_ticks(&mut api);
    let locked = add_repo(&api).await;
    let open = add_repo_named(&api, "gadget").await;
    // Two in flight, so both wait to build in the same tick.
    set_lines(&api, vec![line_json("main", &[locked, open], "hold", 2)]).await;
    let first = queue(&api, locked, 3).await;
    let second = queue(&api, open, 4).await;
    tick(&api.state).await.unwrap();
    // Raised behind the route's back. Locked needs the app identity, which
    // neither repo uses.
    sqlx::query("UPDATE repos SET min_builder_isolation = 'locked' WHERE id = $1")
        .bind(locked)
        .execute(api.db())
        .await
        .unwrap();
    // The first reported is the first claimed to build.
    for queued in [first.id, second.id] {
        report_refine(
            &api,
            queued,
            json!({ "verdict": "complete", "criteria": ["It works"] }),
        )
        .await;
    }

    // One tick refuses the first and still starts the second.
    tick(&api.state).await.unwrap();
    let failed = run(&api, first.id).await;
    assert_eq!(failed.status, "failed", "{:?}", failed.stage);
    let error = failed.error.unwrap_or_default();
    assert!(error.contains("GitHub App"), "{error}");
    assert_eq!(failed.ticket.workspace_id, None);
    let started = until("the second build's workspace", || async {
        let r = run(&api, second.id).await;
        r.ticket.workspace_id.is_some().then_some(r)
    })
    .await;
    assert_eq!(started.status, "building", "{:?}", started.error);
    assert_eq!(started.ticket.builder_isolation.as_deref(), Some("host"));
}

// ---- per-run metrics ----

const TRANSCRIPT: &str =
    include_str!("../../src/features/factory/metrics/fixtures/builder_session.jsonl");

/// Points the server at a Claude folder of the test's own.
fn claude_home(api: &mut Api) -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    api.state.claude_home = home.path().to_path_buf();
    home
}

/// Registers a Claude Code session in `workspace`, as its SessionStart hook
/// does, and returns its id.
async fn register_session(api: &Api, workspace: Uuid) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO workspace_agent_sessions (workspace_id, session_key, claude_session_id, pid)
         VALUES ($1, $2, $3, 1)",
    )
    .bind(workspace)
    .bind(format!("ws-claude:{workspace}"))
    .bind(id.to_string())
    .execute(api.db())
    .await
    .unwrap();
    id
}

/// Writes the fixture as the session's transcript where Claude Code keeps it.
async fn write_transcript(api: &Api, home: &std::path::Path, workspace: Uuid, id: Uuid) {
    let root: String = sqlx::query_scalar("SELECT root_path FROM workspaces WHERE id = $1")
        .bind(workspace)
        .fetch_one(api.db())
        .await
        .unwrap();
    let dir = home.join("projects").join(cc_project_dir_for(&root));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{id}.jsonl")), TRANSCRIPT).unwrap();
}

async fn builder_question(api: &Api, run_id: Uuid) {
    sqlx::query(
        "INSERT INTO factory_requests (run_id, kind, title, body_source, purpose)
         VALUES ($1, 'question', 'Which flag?', 'builder', 'question')",
    )
    .bind(run_id)
    .execute(api.db())
    .await
    .unwrap();
}

#[tokio::test]
async fn an_ended_build_records_its_metrics_once_from_its_transcripts() {
    let mut api = Api::new().await;
    let _root = offline_workspaces(&mut api);
    let home = claude_home(&mut api);
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    let queued = queue(&api, repo, 3).await;
    let workspace = tick_to_build(&api, queued.id).await;
    let session = register_session(&api, workspace).await;
    write_transcript(&api, home.path(), workspace, session).await;
    // A session id that isn't a UUID never reaches a path.
    sqlx::query(
        "INSERT INTO workspace_agent_sessions (workspace_id, session_key, claude_session_id, pid)
         VALUES ($1, 'ws-claude:x', '../../etc/passwd', 2)",
    )
    .bind(workspace)
    .execute(api.db())
    .await
    .unwrap();
    builder_question(&api, queued.id).await;
    assert!(
        fail_run(api.db(), queued.id, "the build broke")
            .await
            .unwrap()
    );

    // Just ended: its sessions may still be writing, so the tick waits.
    tick(&api.state).await.unwrap();
    let (_, body) = api
        .call("GET", &format!("/api/factory/runs/{}", queued.id), None)
        .await;
    assert!(body["metrics"].is_null(), "{body}");
    sqlx::query("UPDATE factory_runs SET finished_at = now() - interval '3 minutes' WHERE id = $1")
        .bind(queued.id)
        .execute(api.db())
        .await
        .unwrap();

    tick(&api.state).await.unwrap();
    let (_, body) = api
        .call("GET", &format!("/api/factory/runs/{}", queued.id), None)
        .await;
    let metrics = &body["metrics"];
    assert_eq!(metrics["builderIsolation"], "host", "{body}");
    assert_eq!(metrics["outcome"], "failed");
    assert_eq!(metrics["outcomeReason"], "the build broke");
    assert_eq!(metrics["reviewerFixRounds"], 0);
    // A `user` run's CI is followed by its ship stream, not counted here.
    assert!(metrics["ciFixRounds"].is_null());
    assert!(metrics["mergeSeconds"].is_null());
    assert!(metrics["buildSeconds"].is_number());
    assert_eq!(metrics["transcripts"], 1);
    assert_eq!(metrics["inputTokens"], 6);
    assert_eq!(metrics["outputTokens"], 1720);
    assert_eq!(metrics["cacheReadTokens"], 350_100);
    assert_eq!(metrics["cacheWriteTokens"], 32_010);
    assert_eq!(metrics["sandboxDenials"], 2);
    assert_eq!(metrics["missingToolCommands"], 2);
    assert_eq!(metrics["bellItems"], 1);

    // Written once: a second pass leaves it alone.
    assert!(!record_run(api.db(), home.path(), queued.id).await.unwrap());
}

#[tokio::test]
async fn a_run_without_a_transcript_records_null_counts_not_zeros() {
    let mut api = Api::new().await;
    let _root = offline_workspaces(&mut api);
    let home = claude_home(&mut api);
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    let queued = queue(&api, repo, 3).await;
    let workspace = tick_to_build(&api, queued.id).await;
    // Registered, but its transcript is gone.
    register_session(&api, workspace).await;
    assert!(fail_run(api.db(), queued.id, "gone").await.unwrap());

    assert!(record_run(api.db(), home.path(), queued.id).await.unwrap());
    let (_, body) = api
        .call("GET", &format!("/api/factory/runs/{}", queued.id), None)
        .await;
    let metrics = &body["metrics"];
    assert_eq!(metrics["transcripts"], 0, "{body}");
    for key in [
        "inputTokens",
        "outputTokens",
        "cacheReadTokens",
        "cacheWriteTokens",
        "sandboxDenials",
        "missingToolCommands",
        "firstCommitSeconds",
    ] {
        assert!(metrics[key].is_null(), "{key}: {body}");
    }
}

#[tokio::test]
async fn a_run_cancelled_before_building_records_no_mode_and_a_live_run_nothing() {
    let mut api = Api::new().await;
    let home = claude_home(&mut api);
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    let live = queue(&api, repo, 1).await;
    let cancelled = queue(&api, repo, 2).await;
    assert!(cancel_run(api.db(), cancelled.id).await.unwrap().is_some());

    assert!(!record_run(api.db(), home.path(), live.id).await.unwrap());
    assert!(
        record_run(api.db(), home.path(), cancelled.id)
            .await
            .unwrap()
    );
    let (_, body) = api
        .call("GET", &format!("/api/factory/runs/{}", cancelled.id), None)
        .await;
    assert_eq!(body["metrics"]["outcome"], "cancelled", "{body}");
    assert!(body["metrics"]["builderIsolation"].is_null());
    assert!(body["metrics"]["buildSeconds"].is_null());
    let (_, body) = api
        .call("GET", &format!("/api/factory/runs/{}", live.id), None)
        .await;
    assert!(body["metrics"].is_null(), "{body}");
}

#[tokio::test]
async fn a_run_reopened_while_its_metrics_are_read_gets_no_row() {
    let mut api = Api::new().await;
    let home = claude_home(&mut api);
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    let queued = queue(&api, repo, 1).await;
    assert!(cancel_run(api.db(), queued.id).await.unwrap().is_some());

    let mut tx = api.db().begin().await.unwrap();
    lock_run(&mut tx, queued.id).await.unwrap();
    let (pool, folder) = (api.db().clone(), home.path().to_path_buf());
    let record = tokio::spawn(async move { record_run(&pool, &folder, queued.id).await });
    until_waiting(api.db(), 1).await;
    // As a retry leaves it.
    sqlx::query("UPDATE factory_runs SET status = 'building', finished_at = NULL")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    assert!(!record.await.unwrap().unwrap());
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM factory_run_metrics")
        .fetch_one(api.db())
        .await
        .unwrap();
    assert_eq!(rows, 0);
}

#[tokio::test]
async fn a_run_that_ended_over_a_week_ago_skips_its_transcripts() {
    let mut api = Api::new().await;
    let _root = offline_workspaces(&mut api);
    let home = claude_home(&mut api);
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    let queued = queue(&api, repo, 3).await;
    let workspace = tick_to_build(&api, queued.id).await;
    let session = register_session(&api, workspace).await;
    write_transcript(&api, home.path(), workspace, session).await;
    assert!(fail_run(api.db(), queued.id, "old").await.unwrap());
    sqlx::query("UPDATE factory_runs SET finished_at = now() - interval '8 days' WHERE id = $1")
        .bind(queued.id)
        .execute(api.db())
        .await
        .unwrap();

    assert!(record_run(api.db(), home.path(), queued.id).await.unwrap());
    let (_, body) = api
        .call("GET", &format!("/api/factory/runs/{}", queued.id), None)
        .await;
    let metrics = &body["metrics"];
    assert_eq!(metrics["outcome"], "failed", "{body}");
    assert_eq!(metrics["transcripts"], 0);
    assert!(metrics["inputTokens"].is_null());
    assert!(metrics["sandboxDenials"].is_null());
}

#[tokio::test]
async fn a_line_snapshot_this_build_cant_read_fails_the_run_before_its_build() {
    let mut api = Api::new().await;
    let _root = offline_workspaces(&mut api);
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    let queued = queue(&api, repo, 3).await;
    tick(&api.state).await.unwrap();
    report_refine(
        &api,
        queued.id,
        json!({ "verdict": "complete", "criteria": ["It works"] }),
    )
    .await;
    // As a newer build could write: a mode this build doesn't know.
    sqlx::query(
        "UPDATE factory_runs
         SET line_config = jsonb_set(line_config, '{builderIsolation}', '\"sealed\"')
         WHERE id = $1",
    )
    .bind(queued.id)
    .execute(api.db())
    .await
    .unwrap();
    tick(&api.state).await.unwrap();
    let failed = until("the run to fail", || async {
        let r = run(&api, queued.id).await;
        (r.status == "failed").then_some(r)
    })
    .await;
    let error = failed.error.unwrap_or_default();
    assert!(error.contains("line settings can't be read"), "{error}");
    assert_eq!(failed.ticket.workspace_id, None);
    assert_eq!(recorded_isolation(&api, queued.id).await, None);
}

#[tokio::test]
async fn a_line_snapshot_this_build_cant_read_fails_the_run_before_planning() {
    let mut api = Api::new().await;
    let _root = offline_workspaces(&mut api);
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    let queued = queue(&api, repo, 3).await;
    sqlx::query(
        "UPDATE factory_runs SET line_config = jsonb_set(line_config, '{gateA}', '\"maybe\"')
         WHERE id = $1",
    )
    .bind(queued.id)
    .execute(api.db())
    .await
    .unwrap();
    tick(&api.state).await.unwrap();
    let failed = run(&api, queued.id).await;
    assert_eq!(failed.status, "failed");
    let error = failed.error.unwrap_or_default();
    assert!(error.contains("line settings can't be read"), "{error}");
}
