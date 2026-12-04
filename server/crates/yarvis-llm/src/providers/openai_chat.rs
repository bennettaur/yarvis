//! OpenAI's `/chat/completions`, for Cerebras, Ollama's `/v1`, and gateways
//! without the Responses API.

use std::borrow::Cow;

use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use reqwest::header::HeaderMap;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::{ClientConfig, system_texts};
use crate::error::{ApiError, LlmError};
use crate::http::{
    Sse, SseEvent, SseHandler, decode_stream, ended_early, error_fields, parse_data,
    parse_tool_input, post, read_json,
};
use crate::model::{LanguageModel, ModelStream};
use crate::types::{
    AssistantPart, FinishReason, Message, ModelEvent, ModelRequest, ModelResponse, ReasoningPart,
    ToolCall, ToolChoice, Usage, text_of,
};

pub const CEREBRAS_BASE_URL: &str = "https://api.cerebras.ai/v1";

pub struct OpenAiChatModel {
    config: ClientConfig,
    url: String,
    headers: HeaderMap,
}

impl OpenAiChatModel {
    pub fn new(config: ClientConfig) -> Result<Self, LlmError> {
        let bearer = config.api_key.as_ref().map(|key| format!("Bearer {key}"));
        let headers = config.header_map(bearer.as_deref().map(|b| ("authorization", b)))?;
        Ok(Self {
            url: config.url("/chat/completions"),
            headers,
            config,
        })
    }

    fn body(&self, request: &ModelRequest, stream: bool) -> Result<bytes::Bytes, LlmError> {
        crate::http::json_body(&request_body(&self.config, request, stream))
    }
}

impl LanguageModel for OpenAiChatModel {
    fn provider(&self) -> &str {
        "openai.chat"
    }

    fn model_id(&self) -> &str {
        &self.config.model_id
    }

    fn generate<'a>(
        &'a self,
        request: &'a ModelRequest,
        cancel: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<ModelResponse, LlmError>> {
        async move {
            let body = self.body(request, false)?;
            let response = post(
                &self.config.http,
                &self.url,
                self.headers.clone(),
                body,
                cancel,
            )
            .await?;
            let parsed: Response = read_json(response, &self.url, cancel).await?;
            parsed.into_model_response(&self.url)
        }
        .boxed()
    }

    fn stream<'a>(
        &'a self,
        request: &'a ModelRequest,
        cancel: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<ModelStream, LlmError>> {
        async move {
            let body = self.body(request, true)?;
            let response = post(
                &self.config.http,
                &self.url,
                self.headers.clone(),
                body,
                cancel,
            )
            .await?;
            Ok(decode_stream(
                response,
                Sse::new(StreamHandler::new(&self.url)),
                &self.url,
                cancel,
            ))
        }
        .boxed()
    }
}

#[derive(Serialize)]
struct Body<'a> {
    model: &'a str,
    messages: Vec<WireMessage<'a>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<WireTool<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_choice: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_completion_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_effort: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    response_format: Option<Value>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    stream_options: Option<Value>,
}

#[derive(Serialize)]
#[serde(tag = "role", rename_all = "lowercase")]
enum WireMessage<'a> {
    System {
        content: &'a str,
    },
    User {
        content: &'a str,
    },
    Assistant {
        content: Cow<'a, str>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        tool_calls: Vec<WireToolCall<'a>>,
    },
    Tool {
        tool_call_id: &'a str,
        content: Cow<'a, str>,
    },
}

#[derive(Serialize)]
struct WireToolCall<'a> {
    id: &'a str,
    #[serde(rename = "type")]
    kind: &'static str,
    function: WireFunctionCall<'a>,
}

#[derive(Serialize)]
struct WireFunctionCall<'a> {
    name: &'a str,
    arguments: Cow<'a, str>,
}

#[derive(Serialize)]
struct WireTool<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    function: WireFunction<'a>,
}

#[derive(Serialize)]
struct WireFunction<'a> {
    name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<&'a str>,
    parameters: &'a Value,
}

/// A tool call's arguments as the JSON text the API expects. Arguments that
/// never parsed are replayed as the model sent them.
pub(crate) fn arguments_text(input: &Value) -> Cow<'_, str> {
    match input {
        Value::String(raw) => Cow::Borrowed(raw.as_str()),
        other => Cow::Owned(other.to_string()),
    }
}

fn request_body<'a>(config: &'a ClientConfig, request: &'a ModelRequest, stream: bool) -> Body<'a> {
    let mut messages: Vec<WireMessage> = system_texts(request)
        .map(|content| WireMessage::System { content })
        .collect();
    for message in request.messages.iter() {
        match message {
            Message::System { .. } => {}
            Message::User { content } => messages.push(WireMessage::User { content }),
            Message::Assistant { content } => {
                let text = match content.as_slice() {
                    [AssistantPart::Text { text }] => Cow::Borrowed(text.as_str()),
                    parts => Cow::Owned(text_of(parts)),
                };
                let tool_calls = content
                    .iter()
                    .filter_map(|part| match part {
                        AssistantPart::ToolCall(call) => Some(WireToolCall {
                            id: &call.id,
                            kind: "function",
                            function: WireFunctionCall {
                                name: &call.name,
                                arguments: arguments_text(&call.input),
                            },
                        }),
                        _ => None,
                    })
                    .collect();
                messages.push(WireMessage::Assistant {
                    content: text,
                    tool_calls,
                });
            }
            Message::Tool { content } => {
                for result in content {
                    messages.push(WireMessage::Tool {
                        tool_call_id: &result.tool_call_id,
                        content: result.output.as_text(),
                    });
                }
            }
        }
    }
    let tools: Vec<WireTool> = request
        .tools
        .iter()
        .map(|t| WireTool {
            kind: "function",
            function: WireFunction {
                name: &t.name,
                description: t.description.as_deref(),
                parameters: &t.input_schema,
            },
        })
        .collect();
    let tool_choice = (!tools.is_empty()).then(|| match &request.tool_choice {
        ToolChoice::Auto => json!("auto"),
        ToolChoice::None => json!("none"),
        ToolChoice::Required => json!("required"),
        ToolChoice::Tool(name) => json!({"type": "function", "function": {"name": name}}),
    });
    let effort = config.effort_for(request);
    // A reasoning model takes its cap as `max_completion_tokens` and no
    // temperature. The system prompt stays `system`, since `developer` is
    // OpenAI's own and other backends may reject or ignore it.
    let (max_tokens, max_completion_tokens, temperature) = match effort {
        Some(_) => (None, request.max_output_tokens, None),
        None => (request.max_output_tokens, None, request.temperature),
    };
    Body {
        model: &config.model_id,
        messages,
        tools,
        tool_choice,
        max_tokens,
        max_completion_tokens,
        temperature,
        reasoning_effort: effort.map(|e| e.as_str()),
        response_format: request.response_format.as_ref().map(|format| {
            json!({
                "type": "json_schema",
                "json_schema": {"name": format.name, "schema": format.schema, "strict": false},
            })
        }),
        stream,
        stream_options: stream.then(|| json!({"include_usage": true})),
    }
}

fn finish_reason(reason: Option<&str>) -> FinishReason {
    match reason {
        Some("stop") => FinishReason::Stop,
        Some("length") => FinishReason::Length,
        Some("content_filter") => FinishReason::ContentFilter,
        Some("tool_calls" | "function_call") => FinishReason::ToolCalls,
        _ => FinishReason::Other,
    }
}

#[derive(Deserialize, Default)]
struct WireUsage {
    #[serde(default)]
    prompt_tokens: u64,
    #[serde(default)]
    completion_tokens: u64,
    #[serde(default)]
    prompt_tokens_details: Option<PromptDetails>,
    #[serde(default)]
    completion_tokens_details: Option<CompletionDetails>,
}

#[derive(Deserialize)]
struct PromptDetails {
    #[serde(default)]
    cached_tokens: Option<u64>,
}

#[derive(Deserialize)]
struct CompletionDetails {
    #[serde(default)]
    reasoning_tokens: Option<u64>,
}

impl From<WireUsage> for Usage {
    fn from(usage: WireUsage) -> Self {
        Usage {
            input_tokens: usage.prompt_tokens,
            output_tokens: usage.completion_tokens,
            reasoning_tokens: usage
                .completion_tokens_details
                .and_then(|d| d.reasoning_tokens)
                .unwrap_or(0),
            cache_read_tokens: usage
                .prompt_tokens_details
                .and_then(|d| d.cached_tokens)
                .unwrap_or(0),
            cache_write_tokens: 0,
        }
    }
}

#[derive(Deserialize)]
struct Response {
    #[serde(default)]
    choices: Vec<Choice>,
    #[serde(default)]
    usage: Option<WireUsage>,
}

#[derive(Deserialize)]
struct Choice {
    message: ResponseMessage,
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct ResponseMessage {
    #[serde(default)]
    content: Option<String>,
    /// Not part of OpenAI's API, but what gateways and open-weight servers
    /// return a model's reasoning in, under one name or the other.
    #[serde(default, alias = "reasoning")]
    reasoning_content: Option<String>,
    #[serde(default)]
    tool_calls: Vec<ResponseToolCall>,
}

#[derive(Deserialize)]
struct ResponseToolCall {
    id: String,
    function: ResponseFunction,
}

#[derive(Deserialize)]
struct ResponseFunction {
    name: String,
    #[serde(default)]
    arguments: String,
}

impl Response {
    fn into_model_response(self, url: &str) -> Result<ModelResponse, LlmError> {
        let Some(choice) = self.choices.into_iter().next() else {
            return Err(LlmError::InvalidResponse {
                message: "the provider answered with no choices".into(),
                url: Some(url.to_string()),
                body: None,
            });
        };
        let mut content = Vec::new();
        if let Some(reasoning) = choice.message.reasoning_content.filter(|r| !r.is_empty()) {
            content.push(AssistantPart::Reasoning(ReasoningPart {
                text: reasoning,
                ..ReasoningPart::default()
            }));
        }
        if let Some(text) = choice.message.content.filter(|t| !t.is_empty()) {
            content.push(AssistantPart::Text { text });
        }
        for call in choice.message.tool_calls {
            content.push(AssistantPart::ToolCall(ToolCall {
                id: call.id,
                name: call.function.name,
                input: parse_tool_input(&call.function.arguments),
                signature: None,
                item_id: None,
            }));
        }
        Ok(ModelResponse {
            content,
            finish_reason: finish_reason(choice.finish_reason.as_deref()),
            usage: self.usage.map(Usage::from).unwrap_or_default(),
        })
    }
}

#[derive(Default)]
struct PendingCall {
    id: String,
    name: String,
    arguments: String,
}

struct StreamHandler {
    url: String,
    calls: Vec<PendingCall>,
    finish_reason: Option<String>,
    usage: Usage,
    done: bool,
}

impl StreamHandler {
    fn new(url: &str) -> Self {
        Self {
            url: url.to_string(),
            calls: Vec::new(),
            finish_reason: None,
            usage: Usage::default(),
            done: false,
        }
    }

    fn finish(&mut self, out: &mut Vec<ModelEvent>) {
        if self.done {
            return;
        }
        self.done = true;
        for (index, call) in self.calls.drain(..).enumerate() {
            out.push(ModelEvent::ToolCall(ToolCall {
                // Some servers stream calls without ids; the loop needs one
                // to pair each result with its call.
                id: if call.id.is_empty() {
                    format!("call_{index}")
                } else {
                    call.id
                },
                name: call.name,
                input: parse_tool_input(&call.arguments),
                signature: None,
                item_id: None,
            }));
        }
        out.push(ModelEvent::Finish {
            finish_reason: finish_reason(self.finish_reason.as_deref()),
            usage: self.usage,
        });
    }
}

#[derive(Deserialize)]
struct Chunk {
    #[serde(default)]
    choices: Vec<ChunkChoice>,
    #[serde(default)]
    usage: Option<WireUsage>,
    #[serde(default)]
    error: Option<Value>,
}

#[derive(Deserialize)]
struct ChunkChoice {
    #[serde(default)]
    delta: Option<ChunkDelta>,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct ChunkDelta {
    #[serde(default)]
    content: Option<String>,
    #[serde(default, alias = "reasoning")]
    reasoning_content: Option<String>,
    #[serde(default)]
    tool_calls: Vec<ChunkToolCall>,
}

#[derive(Deserialize)]
struct ChunkToolCall {
    #[serde(default)]
    index: Option<usize>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    function: Option<ChunkFunction>,
}

#[derive(Deserialize)]
struct ChunkFunction {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
}

impl SseHandler for StreamHandler {
    fn event(&mut self, event: SseEvent, out: &mut Vec<ModelEvent>) -> Result<(), LlmError> {
        if event.data.trim() == "[DONE]" {
            self.finish(out);
            return Ok(());
        }
        let chunk: Chunk = parse_data(&event.data)?;
        if let Some(error) = chunk.error {
            let (message, error_type) = error_fields(&json!({ "error": error }));
            return Err(LlmError::Api(ApiError {
                message: message.unwrap_or_else(|| "stream error".into()),
                error_type,
                url: Some(self.url.clone()),
                body: Some(event.data),
                ..ApiError::default()
            }));
        }
        if let Some(usage) = chunk.usage {
            self.usage = usage.into();
        }
        for choice in chunk.choices {
            if let Some(delta) = choice.delta {
                if let Some(reasoning) = delta.reasoning_content.filter(|r| !r.is_empty()) {
                    out.push(ModelEvent::ReasoningDelta(reasoning));
                }
                if let Some(text) = delta.content.filter(|t| !t.is_empty()) {
                    out.push(ModelEvent::TextDelta(text));
                }
                for call in delta.tool_calls {
                    let index = call.index.unwrap_or(self.calls.len().saturating_sub(1));
                    if self.calls.len() <= index {
                        self.calls.resize_with(index + 1, PendingCall::default);
                    }
                    let pending = &mut self.calls[index];
                    if let Some(id) = call.id {
                        pending.id = id;
                    }
                    if let Some(function) = call.function {
                        if let Some(name) = function.name {
                            pending.name.push_str(&name);
                        }
                        if let Some(arguments) = function.arguments {
                            pending.arguments.push_str(&arguments);
                        }
                    }
                }
            }
            if choice.finish_reason.is_some() {
                self.finish_reason = choice.finish_reason;
            }
        }
        Ok(())
    }

    fn end(&mut self, out: &mut Vec<ModelEvent>) -> Result<(), LlmError> {
        if self.done {
            return Ok(());
        }
        // Some servers end the body after the finish reason without `[DONE]`.
        if self.finish_reason.is_some() {
            self.finish(out);
            return Ok(());
        }
        Err(ended_early(&self.url))
    }
}
