//! A scripted [`LanguageModel`] for tests of code that calls a model: each
//! call takes the next step of a script and records the request it was sent.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use futures_util::{FutureExt, StreamExt, stream};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::error::LlmError;
use crate::model::{LanguageModel, ModelStream};
use crate::types::{
    AssistantPart, FinishReason, ModelEvent, ModelRequest, ModelResponse, ToolCall, Usage,
};

/// What the model does on one call.
pub enum Step {
    /// Answers with these parts. The finish reason is `tool-calls` when one
    /// is a tool call, else `stop`.
    Reply(Vec<AssistantPart>),
    /// Answers with these parts and this finish reason.
    Finish(Vec<AssistantPart>, FinishReason),
    Fail(LlmError),
    /// Streams these parts, then never finishes. A non-streamed call never
    /// answers.
    Hang(Vec<AssistantPart>),
}

impl Step {
    pub fn text(text: &str) -> Self {
        Self::Reply(vec![text_part(text)])
    }
}

pub fn text_part(text: &str) -> AssistantPart {
    AssistantPart::Text { text: text.into() }
}

pub fn call_part(id: &str, name: &str, input: Value) -> AssistantPart {
    AssistantPart::ToolCall(ToolCall {
        id: id.into(),
        name: name.into(),
        input,
        signature: None,
        item_id: None,
    })
}

/// Which method a request came through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallKind {
    Generate,
    Stream,
}

pub struct ScriptedModel {
    steps: Mutex<VecDeque<Step>>,
    requests: Mutex<Vec<(CallKind, ModelRequest)>>,
}

impl ScriptedModel {
    pub fn new(steps: Vec<Step>) -> Arc<Self> {
        Arc::new(Self {
            steps: Mutex::new(steps.into()),
            requests: Mutex::default(),
        })
    }

    /// Every request the model was sent, in order.
    pub fn requests(&self) -> Vec<ModelRequest> {
        self.requests_of(None)
    }

    /// The requests sent through one method, in order.
    pub fn requests_by(&self, kind: CallKind) -> Vec<ModelRequest> {
        self.requests_of(Some(kind))
    }

    fn requests_of(&self, kind: Option<CallKind>) -> Vec<ModelRequest> {
        self.requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(k, _)| kind.is_none_or(|kind| *k == kind))
            .map(|(_, request)| request.clone())
            .collect()
    }

    fn next(&self, kind: CallKind, request: &ModelRequest) -> Step {
        self.requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((kind, request.clone()));
        self.steps
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front()
            .unwrap_or_else(|| Step::text("(script ran out)"))
    }
}

fn default_finish(content: &[AssistantPart]) -> FinishReason {
    if content
        .iter()
        .any(|p| matches!(p, AssistantPart::ToolCall(_)))
    {
        FinishReason::ToolCalls
    } else {
        FinishReason::Stop
    }
}

fn usage() -> Usage {
    Usage {
        input_tokens: 10,
        output_tokens: 2,
        ..Usage::default()
    }
}

fn events(content: &[AssistantPart]) -> Vec<Result<ModelEvent, LlmError>> {
    content
        .iter()
        .map(|part| {
            Ok(match part {
                AssistantPart::Text { text } => ModelEvent::TextDelta(text.clone()),
                AssistantPart::ToolCall(call) => ModelEvent::ToolCall(call.clone()),
                AssistantPart::Reasoning(r) => ModelEvent::ReasoningDelta(r.text.clone()),
            })
        })
        .collect()
}

impl LanguageModel for ScriptedModel {
    fn provider(&self) -> &str {
        "scripted"
    }

    fn model_id(&self) -> &str {
        "scripted"
    }

    fn generate<'a>(
        &'a self,
        request: &'a ModelRequest,
        _cancel: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<ModelResponse, LlmError>> {
        let step = self.next(CallKind::Generate, request);
        async move {
            let (content, finish_reason) = match step {
                Step::Reply(content) => {
                    let finish = default_finish(&content);
                    (content, finish)
                }
                Step::Finish(content, finish) => (content, finish),
                Step::Fail(error) => return Err(error),
                Step::Hang(_) => return std::future::pending().await,
            };
            Ok(ModelResponse {
                content,
                finish_reason,
                usage: usage(),
            })
        }
        .boxed()
    }

    fn stream<'a>(
        &'a self,
        request: &'a ModelRequest,
        _cancel: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<ModelStream, LlmError>> {
        let step = self.next(CallKind::Stream, request);
        async move {
            let (content, finish_reason) = match step {
                Step::Reply(content) => {
                    let finish = default_finish(&content);
                    (content, finish)
                }
                Step::Finish(content, finish) => (content, finish),
                Step::Fail(error) => return Err(error),
                Step::Hang(content) => {
                    return Ok(stream::iter(events(&content))
                        .chain(stream::pending())
                        .boxed());
                }
            };
            let mut items = events(&content);
            items.push(Ok(ModelEvent::Finish {
                finish_reason,
                usage: usage(),
            }));
            Ok(stream::iter(items).boxed())
        }
        .boxed()
    }
}
