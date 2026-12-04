//! The Anthropic Messages API, for Anthropic itself and for gateways that
//! speak it.

use std::borrow::Cow;

use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use reqwest::header::HeaderMap;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::{
    ClaudeVersion, ClientConfig, supports_adaptive_thinking, supports_effort, system_texts,
};
use crate::effort::ReasoningEffort;
use crate::error::{ApiError, LlmError};
use crate::http::{
    SseEvent, SseHandler, decode_stream, ended_early, parse_data, parse_tool_input, post, read_json,
};
use crate::model::{LanguageModel, ModelStream};
use crate::types::{
    AssistantPart, FinishReason, Message, ModelEvent, ModelRequest, ModelResponse, ReasoningPart,
    ToolCall, ToolChoice, Usage,
};

pub const DEFAULT_BASE_URL: &str = "https://api.anthropic.com/v1";
const API_VERSION: &str = "2023-06-01";

pub struct AnthropicModel {
    config: ClientConfig,
    url: String,
    headers: HeaderMap,
}

impl AnthropicModel {
    pub fn new(config: ClientConfig) -> Result<Self, LlmError> {
        let api_key = config.api_key.clone().unwrap_or_default();
        let mut auth = vec![("anthropic-version", API_VERSION)];
        if !api_key.is_empty() {
            auth.push(("x-api-key", api_key.as_str()));
        }
        let headers = config.header_map(auth)?;
        Ok(Self {
            url: config.url("/messages"),
            headers,
            config,
        })
    }

    fn body(&self, request: &ModelRequest, stream: bool) -> Result<bytes::Bytes, LlmError> {
        let body = request_body(&self.config, request, stream);
        crate::http::json_body(&body)
    }
}

impl LanguageModel for AnthropicModel {
    fn provider(&self) -> &str {
        "anthropic.messages"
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
            Ok(parsed.into_model_response())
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
                crate::http::Sse::new(StreamHandler::new(&self.url)),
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
    max_tokens: u32,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    system: Vec<Block<'a>>,
    messages: Vec<WireMessage<'a>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<WireTool<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_choice: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_config: Option<Value>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    stream: bool,
}

#[derive(Serialize)]
struct WireMessage<'a> {
    role: &'static str,
    content: Vec<Block<'a>>,
}

#[derive(Serialize)]
struct CacheControl {
    #[serde(rename = "type")]
    kind: &'static str,
}

const EPHEMERAL: CacheControl = CacheControl { kind: "ephemeral" };

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Block<'a> {
    Text {
        text: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        cache_control: Option<CacheControl>,
    },
    Thinking {
        thinking: &'a str,
        signature: &'a str,
    },
    RedactedThinking {
        data: &'a str,
    },
    ToolUse {
        id: &'a str,
        name: &'a str,
        input: Cow<'a, Value>,
        #[serde(skip_serializing_if = "Option::is_none")]
        cache_control: Option<CacheControl>,
    },
    ToolResult {
        tool_use_id: &'a str,
        content: Cow<'a, str>,
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        is_error: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        cache_control: Option<CacheControl>,
    },
}

impl Block<'_> {
    fn set_cache_control(&mut self) {
        match self {
            Block::Text { cache_control, .. }
            | Block::ToolUse { cache_control, .. }
            | Block::ToolResult { cache_control, .. } => *cache_control = Some(EPHEMERAL),
            Block::Thinking { .. } | Block::RedactedThinking { .. } => {}
        }
    }
}

#[derive(Serialize)]
struct WireTool<'a> {
    name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<&'a str>,
    input_schema: &'a Value,
}

/// The default output cap when the caller sets none. The API requires one,
/// and too low a cap cuts a long answer short. Opus 4.0 and 4.1 stop at 32k.
pub(crate) fn default_max_tokens(model_id: &str) -> u32 {
    if model_id.contains("claude-3-") || model_id.contains("claude-3.") {
        return 4096;
    }
    match ClaudeVersion::parse(model_id) {
        Some(v) if v.family == "opus" && v.major == 4 && v.minor <= 1 => 32_000,
        _ => 64_000,
    }
}

/// Anthropic's effort levels have no `minimal`, and `xhigh` isn't accepted
/// by every model, so both are clamped to the nearest level all take.
pub(crate) fn effort_level(effort: ReasoningEffort) -> &'static str {
    match effort {
        ReasoningEffort::Minimal | ReasoningEffort::Low => "low",
        ReasoningEffort::Medium => "medium",
        ReasoningEffort::High | ReasoningEffort::Xhigh => "high",
    }
}

/// The `thinking` and `output_config` fields, shared with Bedrock, which
/// passes them through to the same models. Thinking and effort are only
/// sent to a model known to take them, since an older one fails the turn.
pub(crate) fn thinking_and_output_config(
    model_id: &str,
    request: &ModelRequest,
    effort: Option<ReasoningEffort>,
) -> (Option<Value>, Option<Value>) {
    let adaptive = supports_adaptive_thinking(model_id);
    // Without `display`, the API streams empty reasoning blocks, which reads
    // as a long pause with nothing in it.
    let thinking = if request.show_reasoning && adaptive {
        Some(json!({"type": "adaptive", "display": "summarized"}))
    } else if effort.is_some() && adaptive {
        Some(json!({"type": "adaptive"}))
    } else {
        None
    };
    let mut output_config = serde_json::Map::new();
    if let Some(effort) = effort.filter(|_| supports_effort(model_id)) {
        output_config.insert("effort".into(), json!(effort_level(effort)));
    }
    if let Some(format) = &request.response_format {
        output_config.insert(
            "format".into(),
            json!({"type": "json_schema", "schema": structured_output_schema(&format.schema)}),
        );
    }
    let output_config = (!output_config.is_empty()).then_some(Value::Object(output_config));
    (thinking, output_config)
}

/// The tool choice to send. Claude refuses a forced tool (`any` or a named
/// tool) while thinking is on, so that becomes `auto`.
pub(crate) fn effective_tool_choice(choice: &ToolChoice, thinking: bool) -> &ToolChoice {
    match choice {
        ToolChoice::Required | ToolChoice::Tool(_) if thinking => &ToolChoice::Auto,
        other => other,
    }
}

/// The string formats Anthropic's structured output accepts.
const SUPPORTED_FORMATS: [&str; 10] = [
    "date-time",
    "time",
    "date",
    "duration",
    "email",
    "hostname",
    "uri",
    "ipv4",
    "ipv6",
    "uuid",
];

/// Constraints Anthropic's structured output rejects. Dropping them loosens
/// what the model is held to, and serde still checks the answer's shape.
const UNSUPPORTED_KEYWORDS: [&str; 7] = [
    "minimum",
    "maximum",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "multipleOf",
    "minLength",
    "maxLength",
];

/// `schema` in the subset Anthropic's structured output takes: every object
/// closed with `additionalProperties: false`, and the numeric and length
/// constraints and unknown `format`s it rejects removed.
pub(crate) fn structured_output_schema(schema: &Value) -> Value {
    let mut schema = schema.clone();
    normalize_schema(&mut schema);
    schema
}

fn normalize_schema(node: &mut Value) {
    let Value::Object(map) = node else {
        return;
    };
    for keyword in UNSUPPORTED_KEYWORDS {
        map.remove(keyword);
    }
    if map
        .get("format")
        .and_then(Value::as_str)
        .is_some_and(|f| !SUPPORTED_FORMATS.contains(&f))
    {
        map.remove("format");
    }
    let is_object = map.get("type").is_some_and(|t| match t {
        Value::String(t) => t == "object",
        Value::Array(types) => types.iter().any(|t| t == "object"),
        _ => false,
    }) || map.contains_key("properties");
    if is_object {
        map.insert("additionalProperties".into(), Value::Bool(false));
    }
    // Only keywords that hold subschemas are walked, so a property that
    // happens to be named `format` or `minimum` is left alone.
    for keyword in ["properties", "patternProperties", "$defs", "definitions"] {
        if let Some(Value::Object(children)) = map.get_mut(keyword) {
            children.values_mut().for_each(normalize_schema);
        }
    }
    for keyword in ["items", "not", "contains"] {
        if let Some(child) = map.get_mut(keyword) {
            match child {
                Value::Array(children) => children.iter_mut().for_each(normalize_schema),
                child => normalize_schema(child),
            }
        }
    }
    for keyword in ["anyOf", "allOf", "oneOf", "prefixItems"] {
        if let Some(Value::Array(children)) = map.get_mut(keyword) {
            children.iter_mut().for_each(normalize_schema);
        }
    }
}

fn request_body<'a>(config: &'a ClientConfig, request: &'a ModelRequest, stream: bool) -> Body<'a> {
    let mut system: Vec<Block> = system_texts(request)
        .map(|text| Block::Text {
            text,
            cache_control: None,
        })
        .collect();
    let mut messages = wire_messages(&request.messages);
    if request.prompt_cache {
        if let Some(last) = system.last_mut() {
            last.set_cache_control();
        }
        if let Some(block) = messages.last_mut().and_then(|m| m.content.last_mut()) {
            block.set_cache_control();
        }
    }
    let tools = request
        .tools
        .iter()
        .map(|t| WireTool {
            name: &t.name,
            description: t.description.as_deref(),
            input_schema: &t.input_schema,
        })
        .collect::<Vec<_>>();
    let (thinking, output_config) =
        thinking_and_output_config(&config.model_id, request, config.effort_for(request));
    let choice = effective_tool_choice(&request.tool_choice, thinking.is_some());
    let tool_choice = (!tools.is_empty()).then(|| match choice {
        ToolChoice::Auto => json!({"type": "auto"}),
        ToolChoice::None => json!({"type": "none"}),
        ToolChoice::Required => json!({"type": "any"}),
        ToolChoice::Tool(name) => json!({"type": "tool", "name": name}),
    });
    Body {
        model: &config.model_id,
        max_tokens: request
            .max_output_tokens
            .unwrap_or_else(|| default_max_tokens(&config.model_id)),
        system,
        messages,
        tools,
        tool_choice,
        // The API refuses a temperature alongside thinking.
        temperature: request.temperature.filter(|_| thinking.is_none()),
        thinking,
        output_config,
        stream,
    }
}

/// Converts the conversation, merging consecutive turns of the same role:
/// tool results travel in a user turn, and the API wants roles to alternate.
fn wire_messages(messages: &[Message]) -> Vec<WireMessage<'_>> {
    let mut out: Vec<WireMessage> = Vec::with_capacity(messages.len());
    for message in messages {
        let (role, blocks): (&'static str, Vec<Block>) = match message {
            Message::System { .. } => continue,
            Message::User { content } => (
                "user",
                vec![Block::Text {
                    text: content,
                    cache_control: None,
                }],
            ),
            Message::Assistant { content } => ("assistant", assistant_blocks(content)),
            Message::Tool { content } => (
                "user",
                content
                    .iter()
                    .map(|result| Block::ToolResult {
                        tool_use_id: &result.tool_call_id,
                        content: result.output.as_text(),
                        is_error: result.output.is_error(),
                        cache_control: None,
                    })
                    .collect(),
            ),
        };
        if blocks.is_empty() {
            continue;
        }
        match out.last_mut() {
            Some(last) if last.role == role => last.content.extend(blocks),
            _ => out.push(WireMessage {
                role,
                content: blocks,
            }),
        }
    }
    out
}

fn assistant_blocks(content: &[AssistantPart]) -> Vec<Block<'_>> {
    content
        .iter()
        .filter_map(|part| match part {
            AssistantPart::Text { text } if !text.is_empty() => Some(Block::Text {
                text,
                cache_control: None,
            }),
            AssistantPart::Text { .. } => None,
            // Thinking from another provider has no signature this API would
            // accept, so it is left out rather than failing the call.
            AssistantPart::Reasoning(ReasoningPart {
                redacted: Some(data),
                ..
            }) => Some(Block::RedactedThinking { data }),
            AssistantPart::Reasoning(ReasoningPart {
                text,
                signature: Some(signature),
                ..
            }) => Some(Block::Thinking {
                thinking: text,
                signature,
            }),
            AssistantPart::Reasoning(_) => None,
            AssistantPart::ToolCall(call) => Some(Block::ToolUse {
                id: &call.id,
                name: &call.name,
                // The API wants an object; arguments that never parsed are
                // replayed as an empty one.
                input: if call.input.is_object() {
                    Cow::Borrowed(&call.input)
                } else {
                    Cow::Owned(json!({}))
                },
                cache_control: None,
            }),
        })
        .collect()
}

fn finish_reason(stop_reason: Option<&str>) -> FinishReason {
    match stop_reason {
        Some("end_turn" | "stop_sequence" | "pause_turn") => FinishReason::Stop,
        Some("max_tokens" | "model_context_window_exceeded") => FinishReason::Length,
        Some("tool_use") => FinishReason::ToolCalls,
        Some("refusal") => FinishReason::ContentFilter,
        _ => FinishReason::Other,
    }
}

#[derive(Deserialize, Default)]
struct WireUsage {
    #[serde(default)]
    input_tokens: Option<u64>,
    #[serde(default)]
    output_tokens: Option<u64>,
    #[serde(default)]
    cache_creation_input_tokens: Option<u64>,
    #[serde(default)]
    cache_read_input_tokens: Option<u64>,
}

impl WireUsage {
    /// Anthropic's `input_tokens` leaves out cached tokens; ours includes them.
    fn apply(&self, usage: &mut Usage) {
        if let Some(input) = self.input_tokens {
            let read = self.cache_read_input_tokens.unwrap_or(0);
            let write = self.cache_creation_input_tokens.unwrap_or(0);
            usage.input_tokens = input + read + write;
            usage.cache_read_tokens = read;
            usage.cache_write_tokens = write;
        }
        if let Some(output) = self.output_tokens {
            usage.output_tokens = output;
        }
    }
}

#[derive(Deserialize)]
struct Response {
    content: Vec<ResponseBlock>,
    stop_reason: Option<String>,
    #[serde(default)]
    usage: WireUsage,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ResponseBlock {
    Text {
        text: String,
    },
    Thinking {
        thinking: String,
        signature: Option<String>,
    },
    RedactedThinking {
        data: String,
    },
    ToolUse {
        id: String,
        name: String,
        input: Value,
    },
    #[serde(other)]
    Other,
}

impl Response {
    fn into_model_response(self) -> ModelResponse {
        let content = self
            .content
            .into_iter()
            .filter_map(|block| match block {
                ResponseBlock::Text { text } => Some(AssistantPart::Text { text }),
                ResponseBlock::Thinking {
                    thinking,
                    signature,
                } => Some(AssistantPart::Reasoning(ReasoningPart {
                    text: thinking,
                    signature,
                    ..ReasoningPart::default()
                })),
                ResponseBlock::RedactedThinking { data } => {
                    Some(AssistantPart::Reasoning(ReasoningPart {
                        redacted: Some(data),
                        ..ReasoningPart::default()
                    }))
                }
                ResponseBlock::ToolUse { id, name, input } => {
                    Some(AssistantPart::ToolCall(ToolCall {
                        id,
                        name,
                        input,
                        signature: None,
                        item_id: None,
                    }))
                }
                ResponseBlock::Other => None,
            })
            .collect();
        let mut usage = Usage::default();
        self.usage.apply(&mut usage);
        ModelResponse {
            content,
            finish_reason: finish_reason(self.stop_reason.as_deref()),
            usage,
        }
    }
}

enum OpenBlock {
    Text,
    Thinking {
        signature: Option<String>,
    },
    Redacted {
        data: String,
    },
    Tool {
        id: String,
        name: String,
        json: String,
    },
    Other,
}

struct StreamHandler {
    url: String,
    blocks: Vec<OpenBlock>,
    usage: Usage,
    stop_reason: Option<String>,
    finished: bool,
}

impl StreamHandler {
    fn new(url: &str) -> Self {
        Self {
            url: url.to_string(),
            blocks: Vec::new(),
            usage: Usage::default(),
            stop_reason: None,
            finished: false,
        }
    }

    fn block(&mut self, index: usize) -> Option<&mut OpenBlock> {
        self.blocks.get_mut(index)
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum StreamEvent {
    MessageStart {
        message: StreamMessage,
    },
    ContentBlockStart {
        index: usize,
        content_block: Value,
    },
    ContentBlockDelta {
        index: usize,
        delta: Delta,
    },
    ContentBlockStop {
        index: usize,
    },
    MessageDelta {
        #[serde(default)]
        delta: MessageDelta,
        #[serde(default)]
        usage: WireUsage,
    },
    MessageStop,
    Error {
        error: Value,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct StreamMessage {
    #[serde(default)]
    usage: WireUsage,
}

#[derive(Deserialize, Default)]
struct MessageDelta {
    stop_reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Delta {
    #[serde(rename = "text_delta")]
    Text { text: String },
    #[serde(rename = "thinking_delta")]
    Thinking { thinking: String },
    #[serde(rename = "signature_delta")]
    Signature { signature: String },
    #[serde(rename = "input_json_delta")]
    InputJson { partial_json: String },
    #[serde(other)]
    Other,
}

impl SseHandler for StreamHandler {
    fn event(&mut self, event: SseEvent, out: &mut Vec<ModelEvent>) -> Result<(), LlmError> {
        match parse_data::<StreamEvent>(&event.data)? {
            StreamEvent::MessageStart { message } => message.usage.apply(&mut self.usage),
            StreamEvent::ContentBlockStart {
                index,
                content_block,
            } => {
                let text = |field: &str| {
                    content_block
                        .get(field)
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string()
                };
                let block = match content_block.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        let initial = text("text");
                        if !initial.is_empty() {
                            out.push(ModelEvent::TextDelta(initial));
                        }
                        OpenBlock::Text
                    }
                    Some("thinking") => {
                        let initial = text("thinking");
                        if !initial.is_empty() {
                            out.push(ModelEvent::ReasoningDelta(initial));
                        }
                        OpenBlock::Thinking { signature: None }
                    }
                    Some("redacted_thinking") => OpenBlock::Redacted { data: text("data") },
                    Some("tool_use") => OpenBlock::Tool {
                        id: text("id"),
                        name: text("name"),
                        json: String::new(),
                    },
                    _ => OpenBlock::Other,
                };
                if self.blocks.len() <= index {
                    self.blocks.resize_with(index + 1, || OpenBlock::Other);
                }
                self.blocks[index] = block;
            }
            StreamEvent::ContentBlockDelta { index, delta } => match delta {
                Delta::Text { text } => out.push(ModelEvent::TextDelta(text)),
                Delta::Thinking { thinking } => out.push(ModelEvent::ReasoningDelta(thinking)),
                Delta::Signature { signature } => {
                    if let Some(OpenBlock::Thinking { signature: slot }) = self.block(index) {
                        *slot = Some(signature);
                    }
                }
                Delta::InputJson { partial_json } => {
                    if let Some(OpenBlock::Tool { json, .. }) = self.block(index) {
                        json.push_str(&partial_json);
                    }
                }
                Delta::Other => {}
            },
            StreamEvent::ContentBlockStop { index } => {
                let Some(block) = self.block(index) else {
                    return Ok(());
                };
                match std::mem::replace(block, OpenBlock::Other) {
                    OpenBlock::Thinking { signature } => {
                        out.push(ModelEvent::ReasoningEnd(ReasoningPart {
                            signature,
                            ..ReasoningPart::default()
                        }))
                    }
                    OpenBlock::Redacted { data } => {
                        out.push(ModelEvent::ReasoningEnd(ReasoningPart {
                            redacted: Some(data),
                            ..ReasoningPart::default()
                        }))
                    }
                    OpenBlock::Tool { id, name, json } => {
                        out.push(ModelEvent::ToolCall(ToolCall {
                            id,
                            name,
                            input: parse_tool_input(&json),
                            signature: None,
                            item_id: None,
                        }))
                    }
                    OpenBlock::Text | OpenBlock::Other => {}
                }
            }
            StreamEvent::MessageDelta { delta, usage } => {
                if delta.stop_reason.is_some() {
                    self.stop_reason = delta.stop_reason;
                }
                usage.apply(&mut self.usage);
            }
            StreamEvent::MessageStop => {
                self.finished = true;
                out.push(ModelEvent::Finish {
                    finish_reason: finish_reason(self.stop_reason.as_deref()),
                    usage: self.usage,
                });
            }
            StreamEvent::Error { error } => {
                let field =
                    |name: &str| error.get(name).and_then(Value::as_str).map(str::to_string);
                return Err(LlmError::Api(ApiError {
                    message: field("message").unwrap_or_else(|| "stream error".into()),
                    error_type: field("type"),
                    url: Some(self.url.clone()),
                    body: Some(event.data),
                    ..ApiError::default()
                }));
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::JsonSchemaFormat;

    #[test]
    fn caps_opus_4_0_and_4_1_at_32k_however_they_are_named() {
        for id in [
            "claude-opus-4-0",
            "claude-opus-4-20250514",
            "claude-opus-4-1",
            "claude-opus-4-1-20250805",
            "us.anthropic.claude-opus-4-20250514-v1:0",
        ] {
            assert_eq!(default_max_tokens(id), 32_000, "{id}");
        }
        for id in [
            "claude-opus-4-5",
            "claude-sonnet-4-20250514",
            "claude-sonnet-4-5",
            "claude-opus-5-5",
        ] {
            assert_eq!(default_max_tokens(id), 64_000, "{id}");
        }
        assert_eq!(default_max_tokens("claude-3-5-haiku-20241022"), 4096);
    }

    fn request(show_reasoning: bool) -> ModelRequest {
        ModelRequest {
            show_reasoning,
            ..ModelRequest::default()
        }
    }

    #[test]
    fn asks_for_thinking_and_effort_only_from_a_model_that_takes_them() {
        let high = Some(ReasoningEffort::High);
        let (thinking, output) =
            thinking_and_output_config("claude-sonnet-4-5", &request(true), high);
        assert_eq!((thinking, output), (None, None));

        let (thinking, output) =
            thinking_and_output_config("claude-opus-4-5", &request(true), high);
        assert_eq!(thinking, None);
        assert_eq!(output, Some(json!({"effort": "high"})));

        let (thinking, output) =
            thinking_and_output_config("claude-sonnet-4-6", &request(false), high);
        assert_eq!(thinking, Some(json!({"type": "adaptive"})));
        assert_eq!(output, Some(json!({"effort": "high"})));
    }

    #[test]
    fn turns_a_forced_tool_into_auto_while_thinking() {
        let named = ToolChoice::Tool("weather".into());
        assert_eq!(
            effective_tool_choice(&ToolChoice::Required, true),
            &ToolChoice::Auto
        );
        assert_eq!(effective_tool_choice(&named, true), &ToolChoice::Auto);
        assert_eq!(effective_tool_choice(&named, false), &named);
        assert_eq!(
            effective_tool_choice(&ToolChoice::None, true),
            &ToolChoice::None
        );
    }

    #[test]
    fn closes_every_object_and_drops_constraints_structured_output_rejects() {
        let schema = json!({
            "type": "object",
            "properties": {
                "score": {"type": "integer", "minimum": 0, "maximum": 10},
                "when": {"type": "string", "format": "date-time"},
                "slug": {"type": "string", "format": "slug", "maxLength": 20},
                "format": {"type": "string"},
                "tags": {"type": "array", "items": {"type": "object", "properties": {"name": {"type": "string", "minLength": 1}}}},
                "either": {"anyOf": [{"type": "object", "properties": {}}, {"type": "null"}]}
            },
            "required": ["score"]
        });
        assert_eq!(
            structured_output_schema(&schema),
            json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "score": {"type": "integer"},
                    "when": {"type": "string", "format": "date-time"},
                    "slug": {"type": "string"},
                    "format": {"type": "string"},
                    "tags": {"type": "array", "items": {"type": "object", "additionalProperties": false, "properties": {"name": {"type": "string"}}}},
                    "either": {"anyOf": [{"type": "object", "additionalProperties": false, "properties": {}}, {"type": "null"}]}
                },
                "required": ["score"]
            })
        );
    }

    #[test]
    fn sends_the_normalized_schema_as_the_output_format() {
        let request = ModelRequest {
            response_format: Some(JsonSchemaFormat {
                name: "verdict".into(),
                schema: json!({"type": "object", "properties": {"n": {"type": "number", "multipleOf": 2}}}),
            }),
            ..ModelRequest::default()
        };
        let (_, output) = thinking_and_output_config("claude-sonnet-4-6", &request, None);
        assert_eq!(
            output,
            Some(json!({"format": {"type": "json_schema", "schema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {"n": {"type": "number"}}
            }}}))
        );
    }
}
