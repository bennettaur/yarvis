//! Ported from `sidecar/src/clipboard/{service,routes}.test.ts`. The
//! screening tests are unit tests in `features/clipboard/screening.rs`.

use axum::http::StatusCode;
use serde_json::{Value, json};
use yarvis_server::auth::Scope;
use yarvis_server::features::clipboard::*;

use crate::common::features::Api;

const MISSING: &str = "3f8a1c22-9b4e-4d2f-8a6c-1e5b7d9f0a31";

fn new(label: &str, content: &str) -> NewEntry {
    NewEntry {
        label: label.into(),
        content: content.into(),
        ..NewEntry::default()
    }
}

async fn list(api: &Api) -> Vec<ClipboardEntry> {
    list_entries(api.db(), &EntryFilter::default())
        .await
        .unwrap()
}

async fn search(api: &Api, query: &str) -> usize {
    let filter = EntryFilter {
        query: Some(query.into()),
        limit: None,
    };
    list_entries(api.db(), &filter).await.unwrap().len()
}

// --- service ---

#[tokio::test]
async fn creates_an_entry_with_sensible_defaults() {
    let api = Api::new().await;
    let entry = create_entry(
        api.db(),
        new("Staging identity", "3f8a1c22-9b4e-4d2f-8a6c-1e5b7d9f0a31"),
    )
    .await
    .unwrap();
    assert!(entry.tags.0.is_empty());
    assert!(!entry.pinned);
    assert_eq!(entry.use_count, 0);
    assert!(entry.last_used_at.is_none());
}

#[tokio::test]
async fn normalizes_tags_to_lowercase_without_duplicates() {
    let api = Api::new().await;
    let entry = create_entry(
        api.db(),
        NewEntry {
            tags: Some(vec![" K8s ".into(), "k8s".into(), "CLI".into(), "".into()]),
            ..new("Pods", "kubectl get pods")
        },
    )
    .await
    .unwrap();
    let mut tags = entry.tags.0;
    tags.sort();
    assert_eq!(tags, ["cli", "k8s"]);
}

#[tokio::test]
async fn refuses_to_store_text_that_looks_like_a_credential() {
    let api = Api::new().await;
    let err = create_entry(
        api.db(),
        new("totally fine", "ghp_abcdefghijklmnopqrstuvwxyz0123456789"),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, ClipboardError::CredentialRejected(_)));
    assert!(list(&api).await.is_empty());
}

#[tokio::test]
async fn refuses_an_edit_that_turns_an_entry_into_a_credential() {
    let api = Api::new().await;
    let entry = create_entry(api.db(), new("Notes", "nothing to see"))
        .await
        .unwrap();
    let err = update_entry(
        api.db(),
        entry.id,
        EntryPatch {
            content: Some("postgres://yarvis:hunter2@localhost:5432/db".into()),
            ..EntryPatch::default()
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(err, ClipboardError::CredentialRejected(_)));
    assert_eq!(list(&api).await[0].content, "nothing to see");
}

#[tokio::test]
async fn searches_label_content_and_tags_case_insensitively() {
    let api = Api::new().await;
    create_entry(
        api.db(),
        NewEntry {
            tags: Some(vec!["staging".into()]),
            ..new("Staging identity", "abc-123")
        },
    )
    .await
    .unwrap();
    create_entry(
        api.db(),
        NewEntry {
            tags: Some(vec!["k8s".into()]),
            ..new("Pods", "kubectl get pods")
        },
    )
    .await
    .unwrap();

    assert_eq!(search(&api, "identity").await, 1);
    assert_eq!(search(&api, "KUBECTL").await, 1);
    assert_eq!(search(&api, "k8s").await, 1);
    assert_eq!(search(&api, "nothing here").await, 0);
}

#[tokio::test]
async fn orders_pinned_first_then_most_recently_used() {
    let api = Api::new().await;
    let cold = create_entry(api.db(), new("Cold", "one")).await.unwrap();
    let used = create_entry(api.db(), new("Used", "two")).await.unwrap();
    let pinned = create_entry(
        api.db(),
        NewEntry {
            pinned: Some(true),
            ..new("Pinned", "three")
        },
    )
    .await
    .unwrap();
    mark_entry_used(api.db(), used.id).await.unwrap();

    let labels: Vec<_> = list(&api).await.into_iter().map(|e| e.label).collect();
    assert_eq!(labels, ["Pinned", "Used", "Cold"]);
    // Guard against the fixtures drifting into a different ordering by accident.
    assert_eq!([cold.pinned, pinned.pinned], [false, true]);
}

#[tokio::test]
async fn counts_uses_and_stamps_when_an_entry_was_last_copied() {
    let api = Api::new().await;
    let entry = create_entry(api.db(), new("Pods", "kubectl get pods"))
        .await
        .unwrap();
    mark_entry_used(api.db(), entry.id).await.unwrap();
    let used = mark_entry_used(api.db(), entry.id).await.unwrap().unwrap();
    assert_eq!(used.use_count, 2);
    assert!(used.last_used_at.is_some());
    // Copying is not an edit.
    assert_eq!(used.updated_at, entry.updated_at);
}

#[tokio::test]
async fn returns_none_for_missing_rows_rather_than_failing() {
    let api = Api::new().await;
    let missing = MISSING.parse().unwrap();
    let patch = EntryPatch {
        label: Some("x".into()),
        ..EntryPatch::default()
    };
    assert!(
        update_entry(api.db(), missing, patch)
            .await
            .unwrap()
            .is_none()
    );
    assert!(mark_entry_used(api.db(), missing).await.unwrap().is_none());
    assert!(delete_entry(api.db(), missing).await.unwrap().is_none());
}

// --- routes ---

async fn create(api: &Api, body: Value) -> (StatusCode, Value) {
    api.call("POST", "/api/clipboard/entries", Some(body)).await
}

async fn entries(api: &Api, query: &str) -> (StatusCode, Value) {
    api.get(&format!("/api/clipboard/entries{query}")).await
}

#[tokio::test]
async fn routes_require_authentication() {
    let api = Api::new().await;
    let (status, _) = api
        .call_as(None, "GET", "/api/clipboard/entries", None)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = api
        .call_as(
            None,
            "POST",
            "/api/clipboard/scan",
            Some(json!({ "items": [] })),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// The proxy asked for `read` on a GET and `chat` on anything else, and the
/// clipboard has no rule of its own in `SCOPE_RULES`.
#[tokio::test]
async fn routes_need_read_to_list_and_chat_to_change_or_scan() {
    let api = Api::new().await;
    let (_, created) = create(&api, json!({ "label": "Pods", "content": "kubectl" })).await;
    let id = created["id"].as_str().unwrap();
    let reader = api.token_with(&[Scope::Read]).await;
    let (status, _) = api
        .call_as(Some(&reader), "GET", "/api/clipboard/entries", None)
        .await;
    assert_eq!(status, StatusCode::OK);

    let writes = [
        (
            "POST",
            "/api/clipboard/entries".to_string(),
            json!({ "label": "x", "content": "y" }),
        ),
        (
            "PATCH",
            format!("/api/clipboard/entries/{id}"),
            json!({ "pinned": true }),
        ),
        (
            "POST",
            format!("/api/clipboard/entries/{id}/used"),
            json!({}),
        ),
        ("DELETE", format!("/api/clipboard/entries/{id}"), json!({})),
        (
            "POST",
            "/api/clipboard/scan".to_string(),
            json!({ "items": [] }),
        ),
    ];
    for (method, path, body) in writes {
        let (status, _) = api.call_as(Some(&reader), method, &path, Some(body)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
    }
    let (_, list) = entries(&api, "").await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["pinned"], false);
    assert_eq!(list[0]["useCount"], 0);

    let chat = api.token_with(&[Scope::Chat]).await;
    let (status, _) = api
        .call_as(
            Some(&chat),
            "POST",
            "/api/clipboard/scan",
            Some(json!({ "items": [] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn creates_and_lists_entries() {
    let api = Api::new().await;
    let (status, _) = create(
        &api,
        json!({
            "label": "Staging identity",
            "content": "3f8a1c22-9b4e-4d2f-8a6c-1e5b7d9f0a31",
            "tags": ["staging"],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (_, list) = entries(&api, "").await;
    assert_eq!(list.as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn narrows_the_list_by_query() {
    let api = Api::new().await;
    create(
        &api,
        json!({ "label": "Staging identity", "content": "abc-123" }),
    )
    .await;
    create(
        &api,
        json!({ "label": "Pods", "content": "kubectl get pods" }),
    )
    .await;

    let (_, list) = entries(&api, "?query=kubectl").await;
    let labels: Vec<_> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["label"].as_str().unwrap())
        .collect();
    assert_eq!(labels, ["Pods"]);
}

#[tokio::test]
async fn rejects_an_invalid_create_body() {
    let api = Api::new().await;
    let (status, _) = create(&api, json!({ "content": "no label" })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn refuses_a_credential_with_422_and_names_the_pattern() {
    let api = Api::new().await;
    let (status, body) = create(
        &api,
        json!({ "label": "prod key", "content": "ghp_abcdefghijklmnopqrstuvwxyz0123456789" }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["secret"]["kind"], "github-token");
    assert_eq!(body["secret"]["reason"], "looks like a GitHub token");
    // The refusal must not echo the credential back to the caller.
    assert!(!body["error"].as_str().unwrap().contains("ghp_"));
    assert!(list(&api).await.is_empty());
}

#[tokio::test]
async fn updates_marks_used_and_deletes_an_entry() {
    let api = Api::new().await;
    let (_, created) = create(
        &api,
        json!({ "label": "Pods", "content": "kubectl get pods" }),
    )
    .await;
    let id = created["id"].as_str().unwrap();

    let (_, patched) = api
        .call(
            "PATCH",
            &format!("/api/clipboard/entries/{id}"),
            Some(json!({ "pinned": true })),
        )
        .await;
    assert_eq!(patched["pinned"], true);

    let (_, used) = api
        .call("POST", &format!("/api/clipboard/entries/{id}/used"), None)
        .await;
    assert_eq!(used["useCount"], 1);

    let (status, deleted) = api
        .call("DELETE", &format!("/api/clipboard/entries/{id}"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(deleted["id"], id);

    let (_, list) = entries(&api, "").await;
    assert!(list.as_array().unwrap().is_empty());
}

#[tokio::test]
async fn answers_404_on_an_unknown_entry() {
    let api = Api::new().await;
    let (status, _) = api
        .call("DELETE", &format!("/api/clipboard/entries/{MISSING}"), None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn scans_a_batch_of_clipboard_history_without_storing_it() {
    let api = Api::new().await;
    let (_, body) = api
        .call(
            "POST",
            "/api/clipboard/scan",
            Some(json!({ "items": [
                { "id": "1", "text": "kubectl get pods" },
                { "id": "2", "text": "AKIAIOSFODNN7EXAMPLE" },
            ] })),
        )
        .await;
    assert_eq!(
        body["flagged"],
        json!([{ "id": "2", "kind": "aws-access-key-id", "reason": "looks like an AWS access key id" }])
    );
    let (_, list) = entries(&api, "").await;
    assert!(list.as_array().unwrap().is_empty());
}

#[tokio::test]
async fn serves_the_scan_route_with_no_database_ready() {
    let api = Api::without_db().await;
    let (status, body) = api
        .call(
            "POST",
            "/api/clipboard/scan",
            Some(json!({ "items": [{ "id": "1", "text": "AKIAIOSFODNN7EXAMPLE" }] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["flagged"][0]["id"], "1");
    // The sidecar answered `database not configured`; here the database is
    // configured but not reachable yet, which every ported route reports so.
    let (status, body) = entries(&api, "").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"], "database_unavailable");
}

// Added to the sidecar's routes.test.ts first, then ported.

#[tokio::test]
async fn rejects_entries_that_break_the_length_limits() {
    let api = Api::new().await;
    let long = |n: usize| "x".repeat(n);
    for body in [
        json!({ "label": "", "content": "x" }),
        json!({ "label": "x", "content": "" }),
        json!({ "label": long(201), "content": "x" }),
        json!({ "label": "x", "content": long(8001) }),
        json!({ "label": "x", "content": "x", "tags": ["t".repeat(41)] }),
        json!({ "label": "x", "content": "x", "tags": vec!["t"; 21] }),
        json!({ "label": "x", "content": "x", "tags": null }),
        json!({ "label": "x", "content": "x", "pinned": "yes" }),
    ] {
        let (status, _) = create(&api, body.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }
    let (status, _) = create(&api, json!({ "label": long(200), "content": long(8000) })).await;
    assert_eq!(status, StatusCode::CREATED);
}

#[tokio::test]
async fn counts_text_length_in_code_points() {
    let api = Api::new().await;
    // One code point but two UTF-16 units: zod 4's `.max()` counts it once.
    let (status, _) = create(
        &api,
        json!({ "label": "😀".repeat(200), "content": "😀".repeat(8000), "tags": ["😀".repeat(40)] }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _) = create(&api, json!({ "label": "😀".repeat(201), "content": "x" })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn rejects_a_list_query_that_breaks_its_limits() {
    let api = Api::new().await;
    for query in ["limit=0", "limit=501", "limit=1.5", "limit=abc", "limit="] {
        let (status, _) = entries(&api, &format!("?{query}")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}");
    }
    let (status, _) = entries(&api, &format!("?query={}", "q".repeat(201))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    for query in ["limit=500", "limit=1e2", "limit=%205%20", "query="] {
        let (status, _) = entries(&api, &format!("?{query}")).await;
        assert_eq!(status, StatusCode::OK, "{query}");
    }
}

#[tokio::test]
async fn caps_the_list_at_the_requested_limit() {
    let api = Api::new().await;
    create(&api, json!({ "label": "One", "content": "one" })).await;
    create(&api, json!({ "label": "Two", "content": "two" })).await;
    let (_, list) = entries(&api, "?limit=1").await;
    assert_eq!(list.as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn returns_the_entry_in_camel_case_with_normalized_tags() {
    let api = Api::new().await;
    let (_, entry) = create(
        &api,
        json!({ "label": "Pods", "content": "kubectl get pods", "tags": [" K8s "] }),
    )
    .await;
    let mut keys: Vec<_> = entry.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "content",
            "createdAt",
            "id",
            "label",
            "lastUsedAt",
            "pinned",
            "tags",
            "updatedAt",
            "useCount"
        ]
    );
    assert_eq!(entry["tags"], json!(["k8s"]));
    assert_eq!(entry["lastUsedAt"], Value::Null);
    let stamp = entry["createdAt"].as_str().unwrap();
    assert!(stamp.ends_with('Z') && stamp.len() == 24, "{stamp}");
}

#[tokio::test]
async fn refuses_an_edit_that_makes_an_entry_a_credential_with_422() {
    let api = Api::new().await;
    let (_, created) = create(&api, json!({ "label": "Notes", "content": "nothing" })).await;
    let id = created["id"].as_str().unwrap();
    let (status, body) = api
        .call(
            "PATCH",
            &format!("/api/clipboard/entries/{id}"),
            Some(json!({ "content": "postgres://yarvis:hunter2@localhost:5432/db" })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["secret"]["kind"], "credential-url");
    assert!(!body["error"].as_str().unwrap().contains("hunter2"));
    // Refused whether or not the entry exists, as the screen runs first.
    let (status, _) = api
        .call(
            "PATCH",
            &format!("/api/clipboard/entries/{MISSING}"),
            Some(json!({ "content": "postgres://yarvis:hunter2@localhost:5432/db" })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn answers_404_when_updating_or_marking_an_unknown_entry() {
    let api = Api::new().await;
    let (status, _) = api
        .call(
            "PATCH",
            &format!("/api/clipboard/entries/{MISSING}"),
            Some(json!({ "pinned": true })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = api
        .call(
            "POST",
            &format!("/api/clipboard/entries/{MISSING}/used"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // The sidecar answered 500 to an id that isn't a uuid; nothing can match.
    let (status, _) = api
        .call("POST", "/api/clipboard/entries/nope/used", None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn rejects_an_invalid_update_body_and_an_invalid_scan_body() {
    let api = Api::new().await;
    let (_, created) = create(&api, json!({ "label": "Notes", "content": "nothing" })).await;
    let path = format!("/api/clipboard/entries/{}", created["id"].as_str().unwrap());
    let (status, _) = api.call("PATCH", &path, Some(json!({ "label": "" }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let too_many: Vec<_> = (0..501)
        .map(|i| json!({ "id": i.to_string(), "text": "x" }))
        .collect();
    for body in [
        json!({}),
        json!({ "items": [{ "id": "", "text": "x" }] }),
        json!({ "items": [{ "id": "1" }] }),
        json!({ "items": too_many }),
    ] {
        let (status, _) = api.call("POST", "/api/clipboard/scan", Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
}

#[tokio::test]
async fn rejects_a_body_that_is_not_json() {
    let api = Api::new().await;
    let (_, created) = create(&api, json!({ "label": "Notes", "content": "nothing" })).await;
    let id = created["id"].as_str().unwrap();
    for (method, path) in [
        ("POST", "/api/clipboard/entries".to_string()),
        ("PATCH", format!("/api/clipboard/entries/{id}")),
        ("POST", "/api/clipboard/scan".to_string()),
    ] {
        let (status, _) = api.call_raw(method, &path, "not json").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{method} {path}");
    }
}

#[tokio::test]
async fn an_empty_patch_only_touches_updated_at() {
    let api = Api::new().await;
    let (_, created) = create(
        &api,
        json!({ "label": "Pods", "content": "kubectl", "tags": ["k8s"], "pinned": true }),
    )
    .await;
    let path = format!("/api/clipboard/entries/{}", created["id"].as_str().unwrap());
    let (status, patched) = api.call("PATCH", &path, Some(json!({}))).await;
    assert_eq!(status, StatusCode::OK);
    for field in [
        "id",
        "label",
        "content",
        "tags",
        "pinned",
        "useCount",
        "createdAt",
    ] {
        assert_eq!(patched[field], created[field], "{field}");
    }
    assert!(patched["updatedAt"].as_str() >= created["updatedAt"].as_str());
}
