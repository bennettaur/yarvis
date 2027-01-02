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
    /// The calls an `assistant` message made, so a transcript replayed from
    /// a tool loop keeps them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<OllamaToolCall>>,
    /// The tool a `tool` message answers for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
}

impl OllamaMessage {
    pub fn new(role: &str, content: impl Into<String>) -> Self {
        Self {
            role: role.to_string(),
            content: content.into(),
            tool_calls: None,
            tool_name: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OllamaToolCall {
    pub function: OllamaFunctionCall,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OllamaFunctionCall {
    pub name: String,
    /// Ollama takes only an object here.
    pub arguments: serde_json::Map<String, Value>,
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
    let scrub = |e| request.target.saved_values().scrub_error(e);
    let response = post_same_origin(
        http,
        url,
        &request.target.headers,
        body,
        request.timeout,
        request.cancel,
    )
    .await
    .map_err(scrub)?;
    let parsed: Response = read_json(response, url, request.cancel)
        .await
        .map_err(scrub)?;
    Ok(OllamaChatReply {
        content: parsed.message.content,
        truncated: parsed.done_reason.as_deref() == Some("length"),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_plain_message_sends_only_its_role_and_content() {
        assert_eq!(
            serde_json::to_value(OllamaMessage::new("user", "hi")).unwrap(),
            json!({ "role": "user", "content": "hi" })
        );
    }

    #[test]
    fn tool_calls_and_tool_results_keep_ollamas_shape() {
        let call = OllamaMessage {
            tool_calls: Some(vec![OllamaToolCall {
                function: OllamaFunctionCall {
                    name: "read_file".into(),
                    arguments: json!({ "path": "a.ts" }).as_object().unwrap().clone(),
                },
            }]),
            ..OllamaMessage::new("assistant", "")
        };
        assert_eq!(
            serde_json::to_value(&call).unwrap(),
            json!({
                "role": "assistant",
                "content": "",
                "tool_calls": [{ "function": { "name": "read_file", "arguments": { "path": "a.ts" } } }],
            })
        );
        let result = OllamaMessage {
            tool_name: Some("read_file".into()),
            ..OllamaMessage::new("tool", "contents")
        };
        assert_eq!(
            serde_json::to_value(&result).unwrap(),
            json!({ "role": "tool", "content": "contents", "tool_name": "read_file" })
        );
    }
}
