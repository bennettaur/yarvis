//! Tests for the startup sequence and readiness: `/api/sidecar/health`,
//! `/api/sidecar/api/status` and `/api/sidecar/api/db/health`, which must
//! answer as the sidecar's did so no client changes.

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
    let mut request = Request::builder().uri(path).header("host", "localhost");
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

/// Through the whole app, so the `/api/sidecar/api` nest or the proxy can't
/// shadow these routes.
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
