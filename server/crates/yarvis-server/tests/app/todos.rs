//! Tests for the todo service and routes.

use axum::http::StatusCode;
use serde_json::json;
use uuid::Uuid;
use yarvis_db::Timestamp;
use yarvis_server::features::tasks::{NewTask, TaskScope, create_task, get_task};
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
    let types: Vec<String> =
        sqlx::query_scalar("SELECT type FROM events ORDER BY occurred_at, created_at")
            .fetch_all(api.db())
            .await
            .unwrap();
    assert_eq!(types, ["todo.created", "todo.updated", "todo.closed"]);
}

#[tokio::test]
async fn puts_the_dated_todo_first_among_equals_whichever_was_made_first() {
    let api = Api::new().await;
    create_todo(api.db(), new("undated")).await.unwrap();
    create_todo(
        api.db(),
        NewTodo {
            due_at: Timestamp::parse("2026-09-01T09:00:00Z"),
            ..new("dated")
        },
    )
    .await
    .unwrap();
    let titles: Vec<_> = open(&api).await.into_iter().map(|t| t.title).collect();
    assert_eq!(titles, ["dated", "undated"]);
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

async fn make_todo(api: &Api, body: serde_json::Value) -> String {
    let (status, todo) = api.call("POST", "/api/todos", Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "{todo}");
    todo["id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn routes_need_chat_to_change_a_todo() {
    let api = Api::new().await;
    let id = make_todo(&api, json!({ "title": "x" })).await;
    let reader = api.token_with(&[yarvis_server::auth::Scope::Read]).await;
    let path = format!("/api/todos/{id}");
    let (status, _) = api
        .call_as(
            Some(&reader),
            "PATCH",
            &path,
            Some(json!({ "status": "done" })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = api.call_as(Some(&reader), "DELETE", &path, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, todo) = api.call_as(Some(&reader), "GET", &path, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(todo["status"], "pending");
}

#[tokio::test]
async fn routes_count_text_length_in_code_points() {
    let api = Api::new().await;
    let id = make_todo(&api, json!({ "title": "x" })).await;
    let path = format!("/api/todos/{id}");
    // One code point but two UTF-16 units: zod 4's `.max()` counts it once.
    for (field, max) in [("details", 4000), ("note", 2000)] {
        let fits = "😀".repeat(max);
        let over = "😀".repeat(max + 1);
        let (status, _) = api.call("PATCH", &path, Some(json!({ field: fits }))).await;
        assert_eq!(status, StatusCode::OK, "{field} at {max}");
        let (status, _) = api.call("PATCH", &path, Some(json!({ field: over }))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{field} over {max}");
    }
    let (status, _) = api
        .call(
            "POST",
            "/api/todos",
            Some(json!({ "title": "x", "details": "a".repeat(4001) })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn patch_answers_404_for_a_todo_that_isnt_there() {
    let api = Api::new().await;
    for id in ["not-a-uuid", "00000000-0000-0000-0000-000000000000"] {
        let (status, _) = api
            .call(
                "PATCH",
                &format!("/api/todos/{id}"),
                Some(json!({ "status": "done" })),
            )
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{id}");
    }
}

#[tokio::test]
async fn patch_refuses_an_empty_due_date() {
    let api = Api::new().await;
    let id = make_todo(
        &api,
        json!({ "title": "x", "dueAt": "2026-09-01T09:00:00Z" }),
    )
    .await;
    let path = format!("/api/todos/{id}");
    let (status, _) = api.call("PATCH", &path, Some(json!({ "dueAt": "" }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (_, todo) = api.get(&path).await;
    assert_eq!(todo["dueAt"], "2026-09-01T09:00:00.000Z");
}

#[tokio::test]
async fn list_filters_by_project_and_by_repeated_status() {
    let api = Api::new().await;
    let project: uuid::Uuid =
        sqlx::query_scalar("INSERT INTO projects (name) VALUES ('p') RETURNING id")
            .fetch_one(api.db())
            .await
            .unwrap();
    let inside = make_todo(&api, json!({ "title": "in", "projectId": project })).await;
    make_todo(&api, json!({ "title": "out" })).await;
    let (_, list) = api.get(&format!("/api/todos?projectId={project}")).await;
    let ids: Vec<_> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].clone())
        .collect();
    assert_eq!(ids, [json!(inside)]);

    let blocked = make_todo(&api, json!({ "title": "stuck" })).await;
    api.call(
        "PATCH",
        &format!("/api/todos/{blocked}"),
        Some(json!({ "status": "blocked" })),
    )
    .await;
    let done = make_todo(&api, json!({ "title": "finished" })).await;
    api.call(
        "PATCH",
        &format!("/api/todos/{done}"),
        Some(json!({ "status": "done" })),
    )
    .await;
    let (_, list) = api.get("/api/todos?status=blocked&status=done").await;
    let mut titles: Vec<_> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["title"].as_str().unwrap().to_string())
        .collect();
    titles.sort();
    assert_eq!(titles, ["finished", "stuck"]);
}

#[tokio::test]
async fn an_empty_note_appends_nothing() {
    let api = Api::new().await;
    let id = make_todo(&api, json!({ "title": "x" })).await;
    let (status, todo) = api
        .call(
            "PATCH",
            &format!("/api/todos/{id}"),
            Some(json!({ "note": "" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{todo}");
    assert_eq!(todo["notes"], json!([]));
}

#[tokio::test]
async fn a_bare_due_date_is_midnight_utc() {
    let api = Api::new().await;
    let (_, todo) = api
        .call(
            "POST",
            "/api/todos",
            Some(json!({ "title": "x", "dueAt": "2026-09-01" })),
        )
        .await;
    assert_eq!(todo["dueAt"], "2026-09-01T00:00:00.000Z");
}

#[tokio::test]
async fn routes_answer_503_while_the_database_isnt_ready() {
    let api = Api::without_db().await;
    let (status, body) = api.get("/api/todos").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"], "database_unavailable");
    let (status, body) = api
        .call("POST", "/api/todos", Some(json!({ "title": "x" })))
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"], "database_unavailable");
}

#[tokio::test]
async fn cant_read_change_or_delete_a_task_the_user_owns() {
    let api = Api::new().await;
    let task = create_task(api.db(), NewTask::new("the user's", TaskScope::Daily))
        .await
        .unwrap();
    assert!(get_todo(api.db(), task.id).await.unwrap().is_none());
    assert!(
        update_todo(api.db(), task.id, status(TodoStatus::Done))
            .await
            .unwrap()
            .is_none()
    );
    assert!(!delete_todo(api.db(), task.id).await.unwrap());
    assert!(open(&api).await.is_empty());
    let kept = get_task(api.db(), task.id).await.unwrap().unwrap();
    assert!(kept.completed_at.is_none());
}
