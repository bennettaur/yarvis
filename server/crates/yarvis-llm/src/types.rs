//! The provider-neutral conversation model every client translates to and from.

use std::borrow::Cow;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::effort::ReasoningEffort;

/// One message of a conversation. Serializable so callers can persist a
/// step's response messages and replay them on a later turn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "lowercase")]
pub enum Message {
    System { content: String },
    User { content: String },
    Assistant { content: Vec<AssistantPart> },
    Tool { content: Vec<ToolResultPart> },
}

impl Message {
    pub fn system(text: impl Into<String>) -> Self {
        Self::System {
            content: text.into(),
        }
    }

    pub fn user(text: impl Into<String>) -> Self {
        Self::User {
            content: text.into(),
        }
    }

    pub fn assistant_text(text: impl Into<String>) -> Self {
        Self::Assistant {
            content: vec![AssistantPart::Text { text: text.into() }],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum AssistantPart {
    Text { text: String },
    Reasoning(ReasoningPart),
    ToolCall(ToolCall),
}

/// A model's reasoning, with whatever the provider needs to accept it back on
/// the next step of a tool loop. Anthropic rejects a continued tool call whose
/// thinking block lost its signature, and a Responses gateway running with
/// `store: false` needs the encrypted content inline.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReasoningPart {
    pub text: String,
    /// Anthropic and Bedrock thinking signature, or a Gemini thought signature.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    /// Anthropic `redacted_thinking` data or Bedrock `redactedContent`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redacted: Option<String>,
    /// The Responses API's reasoning item id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
    /// The Responses API's `encrypted_content`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encrypted_content: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// The arguments as the model sent them. Arguments that weren't valid JSON
    /// arrive as a JSON string holding the raw text.
    pub input: Value,
    /// Gemini's thought signature, which has to be sent back with the call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    /// The Responses API's `function_call` item id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolResultPart {
    pub tool_call_id: String,
    pub tool_name: String,
    pub output: ToolOutput,
}

/// What a tool call returned, as it is sent back to the model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "kebab-case")]
pub enum ToolOutput {
    Text(String),
    Json(Value),
    ErrorText(String),
    ErrorJson(Value),
}

impl ToolOutput {
    /// A string result goes back as text and anything else as JSON.
    pub fn from_value(value: Value) -> Self {
        match value {
            Value::String(text) => Self::Text(text),
            other => Self::Json(other),
        }
    }

    pub fn is_error(&self) -> bool {
        matches!(self, Self::ErrorText(_) | Self::ErrorJson(_))
    }

    /// The output as one string, for the providers that only take text.
    /// Text is borrowed; JSON is serialized.
    pub fn as_text(&self) -> Cow<'_, str> {
        match self {
            Self::Text(text) | Self::ErrorText(text) => Cow::Borrowed(text),
            Self::Json(value) | Self::ErrorJson(value) => Cow::Owned(value.to_string()),
        }
    }
}

/// A tool as the model is told about it.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolSpec {
    pub name: String,
    pub description: Option<String>,
    /// A JSON Schema object for the arguments.
    pub input_schema: Value,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub enum ToolChoice {
    #[default]
    Auto,
    None,
    /// The model must call some tool.
    Required,
    /// The model must call this tool.
    Tool(String),
}

/// Asks for a JSON answer matching `schema`.
#[derive(Debug, Clone, PartialEq)]
pub struct JsonSchemaFormat {
    pub name: String,
    pub schema: Value,
}

/// One call to a model: a single step, with no tool execution.
#[derive(Debug, Clone, Default)]
pub struct ModelRequest {
    pub system: Option<String>,
    /// Shared so a tool loop can hand the history to its tools without
    /// copying it on every step.
    pub messages: std::sync::Arc<Vec<Message>>,
    pub tools: Vec<ToolSpec>,
    pub tool_choice: ToolChoice,
    pub max_output_tokens: Option<u32>,
    pub temperature: Option<f32>,
    pub response_format: Option<JsonSchemaFormat>,
    /// Overrides the effort the model was resolved with.
    pub effort: Option<ReasoningEffort>,
    /// Ask the model to return its reasoning. Set only where
    /// [`crate::registry::wants_reasoning`] says the provider and model take it.
    pub show_reasoning: bool,
    /// Mark the system prompt and the conversation so far as cacheable, on the
    /// providers that need it marked (Anthropic, and Claude 4 and later on
    /// Bedrock). Others ignore it.
    pub prompt_cache: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FinishReason {
    Stop,
    Length,
    ContentFilter,
    ToolCalls,
    Error,
    Other,
}

impl FinishReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stop => "stop",
            Self::Length => "length",
            Self::ContentFilter => "content-filter",
            Self::ToolCalls => "tool-calls",
            Self::Error => "error",
            Self::Other => "other",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Part of `output_tokens`, where the provider reports it.
    pub reasoning_tokens: u64,
    /// Part of `input_tokens` read from the provider's prompt cache.
    pub cache_read_tokens: u64,
    /// Part of `input_tokens` written to the provider's prompt cache.
    pub cache_write_tokens: u64,
}

impl Usage {
    pub fn total_tokens(&self) -> u64 {
        self.input_tokens + self.output_tokens
    }

    pub fn add(&mut self, other: &Usage) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.reasoning_tokens += other.reasoning_tokens;
        self.cache_read_tokens += other.cache_read_tokens;
        self.cache_write_tokens += other.cache_write_tokens;
    }
}

/// A complete, non-streamed answer to one [`ModelRequest`].
#[derive(Debug, Clone, PartialEq)]
pub struct ModelResponse {
    pub content: Vec<AssistantPart>,
    pub finish_reason: FinishReason,
    pub usage: Usage,
}

/// One piece of a streamed answer to one [`ModelRequest`].
#[derive(Debug, Clone, PartialEq)]
pub enum ModelEvent {
    TextDelta(String),
    ReasoningDelta(String),
    /// Closes the reasoning block the deltas built, with what the provider
    /// needs to accept it back. Its `text` is ignored.
    ReasoningEnd(ReasoningPart),
    ToolCall(ToolCall),
    Finish {
        finish_reason: FinishReason,
        usage: Usage,
    },
}

/// Builds the assistant content of one step out of its streamed events.
#[derive(Debug, Default)]
pub(crate) struct ContentBuilder {
    pub content: Vec<AssistantPart>,
    reasoning_open: bool,
}

impl ContentBuilder {
    pub fn push(&mut self, event: &ModelEvent) {
        match event {
            ModelEvent::TextDelta(delta) => {
                self.reasoning_open = false;
                if let Some(AssistantPart::Text { text }) = self.content.last_mut() {
                    text.push_str(delta);
                } else {
                    self.content.push(AssistantPart::Text {
                        text: delta.clone(),
                    });
                }
            }
            ModelEvent::ReasoningDelta(delta) => {
                if self.reasoning_open
                    && let Some(AssistantPart::Reasoning(part)) = self.content.last_mut()
                {
                    part.text.push_str(delta);
                    return;
                }
                self.reasoning_open = true;
                self.content.push(AssistantPart::Reasoning(ReasoningPart {
                    text: delta.clone(),
                    ..ReasoningPart::default()
                }));
            }
            ModelEvent::ReasoningEnd(end) => {
                let open = self.reasoning_open;
                self.reasoning_open = false;
                if open && let Some(AssistantPart::Reasoning(part)) = self.content.last_mut() {
                    part.signature = end.signature.clone();
                    part.redacted = end.redacted.clone();
                    part.item_id = end.item_id.clone();
                    part.encrypted_content = end.encrypted_content.clone();
                    return;
                }
                self.content.push(AssistantPart::Reasoning(ReasoningPart {
                    text: String::new(),
                    ..end.clone()
                }));
            }
            ModelEvent::ToolCall(call) => {
                self.reasoning_open = false;
                self.content.push(AssistantPart::ToolCall(call.clone()));
            }
            ModelEvent::Finish { .. } => {}
        }
    }
}

/// The text parts of `content`, joined.
pub fn text_of(content: &[AssistantPart]) -> String {
    let mut out = String::new();
    for part in content {
        if let AssistantPart::Text { text } = part {
            out.push_str(text);
        }
    }
    out
}

/// The tool calls in `content`.
pub fn tool_calls_of(content: &[AssistantPart]) -> impl Iterator<Item = &ToolCall> {
    content.iter().filter_map(|part| match part {
        AssistantPart::ToolCall(call) => Some(call),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_reasoning_text_and_calls_from_stream_events() {
        let mut builder = ContentBuilder::default();
        for event in [
            ModelEvent::ReasoningDelta("think".into()),
            ModelEvent::ReasoningDelta("ing".into()),
            ModelEvent::ReasoningEnd(ReasoningPart {
                signature: Some("sig".into()),
                ..ReasoningPart::default()
            }),
            ModelEvent::TextDelta("Hel".into()),
            ModelEvent::TextDelta("lo".into()),
            ModelEvent::ToolCall(ToolCall {
                id: "c1".into(),
                name: "t".into(),
                input: Value::Null,
                signature: None,
                item_id: None,
            }),
        ] {
            builder.push(&event);
        }
        assert_eq!(builder.content.len(), 3);
        assert_eq!(
            builder.content[0],
            AssistantPart::Reasoning(ReasoningPart {
                text: "thinking".into(),
                signature: Some("sig".into()),
                ..ReasoningPart::default()
            })
        );
        assert_eq!(text_of(&builder.content), "Hello");
    }

    #[test]
    fn a_reasoning_end_without_text_becomes_its_own_part() {
        let mut builder = ContentBuilder::default();
        builder.push(&ModelEvent::ReasoningEnd(ReasoningPart {
            encrypted_content: Some("enc".into()),
            ..ReasoningPart::default()
        }));
        assert_eq!(
            builder.content,
            [AssistantPart::Reasoning(ReasoningPart {
                encrypted_content: Some("enc".into()),
                ..ReasoningPart::default()
            })]
        );
    }

    #[test]
    fn messages_round_trip_through_json() {
        let message = Message::Tool {
            content: vec![ToolResultPart {
                tool_call_id: "c1".into(),
                tool_name: "lookup".into(),
                output: ToolOutput::ErrorText("nope".into()),
            }],
        };
        let json = serde_json::to_value(&message).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "role": "tool",
                "content": [{
                    "toolCallId": "c1",
                    "toolName": "lookup",
                    "output": {"type": "error-text", "value": "nope"},
                }],
            })
        );
        assert_eq!(serde_json::from_value::<Message>(json).unwrap(), message);
    }
}
