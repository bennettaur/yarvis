//! Custom providers against a fake gateway: what an effort level sends, and
//! the LiteLLM Responses quirks. Ports `effort.test.ts` and
//! `responsesCompat.test.ts`.

mod common;

use std::sync::Arc;

use common::{FakeServer, Reply, api_key, context, custom_provider, model};
use serde_json::{Value, json};
use yarvis_llm::catalog::{ModelCapability, ModelInfo};
use yarvis_llm::effort::ReasoningEffort;
use yarvis_llm::generate::{GenerateOptions, StopCondition, ToolSet, generate_text, tool};
use yarvis_llm::registry::{CustomProviderApiKind, resolve_model};
use yarvis_llm::types::Message;

use ModelCapability::{Chat, Reasoning};

fn responses_reply() -> Value {
    json!({
        "id": "resp_1", "created_at": 0, "model": "m", "object": "response", "status": "completed",
        "output": [{
            "type": "message", "id": "msg_1", "role": "assistant", "status": "completed",
            "content": [{"type": "output_text", "text": "OK", "annotations": []}]
        }],
        "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}
    })
}

fn messages_reply() -> Value {
    json!({
        "id": "msg_1", "type": "message", "role": "assistant", "model": "m",
        "content": [{"type": "text", "text": "OK"}],
        "stop_reason": "end_turn", "stop_sequence": null,
        "usage": {"input_tokens": 1, "output_tokens": 1}
    })
}

fn chat_completions_reply() -> Value {
    json!({
        "id": "chatcmpl_1", "object": "chat.completion", "created": 0, "model": "m",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": "OK"}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
    })
}

/// Saves a provider pointed at a fake gateway, sends one prompt, and returns
/// the request body.
async fn request_body_for(
    kind: CustomProviderApiKind,
    entry: ModelInfo,
    effort: Option<ReasoningEffort>,
) -> Value {
    let reply = match kind {
        CustomProviderApiKind::Anthropic => messages_reply(),
        CustomProviderApiKind::Openai => responses_reply(),
        _ => chat_completions_reply(),
    };
    let server = FakeServer::start(vec![Reply::json(reply)]).await;
    let model_id = entry.id.clone();
    let row = custom_provider("gw", kind, &format!("{}/v1", server.base), vec![entry]);
    let ctx = context(vec![(row, api_key("sk-fake"))]);
    let model = resolve_model(&ctx, "custom:gw", &model_id, effort).unwrap();
    let mut options = GenerateOptions::new(model);
    options.system = Some("Be brief.".into());
    options.messages = vec![Message::user("hi")];
    let result = generate_text(options).await.unwrap();
    assert_eq!(result.text, "OK");
    server.request(0).json()
}

#[tokio::test]
async fn sends_the_effort_to_a_proxys_responses_model_tagged_reasoning() {
    let body = request_body_for(
        CustomProviderApiKind::Openai,
        model("bedrock-claude-opus-5-5", &[Chat, Reasoning]),
        Some(ReasoningEffort::High),
    )
    .await;
    assert_eq!(body["reasoning"]["effort"], "high");
    // Forcing reasoning must not move the system prompt to the `developer` role.
    assert_eq!(body["input"][0]["role"], "system");
}

#[tokio::test]
async fn asks_a_tagged_responses_model_for_its_reasoning_back_with_or_without_an_effort() {
    let body = request_body_for(
        CustomProviderApiKind::Openai,
        model("azure-gpt-5", &[Chat, Reasoning]),
        None,
    )
    .await;
    assert_eq!(body["store"], false);
    assert_eq!(body["include"], json!(["reasoning.encrypted_content"]));
}

#[tokio::test]
async fn doesnt_ask_an_untagged_responses_model_for_reasoning() {
    let body = request_body_for(
        CustomProviderApiKind::Openai,
        model("gpt-4o", &[Chat]),
        None,
    )
    .await;
    assert_eq!(body["store"], false);
    assert!(body.get("include").is_none());
}

#[tokio::test]
async fn sends_the_effort_to_a_chat_completions_proxy_and_keeps_its_system_prompt_as_system() {
    let body = request_body_for(
        CustomProviderApiKind::OpenaiChat,
        model("gpt-oss-120b", &[Chat, Reasoning]),
        Some(ReasoningEffort::High),
    )
    .await;
    assert_eq!(body["reasoning_effort"], "high");
    assert_eq!(body["messages"][0]["role"], "system");
}

#[tokio::test]
async fn sends_no_effort_to_a_model_that_isnt_tagged_reasoning() {
    let body = request_body_for(
        CustomProviderApiKind::Openai,
        model("gpt-4o", &[Chat]),
        Some(ReasoningEffort::High),
    )
    .await;
    assert!(body.get("reasoning").is_none());
}

#[tokio::test]
async fn sends_no_effort_when_none_is_chosen() {
    let body = request_body_for(
        CustomProviderApiKind::Openai,
        model("bedrock-claude-opus-5-5", &[Chat, Reasoning]),
        None,
    )
    .await;
    assert!(body.get("reasoning").is_none());
}

#[tokio::test]
async fn maps_the_effort_onto_an_anthropic_kind_proxys_own_field() {
    let body = request_body_for(
        CustomProviderApiKind::Anthropic,
        model("claude-opus-4-7", &[Chat, Reasoning]),
        Some(ReasoningEffort::Low),
    )
    .await;
    assert_eq!(body["output_config"]["effort"], "low");
}

/// A non-streamed reply shaped like LiteLLM's for a Bedrock Claude: the
/// reasoning item has no `summary`.
fn litellm_reply(output: Value) -> Value {
    json!({
        "id": "resp_1", "created_at": 1792596378, "error": null, "incomplete_details": null,
        "model": "bedrock-claude-opus-5-5", "object": "response", "output": output,
        "status": "completed", "text": {},
        "usage": {"input_tokens": 10, "output_tokens": 5, "total_tokens": 15}
    })
}

const ENCRYPTED: &str = r#"[{"type":"thinking","thinking":"","signature":"sig"}]"#;

fn reasoning_item() -> Value {
    json!({
        "type": "reasoning", "id": "rs_1", "status": "completed", "role": "assistant",
        "content": [], "encrypted_content": ENCRYPTED
    })
}

fn message_item(text: &str) -> Value {
    json!({
        "type": "message", "id": "msg_1", "status": "completed", "role": "assistant",
        "content": [{"type": "output_text", "text": text, "annotations": []}]
    })
}

async fn litellm(replies: Vec<Value>) -> (FakeServer, GenerateOptions) {
    let server = FakeServer::start(replies.into_iter().map(Reply::json).collect()).await;
    let row = custom_provider(
        "litellm",
        CustomProviderApiKind::Openai,
        &format!("{}/v1", server.base),
        vec![model("bedrock-claude-opus-5-5", &[Chat])],
    );
    let ctx = context(vec![(row, api_key("sk-fake"))]);
    let model = resolve_model(&ctx, "custom:litellm", "bedrock-claude-opus-5-5", None).unwrap();
    (server, GenerateOptions::new(model))
}

#[tokio::test]
async fn accepts_a_reasoning_item_with_no_summary() {
    let (_server, mut options) = litellm(vec![litellm_reply(json!([
        reasoning_item(),
        message_item("Done.")
    ]))])
    .await;
    options.messages = vec![Message::user("Summarize my week.")];
    assert_eq!(generate_text(options).await.unwrap().text, "Done.");
}

#[tokio::test]
async fn replays_reasoning_inline_on_the_next_step_instead_of_by_id() {
    let (server, mut options) = litellm(vec![
        litellm_reply(json!([
            reasoning_item(),
            {"type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "lookup",
             "arguments": "{}", "status": "completed"}
        ])),
        litellm_reply(json!([message_item("Found it.")])),
    ])
    .await;
    options.messages = vec![Message::user("Look it up.")];
    options.tools = ToolSet::new([tool("lookup", "", json!({"type": "object"}), |_, _| {
        Box::pin(async { Ok(json!("ok")) })
    })]);
    options.stop_when = vec![StopCondition::StepCount(3)];
    let result = generate_text(options).await.unwrap();

    assert_eq!(result.text, "Found it.");
    assert_eq!(server.request(0).json()["store"], false);
    let replayed = server.request(1).json()["input"].clone();
    let items = replayed.as_array().unwrap();
    assert!(items.iter().all(|i| i["type"] != "item_reference"));
    let reasoning = items.iter().find(|i| i["type"] == "reasoning").unwrap();
    assert_eq!(reasoning["encrypted_content"], ENCRYPTED);
    assert_eq!(reasoning["id"], "rs_1");
    let output = items
        .iter()
        .find(|i| i["type"] == "function_call_output")
        .unwrap();
    assert_eq!(output["call_id"], "call_1");
    assert_eq!(output["output"], "ok");
}

#[tokio::test]
async fn keeps_a_summary_the_gateway_did_send() {
    let mut item = reasoning_item();
    item["summary"] = json!([{"type": "summary_text", "text": "thought"}]);
    let (server, mut options) =
        litellm(vec![litellm_reply(json!([item, message_item("Done.")]))]).await;
    options.messages = vec![Message::user("hi")];
    let result = generate_text(options).await.unwrap();
    // The summary comes back as the reasoning text and is replayed as given.
    let reasoning = result.steps[0]
        .content
        .iter()
        .find_map(|p| match p {
            yarvis_llm::types::AssistantPart::Reasoning(r) => Some(r.text.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(reasoning, "thought");
    assert_eq!(server.requests().len(), 1);
}

#[tokio::test]
async fn reports_a_gateway_error_that_isnt_json_with_its_status_and_text() {
    let server = FakeServer::start(vec![Reply::text(502, "upstream timeout")]).await;
    let row = custom_provider(
        "litellm",
        CustomProviderApiKind::Openai,
        &format!("{}/v1", server.base),
        vec![model("gpt-4o", &[Chat])],
    );
    let ctx = context(vec![(row, api_key("sk-fake"))]);
    let mut options =
        GenerateOptions::new(resolve_model(&ctx, "custom:litellm", "gpt-4o", None).unwrap());
    options.messages = vec![Message::user("hi")];
    options.max_retries = 0;
    let error = generate_text(options).await.unwrap_err();
    assert_eq!(error.status(), Some(502));
    assert!(error.to_string().contains("upstream timeout"), "{error}");
}

#[test]
fn a_shared_model_is_usable_across_threads() {
    fn assert_send_sync<T: Send + Sync + ?Sized>() {}
    assert_send_sync::<Arc<dyn yarvis_llm::model::LanguageModel>>();
}
