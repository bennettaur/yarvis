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
        let got = &actual[name];
        assert_eq!(
            got["description"], tool["description"],
            "{fixture_name}: {name}"
        );
        let (got, want) = (&got["inputSchema"], &tool["inputSchema"]);
        for key in ["required", "additionalProperties", "type", "description"] {
            assert_eq!(got[key], want[key], "{fixture_name}: {name}.{key}");
        }
        for (prop, schema) in want["properties"].as_object().into_iter().flatten() {
            assert_eq!(
                &got["properties"][prop], schema,
                "{fixture_name}: {name}.{prop}"
            );
        }
        assert_eq!(got, want, "{fixture_name}: {name}");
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

mod memory {
    use chrono::{DateTime, Duration, Utc};
    use yarvis_server::features::memory::MemoryKind;
    use yarvis_server::features::memory::embedder::Embedder;
    use yarvis_server::features::memory::store::{MemoryListOptions, MemoryStore, MemoryWrite};
    use yarvis_server::features::memory::tools;

    use super::*;

    fn store(api: &Api) -> MemoryStore {
        MemoryStore::new(api.db().clone())
    }

    /// Each chat turn builds its tools afresh, which is how a later turn is
    /// told apart.
    fn new_turn(api: &Api) -> ToolFamily {
        tools::tools(&deps(api, "session-1"))
    }

    async fn add(api: &Api, content: &str, write: MemoryWrite) -> uuid::Uuid {
        store(api)
            .add(&Embedder::Hash, content, write)
            .await
            .unwrap()
            .id
    }

    fn at(raw: &Value) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(raw.as_str().unwrap())
            .unwrap()
            .with_timezone(&Utc)
    }

    async fn count(api: &Api, kinds: Vec<MemoryKind>) -> i64 {
        store(api)
            .count(&MemoryListOptions {
                kinds,
                ..MemoryListOptions::default()
            })
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn schemas_match_the_sidecars() {
        let api = Api::without_db().await;
        assert_matches_fixture(&new_turn(&api), "memory");
    }

    // ---- chat memory tools ----

    #[tokio::test]
    async fn remember_with_valid_for_stores_an_expiry_measured_from_now() {
        let api = Api::new().await;
        let before = Utc::now();
        let result = call(
            &new_turn(&api),
            "remember",
            json!({ "content": "GitHub is down", "kind": "fact", "validFor": "PT1H" }),
        )
        .await;
        assert_eq!(result["validity"], json!("current"));
        let valid_until = at(&result["validUntil"]);
        assert!(valid_until - before >= Duration::hours(1) - Duration::milliseconds(1));
        assert!(valid_until - Utc::now() <= Duration::hours(1));
        let id = uuid::Uuid::parse_str(result["id"].as_str().unwrap()).unwrap();
        let stored = store(&api).get(id).await.unwrap().unwrap();
        assert_eq!(
            stored.valid_until.map(|t| t.0.timestamp_millis()),
            Some(valid_until.timestamp_millis())
        );
    }

    #[tokio::test]
    async fn remember_refuses_valid_for_with_valid_until_and_stores_nothing() {
        let api = Api::new().await;
        let result = call(
            &new_turn(&api),
            "remember",
            json!({ "content": "x", "kind": "fact", "validFor": "PT1H", "validUntil": "2030-01-01T00:00:00Z" }),
        )
        .await;
        assert_eq!(
            result,
            json!({ "error": "give validFor or validUntil, not both" })
        );
        assert_eq!(count(&api, vec![]).await, 0);
    }

    #[tokio::test]
    async fn recall_reports_an_expired_memory_as_expired_with_its_window() {
        let api = Api::new().await;
        add(
            &api,
            "GitHub is down",
            MemoryWrite {
                valid_from: Some(Utc::now() - Duration::hours(2)),
                valid_until: Some(Utc::now() - Duration::hours(1)),
                ..MemoryWrite::default()
            },
        )
        .await;
        let result = call(
            &new_turn(&api),
            "recall",
            json!({ "query": "GitHub is down" }),
        )
        .await;
        assert_eq!(result["results"][0]["validity"], json!("expired"));
        assert!(result["results"][0]["validUntil"].is_string());
    }

    #[tokio::test]
    async fn recall_as_of_a_past_time_finds_a_memory_corrected_since() {
        let api = Api::new().await;
        let back_then = Utc::now() - Duration::days(10);
        let original = add(
            &api,
            "the events project is in design",
            MemoryWrite {
                kind: Some(MemoryKind::Project),
                valid_from: Some(back_then),
                ..MemoryWrite::default()
            },
        )
        .await;
        let tools = new_turn(&api);
        call(
            &tools,
            "correct_memory",
            json!({ "id": original, "content": "the events project is shipped" }),
        )
        .await;
        let result = call(
            &tools,
            "recall",
            json!({ "query": "events project", "asOf": (back_then + Duration::days(1)).to_rfc3339() }),
        )
        .await;
        let ids: Vec<&Value> = result["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| &r["id"])
            .collect();
        assert_eq!(ids, vec![&json!(original)]);
        assert_eq!(result["results"][0]["validity"], json!("current"));
    }

    #[tokio::test]
    async fn confirm_memory_on_a_memory_that_hasnt_started_measures_from_its_start() {
        let api = Api::new().await;
        // Postgres keeps microseconds.
        let starts_at =
            DateTime::from_timestamp_micros((Utc::now() + Duration::days(7)).timestamp_micros())
                .unwrap();
        let upcoming = add(
            &api,
            "the user is on vacation",
            MemoryWrite {
                valid_from: Some(starts_at),
                valid_until: Some(starts_at + Duration::days(7)),
                ..MemoryWrite::default()
            },
        )
        .await;
        let result = call(
            &new_turn(&api),
            "confirm_memory",
            json!({ "id": upcoming, "validFor": "P1D" }),
        )
        .await;
        assert_eq!(result["confirmCount"], json!(1));
        assert_eq!(
            at(&result["validUntil"]).timestamp_millis(),
            (starts_at + Duration::days(1)).timestamp_millis()
        );
    }

    #[tokio::test]
    async fn confirm_memory_refuses_a_corrected_or_unknown_memory() {
        let api = Api::new().await;
        let id = add(&api, "GitHub is down", MemoryWrite::default()).await;
        store(&api)
            .supersede(
                &Embedder::Hash,
                id,
                "GitHub is back up",
                MemoryWrite::default(),
            )
            .await
            .unwrap();
        let tools = new_turn(&api);
        let refused = json!({ "error": "no current memory with that id" });
        assert_eq!(
            call(&tools, "confirm_memory", json!({ "id": id })).await,
            refused
        );
        assert_eq!(
            call(
                &tools,
                "confirm_memory",
                json!({ "id": "00000000-0000-4000-8000-000000000000" })
            )
            .await,
            refused
        );
    }

    // ---- decision tools ----

    const SITUATION: &str = "PR acme/api#12 is ready and waiting on review in the billing project";
    const QUESTION: &str = "Should I ask for review in #billing-reviews?";

    async fn consult(turn: &ToolFamily, action: Option<&str>) -> Value {
        let mut input = json!({ "situation": SITUATION, "question": QUESTION });
        if let Some(action) = action {
            input["action"] = json!(action);
        }
        call(turn, "consult_decisions", input).await
    }

    /// Asks in one turn and records the user's answer in the next, as a real
    /// exchange does.
    async fn ask_and_record(api: &Api, answer: Value) -> Value {
        let asked = consult(&new_turn(api), answer["action"].as_str()).await;
        let mut input = json!({
            "questionId": asked["questionId"],
            "situation": SITUATION,
            "question": QUESTION,
        });
        for (k, v) in answer.as_object().unwrap() {
            input[k] = v.clone();
        }
        call(&new_turn(api), "record_decision", input).await
    }

    #[tokio::test]
    async fn decides_from_an_answer_recorded_in_the_same_situation() {
        let api = Api::new().await;
        let recorded = ask_and_record(
            &api,
            json!({ "choice": "post in #billing-reviews", "answer": "yes" }),
        )
        .await;
        let result = consult(&new_turn(&api), None).await;
        assert_eq!(result["verdict"], json!("decide"));
        assert_eq!(result["basis"], json!("same-situation"));
        assert!(
            result["choice"]
                .as_str()
                .unwrap()
                .contains("post in #billing-reviews")
        );
        assert!(result["warning"].is_string());
        let ids: Vec<&Value> = result["precedents"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| &p["id"])
            .collect();
        assert_eq!(ids, vec![&recorded["id"]]);
    }

    #[tokio::test]
    async fn matches_a_decision_by_its_situation_and_question_not_by_the_answer_stored_with_it() {
        let api = Api::new().await;
        ask_and_record(
            &api,
            json!({ "choice": "post in #billing-reviews", "answer": "yes, and tag nobody" }),
        )
        .await;
        let result = consult(&new_turn(&api), None).await;
        let similarity = result["precedents"][0]["similarity"].as_f64().unwrap();
        assert!((similarity - 1.0).abs() < 0.0005, "{similarity}");
    }

    #[tokio::test]
    async fn asks_when_no_answer_was_ever_recorded() {
        let api = Api::new().await;
        add(
            &api,
            "The billing project ships next week",
            MemoryWrite::default(),
        )
        .await;
        let result = consult(&new_turn(&api), None).await;
        assert_eq!(result["verdict"], json!("ask"));
        assert_eq!(result["reason"], json!("no-precedent"));
    }

    #[tokio::test]
    async fn ignores_a_decision_stored_with_plain_remember_which_has_no_answer_to_weigh() {
        let api = Api::new().await;
        add(
            &api,
            &format!("{SITUATION}\nQuestion: {QUESTION}"),
            MemoryWrite {
                kind: Some(MemoryKind::Decision),
                ..MemoryWrite::default()
            },
        )
        .await;
        let result = consult(&new_turn(&api), None).await;
        assert_eq!(result["reason"], json!("no-precedent"));
    }

    #[tokio::test]
    async fn stops_counting_a_decision_once_its_window_has_passed() {
        let api = Api::new().await;
        let recorded = ask_and_record(
            &api,
            json!({ "choice": "post in #billing-reviews", "validFor": "PT1H" }),
        )
        .await;
        let id = uuid::Uuid::parse_str(recorded["id"].as_str().unwrap()).unwrap();
        sqlx::query(
            "UPDATE memories SET valid_from = now() - interval '2 hours', \
             valid_until = now() - interval '1 hour' WHERE id = $1",
        )
        .bind(id)
        .execute(api.db())
        .await
        .unwrap();
        let result = consult(&new_turn(&api), None).await;
        assert_eq!(result["reason"], json!("no-precedent"));
    }

    #[tokio::test]
    async fn only_weighs_answers_about_the_action_being_asked_about() {
        let api = Api::new().await;
        ask_and_record(
            &api,
            json!({ "choice": "approve", "action": "request_review" }),
        )
        .await;
        let other = consult(&new_turn(&api), Some("pick_reviewer")).await;
        assert_eq!(other["reason"], json!("no-precedent"));
        let none = consult(&new_turn(&api), None).await;
        assert_eq!(none["reason"], json!("no-precedent"));
    }

    #[tokio::test]
    async fn always_asks_about_a_tool_that_needs_the_users_go_ahead() {
        let api = Api::new().await;
        // delete_task is destructive and ported; the sidecar's test named
        // start_work_on_issue, whose family isn't ported yet.
        let result = consult(&new_turn(&api), Some("delete_task")).await;
        assert_eq!(result["verdict"], json!("ask"));
        assert_eq!(result["reason"], json!("needs-confirmation"));
    }

    #[tokio::test]
    async fn refuses_to_record_an_answer_in_the_turn_that_asked_the_question() {
        let api = Api::new().await;
        let turn = new_turn(&api);
        let asked = consult(&turn, None).await;
        let result = call(
            &turn,
            "record_decision",
            json!({ "questionId": asked["questionId"], "situation": SITUATION, "question": QUESTION, "choice": "approve" }),
        )
        .await;
        assert!(result["error"].as_str().unwrap().contains("later turn"));
        assert_eq!(count(&api, vec![MemoryKind::Decision]).await, 0);
    }

    #[tokio::test]
    async fn refuses_an_unknown_question_and_records_each_question_once() {
        let api = Api::new().await;
        let asked = consult(&new_turn(&api), None).await;
        let record = |question_id: Value| {
            let turn = new_turn(&api);
            async move {
                call(
                    &turn,
                    "record_decision",
                    json!({ "questionId": question_id, "situation": SITUATION, "question": QUESTION, "choice": "approve" }),
                )
                .await
            }
        };
        let made_up = record(json!("made-up")).await;
        assert!(
            made_up["error"]
                .as_str()
                .unwrap()
                .contains("no open question")
        );
        assert!(record(asked["questionId"].clone()).await["id"].is_string());
        let again = record(asked["questionId"].clone()).await;
        assert!(
            again["error"]
                .as_str()
                .unwrap()
                .contains("no open question")
        );
    }

    #[tokio::test]
    async fn refuses_a_bad_window_and_stores_nothing() {
        let api = Api::new().await;
        let asked = consult(&new_turn(&api), None).await;
        let result = call(
            &new_turn(&api),
            "record_decision",
            json!({
                "questionId": asked["questionId"],
                "situation": SITUATION,
                "question": QUESTION,
                "choice": "approve",
                "validFor": "PT1H",
                "validUntil": "2030-01-01T00:00:00Z",
            }),
        )
        .await;
        assert_eq!(
            result["error"],
            json!("give validFor or validUntil, not both")
        );
        assert_eq!(count(&api, vec![MemoryKind::Decision]).await, 0);
    }

    #[tokio::test]
    async fn wont_correct_or_confirm_a_decision_which_changes_only_by_being_answered_again() {
        let api = Api::new().await;
        let recorded = ask_and_record(&api, json!({ "choice": "approve" })).await;
        let tools = new_turn(&api);
        let corrected = call(
            &tools,
            "correct_memory",
            json!({ "id": recorded["id"], "content": "decline" }),
        )
        .await;
        let confirmed = call(&tools, "confirm_memory", json!({ "id": recorded["id"] })).await;
        assert!(
            corrected["error"]
                .as_str()
                .unwrap()
                .contains("record_decision")
        );
        assert!(
            confirmed["error"]
                .as_str()
                .unwrap()
                .contains("record_decision")
        );
    }

    // A pass consults with the same question it then gives ask_user, which
    // takes 1000 characters.
    #[tokio::test]
    async fn accepts_a_question_up_to_ask_users_1000_character_limit() {
        let api = Api::new().await;
        let tools = new_turn(&api);
        let consult_tool = named(&tools, "consult_decisions");
        let consult = |question: String| {
            consult_tool.execute(
                json!({ "situation": SITUATION, "question": question }),
                context(),
            )
        };
        assert!(consult("x".repeat(1000)).await.is_ok());
        assert!(consult("x".repeat(1001)).await.is_err());
        let record_tool = named(&tools, "record_decision");
        let record = |question: String| {
            record_tool.execute(
                json!({ "questionId": "q", "situation": SITUATION, "question": question, "choice": "yes" }),
                context(),
            )
        };
        // An unknown question id answers with an error value, not a refusal.
        assert!(record("x".repeat(1000)).await.is_ok());
        assert!(record("x".repeat(1001)).await.is_err());
    }
}

mod projects {
    use yarvis_server::features::projects::tools;

    use super::*;

    #[tokio::test]
    async fn schemas_match_the_sidecars() {
        let api = Api::without_db().await;
        assert_matches_fixture(&tools::tools(&deps(&api, "")), "projects");
    }

    #[tokio::test]
    async fn tracks_a_ticket_and_reads_it_back_in_the_overview() {
        let api = Api::new().await;
        let family = tools::tools(&deps(&api, ""));
        let project = call(&family, "upsert_project", json!({ "name": "Billing" })).await;
        assert_eq!(project["created"], json!(true));
        let again = call(&family, "upsert_project", json!({ "name": "billing" })).await;
        assert_eq!(
            (again["id"].clone(), again["created"].clone()),
            (project["id"].clone(), json!(false))
        );
        call(
            &family,
            "track_project_item",
            json!({ "projectId": project["id"], "kind": "jira", "externalKey": "BILL-1", "title": "Invoices", "priority": "high" }),
        )
        .await;
        let overview = call(
            &family,
            "get_project",
            json!({ "projectId": project["id"] }),
        )
        .await;
        assert_eq!(overview["items"][0]["externalKey"], json!("BILL-1"));
        assert_eq!(overview["items"][0]["priority"], json!("high"));
    }

    #[tokio::test]
    async fn reports_an_unknown_project() {
        let api = Api::new().await;
        let family = tools::tools(&deps(&api, ""));
        let result = call(
            &family,
            "get_project",
            json!({ "projectId": "00000000-0000-4000-8000-000000000000" }),
        )
        .await;
        assert_eq!(result, json!({ "error": "no project with that id" }));
    }

    #[tokio::test]
    async fn refuses_a_name_over_120_characters() {
        let api = Api::new().await;
        let family = tools::tools(&deps(&api, ""));
        let result = named(&family, "upsert_project")
            .execute(json!({ "name": "x".repeat(121) }), context())
            .await;
        assert!(result.is_err());
    }
}

mod todos {
    use yarvis_server::features::todos::tools;

    use super::*;

    #[tokio::test]
    async fn schemas_match_the_sidecars() {
        let api = Api::without_db().await;
        assert_matches_fixture(&tools::tools(&deps(&api, "")), "todos");
    }

    #[tokio::test]
    async fn notes_accumulate_on_update() {
        let api = Api::new().await;
        let family = tools::tools(&deps(&api, ""));
        let todo = call(
            &family,
            "create_todo",
            json!({ "title": "Prep for standup", "dueAt": "2026-12-05T09:00:00Z" }),
        )
        .await;
        for note in ["drafted", "sent"] {
            call(
                &family,
                "update_todo",
                json!({ "id": todo["id"], "note": note }),
            )
            .await;
        }
        let read = call(&family, "get_todo", json!({ "id": todo["id"] })).await;
        assert_eq!(read["notes"].as_array().unwrap().len(), 2);
        assert_eq!(read["dueAt"], json!("2026-12-05T09:00:00.000Z"));
        let listed = call(&family, "list_todos", json!({})).await;
        assert_eq!(listed[0]["noteCount"], json!(2));
    }

    #[tokio::test]
    async fn refuses_a_due_date_without_an_offset() {
        let api = Api::new().await;
        let family = tools::tools(&deps(&api, ""));
        let result = named(&family, "create_todo")
            .execute(
                json!({ "title": "x", "dueAt": "2026-12-05T09:00:00" }),
                context(),
            )
            .await;
        assert!(result.is_err());
    }
}

mod events {
    use yarvis_server::features::events::{EventType, NewEvent, record_event, tools};

    use super::*;

    #[tokio::test]
    async fn schemas_match_the_sidecars() {
        let api = Api::without_db().await;
        assert_matches_fixture(&tools::tools(&deps(&api, "")), "events");
    }

    #[tokio::test]
    async fn searches_and_counts_the_log() {
        let api = Api::new().await;
        for kind in [EventType::PrApproved, EventType::TaskCreated] {
            record_event(
                api.db(),
                &NewEvent {
                    payload: Some(json!({ "title": "Invoices" })),
                    ..NewEvent::new(kind)
                },
            )
            .await
            .unwrap();
        }
        let family = tools::tools(&deps(&api, ""));
        let found = call(
            &family,
            "search_events",
            json!({ "types": ["pr.approved"], "query": "invoices" }),
        )
        .await;
        assert_eq!(found["events"].as_array().unwrap().len(), 1);
        let summary = call(&family, "activity_summary", json!({})).await;
        assert_eq!(summary["total"], json!(2));
        assert_eq!(summary["reviewActivity"], json!(1));
    }

    #[tokio::test]
    async fn refuses_an_unknown_event_type() {
        let api = Api::new().await;
        let family = tools::tools(&deps(&api, ""));
        let result = named(&family, "search_events")
            .execute(json!({ "types": ["made.up"] }), context())
            .await;
        assert!(result.is_err());
    }
}
