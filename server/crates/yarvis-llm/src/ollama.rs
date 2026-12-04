//! Ollama's native `/api/chat`, which unlike its OpenAI-compatible endpoint
//! holds the output to a JSON schema. That matters for a small decision model.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::error::LlmError;
use crate::guarded::post_same_origin;
use crate::http::{HttpClient, json_body, read_json};
use crate::registry::DirectTarget;

/// A message in Ollama's native chat shape.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OllamaMessage {
    /// `system`, `user`, `assistant` or `tool`.
    pub role: String,
    pub content: String,
}

impl OllamaMessage {
    pub fn new(role: &str, content: impl Into<String>) -> Self {
        Self {
            role: role.to_string(),
            content: content.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct OllamaOptions {
    pub num_ctx: u32,
    pub num_predict: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
}

pub struct OllamaChatRequest<'a> {
    pub target: &'a DirectTarget,
    pub messages: &'a [OllamaMessage],
    /// The JSON schema the reply is held to.
    pub format: &'a Value,
    pub options: OllamaOptions,
    pub timeout: Duration,
    pub cancel: &'a CancellationToken,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OllamaChatReply {
    pub content: String,
    /// The reply stopped at `num_predict`, so it is likely incomplete.
    pub truncated: bool,
}

#[derive(Serialize)]
struct Body<'a> {
    model: &'a str,
    messages: &'a [OllamaMessage],
    format: &'a Value,
    stream: bool,
    options: OllamaOptions,
}

#[derive(Deserialize)]
struct Response {
    message: ResponseMessage,
    #[serde(default)]
    done_reason: Option<String>,
}

#[derive(Deserialize)]
struct ResponseMessage {
    content: String,
}

/// One non-streamed call. Errors on a non-2xx status or a reply that isn't
/// Ollama's shape; the content itself is left for the caller to parse.
pub async fn ollama_chat(
    http: &HttpClient,
    request: OllamaChatRequest<'_>,
) -> Result<OllamaChatReply, LlmError> {
    let body = json_body(&Body {
        model: &request.target.model,
        messages: request.messages,
        format: request.format,
        stream: false,
        options: request.options,
    })?;
    let url = &request.target.url;
    let response = post_same_origin(
        http,
        url,
        &request.target.headers,
        body,
        request.timeout,
        request.cancel,
    )
    .await?;
    let parsed: Response = read_json(response, url, request.cancel).await?;
    Ok(OllamaChatReply {
        content: parsed.message.content,
        truncated: parsed.done_reason.as_deref() == Some("length"),
    })
}
