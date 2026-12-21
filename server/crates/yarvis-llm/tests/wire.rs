//! Each provider client against a fake server: the exact request it sends,
//! how it parses a realistic streamed reply, and how it maps errors.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{FakeServer, Reply};
use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use yarvis_llm::aws::{AwsCredentials, BedrockAuth};
use yarvis_llm::error::{LlmError, TransportKind};
use yarvis_llm::http::default_http_client;
use yarvis_llm::model::LanguageModel;
use yarvis_llm::providers::ClientConfig;
use yarvis_llm::providers::anthropic::AnthropicModel;
use yarvis_llm::providers::bedrock::{BedrockConfig, BedrockModel};
use yarvis_llm::providers::gemini::GeminiModel;
use yarvis_llm::providers::openai_chat::OpenAiChatModel;
use yarvis_llm::providers::openai_responses::{OpenAiResponsesModel, ResponsesOptions};
use yarvis_llm::types::{
    AssistantPart, FinishReason, Message, ModelEvent, ModelRequest, ReasoningPart, ToolCall,
    ToolChoice, ToolOutput, ToolResultPart, ToolSpec, Usage,
};

fn config(base_url: String, model_id: &str) -> ClientConfig {
    ClientConfig {
        http: default_http_client(),
        base_url,
        api_key: Some("sk-test".into()),
        headers: vec![("X-Team".into(), "core".into())],
        model_id: model_id.into(),
        effort: None,
    }
}

fn weather_schema() -> Value {
    json!({"type": "object", "properties": {"city": {"type": "string"}}, "required": ["city"]})
}

/// One tool round trip already in the history, as every provider has to
/// replay it.
fn conversation() -> ModelRequest {
    ModelRequest {
        system: Some("Be brief.".into()),
        messages: Arc::new(vec![
            Message::user("Weather in Paris?"),
            Message::Assistant {
                content: vec![
                    AssistantPart::Reasoning(ReasoningPart {
                        text: "Need the tool.".into(),
                        signature: Some("sig1".into()),
                        ..ReasoningPart::default()
                    }),
                    AssistantPart::Text {
                        text: "Checking.".into(),
                    },
                    AssistantPart::ToolCall(call("call_1", json!({"city": "Paris"}))),
                ],
            },
            Message::Tool {
                content: vec![ToolResultPart {
                    tool_call_id: "call_1".into(),
                    tool_name: "weather".into(),
                    output: ToolOutput::Text("Sunny".into()),
                }],
            },
        ]),
        tools: vec![ToolSpec {
            name: "weather".into(),
            description: Some("Looks up the weather".into()),
            input_schema: weather_schema(),
        }],
        tool_choice: ToolChoice::Required,
        max_output_tokens: Some(1024),
        ..ModelRequest::default()
    }
}

fn call(id: &str, input: Value) -> ToolCall {
    ToolCall {
        id: id.into(),
        name: "weather".into(),
        input,
        signature: None,
        item_id: None,
    }
}

/// Every event until the stream ends, and the error it ended with, if any.
async fn drain(
    model: &dyn LanguageModel,
    request: &ModelRequest,
) -> (Vec<ModelEvent>, Option<LlmError>) {
    let cancel = CancellationToken::new();
    let mut stream = model.stream(request, &cancel).await.unwrap();
    let mut events = Vec::new();
    while let Some(item) = stream.next().await {
        match item {
            Ok(event) => events.push(event),
            Err(error) => return (events, Some(error)),
        }
    }
    (events, None)
}

fn data(events: &[(&str, Value)]) -> Vec<(Option<&'static str>, Value)> {
    events
        .iter()
        .map(|(name, value)| (Some(leak(name)), value.clone()))
        .collect()
}

fn leak(name: &str) -> &'static str {
    Box::leak(name.to_string().into_boxed_str())
}

// Anthropic Messages

fn anthropic_stream() -> Reply {
    Reply::sse_in_pieces(&data(&[
        (
            "message_start",
            json!({"type": "message_start", "message": {
                "id": "msg_1", "type": "message", "role": "assistant", "model": "claude-sonnet-4-6",
                "content": [], "stop_reason": null,
                "usage": {"input_tokens": 10, "cache_read_input_tokens": 5, "cache_creation_input_tokens": 0, "output_tokens": 1}
            }}),
        ),
        (
            "content_block_start",
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "thinking", "thinking": "", "signature": ""}}),
        ),
        (
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "Let me check."}}),
        ),
        (
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "signature_delta", "signature": "sig-abc"}}),
        ),
        (
            "content_block_stop",
            json!({"type": "content_block_stop", "index": 0}),
        ),
        ("ping", json!({"type": "ping"})),
        (
            "content_block_start",
            json!({"type": "content_block_start", "index": 1, "content_block": {"type": "text", "text": ""}}),
        ),
        (
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 1, "delta": {"type": "text_delta", "text": "Checking "}}),
        ),
        (
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 1, "delta": {"type": "text_delta", "text": "now."}}),
        ),
        (
            "content_block_stop",
            json!({"type": "content_block_stop", "index": 1}),
        ),
        (
            "content_block_start",
            json!({"type": "content_block_start", "index": 2, "content_block": {"type": "tool_use", "id": "toolu_1", "name": "weather", "input": {}}}),
        ),
        (
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 2, "delta": {"type": "input_json_delta", "partial_json": "{\"city\":"}}),
        ),
        (
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 2, "delta": {"type": "input_json_delta", "partial_json": "\"Paris\"}"}}),
        ),
        (
            "content_block_stop",
            json!({"type": "content_block_stop", "index": 2}),
        ),
        (
            "message_delta",
            json!({"type": "message_delta", "delta": {"stop_reason": "tool_use", "stop_sequence": null}, "usage": {"output_tokens": 42}}),
        ),
        ("message_stop", json!({"type": "message_stop"})),
    ]))
}

#[tokio::test]
async fn anthropic_sends_the_conversation_in_messages_shape() {
    let server = FakeServer::start(vec![anthropic_stream()]).await;
    let model =
        AnthropicModel::new(config(format!("{}/v1", server.base), "claude-sonnet-4-6")).unwrap();
    let (_, error) = drain(&model, &conversation()).await;
    assert!(error.is_none(), "{error:?}");

    let sent = server.request(0);
    assert_eq!(sent.path, "/v1/messages");
    assert_eq!(sent.header("x-api-key"), Some("sk-test"));
    assert_eq!(sent.header("anthropic-version"), Some("2023-06-01"));
    assert_eq!(sent.header("x-team"), Some("core"));
    assert_eq!(
        sent.json(),
        json!({
            "model": "claude-sonnet-4-6",
            "max_tokens": 1024,
            "system": [{"type": "text", "text": "Be brief."}],
            "messages": [
                {"role": "user", "content": [{"type": "text", "text": "Weather in Paris?"}]},
                {"role": "assistant", "content": [
                    {"type": "thinking", "thinking": "Need the tool.", "signature": "sig1"},
                    {"type": "text", "text": "Checking."},
                    {"type": "tool_use", "id": "call_1", "name": "weather", "input": {"city": "Paris"}}
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "call_1", "content": "Sunny"}
                ]}
            ],
            "tools": [{"name": "weather", "description": "Looks up the weather", "input_schema": weather_schema()}],
            "tool_choice": {"type": "any"},
            "stream": true
        })
    );
}

#[tokio::test]
async fn anthropic_marks_the_system_prompt_and_last_message_for_caching_when_asked() {
    let server = FakeServer::start(vec![anthropic_stream()]).await;
    let model =
        AnthropicModel::new(config(format!("{}/v1", server.base), "claude-sonnet-4-6")).unwrap();
    let request = ModelRequest {
        prompt_cache: true,
        ..conversation()
    };
    drain(&model, &request).await;
    let body = server.request(0).json();
    let ephemeral = json!({"type": "ephemeral"});
    assert_eq!(body["system"][0]["cache_control"], ephemeral);
    assert_eq!(
        body["messages"][2]["content"][0]["cache_control"],
        ephemeral
    );
    assert!(
        body["messages"][0]["content"][0]
            .get("cache_control")
            .is_none()
    );
}

#[tokio::test]
async fn anthropic_parses_a_streamed_reply_split_across_reads() {
    let server = FakeServer::start(vec![anthropic_stream()]).await;
    let model =
        AnthropicModel::new(config(format!("{}/v1", server.base), "claude-sonnet-4-6")).unwrap();
    let (events, error) = drain(&model, &conversation()).await;
    assert!(error.is_none(), "{error:?}");
    assert_eq!(
        events,
        vec![
            ModelEvent::ReasoningDelta("Let me check.".into()),
            ModelEvent::ReasoningEnd(ReasoningPart {
                signature: Some("sig-abc".into()),
                ..ReasoningPart::default()
            }),
            ModelEvent::TextDelta("Checking ".into()),
            ModelEvent::TextDelta("now.".into()),
            ModelEvent::ToolCall(ToolCall {
                id: "toolu_1".into(),
                ..call("", json!({"city": "Paris"}))
            }),
            ModelEvent::Finish {
                finish_reason: FinishReason::ToolCalls,
                usage: Usage {
                    input_tokens: 15,
                    output_tokens: 42,
                    cache_read_tokens: 5,
                    ..Usage::default()
                },
            },
        ]
    );
}

#[tokio::test]
async fn anthropic_asks_for_summarized_adaptive_thinking_and_drops_temperature_and_forced_tools() {
    let server = FakeServer::start(vec![anthropic_stream()]).await;
    let model =
        AnthropicModel::new(config(format!("{}/v1", server.base), "claude-opus-4-7")).unwrap();
    let request = ModelRequest {
        show_reasoning: true,
        temperature: Some(0.2),
        ..conversation()
    };
    drain(&model, &request).await;
    let body = server.request(0).json();
    assert_eq!(
        body["thinking"],
        json!({"type": "adaptive", "display": "summarized"})
    );
    assert!(body.get("temperature").is_none());
    // Claude refuses a forced tool while thinking.
    assert_eq!(body["tool_choice"], json!({"type": "auto"}));
}

#[tokio::test]
async fn anthropic_reports_a_rate_limit_with_its_type_and_retry_after() {
    let server =
        FakeServer::start(vec![Reply::with_status(
        429,
        json!({"type": "error", "error": {"type": "rate_limit_error", "message": "slow down"}}),
    )
    .header("retry-after", "3")])
        .await;
    let model =
        AnthropicModel::new(config(format!("{}/v1", server.base), "claude-sonnet-4-6")).unwrap();
    let error = model
        .generate(&conversation(), &CancellationToken::new())
        .await
        .unwrap_err();
    let LlmError::Api(api) = error else {
        panic!("{error:?}")
    };
    assert_eq!(api.status, Some(429));
    assert_eq!(api.message, "slow down");
    assert_eq!(api.error_type.as_deref(), Some("rate_limit_error"));
    assert_eq!(api.retry_after, Some(Duration::from_secs(3)));
    assert_eq!(
        api.url.as_deref(),
        Some(format!("{}/v1/messages", server.base).as_str())
    );
}

#[tokio::test]
async fn anthropic_ends_the_stream_with_an_error_event_from_the_provider() {
    let server = FakeServer::start(vec![Reply::sse(&data(&[
        ("message_start", json!({"type": "message_start", "message": {"usage": {"input_tokens": 1, "output_tokens": 0}}})),
        ("content_block_start", json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}})),
        ("content_block_delta", json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "Hal"}})),
        ("error", json!({"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}})),
    ]))])
    .await;
    let model =
        AnthropicModel::new(config(format!("{}/v1", server.base), "claude-sonnet-4-6")).unwrap();
    let (events, error) = drain(&model, &conversation()).await;
    assert_eq!(events, vec![ModelEvent::TextDelta("Hal".into())]);
    let error = error.unwrap();
    assert!(error.to_string().contains("Overloaded"), "{error}");
}

#[tokio::test]
async fn a_stream_cut_off_before_its_stop_is_an_error() {
    let server = FakeServer::start(vec![Reply::sse(&data(&[
        ("message_start", json!({"type": "message_start", "message": {"usage": {"input_tokens": 1, "output_tokens": 0}}})),
        ("content_block_delta", json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "Hal"}})),
    ]))])
    .await;
    let model =
        AnthropicModel::new(config(format!("{}/v1", server.base), "claude-sonnet-4-6")).unwrap();
    let (_, error) = drain(&model, &conversation()).await;
    assert!(error.is_some());
}

#[tokio::test]
async fn an_unreachable_provider_is_a_transport_error() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let model = AnthropicModel::new(config(
        format!("http://127.0.0.1:{port}/v1"),
        "claude-sonnet-4-6",
    ))
    .unwrap();
    let error = model
        .generate(&conversation(), &CancellationToken::new())
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            LlmError::Transport {
                kind: TransportKind::Unreachable,
                ..
            }
        ),
        "{error:?}"
    );
}

#[tokio::test]
async fn a_provider_redirect_is_not_followed() {
    let server =
        FakeServer::start(vec![Reply::redirect(307, "http://127.0.0.1:9/elsewhere")]).await;
    let model =
        AnthropicModel::new(config(format!("{}/v1", server.base), "claude-sonnet-4-6")).unwrap();
    let error = model
        .generate(&conversation(), &CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(error.status(), Some(307));
    assert_eq!(server.requests().len(), 1);
}

// OpenAI Chat Completions

fn chat_stream() -> Reply {
    let chunk = |delta: Value, finish: Value| {
        json!({"id": "c1", "object": "chat.completion.chunk", "created": 0, "model": "gpt-4o",
            "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]})
    };
    let events = [
        chunk(json!({"role": "assistant", "content": ""}), Value::Null),
        chunk(json!({"reasoning_content": "Hmm."}), Value::Null),
        chunk(json!({"content": "Checking "}), Value::Null),
        chunk(json!({"content": "now."}), Value::Null),
        chunk(
            json!({"tool_calls": [{"index": 0, "id": "call_9", "type": "function", "function": {"name": "weather", "arguments": ""}}]}),
            Value::Null,
        ),
        chunk(
            json!({"tool_calls": [{"index": 0, "function": {"arguments": "{\"city\":"}}]}),
            Value::Null,
        ),
        chunk(
            json!({"tool_calls": [{"index": 0, "function": {"arguments": "\"Paris\"}"}}]}),
            Value::Null,
        ),
        chunk(json!({}), json!("tool_calls")),
        json!({"id": "c1", "object": "chat.completion.chunk", "choices": [], "usage": {
            "prompt_tokens": 12, "completion_tokens": 7, "total_tokens": 19,
            "prompt_tokens_details": {"cached_tokens": 4},
            "completion_tokens_details": {"reasoning_tokens": 2}
        }}),
    ];
    // CRLF line ends, which some gateways send.
    let mut body = String::new();
    for event in events {
        body.push_str(&format!("data: {event}\r\n\r\n"));
    }
    body.push_str("data: [DONE]\r\n\r\n");
    Reply::raw_sse(body).in_pieces(5)
}

#[tokio::test]
async fn openai_chat_sends_the_conversation_in_chat_completions_shape() {
    let server = FakeServer::start(vec![chat_stream()]).await;
    let model = OpenAiChatModel::new(config(format!("{}/v1", server.base), "gpt-4o")).unwrap();
    let (_, error) = drain(&model, &conversation()).await;
    assert!(error.is_none(), "{error:?}");

    let sent = server.request(0);
    assert_eq!(sent.path, "/v1/chat/completions");
    assert_eq!(sent.header("authorization"), Some("Bearer sk-test"));
    assert_eq!(sent.header("x-team"), Some("core"));
    assert_eq!(
        sent.json(),
        json!({
            "model": "gpt-4o",
            "messages": [
                {"role": "system", "content": "Be brief."},
                {"role": "user", "content": "Weather in Paris?"},
                {"role": "assistant", "content": "Checking.", "tool_calls": [
                    {"id": "call_1", "type": "function", "function": {"name": "weather", "arguments": "{\"city\":\"Paris\"}"}}
                ]},
                {"role": "tool", "tool_call_id": "call_1", "content": "Sunny"}
            ],
            "max_tokens": 1024,
            "tools": [{"type": "function", "function": {
                "name": "weather", "description": "Looks up the weather", "parameters": weather_schema()
            }}],
            "tool_choice": "required",
            "stream": true,
            "stream_options": {"include_usage": true}
        })
    );
}

#[tokio::test]
async fn openai_chat_parses_a_streamed_reply_with_crlf_and_split_reads() {
    let server = FakeServer::start(vec![chat_stream()]).await;
    let model = OpenAiChatModel::new(config(format!("{}/v1", server.base), "gpt-4o")).unwrap();
    let (events, error) = drain(&model, &conversation()).await;
    assert!(error.is_none(), "{error:?}");
    assert_eq!(
        events,
        vec![
            ModelEvent::ReasoningDelta("Hmm.".into()),
            ModelEvent::TextDelta("Checking ".into()),
            ModelEvent::TextDelta("now.".into()),
            ModelEvent::ToolCall(call("call_9", json!({"city": "Paris"}))),
            ModelEvent::Finish {
                finish_reason: FinishReason::ToolCalls,
                usage: Usage {
                    input_tokens: 12,
                    output_tokens: 7,
                    reasoning_tokens: 2,
                    cache_read_tokens: 4,
                    ..Usage::default()
                },
            },
        ]
    );
}

#[tokio::test]
async fn openai_chat_sends_max_completion_tokens_and_no_temperature_with_an_effort() {
    let server = FakeServer::start(vec![chat_stream()]).await;
    let mut config = config(format!("{}/v1", server.base), "gpt-oss-120b");
    config.effort = Some(yarvis_llm::effort::ReasoningEffort::Low);
    let model = OpenAiChatModel::new(config).unwrap();
    drain(
        &model,
        &ModelRequest {
            temperature: Some(0.3),
            ..conversation()
        },
    )
    .await;
    let body = server.request(0).json();
    assert_eq!(body["reasoning_effort"], "low");
    assert_eq!(body["max_completion_tokens"], 1024);
    assert!(body.get("max_tokens").is_none());
    assert!(body.get("temperature").is_none());
}

// OpenAI Responses

fn responses_stream() -> Reply {
    Reply::sse_in_pieces(&data(&[
        (
            "response.created",
            json!({"type": "response.created", "response": {"id": "resp_1", "status": "in_progress", "output": []}}),
        ),
        (
            "response.output_item.added",
            json!({"type": "response.output_item.added", "output_index": 0, "item": {"type": "reasoning", "id": "rs_1", "summary": []}}),
        ),
        (
            "response.reasoning_summary_text.delta",
            json!({"type": "response.reasoning_summary_text.delta", "item_id": "rs_1", "output_index": 0, "summary_index": 0, "delta": "Thinking."}),
        ),
        (
            "response.output_item.done",
            json!({"type": "response.output_item.done", "output_index": 0, "item": {
                "type": "reasoning", "id": "rs_1", "summary": [{"type": "summary_text", "text": "Thinking."}], "encrypted_content": "enc"
            }}),
        ),
        (
            "response.output_text.delta",
            json!({"type": "response.output_text.delta", "item_id": "msg_1", "output_index": 1, "content_index": 0, "delta": "Checking."}),
        ),
        (
            "response.output_item.done",
            json!({"type": "response.output_item.done", "output_index": 2, "item": {
                "type": "function_call", "id": "fc_1", "call_id": "call_9", "name": "weather", "arguments": "{\"city\":\"Paris\"}", "status": "completed"
            }}),
        ),
        (
            "response.completed",
            json!({"type": "response.completed", "response": {"id": "resp_1", "status": "completed", "output": [], "usage": {
                "input_tokens": 20, "output_tokens": 9,
                "input_tokens_details": {"cached_tokens": 3},
                "output_tokens_details": {"reasoning_tokens": 4}
            }}}),
        ),
    ]))
}

#[tokio::test]
async fn openai_responses_sends_the_conversation_as_input_items() {
    let server = FakeServer::start(vec![responses_stream()]).await;
    let model = OpenAiResponsesModel::new(
        config(format!("{}/v1", server.base), "gpt-5"),
        ResponsesOptions {
            store: Some(false),
            include_encrypted_reasoning: false,
        },
    )
    .unwrap();
    let (_, error) = drain(&model, &conversation()).await;
    assert!(error.is_none(), "{error:?}");

    let sent = server.request(0);
    assert_eq!(sent.path, "/v1/responses");
    assert_eq!(sent.header("authorization"), Some("Bearer sk-test"));
    assert_eq!(
        sent.json(),
        json!({
            "model": "gpt-5",
            "input": [
                {"role": "system", "content": "Be brief."},
                {"role": "user", "content": [{"type": "input_text", "text": "Weather in Paris?"}]},
                {"role": "assistant", "content": [{"type": "output_text", "text": "Checking."}]},
                {"type": "function_call", "call_id": "call_1", "name": "weather", "arguments": "{\"city\":\"Paris\"}"},
                {"type": "function_call_output", "call_id": "call_1", "output": "Sunny"}
            ],
            "max_output_tokens": 1024,
            "tools": [{"type": "function", "name": "weather", "description": "Looks up the weather",
                       "parameters": weather_schema(), "strict": false}],
            "tool_choice": "required",
            "store": false,
            "stream": true
        })
    );
}

#[tokio::test]
async fn openai_responses_parses_reasoning_text_and_function_calls_from_the_stream() {
    let server = FakeServer::start(vec![responses_stream()]).await;
    let model = OpenAiResponsesModel::new(
        config(format!("{}/v1", server.base), "gpt-5"),
        ResponsesOptions::default(),
    )
    .unwrap();
    let (events, error) = drain(&model, &conversation()).await;
    assert!(error.is_none(), "{error:?}");
    assert_eq!(
        events,
        vec![
            ModelEvent::ReasoningDelta("Thinking.".into()),
            ModelEvent::ReasoningEnd(ReasoningPart {
                item_id: Some("rs_1".into()),
                encrypted_content: Some("enc".into()),
                ..ReasoningPart::default()
            }),
            ModelEvent::TextDelta("Checking.".into()),
            ModelEvent::ToolCall(ToolCall {
                item_id: Some("fc_1".into()),
                ..call("call_9", json!({"city": "Paris"}))
            }),
            ModelEvent::Finish {
                finish_reason: FinishReason::ToolCalls,
                usage: Usage {
                    input_tokens: 20,
                    output_tokens: 9,
                    reasoning_tokens: 4,
                    cache_read_tokens: 3,
                    ..Usage::default()
                },
            },
        ]
    );
}

#[tokio::test]
async fn openai_responses_reports_a_failed_response_as_an_error() {
    let server = FakeServer::start(vec![Reply::sse(&data(&[
        (
            "response.created",
            json!({"type": "response.created", "response": {"id": "resp_1"}}),
        ),
        (
            "response.failed",
            json!({"type": "response.failed", "response": {"id": "resp_1", "status": "failed",
            "error": {"code": "server_error", "message": "The model crashed."}}}),
        ),
    ]))])
    .await;
    let model = OpenAiResponsesModel::new(
        config(format!("{}/v1", server.base), "gpt-5"),
        ResponsesOptions::default(),
    )
    .unwrap();
    let (_, error) = drain(&model, &conversation()).await;
    let error = error.unwrap();
    assert!(error.to_string().contains("The model crashed."), "{error}");
}

/// A conversation that asks for a JSON answer instead of offering tools, as
/// the decision and structured-output callers do.
fn structured_request() -> ModelRequest {
    ModelRequest {
        system: Some("Answer in JSON.".into()),
        messages: Arc::new(vec![Message::user("Weather in Paris?")]),
        response_format: Some(yarvis_llm::types::JsonSchemaFormat {
            name: "answer".into(),
            schema: weather_schema(),
        }),
        ..ModelRequest::default()
    }
}

fn responses_model(server: &FakeServer) -> OpenAiResponsesModel {
    OpenAiResponsesModel::new(
        config(format!("{}/v1", server.base), "gpt-5"),
        ResponsesOptions::default(),
    )
    .unwrap()
}

#[tokio::test]
async fn openai_responses_generate_parses_reasoning_text_and_a_function_call() {
    let server = FakeServer::start(vec![Reply::json(json!({
        "id": "resp_1", "object": "response", "created_at": 1_700_000_000, "status": "completed",
        "error": null, "incomplete_details": null, "model": "gpt-5",
        "output": [
            {"type": "reasoning", "id": "rs_1", "encrypted_content": "enc",
             "summary": [{"type": "summary_text", "text": "Need the tool."}]},
            {"type": "message", "id": "msg_1", "status": "completed", "role": "assistant",
             "content": [{"type": "output_text", "text": "Checking.", "annotations": []}]},
            {"type": "function_call", "id": "fc_1", "call_id": "call_9", "name": "weather",
             "arguments": "{\"city\":\"Paris\"}", "status": "completed"}
        ],
        "usage": {"input_tokens": 20, "output_tokens": 9, "total_tokens": 29,
                  "input_tokens_details": {"cached_tokens": 3},
                  "output_tokens_details": {"reasoning_tokens": 4}}
    }))])
    .await;
    let response = responses_model(&server)
        .generate(&conversation(), &CancellationToken::new())
        .await
        .unwrap();

    assert!(server.request(0).json().get("stream").is_none());
    assert_eq!(
        response.content,
        vec![
            AssistantPart::Reasoning(ReasoningPart {
                text: "Need the tool.".into(),
                item_id: Some("rs_1".into()),
                encrypted_content: Some("enc".into()),
                ..ReasoningPart::default()
            }),
            AssistantPart::Text {
                text: "Checking.".into()
            },
            AssistantPart::ToolCall(ToolCall {
                item_id: Some("fc_1".into()),
                ..call("call_9", json!({"city": "Paris"}))
            }),
        ]
    );
    assert_eq!(response.finish_reason, FinishReason::ToolCalls);
    assert_eq!(
        response.usage,
        Usage {
            input_tokens: 20,
            output_tokens: 9,
            reasoning_tokens: 4,
            cache_read_tokens: 3,
            ..Usage::default()
        }
    );
}

/// LiteLLM's translation of a chat-completions model (a Bedrock Claude, say)
/// into the Responses shape: every unset field present as null, the
/// request's settings echoed back, a reasoning item holding its text in
/// `content` rather than `summary`, and usage carrying fields OpenAI doesn't
/// send. A tool loop with no text before the call, as the specialists run.
#[tokio::test]
async fn openai_responses_generate_parses_a_litellm_translated_tool_call() {
    let server = FakeServer::start(vec![Reply::json(json!({
        "id": "chatcmpl-1", "created_at": 1_700_000_000, "error": null, "incomplete_details": null,
        "instructions": null, "metadata": {}, "model": "bedrock/claude", "object": "response",
        "output": [
            {"type": "reasoning", "id": "rs_1", "status": "completed", "role": "assistant",
             "content": [{"type": "output_text", "text": "Need the tool.", "annotations": []}],
             "encrypted_content": "enc", "phase": null},
            {"type": "function_call", "id": "fc_call_9", "call_id": "call_9", "name": "weather",
             "arguments": "{\"city\":\"Paris\"}", "status": "completed"}
        ],
        "parallel_tool_calls": false, "temperature": null, "tool_choice": "required",
        "tools": [{"type": "function", "name": "weather", "description": "Looks up the weather",
                   "parameters": weather_schema(), "strict": false}],
        "top_p": null, "max_output_tokens": 1024, "previous_response_id": null,
        "reasoning": {"effort": null, "summary": null}, "status": "completed", "text": {},
        "truncation": null, "user": null, "store": false,
        "usage": {"input_tokens": 20, "output_tokens": 9, "total_tokens": 29, "cost": 0.0012,
                  "input_tokens_details": {"audio_tokens": null, "cached_tokens": 0,
                                           "cached_tokens_details": null, "image_tokens": null,
                                           "text_tokens": null, "video_tokens": null},
                  "output_tokens_details": {"audio_tokens": null, "reasoning_tokens": null,
                                            "text_tokens": null}}
    }))])
    .await;
    let response = responses_model(&server)
        .generate(&conversation(), &CancellationToken::new())
        .await
        .unwrap();

    assert_eq!(
        response.content,
        vec![
            AssistantPart::Reasoning(ReasoningPart {
                item_id: Some("rs_1".into()),
                encrypted_content: Some("enc".into()),
                ..ReasoningPart::default()
            }),
            AssistantPart::ToolCall(ToolCall {
                item_id: Some("fc_call_9".into()),
                ..call("call_9", json!({"city": "Paris"}))
            }),
        ]
    );
    assert_eq!(response.finish_reason, FinishReason::ToolCalls);
    assert_eq!(
        response.usage,
        Usage {
            input_tokens: 20,
            output_tokens: 9,
            ..Usage::default()
        }
    );
}

#[tokio::test]
async fn openai_responses_generate_asks_for_a_json_schema_and_returns_the_json_text() {
    let answer = r#"{"city":"Paris"}"#;
    let server = FakeServer::start(vec![Reply::json(json!({
        "id": "resp_1", "object": "response", "status": "completed", "error": null,
        "incomplete_details": null,
        "output": [{"type": "message", "id": "msg_1", "status": "completed", "role": "assistant",
                    "content": [{"type": "output_text", "text": answer, "annotations": []}]}],
        "text": {"format": {"type": "json_schema", "name": "answer", "schema": weather_schema(),
                            "strict": false}},
        "usage": {"input_tokens": 8, "output_tokens": 5, "total_tokens": 13}
    }))])
    .await;
    let response = responses_model(&server)
        .generate(&structured_request(), &CancellationToken::new())
        .await
        .unwrap();

    let body = server.request(0).json();
    assert_eq!(
        body["text"],
        json!({"format": {"type": "json_schema", "name": "answer", "schema": weather_schema(),
                          "strict": false}})
    );
    assert!(body.get("tools").is_none());
    assert!(body.get("tool_choice").is_none());
    assert_eq!(
        response.content,
        vec![AssistantPart::Text {
            text: answer.into()
        }]
    );
    assert_eq!(response.finish_reason, FinishReason::Stop);
}

/// Every event OpenAI sends around a structured answer, the JSON split
/// across deltas mid-token.
#[tokio::test]
async fn openai_responses_streams_a_json_answer_through_the_full_event_sequence() {
    let message = |status: &str, text: &str| {
        json!({"type": "message", "id": "msg_1", "status": status, "role": "assistant",
        "content": if text.is_empty() { json!([]) } else {
            json!([{"type": "output_text", "text": text, "annotations": []}])
        }})
    };
    let delta = |piece: &str| {
        json!({"type": "response.output_text.delta", "item_id": "msg_1", "output_index": 0,
               "content_index": 0, "delta": piece, "logprobs": []})
    };
    let answer = r#"{"city":"Paris"}"#;
    let server = FakeServer::start(vec![Reply::sse_in_pieces(&data(&[
        (
            "response.created",
            json!({"type": "response.created", "sequence_number": 0,
            "response": {"id": "resp_1", "status": "in_progress", "output": [], "usage": null}}),
        ),
        (
            "response.in_progress",
            json!({"type": "response.in_progress", "sequence_number": 1,
            "response": {"id": "resp_1", "status": "in_progress", "output": []}}),
        ),
        (
            "response.output_item.added",
            json!({"type": "response.output_item.added",
            "sequence_number": 2, "output_index": 0, "item": message("in_progress", "")}),
        ),
        (
            "response.content_part.added",
            json!({"type": "response.content_part.added",
            "sequence_number": 3, "item_id": "msg_1", "output_index": 0, "content_index": 0,
            "part": {"type": "output_text", "text": "", "annotations": []}}),
        ),
        ("response.output_text.delta", delta(r#"{"ci"#)),
        ("response.output_text.delta", delta(r#"ty":"Par"#)),
        ("response.output_text.delta", delta(r#"is"}"#)),
        (
            "response.output_text.done",
            json!({"type": "response.output_text.done",
            "sequence_number": 7, "item_id": "msg_1", "output_index": 0, "content_index": 0,
            "text": answer, "logprobs": []}),
        ),
        (
            "response.content_part.done",
            json!({"type": "response.content_part.done",
            "sequence_number": 8, "item_id": "msg_1", "output_index": 0, "content_index": 0,
            "part": {"type": "output_text", "text": answer, "annotations": []}}),
        ),
        (
            "response.output_item.done",
            json!({"type": "response.output_item.done",
            "sequence_number": 9, "output_index": 0, "item": message("completed", answer)}),
        ),
        (
            "response.completed",
            json!({"type": "response.completed", "sequence_number": 10,
            "response": {"id": "resp_1", "status": "completed", "error": null,
                         "incomplete_details": null, "output": [message("completed", answer)],
                         "usage": {"input_tokens": 8, "output_tokens": 5, "total_tokens": 13}}}),
        ),
    ]))])
    .await;
    let (events, error) = drain(&responses_model(&server), &structured_request()).await;
    assert!(error.is_none(), "{error:?}");

    let body = server.request(0).json();
    assert_eq!(body["stream"], true);
    assert_eq!(body["text"]["format"]["type"], "json_schema");
    // Only the deltas carry text: the done events repeat it whole.
    assert_eq!(
        events,
        vec![
            ModelEvent::TextDelta(r#"{"ci"#.into()),
            ModelEvent::TextDelta(r#"ty":"Par"#.into()),
            ModelEvent::TextDelta(r#"is"}"#.into()),
            ModelEvent::Finish {
                finish_reason: FinishReason::Stop,
                usage: Usage {
                    input_tokens: 8,
                    output_tokens: 5,
                    ..Usage::default()
                },
            },
        ]
    );
}

/// A function call streamed the way OpenAI does: added empty, its arguments
/// in deltas, then done whole. Only the finished item becomes a call.
#[tokio::test]
async fn openai_responses_streams_a_function_call_whose_arguments_arrive_in_deltas() {
    let item = |status: &str, arguments: &str| {
        json!({"type": "function_call", "id": "fc_1", "call_id": "call_9", "name": "weather",
               "arguments": arguments, "status": status})
    };
    let arguments = r#"{"city":"Paris"}"#;
    let server = FakeServer::start(vec![Reply::sse_in_pieces(&data(&[
        (
            "response.created",
            json!({"type": "response.created", "sequence_number": 0,
            "response": {"id": "resp_1", "status": "in_progress", "output": []}}),
        ),
        (
            "response.output_item.added",
            json!({"type": "response.output_item.added",
            "sequence_number": 1, "output_index": 0, "item": item("in_progress", "")}),
        ),
        (
            "response.function_call_arguments.delta",
            json!({
            "type": "response.function_call_arguments.delta", "sequence_number": 2,
            "item_id": "fc_1", "output_index": 0, "delta": r#"{"city":"#}),
        ),
        (
            "response.function_call_arguments.delta",
            json!({
            "type": "response.function_call_arguments.delta", "sequence_number": 3,
            "item_id": "fc_1", "output_index": 0, "delta": r#""Paris"}"#}),
        ),
        (
            "response.function_call_arguments.done",
            json!({
            "type": "response.function_call_arguments.done", "sequence_number": 4,
            "item_id": "fc_1", "output_index": 0, "arguments": arguments}),
        ),
        (
            "response.output_item.done",
            json!({"type": "response.output_item.done",
            "sequence_number": 5, "output_index": 0, "item": item("completed", arguments)}),
        ),
        (
            "response.completed",
            json!({"type": "response.completed", "sequence_number": 6,
            "response": {"id": "resp_1", "status": "completed",
                         "output": [item("completed", arguments)],
                         "usage": {"input_tokens": 20, "output_tokens": 9, "total_tokens": 29}}}),
        ),
    ]))])
    .await;
    let (events, error) = drain(&responses_model(&server), &conversation()).await;
    assert!(error.is_none(), "{error:?}");
    assert_eq!(
        events,
        vec![
            ModelEvent::ToolCall(ToolCall {
                item_id: Some("fc_1".into()),
                ..call("call_9", json!({"city": "Paris"}))
            }),
            ModelEvent::Finish {
                finish_reason: FinishReason::ToolCalls,
                usage: Usage {
                    input_tokens: 20,
                    output_tokens: 9,
                    ..Usage::default()
                },
            },
        ]
    );
}

// Gemini

fn gemini_stream() -> Reply {
    let candidate = |parts: Value, finish: Option<&str>| {
        let mut candidate = json!({"content": {"role": "model", "parts": parts}});
        if let Some(finish) = finish {
            candidate["finishReason"] = json!(finish);
        }
        candidate
    };
    Reply::sse_in_pieces(&[
        (
            None,
            json!({"candidates": [candidate(json!([{"text": "Pondering.", "thought": true}]), None)]}),
        ),
        (
            None,
            json!({"candidates": [candidate(json!([{"text": "", "thought": true, "thoughtSignature": "gsig"}]), None)]}),
        ),
        (
            None,
            json!({"candidates": [candidate(json!([{"text": "Checking."}]), None)]}),
        ),
        (
            None,
            json!({
                "candidates": [candidate(json!([{"functionCall": {"name": "weather", "args": {"city": "Paris"}}, "thoughtSignature": "fsig"}]), Some("STOP"))],
                "usageMetadata": {"promptTokenCount": 11, "candidatesTokenCount": 6, "thoughtsTokenCount": 3, "cachedContentTokenCount": 2, "totalTokenCount": 20}
            }),
        ),
    ])
}

// Gemini doesn't always id its calls; an id this client made up for one
// would mean nothing to it.
#[tokio::test]
async fn gemini_echoes_only_a_call_id_it_gave() {
    let server = FakeServer::start(vec![gemini_stream()]).await;
    let model = GeminiModel::new(config(
        format!("{}/v1beta", server.base),
        "gemini-3.5-flash",
    ))
    .unwrap();
    let mut request = conversation();
    let messages = Arc::make_mut(&mut request.messages);
    for message in messages.iter_mut() {
        if let Message::Tool { content } = message {
            content[0].tool_call_id = "gemini-call-7".into();
        }
    }
    drain(&model, &request).await;
    let body = server.request(0).json();
    let response = &body["contents"][2]["parts"][0]["functionResponse"];
    assert_eq!(response["name"], "weather");
    assert!(response.get("id").is_none(), "{response}");
}

#[tokio::test]
async fn gemini_sends_the_conversation_as_contents() {
    let server = FakeServer::start(vec![gemini_stream()]).await;
    let model = GeminiModel::new(config(
        format!("{}/v1beta", server.base),
        "gemini-3.5-flash",
    ))
    .unwrap();
    let (_, error) = drain(&model, &conversation()).await;
    assert!(error.is_none(), "{error:?}");

    let sent = server.request(0);
    assert_eq!(
        sent.path,
        "/v1beta/models/gemini-3.5-flash:streamGenerateContent?alt=sse"
    );
    assert_eq!(sent.header("x-goog-api-key"), Some("sk-test"));
    assert_eq!(
        sent.json(),
        json!({
            "systemInstruction": {"parts": [{"text": "Be brief."}]},
            "contents": [
                {"role": "user", "parts": [{"text": "Weather in Paris?"}]},
                {"role": "model", "parts": [
                    {"text": "Need the tool.", "thought": true, "thoughtSignature": "sig1"},
                    {"text": "Checking."},
                    {"functionCall": {"name": "weather", "args": {"city": "Paris"}}}
                ]},
                {"role": "user", "parts": [
                    {"functionResponse": {"id": "call_1", "name": "weather", "response": {"name": "weather", "content": "Sunny"}}}
                ]}
            ],
            "generationConfig": {"maxOutputTokens": 1024},
            "tools": [{"functionDeclarations": [{
                "name": "weather", "description": "Looks up the weather", "parametersJsonSchema": weather_schema()
            }]}],
            "toolConfig": {"functionCallingConfig": {"mode": "ANY"}}
        })
    );
}

#[tokio::test]
async fn gemini_parses_thoughts_text_and_signed_function_calls_from_the_stream() {
    let server = FakeServer::start(vec![gemini_stream()]).await;
    let model = GeminiModel::new(config(
        format!("{}/v1beta", server.base),
        "gemini-3.5-flash",
    ))
    .unwrap();
    let (mut events, error) = drain(&model, &conversation()).await;
    assert!(error.is_none(), "{error:?}");
    // Gemini gives calls no id, so the client makes one up.
    let ModelEvent::ToolCall(made_up) = &mut events[3] else {
        panic!("{events:?}")
    };
    assert!(made_up.id.starts_with("gemini-call-"), "{}", made_up.id);
    made_up.id = "id".into();
    assert_eq!(
        events,
        vec![
            ModelEvent::ReasoningDelta("Pondering.".into()),
            ModelEvent::ReasoningEnd(ReasoningPart {
                signature: Some("gsig".into()),
                ..ReasoningPart::default()
            }),
            ModelEvent::TextDelta("Checking.".into()),
            ModelEvent::ToolCall(ToolCall {
                signature: Some("fsig".into()),
                ..call("id", json!({"city": "Paris"}))
            }),
            ModelEvent::Finish {
                finish_reason: FinishReason::ToolCalls,
                usage: Usage {
                    input_tokens: 11,
                    output_tokens: 9,
                    reasoning_tokens: 3,
                    cache_read_tokens: 2,
                    ..Usage::default()
                },
            },
        ]
    );
}

#[tokio::test]
async fn gemini_asks_for_thoughts_and_a_json_answer_when_asked() {
    let server = FakeServer::start(vec![gemini_stream()]).await;
    let model = GeminiModel::new(config(
        format!("{}/v1beta", server.base),
        "gemini-3.5-flash",
    ))
    .unwrap();
    let request = ModelRequest {
        show_reasoning: true,
        response_format: Some(yarvis_llm::types::JsonSchemaFormat {
            name: "answer".into(),
            schema: weather_schema(),
        }),
        ..conversation()
    };
    drain(&model, &request).await;
    let config = &server.request(0).json()["generationConfig"];
    assert_eq!(config["thinkingConfig"], json!({"includeThoughts": true}));
    assert_eq!(config["responseMimeType"], "application/json");
    assert_eq!(config["responseJsonSchema"], weather_schema());
}

// Bedrock Converse

/// One AWS event-stream message with string headers. The CRCs are left zero:
/// the client doesn't check them, since TLS already guards the bytes.
fn frame(headers: &[(&str, &str)], payload: &Value) -> Vec<u8> {
    raw_frame(headers, &serde_json::to_vec(payload).unwrap())
}

fn raw_frame(headers: &[(&str, &str)], payload: &[u8]) -> Vec<u8> {
    let mut encoded = Vec::new();
    for (name, value) in headers {
        encoded.push(name.len() as u8);
        encoded.extend_from_slice(name.as_bytes());
        encoded.push(7);
        encoded.extend_from_slice(&(value.len() as u16).to_be_bytes());
        encoded.extend_from_slice(value.as_bytes());
    }
    let total = 12 + encoded.len() + payload.len() + 4;
    let mut frame = Vec::with_capacity(total);
    frame.extend_from_slice(&(total as u32).to_be_bytes());
    frame.extend_from_slice(&(encoded.len() as u32).to_be_bytes());
    frame.extend_from_slice(&[0; 4]);
    frame.extend_from_slice(&encoded);
    frame.extend_from_slice(payload);
    frame.extend_from_slice(&[0; 4]);
    frame
}

fn event_frame(event_type: &str, payload: &Value) -> Vec<u8> {
    frame(
        &[
            (":event-type", event_type),
            (":content-type", "application/json"),
            (":message-type", "event"),
        ],
        payload,
    )
}

fn bedrock_stream() -> Reply {
    let frames: Vec<(&str, Value)> = vec![
        ("messageStart", json!({"role": "assistant"})),
        (
            "contentBlockDelta",
            json!({"contentBlockIndex": 0, "delta": {"reasoningContent": {"text": "Mulling."}}}),
        ),
        (
            "contentBlockDelta",
            json!({"contentBlockIndex": 0, "delta": {"reasoningContent": {"signature": "bsig"}}}),
        ),
        ("contentBlockStop", json!({"contentBlockIndex": 0})),
        (
            "contentBlockDelta",
            json!({"contentBlockIndex": 1, "delta": {"text": "Checking."}}),
        ),
        ("contentBlockStop", json!({"contentBlockIndex": 1})),
        (
            "contentBlockStart",
            json!({"contentBlockIndex": 2, "start": {"toolUse": {"toolUseId": "tooluse_1", "name": "weather"}}}),
        ),
        (
            "contentBlockDelta",
            json!({"contentBlockIndex": 2, "delta": {"toolUse": {"input": "{\"city\":"}}}),
        ),
        (
            "contentBlockDelta",
            json!({"contentBlockIndex": 2, "delta": {"toolUse": {"input": "\"Paris\"}"}}}),
        ),
        ("contentBlockStop", json!({"contentBlockIndex": 2})),
        ("messageStop", json!({"stopReason": "tool_use"})),
        (
            "metadata",
            json!({"usage": {"inputTokens": 30, "outputTokens": 12, "totalTokens": 42, "cacheReadInputTokens": 8}, "metrics": {"latencyMs": 100}}),
        ),
    ];
    let body: Vec<u8> = frames.iter().flat_map(|(t, p)| event_frame(t, p)).collect();
    Reply::bytes("application/vnd.amazon.eventstream", body).in_pieces(13)
}

fn bedrock(server: &FakeServer, auth: BedrockAuth) -> BedrockModel {
    BedrockModel::new(BedrockConfig {
        http: default_http_client(),
        region: "us-west-2".into(),
        endpoint: Some(server.base.clone()),
        auth: Some(auth),
        model_id: "us.anthropic.claude-sonnet-4-6-v1:0".into(),
        effort: None,
    })
    .unwrap()
}

#[tokio::test]
async fn bedrock_sends_the_conversation_in_converse_shape_with_a_sigv4_signature() {
    let server = FakeServer::start(vec![bedrock_stream()]).await;
    let model = bedrock(
        &server,
        BedrockAuth::SigV4(AwsCredentials {
            access_key_id: "AKIDEXAMPLE".into(),
            secret_access_key: "secret".into(),
            session_token: Some("token".into()),
        }),
    );
    let (_, error) = drain(&model, &conversation()).await;
    assert!(error.is_none(), "{error:?}");

    let sent = server.request(0);
    assert_eq!(
        sent.path,
        "/model/us.anthropic.claude-sonnet-4-6-v1%3A0/converse-stream"
    );
    let authorization = sent.header("authorization").unwrap();
    assert!(
        authorization.starts_with("AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/"),
        "{authorization}"
    );
    assert!(
        authorization.contains("/us-west-2/bedrock/aws4_request"),
        "{authorization}"
    );
    assert!(authorization.contains("SignedHeaders="), "{authorization}");
    assert_eq!(sent.header("x-amz-security-token"), Some("token"));
    assert!(sent.header("x-amz-date").is_some());
    assert_eq!(
        sent.json(),
        json!({
            "messages": [
                {"role": "user", "content": [{"text": "Weather in Paris?"}]},
                {"role": "assistant", "content": [
                    {"reasoningContent": {"reasoningText": {"text": "Need the tool.", "signature": "sig1"}}},
                    {"text": "Checking."},
                    {"toolUse": {"toolUseId": "call_1", "name": "weather", "input": {"city": "Paris"}}}
                ]},
                {"role": "user", "content": [
                    {"toolResult": {"toolUseId": "call_1", "content": [{"text": "Sunny"}]}}
                ]}
            ],
            "system": [{"text": "Be brief."}],
            "inferenceConfig": {"maxTokens": 1024},
            "toolConfig": {
                "tools": [{"toolSpec": {"name": "weather", "description": "Looks up the weather", "inputSchema": {"json": weather_schema()}}}],
                "toolChoice": {"any": {}}
            }
        })
    );
}

#[tokio::test]
async fn bedrock_authenticates_with_an_api_key_as_a_bearer_token() {
    let server = FakeServer::start(vec![bedrock_stream()]).await;
    let model = bedrock(&server, BedrockAuth::ApiKey("bedrock-key".into()));
    drain(&model, &conversation()).await;
    assert_eq!(
        server.request(0).header("authorization"),
        Some("Bearer bedrock-key")
    );
}

#[tokio::test]
async fn bedrock_parses_an_event_stream_split_across_reads() {
    let server = FakeServer::start(vec![bedrock_stream()]).await;
    let model = bedrock(&server, BedrockAuth::ApiKey("k".into()));
    let (events, error) = drain(&model, &conversation()).await;
    assert!(error.is_none(), "{error:?}");
    assert_eq!(
        events,
        vec![
            ModelEvent::ReasoningDelta("Mulling.".into()),
            ModelEvent::ReasoningEnd(ReasoningPart {
                signature: Some("bsig".into()),
                ..ReasoningPart::default()
            }),
            ModelEvent::TextDelta("Checking.".into()),
            ModelEvent::ToolCall(call("tooluse_1", json!({"city": "Paris"}))),
            ModelEvent::Finish {
                finish_reason: FinishReason::ToolCalls,
                usage: Usage {
                    input_tokens: 38,
                    output_tokens: 12,
                    cache_read_tokens: 8,
                    ..Usage::default()
                },
            },
        ]
    );
}

#[tokio::test]
async fn bedrock_reports_a_stream_exception_with_its_type() {
    let frame = frame(
        &[
            (":exception-type", "throttlingException"),
            (":content-type", "application/json"),
            (":message-type", "exception"),
        ],
        &json!({"message": "Too many requests"}),
    );
    let server = FakeServer::start(vec![Reply::bytes(
        "application/vnd.amazon.eventstream",
        frame,
    )])
    .await;
    let model = bedrock(&server, BedrockAuth::ApiKey("k".into()));
    let (_, error) = drain(&model, &conversation()).await;
    let Some(LlmError::Api(api)) = error else {
        panic!("{error:?}")
    };
    assert_eq!(api.status, Some(429));
    assert_eq!(api.message, "Too many requests");
    assert_eq!(api.error_type.as_deref(), Some("throttlingException"));
}

#[tokio::test]
async fn bedrock_reports_an_error_message_from_its_headers() {
    let frame = raw_frame(
        &[
            (":error-code", "ThrottlingException"),
            (":error-message", "Rate exceeded"),
            (":message-type", "error"),
        ],
        b"",
    );
    let server = FakeServer::start(vec![Reply::bytes(
        "application/vnd.amazon.eventstream",
        frame,
    )])
    .await;
    let model = bedrock(&server, BedrockAuth::ApiKey("k".into()));
    let (_, error) = drain(&model, &conversation()).await;
    let Some(LlmError::Api(api)) = error else {
        panic!("{error:?}")
    };
    assert_eq!(api.status, Some(429));
    assert_eq!(api.message, "Rate exceeded");
    assert_eq!(api.error_type.as_deref(), Some("ThrottlingException"));
}

#[tokio::test]
async fn bedrock_with_no_credentials_fails_at_call_time() {
    let model = BedrockModel::new(BedrockConfig {
        http: default_http_client(),
        region: "us-east-1".into(),
        endpoint: None,
        auth: None,
        model_id: "amazon.nova-pro-v1:0".into(),
        effort: None,
    })
    .unwrap();
    let error = model
        .generate(&conversation(), &CancellationToken::new())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("credentials"), "{error}");
}

// Error statuses, across providers

const PROVIDERS: [&str; 4] = ["openai chat", "openai responses", "gemini", "bedrock"];

/// A model of `provider`'s wire protocol, pointed at `server`.
fn model_for(provider: &str, server: &FakeServer) -> Box<dyn LanguageModel> {
    let client = |path: &str, model_id: &str| config(format!("{}{path}", server.base), model_id);
    match provider {
        "openai chat" => Box::new(OpenAiChatModel::new(client("/v1", "gpt-4o")).unwrap()),
        "openai responses" => Box::new(
            OpenAiResponsesModel::new(client("/v1", "gpt-5"), ResponsesOptions::default()).unwrap(),
        ),
        "gemini" => Box::new(GeminiModel::new(client("/v1beta", "gemini-3.5-flash")).unwrap()),
        "bedrock" => Box::new(bedrock(server, BedrockAuth::ApiKey("k".into()))),
        other => panic!("no provider {other}"),
    }
}

/// What each provider's error body looks like for `message`.
fn error_body(provider: &str, status: u16, message: &str) -> Value {
    match provider {
        "gemini" => json!({"error": {"code": status, "message": message, "status": "UNAVAILABLE"}}),
        "bedrock" => json!({"message": message}),
        _ => json!({"error": {"message": message, "type": "server_error"}}),
    }
}

#[tokio::test]
async fn every_provider_reports_an_error_status_with_its_message_and_retry_after() {
    // Status, the header asking for a wait, and the wait it should read as.
    let cases = [
        (401, None, None),
        (
            429,
            Some(("retry-after", "7")),
            Some(Duration::from_secs(7)),
        ),
        (
            503,
            Some(("retry-after-ms", "1500")),
            Some(Duration::from_millis(1500)),
        ),
    ];
    for (status, header, retry_after) in cases {
        for provider in PROVIDERS {
            let mut reply = Reply::with_status(status, error_body(provider, status, "nope"));
            if let Some((name, value)) = header {
                reply = reply.header(name, value);
            }
            let server = FakeServer::start(vec![reply]).await;
            let model = model_for(provider, &server);
            let error = model
                .generate(&conversation(), &CancellationToken::new())
                .await
                .unwrap_err();
            let LlmError::Api(api) = error else {
                panic!("{provider} {status}: {error:?}")
            };
            assert_eq!(api.status, Some(status), "{provider}");
            assert_eq!(api.message, "nope", "{provider} {status}");
            assert_eq!(api.retry_after, retry_after, "{provider} {status}");
            assert_eq!(server.requests().len(), 1, "{provider} {status}");
        }
    }
}

#[tokio::test]
async fn openai_responses_keeps_a_reasoning_item_that_streamed_no_summary() {
    let server = FakeServer::start(vec![Reply::sse(&data(&[
        (
            "response.output_item.added",
            json!({"type": "response.output_item.added", "output_index": 0, "item": {"type": "reasoning", "id": "rs_1", "summary": []}}),
        ),
        (
            "response.output_item.done",
            json!({"type": "response.output_item.done", "output_index": 0, "item": {
                "type": "reasoning", "id": "rs_1", "summary": [], "encrypted_content": "enc"
            }}),
        ),
        (
            "response.output_text.delta",
            json!({"type": "response.output_text.delta", "item_id": "msg_1", "output_index": 1, "content_index": 0, "delta": "Hi."}),
        ),
        (
            "response.completed",
            json!({"type": "response.completed", "response": {"id": "resp_1", "status": "completed", "output": [],
                "usage": {"input_tokens": 5, "output_tokens": 2}}}),
        ),
    ]))])
    .await;
    let model = OpenAiResponsesModel::new(
        config(format!("{}/v1", server.base), "gpt-5"),
        ResponsesOptions::default(),
    )
    .unwrap();
    let (events, error) = drain(&model, &conversation()).await;
    assert!(error.is_none(), "{error:?}");
    assert_eq!(
        events[..2],
        [
            ModelEvent::ReasoningEnd(ReasoningPart {
                item_id: Some("rs_1".into()),
                encrypted_content: Some("enc".into()),
                ..ReasoningPart::default()
            }),
            ModelEvent::TextDelta("Hi.".into()),
        ]
    );
}
