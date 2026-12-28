//! Which turns offer `run_code`, and its switch. Programs themselves run in
//! `yarvis-code-mode`'s tests, which need Monty installed.

use axum::http::StatusCode;
use futures_util::StreamExt;
use serde_json::{Value, json};
use yarvis_llm::testing::{CallKind, ScriptedModel, Step};
use yarvis_server::features::chat::agent::{AgentTurnParams, run_agent_turn};
use yarvis_server::features::chat::service::create_session;
use yarvis_server::features::chat::types::{ChatMessageMetadata, MessageSource};
use yarvis_server::features::code_mode::{RUN_CODE, check_ready};

use crate::common::features::Api;

/// Whether a turn from `source` (typed when `None`) is offered `run_code`.
async fn offered(api: &Api, source: Option<MessageSource>) -> bool {
    let session = create_session(api.db(), None, false).await.unwrap().id;
    let model = ScriptedModel::new(vec![Step::text("ok")]);
    let mut params = AgentTurnParams::new(api.state.clone(), model.clone(), session, "hi");
    params.user_metadata = source.map(|source| ChatMessageMetadata {
        source: Some(source),
        ..ChatMessageMetadata::default()
    });
    run_agent_turn(params).collect::<Vec<_>>().await;
    let request = &model.requests_by(CallKind::Stream)[0];
    assert!(request.tools.iter().any(|t| t.name == "list_tasks"));
    request.tools.iter().any(|t| t.name == RUN_CODE)
}

#[tokio::test]
async fn only_a_typed_turn_is_offered_run_code_and_only_once_it_is_on() {
    let api = Api::new().await;
    // Nothing has synced the built-ins into this database.
    sqlx::query(
        "INSERT INTO agent_tools (id, source, server_id, name, description, policy, content_hash)
         VALUES ('builtin:list_tasks', 'builtin', NULL, 'list_tasks', '', 'always', '')",
    )
    .execute(api.db())
    .await
    .unwrap();
    assert!(!offered(&api, None).await);

    api.state.settings.set_code_mode(true).unwrap();
    assert!(offered(&api, None).await);
    assert!(offered(&api, Some(MessageSource::Telegram)).await);
    for source in [
        MessageSource::Voice,
        MessageSource::Browser,
        MessageSource::Meeting,
        MessageSource::HeadsDown,
        MessageSource::ScheduledTask,
    ] {
        assert!(!offered(&api, Some(source)).await, "{source:?}");
    }
}

/// Whether Monty works here depends on the machine, so this checks the rule:
/// the switch goes on only when the server says it can run a program.
#[tokio::test]
async fn the_switch_stays_off_when_the_server_cant_run_a_program() {
    let api = Api::new().await;
    let (status, body) = api.core("set_code_mode", json!({ "enabled": true })).await;
    let (_, settings) = api.core("get_settings", json!({})).await;
    let ready = check_ready().await.is_ok();
    assert!(!ready || cfg!(target_os = "macos"));
    assert_eq!(status == StatusCode::OK, ready);
    if ready {
        assert_eq!(settings["codeMode"], json!(true));
    } else {
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let why = body["error"].as_str().unwrap();
        assert!(!why.is_empty());
        if !cfg!(target_os = "macos") {
            assert!(why.contains("only on macOS"), "{why}");
        }
        assert_eq!(settings["codeMode"], Value::Null);
    }

    let (status, settings) = api.core("set_code_mode", json!({ "enabled": false })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(settings["codeMode"], Value::Null);
}
