//! Ported from `sidecar/src/todos/service.test.ts`, plus route tests the
//! sidecar didn't have.

use axum::http::StatusCode;
use serde_json::json;
use uuid::Uuid;
use yarvis_db::Timestamp;
use yarvis_server::features::todos::*;

use crate::common::features::Api;

fn new(title: &str) -> NewTodo {
    NewTodo {
        title: title.into(),
        ..NewTodo::default()
    }
}

fn status(status: TodoStatus) -> TodoPatch {
    TodoPatch {
        status: Some(status),
        ..TodoPatch::default()
    }
}

async fn open(api: &Api) -> Vec<Todo> {
    list_todos(api.db(), &ListTodos::default()).await.unwrap()
}

#[tokio::test]
async fn creates_a_todo_and_lists_it_as_open() {
    let api = Api::new().await;
    let todo = create_todo(
        api.db(),
        NewTodo {
            priority: Some(Priority::High),
            ..new("prep the demo")
        },
    )
    .await
    .unwrap();
    assert_eq!(
        open(&api).await.iter().map(|t| t.id).collect::<Vec<_>>(),
        [todo.id]
    );
    assert_eq!(todo.status, TodoStatus::Pending);
}

#[tokio::test]
async fn orders_by_priority_then_by_deadline() {
    let api = Api::new().await;
    create_todo(
        api.db(),
        NewTodo {
            priority: Some(Priority::Low),
            ..new("later")
        },
    )
    .await
    .unwrap();
    create_todo(
        api.db(),
        NewTodo {
            priority: Some(Priority::Urgent),
            due_at: Timestamp::parse("2026-09-01T09:00:00Z"),
            ..new("soon")
        },
    )
    .await
    .unwrap();
    create_todo(
        api.db(),
        NewTodo {
            priority: Some(Priority::Medium),
            ..new("middling")
        },
    )
    .await
    .unwrap();
    let titles: Vec<_> = open(&api).await.into_iter().map(|t| t.title).collect();
    assert_eq!(titles, ["soon", "middling", "later"]);
}

#[tokio::test]
async fn appends_progress_notes_rather_than_replacing_them() {
    let api = Api::new().await;
    let todo = create_todo(api.db(), new("check the PR")).await.unwrap();
    let note = |text: &str| TodoPatch {
        note: Some(text.into()),
        ..TodoPatch::default()
    };
    update_todo(api.db(), todo.id, note("waiting on CI"))
        .await
        .unwrap();
    update_todo(
        api.db(),
        todo.id,
        TodoPatch {
            status: Some(TodoStatus::Blocked),
            ..note("CI is red on main too")
        },
    )
    .await
    .unwrap();
    let after = get_todo(api.db(), todo.id).await.unwrap().unwrap();
    assert_eq!(after.status, TodoStatus::Blocked);
    let notes: Vec<_> = after.notes.0.iter().map(|n| n.text.as_str()).collect();
    assert_eq!(notes, ["waiting on CI", "CI is red on main too"]);
}

#[tokio::test]
async fn closes_a_todo_and_reopens_cleanly() {
    let api = Api::new().await;
    let todo = create_todo(api.db(), new("book the room")).await.unwrap();
    let done = update_todo(api.db(), todo.id, status(TodoStatus::Done))
        .await
        .unwrap()
        .unwrap();
    assert!(done.closed_at.is_some());
    assert!(open(&api).await.is_empty());

    let reopened = update_todo(api.db(), todo.id, status(TodoStatus::InProgress))
        .await
        .unwrap()
        .unwrap();
    assert!(reopened.closed_at.is_none());
    assert_eq!(open(&api).await.len(), 1);
}

#[tokio::test]
async fn records_creation_and_closing_as_distinct_events() {
    let api = Api::new().await;
    let todo = create_todo(api.db(), new("draft the script"))
        .await
        .unwrap();
    update_todo(
        api.db(),
        todo.id,
        TodoPatch {
            note: Some("half done".into()),
            ..TodoPatch::default()
        },
    )
    .await
    .unwrap();
    update_todo(api.db(), todo.id, status(TodoStatus::WontDo))
        .await
        .unwrap();
    let types: Vec<String> = sqlx::query_scalar("SELECT type FROM events ORDER BY occurred_at")
        .fetch_all(api.db())
        .await
        .unwrap();
    assert_eq!(types, ["todo.created", "todo.updated", "todo.closed"]);
}

#[tokio::test]
async fn keeps_undated_todos_in_a_deadline_filtered_list() {
    let api = Api::new().await;
    create_todo(api.db(), new("undated")).await.unwrap();
    create_todo(
        api.db(),
        NewTodo {
            due_at: Timestamp::parse("2026-10-01T00:00:00Z"),
            ..new("next month")
        },
    )
    .await
    .unwrap();
    let due_soon = list_todos(
        api.db(),
        &ListTodos {
            due_by: Timestamp::parse("2026-09-01T00:00:00Z"),
            ..ListTodos::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        due_soon
            .iter()
            .map(|t| t.title.as_str())
            .collect::<Vec<_>>(),
        ["undated"]
    );
}

#[tokio::test]
async fn reports_a_missing_todo_rather_than_failing() {
    let api = Api::new().await;
    let missing = Uuid::nil();
    assert!(
        update_todo(api.db(), missing, status(TodoStatus::Done))
            .await
            .unwrap()
            .is_none()
    );
    assert!(!delete_todo(api.db(), missing).await.unwrap());
}

#[tokio::test]
async fn routes_create_patch_and_delete() {
    let api = Api::new().await;
    let (status, todo) = api
        .call(
            "POST",
            "/api/todos",
            Some(json!({ "title": "  ship it  ", "priority": "high", "dueAt": "2026-09-01T09:00:00+02:00" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{todo}");
    assert_eq!(todo["title"], "ship it");
    assert_eq!(todo["dueAt"], "2026-09-01T07:00:00.000Z");
    assert_eq!(todo["notes"], json!([]));
    let id = todo["id"].as_str().unwrap();

    // `null` clears a field, absent leaves it alone.
    let (status, patched) = api
        .call(
            "PATCH",
            &format!("/api/todos/{id}"),
            Some(json!({ "dueAt": null, "status": "done", "note": "shipped" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    assert_eq!(patched["dueAt"], serde_json::Value::Null);
    assert_eq!(patched["priority"], "high");
    assert_eq!(patched["status"], "done");
    assert_eq!(patched["notes"][0]["text"], "shipped");

    let (_, list) = api.get("/api/todos?status=done").await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    let (_, list) = api.get("/api/todos").await;
    assert!(list.as_array().unwrap().is_empty());

    let (_, deleted) = api.call("DELETE", &format!("/api/todos/{id}"), None).await;
    assert_eq!(deleted, json!({ "deleted": true }));
    let (status, _) = api.get(&format!("/api/todos/{id}")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn routes_refuse_bad_input() {
    let api = Api::new().await;
    for body in [
        json!({ "title": "" }),
        json!({ "title": "x".repeat(501) }),
        json!({ "title": "ok", "priority": "someday" }),
        json!({ "title": "ok", "dueAt": "tomorrow" }),
    ] {
        let (status, _) = api.call("POST", "/api/todos", Some(body.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }
    let (status, _) = api.get("/api/todos?status=someday").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = api.get("/api/todos?projectId=nope").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = api.get("/api/todos/not-a-uuid").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, deleted) = api.call("DELETE", "/api/todos/not-a-uuid", None).await;
    assert_eq!(deleted, json!({ "deleted": false }));
}
