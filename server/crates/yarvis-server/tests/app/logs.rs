//! Ported from `sidecar/src/logs/routes.test.ts`.

use axum::http::StatusCode;
use yarvis_server::features::logs::{LogLevel, LogTail};

use crate::common::features::Api;

/// An app with no database and a log tail of its own, so other tests' lines
/// don't show up.
async fn api() -> (Api, LogTail) {
    let mut api = Api::without_db().await;
    let tail = LogTail::new();
    api.state.log_tail = tail.clone();
    (api, tail)
}

fn messages(body: &serde_json::Value) -> Vec<&str> {
    body["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["message"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn returns_the_tail_and_the_scopes_seen_without_a_database() {
    let (api, tail) = api().await;
    tail.record(LogLevel::Error, "[chat] model error: nope");
    tail.record(LogLevel::Debug, "[mcp] connected");

    let (status, body) = api.get("/api/logs").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(messages(&body), ["model error: nope", "connected"]);
    assert_eq!(body["scopes"], serde_json::json!(["chat", "mcp"]));
    let entry = &body["entries"][0];
    assert_eq!(entry["level"], "error");
    assert_eq!(entry["scope"], "chat");
    assert!(entry["seq"].is_u64());
    assert!(entry["at"].as_str().unwrap().ends_with('Z'));
}

#[tokio::test]
async fn applies_the_level_filter() {
    let (api, tail) = api().await;
    tail.record(LogLevel::Debug, "[chat] noisy");
    tail.record(LogLevel::Error, "[chat] broken");

    let (_, body) = api.get("/api/logs?minLevel=warn").await;
    assert_eq!(messages(&body), ["broken"]);
}

#[tokio::test]
async fn applies_the_scope_text_cursor_and_limit_filters() {
    let (api, tail) = api().await;
    tail.record(LogLevel::Info, "[chat] one");
    tail.record(LogLevel::Info, "[mcp] two");
    tail.record(LogLevel::Info, "[mcp] three");

    let (_, body) = api.get("/api/logs?scope=mcp&limit=1").await;
    assert_eq!(messages(&body), ["three"]);
    let (_, body) = api.get("/api/logs?contains=TW").await;
    assert_eq!(messages(&body), ["two"]);
    let (_, all) = api.get("/api/logs").await;
    let first = all["entries"][0]["seq"].as_u64().unwrap();
    let (_, body) = api.get(&format!("/api/logs?after={first}")).await;
    assert_eq!(messages(&body), ["two", "three"]);
}

#[tokio::test]
async fn rejects_an_unknown_level_rather_than_silently_ignoring_it() {
    let (api, _) = api().await;
    let (status, _) = api.get("/api/logs?minLevel=loud").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn rejects_values_past_the_sidecars_limits() {
    let (api, _) = api().await;
    for query in [
        "limit=0",
        "limit=2001",
        "limit=x",
        "after=-1",
        "after=1.5",
        &format!("scope={}", "a".repeat(33)),
        &format!("contains={}", "a".repeat(201)),
    ] {
        let (status, _) = api.get(&format!("/api/logs?{query}")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}");
    }
}

#[tokio::test]
async fn needs_the_bearer_token() {
    let (api, _) = api().await;
    let (status, _) = api.call_as(None, "GET", "/api/logs", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn the_app_state_reads_the_process_tail_by_default() {
    let api = Api::without_db().await;
    let marker = format!("[logs-test] {}", uuid::Uuid::new_v4());
    LogTail::global().record(LogLevel::Info, &marker);
    let (_, body) = api.get("/api/logs?scope=logs-test").await;
    assert!(messages(&body).iter().any(|m| marker.ends_with(m)));
}
