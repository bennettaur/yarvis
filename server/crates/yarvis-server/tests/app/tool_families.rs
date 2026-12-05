//! Tests for the tool families of modules ported before chat: tasks,
//! projects, todos, events, memory, alarms and calendar.

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use yarvis_llm::generate::{Tool, ToolContext};
use yarvis_server::features::chat::tool_family::{
    AttentionState, ToolDeps, ToolFamily, UntrustedReads,
};

use crate::common::features::Api;

fn deps(api: &Api, session_id: &str) -> ToolDeps {
    ToolDeps {
        session_id: session_id.into(),
        attention: Arc::new(Mutex::new(AttentionState::default())),
        untrusted_reads: Arc::new(UntrustedReads::default()),
        ..ToolDeps::for_metadata(&api.state)
    }
}

fn named(family: &ToolFamily, name: &str) -> Arc<dyn Tool> {
    family
        .tools
        .iter()
        .find(|t| t.tool.spec().name == name)
        .unwrap_or_else(|| panic!("no tool {name}"))
        .tool
        .clone()
}

fn context() -> ToolContext {
    ToolContext {
        tool_call_id: "test".into(),
        messages: Arc::new(Vec::new()),
        cancel: tokio_util::sync::CancellationToken::new(),
    }
}

async fn call(family: &ToolFamily, name: &str, input: Value) -> Value {
    named(family, name)
        .execute(input, context())
        .await
        .unwrap_or_else(|e| panic!("{name}: {e}"))
}

fn fixture(family: &str) -> Value {
    let path = format!(
        "{}/tests/fixtures/tool_schemas/{family}.json",
        env!("CARGO_MANIFEST_DIR")
    );
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// A family's tools in the fixture's shape.
fn schemas(family: &ToolFamily) -> Value {
    family
        .tools
        .iter()
        .map(|t| {
            let spec = t.tool.spec();
            (
                spec.name.clone(),
                json!({ "description": spec.description, "inputSchema": spec.input_schema }),
            )
        })
        .collect::<serde_json::Map<_, _>>()
        .into()
}

/// Compares tool by tool, so a mismatch names the tool.
fn assert_matches_fixture(family: &ToolFamily, fixture_name: &str) {
    let actual = schemas(family);
    let expected = fixture(fixture_name);
    let names = |v: &Value| -> Vec<String> {
        let mut names: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
        names.sort();
        names
    };
    assert_eq!(
        names(&actual),
        names(&expected),
        "{fixture_name}: tool names"
    );
    for (name, tool) in expected.as_object().unwrap() {
        assert_eq!(&actual[name], tool, "{fixture_name}: {name}");
    }
}

mod tasks {
    use yarvis_server::features::tasks::{TaskFilter, TaskStatus, list_tasks, tools};

    use super::*;

    async fn session(api: &Api) -> String {
        let id: uuid::Uuid =
            sqlx::query_scalar("INSERT INTO chat_sessions DEFAULT VALUES RETURNING id")
                .fetch_one(api.db())
                .await
                .unwrap();
        id.to_string()
    }

    #[tokio::test]
    async fn schemas_match_the_sidecars() {
        let api = Api::without_db().await;
        assert_matches_fixture(&tools::tools(&deps(&api, "")), "tasks");
    }

    #[tokio::test]
    async fn create_task_persists_the_task_with_the_chat_session_as_its_source() {
        let api = Api::new().await;
        let session = session(&api).await;
        let family = tools::tools(&deps(&api, &session));
        call(
            &family,
            "create_task",
            json!({ "title": "ship it", "scope": "daily", "targetDate": "2026-05-24" }),
        )
        .await;
        let open = list_tasks(
            api.db(),
            &TaskFilter {
                status: Some(TaskStatus::Open),
                ..TaskFilter::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(open.len(), 1);
        assert_eq!(
            open[0].source_session_id.map(|id| id.to_string()),
            Some(session)
        );
    }

    #[tokio::test]
    async fn list_tasks_returns_previously_created_tasks() {
        let api = Api::new().await;
        let session = session(&api).await;
        let family = tools::tools(&deps(&api, &session));
        call(
            &family,
            "create_task",
            json!({ "title": "a", "scope": "weekly" }),
        )
        .await;
        let result = call(&family, "list_tasks", json!({ "status": "open" })).await;
        assert_eq!(result.as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn delete_task_removes_a_task_by_id() {
        let api = Api::new().await;
        let session = session(&api).await;
        let family = tools::tools(&deps(&api, &session));
        let created = call(
            &family,
            "create_task",
            json!({ "title": "scrap this", "scope": "daily" }),
        )
        .await;
        let result = call(&family, "delete_task", json!({ "id": created["id"] })).await;
        assert_eq!(result["deleted"], json!(true));
        assert!(
            list_tasks(api.db(), &TaskFilter::default())
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn delete_task_reports_not_found_for_an_unknown_id() {
        let api = Api::new().await;
        let session = session(&api).await;
        let family = tools::tools(&deps(&api, &session));
        let result = call(
            &family,
            "delete_task",
            json!({ "id": "00000000-0000-0000-0000-000000000000" }),
        )
        .await;
        assert_eq!(result["error"], json!("not found"));
    }

    #[tokio::test]
    async fn update_task_clears_the_target_date_on_null() {
        let api = Api::new().await;
        let family = tools::tools(&deps(&api, ""));
        let created = call(
            &family,
            "create_task",
            json!({ "title": "dated", "scope": "daily", "targetDate": "2026-05-24" }),
        )
        .await;
        call(
            &family,
            "update_task",
            json!({ "id": created["id"], "targetDate": null }),
        )
        .await;
        let listed = call(&family, "list_tasks", json!({})).await;
        assert_eq!(listed[0]["targetDate"], Value::Null);
    }

    #[tokio::test]
    async fn a_malformed_date_is_invalid_input() {
        let api = Api::new().await;
        let family = tools::tools(&deps(&api, ""));
        let result = named(&family, "rollover_tasks")
            .execute(
                json!({ "fromDate": "2026-5-1", "toDate": "2026-05-02" }),
                context(),
            )
            .await;
        assert!(result.is_err());
    }
}
