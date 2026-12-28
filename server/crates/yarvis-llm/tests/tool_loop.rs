//! The tool loop over a scripted model: steps, stop conditions, tool errors,
//! retries, streaming order, concurrency and cancellation.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::BoxFuture;
use futures_util::{FutureExt, StreamExt, stream};
use serde_json::{Value, json};
use tokio::sync::{Barrier, oneshot};
use tokio_util::sync::CancellationToken;
use yarvis_llm::error::{ApiError, LlmError};
use yarvis_llm::generate::{
    GenerateOptions, MAX_STEPS, StopCondition, StreamEvent, ToolError, ToolSet, generate_text,
    stream_text, tool,
};
use yarvis_llm::model::{LanguageModel, ModelStream};
use yarvis_llm::types::{
    AssistantPart, FinishReason, Message, ModelEvent, ModelRequest, ModelResponse, ToolCall,
    ToolOutput, Usage,
};

/// What the model does on one call.
enum Step {
    Reply(Vec<AssistantPart>),
    Fail(LlmError),
    /// Streams these parts, then never finishes.
    Hang(Vec<AssistantPart>),
}

#[derive(Default)]
struct Scripted {
    steps: Mutex<VecDeque<Step>>,
    requests: Mutex<Vec<ModelRequest>>,
}

impl Scripted {
    fn new(steps: Vec<Step>) -> Arc<Self> {
        Arc::new(Self {
            steps: Mutex::new(steps.into()),
            requests: Mutex::default(),
        })
    }

    fn requests(&self) -> Vec<ModelRequest> {
        self.requests.lock().unwrap().clone()
    }

    fn next(&self, request: &ModelRequest) -> Step {
        self.requests.lock().unwrap().push(request.clone());
        self.steps
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Step::Reply(vec![text("(script ran out)")]))
    }
}

fn finish_reason(content: &[AssistantPart]) -> FinishReason {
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

impl LanguageModel for Scripted {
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
        let step = self.next(request);
        async move {
            match step {
                Step::Reply(content) => Ok(ModelResponse {
                    finish_reason: finish_reason(&content),
                    content,
                    usage: usage(),
                }),
                Step::Fail(error) => Err(error),
                Step::Hang(_) => std::future::pending().await,
            }
        }
        .boxed()
    }

    fn stream<'a>(
        &'a self,
        request: &'a ModelRequest,
        _cancel: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<ModelStream, LlmError>> {
        let step = self.next(request);
        async move {
            match step {
                Step::Reply(content) => {
                    let mut items = events(&content);
                    items.push(Ok(ModelEvent::Finish {
                        finish_reason: finish_reason(&content),
                        usage: usage(),
                    }));
                    Ok(stream::iter(items).boxed())
                }
                Step::Fail(error) => Err(error),
                Step::Hang(content) => Ok(stream::iter(events(&content))
                    .chain(stream::pending())
                    .boxed()),
            }
        }
        .boxed()
    }
}

fn text(text: &str) -> AssistantPart {
    AssistantPart::Text { text: text.into() }
}

fn call(id: &str, name: &str, input: Value) -> AssistantPart {
    AssistantPart::ToolCall(ToolCall {
        id: id.into(),
        name: name.into(),
        input,
        signature: None,
        item_id: None,
    })
}

fn echo() -> Arc<dyn yarvis_llm::generate::Tool> {
    tool(
        "echo",
        "Echoes its input",
        json!({"type": "object"}),
        |input, _| async move { Ok(json!({"echoed": input})) }.boxed(),
    )
}

fn options(model: Arc<Scripted>, tools: ToolSet) -> GenerateOptions {
    let mut options = GenerateOptions::new(model);
    options.messages = vec![Message::user("go")];
    options.tools = tools;
    options
}

fn result_of(response: &[Message], index: usize) -> ToolOutput {
    let tool_messages: Vec<_> = response
        .iter()
        .filter_map(|m| match m {
            Message::Tool { content } => Some(content.clone()),
            _ => None,
        })
        .flatten()
        .collect();
    tool_messages[index].output.clone()
}

#[tokio::test]
async fn runs_the_tools_the_model_asks_for_and_returns_its_final_answer() {
    let model = Scripted::new(vec![
        Step::Reply(vec![call("c1", "echo", json!({"x": 1}))]),
        Step::Reply(vec![text("All done.")]),
    ]);
    let mut options = options(model.clone(), ToolSet::new([echo()]));
    options.stop_when = vec![StopCondition::StepCount(5)];
    let result = generate_text(options).await.unwrap();

    assert_eq!(result.text, "All done.");
    assert_eq!(result.steps.len(), 2);
    assert_eq!(result.finish_reason, FinishReason::Stop);
    assert_eq!(result.usage.input_tokens, 20);
    assert_eq!(result.response_messages.len(), 3);
    assert_eq!(
        result_of(&result.response_messages, 0),
        ToolOutput::Json(json!({"echoed": {"x": 1}}))
    );
    // The second call carries the first step and its result.
    let second = &model.requests()[1];
    assert_eq!(second.messages.len(), 3);
    assert_eq!(second.tools[0].name, "echo");
}

#[tokio::test]
async fn runs_one_step_by_default_but_still_executes_its_tools() {
    let model = Scripted::new(vec![Step::Reply(vec![call("c1", "echo", json!({}))])]);
    let result = generate_text(options(model.clone(), ToolSet::new([echo()])))
        .await
        .unwrap();
    assert_eq!(model.requests().len(), 1);
    assert_eq!(result.finish_reason, FinishReason::ToolCalls);
    assert!(!result.steps[0].tool_results[0].invalid);
}

#[tokio::test]
async fn stops_at_the_step_limit_when_the_model_keeps_calling_tools() {
    let model = Scripted::new(
        (0..10)
            .map(|i| Step::Reply(vec![call(&format!("c{i}"), "echo", json!({}))]))
            .collect(),
    );
    let mut options = options(model.clone(), ToolSet::new([echo()]));
    options.stop_when = vec![StopCondition::StepCount(3)];
    let result = generate_text(options).await.unwrap();
    assert_eq!(result.steps.len(), 3);
    assert_eq!(model.requests().len(), 3);
}

#[tokio::test]
async fn stops_after_the_step_that_calls_a_named_tool() {
    let submit = tool("submit", "", json!({"type": "object"}), |_, _| {
        async { Ok(json!("received")) }.boxed()
    });
    let model = Scripted::new(vec![
        Step::Reply(vec![call("c1", "echo", json!({}))]),
        Step::Reply(vec![call("c2", "submit", json!({"answer": 42}))]),
        Step::Reply(vec![text("never sent")]),
    ]);
    let mut options = options(model.clone(), ToolSet::new([echo(), submit]));
    options.stop_when = vec![
        StopCondition::StepCount(10),
        StopCondition::HasToolCall("submit".into()),
    ];
    let result = generate_text(options).await.unwrap();
    assert_eq!(model.requests().len(), 2);
    assert_eq!(result.steps[1].tool_calls().next().unwrap().name, "submit");
}

#[tokio::test]
async fn reports_an_unknown_tool_and_bad_arguments_as_invalid_calls_and_carries_on() {
    let model = Scripted::new(vec![
        Step::Reply(vec![
            call("c1", "nope", json!({})),
            call("c2", "echo", json!("{not json")),
        ]),
        Step::Reply(vec![text("Sorry.")]),
    ]);
    let mut options = options(model, ToolSet::new([echo()]));
    options.stop_when = vec![StopCondition::StepCount(5)];
    let result = generate_text(options).await.unwrap();

    assert_eq!(result.text, "Sorry.");
    let results = &result.steps[0].tool_results;
    assert!(results.iter().all(|r| r.invalid));
    assert_eq!(
        results[0].result.output,
        ToolOutput::ErrorText(
            "Invalid input for tool: Model tried to call unavailable tool 'nope'.".into()
        )
    );
    assert!(results[1].result.output.is_error());
}

#[tokio::test]
async fn tells_a_tools_invalid_input_from_its_failure() {
    let strict = tool("strict", "", json!({"type": "object"}), |input, _| {
        async move {
            #[derive(serde::Deserialize)]
            #[allow(dead_code)]
            struct Args {
                count: u32,
            }
            yarvis_llm::generate::parse_input::<Args>(input)?;
            Ok(json!("ok"))
        }
        .boxed()
    });
    let flaky = tool("flaky", "", json!({"type": "object"}), |_, _| {
        async { Err(ToolError::Failed("disk full".into())) }.boxed()
    });
    let model = Scripted::new(vec![Step::Reply(vec![
        call("c1", "strict", json!({"count": "three"})),
        call("c2", "flaky", json!({})),
    ])]);
    let result = generate_text(options(model, ToolSet::new([strict, flaky])))
        .await
        .unwrap();
    let results = &result.steps[0].tool_results;
    assert!(results[0].invalid);
    assert!(!results[1].invalid);
    assert_eq!(
        results[1].result.output,
        ToolOutput::ErrorText("disk full".into())
    );
}

#[tokio::test]
async fn offers_each_step_only_its_active_tools() {
    let other = tool("other", "", json!({"type": "object"}), |_, _| {
        async { Ok(json!(null)) }.boxed()
    });
    let model = Scripted::new(vec![
        Step::Reply(vec![call("c1", "echo", json!({}))]),
        Step::Reply(vec![text("done")]),
    ]);
    let mut options = options(model.clone(), ToolSet::new([echo(), other]));
    options.stop_when = vec![StopCondition::StepCount(5)];
    options.active_tools = Some(Arc::new(|step| {
        (step == 0).then(|| vec!["echo".to_string()])
    }));
    generate_text(options).await.unwrap();
    let names = |r: &ModelRequest| r.tools.iter().map(|t| t.name.clone()).collect::<Vec<_>>();
    let requests = model.requests();
    assert_eq!(names(&requests[0]), ["echo"]);
    assert_eq!(names(&requests[1]), ["echo", "other"]);
}

fn overloaded() -> LlmError {
    LlmError::Api(ApiError {
        message: "Overloaded".into(),
        status: Some(529),
        retry_after: Some(Duration::from_millis(1)),
        ..ApiError::default()
    })
}

#[tokio::test]
async fn retries_a_transient_failure_after_the_providers_retry_after() {
    let model = Scripted::new(vec![
        Step::Fail(overloaded()),
        Step::Reply(vec![text("Recovered.")]),
    ]);
    let result = generate_text(options(model.clone(), ToolSet::default()))
        .await
        .unwrap();
    assert_eq!(result.text, "Recovered.");
    assert_eq!(model.requests().len(), 2);
}

#[tokio::test]
async fn gives_up_after_the_retry_budget() {
    let model = Scripted::new(vec![
        Step::Fail(overloaded()),
        Step::Fail(overloaded()),
        Step::Fail(overloaded()),
    ]);
    let error = generate_text(options(model.clone(), ToolSet::default()))
        .await
        .unwrap_err();
    assert!(
        matches!(error, LlmError::RetriesExhausted { attempts: 3, .. }),
        "{error:?}"
    );
    assert_eq!(model.requests().len(), 3);
}

#[tokio::test]
async fn does_not_retry_a_client_error() {
    let model = Scripted::new(vec![Step::Fail(LlmError::Api(ApiError {
        message: "bad request".into(),
        status: Some(400),
        ..ApiError::default()
    }))]);
    let error = generate_text(options(model.clone(), ToolSet::default()))
        .await
        .unwrap_err();
    assert_eq!(error.status(), Some(400));
    assert_eq!(model.requests().len(), 1);
}

async fn collect(mut stream: yarvis_llm::generate::TextStream) -> Vec<StreamEvent> {
    let mut events = Vec::new();
    while let Some(event) = stream.next().await {
        events.push(event);
    }
    events
}

fn kinds(events: &[StreamEvent]) -> Vec<&'static str> {
    events
        .iter()
        .map(|e| match e {
            StreamEvent::TextDelta(_) => "text",
            StreamEvent::ReasoningDelta(_) => "reasoning",
            StreamEvent::ToolCall(_) => "tool-call",
            StreamEvent::ToolResult { .. } => "tool-result",
            StreamEvent::ToolError { .. } => "tool-error",
            StreamEvent::ModelFinish { .. } => "model-finish",
            StreamEvent::StepFinish { .. } => "step-finish",
            StreamEvent::Finish(_) => "finish",
            StreamEvent::Abort => "abort",
            StreamEvent::Error(_) => "error",
        })
        .collect()
}

#[tokio::test]
async fn streams_a_turn_in_the_order_it_happened() {
    let model = Scripted::new(vec![
        Step::Reply(vec![
            text("Let me look."),
            call("c1", "echo", json!({"q": 1})),
            call("c2", "nope", json!({})),
        ]),
        Step::Reply(vec![text("Found it.")]),
    ]);
    let mut options = options(model, ToolSet::new([echo()]));
    options.stop_when = vec![StopCondition::StepCount(5)];
    let events = collect(stream_text(options)).await;
    assert_eq!(
        kinds(&events),
        [
            "text",
            "tool-call",
            "tool-call",
            "model-finish",
            "tool-result",
            "tool-error",
            "step-finish",
            "text",
            "model-finish",
            "step-finish",
            "finish"
        ]
    );
    let StreamEvent::Finish(result) = events.last().unwrap() else {
        unreachable!()
    };
    assert_eq!(result.text, "Found it.");
    assert_eq!(result.response_messages.len(), 3);
}

#[tokio::test]
async fn reports_a_steps_usage_even_when_the_turn_stops_while_its_tools_run() {
    let hang = tool("hang", "", json!({"type": "object"}), |_, _| {
        std::future::pending().boxed()
    });
    let model = Scripted::new(vec![Step::Reply(vec![call("c1", "hang", json!({}))])]);
    let options = options(model, ToolSet::new([hang]));
    let cancel = options.cancel.clone();
    let mut stream = stream_text(options);
    let mut events = Vec::new();
    // The tool never ends, so without the event this would wait forever.
    while let Some(event) = tokio::time::timeout(Duration::from_secs(10), stream.next())
        .await
        .expect("the step's usage")
    {
        if let StreamEvent::ModelFinish { usage: used, .. } = &event {
            assert_eq!(*used, usage());
            cancel.cancel();
        }
        events.push(event);
    }
    assert_eq!(kinds(&events), ["tool-call", "model-finish", "abort"]);
}

#[tokio::test]
async fn runs_the_calls_of_one_step_at_the_same_time() {
    let barrier = Arc::new(Barrier::new(2));
    let meet = {
        let barrier = barrier.clone();
        tool("meet", "", json!({"type": "object"}), move |_, _| {
            let barrier = barrier.clone();
            async move {
                // Both calls must be running for either to pass.
                barrier.wait().await;
                Ok(json!("met"))
            }
            .boxed()
        })
    };
    for streamed in [false, true] {
        let model = Scripted::new(vec![Step::Reply(vec![
            call("c1", "meet", json!({})),
            call("c2", "meet", json!({})),
        ])]);
        let options = options(model, ToolSet::new([meet.clone()]));
        let run = async {
            if streamed {
                kinds(&collect(stream_text(options)).await).contains(&"finish")
            } else {
                generate_text(options).await.is_ok()
            }
        };
        let finished = tokio::time::timeout(Duration::from_secs(5), run).await;
        assert_eq!(finished, Ok(true), "streamed: {streamed}");
    }
}

/// A tool that reports when the turn's cancellation reaches it.
fn waits_for_cancel(
    started: oneshot::Sender<()>,
    cancelled: oneshot::Sender<()>,
) -> Arc<dyn yarvis_llm::generate::Tool> {
    let senders = Arc::new(Mutex::new(Some((started, cancelled))));
    tool("slow", "", json!({"type": "object"}), move |_, context| {
        let senders = senders.lock().unwrap().take();
        async move {
            let (started, cancelled) = senders.expect("called once");
            let _ = started.send(());
            context.cancel.cancelled().await;
            let _ = cancelled.send(());
            Ok(json!(null))
        }
        .boxed()
    })
}

#[tokio::test]
async fn cancelling_the_turn_aborts_the_stream_and_reaches_a_running_tool() {
    let (started_tx, started) = oneshot::channel();
    let (cancelled_tx, cancelled) = oneshot::channel();
    let model = Scripted::new(vec![Step::Reply(vec![call("c1", "slow", json!({}))])]);
    let mut options = options(
        model,
        ToolSet::new([waits_for_cancel(started_tx, cancelled_tx)]),
    );
    let cancel = CancellationToken::new();
    options.cancel = cancel.clone();
    let stream = stream_text(options);
    started.await.unwrap();
    cancel.cancel();
    let events = collect(stream).await;
    assert_eq!(kinds(&events).last(), Some(&"abort"));
    tokio::time::timeout(Duration::from_secs(5), cancelled)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn dropping_the_stream_cancels_the_turn() {
    let (started_tx, started) = oneshot::channel();
    let (cancelled_tx, cancelled) = oneshot::channel();
    let model = Scripted::new(vec![Step::Reply(vec![call("c1", "slow", json!({}))])]);
    let options = options(
        model,
        ToolSet::new([waits_for_cancel(started_tx, cancelled_tx)]),
    );
    let stream = stream_text(options);
    started.await.unwrap();
    drop(stream);
    tokio::time::timeout(Duration::from_secs(5), cancelled)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn cancelling_a_model_that_never_finishes_aborts_the_stream() {
    let model = Scripted::new(vec![Step::Hang(vec![text("Thinking about it")])]);
    let mut options = options(model, ToolSet::default());
    let cancel = CancellationToken::new();
    options.cancel = cancel.clone();
    let mut stream = stream_text(options);
    assert!(matches!(
        stream.next().await,
        Some(StreamEvent::TextDelta(_))
    ));
    cancel.cancel();
    assert!(matches!(stream.next().await, Some(StreamEvent::Abort)));
    assert!(stream.next().await.is_none());
}

#[tokio::test]
async fn ends_the_stream_with_the_models_error() {
    let model = Scripted::new(vec![Step::Fail(LlmError::Config("no key".into()))]);
    let events = collect(stream_text(options(model, ToolSet::default()))).await;
    assert_eq!(kinds(&events), ["error"]);
}

#[tokio::test]
async fn hands_each_tool_its_call_id_and_the_conversation() {
    let seen = Arc::new(Mutex::new(None));
    let spy = {
        let seen = seen.clone();
        tool("spy", "", json!({"type": "object"}), move |_, context| {
            *seen.lock().unwrap() = Some((context.tool_call_id.clone(), context.messages.len()));
            async { Ok(json!(null)) }.boxed()
        })
    };
    let model = Scripted::new(vec![Step::Reply(vec![call("c7", "spy", json!({}))])]);
    generate_text(options(model, ToolSet::new([spy])))
        .await
        .unwrap();
    assert_eq!(*seen.lock().unwrap(), Some(("c7".to_string(), 1)));
}

#[tokio::test]
async fn refuses_a_call_to_a_tool_not_offered_on_that_step() {
    let ran = Arc::new(Mutex::new(false));
    let other = {
        let ran = ran.clone();
        tool("other", "", json!({"type": "object"}), move |_, _| {
            *ran.lock().unwrap() = true;
            async { Ok(json!(null)) }.boxed()
        })
    };
    let model = Scripted::new(vec![Step::Reply(vec![call("c1", "other", json!({}))])]);
    let mut options = options(model, ToolSet::new([echo(), other]));
    options.active_tools = Some(Arc::new(|_| Some(vec!["echo".to_string()])));
    let result = generate_text(options).await.unwrap();
    let outcome = &result.steps[0].tool_results[0];
    assert!(outcome.invalid);
    assert!(
        matches!(&outcome.result.output, ToolOutput::ErrorText(m) if m.contains("unavailable"))
    );
    assert!(!*ran.lock().unwrap());
}

#[tokio::test]
async fn stops_at_the_hard_ceiling_when_no_step_count_is_set() {
    let model = Scripted::new(
        (0..MAX_STEPS + 5)
            .map(|i| Step::Reply(vec![call(&format!("c{i}"), "echo", json!({}))]))
            .collect(),
    );
    let mut options = options(model.clone(), ToolSet::new([echo()]));
    options.stop_when = vec![StopCondition::HasToolCall("submit".into())];
    let result = generate_text(options).await.unwrap();
    assert_eq!(result.steps.len(), MAX_STEPS);
    assert_eq!(model.requests().len(), MAX_STEPS);
}

#[tokio::test]
async fn cancelling_a_non_streamed_turn_reaches_a_running_tool() {
    let (started_tx, started) = oneshot::channel();
    let (cancelled_tx, cancelled) = oneshot::channel();
    let model = Scripted::new(vec![Step::Reply(vec![call("c1", "slow", json!({}))])]);
    let mut options = options(
        model,
        ToolSet::new([waits_for_cancel(started_tx, cancelled_tx)]),
    );
    let cancel = CancellationToken::new();
    options.cancel = cancel.clone();
    let turn = tokio::spawn(generate_text(options));
    started.await.unwrap();
    cancel.cancel();
    assert!(matches!(turn.await.unwrap(), Err(LlmError::Cancelled)));
    tokio::time::timeout(Duration::from_secs(5), cancelled)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn reports_each_step_as_it_ends_with_the_tools_it_offered() {
    let other = tool("other", "", json!({"type": "object"}), |_, _| {
        async { Ok(json!(null)) }.boxed()
    });
    let model = Scripted::new(vec![
        Step::Reply(vec![call("c1", "echo", json!({}))]),
        Step::Reply(vec![text("done")]),
    ]);
    let mut options = options(model, ToolSet::new([echo(), other]));
    options.stop_when = vec![StopCondition::StepCount(5)];
    options.active_tools = Some(Arc::new(|step| {
        Some(if step == 0 {
            vec!["echo".to_string()]
        } else {
            vec!["echo".to_string(), "other".to_string()]
        })
    }));
    type Seen = Vec<(usize, Vec<String>)>;
    let seen: Arc<Mutex<Seen>> = Arc::default();
    let record = seen.clone();
    options.on_step = Some(Arc::new(move |step| {
        record
            .lock()
            .unwrap()
            .push((step.tool_calls().count(), step.tools.clone()));
    }));

    let result = generate_text(options.clone()).await.unwrap();
    assert_eq!(
        *seen.lock().unwrap(),
        vec![
            (1, vec!["echo".to_string()]),
            (0, vec!["echo".to_string(), "other".to_string()]),
        ]
    );
    assert_eq!(result.usage.input_tokens, 20);
}

#[tokio::test]
async fn a_streamed_turn_reports_each_step_and_its_tools_too() {
    let model = Scripted::new(vec![
        Step::Reply(vec![call("c1", "echo", json!({}))]),
        Step::Reply(vec![text("done")]),
    ]);
    let mut options = options(model, ToolSet::new([echo()]));
    options.stop_when = vec![StopCondition::StepCount(5)];
    let steps: Arc<Mutex<usize>> = Arc::default();
    let count = steps.clone();
    options.on_step = Some(Arc::new(move |_| *count.lock().unwrap() += 1));

    let events = collect(stream_text(options)).await;
    let offered: Vec<Vec<String>> = events
        .iter()
        .filter_map(|e| match e {
            StreamEvent::StepFinish { tools, .. } => Some(tools.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(offered, vec![vec!["echo".to_string()]; 2]);
    assert_eq!(*steps.lock().unwrap(), 2);
}
