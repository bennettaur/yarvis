//! Tests for questions to the user. Ported from
//! `sidecar/src/questions/routes.test.ts` and `tools.test.ts`.
//!
//! The sidecar drove the asking side over the MCP endpoint. That endpoint is
//! ported separately, so these tests ask through the service the endpoint
//! calls, as a coding agent's call does, and answer through the routes. The
//! MCP-only cases (reply headers, the session-token proof, refusing bad
//! input over MCP) belong with the endpoint's tests.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::StatusCode;
use serde_json::{Value, json};
use sqlx::Row;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use yarvis_llm::generate::{Tool, ToolContext};
use yarvis_server::features::chat::tool_family::{AttentionState, ToolDeps, UntrustedReads};
use yarvis_server::features::questions::contract::{
    AskInput, NO_SUCH_QUESTION, PENDING_MESSAGE, may_wait_on, reply_payload,
};
use yarvis_server::features::questions::*;

use crate::common::features::Api;

const WORKSPACE_ID: &str = "11111111-1111-1111-1111-111111111111";

fn session_key() -> String {
    format!("ws-claude:{WORKSPACE_ID}")
}

async fn api() -> Api {
    let api = Api::new().await;
    sqlx::query(
        "INSERT INTO workspaces (id, name, slug, status, root_path)
         VALUES ($1, 'Fix the API', 'fix-the-api', 'active', '/tmp/ws')",
    )
    .bind(Uuid::parse_str(WORKSPACE_ID).unwrap())
    .execute(api.db())
    .await
    .unwrap();
    api
}

fn ask_input(task: &str) -> AskInput {
    serde_json::from_value(json!({
        "task": task,
        "reason": "Two reasonable limits; the choice changes the config shape",
        "questions": [
            {
                "question": "Which limiter should the API use?",
                "header": "Limiter",
                "options": [{ "label": "Token bucket" }, { "label": "Fixed window" }],
            },
            { "question": "Anything else I should know?" },
        ],
    }))
    .unwrap()
}

const TASK: &str = "Adding rate limiting to the public API";

#[derive(Clone)]
struct Origin {
    session_key: Option<String>,
    workspace_id: Option<Uuid>,
}

fn own_session() -> Origin {
    Origin {
        session_key: Some(session_key()),
        workspace_id: Some(Uuid::parse_str(WORKSPACE_ID).unwrap()),
    }
}

/// A coding agent's `ask_user` call: asks, then blocks on the answer, as the
/// MCP tool does. Returns the payload it would hand the agent.
fn ask(api: &Api, task: &str, origin: Origin) -> JoinHandle<Value> {
    let db = api.db().clone();
    let state = api.state.questions.clone();
    let input = ask_input(task);
    tokio::spawn(async move {
        let row = ask_questions(
            &db,
            AskQuestions {
                from: Asker::CodingAgent,
                session_key: origin.session_key,
                workspace_id: origin.workspace_id,
                context: input.context(),
                questions: input.questions,
            },
        )
        .await
        .unwrap();
        let reply = wait_for_reply(
            &db,
            &state,
            row.id,
            Duration::from_secs(30),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        reply_payload(reply.as_ref().unwrap_or(&row), PENDING_MESSAGE)
    })
}

async fn until<F, Fut>(what: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    for _ in 0..400 {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("timed out waiting for {what}");
}

/// Waits for blocked `ask_user` calls to have stored `count` pending
/// questions, oldest first.
async fn pending_question_ids(api: &Api, count: usize) -> Vec<Uuid> {
    for _ in 0..400 {
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM agent_questions WHERE status = 'pending' ORDER BY created_at",
        )
        .fetch_all(api.db())
        .await
        .unwrap();
        if ids.len() >= count {
            return ids;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("the questions never appeared");
}

async fn pending_question_id(api: &Api) -> Uuid {
    pending_question_ids(api, 1).await[0]
}

/// The attention item that points at `question_id`. The question is stored
/// before its item is raised, so this waits for it.
async fn attention_item_for(api: &Api, question_id: Uuid) -> sqlx::postgres::PgRow {
    for _ in 0..400 {
        let row = sqlx::query(
            "SELECT id, source::text, kind::text, status::text, title, session_key,
                    workspace_id, nav_target
             FROM attention_items WHERE payload->>'questionId' = $1",
        )
        .bind(question_id.to_string())
        .fetch_optional(api.db())
        .await
        .unwrap();
        if let Some(row) = row {
            return row;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("the attention item for question {question_id} never appeared");
}

async fn attention_statuses(api: &Api) -> Vec<String> {
    sqlx::query_scalar("SELECT status::text FROM attention_items")
        .fetch_all(api.db())
        .await
        .unwrap()
}

async fn answer(api: &Api, id: Uuid, answers: Value) -> StatusCode {
    api.call(
        "POST",
        &format!("/api/questions/{id}/answer"),
        Some(json!({ "answers": answers })),
    )
    .await
    .0
}

async fn decline(api: &Api, id: Uuid) -> StatusCode {
    api.call("POST", &format!("/api/questions/{id}/decline"), None)
        .await
        .0
}

#[tokio::test]
async fn raises_a_question_in_the_attention_stream_and_returns_the_users_answers() {
    let api = api().await;
    let call = ask(&api, TASK, own_session());
    let id = pending_question_id(&api).await;

    let item = attention_item_for(&api, id).await;
    assert_eq!(item.get::<String, _>("source"), "system");
    assert_eq!(item.get::<String, _>("kind"), "question");
    assert_eq!(item.get::<String, _>("status"), "pending");
    assert_eq!(item.get::<String, _>("title"), "Fix the API");
    assert_eq!(
        item.get::<Option<Uuid>, _>("workspace_id")
            .unwrap()
            .to_string(),
        WORKSPACE_ID
    );

    let (status, question) = api.get(&format!("/api/questions/{id}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        question["context"],
        json!({ "task": TASK, "reason": "Two reasonable limits; the choice changes the config shape" })
    );

    let answered = answer(
        &api,
        id,
        json!([{ "selected": ["Token bucket"] }, { "selected": [], "text": "Keep it per-user" }]),
    )
    .await;
    assert_eq!(answered, StatusCode::OK);

    assert_eq!(
        call.await.unwrap(),
        json!({
            "status": "answered",
            "answers": [
                { "question": "Which limiter should the API use?", "selected": ["Token bucket"] },
                { "question": "Anything else I should know?", "selected": [], "text": "Keep it per-user" },
            ],
        })
    );
    assert_eq!(attention_statuses(&api).await, vec!["resolved"]);
}

#[tokio::test]
async fn stops_waiting_when_the_client_hangs_up_and_keeps_the_question_answerable() {
    let api = api().await;
    let input = ask_input(TASK);
    let row = ask_questions(
        api.db(),
        AskQuestions {
            from: Asker::CodingAgent,
            session_key: Some(session_key()),
            workspace_id: None,
            context: input.context(),
            questions: input.questions,
        },
    )
    .await
    .unwrap();
    let hang_up = CancellationToken::new();
    let wait = {
        let (db, state, hang_up) = (
            api.db().clone(),
            api.state.questions.clone(),
            hang_up.clone(),
        );
        tokio::spawn(async move {
            wait_for_reply(&db, &state, row.id, Duration::from_secs(30), &hang_up).await
        })
    };
    until("the waiter", || async {
        api.state.questions.has_waiter(row.id)
    })
    .await;
    hang_up.cancel();
    let still = wait.await.unwrap().unwrap().unwrap();
    assert_eq!(still.status, QuestionStatus::Pending);
    assert!(!api.state.questions.has_waiter(row.id));
    assert_eq!(
        answer(
            &api,
            row.id,
            json!([{ "selected": ["Token bucket"] }, { "selected": [], "text": "No" }])
        )
        .await,
        StatusCode::OK
    );
}

#[tokio::test]
async fn tells_the_agent_when_the_user_declines() {
    let api = api().await;
    let call = ask(&api, TASK, own_session());
    let id = pending_question_id(&api).await;
    assert_eq!(decline(&api, id).await, StatusCode::OK);
    assert_eq!(call.await.unwrap()["status"], "declined");
    assert_eq!(decline(&api, id).await, StatusCode::CONFLICT);
}

#[tokio::test]
async fn rejects_answers_that_dont_fit_the_questions() {
    let api = api().await;
    let call = ask(&api, TASK, own_session());
    let id = pending_question_id(&api).await;

    for answers in [
        json!([{ "selected": ["Token bucket"] }]),
        json!([{ "selected": ["Leaky bucket"] }, { "selected": [], "text": "x" }]),
        json!([{ "selected": ["Token bucket", "Fixed window"] }, { "selected": [], "text": "x" }]),
        json!([{ "selected": ["Token bucket"] }, { "selected": [] }]),
    ] {
        assert_eq!(
            answer(&api, id, answers.clone()).await,
            StatusCode::BAD_REQUEST,
            "{answers}"
        );
    }

    decline(&api, id).await;
    call.await.unwrap();
}

#[tokio::test]
async fn keeps_a_question_pending_when_its_session_is_marked_read_on_view() {
    let api = api().await;
    let call = ask(&api, TASK, own_session());
    let id = pending_question_id(&api).await;
    attention_item_for(&api, id).await;

    let (_, cleared) = api
        .call(
            "POST",
            "/api/attention/clear",
            Some(json!({ "sessionKey": session_key(), "status": "read" })),
        )
        .await;
    assert_eq!(cleared, json!([]));

    decline(&api, id).await;
    call.await.unwrap();
}

#[tokio::test]
async fn returns_an_answer_already_given_without_waiting() {
    let api = api().await;
    let call = ask(&api, TASK, own_session());
    let id = pending_question_id(&api).await;
    decline(&api, id).await;
    call.await.unwrap();

    let row = tokio::time::timeout(
        Duration::from_secs(5),
        wait_for_reply(
            api.db(),
            &api.state.questions,
            id,
            Duration::from_secs(60),
            &CancellationToken::new(),
        ),
    )
    .await
    .expect("it waited")
    .unwrap()
    .unwrap();
    assert_eq!(row.status, QuestionStatus::Declined);
}

#[tokio::test]
async fn keeps_a_sessions_bell_up_until_its_last_question_is_answered() {
    let api = api().await;
    let first = ask(&api, TASK, own_session());
    let first_id = pending_question_ids(&api, 1).await[0];
    // The first item is up before the second ask, so the second must
    // coalesce onto it.
    let first_item: Uuid = attention_item_for(&api, first_id).await.get("id");
    let second = ask(&api, "A second question", own_session());
    let second_id = pending_question_ids(&api, 2).await[1];

    let (_, listed) = api
        .get(&format!(
            "/api/questions?sessionKey={}",
            urlencoding(&session_key())
        ))
        .await;
    let listed: Vec<&str> = listed
        .as_array()
        .unwrap()
        .iter()
        .map(|q| q["id"].as_str().unwrap())
        .collect();
    assert_eq!(listed, vec![first_id.to_string(), second_id.to_string()]);
    // Both questions share the session's one attention item.
    let second_item: Uuid = attention_item_for(&api, second_id).await.get("id");
    assert_eq!(second_item, first_item);
    assert_eq!(attention_statuses(&api).await.len(), 1);

    decline(&api, first_id).await;
    first.await.unwrap();
    assert_eq!(attention_statuses(&api).await, vec!["pending"]);

    decline(&api, second_id).await;
    second.await.unwrap();
    assert_eq!(attention_statuses(&api).await, vec!["resolved"]);
}

fn urlencoding(raw: &str) -> String {
    url::form_urlencoded::byte_serialize(raw.as_bytes()).collect()
}

#[tokio::test]
async fn clears_a_question_from_a_client_yarvis_didnt_launch_by_its_own_id() {
    let api = api().await;
    let call = ask(
        &api,
        TASK,
        Origin {
            session_key: None,
            workspace_id: None,
        },
    );
    let id = pending_question_id(&api).await;

    let item = attention_item_for(&api, id).await;
    assert_eq!(item.get::<Option<String>, _>("session_key"), None);
    assert_eq!(item.get::<Option<Uuid>, _>("workspace_id"), None);
    assert_eq!(item.get::<String, _>("title"), "Claude session");
    assert_eq!(item.get::<Option<Value>, _>("nav_target"), None);

    decline(&api, id).await;
    assert_eq!(call.await.unwrap()["status"], "declined");
    assert_eq!(attention_statuses(&api).await, vec!["resolved"]);
}

#[tokio::test]
async fn drops_a_workspace_header_that_names_no_workspace() {
    let api = api().await;
    let call = ask(
        &api,
        TASK,
        Origin {
            session_key: Some("terminal/t1/p1".into()),
            workspace_id: Some(Uuid::parse_str("22222222-2222-2222-2222-222222222222").unwrap()),
        },
    );
    let id = pending_question_id(&api).await;
    let workspace: Option<Uuid> = sqlx::query_scalar("SELECT workspace_id FROM agent_questions")
        .fetch_one(api.db())
        .await
        .unwrap();
    assert_eq!(workspace, None);

    decline(&api, id).await;
    call.await.unwrap();
}

#[tokio::test]
async fn only_lets_the_asking_session_wait_on_its_question() {
    let api = api().await;
    let call = ask(&api, TASK, own_session());
    let id = pending_question_id(&api).await;
    decline(&api, id).await;
    call.await.unwrap();

    let row = get_question(api.db(), id).await.unwrap().unwrap();
    assert!(may_wait_on(&row, Some(&session_key())));
    assert!(!may_wait_on(&row, Some("ws-claude:someone-else")));
}

#[tokio::test]
async fn answers_400_for_a_malformed_id_404_for_an_unknown_one_and_needs_a_session_key() {
    let api = api().await;
    assert_eq!(
        api.get("/api/questions/nope").await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        api.get("/api/questions/33333333-3333-3333-3333-333333333333")
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        decline(
            &api,
            Uuid::parse_str("33333333-3333-3333-3333-333333333333").unwrap()
        )
        .await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(api.get("/api/questions").await.0, StatusCode::BAD_REQUEST);
}

// ---- the in-app agent's question tools ----

fn deps(api: &Api, session_id: &str, at_the_app: bool) -> ToolDeps {
    ToolDeps {
        state: api.state.clone(),
        session_id: session_id.into(),
        attention: Arc::new(Mutex::new(AttentionState::default())),
        remote_control: false,
        untrusted_reads: Arc::new(UntrustedReads::default()),
        at_the_app,
        unattended: false,
        specialist_run: false,
        scheduled_task: None,
    }
}

fn chat_tool(api: &Api, session_id: &str, name: &str) -> Arc<dyn Tool> {
    tools::tools(&deps(api, session_id, true))
        .tools
        .into_iter()
        .find(|t| t.tool.spec().name == name)
        .unwrap()
        .tool
}

fn context(cancel: CancellationToken) -> ToolContext {
    ToolContext {
        tool_call_id: "call-1".into(),
        messages: Arc::new(Vec::new()),
        cancel,
    }
}

fn chat_ask() -> Value {
    json!({
        "task": "Planning your week",
        "questions": [
            { "question": "Should Friday stay meeting-free?", "options": [{ "label": "Yes" }, { "label": "No" }] },
        ],
    })
}

fn spawn_call(tool: Arc<dyn Tool>, input: Value, cancel: CancellationToken) -> JoinHandle<Value> {
    tokio::spawn(async move { tool.execute(input, context(cancel)).await.unwrap() })
}

#[tokio::test]
async fn asks_through_the_bell_as_yarvis_and_returns_the_users_answer() {
    let api = Api::new().await;
    let call = spawn_call(
        chat_tool(&api, "chat-1", "ask_user"),
        chat_ask(),
        CancellationToken::new(),
    );
    let id = pending_question_id(&api).await;

    let item = attention_item_for(&api, id).await;
    assert_eq!(item.get::<String, _>("source"), "chat-agent");
    assert_eq!(
        item.get::<Option<String>, _>("session_key").as_deref(),
        Some("chat:chat-1")
    );
    assert_eq!(item.get::<String, _>("title"), "Yarvis");
    assert_eq!(
        item.get::<Option<Value>, _>("nav_target"),
        Some(json!({ "type": "chat" }))
    );

    reply_to_question(
        api.db(),
        &api.state.questions,
        id,
        QuestionReply::Answered(vec![
            serde_json::from_value(json!({ "selected": ["Yes"] })).unwrap(),
        ]),
    )
    .await
    .unwrap();
    assert_eq!(
        call.await.unwrap(),
        json!({
            "status": "answered",
            "answers": [{ "question": "Should Friday stay meeting-free?", "selected": ["Yes"] }],
        })
    );
}

#[tokio::test]
async fn lets_only_the_asking_chat_wait_on_its_question() {
    let api = Api::new().await;
    let call = spawn_call(
        chat_tool(&api, "chat-1", "ask_user"),
        chat_ask(),
        CancellationToken::new(),
    );
    let id = pending_question_id(&api).await;
    reply_to_question(api.db(), &api.state.questions, id, QuestionReply::Declined)
        .await
        .unwrap();
    call.await.unwrap();

    let input = json!({ "questionId": id });
    let other = chat_tool(&api, "chat-2", "wait_for_answer");
    assert_eq!(
        other
            .execute(input.clone(), context(CancellationToken::new()))
            .await
            .unwrap(),
        json!({ "error": NO_SUCH_QUESTION })
    );
    let own = chat_tool(&api, "chat-1", "wait_for_answer");
    assert_eq!(
        own.execute(input, context(CancellationToken::new()))
            .await
            .unwrap()["status"],
        "declined"
    );
}

#[tokio::test]
async fn stops_waiting_as_soon_as_the_chat_turn_is_aborted() {
    let api = Api::new().await;
    let cancel = CancellationToken::new();
    let started = std::time::Instant::now();
    let call = spawn_call(
        chat_tool(&api, "chat-1", "ask_user"),
        chat_ask(),
        cancel.clone(),
    );
    let id = pending_question_id(&api).await;

    cancel.cancel();
    let result = call.await.unwrap();
    assert_eq!(result["status"], "pending");
    assert_eq!(result["questionId"], id.to_string());
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[tokio::test]
async fn is_offered_only_where_the_user_can_answer_in_the_bell() {
    let api = Api::new().await;
    let names = |at_the_app: bool| -> Vec<String> {
        tools::tools(&deps(&api, "chat-1", at_the_app))
            .tools
            .iter()
            .map(|t| t.tool.spec().name.clone())
            .collect()
    };
    assert_eq!(names(true), vec!["ask_user", "wait_for_answer"]);
    // Telegram, a heads-down pass and a delegated run: a heads-down pass has
    // its own ask_user, which never waits, and must not share the name.
    assert!(names(false).is_empty());
}
