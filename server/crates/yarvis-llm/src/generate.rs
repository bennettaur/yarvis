//! The tool loop: call the model, run the tools it asked for, send back the
//! results, and repeat until it answers without a tool call or a stop
//! condition is met.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use futures_util::future::{BoxFuture, join_all};
use futures_util::stream::FuturesUnordered;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::error::{LlmError, is_transient_error};
use crate::model::LanguageModel;
use crate::types::{
    AssistantPart, ContentBuilder, FinishReason, JsonSchemaFormat, Message, ModelEvent,
    ModelRequest, ToolCall, ToolChoice, ToolOutput, ToolResultPart, ToolSpec, Usage, text_of,
    tool_calls_of,
};

/// A tool the model can call.
pub trait Tool: Send + Sync {
    fn spec(&self) -> &ToolSpec;

    /// Runs one call. `input` is the model's arguments, already parsed as
    /// JSON; return [`ToolError::InvalidInput`] when they don't fit the schema.
    ///
    /// A call runs on its own task. When the turn is cancelled or its step
    /// ends early, `context.cancel` fires and the turn stops waiting; the task
    /// is left to finish rather than dropped mid-await, and its result is
    /// discarded.
    fn execute<'a>(
        &'a self,
        input: Value,
        context: ToolContext,
    ) -> BoxFuture<'a, Result<Value, ToolError>>;
}

/// What a tool knows about the call it is running.
#[derive(Clone)]
pub struct ToolContext {
    pub tool_call_id: String,
    /// The conversation as it was sent for the step that made the call. The
    /// system prompt is not in it.
    pub messages: Arc<Vec<Message>>,
    /// Fires when the turn is cancelled or the step ends early.
    pub cancel: CancellationToken,
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ToolError {
    /// The arguments don't fit the tool's schema. The call is reported as
    /// invalid, which callers can tell apart from a tool that failed.
    #[error("Invalid input for tool: {0}")]
    InvalidInput(String),
    #[error("{0}")]
    Failed(String),
}

/// Parses a tool's arguments into `T`, mapping a mismatch to
/// [`ToolError::InvalidInput`].
pub fn parse_input<T: DeserializeOwned>(input: Value) -> Result<T, ToolError> {
    serde_json::from_value(input).map_err(|e| ToolError::InvalidInput(e.to_string()))
}

type ToolFn =
    dyn Fn(Value, ToolContext) -> BoxFuture<'static, Result<Value, ToolError>> + Send + Sync;

struct FnTool {
    spec: ToolSpec,
    run: Box<ToolFn>,
}

impl Tool for FnTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn execute<'a>(
        &'a self,
        input: Value,
        context: ToolContext,
    ) -> BoxFuture<'a, Result<Value, ToolError>> {
        (self.run)(input, context)
    }
}

/// A tool from a closure.
pub fn tool<F>(name: &str, description: &str, input_schema: Value, run: F) -> Arc<dyn Tool>
where
    F: Fn(Value, ToolContext) -> BoxFuture<'static, Result<Value, ToolError>>
        + Send
        + Sync
        + 'static,
{
    Arc::new(FnTool {
        spec: ToolSpec {
            name: name.to_string(),
            description: (!description.is_empty()).then(|| description.to_string()),
            input_schema,
        },
        run: Box::new(run),
    })
}

/// The tools offered to a turn, in a fixed order so the request stays the
/// same bytes from one step to the next and the provider's prompt cache holds.
#[derive(Clone, Default)]
pub struct ToolSet {
    tools: Vec<Arc<dyn Tool>>,
    by_name: HashMap<String, usize>,
}

impl ToolSet {
    pub fn new(tools: impl IntoIterator<Item = Arc<dyn Tool>>) -> Self {
        let mut set = Self::default();
        for tool in tools {
            set.insert(tool);
        }
        set
    }

    /// Adds a tool, replacing one of the same name.
    pub fn insert(&mut self, tool: Arc<dyn Tool>) {
        let name = tool.spec().name.clone();
        match self.by_name.get(&name) {
            Some(&index) => self.tools[index] = tool,
            None => {
                self.by_name.insert(name, self.tools.len());
                self.tools.push(tool);
            }
        }
    }

    pub fn get(&self, name: &str) -> Option<&Arc<dyn Tool>> {
        self.by_name.get(name).map(|&i| &self.tools[i])
    }

    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    /// The specs for a step. `previous` is the last step's list: when the
    /// same tools are offered again it is reused rather than cloned anew.
    fn step_specs(&self, active: Option<&[String]>, previous: Vec<ToolSpec>) -> Vec<ToolSpec> {
        let unchanged = match active {
            None => previous.len() == self.tools.len(),
            Some(names) => {
                previous.len()
                    == names
                        .iter()
                        .filter(|n| self.by_name.contains_key(*n))
                        .count()
                    && previous.iter().all(|spec| names.contains(&spec.name))
            }
        };
        if unchanged && !previous.is_empty() {
            return previous;
        }
        self.specs(active)
    }

    fn specs(&self, active: Option<&[String]>) -> Vec<ToolSpec> {
        self.tools
            .iter()
            .map(|t| t.spec())
            .filter(|spec| active.is_none_or(|names| names.contains(&spec.name)))
            .cloned()
            .collect()
    }
}

/// When the loop stops, besides a step with no tool calls.
#[derive(Debug, Clone, PartialEq)]
pub enum StopCondition {
    /// After this many steps.
    StepCount(usize),
    /// After a step that called this tool.
    HasToolCall(String),
}

/// The most steps a turn takes when `stop_when` sets no
/// [`StopCondition::StepCount`]. A condition like
/// [`StopCondition::HasToolCall`] alone would otherwise let a model that
/// never calls that tool loop, paying for every step, until cancelled.
pub const MAX_STEPS: usize = 100;

/// Chooses which tools the model sees on a step, by step number (from 0).
/// `None` offers every tool.
pub type ActiveTools = Arc<dyn Fn(usize) -> Option<Vec<String>> + Send + Sync>;

/// Called after each step, once its tools have finished, in step order.
pub type OnStep = Arc<dyn Fn(&StepResult) + Send + Sync>;

/// Everything a turn needs. Build with [`GenerateOptions::new`] and set the
/// fields that differ from the defaults.
#[derive(Clone)]
pub struct GenerateOptions {
    pub model: Arc<dyn LanguageModel>,
    pub system: Option<String>,
    pub messages: Vec<Message>,
    pub tools: ToolSet,
    pub tool_choice: ToolChoice,
    /// Defaults to a single step. With conditions but no
    /// [`StopCondition::StepCount`], [`MAX_STEPS`] still applies.
    pub stop_when: Vec<StopCondition>,
    pub active_tools: Option<ActiveTools>,
    pub on_step: Option<OnStep>,
    pub max_output_tokens: Option<u32>,
    pub temperature: Option<f32>,
    pub response_format: Option<JsonSchemaFormat>,
    pub show_reasoning: bool,
    /// For loops of several steps: a cache write costs more than uncached
    /// input, so a one-shot call leaves it off.
    pub prompt_cache: bool,
    /// Retries of a model call that failed transiently before it produced
    /// anything. A stream that fails partway is not retried.
    pub max_retries: u32,
    pub cancel: CancellationToken,
}

impl GenerateOptions {
    pub fn new(model: Arc<dyn LanguageModel>) -> Self {
        Self {
            model,
            system: None,
            messages: Vec::new(),
            tools: ToolSet::default(),
            tool_choice: ToolChoice::Auto,
            stop_when: Vec::new(),
            active_tools: None,
            on_step: None,
            max_output_tokens: None,
            temperature: None,
            response_format: None,
            show_reasoning: false,
            prompt_cache: false,
            max_retries: 2,
            cancel: CancellationToken::new(),
        }
    }

    fn request(&mut self) -> ModelRequest {
        ModelRequest {
            system: self.system.take(),
            messages: Arc::new(std::mem::take(&mut self.messages)),
            tools: Vec::new(),
            tool_choice: self.tool_choice.clone(),
            max_output_tokens: self.max_output_tokens,
            temperature: self.temperature,
            response_format: self.response_format.take(),
            effort: None,
            show_reasoning: self.show_reasoning,
            prompt_cache: self.prompt_cache,
        }
    }

    fn should_stop(&self, steps: &[StepResult]) -> bool {
        let Some(last) = steps.last() else {
            return false;
        };
        let conditions: &[StopCondition] = if self.stop_when.is_empty() {
            &[StopCondition::StepCount(1)]
        } else {
            &self.stop_when
        };
        let counts_steps = conditions
            .iter()
            .any(|c| matches!(c, StopCondition::StepCount(_)));
        if !counts_steps && steps.len() >= MAX_STEPS {
            return true;
        }
        conditions.iter().any(|condition| match condition {
            StopCondition::StepCount(n) => steps.len() >= *n,
            StopCondition::HasToolCall(name) => {
                tool_calls_of(&last.content).any(|c| c.name == *name)
            }
        })
    }
}

/// One tool call's outcome within a step.
#[derive(Debug, Clone, PartialEq)]
pub struct StepToolResult {
    pub result: ToolResultPart,
    /// The arguments didn't parse or fit the schema, or the tool doesn't exist.
    pub invalid: bool,
}

/// One model call and the tool calls it made.
#[derive(Debug, Clone, PartialEq)]
pub struct StepResult {
    pub content: Vec<AssistantPart>,
    pub tool_results: Vec<StepToolResult>,
    pub finish_reason: FinishReason,
    pub usage: Usage,
    /// The tools the model was offered on this step, in request order.
    pub tools: Vec<String>,
}

impl StepResult {
    pub fn text(&self) -> String {
        text_of(&self.content)
    }

    pub fn tool_calls(&self) -> impl Iterator<Item = &ToolCall> {
        tool_calls_of(&self.content)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct GenerateResult {
    /// The last step's text.
    pub text: String,
    pub steps: Vec<StepResult>,
    pub finish_reason: FinishReason,
    /// Summed over every step.
    pub usage: Usage,
    /// The assistant and tool messages the turn added, to persist or replay.
    pub response_messages: Vec<Message>,
}

/// The first wait before a retry, doubling after each.
const INITIAL_RETRY_DELAY: Duration = Duration::from_secs(2);
/// A provider's own retry-after is honored up to this long.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(60);

/// Calls `call` until it succeeds, fails with an error that isn't transient,
/// or has been retried `max_retries` times. Each attempt has to be a fresh,
/// complete call: nothing from a failed one is kept. A cancelled call is
/// never retried.
pub(crate) async fn with_retries<T, F, Fut>(
    max_retries: u32,
    cancel: &CancellationToken,
    mut call: F,
) -> Result<T, LlmError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, LlmError>>,
{
    let mut delay = INITIAL_RETRY_DELAY;
    let mut attempt = 0;
    loop {
        let error = match call().await {
            Ok(value) => return Ok(value),
            Err(error) => error,
        };
        if matches!(error, LlmError::Cancelled) {
            return Err(error);
        }
        if attempt >= max_retries || !is_transient_error(&error) {
            return Err(if attempt == 0 {
                error
            } else {
                LlmError::RetriesExhausted {
                    attempts: attempt + 1,
                    last: Box::new(error),
                }
            });
        }
        // The provider's own wait wins when it is sane, even below the backoff.
        let wait = match &error {
            LlmError::Api(api) => api
                .retry_after
                .filter(|after| *after <= MAX_RETRY_AFTER)
                .unwrap_or(delay),
            _ => delay,
        };
        tokio::select! {
            _ = cancel.cancelled() => return Err(LlmError::Cancelled),
            _ = tokio::time::sleep(wait) => {}
        }
        delay *= 2;
        attempt += 1;
    }
}

/// The outcome of one call, before it becomes a tool message.
fn tool_outcome(call: &ToolCall, outcome: Result<Value, ToolError>) -> StepToolResult {
    let (output, invalid) = match outcome {
        Ok(value) => (ToolOutput::from_value(value), false),
        Err(error @ ToolError::InvalidInput(_)) => (ToolOutput::ErrorText(error.to_string()), true),
        Err(ToolError::Failed(message)) => (ToolOutput::ErrorText(message), false),
    };
    StepToolResult {
        result: ToolResultPart {
            tool_call_id: call.id.clone(),
            tool_name: call.name.clone(),
            output,
        },
        invalid,
    }
}

/// Runs one call, or says why it can't be run. A tool left out of this
/// step's `active` list wasn't offered, so the model has no business calling
/// it. Arguments that never parsed as JSON arrive as a string, and every
/// tool takes an object.
fn run_tool(
    tools: &ToolSet,
    active: Option<&[String]>,
    call: &ToolCall,
    context: ToolContext,
) -> BoxFuture<'static, Result<Value, ToolError>> {
    let offered = active.is_none_or(|names| names.contains(&call.name));
    let Some(tool) = tools.get(&call.name).filter(|_| offered).cloned() else {
        let message = format!("Model tried to call unavailable tool '{}'.", call.name);
        return Box::pin(async move { Err(ToolError::InvalidInput(message)) });
    };
    if !call.input.is_object() {
        let message = format!("arguments for {} are not a JSON object", call.name);
        return Box::pin(async move { Err(ToolError::InvalidInput(message)) });
    }
    let input = call.input.clone();
    Box::pin(async move { tool.execute(input, context).await })
}

fn append_step(request: &mut ModelRequest, content: &[AssistantPart], results: &[StepToolResult]) {
    let messages = Arc::make_mut(&mut request.messages);
    messages.push(Message::Assistant {
        content: content.to_vec(),
    });
    if !results.is_empty() {
        messages.push(Message::Tool {
            content: results.iter().map(|r| r.result.clone()).collect(),
        });
    }
}

fn finish_result(
    request: ModelRequest,
    initial_len: usize,
    steps: Vec<StepResult>,
) -> GenerateResult {
    let mut messages = Arc::try_unwrap(request.messages).unwrap_or_else(|shared| (*shared).clone());
    let response_messages = messages.split_off(initial_len.min(messages.len()));
    let mut usage = Usage::default();
    for step in &steps {
        usage.add(&step.usage);
    }
    GenerateResult {
        text: steps.last().map(StepResult::text).unwrap_or_default(),
        finish_reason: steps
            .last()
            .map_or(FinishReason::Other, |s| s.finish_reason),
        usage,
        response_messages,
        steps,
    }
}

/// Runs a turn without streaming and returns its result.
pub async fn generate_text(mut options: GenerateOptions) -> Result<GenerateResult, LlmError> {
    let mut request = options.request();
    let initial_len = request.messages.len();
    let cancel = options.cancel.clone();
    let mut steps: Vec<StepResult> = Vec::new();
    loop {
        let active = options.active_tools.as_ref().and_then(|f| f(steps.len()));
        request.tools = options
            .tools
            .step_specs(active.as_deref(), std::mem::take(&mut request.tools));
        let offered: Vec<String> = request.tools.iter().map(|t| t.name.clone()).collect();
        let model = options.model.clone();
        let response = with_retries(options.max_retries, &cancel, || {
            model.generate(&request, &cancel)
        })
        .await?;
        let calls: Vec<ToolCall> = tool_calls_of(&response.content).cloned().collect();
        let context_messages = request.messages.clone();
        // Tells this step's tools to stop if the turn is cancelled while they
        // run; by the time the step ends normally they have all finished.
        let step_cancel = cancel.child_token();
        let _stop_tools = step_cancel.clone().drop_guard();
        let handles: Vec<JoinHandle<_>> = calls
            .iter()
            .map(|call| {
                tokio::spawn(run_tool(
                    &options.tools,
                    active.as_deref(),
                    call,
                    ToolContext {
                        tool_call_id: call.id.clone(),
                        messages: context_messages.clone(),
                        cancel: step_cancel.clone(),
                    },
                ))
            })
            .collect();
        drop(context_messages);
        let outcomes = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(LlmError::Cancelled),
            outcomes = join_all(handles) => outcomes,
        };
        let results: Vec<StepToolResult> = calls
            .iter()
            .zip(outcomes)
            .map(|(call, joined)| {
                let outcome = joined.unwrap_or_else(|e| Err(ToolError::Failed(e.to_string())));
                tool_outcome(call, outcome)
            })
            .collect();
        append_step(&mut request, &response.content, &results);
        steps.push(StepResult {
            content: response.content,
            tool_results: results,
            finish_reason: response.finish_reason,
            usage: response.usage,
            tools: offered,
        });
        if let (Some(on_step), Some(step)) = (&options.on_step, steps.last()) {
            on_step(step);
        }
        if calls.is_empty() || options.should_stop(&steps) {
            return Ok(finish_result(request, initial_len, steps));
        }
    }
}

/// One piece of a streamed turn, in the order it happened.
#[derive(Debug)]
pub enum StreamEvent {
    TextDelta(String),
    ReasoningDelta(String),
    /// The model asked for a tool; it starts running at once.
    ToolCall(ToolCall),
    ToolResult {
        tool_call_id: String,
        tool_name: String,
        output: Value,
    },
    ToolError {
        tool_call_id: String,
        tool_name: String,
        error: ToolError,
    },
    /// The model's part of a step is over. The tools it called may still be
    /// running, so a turn stopped then has this and no `StepFinish`.
    ModelFinish {
        usage: Usage,
        /// How many tools the model was offered on this step.
        tools_offered: usize,
    },
    StepFinish {
        finish_reason: FinishReason,
        usage: Usage,
        /// The tools the model was offered on this step.
        tools: Vec<String>,
    },
    /// The turn ended normally. Always the last event.
    Finish(Box<GenerateResult>),
    /// The turn was cancelled. Always the last event.
    Abort,
    /// The model call failed. Always the last event.
    Error(LlmError),
}

/// A streamed turn. Dropping it cancels the turn, the provider call and any
/// tool still running.
pub struct TextStream {
    events: mpsc::Receiver<StreamEvent>,
    cancel: CancellationToken,
}

impl futures_util::Stream for TextStream {
    type Item = StreamEvent;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<StreamEvent>> {
        self.events.poll_recv(cx)
    }
}

impl Drop for TextStream {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// Room for the events a slow consumer hasn't read yet. Small, since each
/// event is a few tokens and the provider can wait.
const EVENT_BUFFER: usize = 64;

/// Runs a turn on a background task and streams what it does.
pub fn stream_text(options: GenerateOptions) -> TextStream {
    let (tx, rx) = mpsc::channel(EVENT_BUFFER);
    // The stream's own token: dropping the stream cancels this turn without
    // touching the caller's token.
    let cancel = options.cancel.child_token();
    let turn_cancel = cancel.clone();
    tokio::spawn(async move {
        let last = match run_stream(options, &turn_cancel, &tx).await {
            Ok(result) => StreamEvent::Finish(Box::new(result)),
            Err(LlmError::Cancelled) => StreamEvent::Abort,
            Err(error) => StreamEvent::Error(error),
        };
        let _ = tx.send(last).await;
    });
    TextStream { events: rx, cancel }
}

/// Sends an event, treating a reader that went away as a cancellation.
async fn emit(tx: &mpsc::Sender<StreamEvent>, event: StreamEvent) -> Result<(), LlmError> {
    tx.send(event).await.map_err(|_| LlmError::Cancelled)
}

struct RunningTool {
    call: ToolCall,
    handle: JoinHandle<Result<Value, ToolError>>,
}

async fn run_stream(
    mut options: GenerateOptions,
    cancel: &CancellationToken,
    tx: &mpsc::Sender<StreamEvent>,
) -> Result<GenerateResult, LlmError> {
    let mut request = options.request();
    let initial_len = request.messages.len();
    let mut steps: Vec<StepResult> = Vec::new();
    loop {
        let active = options.active_tools.as_ref().and_then(|f| f(steps.len()));
        request.tools = options
            .tools
            .step_specs(active.as_deref(), std::mem::take(&mut request.tools));
        let offered: Vec<String> = request.tools.iter().map(|t| t.name.clone()).collect();
        let model = options.model.clone();
        let mut stream = tokio::select! {
            _ = tx.closed() => return Err(LlmError::Cancelled),
            stream = with_retries(options.max_retries, cancel, || model.stream(&request, cancel)) => stream?,
        };

        // Fires whenever this step ends. A normal end comes after every tool
        // has finished, so only an early one (cancelled, the model call
        // failed, the reader went away) reaches a tool still running, which
        // is told to stop rather than aborted mid-await.
        let step_cancel = cancel.child_token();
        let _stop_tools = step_cancel.clone().drop_guard();
        let mut content = ContentBuilder::default();
        let mut running: Vec<RunningTool> = Vec::new();
        let mut finish = None;
        // Tools start while the model is still streaming, so they see the
        // conversation as of the step before this one.
        let context_messages = request.messages.clone();
        let outcome: Result<(), LlmError> = async {
            loop {
                let event = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Err(LlmError::Cancelled),
                    _ = tx.closed() => return Err(LlmError::Cancelled),
                    event = stream.next() => event,
                };
                let Some(event) = event else { break };
                let event = event?;
                content.push(&event);
                match event {
                    ModelEvent::TextDelta(text) => emit(tx, StreamEvent::TextDelta(text)).await?,
                    ModelEvent::ReasoningDelta(text) => {
                        emit(tx, StreamEvent::ReasoningDelta(text)).await?
                    }
                    ModelEvent::ReasoningEnd(_) => {}
                    ModelEvent::ToolCall(call) => {
                        let future = run_tool(
                            &options.tools,
                            active.as_deref(),
                            &call,
                            ToolContext {
                                tool_call_id: call.id.clone(),
                                messages: context_messages.clone(),
                                cancel: step_cancel.clone(),
                            },
                        );
                        let handle = tokio::spawn(future);
                        emit(tx, StreamEvent::ToolCall(call.clone())).await?;
                        running.push(RunningTool { call, handle });
                    }
                    ModelEvent::Finish {
                        finish_reason,
                        usage,
                    } => finish = Some((finish_reason, usage)),
                }
            }
            Ok(())
        }
        .await;
        drop(stream);
        drop(context_messages);
        outcome?;
        let (finish_reason, usage) = finish.unwrap_or((FinishReason::Other, Usage::default()));
        emit(
            tx,
            StreamEvent::ModelFinish {
                usage,
                tools_offered: offered.len(),
            },
        )
        .await?;

        // Results are reported as each tool finishes, and kept in call order
        // for the tool message.
        let mut slots: Vec<Option<StepToolResult>> = vec![None; running.len()];
        let mut pending: FuturesUnordered<_> = running
            .into_iter()
            .enumerate()
            .map(|(index, RunningTool { call, handle })| async move { (index, call, handle.await) })
            .collect();
        loop {
            let next = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(LlmError::Cancelled),
                _ = tx.closed() => return Err(LlmError::Cancelled),
                next = pending.next() => next,
            };
            let Some((index, call, joined)) = next else {
                break;
            };
            let outcome = joined.unwrap_or_else(|e| Err(ToolError::Failed(e.to_string())));
            let event = match &outcome {
                Ok(value) => StreamEvent::ToolResult {
                    tool_call_id: call.id.clone(),
                    tool_name: call.name.clone(),
                    output: value.clone(),
                },
                Err(error) => StreamEvent::ToolError {
                    tool_call_id: call.id.clone(),
                    tool_name: call.name.clone(),
                    error: error.clone(),
                },
            };
            emit(tx, event).await?;
            slots[index] = Some(tool_outcome(&call, outcome));
        }
        let results: Vec<StepToolResult> = slots.into_iter().flatten().collect();

        emit(
            tx,
            StreamEvent::StepFinish {
                finish_reason,
                usage,
                tools: offered.clone(),
            },
        )
        .await?;
        append_step(&mut request, &content.content, &results);
        let had_calls = !results.is_empty();
        steps.push(StepResult {
            content: content.content,
            tool_results: results,
            finish_reason,
            usage,
            tools: offered,
        });
        if let (Some(on_step), Some(step)) = (&options.on_step, steps.last()) {
            on_step(step);
        }
        if !had_calls || options.should_stop(&steps) {
            return Ok(finish_result(request, initial_len, steps));
        }
        if cancel.is_cancelled() {
            return Err(LlmError::Cancelled);
        }
    }
}
