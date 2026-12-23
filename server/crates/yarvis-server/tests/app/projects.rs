//! Tests for the project service and routes. The todo and job routes belong to
//! their own modules.

use axum::http::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;
use yarvis_server::features::projects::*;
use yarvis_server::features::tasks::{NewTask, TaskScope, create_task};
use yarvis_server::features::todos::Priority;

use yarvis_server::features::todos::{NewTodo, create_todo};

use crate::common::features::Api;

const MISSING: &str = "00000000-0000-4000-8000-000000000000";

fn new(name: &str) -> NewProject {
    NewProject {
        name: name.into(),
        ..NewProject::default()
    }
}

fn item(
    project_id: Uuid,
    key: Option<&str>,
    title: &str,
    priority: Option<Priority>,
) -> NewProjectItem {
    NewProjectItem {
        project_id,
        kind: if key.is_some() {
            ProjectItemKind::Jira
        } else {
            ProjectItemKind::Note
        },
        external_key: key.map(str::to_owned),
        title: title.into(),
        priority,
        note: None,
    }
}

async fn event_types(api: &Api) -> Vec<String> {
    sqlx::query_scalar("SELECT type FROM events ORDER BY occurred_at, created_at")
        .fetch_all(api.db())
        .await
        .unwrap()
}

// service.test.ts

#[tokio::test]
async fn creates_a_project_and_finds_it_by_name_regardless_of_case() {
    let api = Api::new().await;
    let (project, created) = upsert_project(
        api.db(),
        NewProject {
            summary: Some("fold the event log into memory".into()),
            ..new("Events Consolidation")
        },
    )
    .await
    .unwrap();
    assert!(created);
    let found = find_project_by_name(api.db(), "events consolidation")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(found.id, project.id);
}

#[tokio::test]
async fn returns_the_existing_project_instead_of_failing_on_a_duplicate_name() {
    let api = Api::new().await;
    let (first, _) = upsert_project(api.db(), new("calendar")).await.unwrap();
    let (second, created) = upsert_project(
        api.db(),
        NewProject {
            focus: Some("demo by Thursday".into()),
            ..new("Calendar")
        },
    )
    .await
    .unwrap();

    assert!(!created);
    assert_eq!(second.id, first.id);
    // A gap gets filled, so a second mention can add the focus it now has.
    assert_eq!(second.focus.as_deref(), Some("demo by Thursday"));
    assert_eq!(list_projects(api.db(), None).await.unwrap().len(), 1);
}

#[tokio::test]
async fn does_not_let_a_re_create_overwrite_an_existing_focus() {
    let api = Api::new().await;
    let (project, _) = upsert_project(
        api.db(),
        NewProject {
            focus: Some("ship the read side".into()),
            ..new("calendar")
        },
    )
    .await
    .unwrap();
    let (again, _) = upsert_project(
        api.db(),
        NewProject {
            focus: Some("something else".into()),
            ..new("calendar")
        },
    )
    .await
    .unwrap();
    assert_eq!(again.focus.as_deref(), Some("ship the read side"));
    assert_eq!(project.id, again.id);
}

#[tokio::test]
async fn fills_an_empty_repo_list_but_keeps_one_that_is_set() {
    let api = Api::new().await;
    let a = "11111111-1111-4111-8111-111111111111";
    let b = "22222222-2222-4222-8222-222222222222";
    upsert_project(api.db(), new("p")).await.unwrap();
    let (filled, _) = upsert_project(
        api.db(),
        NewProject {
            repo_ids: vec![a.into()],
            ..new("p")
        },
    )
    .await
    .unwrap();
    assert_eq!(filled.repo_ids.0, [a]);
    let (kept, _) = upsert_project(
        api.db(),
        NewProject {
            repo_ids: vec![b.into()],
            ..new("p")
        },
    )
    .await
    .unwrap();
    assert_eq!(kept.repo_ids.0, [a]);
}

#[tokio::test]
async fn records_project_creation_and_updates_as_events() {
    let api = Api::new().await;
    let (project, _) = upsert_project(api.db(), new("events")).await.unwrap();
    update_project(
        api.db(),
        project.id,
        ProjectPatch {
            status: Some(ProjectStatus::Shipped),
            ..ProjectPatch::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        event_types(&api).await,
        ["project.created", "project.updated"]
    );
}

#[tokio::test]
async fn tracks_a_ticket_once_per_project_and_updates_it_when_re_added() {
    let api = Api::new().await;
    let (project, _) = upsert_project(api.db(), new("events")).await.unwrap();
    add_project_item(
        api.db(),
        item(
            project.id,
            Some("PROJ-45"),
            "Fold events into memory",
            Some(Priority::Medium),
        ),
    )
    .await
    .unwrap();
    let again = add_project_item(
        api.db(),
        item(
            project.id,
            Some("PROJ-45"),
            "Fold events into memory",
            Some(Priority::Urgent),
        ),
    )
    .await
    .unwrap();

    let items = list_project_items(api.db(), project.id, false)
        .await
        .unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].id, again.id);
    assert_eq!(items[0].priority, Priority::Urgent);
}

#[tokio::test]
async fn orders_items_by_priority_urgent_first() {
    let api = Api::new().await;
    let (project, _) = upsert_project(api.db(), new("events")).await.unwrap();
    for (key, priority) in [
        ("A-1", Priority::Low),
        ("A-2", Priority::Urgent),
        ("A-3", Priority::Medium),
    ] {
        add_project_item(api.db(), item(project.id, Some(key), key, Some(priority)))
            .await
            .unwrap();
    }
    let keys: Vec<_> = list_project_items(api.db(), project.id, false)
        .await
        .unwrap()
        .into_iter()
        .map(|i| i.external_key.unwrap())
        .collect();
    assert_eq!(keys, ["A-2", "A-3", "A-1"]);
}

#[tokio::test]
async fn hides_a_done_item_unless_asked_for_and_can_reopen_it() {
    let api = Api::new().await;
    let (project, _) = upsert_project(api.db(), new("events")).await.unwrap();
    let added = add_project_item(
        api.db(),
        item(project.id, None, "write the migration", None),
    )
    .await
    .unwrap();
    let done = |done| ProjectItemPatch {
        done: Some(done),
        ..ProjectItemPatch::default()
    };
    update_project_item(api.db(), added.id, done(true))
        .await
        .unwrap();

    assert!(
        list_project_items(api.db(), project.id, false)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        list_project_items(api.db(), project.id, true)
            .await
            .unwrap()
            .len(),
        1
    );

    update_project_item(api.db(), added.id, done(false))
        .await
        .unwrap();
    assert_eq!(
        list_project_items(api.db(), project.id, false)
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(remove_project_item(api.db(), added.id).await.unwrap());
}

#[tokio::test]
async fn reads_a_project_with_its_items_and_the_users_open_tasks_for_it() {
    let api = Api::new().await;
    let (project, _) = upsert_project(api.db(), new("events")).await.unwrap();
    add_project_item(api.db(), item(project.id, None, "the migration", None))
        .await
        .unwrap();
    create_task(
        api.db(),
        NewTask {
            project_id: Some(project.id),
            ..NewTask::new("write the job", TaskScope::Weekly)
        },
    )
    .await
    .unwrap();
    create_task(api.db(), NewTask::new("unrelated", TaskScope::Daily))
        .await
        .unwrap();
    let yarviss = NewTodo {
        title: "chase the review".into(),
        project_id: Some(project.id),
        ..NewTodo::default()
    };
    create_todo(api.db(), yarviss).await.unwrap();

    let overview = project_overview(api.db(), project.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(overview.items.len(), 1);
    let titles: Vec<_> = overview
        .open_tasks
        .iter()
        .map(|t| t.title.as_str())
        .collect();
    assert_eq!(titles, ["write the job"]);
}

#[tokio::test]
async fn answers_none_for_an_overview_of_a_project_that_doesnt_exist() {
    let api = Api::new().await;
    assert!(
        project_overview(api.db(), Uuid::nil())
            .await
            .unwrap()
            .is_none()
    );
}

// routes.test.ts

async fn create_project(api: &Api, name: &str) -> String {
    let (_, project) = api
        .call("POST", "/api/projects", Some(json!({ "name": name })))
        .await;
    project["id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn routes_create_read_back_with_items_and_list() {
    let api = Api::new().await;
    let id = create_project(&api, "Events").await;
    let (status, _) = api
        .call(
            "POST",
            &format!("/api/projects/{id}/items"),
            Some(json!({ "kind": "jira", "externalKey": "PROJ-1", "title": "the job", "priority": "high" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);

    let (_, overview) = api.get(&format!("/api/projects/{id}")).await;
    assert_eq!(overview["project"]["name"], "Events");
    assert_eq!(overview["items"][0]["externalKey"], "PROJ-1");
    assert_eq!(overview["openTasks"], json!([]));

    let (_, list) = api.get("/api/projects").await;
    assert_eq!(list.as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn routes_answer_200_rather_than_a_conflict_when_the_name_already_exists() {
    let api = Api::new().await;
    create_project(&api, "Events").await;
    let (status, _) = api
        .call("POST", "/api/projects", Some(json!({ "name": "events" })))
        .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn routes_reject_an_unknown_status_filter() {
    let api = Api::new().await;
    let (status, _) = api.get("/api/projects?status=nonsense").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn routes_404_an_unknown_project() {
    let api = Api::new().await;
    let (status, _) = api.get(&format!("/api/projects/{MISSING}")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn routes_require_authentication() {
    let api = Api::new().await;
    let (status, _) = api.call_as(None, "GET", "/api/projects", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn routes_create_a_project_with_201_and_echo_every_column() {
    let api = Api::new().await;
    let repo = "11111111-1111-4111-8111-111111111111";
    let (status, body) = api
        .call(
            "POST",
            "/api/projects",
            Some(
                json!({ "name": "  Calendar  ", "summary": "s", "focus": "f", "repoIds": [repo] }),
            ),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["name"], "Calendar");
    assert_eq!(body["status"], "active");
    assert_eq!(body["summary"], "s");
    assert_eq!(body["focus"], "f");
    assert_eq!(body["repoIds"], json!([repo]));
    assert!(body["createdAt"].as_str().unwrap().ends_with('Z'));
    assert!(body["updatedAt"].is_string());
}

#[tokio::test]
async fn routes_fill_gaps_on_a_repeated_create_without_overwriting_answering_200() {
    let api = Api::new().await;
    api.call(
        "POST",
        "/api/projects",
        Some(json!({ "name": "Calendar", "focus": "keep" })),
    )
    .await;
    let (status, again) = api
        .call(
            "POST",
            "/api/projects",
            Some(json!({ "name": "calendar", "summary": "new summary", "focus": "replaced?" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(again["name"], "Calendar");
    assert_eq!(again["summary"], "new summary");
    assert_eq!(again["focus"], "keep");
    // Filling a gap is an update, so it is logged as one.
    assert_eq!(
        event_types(&api).await,
        ["project.created", "project.updated"]
    );
}

#[tokio::test]
async fn routes_reject_bad_create_bodies() {
    let api = Api::new().await;
    for body in [
        json!({}),
        json!({ "name": "" }),
        json!({ "name": "x".repeat(121) }),
        json!({ "name": "x", "summary": "y".repeat(2001) }),
        json!({ "name": "x", "focus": "y".repeat(501) }),
        json!({ "name": "x", "repoIds": ["nope"] }),
        json!({ "name": "x", "repoIds": "nope" }),
        json!({ "name": "x", "repoIds": null }),
        json!({ "name": 5 }),
    ] {
        let (status, _) = api.call("POST", "/api/projects", Some(body.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }
    // Exactly at the limits is fine, counting code points rather than bytes.
    let (status, _) = api
        .call(
            "POST",
            "/api/projects",
            Some(json!({ "name": "n".repeat(120), "summary": "y".repeat(2000), "focus": "😀".repeat(500) })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _) = api
        .call(
            "POST",
            "/api/projects",
            Some(json!({ "name": "😀".repeat(121) })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn routes_list_by_status_most_recently_updated_first() {
    let api = Api::new().await;
    let a = create_project(&api, "A").await;
    create_project(&api, "B").await;
    api.call(
        "PATCH",
        &format!("/api/projects/{a}"),
        Some(json!({ "status": "paused" })),
    )
    .await;
    let names = |list: Value| -> Vec<String> {
        list.as_array()
            .unwrap()
            .iter()
            .map(|p| p["name"].as_str().unwrap().to_string())
            .collect()
    };
    // `A` was touched last.
    assert_eq!(names(api.get("/api/projects").await.1), ["A", "B"]);
    assert_eq!(names(api.get("/api/projects?status=active").await.1), ["B"]);
    assert_eq!(names(api.get("/api/projects?status=paused").await.1), ["A"]);
    // An empty status is no filter.
    assert_eq!(names(api.get("/api/projects?status=").await.1), ["A", "B"]);
}

#[tokio::test]
async fn routes_404_a_project_id_that_is_not_a_uuid() {
    let api = Api::new().await;
    assert_eq!(api.get("/api/projects/nope").await.0, StatusCode::NOT_FOUND);
    let (status, _) = api
        .call("PATCH", "/api/projects/nope", Some(json!({ "name": "x" })))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = api
        .call(
            "POST",
            "/api/projects/nope/items",
            Some(json!({ "kind": "note", "title": "x" })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn routes_patch_a_project_clearing_fields_with_null_and_logging_which_fields() {
    let api = Api::new().await;
    let (_, created) = api
        .call(
            "POST",
            "/api/projects",
            Some(json!({ "name": "Old", "summary": "s", "focus": "f" })),
        )
        .await;
    let id = created["id"].as_str().unwrap();
    let (status, patched) = api
        .call(
            "PATCH",
            &format!("/api/projects/{id}"),
            Some(json!({ "repoIds": [], "summary": null, "status": "shipped", "name": " New " })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    assert_eq!(patched["name"], "New");
    assert_eq!(patched["status"], "shipped");
    assert_eq!(patched["summary"], Value::Null);
    assert_eq!(patched["focus"], "f");
    assert_eq!(patched["repoIds"], json!([]));

    let payload: Value =
        sqlx::query_scalar("SELECT payload FROM events WHERE type = 'project.updated'")
            .fetch_one(api.db())
            .await
            .unwrap();
    // Named in the schema's order, whatever order the body had them in.
    assert_eq!(
        payload,
        json!({ "projectId": id, "name": "New", "fields": ["name", "status", "summary", "repoIds"] })
    );
}

#[tokio::test]
async fn routes_reject_a_bad_project_patch_before_looking_the_project_up() {
    let api = Api::new().await;
    let path = format!("/api/projects/{MISSING}");
    let code = |path: String, body: Value| {
        let api = &api;
        async move { api.call("PATCH", &path, Some(body)).await.0 }
    };
    assert_eq!(
        code(path.clone(), json!({ "name": "" })).await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        code(path.clone(), json!({ "name": null })).await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        code(path.clone(), json!({ "status": "later" })).await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        code(path, json!({ "name": "x" })).await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        code("/api/projects/nope".into(), json!({ "name": "" })).await,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn routes_add_an_item_and_re_adding_the_ticket_updates_it_in_place_with_201() {
    let api = Api::new().await;
    let id = create_project(&api, "Events").await;
    let path = format!("/api/projects/{id}/items");
    let (status, first) = api
        .call(
            "POST",
            &path,
            Some(json!({ "kind": "jira", "externalKey": " PROJ-1 ", "title": "first" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(first["projectId"], id);
    assert_eq!(first["kind"], "jira");
    assert_eq!(first["externalKey"], "PROJ-1");
    assert_eq!(first["priority"], "medium");
    assert_eq!(first["note"], Value::Null);
    assert_eq!(first["doneAt"], Value::Null);

    let (status, again) = api
        .call(
            "POST",
            &path,
            Some(json!({ "kind": "jira", "externalKey": "PROJ-1", "title": "renamed", "priority": "urgent", "note": "hot" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(again["id"], first["id"]);
    assert_eq!(again["title"], "renamed");
    assert_eq!(again["priority"], "urgent");
    assert_eq!(again["note"], "hot");

    // A second add without a priority or note keeps the ones it has.
    let (_, third) = api
        .call(
            "POST",
            &path,
            Some(json!({ "kind": "jira", "externalKey": "PROJ-1", "title": "renamed" })),
        )
        .await;
    assert_eq!(third["priority"], "urgent");
    assert_eq!(third["note"], "hot");

    // Only the first add is an event.
    let added: Vec<Value> =
        sqlx::query_scalar("SELECT payload FROM events WHERE type = 'project.item_added'")
            .fetch_all(api.db())
            .await
            .unwrap();
    assert_eq!(
        added,
        [json!({
            "projectId": id, "itemId": first["id"], "kind": "jira",
            "externalKey": "PROJ-1", "priority": "medium"
        })]
    );
}

#[tokio::test]
async fn routes_reject_bad_item_bodies() {
    let api = Api::new().await;
    let id = create_project(&api, "Events").await;
    for body in [
        json!({}),
        json!({ "kind": "note" }),
        json!({ "kind": "email", "title": "x" }),
        json!({ "kind": "note", "title": "" }),
        json!({ "kind": "note", "title": "x".repeat(501) }),
        json!({ "kind": "note", "title": "x", "priority": "someday" }),
        json!({ "kind": "note", "title": "x", "priority": null }),
        json!({ "kind": "note", "title": "x", "note": "n".repeat(1001) }),
        json!({ "kind": "note", "title": "x", "externalKey": "k".repeat(201) }),
    ] {
        let (status, _) = api
            .call(
                "POST",
                &format!("/api/projects/{id}/items"),
                Some(body.clone()),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }
}

#[tokio::test]
async fn routes_answer_404_for_an_item_on_a_project_that_doesnt_exist() {
    let api = Api::new().await;
    // A missing project must answer 404, not fail on the foreign key.
    let (status, _) = api
        .call(
            "POST",
            &format!("/api/projects/{MISSING}/items"),
            Some(json!({ "kind": "note", "title": "x" })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn routes_include_only_the_open_items_and_tasks_in_the_overview() {
    let api = Api::new().await;
    let id = create_project(&api, "Events").await;
    let add = |title: &'static str, priority: &'static str| {
        let (api, path) = (&api, format!("/api/projects/{id}/items"));
        async move {
            api.call(
                "POST",
                &path,
                Some(json!({ "kind": "note", "title": title, "priority": priority })),
            )
            .await
        }
    };
    add("low", "low").await;
    add("urgent", "urgent").await;
    let (_, finished) = add("finished", "high").await;
    api.call(
        "PATCH",
        &format!("/api/projects/items/{}", finished["id"].as_str().unwrap()),
        Some(json!({ "done": true })),
    )
    .await;
    sqlx::query(
        "INSERT INTO tasks (title, scope, project_id) VALUES ('open t', 'daily', $1::uuid)",
    )
    .bind(&id)
    .execute(api.db())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO tasks (title, scope, status, project_id) VALUES ('done t', 'daily', 'done', $1::uuid)",
    )
    .bind(&id)
    .execute(api.db())
    .await
    .unwrap();

    let (_, overview) = api.get(&format!("/api/projects/{id}")).await;
    let titles = |key: &str| -> Vec<String> {
        overview[key]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["title"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(overview["project"]["id"], id);
    assert_eq!(titles("items"), ["urgent", "low"]);
    assert_eq!(titles("openTasks"), ["open t"]);
}

#[tokio::test]
async fn routes_patch_an_item_and_toggle_done() {
    let api = Api::new().await;
    let id = create_project(&api, "Events").await;
    let (_, added) = api
        .call(
            "POST",
            &format!("/api/projects/{id}/items"),
            Some(json!({ "kind": "note", "title": "t", "note": "n" })),
        )
        .await;
    let path = format!("/api/projects/items/{}", added["id"].as_str().unwrap());
    let (status, patched) = api
        .call(
            "PATCH",
            &path,
            Some(json!({ "title": "t2", "priority": "high", "note": null, "done": true })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(patched["title"], "t2");
    assert_eq!(patched["priority"], "high");
    assert_eq!(patched["note"], Value::Null);
    assert!(patched["doneAt"].is_string());
    let (_, reopened) = api
        .call("PATCH", &path, Some(json!({ "done": false })))
        .await;
    assert_eq!(reopened["doneAt"], Value::Null);
    assert_eq!(reopened["title"], "t2");
}

#[tokio::test]
async fn routes_reject_a_bad_item_patch_and_404_a_missing_or_malformed_item_id() {
    let api = Api::new().await;
    let code = |id: &'static str, body: Value| {
        let api = &api;
        async move {
            api.call("PATCH", &format!("/api/projects/items/{id}"), Some(body))
                .await
                .0
        }
    };
    assert_eq!(
        code(MISSING, json!({ "title": "x" })).await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        code("nope", json!({ "title": "x" })).await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        code(MISSING, json!({ "title": "" })).await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        code("nope", json!({ "done": "yes" })).await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        code("nope", json!({ "done": null })).await,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn routes_delete_an_item_answering_whether_anything_was_removed() {
    let api = Api::new().await;
    let id = create_project(&api, "Events").await;
    let (_, added) = api
        .call(
            "POST",
            &format!("/api/projects/{id}/items"),
            Some(json!({ "kind": "note", "title": "t" })),
        )
        .await;
    let path = format!("/api/projects/items/{}", added["id"].as_str().unwrap());
    assert_eq!(
        api.call("DELETE", &path, None).await,
        (StatusCode::OK, json!({ "removed": true }))
    );
    assert_eq!(
        api.call("DELETE", &path, None).await,
        (StatusCode::OK, json!({ "removed": false }))
    );
    assert_eq!(
        api.call("DELETE", "/api/projects/items/nope", None).await,
        (StatusCode::OK, json!({ "removed": false }))
    );
}

#[tokio::test]
async fn routes_refuse_a_body_that_is_not_json() {
    let api = Api::new().await;
    let (status, _) = api.call_raw("POST", "/api/projects", "{").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn two_adds_of_one_ticket_at_once_leave_one_row_and_no_error() {
    let api = Api::new().await;
    let (project, _) = upsert_project(api.db(), new("events")).await.unwrap();
    let add = |title: &str, priority| {
        add_project_item(
            api.db(),
            item(project.id, Some("PROJ-1"), title, Some(priority)),
        )
    };
    let (a, b) = tokio::join!(add("one", Priority::High), add("two", Priority::Low));
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_eq!(a.id, b.id);
    assert_eq!(
        list_project_items(api.db(), project.id, true)
            .await
            .unwrap()
            .len(),
        1
    );
    // Only the insert is an event.
    let added = event_types(&api)
        .await
        .into_iter()
        .filter(|t| t == "project.item_added")
        .count();
    assert_eq!(added, 1);
}
