//! Ported from `sidecar/src/attention/service.test.ts` and the read and
//! mutate half of `routes.test.ts` (the ingest and permission routes stay in
//! the sidecar), plus tests of the Postgres bridge that feeds the stream.

use std::time::Duration;

use axum::body::{Body, BodyDataStream};
use axum::http::{Request, StatusCode};
use futures_util::StreamExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;
use yarvis_server::app;
use yarvis_server::auth::{Scope, create_device};
use yarvis_server::db_notify::DbNotice;
use yarvis_server::features::attention::*;

use crate::common::features::Api;

const WORKSPACE_ID: &str = "11111111-1111-1111-1111-111111111111";

fn workspace_id() -> Uuid {
    Uuid::parse_str(WORKSPACE_ID).unwrap()
}

fn base() -> NewAttention {
    NewAttention {
        session_key: Some("ws-claude:w1".into()),
        ..NewAttention::new(
            AttentionSource::ClaudeHook,
            AttentionKind::Permission,
            AttentionCategory::Build,
            "Fix API",
        )
    }
}

fn with(session_key: &str, kind: AttentionKind) -> NewAttention {
    NewAttention {
        session_key: Some(session_key.into()),
        kind,
        ..base()
    }
}

/// A workspace row the foreign key on `attention_items.workspace_id` can reference.
async fn seed_workspace(api: &Api, name: &str) {
    sqlx::query(
        "INSERT INTO workspaces (id, name, slug, status, root_path)
         VALUES ($1, $2, $2, 'active', '/tmp/ws')",
    )
    .bind(workspace_id())
    .bind(name)
    .execute(api.db())
    .await
    .unwrap();
}

/// An item as the sidecar's other modules write it: straight to the table,
/// with nothing in this process told about it.
async fn insert_item(api: &Api, session_key: &str, kind: &str) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO attention_items (source, session_key, kind, category, title)
         VALUES ('system', $1, $2::attention_kind, 'general', 'Item') RETURNING id",
    )
    .bind(session_key)
    .bind(kind)
    .fetch_one(api.db())
    .await
    .unwrap()
}

async fn pending(api: &Api) -> Vec<AttentionItem> {
    list(api, AttentionStatus::Pending).await
}

async fn list(api: &Api, status: AttentionStatus) -> Vec<AttentionItem> {
    list_attention(
        api.db(),
        &ListAttention {
            status: Some(status),
            ..ListAttention::default()
        },
    )
    .await
    .unwrap()
}

fn ids(rows: &Value) -> Vec<&str> {
    rows.as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap())
        .collect()
}

// ---- service ----

#[tokio::test]
async fn coalesces_a_re_prompt_into_one_pending_row_per_session_and_kind() {
    let api = Api::new().await;
    for body in ["first", "second"] {
        create_attention(
            api.db(),
            NewAttention {
                body: Some(body.into()),
                ..base()
            },
        )
        .await
        .unwrap();
    }
    let pending = pending(&api).await;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].body.as_deref(), Some("second"));
}

#[tokio::test]
async fn keeps_distinct_kinds_for_the_same_session_as_separate_items() {
    let api = Api::new().await;
    create_attention(api.db(), with("ws-claude:w1", AttentionKind::Permission))
        .await
        .unwrap();
    create_attention(api.db(), with("ws-claude:w1", AttentionKind::Idle))
        .await
        .unwrap();
    assert_eq!(pending(&api).await.len(), 2);
}

#[tokio::test]
async fn resolves_a_sessions_other_pending_items_when_it_completes() {
    let api = Api::new().await;
    create_attention(api.db(), with("ws-claude:w1", AttentionKind::Permission))
        .await
        .unwrap();
    create_attention(api.db(), with("ws-claude:w1", AttentionKind::Completed))
        .await
        .unwrap();
    let kinds = |rows: Vec<AttentionItem>| rows.into_iter().map(|r| r.kind).collect::<Vec<_>>();
    assert_eq!(kinds(pending(&api).await), [AttentionKind::Completed]);
    assert_eq!(
        kinds(list(&api, AttentionStatus::Resolved).await),
        [AttentionKind::Permission]
    );
}

#[tokio::test]
async fn does_not_coalesce_sourceless_items() {
    let api = Api::new().await;
    for _ in 0..2 {
        create_attention(
            api.db(),
            NewAttention::new(
                AttentionSource::ChatAgent,
                AttentionKind::Info,
                AttentionCategory::General,
                "Chat",
            ),
        )
        .await
        .unwrap();
    }
    assert_eq!(pending(&api).await.len(), 2);
}

#[tokio::test]
async fn lists_newest_first_by_the_seq_cursor() {
    let api = Api::new().await;
    let a = create_attention(api.db(), with("ws-claude:a", AttentionKind::Permission))
        .await
        .unwrap();
    let b = create_attention(api.db(), with("ws-claude:b", AttentionKind::Permission))
        .await
        .unwrap();
    let order: Vec<_> = pending(&api).await.into_iter().map(|r| r.id).collect();
    assert_eq!(order, [b.id, a.id]);
}

#[tokio::test]
async fn stamps_read_at_and_resolved_at_on_status_changes() {
    let api = Api::new().await;
    let item = create_attention(api.db(), base()).await.unwrap();
    let read = update_attention_status(api.db(), item.id, AttentionStatus::Read)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(read.status, AttentionStatus::Read);
    assert!(read.read_at.is_some());
    let dismissed = update_attention_status(api.db(), item.id, AttentionStatus::Dismissed)
        .await
        .unwrap()
        .unwrap();
    assert!(dismissed.resolved_at.is_some());
    assert!(
        update_attention_status(api.db(), Uuid::nil(), AttentionStatus::Read)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn clears_every_pending_item_a_workspace_raised_whichever_session_raised_it() {
    let api = Api::new().await;
    seed_workspace(&api, "Fix API").await;
    for (session_key, kind) in [
        (
            format!("ws-claude:{WORKSPACE_ID}"),
            AttentionKind::Permission,
        ),
        (format!("ws:{WORKSPACE_ID}/t2/p1"), AttentionKind::Idle),
    ] {
        create_attention(
            api.db(),
            NewAttention {
                workspace_id: Some(workspace_id()),
                ..with(&session_key, kind)
            },
        )
        .await
        .unwrap();
    }
    let untouched = create_attention(api.db(), with("ws-claude:other", AttentionKind::Permission))
        .await
        .unwrap();

    let scope = AttentionScope {
        workspace_id: Some(workspace_id()),
        ..AttentionScope::default()
    };
    let cleared = clear_attention_scope(api.db(), scope, AttentionStatus::Read)
        .await
        .unwrap();
    assert_eq!(cleared.len(), 2);
    assert!(cleared.iter().all(|row| row.read_at.is_some()));
    let left: Vec<_> = pending(&api).await.into_iter().map(|r| r.id).collect();
    assert_eq!(left, [untouched.id]);
}

#[tokio::test]
async fn clears_just_one_session_when_scoped_to_it() {
    let api = Api::new().await;
    for key in ["tab:terminal/t1/p1", "tab:terminal/t2/p1"] {
        create_attention(api.db(), with(key, AttentionKind::Permission))
            .await
            .unwrap();
    }
    let scope = AttentionScope {
        session_key: Some("tab:terminal/t1/p1"),
        ..AttentionScope::default()
    };
    clear_attention_scope(api.db(), scope, AttentionStatus::Dismissed)
        .await
        .unwrap();
    let left: Vec<_> = pending(&api)
        .await
        .into_iter()
        .map(|r| r.session_key.unwrap())
        .collect();
    assert_eq!(left, ["tab:terminal/t2/p1"]);
}

#[tokio::test]
async fn leaves_already_cleared_items_alone_and_matches_nothing_for_an_empty_scope() {
    let api = Api::new().await;
    let item = create_attention(api.db(), base()).await.unwrap();
    update_attention_status(api.db(), item.id, AttentionStatus::Dismissed)
        .await
        .unwrap();
    let scope = AttentionScope {
        session_key: Some("ws-claude:w1"),
        ..AttentionScope::default()
    };
    let none = clear_attention_scope(api.db(), scope, AttentionStatus::Read)
        .await
        .unwrap();
    assert!(none.is_empty());
    let empty = clear_attention_scope(api.db(), AttentionScope::default(), AttentionStatus::Read)
        .await
        .unwrap();
    assert!(empty.is_empty());
}

#[tokio::test]
async fn resolves_only_a_sessions_pending_permission_and_idle_items() {
    let api = Api::new().await;
    for kind in [
        AttentionKind::Permission,
        AttentionKind::Idle,
        AttentionKind::Error,
    ] {
        create_attention(api.db(), with("s1", kind)).await.unwrap();
    }
    create_attention(api.db(), with("s2", AttentionKind::Idle))
        .await
        .unwrap();
    let resolved = resolve_answered_prompt_items(api.db(), "s1").await.unwrap();
    let mut kinds: Vec<_> = resolved.iter().map(|r| r.kind).collect();
    kinds.sort_by_key(|k| format!("{k:?}"));
    assert_eq!(kinds, [AttentionKind::Idle, AttentionKind::Permission]);
    assert_eq!(pending(&api).await.len(), 2);
}

// ---- routes ----

#[tokio::test]
async fn requires_a_device_to_read_the_list() {
    let api = Api::new().await;
    let (status, _) = api.call_as(None, "GET", "/api/attention", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn clears_a_whole_workspaces_pending_items_in_one_request() {
    let api = Api::new().await;
    seed_workspace(&api, "WS").await;
    for key in [
        format!("ws-claude:{WORKSPACE_ID}"),
        format!("ws:{WORKSPACE_ID}/t2/p1"),
    ] {
        create_attention(
            api.db(),
            NewAttention {
                workspace_id: Some(workspace_id()),
                ..with(&key, AttentionKind::Idle)
            },
        )
        .await
        .unwrap();
    }
    let (status, cleared) = api
        .call(
            "POST",
            "/api/attention/clear",
            Some(json!({ "workspaceId": WORKSPACE_ID, "status": "read" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cleared.as_array().unwrap().len(), 2);
    let (_, after) = api.get("/api/attention?status=pending").await;
    assert_eq!(after, json!([]));
}

#[tokio::test]
async fn rejects_a_clear_that_names_no_scope_or_both_at_once() {
    let api = Api::new().await;
    for body in [
        json!({ "status": "read" }),
        // Both would clear the union, not the intersection the body appears to name.
        json!({ "workspaceId": WORKSPACE_ID, "sessionKey": "ws-claude:x", "status": "read" }),
        json!({ "sessionKey": null, "workspaceId": WORKSPACE_ID, "status": "read" }),
        json!({ "sessionKey": "", "status": "read" }),
        json!({ "workspaceId": "not-a-uuid", "status": "read" }),
        json!({ "sessionKey": "s1", "status": "pending" }),
    ] {
        let (status, _) = api
            .call("POST", "/api/attention/clear", Some(body.clone()))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }
}

#[tokio::test]
async fn rejects_a_clear_whose_session_key_is_too_long() {
    let api = Api::new().await;
    let (status, _) = api
        .call(
            "POST",
            "/api/attention/clear",
            Some(json!({ "sessionKey": "k".repeat(257), "status": "read" })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // Counted in characters, as zod does.
    let (status, _) = api
        .call(
            "POST",
            "/api/attention/clear",
            Some(json!({ "sessionKey": "é".repeat(256), "status": "read" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn patches_an_items_status() {
    let api = Api::new().await;
    let id = insert_item(&api, "s1", "idle").await;
    let (status, row) = api
        .call(
            "PATCH",
            &format!("/api/attention/{id}"),
            Some(json!({ "status": "read" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(row["status"], "read");
    assert!(row["readAt"].is_string());
    let (_, after) = api.get("/api/attention?status=pending").await;
    assert_eq!(after, json!([]));

    let (_, resolved) = api
        .call(
            "PATCH",
            &format!("/api/attention/{id}"),
            Some(json!({ "status": "resolved" })),
        )
        .await;
    assert!(resolved["resolvedAt"].is_string());
}

#[tokio::test]
async fn lists_every_status_without_a_filter_newest_first_and_ignores_an_unknown_one() {
    let api = Api::new().await;
    let first = insert_item(&api, "s1", "idle").await.to_string();
    let second = insert_item(&api, "s2", "idle").await.to_string();
    api.call(
        "PATCH",
        &format!("/api/attention/{first}"),
        Some(json!({ "status": "dismissed" })),
    )
    .await;
    for path in ["/api/attention", "/api/attention?status=bogus"] {
        let (status, rows) = api.get(path).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(ids(&rows), [second.as_str(), first.as_str()], "{path}");
    }
    let (_, dismissed) = api.get("/api/attention?status=dismissed").await;
    assert_eq!(ids(&dismissed), [first.as_str()]);
}

#[tokio::test]
async fn returns_the_items_fields_in_camel_case() {
    let api = Api::new().await;
    let id = insert_item(&api, "s1", "idle").await;
    let (_, rows) = api.get("/api/attention").await;
    let row = rows[0].as_object().unwrap();
    let mut keys: Vec<_> = row.keys().map(String::as_str).collect();
    keys.sort_unstable();
    let mut want = [
        "id",
        "seq",
        "source",
        "sessionKey",
        "workspaceId",
        "kind",
        "category",
        "title",
        "body",
        "status",
        "navTarget",
        "risk",
        "payload",
        "createdAt",
        "updatedAt",
        "readAt",
        "resolvedAt",
    ];
    want.sort_unstable();
    assert_eq!(keys, want);
    assert_eq!(row["id"], id.to_string());
    assert!(row["seq"].is_i64());
    assert_eq!(row["source"], "system");
    // JavaScript's `toISOString`, which the native apps decode.
    let created = row["createdAt"].as_str().unwrap();
    assert!(created.ends_with('Z') && created.len() == 24, "{created}");
}

#[tokio::test]
async fn answers_404_for_an_item_that_doesnt_exist_and_400_for_an_unknown_status() {
    let api = Api::new().await;
    for id in ["00000000-0000-4000-8000-000000000000", "not-a-uuid"] {
        let (status, _) = api
            .call(
                "PATCH",
                &format!("/api/attention/{id}"),
                Some(json!({ "status": "read" })),
            )
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{id}");
    }
    let id = insert_item(&api, "s1", "idle").await;
    for status in ["pending", "bogus"] {
        let (code, _) = api
            .call(
                "PATCH",
                &format!("/api/attention/{id}"),
                Some(json!({ "status": status })),
            )
            .await;
        assert_eq!(code, StatusCode::BAD_REQUEST, "{status}");
    }
}

#[tokio::test]
async fn leaves_a_scopes_questions_pending_when_it_is_marked_read() {
    let api = Api::new().await;
    insert_item(&api, "s1", "idle").await;
    let question = insert_item(&api, "s1", "question").await.to_string();
    let (_, read) = api
        .call(
            "POST",
            "/api/attention/clear",
            Some(json!({ "sessionKey": "s1", "status": "read" })),
        )
        .await;
    assert_eq!(read.as_array().unwrap().len(), 1);
    let (_, dismissed) = api
        .call(
            "POST",
            "/api/attention/clear",
            Some(json!({ "sessionKey": "s1", "status": "dismissed" })),
        )
        .await;
    assert_eq!(ids(&dismissed), [question.as_str()]);
}

#[tokio::test]
async fn leaves_the_permission_routes_to_the_sidecar() {
    let api = Api::new().await;
    // The proxy answers, not `PATCH /{id}`'s 405: no sidecar runs here.
    let (status, _) = api.get("/api/attention/permissions").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let (status, _) = api
        .call(
            "POST",
            "/api/attention/permissions/p1",
            Some(json!({ "behavior": "allow" })),
        )
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn answers_503_while_the_database_is_down() {
    let api = Api::without_db().await;
    for path in ["/api/attention", "/api/attention/stream"] {
        let (status, _) = api.get(path).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{path}");
    }
}

// ---- the stream and its bridge ----

struct Stream {
    body: BodyDataStream,
    buffer: String,
}

impl Stream {
    async fn open(api: &Api) -> Self {
        Self::open_as(api, &api.token).await
    }

    async fn open_as(api: &Api, token: &str) -> Self {
        let request = Request::builder()
            .uri("/api/sidecar/api/attention/stream")
            .header("authorization", format!("Bearer {token}"))
            .header("host", "localhost")
            .body(Body::empty())
            .unwrap();
        let response = app(api.state.clone()).oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()["content-type"].to_str().unwrap(),
            "text/event-stream"
        );
        Self {
            body: response.into_body().into_data_stream(),
            buffer: String::new(),
        }
    }

    /// The next frame's `data`, parsed.
    async fn next(&mut self) -> Value {
        self.next_or_end().await.expect("the stream ended")
    }

    /// The next frame's `data`, or `None` once the server ends the stream.
    async fn next_or_end(&mut self) -> Option<Value> {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(end) = self.buffer.find("\n\n") {
                    let frame: String = self.buffer.drain(..end + 2).collect();
                    let data = frame
                        .lines()
                        .find_map(|line| line.strip_prefix("data: "))
                        .expect("a data line");
                    return Some(serde_json::from_str(data).unwrap());
                }
                let chunk = self.body.next().await?.unwrap();
                self.buffer.push_str(std::str::from_utf8(&chunk).unwrap());
            }
        })
        .await
        .expect("no frame within 10s")
    }

    /// Waits for the server to end the stream, skipping any frames before.
    async fn assert_ends(&mut self) {
        while let Some(frame) = self.next_or_end().await {
            assert_eq!(frame["type"], "item", "{frame}");
        }
    }
}

#[tokio::test]
async fn a_row_the_sidecar_inserts_reaches_an_open_stream() {
    let api = Api::new().await;
    let mut stream = Stream::open(&api).await;
    let id = insert_item(&api, "s1", "idle").await;
    let event = stream.next().await;
    assert_eq!(event["type"], "item");
    assert_eq!(event["item"]["id"], id.to_string());
    assert_eq!(event["item"]["status"], "pending");
    assert_eq!(event["item"]["sessionKey"], "s1");
}

#[tokio::test]
async fn a_patch_reaches_the_stream_exactly_once() {
    let api = Api::new().await;
    let id = insert_item(&api, "s1", "idle").await;
    let mut stream = Stream::open(&api).await;
    api.call(
        "PATCH",
        &format!("/api/attention/{id}"),
        Some(json!({ "status": "read" })),
    )
    .await;
    let event = stream.next().await;
    assert_eq!(event["item"]["id"], id.to_string());
    assert_eq!(event["item"]["status"], "read");
    // Notifications arrive in commit order, so the next frame is this marker,
    // not a second copy of the patch.
    let marker = insert_item(&api, "marker", "idle").await;
    assert_eq!(stream.next().await["item"]["id"], marker.to_string());
}

#[tokio::test]
async fn a_clear_streams_every_row_it_changed() {
    let api = Api::new().await;
    let a = insert_item(&api, "s1", "idle").await.to_string();
    let b = insert_item(&api, "s1", "error").await.to_string();
    let mut stream = Stream::open(&api).await;
    api.call(
        "POST",
        "/api/attention/clear",
        Some(json!({ "sessionKey": "s1", "status": "dismissed" })),
    )
    .await;
    let mut seen = vec![
        stream.next().await["item"]["id"]
            .as_str()
            .unwrap()
            .to_string(),
        stream.next().await["item"]["id"]
            .as_str()
            .unwrap()
            .to_string(),
    ];
    seen.sort();
    let mut want = vec![a, b];
    want.sort();
    assert_eq!(seen, want);
}

/// The sidecar published only the `completed` row. The trigger also sends
/// the rows that completion resolved, so the UI drops them without a reload.
#[tokio::test]
async fn a_completed_session_streams_the_items_it_resolved() {
    let api = Api::new().await;
    let permission = create_attention(api.db(), with("s1", AttentionKind::Permission))
        .await
        .unwrap();
    let mut stream = Stream::open(&api).await;
    let completed = create_attention(api.db(), with("s1", AttentionKind::Completed))
        .await
        .unwrap();
    let first = stream.next().await;
    assert_eq!(first["item"]["id"], permission.id.to_string());
    assert_eq!(first["item"]["status"], "resolved");
    assert_eq!(stream.next().await["item"]["id"], completed.id.to_string());
}

#[tokio::test]
async fn every_open_stream_gets_each_change() {
    let api = Api::new().await;
    let mut one = Stream::open(&api).await;
    let mut two = Stream::open(&api).await;
    let id = insert_item(&api, "s1", "idle").await.to_string();
    assert_eq!(one.next().await["item"]["id"], id);
    assert_eq!(two.next().await["item"]["id"], id);
}

#[tokio::test]
async fn db_notify_names_the_attention_item_that_changed() {
    let api = Api::new().await;
    let mut rx = api.state.db_notify.subscribe(hub::CHANNEL);
    let id = insert_item(&api, "s1", "idle").await;
    let notice = tokio::time::timeout(Duration::from_secs(5), async {
        // The resync every LISTEN starts with may still be queued.
        loop {
            match rx.recv().await.unwrap() {
                DbNotice::Resync => continue,
                notice => return notice,
            }
        }
    })
    .await
    .expect("no notice in time");
    assert_eq!(notice, DbNotice::RowChanged(id.to_string().into()));
}

#[tokio::test]
async fn a_clear_of_many_rows_streams_each_one_once() {
    let api = Api::new().await;
    let mut want = Vec::new();
    for i in 0..50 {
        want.push(
            insert_item(&api, &format!("s{i}"), "idle")
                .await
                .to_string(),
        );
    }
    let mut stream = Stream::open(&api).await;
    // One statement, one notice per row, as a workspace clear sends.
    sqlx::query("UPDATE attention_items SET status = 'dismissed'")
        .execute(api.db())
        .await
        .unwrap();
    let mut seen = Vec::new();
    for _ in 0..want.len() {
        seen.push(
            stream.next().await["item"]["id"]
                .as_str()
                .unwrap()
                .to_string(),
        );
    }
    seen.sort();
    want.sort();
    assert_eq!(seen, want);
    let marker = insert_item(&api, "marker", "idle").await;
    assert_eq!(stream.next().await["item"]["id"], marker.to_string());
}

#[tokio::test]
async fn a_re_prompt_streams_the_same_item_with_its_new_body() {
    let api = Api::new().await;
    let first = create_attention(
        api.db(),
        NewAttention {
            body: Some("first".into()),
            ..base()
        },
    )
    .await
    .unwrap();
    let mut stream = Stream::open(&api).await;
    create_attention(
        api.db(),
        NewAttention {
            body: Some("second".into()),
            ..base()
        },
    )
    .await
    .unwrap();
    let event = stream.next().await;
    assert_eq!(event["item"]["id"], first.id.to_string());
    assert_eq!(event["item"]["body"], "second");
}

#[tokio::test]
async fn losing_the_listener_ends_open_streams() {
    let api = Api::new().await;
    let mut stream = Stream::open(&api).await;
    let pid = api.state.db_notify.listener_pid().expect("listening");
    sqlx::query("SELECT pg_terminate_backend($1)")
        .bind(pid)
        .execute(api.db())
        .await
        .unwrap();
    stream.assert_ends().await;
}

#[tokio::test]
async fn a_change_too_big_for_the_queue_ends_the_stream_or_streams_every_row() {
    let api = Api::new().await;
    let mut want: Vec<String> = sqlx::query_scalar(
        "INSERT INTO attention_items (source, session_key, kind, category, title)
         SELECT 'system', 's' || n, 'idle', 'general', 'Item'
         FROM generate_series(1, 1500) AS n
         RETURNING id::text",
    )
    .fetch_all(api.db())
    .await
    .unwrap();
    let mut stream = Stream::open(&api).await;
    sqlx::query("UPDATE attention_items SET status = 'dismissed'")
        .execute(api.db())
        .await
        .unwrap();
    let mut seen = Vec::new();
    while seen.len() < want.len() {
        match stream.next_or_end().await {
            Some(frame) => seen.push(frame["item"]["id"].as_str().unwrap().to_string()),
            // Ended so the client re-reads: nothing was dropped silently.
            None => return,
        }
    }
    seen.sort();
    want.sort();
    assert_eq!(seen, want);
}

#[tokio::test]
async fn revoking_the_device_ends_its_open_stream() {
    let api = Api::new().await;
    let (device_id, token) =
        create_device(&api.state.store, "phone", "token", &[Scope::Read], None)
            .await
            .unwrap();
    let mut stream = Stream::open_as(&api, &token).await;
    api.state.auth.announce_revocation(&device_id);
    stream.assert_ends().await;
}
