//! OpenAI's Responses API, which custom `openai` providers speak.
//!
//! Gateways speak it loosely, LiteLLM chief among them, and the fixes live
//! here at the boundary rather than at each caller:
//!
//! - A reasoning item may arrive without the `summary` field the spec
//!   requires (LiteLLM leaves it out when it translates a Bedrock Claude's
//!   thinking), so the parser treats it as optional.
//! - Earlier reasoning is replayed inline, never as an `item_reference`.
//!   LiteLLM's bridge to a non-OpenAI model has nothing to resolve the id
//!   against and drops the item, which loses the signed thinking block a
//!   Claude model needs to continue a tool call. Inline, the item carries
//!   that block in `encrypted_content`. Custom providers therefore send
//!   `store: false`.

use std::borrow::Cow;

use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use reqwest::header::HeaderMap;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::openai_chat::arguments_text;
use super::{ClientConfig, system_texts};
use crate::error::{ApiError, LlmError};
use crate::http::{
    Sse, SseEvent, SseHandler, decode_stream, ended_early, error_fields, parse_data,
    parse_tool_input, post, read_json,
};
use crate::model::{LanguageModel, ModelStream};
use crate::types::{
    AssistantPart, FinishReason, Message, ModelEvent, ModelRequest, ModelResponse, ReasoningPart,
    ToolCall, ToolChoice, Usage,
};

/// How a Responses model stores and returns reasoning.
#[derive(Debug, Clone, Copy, Default)]
pub struct ResponsesOptions {
    /// Sent as `store`. Custom providers send `Some(false)`.
    pub store: Option<bool>,
    /// Ask for `reasoning.encrypted_content`, so reasoning can be replayed
    /// inline. Only for models tagged `reasoning`: OpenAI rejects the field
    /// on a model that doesn't reason.
    pub include_encrypted_reasoning: bool,
}

pub struct OpenAiResponsesModel {
    config: ClientConfig,
    options: ResponsesOptions,
    url: String,
    headers: HeaderMap,
}

impl OpenAiResponsesModel {
    pub fn new(config: ClientConfig, options: ResponsesOptions) -> Result<Self, LlmError> {
        let bearer = config.api_key.as_ref().map(|key| format!("Bearer {key}"));
        let headers = config.header_map(bearer.as_deref().map(|b| ("authorization", b)))?;
        Ok(Self {
            url: config.url("/responses"),
            headers,
            options,
            config,
        })
    }

    fn body(&self, request: &ModelRequest, stream: bool) -> Result<bytes::Bytes, LlmError> {
        crate::http::json_body(&request_body(&self.config, self.options, request, stream))
    }
}

impl LanguageModel for OpenAiResponsesModel {
    fn provider(&self) -> &str {
        "openai.responses"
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
    input: Vec<InputItem<'a>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<WireTool<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_choice: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_output_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    store: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    include: Option<[&'static str; 1]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<Value>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    stream: bool,
}

#[derive(Serialize)]
#[serde(untagged)]
enum InputItem<'a> {
    Message {
        role: &'static str,
        content: MessageContent<'a>,
    },
    Typed(TypedItem<'a>),
}

#[derive(Serialize)]
#[serde(untagged)]
enum MessageContent<'a> {
    Plain(&'a str),
    Parts(Vec<ContentPart<'a>>),
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ContentPart<'a> {
    InputText { text: &'a str },
    OutputText { text: &'a str },
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum TypedItem<'a> {
    Reasoning {
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        encrypted_content: Option<&'a str>,
        summary: Vec<SummaryText<'a>>,
    },
    FunctionCall {
        call_id: &'a str,
        name: &'a str,
        arguments: Cow<'a, str>,
    },
    FunctionCallOutput {
        call_id: &'a str,
        output: Cow<'a, str>,
    },
}

#[derive(Serialize)]
struct SummaryText<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    text: &'a str,
}

#[derive(Serialize)]
struct WireTool<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<&'a str>,
    parameters: &'a Value,
    strict: bool,
}

fn request_body<'a>(
    config: &'a ClientConfig,
    options: ResponsesOptions,
    request: &'a ModelRequest,
    stream: bool,
) -> Body<'a> {
    // The system prompt stays a `system` message rather than `instructions`
    // or the `developer` role, which other backends may reject or ignore.
    let mut input: Vec<InputItem> = system_texts(request)
        .map(|text| InputItem::Message {
            role: "system",
            content: MessageContent::Plain(text),
        })
        .collect();
    for message in request.messages.iter() {
        match message {
            Message::System { .. } => {}
            Message::User { content } => input.push(InputItem::Message {
                role: "user",
                content: MessageContent::Parts(vec![ContentPart::InputText { text: content }]),
            }),
            Message::Assistant { content } => {
                for part in content {
                    match part {
                        AssistantPart::Text { text } if !text.is_empty() => {
                            input.push(InputItem::Message {
                                role: "assistant",
                                content: MessageContent::Parts(vec![ContentPart::OutputText {
                                    text,
                                }]),
                            })
                        }
                        AssistantPart::Text { .. } => {}
                        AssistantPart::Reasoning(reasoning) => {
                            // Reasoning from another provider has nothing this
                            // API can take back.
                            if reasoning.encrypted_content.is_none() && reasoning.item_id.is_none()
                            {
                                continue;
                            }
                            input.push(InputItem::Typed(TypedItem::Reasoning {
                                id: reasoning.item_id.as_deref(),
                                encrypted_content: reasoning.encrypted_content.as_deref(),
                                summary: if reasoning.text.is_empty() {
                                    Vec::new()
                                } else {
                                    vec![SummaryText {
                                        kind: "summary_text",
                                        text: &reasoning.text,
                                    }]
                                },
                            }))
                        }
                        AssistantPart::ToolCall(call) => {
                            input.push(InputItem::Typed(TypedItem::FunctionCall {
                                call_id: &call.id,
                                name: &call.name,
                                arguments: arguments_text(&call.input),
                            }))
                        }
                    }
                }
            }
            Message::Tool { content } => {
                for result in content {
                    input.push(InputItem::Typed(TypedItem::FunctionCallOutput {
                        call_id: &result.tool_call_id,
                        output: result.output.as_text(),
                    }));
                }
            }
        }
    }
    let tools: Vec<WireTool> = request
        .tools
        .iter()
        .map(|t| WireTool {
            kind: "function",
            name: &t.name,
            description: t.description.as_deref(),
            parameters: &t.input_schema,
            strict: false,
        })
        .collect();
    let tool_choice = (!tools.is_empty()).then(|| match &request.tool_choice {
        ToolChoice::Auto => json!("auto"),
        ToolChoice::None => json!("none"),
        ToolChoice::Required => json!("required"),
        ToolChoice::Tool(name) => json!({"type": "function", "name": name}),
    });
    let effort = config.effort_for(request);
    Body {
        model: &config.model_id,
        input,
        tools,
        tool_choice,
        max_output_tokens: request.max_output_tokens,
        temperature: request.temperature.filter(|_| effort.is_none()),
        reasoning: effort.map(|e| json!({"effort": e.as_str()})),
        store: options.store,
        include: options
            .include_encrypted_reasoning
            .then_some(["reasoning.encrypted_content"]),
        text: request.response_format.as_ref().map(|format| {
            json!({"format": {
                "type": "json_schema",
                "name": format.name,
                "schema": format.schema,
                "strict": false,
            }})
        }),
        stream,
    }
}

#[derive(Deserialize, Default)]
struct WireUsage {
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
    #[serde(default)]
    input_tokens_details: Option<InputDetails>,
    #[serde(default)]
    output_tokens_details: Option<OutputDetails>,
}

#[derive(Deserialize)]
struct InputDetails {
    #[serde(default)]
    cached_tokens: Option<u64>,
}

#[derive(Deserialize)]
struct OutputDetails {
    #[serde(default)]
    reasoning_tokens: Option<u64>,
}

impl From<WireUsage> for Usage {
    fn from(usage: WireUsage) -> Self {
        Usage {
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            reasoning_tokens: usage
                .output_tokens_details
                .and_then(|d| d.reasoning_tokens)
                .unwrap_or(0),
            cache_read_tokens: usage
                .input_tokens_details
                .and_then(|d| d.cached_tokens)
                .unwrap_or(0),
            cache_write_tokens: 0,
        }
    }
}

#[derive(Deserialize)]
struct Response {
    #[serde(default)]
    output: Vec<OutputItem>,
    #[serde(default)]
    usage: Option<WireUsage>,
    #[serde(default)]
    incomplete_details: Option<IncompleteDetails>,
    #[serde(default)]
    error: Option<Value>,
}

#[derive(Deserialize)]
struct IncompleteDetails {
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum OutputItem {
    Message {
        #[serde(default)]
        content: Vec<OutputContent>,
    },
    Reasoning {
        #[serde(default)]
        id: Option<String>,
        #[serde(default)]
        encrypted_content: Option<String>,
        #[serde(default)]
        summary: Vec<Summary>,
    },
    FunctionCall {
        call_id: String,
        name: String,
        #[serde(default)]
        arguments: String,
        #[serde(default)]
        id: Option<String>,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum OutputContent {
    OutputText {
        text: String,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct Summary {
    #[serde(default)]
    text: String,
}

fn reasoning_part(
    id: Option<String>,
    encrypted_content: Option<String>,
    text: String,
) -> ReasoningPart {
    ReasoningPart {
        text,
        item_id: id,
        encrypted_content,
        ..ReasoningPart::default()
    }
}

fn finish_reason(has_calls: bool, incomplete: Option<&str>) -> FinishReason {
    match incomplete {
        Some("max_output_tokens") => FinishReason::Length,
        Some("content_filter") => FinishReason::ContentFilter,
        Some(_) => FinishReason::Other,
        None if has_calls => FinishReason::ToolCalls,
        None => FinishReason::Stop,
    }
}

fn api_error_from(error: &Value, url: &str, body: String) -> LlmError {
    let (message, error_type) = error_fields(&json!({ "error": error }));
    LlmError::Api(ApiError {
        message: message.unwrap_or_else(|| "the response failed".into()),
        error_type,
        url: Some(url.to_string()),
        body: Some(body),
        ..ApiError::default()
    })
}

impl Response {
    fn into_model_response(self, url: &str) -> Result<ModelResponse, LlmError> {
        if let Some(error) = self.error.filter(|e| !e.is_null()) {
            return Err(api_error_from(&error, url, error.to_string()));
        }
        let mut content = Vec::new();
        for item in self.output {
            match item {
                OutputItem::Message { content: parts } => {
                    for part in parts {
                        if let OutputContent::OutputText { text } = part {
                            content.push(AssistantPart::Text { text });
                        }
                    }
                }
                OutputItem::Reasoning {
                    id,
                    encrypted_content,
                    summary,
                } => {
                    let text = summary
                        .into_iter()
                        .map(|s| s.text)
                        .collect::<Vec<_>>()
                        .join("\n\n");
                    content.push(AssistantPart::Reasoning(reasoning_part(
                        id,
                        encrypted_content,
                        text,
                    )));
                }
                OutputItem::FunctionCall {
                    call_id,
                    name,
                    arguments,
                    id,
                } => content.push(AssistantPart::ToolCall(ToolCall {
                    id: call_id,
                    name,
                    input: parse_tool_input(&arguments),
                    signature: None,
                    item_id: id,
                })),
                OutputItem::Other => {}
            }
        }
        let has_calls = content
            .iter()
            .any(|p| matches!(p, AssistantPart::ToolCall(_)));
        Ok(ModelResponse {
            content,
            finish_reason: finish_reason(
                has_calls,
                self.incomplete_details
                    .as_ref()
                    .and_then(|d| d.reason.as_deref()),
            ),
            usage: self.usage.map(Usage::from).unwrap_or_default(),
        })
    }
}

struct StreamHandler {
    url: String,
    has_calls: bool,
    finished: bool,
}

impl StreamHandler {
    fn new(url: &str) -> Self {
        Self {
            url: url.to_string(),
            has_calls: false,
            finished: false,
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum StreamEvent {
    #[serde(rename = "response.output_text.delta")]
    TextDelta { delta: String },
    #[serde(
        rename = "response.reasoning_summary_text.delta",
        alias = "response.reasoning_text.delta"
    )]
    ReasoningDelta { delta: String },
    #[serde(rename = "response.output_item.done")]
    ItemDone { item: OutputItem },
    #[serde(rename = "response.completed", alias = "response.incomplete")]
    Completed { response: CompletedResponse },
    #[serde(rename = "response.failed")]
    Failed { response: FailedResponse },
    #[serde(rename = "error")]
    Error {
        #[serde(flatten)]
        error: Value,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct CompletedResponse {
    #[serde(default)]
    usage: Option<WireUsage>,
    #[serde(default)]
    incomplete_details: Option<IncompleteDetails>,
}

#[derive(Deserialize)]
struct FailedResponse {
    #[serde(default)]
    error: Option<Value>,
}

impl SseHandler for StreamHandler {
    fn event(&mut self, event: SseEvent, out: &mut Vec<ModelEvent>) -> Result<(), LlmError> {
        match parse_data::<StreamEvent>(&event.data)? {
            StreamEvent::TextDelta { delta } => out.push(ModelEvent::TextDelta(delta)),
            StreamEvent::ReasoningDelta { delta } => out.push(ModelEvent::ReasoningDelta(delta)),
            StreamEvent::ItemDone { item } => match item {
                OutputItem::Reasoning {
                    id,
                    encrypted_content,
                    ..
                } => out.push(ModelEvent::ReasoningEnd(reasoning_part(
                    id,
                    encrypted_content,
                    String::new(),
                ))),
                OutputItem::FunctionCall {
                    call_id,
                    name,
                    arguments,
                    id,
                } => {
                    self.has_calls = true;
                    out.push(ModelEvent::ToolCall(ToolCall {
                        id: call_id,
                        name,
                        input: parse_tool_input(&arguments),
                        signature: None,
                        item_id: id,
                    }));
                }
                OutputItem::Message { .. } | OutputItem::Other => {}
            },
            StreamEvent::Completed { response } => {
                self.finished = true;
                out.push(ModelEvent::Finish {
                    finish_reason: finish_reason(
                        self.has_calls,
                        response
                            .incomplete_details
                            .as_ref()
                            .and_then(|d| d.reason.as_deref()),
                    ),
                    usage: response.usage.map(Usage::from).unwrap_or_default(),
                });
            }
            StreamEvent::Failed { response } => {
                let error = response.error.unwrap_or(Value::Null);
                return Err(api_error_from(&error, &self.url, event.data));
            }
            StreamEvent::Error { error } => {
                return Err(api_error_from(&error, &self.url, event.data));
            }
            StreamEvent::Other => {}
        }
        Ok(())
    }

    fn end(&mut self, _out: &mut Vec<ModelEvent>) -> Result<(), LlmError> {
        if self.finished {
            Ok(())
        } else {
            Err(ended_early(&self.url))
        }
    }
}
