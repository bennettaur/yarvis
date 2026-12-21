//! Tests for the startup sequence and readiness: `/api/sidecar/health`,
//! `/api/sidecar/api/status`, `/api/sidecar/api/db/health` and
//! `/api/sidecar/api/startup/retry`, which clients depend on.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use yarvis_server::features::startup::{self, Phase};
use yarvis_server::secret_blob::{SecretBlob, Store as SecretStore};
use yarvis_server::secret_store::memory::MemoryBackend;
use yarvis_server::settings::SettingsStore;

use crate::common::features::Api;

/// `path` is the full path a client sends, such as `/api/sidecar/health`.
async fn get(api: &Api, path: &str, token: Option<&str>) -> (StatusCode, Value) {
    send(api, "GET", path, token).await
}

async fn send(api: &Api, method: &str, path: &str, token: Option<&str>) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header("host", "localhost");
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let response = startup::router(&api.state)
        .with_state(api.state.clone())
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn health(api: &Api) -> Value {
    let (status, body) = get(api, "/api/sidecar/health", Some(&api.token)).await;
    assert_eq!(status, StatusCode::OK);
    body
}

// /health

#[tokio::test]
async fn reports_migrating_until_startup_is_done() {
    let api = Api::without_db().await;
    let body = health(&api).await;
    assert_eq!(body["status"], "ok");
    assert_eq!(body["service"], "yarvis-sidecar");
    assert_eq!(body["ready"], false);
    assert_eq!(body["phase"], "migrating");
    assert!(body["uptimeMs"].is_u64());
    assert!(body.get("error").is_none());
}

#[tokio::test]
async fn reports_ready_once_startup_sets_it() {
    let api = Api::without_db().await;
    api.state.readiness.set(Phase::Ready);
    let body = health(&api).await;
    assert_eq!(body["ready"], true);
    assert_eq!(body["phase"], "ready");
}

#[tokio::test]
async fn reports_a_failed_startup_with_the_credentials_redacted() {
    let api = Api::without_db().await;
    api.state
        .readiness
        .fail("connect failed: postgres://yarvis:hunter2@db.internal:5432/yarvis");
    let body = health(&api).await;
    assert_eq!(body["ready"], false);
    assert_eq!(body["phase"], "error");
    let error = body["error"].as_str().unwrap();
    assert!(error.starts_with("connect failed"), "{error}");
    assert!(!error.contains("hunter2"), "{error}");
}

#[tokio::test]
async fn counts_uptime_from_the_start() {
    let api = Api::without_db().await;
    let first = health(&api).await["uptimeMs"].as_u64().unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let second = health(&api).await["uptimeMs"].as_u64().unwrap();
    assert!(second > first, "{first} then {second}");
}

#[tokio::test]
async fn asks_for_a_device_token_as_the_proxy_did() {
    let api = Api::without_db().await;
    for path in [
        "/api/sidecar/health",
        "/api/sidecar/api/status",
        "/api/sidecar/api/db/health",
    ] {
        let (status, _) = get(&api, path, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}");
    }
}

// /api/startup/retry

const RETRY: &str = "/api/sidecar/api/startup/retry";

/// The loading screen's Retry after a failed migration: health goes back to
/// migrating and startup is woken to run the migrations again.
#[tokio::test]
async fn a_retry_after_a_failed_startup_wakes_startup_and_reports_migrating() {
    let api = Api::without_db().await;
    api.state.readiness.fail("migration 3 failed");

    let (status, _) = send(&api, "POST", RETRY, Some(&api.token)).await;

    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(health(&api).await["phase"], "migrating");
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        api.state.readiness.retry_requested(),
    )
    .await
    .expect("startup is woken to retry");
}

/// Only a failed startup is retried, so a second run never starts beside one
/// in progress or after a successful one.
#[tokio::test]
async fn a_retry_is_refused_unless_startup_failed() {
    let api = Api::without_db().await;
    let (status, _) = send(&api, "POST", RETRY, Some(&api.token)).await;
    assert_eq!(status, StatusCode::CONFLICT);

    api.state.readiness.set(Phase::Ready);
    let (status, _) = send(&api, "POST", RETRY, Some(&api.token)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(api.state.readiness.phase(), Phase::Ready);

    let (status, _) = send(&api, "POST", RETRY, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

// /api/status

#[tokio::test]
async fn reports_which_providers_have_a_key() {
    let mut api = Api::without_db().await;
    let dir = tempfile::tempdir().unwrap();
    api.state.secrets = SecretBlob::with_store(
        SecretStore {
            label: "the fake store",
            backend: MemoryBackend::holding(
                r#"{ "anthropic_api_key": "sk-ant", "gemini_api_key": "" }"#,
            ),
        },
        SettingsStore::new(dir.path().join("settings.json")),
    );
    let env = |var: &str| (var == "CEREBRAS_API_KEY").then(|| "from-env".to_string());
    assert_eq!(
        startup::status(&api.state, env).await,
        json!({
            "service": "yarvis-sidecar",
            "databaseConfigured": true,
            "providers": {
                "anthropic": true,
                // Saved empty counts as not set.
                "gemini": false,
                "cerebras": true,
                "huggingface": false,
            },
        })
    );
}

#[tokio::test]
async fn serves_the_status_at_the_sidecars_path() {
    let api = Api::without_db().await;
    let (status, body) = get(&api, "/api/sidecar/api/status", Some(&api.token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["service"], "yarvis-sidecar");
    assert!(body["providers"]["anthropic"].is_boolean());
}

/// Through the whole app, so the `/api/sidecar/api` nest can't shadow these
/// routes.
#[tokio::test]
async fn the_app_serves_health_and_status_itself() {
    let api = Api::new().await;
    let (status, body) = api.get("/health").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["phase"].is_string(), "{body}");
    let (status, body) = api.get("/api/status").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["service"], "yarvis-sidecar");
    let (status, body) = api.get("/api/db/health").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["reachable"].is_boolean(), "{body}");
}

// /api/db/health

#[tokio::test]
async fn reports_the_database_reachable() {
    let api = Api::new().await;
    let (status, body) = get(&api, "/api/sidecar/api/db/health", Some(&api.token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "configured": true, "reachable": true }));
}

#[tokio::test]
async fn reports_the_database_unreachable_before_it_is_ready() {
    let api = Api::without_db().await;
    let (_, body) = get(&api, "/api/sidecar/api/db/health", Some(&api.token)).await;
    assert_eq!(body, json!({ "configured": true, "reachable": false }));
}

// Background work

/// A second instance sharing the database still becomes ready, but runs none
/// of the work singular to the machine or the database. The built-in tool sync
/// is awaited behind the same gate as the scheduler, poller and loops, so no
/// built-in rows means the gate held.
#[tokio::test]
async fn an_instance_without_background_workers_is_ready_and_starts_none_of_them() {
    let api = Api::new().await;
    let mut state = api.state.clone();
    state.instance = yarvis_server::instance::Instance {
        name: "second".into(),
        background_workers: false,
    };

    startup::run(state, chrono::Utc::now()).await;

    assert_eq!(api.state.readiness.phase(), Phase::Ready);
    let builtins: i64 =
        sqlx::query_scalar("SELECT count(*) FROM agent_tools WHERE source = 'builtin'")
            .fetch_one(api.db())
            .await
            .unwrap();
    assert_eq!(builtins, 0);
}

// Channel relay sweep

/// The entries a packaged build before the Rust server wrote.
fn stale_mcp_json() -> Value {
    json!({
        "mcpServers": {
            "yarvis": { "type": "http", "url": "http://127.0.0.1:${YARVIS_SIDECAR_PORT}/mcp" },
            "yarvis-channel": {
                "command": "/Applications/Yarvis.app/Contents/MacOS/yarvis-sidecar",
                "args": ["channel-relay"],
            },
        },
    })
}

/// A workspace whose root, under the test's own workspaces folder, holds a
/// `.mcp.json` with stale entries.
async fn seed_workspace(api: &Api, slug: &str, archived: bool) -> std::path::PathBuf {
    let root = api.state.workspaces.root().join(slug);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join(".mcp.json"), stale_mcp_json().to_string()).unwrap();
    sqlx::query(
        "INSERT INTO workspaces (name, slug, root_path, status, archived_at)
         VALUES ($1, $1, $2, $3::workspace_status, CASE WHEN $4 THEN now() END)",
    )
    .bind(slug)
    .bind(root.to_string_lossy().as_ref())
    .bind(if archived { "archived" } else { "active" })
    .bind(archived)
    .execute(api.db())
    .await
    .unwrap();
    root
}

fn read_mcp_json(root: &std::path::Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(root.join(".mcp.json")).unwrap()).unwrap()
}

/// Runs startup as the instance that owns the background work.
async fn run_startup(api: &Api) {
    let mut state = api.state.clone();
    state.instance = yarvis_server::instance::Instance {
        name: "main".into(),
        background_workers: true,
    };
    startup::run(state, chrono::Utc::now()).await;
}

#[tokio::test]
async fn startup_points_open_workspaces_channel_relay_at_this_server_and_leaves_archived_ones() {
    let api = Api::new().await;
    api.state.settings.set_channel_messaging(true).unwrap();
    let open = seed_workspace(&api, "open", false).await;
    let archived = seed_workspace(&api, "archived", true).await;

    run_startup(&api).await;

    let relay = yarvis_server::features::workspaces::mcp_config::current_relay_command().unwrap();
    let entry = &read_mcp_json(&open)["mcpServers"]["yarvis-channel"];
    assert_eq!(entry["command"], json!(relay.command));
    assert_eq!(entry["args"], json!(["channel-relay"]));
    assert_eq!(
        read_mcp_json(&open)["mcpServers"]["yarvis"]["url"],
        "http://127.0.0.1:${YARVIS_SERVER_PORT:-0}/mcp"
    );
    assert_eq!(read_mcp_json(&archived), stale_mcp_json());
}

#[tokio::test]
async fn startup_drops_the_channel_relay_from_open_workspaces_while_channel_messaging_is_off() {
    let api = Api::new().await;
    let open = seed_workspace(&api, "open", false).await;
    let archived = seed_workspace(&api, "archived", true).await;

    run_startup(&api).await;

    let servers = &read_mcp_json(&open)["mcpServers"];
    assert!(servers.get("yarvis-channel").is_none(), "{servers}");
    assert_eq!(read_mcp_json(&archived), stale_mcp_json());
}
