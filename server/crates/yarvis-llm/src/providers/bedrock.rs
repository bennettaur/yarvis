//! AWS Bedrock's Converse API.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::sync::LazyLock;
use std::time::SystemTime;

use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use reqwest::header::HeaderMap;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use url::Url;

use super::anthropic::{default_max_tokens, effective_tool_choice, thinking_and_output_config};
use super::{ClaudeVersion, system_texts};
use crate::aws::{BedrockAuth, EventMessage, EventStreamDecoder, SignRequest, sign, uri_encode};
use crate::effort::ReasoningEffort;
use crate::error::{ApiError, LlmError};
use crate::http::{
    HttpClient, StreamDecoder, decode_stream, ended_early, header_map, parse_tool_input, post,
    read_json,
};
use crate::model::{LanguageModel, ModelStream};
use crate::types::{
    AssistantPart, FinishReason, Message, ModelEvent, ModelRequest, ModelResponse, ReasoningPart,
    ToolCall, ToolChoice, ToolOutput, Usage,
};

#[derive(Debug, Clone)]
pub struct BedrockConfig {
    pub http: HttpClient,
    pub region: String,
    /// Replaces `https://bedrock-runtime.<region>.amazonaws.com`, for tests
    /// and VPC endpoints.
    pub endpoint: Option<String>,
    /// `None` fails each call with a configuration error, so a missing
    /// credential surfaces where the user sees it.
    pub auth: Option<BedrockAuth>,
    pub model_id: String,
    pub effort: Option<ReasoningEffort>,
}

pub struct BedrockModel {
    config: BedrockConfig,
    converse_url: Url,
    stream_url: Url,
}

impl BedrockModel {
    pub fn new(config: BedrockConfig) -> Result<Self, LlmError> {
        // The region goes into the host name and the signature, so anything
        // but a region code could point the request somewhere else.
        let valid_region = !config.region.is_empty()
            && config
                .region
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if !valid_region {
            return Err(LlmError::Config(format!(
                "invalid AWS region: {:?}",
                config.region
            )));
        }
        let endpoint = config
            .endpoint
            .clone()
            .unwrap_or_else(|| format!("https://bedrock-runtime.{}.amazonaws.com", config.region));
        let base = format!(
            "{}/model/{}",
            endpoint.trim_end_matches('/'),
            uri_encode(&config.model_id)
        );
        let parse = |url: String| {
            Url::parse(&url).map_err(|_| LlmError::Config(format!("invalid Bedrock url: {url}")))
        };
        Ok(Self {
            converse_url: parse(format!("{base}/converse"))?,
            stream_url: parse(format!("{base}/converse-stream"))?,
            config,
        })
    }

    async fn send(
        &self,
        url: &Url,
        request: &ModelRequest,
        cancel: &CancellationToken,
    ) -> Result<reqwest::Response, LlmError> {
        let body = crate::http::json_body(&request_body(&self.config, request))?;
        let headers = self.auth_headers(url, &body)?;
        post(&self.config.http, url.as_str(), headers, body, cancel).await
    }

    fn auth_headers(&self, url: &Url, body: &[u8]) -> Result<HeaderMap, LlmError> {
        match &self.config.auth {
            None => Err(LlmError::Config(
                "AWS credentials not configured for Bedrock".into(),
            )),
            Some(BedrockAuth::ApiKey(key)) => {
                let bearer = format!("Bearer {key}");
                header_map([("authorization", bearer.as_str())])
            }
            Some(BedrockAuth::SigV4(credentials)) => {
                let host = match url.port() {
                    Some(port) => format!("{}:{port}", url.host_str().unwrap_or_default()),
                    None => url.host_str().unwrap_or_default().to_string(),
                };
                let signed = sign(
                    &SignRequest {
                        method: "POST",
                        host: &host,
                        path: url.path(),
                        body,
                        region: &self.config.region,
                        service: "bedrock",
                        time: SystemTime::now(),
                    },
                    credentials,
                );
                header_map(signed.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            }
        }
    }
}

impl LanguageModel for BedrockModel {
    fn provider(&self) -> &str {
        "amazon-bedrock"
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
            let response = self.send(&self.converse_url, request, cancel).await?;
            let parsed: Response = read_json(response, self.converse_url.as_str(), cancel).await?;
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
            let url = self.stream_url.as_str();
            let response = self.send(&self.stream_url, request, cancel).await?;
            Ok(decode_stream(
                response,
                StreamHandler::new(url),
                url,
                cancel,
            ))
        }
        .boxed()
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Body<'a> {
    messages: Vec<WireMessage<'a>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    system: Vec<Block<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    inference_config: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_config: Option<ToolConfig<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    additional_model_request_fields: Option<Value>,
}

#[derive(Serialize)]
struct WireMessage<'a> {
    role: &'static str,
    content: Vec<Block<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
enum Block<'a> {
    Text(&'a str),
    ReasoningContent(Reasoning<'a>),
    ToolUse {
        #[serde(rename = "toolUseId")]
        tool_use_id: &'a str,
        name: &'a str,
        input: Cow<'a, Value>,
    },
    ToolResult {
        #[serde(rename = "toolUseId")]
        tool_use_id: &'a str,
        content: [ResultContent<'a>; 1],
        #[serde(skip_serializing_if = "Option::is_none")]
        status: Option<&'static str>,
    },
    CachePoint {
        #[serde(rename = "type")]
        kind: &'static str,
    },
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
enum Reasoning<'a> {
    ReasoningText { text: &'a str, signature: &'a str },
    RedactedContent(&'a str),
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
enum ResultContent<'a> {
    Text(&'a str),
    Json(&'a Value),
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ToolConfig<'a> {
    tools: Vec<ToolEntry<'a>>,
    tool_choice: Value,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ToolEntry<'a> {
    tool_spec: ToolSpecWire<'a>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ToolSpecWire<'a> {
    name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<&'a str>,
    input_schema: InputSchema<'a>,
}

#[derive(Serialize)]
struct InputSchema<'a> {
    json: &'a Value,
}

const CACHE_POINT: Block<'static> = Block::CachePoint { kind: "default" };

/// The schema declared for a tool the history used that this step doesn't
/// offer.
static ANY_OBJECT: LazyLock<Value> = LazyLock::new(|| json!({"type": "object"}));

/// The names of the tools called earlier in the conversation, in first-use
/// order.
fn tools_in_history(messages: &[Message]) -> Vec<&str> {
    let mut names: Vec<&str> = Vec::new();
    for message in messages {
        let used: Vec<&str> = match message {
            Message::Assistant { content } => content
                .iter()
                .filter_map(|part| match part {
                    AssistantPart::ToolCall(call) => Some(call.name.as_str()),
                    _ => None,
                })
                .collect(),
            Message::Tool { content } => content.iter().map(|r| r.tool_name.as_str()).collect(),
            _ => Vec::new(),
        };
        for name in used {
            if !names.contains(&name) {
                names.push(name);
            }
        }
    }
    names
}

/// Bedrock rejects a conversation holding tool calls or results unless the
/// request declares tools, and it has no "none" choice. So tools are sent
/// whenever the step offers them or the history used them: the step's own
/// tools, or the history's with a bare schema. Without either they're left
/// out, which is how "none" is expressed.
fn tool_config<'a>(request: &'a ModelRequest, thinking: bool) -> Option<ToolConfig<'a>> {
    let history = tools_in_history(&request.messages);
    let offered = !request.tools.is_empty() && request.tool_choice != ToolChoice::None;
    if !offered && history.is_empty() {
        return None;
    }
    let tools: Vec<ToolEntry> = if request.tools.is_empty() {
        history
            .into_iter()
            .map(|name| ToolEntry {
                tool_spec: ToolSpecWire {
                    name,
                    description: None,
                    input_schema: InputSchema { json: &ANY_OBJECT },
                },
            })
            .collect()
    } else {
        request
            .tools
            .iter()
            .map(|t| ToolEntry {
                tool_spec: ToolSpecWire {
                    name: &t.name,
                    description: t.description.as_deref(),
                    input_schema: InputSchema {
                        json: &t.input_schema,
                    },
                },
            })
            .collect()
    };
    let choice = if offered {
        effective_tool_choice(&request.tool_choice, thinking)
    } else {
        &ToolChoice::Auto
    };
    Some(ToolConfig {
        tools,
        tool_choice: match choice {
            ToolChoice::Required => json!({"any": {}}),
            ToolChoice::Tool(name) => json!({"tool": {"name": name}}),
            ToolChoice::Auto | ToolChoice::None => json!({"auto": {}}),
        },
    })
}

fn request_body<'a>(config: &'a BedrockConfig, request: &'a ModelRequest) -> Body<'a> {
    let mut system: Vec<Block> = system_texts(request).map(Block::Text).collect();
    let mut messages: Vec<WireMessage> = Vec::with_capacity(request.messages.len());
    for message in request.messages.iter() {
        let (role, blocks): (&'static str, Vec<Block>) = match message {
            Message::System { .. } => continue,
            Message::User { content } => ("user", vec![Block::Text(content)]),
            Message::Assistant { content } => (
                "assistant",
                content
                    .iter()
                    .filter_map(|part| match part {
                        AssistantPart::Text { text } if !text.is_empty() => Some(Block::Text(text)),
                        AssistantPart::Text { .. } => None,
                        AssistantPart::Reasoning(ReasoningPart {
                            redacted: Some(data),
                            ..
                        }) => Some(Block::ReasoningContent(Reasoning::RedactedContent(data))),
                        AssistantPart::Reasoning(ReasoningPart {
                            text,
                            signature: Some(signature),
                            ..
                        }) => Some(Block::ReasoningContent(Reasoning::ReasoningText {
                            text,
                            signature,
                        })),
                        AssistantPart::Reasoning(_) => None,
                        AssistantPart::ToolCall(call) => Some(Block::ToolUse {
                            tool_use_id: &call.id,
                            name: &call.name,
                            input: if call.input.is_object() {
                                Cow::Borrowed(&call.input)
                            } else {
                                Cow::Owned(json!({}))
                            },
                        }),
                    })
                    .collect(),
            ),
            Message::Tool { content } => (
                "user",
                content
                    .iter()
                    .map(|result| Block::ToolResult {
                        tool_use_id: &result.tool_call_id,
                        content: [match &result.output {
                            ToolOutput::Text(text) | ToolOutput::ErrorText(text) => {
                                ResultContent::Text(text)
                            }
                            ToolOutput::Json(value) | ToolOutput::ErrorJson(value) => {
                                ResultContent::Json(value)
                            }
                        }],
                        status: result.output.is_error().then_some("error"),
                    })
                    .collect(),
            ),
        };
        if blocks.is_empty() {
            continue;
        }
        match messages.last_mut() {
            Some(last) if last.role == role => last.content.extend(blocks),
            _ => messages.push(WireMessage {
                role,
                content: blocks,
            }),
        }
    }
    if request.prompt_cache && takes_cache_points(&config.model_id) {
        if !system.is_empty() {
            system.push(CACHE_POINT);
        }
        if let Some(last) = messages.last_mut() {
            last.content.push(CACHE_POINT);
        }
    }
    // Claude's thinking and output fields pass through to the model as they
    // are on Anthropic's own API. Another vendor's model would reject them.
    let claude = is_claude(&config.model_id);
    let (thinking, output_config) = if claude {
        thinking_and_output_config(&config.model_id, request, request.effort.or(config.effort))
    } else {
        (None, None)
    };
    let mut additional = serde_json::Map::new();
    if let Some(thinking) = &thinking {
        additional.insert("thinking".into(), thinking.clone());
    }
    if let Some(output_config) = output_config {
        additional.insert("output_config".into(), output_config);
    }
    let mut inference = serde_json::Map::new();
    // Bedrock's own default for Claude is far below what a long answer
    // needs. Other models keep theirs, since their caps differ widely.
    let max_tokens = request
        .max_output_tokens
        .or_else(|| claude.then(|| default_max_tokens(&config.model_id)));
    if let Some(max) = max_tokens {
        inference.insert("maxTokens".into(), json!(max));
    }
    if let Some(temperature) = request.temperature.filter(|_| thinking.is_none()) {
        inference.insert("temperature".into(), json!(temperature));
    }
    Body {
        messages,
        system,
        inference_config: (!inference.is_empty()).then_some(Value::Object(inference)),
        tool_config: tool_config(request, thinking.is_some()),
        additional_model_request_fields: (!additional.is_empty())
            .then_some(Value::Object(additional)),
    }
}

/// Converse takes cache points only on some models, so they go only to Claude 4
/// and later: Claude 3 ids don't parse.
fn takes_cache_points(model_id: &str) -> bool {
    ClaudeVersion::parse(model_id).is_some()
}

fn is_claude(model_id: &str) -> bool {
    model_id.contains("anthropic.") || model_id.contains("claude-")
}

fn finish_reason(stop_reason: Option<&str>) -> FinishReason {
    match stop_reason {
        Some("end_turn" | "stop_sequence") => FinishReason::Stop,
        Some("max_tokens" | "model_context_window_exceeded") => FinishReason::Length,
        Some("tool_use") => FinishReason::ToolCalls,
        Some("guardrail_intervened" | "content_filtered") => FinishReason::ContentFilter,
        _ => FinishReason::Other,
    }
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct WireUsage {
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
    #[serde(default)]
    cache_read_input_tokens: u64,
    #[serde(default)]
    cache_write_input_tokens: u64,
}

impl From<WireUsage> for Usage {
    /// Bedrock's `inputTokens` leaves out cached tokens; ours includes them.
    fn from(usage: WireUsage) -> Self {
        Usage {
            input_tokens: usage.input_tokens
                + usage.cache_read_input_tokens
                + usage.cache_write_input_tokens,
            output_tokens: usage.output_tokens,
            reasoning_tokens: 0,
            cache_read_tokens: usage.cache_read_input_tokens,
            cache_write_tokens: usage.cache_write_input_tokens,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Response {
    output: Output,
    stop_reason: Option<String>,
    #[serde(default)]
    usage: WireUsage,
}

#[derive(Deserialize)]
struct Output {
    message: OutputMessage,
}

#[derive(Deserialize)]
struct OutputMessage {
    #[serde(default)]
    content: Vec<Value>,
}

impl Response {
    fn into_model_response(self) -> ModelResponse {
        let content = self
            .output
            .message
            .content
            .into_iter()
            .filter_map(|block| {
                if let Some(text) = block.get("text").and_then(Value::as_str) {
                    return Some(AssistantPart::Text {
                        text: text.to_string(),
                    });
                }
                if let Some(tool) = block.get("toolUse") {
                    let field = |n: &str| {
                        tool.get(n)
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string()
                    };
                    return Some(AssistantPart::ToolCall(ToolCall {
                        id: field("toolUseId"),
                        name: field("name"),
                        input: tool.get("input").cloned().unwrap_or_else(|| json!({})),
                        signature: None,
                        item_id: None,
                    }));
                }
                let reasoning = block.get("reasoningContent")?;
                let text_of = |v: Option<&Value>, n: &str| {
                    v.and_then(|v| v.get(n))
                        .and_then(Value::as_str)
                        .map(str::to_string)
                };
                let reasoning_text = reasoning.get("reasoningText");
                Some(AssistantPart::Reasoning(ReasoningPart {
                    text: text_of(reasoning_text, "text").unwrap_or_default(),
                    signature: text_of(reasoning_text, "signature"),
                    redacted: text_of(Some(reasoning), "redactedContent"),
                    ..ReasoningPart::default()
                }))
            })
            .collect();
        ModelResponse {
            content,
            finish_reason: finish_reason(self.stop_reason.as_deref()),
            usage: self.usage.into(),
        }
    }
}

enum OpenBlock {
    Text,
    Reasoning {
        signature: Option<String>,
        redacted: Option<String>,
    },
    Tool {
        id: String,
        name: String,
        json: String,
    },
}

struct StreamHandler {
    url: String,
    decoder: EventStreamDecoder,
    messages: Vec<EventMessage>,
    blocks: Vec<Option<OpenBlock>>,
    stop_reason: Option<String>,
    usage: Usage,
    stopped: bool,
    finished: bool,
}

impl StreamHandler {
    fn new(url: &str) -> Self {
        Self {
            url: url.to_string(),
            decoder: EventStreamDecoder::default(),
            messages: Vec::new(),
            blocks: Vec::new(),
            stop_reason: None,
            usage: Usage::default(),
            stopped: false,
            finished: false,
        }
    }

    fn slot(&mut self, index: usize) -> &mut Option<OpenBlock> {
        if self.blocks.len() <= index {
            self.blocks.resize_with(index + 1, || None);
        }
        &mut self.blocks[index]
    }

    fn finish(&mut self, out: &mut VecDeque<Result<ModelEvent, LlmError>>) {
        if !self.finished {
            self.finished = true;
            out.push_back(Ok(ModelEvent::Finish {
                finish_reason: finish_reason(self.stop_reason.as_deref()),
                usage: self.usage,
            }));
        }
    }

    fn message(
        &mut self,
        message: EventMessage,
        out: &mut VecDeque<Result<ModelEvent, LlmError>>,
    ) -> Result<(), LlmError> {
        if message.is_exception {
            // Exception types are camelCase and error codes are not always, so
            // case is ignored.
            let status = match message.event_type.to_ascii_lowercase().as_str() {
                "throttlingexception" => Some(429),
                "serviceunavailableexception" => Some(503),
                "internalserverexception" | "modelstreamerrorexception" => Some(500),
                "validationexception" => Some(400),
                _ => None,
            };
            // An exception says what went wrong in its JSON payload; an error
            // message says it in a header, and its payload may be empty.
            let payload: Option<Value> = serde_json::from_slice(&message.payload).ok();
            let text = message
                .error_message
                .clone()
                .or_else(|| {
                    payload
                        .as_ref()?
                        .get("message")?
                        .as_str()
                        .map(str::to_string)
                })
                .unwrap_or_else(|| "Bedrock stream error".into());
            return Err(LlmError::Api(ApiError {
                message: text,
                status,
                url: Some(self.url.clone()),
                body: Some(String::from_utf8_lossy(&message.payload).into_owned()),
                error_type: Some(message.event_type),
                ..ApiError::default()
            }));
        }
        let payload: Value = serde_json::from_slice(&message.payload).map_err(|e| {
            LlmError::invalid_response(format!("unexpected Bedrock stream event: {e}"))
        })?;
        let index = payload
            .get("contentBlockIndex")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize;
        let string = |v: &Value, n: &str| v.get(n).and_then(Value::as_str).map(str::to_string);
        match message.event_type.as_str() {
            "contentBlockStart" => {
                if let Some(tool) = payload.get("start").and_then(|s| s.get("toolUse")) {
                    *self.slot(index) = Some(OpenBlock::Tool {
                        id: string(tool, "toolUseId").unwrap_or_default(),
                        name: string(tool, "name").unwrap_or_default(),
                        json: String::new(),
                    });
                }
            }
            "contentBlockDelta" => {
                let Some(delta) = payload.get("delta") else {
                    return Ok(());
                };
                if let Some(text) = string(delta, "text") {
                    *self.slot(index) = Some(OpenBlock::Text);
                    out.push_back(Ok(ModelEvent::TextDelta(text)));
                } else if let Some(tool) = delta.get("toolUse") {
                    if let Some(Some(OpenBlock::Tool { json, .. })) = self.blocks.get_mut(index) {
                        json.push_str(tool.get("input").and_then(Value::as_str).unwrap_or(""));
                    }
                } else if let Some(reasoning) = delta.get("reasoningContent") {
                    let slot = self.slot(index);
                    if !matches!(slot, Some(OpenBlock::Reasoning { .. })) {
                        *slot = Some(OpenBlock::Reasoning {
                            signature: None,
                            redacted: None,
                        });
                    }
                    let Some(OpenBlock::Reasoning {
                        signature,
                        redacted,
                    }) = slot
                    else {
                        unreachable!()
                    };
                    if let Some(sig) = string(reasoning, "signature") {
                        *signature = Some(sig);
                    }
                    if let Some(data) = string(reasoning, "redactedContent") {
                        *redacted = Some(data);
                    }
                    if let Some(text) = string(reasoning, "text") {
                        out.push_back(Ok(ModelEvent::ReasoningDelta(text)));
                    }
                }
            }
            "contentBlockStop" => match self.slot(index).take() {
                Some(OpenBlock::Reasoning {
                    signature,
                    redacted,
                }) => out.push_back(Ok(ModelEvent::ReasoningEnd(ReasoningPart {
                    signature,
                    redacted,
                    ..ReasoningPart::default()
                }))),
                Some(OpenBlock::Tool { id, name, json }) => {
                    out.push_back(Ok(ModelEvent::ToolCall(ToolCall {
                        id,
                        name,
                        input: parse_tool_input(&json),
                        signature: None,
                        item_id: None,
                    })))
                }
                Some(OpenBlock::Text) | None => {}
            },
            "messageStop" => {
                self.stopped = true;
                self.stop_reason = string(&payload, "stopReason");
            }
            "metadata" => {
                if let Some(usage) = payload.get("usage") {
                    self.usage = serde_json::from_value::<WireUsage>(usage.clone())
                        .unwrap_or_default()
                        .into();
                }
                if self.stopped {
                    self.finish(out);
                }
            }
            _ => {}
        }
        Ok(())
    }
}

impl StreamDecoder for StreamHandler {
    fn feed(&mut self, chunk: &[u8], out: &mut VecDeque<Result<ModelEvent, LlmError>>) {
        if let Err(message) = self.decoder.feed(chunk, &mut self.messages) {
            out.push_back(Err(LlmError::invalid_response(message)));
            return;
        }
        let messages = std::mem::take(&mut self.messages);
        for message in messages {
            if let Err(e) = self.message(message, out) {
                out.push_back(Err(e));
                return;
            }
        }
    }

    fn end(&mut self, out: &mut VecDeque<Result<ModelEvent, LlmError>>) {
        if self.finished {
            return;
        }
        // The usage metadata is optional; the stop is not.
        if self.stopped && !self.decoder.has_partial() {
            self.finish(out);
        } else {
            out.push_back(Err(ended_early(&self.url)));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::http::default_http_client;
    use crate::types::{ToolResultPart, ToolSpec};

    fn config(model_id: &str) -> BedrockConfig {
        BedrockConfig {
            http: default_http_client(),
            region: "us-east-1".into(),
            endpoint: None,
            auth: None,
            model_id: model_id.into(),
            effort: None,
        }
    }

    fn body(model_id: &str, request: &ModelRequest) -> Value {
        serde_json::to_value(request_body(&config(model_id), request)).unwrap()
    }

    fn weather() -> ToolSpec {
        ToolSpec {
            name: "weather".into(),
            description: None,
            input_schema: json!({"type": "object", "properties": {"city": {"type": "string"}}}),
        }
    }

    /// A conversation that already called `weather` once.
    fn after_a_tool_call() -> ModelRequest {
        ModelRequest {
            messages: Arc::new(vec![
                Message::user("Weather?"),
                Message::Assistant {
                    content: vec![AssistantPart::ToolCall(ToolCall {
                        id: "t1".into(),
                        name: "weather".into(),
                        input: json!({}),
                        signature: None,
                        item_id: None,
                    })],
                },
                Message::Tool {
                    content: vec![ToolResultPart {
                        tool_call_id: "t1".into(),
                        tool_name: "weather".into(),
                        output: ToolOutput::Text("Sunny".into()),
                    }],
                },
            ]),
            ..ModelRequest::default()
        }
    }

    #[test]
    fn refuses_a_region_that_isnt_a_region_code() {
        for region in ["", "us-east-1.evil.com", "us-east-1/x", "US-EAST-1"] {
            let config = BedrockConfig {
                region: region.into(),
                ..config("anthropic.claude-sonnet-4-6")
            };
            assert!(
                matches!(BedrockModel::new(config), Err(LlmError::Config(_))),
                "{region}"
            );
        }
        assert!(BedrockModel::new(config("anthropic.claude-sonnet-4-6")).is_ok());
    }

    #[test]
    fn declares_the_historys_tools_when_the_step_offers_none() {
        let sent = body("anthropic.claude-sonnet-4-6", &after_a_tool_call());
        assert_eq!(
            sent["toolConfig"],
            json!({
                "tools": [{"toolSpec": {"name": "weather", "inputSchema": {"json": {"type": "object"}}}}],
                "toolChoice": {"auto": {}}
            })
        );
    }

    #[test]
    fn keeps_the_tools_on_a_none_choice_when_the_history_used_them() {
        let request = ModelRequest {
            tools: vec![weather()],
            tool_choice: ToolChoice::None,
            ..after_a_tool_call()
        };
        let sent = body("anthropic.claude-sonnet-4-6", &request);
        assert_eq!(sent["toolConfig"]["toolChoice"], json!({"auto": {}}));
        assert_eq!(
            sent["toolConfig"]["tools"][0]["toolSpec"]["name"],
            "weather"
        );
    }

    #[test]
    fn leaves_tools_out_on_a_none_choice_with_no_tool_history() {
        let request = ModelRequest {
            messages: Arc::new(vec![Message::user("Hi")]),
            tools: vec![weather()],
            tool_choice: ToolChoice::None,
            ..ModelRequest::default()
        };
        assert!(
            body("anthropic.claude-sonnet-4-6", &request)
                .get("toolConfig")
                .is_none()
        );
    }

    #[test]
    fn turns_a_forced_tool_into_auto_while_thinking() {
        let request = ModelRequest {
            messages: Arc::new(vec![Message::user("Hi")]),
            tools: vec![weather()],
            tool_choice: ToolChoice::Required,
            show_reasoning: true,
            ..ModelRequest::default()
        };
        let sent = body("us.anthropic.claude-opus-4-7", &request);
        assert_eq!(sent["toolConfig"]["toolChoice"], json!({"auto": {}}));
        assert!(sent["additionalModelRequestFields"]["thinking"].is_object());
    }

    #[test]
    fn marks_the_system_prompt_and_the_last_message_for_caching_on_claude() {
        let request = ModelRequest {
            system: Some("Be brief.".into()),
            tools: vec![weather()],
            prompt_cache: true,
            ..after_a_tool_call()
        };
        let point = json!({"cachePoint": {"type": "default"}});
        let sent = body("us.anthropic.claude-sonnet-4-6", &request);
        assert_eq!(sent["system"], json!([{"text": "Be brief."}, point]));
        let messages = sent["messages"].as_array().unwrap();
        assert_eq!(messages[2]["content"][1], point);
        assert_eq!(sent.to_string().matches("cachePoint").count(), 2);
    }

    #[test]
    fn sends_no_cache_points_to_a_model_not_known_to_take_them() {
        let request = ModelRequest {
            system: Some("Be brief.".into()),
            prompt_cache: true,
            ..after_a_tool_call()
        };
        for model in [
            "amazon.nova-pro-v1:0",
            "meta.llama3-3-70b-instruct-v1:0",
            "anthropic.claude-3-haiku-20240307-v1:0",
        ] {
            let sent = body(model, &request).to_string();
            assert!(!sent.contains("cachePoint"), "{model}: {sent}");
        }
    }

    #[test]
    fn sends_claude_a_default_output_cap() {
        let request = ModelRequest {
            messages: Arc::new(vec![Message::user("Hi")]),
            ..ModelRequest::default()
        };
        let sent = body("us.anthropic.claude-opus-4-20250514-v1:0", &request);
        assert_eq!(sent["inferenceConfig"]["maxTokens"], 32_000);
    }

    #[test]
    fn sends_another_vendors_model_no_claude_fields_or_default_cap() {
        let request = ModelRequest {
            messages: Arc::new(vec![Message::user("Hi")]),
            show_reasoning: true,
            effort: Some(ReasoningEffort::High),
            response_format: Some(crate::types::JsonSchemaFormat {
                name: "x".into(),
                schema: json!({"type": "object"}),
            }),
            ..ModelRequest::default()
        };
        let sent = body("amazon.nova-pro-v1:0", &request);
        assert!(sent.get("additionalModelRequestFields").is_none(), "{sent}");
        assert!(sent.get("inferenceConfig").is_none(), "{sent}");
    }
}
