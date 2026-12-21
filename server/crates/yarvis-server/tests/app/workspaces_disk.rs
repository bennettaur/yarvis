//! Disk space for workspaces: `/api/workspaces/disk`, the build-folder scan
//! and cleanup, and the `disk-watchdog` job.

use std::path::PathBuf;

use axum::http::StatusCode;
use chrono::Utc;
use serde_json::{Value, json};
use uuid::Uuid;
use yarvis_server::auth::Scope;
use yarvis_server::features::attention::service::{
    AttentionItem, AttentionStatus, ListAttention, list_attention,
};
use yarvis_server::features::jobs::registry::find_job;
use yarvis_server::features::jobs::scheduler::{JobTrigger, run_job};

use crate::common::features::Api;

/// A workspace row whose folder (under the app's workspaces root) holds a
/// repo with a Cargo build folder. Returns its id and the build folder.
async fn seed_workspace(api: &Api, slug: &str, status: &str) -> (Uuid, PathBuf) {
    let folder = api.state.workspaces.root().join(slug);
    std::fs::create_dir_all(folder.join("repo/target/debug")).unwrap();
    std::fs::write(folder.join("repo/Cargo.toml"), "[package]\n").unwrap();
    std::fs::write(folder.join("repo/target/debug/app"), vec![0u8; 8192]).unwrap();
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO workspaces (name, slug, root_path, status)
         VALUES ($1, $1, $2, $3::text::workspace_status) RETURNING id",
    )
    .bind(slug)
    .bind(folder.to_string_lossy().as_ref())
    .bind(status)
    .fetch_one(api.db())
    .await
    .unwrap();
    // Canonical, as the scan reports it: the temp folder sits behind a
    // symlink on macOS.
    (
        id,
        std::fs::canonicalize(folder.join("repo/target")).unwrap(),
    )
}

fn folder_for(scan: &Value, id: Uuid) -> &Value {
    scan["folders"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["workspaceId"] == id.to_string())
        .unwrap_or_else(|| panic!("no folder for {id}: {scan}"))
}

#[tokio::test]
async fn status_reports_the_watched_volumes_and_the_default_thresholds() {
    let api = Api::new().await;
    let (status, body) = api.get("/api/workspaces/disk").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let volumes = body["volumes"].as_array().unwrap();
    assert!(!volumes.is_empty(), "{body}");
    assert!(volumes[0]["availableBytes"].as_u64().is_some(), "{body}");
    assert!(volumes[0]["totalBytes"].as_u64().unwrap() > 0, "{body}");
    assert_eq!(body["thresholds"]["warningBytes"], 100_000_000_000u64);
    assert_eq!(body["thresholds"]["criticalBytes"], 25_000_000_000u64);
    assert!(body["level"].is_string(), "{body}");
}

#[tokio::test]
async fn cleanup_removes_only_the_build_folders_of_archived_workspaces() {
    let api = Api::new().await;
    let (archived, archived_target) = seed_workspace(&api, "done", "archived").await;
    let (active, active_target) = seed_workspace(&api, "busy", "active").await;

    let (status, scan) = api.get("/api/workspaces/disk/build-folders").await;
    assert_eq!(status, StatusCode::OK, "{scan}");
    let done = folder_for(&scan, archived);
    assert_eq!(done["cleanReason"], "archived");
    assert_eq!(done["kind"], "cargo");
    assert_eq!(done["path"], archived_target.to_string_lossy().as_ref());
    assert!(done["bytes"].as_u64().unwrap() >= 8192, "{scan}");
    // An active workspace with no merged PR still needs its build.
    assert_eq!(folder_for(&scan, active)["cleanReason"], Value::Null);

    let (status, outcome) = api
        .call(
            "POST",
            "/api/workspaces/disk/build-folders/clean",
            Some(json!({"workspaceIds": [archived, active]})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{outcome}");
    assert!(!archived_target.exists());
    assert!(
        active_target.exists(),
        "an active workspace's build was removed"
    );
    // The manifest beside it is source, never touched.
    assert!(
        archived_target
            .parent()
            .unwrap()
            .join("Cargo.toml")
            .exists()
    );
    assert_eq!(outcome["removed"].as_array().unwrap().len(), 1, "{outcome}");
    assert!(outcome["freedBytes"].as_u64().unwrap() >= 8192, "{outcome}");
    assert_eq!(outcome["skipped"][0]["workspaceId"], active.to_string());
}

/// Adds a repo to the workspace with a cached PR in `state` (or none).
async fn add_repo(api: &Api, workspace: Uuid, name: &str, pr_state: Option<&str>) {
    let repo: Uuid = sqlx::query_scalar(
        "INSERT INTO repos (name, owner, repo, clone_url, primary_clone_path)
         VALUES ($1, 'o', $1, $2, $3) RETURNING id",
    )
    .bind(name)
    .bind(format!("https://github.com/o/{name}.git"))
    .bind(format!("/tmp/primary-{name}"))
    .fetch_one(api.db())
    .await
    .unwrap();
    let branch = format!("yarvis/{name}");
    let workspace_repo: Uuid = sqlx::query_scalar(
        "INSERT INTO workspace_repos (workspace_id, repo_id, branch, base_branch, worktree_path, status)
         VALUES ($1, $2, $3, 'main', $4, 'ready') RETURNING id",
    )
    .bind(workspace)
    .bind(repo)
    .bind(&branch)
    .bind(format!("/tmp/{name}"))
    .fetch_one(api.db())
    .await
    .unwrap();
    if let Some(state) = pr_state {
        sqlx::query(
            "INSERT INTO workspace_repo_pr (workspace_repo_id, pr_number, pr_state, head_branch)
             VALUES ($1, 7, $2, $3)",
        )
        .bind(workspace_repo)
        .bind(state)
        .bind(&branch)
        .execute(api.db())
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn a_workspace_is_cleanable_once_every_repo_has_merged() {
    let api = Api::new().await;
    let (merged, merged_target) = seed_workspace(&api, "landed", "active").await;
    add_repo(&api, merged, "landed-a", Some("merged")).await;
    let (half, half_target) = seed_workspace(&api, "half", "active").await;
    add_repo(&api, half, "half-a", Some("merged")).await;
    add_repo(&api, half, "half-b", None).await;

    let (_, scan) = api.get("/api/workspaces/disk/build-folders").await;
    assert_eq!(folder_for(&scan, merged)["cleanReason"], "merged");
    assert_eq!(folder_for(&scan, half)["cleanReason"], Value::Null);

    let (status, outcome) = api
        .call(
            "POST",
            "/api/workspaces/disk/build-folders/clean",
            Some(json!({"workspaceIds": [merged, half]})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{outcome}");
    assert!(!merged_target.exists());
    assert!(
        half_target.exists(),
        "a repo without a merged PR lost its build"
    );
}

#[tokio::test]
async fn cleanup_leaves_the_shared_cargo_folder_even_inside_a_workspace() {
    let api = Api::new().await;
    let (archived, target) = seed_workspace(&api, "shared", "archived").await;
    api.state
        .settings
        .set_shared_cargo_target_dir(Some(target.to_string_lossy().into_owned()))
        .unwrap();
    let (status, outcome) = api
        .call(
            "POST",
            "/api/workspaces/disk/build-folders/clean",
            Some(json!({"workspaceIds": [archived]})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{outcome}");
    assert!(target.exists());
}

#[tokio::test]
async fn cleanup_never_follows_a_workspace_folder_outside_the_workspaces_root() {
    let api = Api::new().await;
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("repo/target");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(outside.path().join("repo/Cargo.toml"), "").unwrap();
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO workspaces (name, slug, root_path, status)
         VALUES ('odd', 'odd', $1, 'archived') RETURNING id",
    )
    .bind(outside.path().to_string_lossy().as_ref())
    .fetch_one(api.db())
    .await
    .unwrap();

    let (status, _) = api
        .call(
            "POST",
            "/api/workspaces/disk/build-folders/clean",
            Some(json!({"workspaceIds": [id]})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(target.exists());
}

#[tokio::test]
async fn cleanup_needs_admin() {
    let api = Api::new().await;
    let chat = api.token_with(&[Scope::Read, Scope::Chat]).await;
    let (status, _) = api
        .call_as(
            Some(&chat),
            "POST",
            "/api/workspaces/disk/build-folders/clean",
            Some(json!({"workspaceIds": []})),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

async fn low_space_items(api: &Api, status: AttentionStatus) -> Vec<AttentionItem> {
    list_attention(
        api.db(),
        &ListAttention {
            status: Some(status),
            ..ListAttention::default()
        },
    )
    .await
    .unwrap()
    .into_iter()
    .filter(|item| item.session_key.as_deref() == Some("raise:system:disk:low-space"))
    .collect()
}

async fn run_watchdog(api: &Api) {
    let job = find_job("disk-watchdog").expect("the watchdog is a built-in job");
    run_job(&job, &api.state, Utc::now(), JobTrigger::Manual)
        .await
        .unwrap();
}

#[tokio::test]
async fn the_watchdog_warns_once_under_the_threshold_and_resolves_when_space_returns() {
    let api = Api::new().await;
    // No disk has 100 TB free, so this is always under the warning line.
    api.state
        .settings
        .set_disk_thresholds(Some(100_000), Some(0))
        .unwrap();
    run_watchdog(&api).await;
    let pending = low_space_items(&api, AttentionStatus::Pending).await;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].title, "Disk space is running low");

    // A second run at the same level doesn't ring again.
    run_watchdog(&api).await;
    assert_eq!(
        low_space_items(&api, AttentionStatus::Pending).await.len(),
        1
    );

    api.state
        .settings
        .set_disk_thresholds(Some(0), Some(0))
        .unwrap();
    run_watchdog(&api).await;
    assert!(
        low_space_items(&api, AttentionStatus::Pending)
            .await
            .is_empty()
    );
    assert_eq!(
        low_space_items(&api, AttentionStatus::Resolved).await.len(),
        1
    );
}
