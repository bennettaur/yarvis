//! Google's Gemini API (`generateContent`).

use std::borrow::Cow;
use std::sync::atomic::{AtomicU64, Ordering};

use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use reqwest::header::HeaderMap;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::{ClientConfig, system_texts};
use crate::effort::ReasoningEffort;
use crate::error::{ApiError, LlmError};
use crate::http::{
    Sse, SseEvent, SseHandler, decode_stream, ended_early, error_fields, parse_data, post,
    read_json,
};
use crate::model::{LanguageModel, ModelStream};
use crate::types::{
    AssistantPart, ContentBuilder, FinishReason, Message, ModelEvent, ModelRequest, ModelResponse,
    ReasoningPart, ToolCall, ToolChoice, ToolOutput, Usage,
};

pub const DEFAULT_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta";

pub struct GeminiModel {
    config: ClientConfig,
    generate_url: String,
    stream_url: String,
    headers: HeaderMap,
}

impl GeminiModel {
    pub fn new(config: ClientConfig) -> Result<Self, LlmError> {
        let api_key = config.api_key.clone().unwrap_or_default();
        let headers = config
            .header_map((!api_key.is_empty()).then_some(("x-goog-api-key", api_key.as_str())))?;
        let model_path = model_path(&config.model_id);
        Ok(Self {
            generate_url: config.url(&format!("/{model_path}:generateContent")),
            stream_url: config.url(&format!("/{model_path}:streamGenerateContent?alt=sse")),
            headers,
            config,
        })
    }

    fn body(&self, request: &ModelRequest) -> Result<bytes::Bytes, LlmError> {
        crate::http::json_body(&request_body(&self.config, request))
    }
}

/// `models/<id>`, unless the id already names its collection (`tunedModels/…`).
pub(crate) fn model_path(model_id: &str) -> Cow<'_, str> {
    if model_id.contains('/') {
        Cow::Borrowed(model_id)
    } else {
        Cow::Owned(format!("models/{model_id}"))
    }
}

impl LanguageModel for GeminiModel {
    fn provider(&self) -> &str {
        "google.generative-ai"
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
            let body = self.body(request)?;
            let url = &self.generate_url;
            let response = post(&self.config.http, url, self.headers.clone(), body, cancel).await?;
            let parsed: Response = read_json(response, url, cancel).await?;
            let mut builder = ResponseBuilder::default();
            let mut content = ContentBuilder::default();
            builder.apply(parsed, &mut |event| content.push(&event))?;
            Ok(ModelResponse {
                content: content.content,
                finish_reason: builder.finish_reason(),
                usage: builder.usage,
            })
        }
        .boxed()
    }

    fn stream<'a>(
        &'a self,
        request: &'a ModelRequest,
        cancel: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<ModelStream, LlmError>> {
        async move {
            let body = self.body(request)?;
            let url = &self.stream_url;
            let response = post(&self.config.http, url, self.headers.clone(), body, cancel).await?;
            Ok(decode_stream(
                response,
                Sse::new(StreamHandler {
                    url: url.clone(),
                    builder: ResponseBuilder::default(),
                    saw_chunk: false,
                }),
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
    #[serde(skip_serializing_if = "Option::is_none")]
    system_instruction: Option<Content<'a>>,
    contents: Vec<Content<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<[Tools<'a>; 1]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_config: Option<Value>,
    generation_config: GenerationConfig<'a>,
}

#[derive(Serialize)]
struct Content<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    role: Option<&'static str>,
    parts: Vec<Part<'a>>,
}

#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
struct Part<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thought: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thought_signature: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    function_call: Option<FunctionCall<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    function_response: Option<FunctionResponse<'a>>,
}

#[derive(Serialize)]
struct FunctionCall<'a> {
    name: &'a str,
    args: Cow<'a, Value>,
}

#[derive(Serialize)]
struct FunctionResponse<'a> {
    /// The id Gemini gave the call, so it can pair the two. A call it sent
    /// without one got an id of ours, which Gemini wouldn't recognize.
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<&'a str>,
    name: &'a str,
    response: FunctionResult<'a>,
}

#[derive(Serialize)]
struct FunctionResult<'a> {
    name: &'a str,
    content: ResultContent<'a>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum ResultContent<'a> {
    Text(&'a str),
    Json(&'a Value),
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Tools<'a> {
    function_declarations: Vec<FunctionDeclaration<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FunctionDeclaration<'a> {
    name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<&'a str>,
    parameters_json_schema: &'a Value,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GenerationConfig<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    max_output_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking_config: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    response_mime_type: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    response_json_schema: Option<&'a Value>,
}

/// Gemini's thinking levels have no `xhigh`.
fn thinking_level(effort: ReasoningEffort) -> &'static str {
    match effort {
        ReasoningEffort::Minimal => "minimal",
        ReasoningEffort::Low => "low",
        ReasoningEffort::Medium => "medium",
        ReasoningEffort::High | ReasoningEffort::Xhigh => "high",
    }
}

fn request_body<'a>(config: &'a ClientConfig, request: &'a ModelRequest) -> Body<'a> {
    let system_parts: Vec<Part> = system_texts(request)
        .map(|text| Part {
            text: Some(text),
            ..Part::default()
        })
        .collect();
    let mut contents: Vec<Content> = Vec::with_capacity(request.messages.len());
    for message in request.messages.iter() {
        let (role, parts): (&'static str, Vec<Part>) = match message {
            Message::System { .. } => continue,
            Message::User { content } => (
                "user",
                vec![Part {
                    text: Some(content),
                    ..Part::default()
                }],
            ),
            Message::Assistant { content } => (
                "model",
                content
                    .iter()
                    .filter_map(|part| match part {
                        AssistantPart::Text { text } if !text.is_empty() => Some(Part {
                            text: Some(text),
                            ..Part::default()
                        }),
                        AssistantPart::Text { .. } => None,
                        // Only Gemini's own thoughts carry a signature it accepts.
                        AssistantPart::Reasoning(ReasoningPart {
                            text,
                            signature: Some(signature),
                            item_id: None,
                            encrypted_content: None,
                            redacted: None,
                        }) => Some(Part {
                            text: Some(text),
                            thought: Some(true),
                            thought_signature: Some(signature),
                            ..Part::default()
                        }),
                        AssistantPart::Reasoning(_) => None,
                        AssistantPart::ToolCall(call) => Some(Part {
                            function_call: Some(FunctionCall {
                                name: &call.name,
                                args: if call.input.is_object() {
                                    Cow::Borrowed(&call.input)
                                } else {
                                    Cow::Owned(json!({}))
                                },
                            }),
                            thought_signature: call.signature.as_deref(),
                            ..Part::default()
                        }),
                    })
                    .collect(),
            ),
            Message::Tool { content } => (
                "user",
                content
                    .iter()
                    .map(|result| Part {
                        function_response: Some(FunctionResponse {
                            id: (!result.tool_call_id.starts_with(GENERATED_ID_PREFIX))
                                .then_some(result.tool_call_id.as_str()),
                            name: &result.tool_name,
                            response: FunctionResult {
                                name: &result.tool_name,
                                content: match &result.output {
                                    ToolOutput::Text(text) | ToolOutput::ErrorText(text) => {
                                        ResultContent::Text(text)
                                    }
                                    ToolOutput::Json(value) | ToolOutput::ErrorJson(value) => {
                                        ResultContent::Json(value)
                                    }
                                },
                            },
                        }),
                        ..Part::default()
                    })
                    .collect(),
            ),
        };
        if parts.is_empty() {
            continue;
        }
        match contents.last_mut() {
            Some(last) if last.role == Some(role) => last.parts.extend(parts),
            _ => contents.push(Content {
                role: Some(role),
                parts,
            }),
        }
    }
    let tools = (!request.tools.is_empty()).then(|| {
        [Tools {
            function_declarations: request
                .tools
                .iter()
                .map(|t| FunctionDeclaration {
                    name: &t.name,
                    description: t.description.as_deref(),
                    parameters_json_schema: &t.input_schema,
                })
                .collect(),
        }]
    });
    let tool_config = tools.as_ref().map(|_| {
        let config = match &request.tool_choice {
            ToolChoice::Auto => json!({"mode": "AUTO"}),
            ToolChoice::None => json!({"mode": "NONE"}),
            ToolChoice::Required => json!({"mode": "ANY"}),
            ToolChoice::Tool(name) => json!({"mode": "ANY", "allowedFunctionNames": [name]}),
        };
        json!({ "functionCallingConfig": config })
    });
    let effort = config.effort_for(request);
    let mut thinking = serde_json::Map::new();
    if request.show_reasoning {
        thinking.insert("includeThoughts".into(), json!(true));
    }
    if let Some(effort) = effort {
        thinking.insert("thinkingLevel".into(), json!(thinking_level(effort)));
    }
    Body {
        system_instruction: (!system_parts.is_empty()).then_some(Content {
            role: None,
            parts: system_parts,
        }),
        contents,
        tools,
        tool_config,
        generation_config: GenerationConfig {
            max_output_tokens: request.max_output_tokens,
            temperature: request.temperature,
            thinking_config: (!thinking.is_empty()).then_some(Value::Object(thinking)),
            response_mime_type: request.response_format.as_ref().map(|_| "application/json"),
            response_json_schema: request.response_format.as_ref().map(|f| &f.schema),
        },
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Response {
    #[serde(default)]
    candidates: Vec<Candidate>,
    #[serde(default)]
    usage_metadata: Option<UsageMetadata>,
    #[serde(default)]
    prompt_feedback: Option<PromptFeedback>,
    /// A stream that fails partway sends this in place of an answer.
    #[serde(default)]
    error: Option<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PromptFeedback {
    #[serde(default)]
    block_reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Candidate {
    #[serde(default)]
    content: Option<CandidateContent>,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct CandidateContent {
    #[serde(default)]
    parts: Vec<ResponsePart>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResponsePart {
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    thought: Option<bool>,
    #[serde(default)]
    thought_signature: Option<String>,
    #[serde(default)]
    function_call: Option<ResponseFunctionCall>,
}

#[derive(Deserialize)]
struct ResponseFunctionCall {
    #[serde(default)]
    id: Option<String>,
    name: String,
    #[serde(default)]
    args: Option<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UsageMetadata {
    #[serde(default)]
    prompt_token_count: u64,
    #[serde(default)]
    candidates_token_count: u64,
    #[serde(default)]
    thoughts_token_count: u64,
    #[serde(default)]
    cached_content_token_count: u64,
}

/// Gemini doesn't always name its function calls, and the tool loop needs a
/// unique id to pair each result with its call.
static NEXT_CALL_ID: AtomicU64 = AtomicU64::new(0);
/// Starts each id this client makes up, telling them from Gemini's own.
const GENERATED_ID_PREFIX: &str = "gemini-call-";

/// Turns response chunks into events. The non-streamed answer is one chunk.
#[derive(Default)]
struct ResponseBuilder {
    finish_reason: Option<String>,
    blocked: bool,
    has_calls: bool,
    usage: Usage,
}

impl ResponseBuilder {
    fn apply(
        &mut self,
        response: Response,
        emit: &mut impl FnMut(ModelEvent),
    ) -> Result<(), LlmError> {
        if let Some(meta) = response.usage_metadata {
            self.usage = Usage {
                input_tokens: meta.prompt_token_count,
                output_tokens: meta.candidates_token_count + meta.thoughts_token_count,
                reasoning_tokens: meta.thoughts_token_count,
                cache_read_tokens: meta.cached_content_token_count,
                cache_write_tokens: 0,
            };
        }
        if response
            .prompt_feedback
            .and_then(|f| f.block_reason)
            .is_some()
        {
            self.blocked = true;
        }
        let Some(candidate) = response.candidates.into_iter().next() else {
            return Ok(());
        };
        for part in candidate.content.map(|c| c.parts).unwrap_or_default() {
            if let Some(call) = part.function_call {
                self.has_calls = true;
                let id = call.id.unwrap_or_else(|| {
                    format!(
                        "{GENERATED_ID_PREFIX}{}",
                        NEXT_CALL_ID.fetch_add(1, Ordering::Relaxed)
                    )
                });
                emit(ModelEvent::ToolCall(ToolCall {
                    id,
                    name: call.name,
                    input: call.args.unwrap_or_else(|| json!({})),
                    signature: part.thought_signature,
                    item_id: None,
                }));
            } else if part.thought == Some(true) {
                // A thought streams over several parts; the signature, when
                // there is one, comes on its last.
                if let Some(text) = part.text.filter(|t| !t.is_empty()) {
                    emit(ModelEvent::ReasoningDelta(text));
                }
                if part.thought_signature.is_some() {
                    emit(ModelEvent::ReasoningEnd(ReasoningPart {
                        signature: part.thought_signature,
                        ..ReasoningPart::default()
                    }));
                }
            } else if let Some(text) = part.text.filter(|t| !t.is_empty()) {
                emit(ModelEvent::TextDelta(text));
            }
        }
        if candidate.finish_reason.is_some() {
            self.finish_reason = candidate.finish_reason;
        }
        Ok(())
    }

    fn finish_reason(&self) -> FinishReason {
        if self.blocked {
            return FinishReason::ContentFilter;
        }
        match self.finish_reason.as_deref() {
            Some("STOP") if self.has_calls => FinishReason::ToolCalls,
            Some("STOP") => FinishReason::Stop,
            Some("MAX_TOKENS") => FinishReason::Length,
            Some(
                "SAFETY" | "RECITATION" | "BLOCKLIST" | "PROHIBITED_CONTENT" | "SPII"
                | "IMAGE_SAFETY",
            ) => FinishReason::ContentFilter,
            Some("MALFORMED_FUNCTION_CALL") => FinishReason::Error,
            None if self.has_calls => FinishReason::ToolCalls,
            _ => FinishReason::Other,
        }
    }
}

struct StreamHandler {
    url: String,
    builder: ResponseBuilder,
    saw_chunk: bool,
}

impl SseHandler for StreamHandler {
    fn event(&mut self, event: SseEvent, out: &mut Vec<ModelEvent>) -> Result<(), LlmError> {
        let mut chunk: Response = parse_data(&event.data)?;
        if let Some(error) = chunk.error.take() {
            let (message, error_type) = error_fields(&json!({ "error": error }));
            return Err(LlmError::Api(ApiError {
                message: message.unwrap_or_else(|| "stream error".into()),
                error_type,
                url: Some(self.url.clone()),
                body: Some(event.data),
                ..ApiError::default()
            }));
        }
        self.saw_chunk = true;
        self.builder.apply(chunk, &mut |event| out.push(event))
    }

    fn end(&mut self, out: &mut Vec<ModelEvent>) -> Result<(), LlmError> {
        if !self.saw_chunk || (self.builder.finish_reason.is_none() && !self.builder.blocked) {
            return Err(ended_early(&self.url));
        }
        out.push(ModelEvent::Finish {
            finish_reason: self.builder.finish_reason(),
            usage: self.builder.usage,
        });
        Ok(())
    }
}
