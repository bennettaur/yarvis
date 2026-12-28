use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex};
use std::time::Duration as StdDuration;

use futures_util::future::BoxFuture;
use futures_util::{FutureExt, StreamExt, stream};
use tokio_util::sync::CancellationToken;
use yarvis_db::Timestamp;
use yarvis_llm::error::{ApiError, LlmError};
use yarvis_llm::model::{LanguageModel, ModelStream};
use yarvis_llm::testing::call_part;
use yarvis_llm::types::{
    AssistantPart, FinishReason, ModelEvent, ModelRequest, ModelResponse, Usage,
};
use yarvis_server::features::attention::service::AttentionCategory;
use yarvis_server::features::chat::service::{Role, get_messages, list_sessions};
use yarvis_server::features::chat::tool_family::ScheduledTaskOrigin;
use yarvis_server::features::heads_down::config::{HeadsDownConfig, save_heads_down_config};
use yarvis_server::features::heads_down::control::set_heads_down_stop_time;
use yarvis_server::features::heads_down::hub::HeadsDownStreamEvent;
use yarvis_server::features::heads_down::merge_feedback::{
    MergeFeedbackLoader, MergeFeedbackResult, MergeSubject,
};
use yarvis_server::features::heads_down::pass::{
    PassOptions, PassResult, REACHED_STOP_TIME, STOPPED_BY_USER, run_pass,
};
use yarvis_server::features::heads_down::reply_approvals::SEND_IT;
use yarvis_server::features::heads_down::routines::{
    reload_routines, routine_catalog, set_routine_enabled,
};
use yarvis_server::features::heads_down::service::{
    HeadsDownPass, HeadsDownRun, comments_by_stream, list_passes, pass_call_summaries,
    routine_history,
};
use yarvis_server::features::memory::embedder::Embedder;
use yarvis_server::features::scheduled_tasks::service::{
    ScheduleTaskInput, list_pending_wakes, schedule_task,
};
use yarvis_server::features::work_streams::service::{
    CreateStreamInput, LinkToStreamInput, UpdateOptions, UpdateStreamInput, WatchFields,
    create_stream, get_stream, link_to_stream, update_stream,
};
use yarvis_server::features::work_streams::types::{
    PrProvider, WorkStreamLinkRef, WorkStreamStatus,
};

use uuid::Uuid;

use super::*;

/// One model call: the parts it streams, a provider error inside the open
/// stream (which isn't retried), or nothing until the pass stops it, or
/// until it ends the turn after a while without finishing the pass.
#[derive(Clone)]
enum Turn {
    Parts(Vec<AssistantPart>),
    StreamError(LlmError),
    Hang(Option<StdDuration>),
}

/// Plays its turns in order, repeating the last, and keeps every streamed
/// request.
struct PassModel {
    turns: Vec<Turn>,
    reports_usage: bool,
    calls: Mutex<Vec<ModelRequest>>,
}

impl PassModel {
    fn new(turns: Vec<Turn>) -> Arc<Self> {
        Arc::new(Self {
            turns,
            reports_usage: true,
            calls: Mutex::default(),
        })
    }

    /// A provider that says nothing about tokens.
    fn without_usage(turns: Vec<Turn>) -> Arc<Self> {
        Arc::new(Self {
            turns,
            reports_usage: false,
            calls: Mutex::default(),
        })
    }

    fn calls(&self) -> Vec<ModelRequest> {
        self.calls.lock().unwrap().clone()
    }

    /// The `i`th call's system prompt and messages, as JSON.
    fn prompt(&self, i: usize) -> String {
        self.calls()
            .get(i)
            .map(|r| {
                format!(
                    "{}{}",
                    serde_json::to_string(&r.system).unwrap(),
                    serde_json::to_string(&*r.messages).unwrap()
                )
            })
            .unwrap_or_default()
    }

    /// Resolves once the pass has made its first model call, so the pass is running.
    async fn until_called(&self) {
        crate::common::until("the pass's first model call", || async {
            (!self.calls().is_empty()).then_some(())
        })
        .await;
    }

    fn tool_names(&self, i: usize) -> Vec<String> {
        self.calls()
            .get(i)
            .map(|r| r.tools.iter().map(|t| t.name.clone()).collect())
            .unwrap_or_default()
    }
}

fn finished(finish_reason: FinishReason, reports_usage: bool) -> Result<ModelEvent, LlmError> {
    Ok(ModelEvent::Finish {
        finish_reason,
        usage: if reports_usage {
            Usage {
                input_tokens: 10,
                output_tokens: 2,
                ..Usage::default()
            }
        } else {
            Usage::default()
        },
    })
}

impl LanguageModel for PassModel {
    fn provider(&self) -> &str {
        "test"
    }

    fn model_id(&self) -> &str {
        "test"
    }

    fn generate<'a>(
        &'a self,
        _request: &'a ModelRequest,
        _cancel: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<ModelResponse, LlmError>> {
        async {
            Ok(ModelResponse {
                content: vec![],
                finish_reason: FinishReason::Stop,
                usage: Usage::default(),
            })
        }
        .boxed()
    }

    fn stream<'a>(
        &'a self,
        request: &'a ModelRequest,
        _cancel: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<ModelStream, LlmError>> {
        let turn = {
            let mut calls = self.calls.lock().unwrap();
            calls.push(request.clone());
            let i = (calls.len() - 1).min(self.turns.len() - 1);
            self.turns[i].clone()
        };
        let reports_usage = self.reports_usage;
        async move {
            Ok(match turn {
                Turn::Parts(parts) => {
                    let calls_tools = parts
                        .iter()
                        .any(|p| matches!(p, AssistantPart::ToolCall(_)));
                    let mut events: Vec<Result<ModelEvent, LlmError>> = parts
                        .into_iter()
                        .map(|part| {
                            Ok(match part {
                                AssistantPart::Text { text } => ModelEvent::TextDelta(text),
                                AssistantPart::ToolCall(call) => ModelEvent::ToolCall(call),
                                AssistantPart::Reasoning(r) => ModelEvent::ReasoningDelta(r.text),
                            })
                        })
                        .collect();
                    let reason = if calls_tools {
                        FinishReason::ToolCalls
                    } else {
                        FinishReason::Stop
                    };
                    events.push(finished(reason, reports_usage));
                    stream::iter(events).boxed()
                }
                Turn::StreamError(error) => stream::iter(vec![Err(error)]).boxed(),
                Turn::Hang(None) => stream::pending().boxed(),
                Turn::Hang(Some(after)) => stream::once(async move {
                    tokio::time::sleep(after).await;
                    finished(FinishReason::Stop, reports_usage)
                })
                .boxed(),
            })
        }
        .boxed()
    }
}

fn parts(calls: Vec<AssistantPart>) -> Turn {
    Turn::Parts(calls)
}

/// A turn that ends the step with no calls.
fn stop() -> Turn {
    Turn::Parts(vec![])
}

/// A turn that ends the pass.
fn finish() -> Turn {
    parts(vec![call_part(
        "f1",
        "finish_pass",
        json!({ "sleepMinutes": 30, "reason": "done" }),
    )])
}

fn hanging() -> Turn {
    Turn::Hang(Some(StdDuration::from_secs(5)))
}

fn invalid_request() -> Turn {
    Turn::StreamError(LlmError::Api(ApiError {
        message: "invalid request".into(),
        status: Some(400),
        ..ApiError::default()
    }))
}

fn overloaded() -> Turn {
    Turn::StreamError(LlmError::Api(ApiError {
        message: "Overloaded".into(),
        error_type: Some("overloaded_error".into()),
        ..ApiError::default()
    }))
}

/// Any time counts as working hours, so the sleep doesn't depend on when the test runs.
fn base_config() -> HeadsDownConfig {
    HeadsDownConfig {
        min_sleep_minutes: 5,
        max_sleep_minutes: 120,
        idle_sleep_minutes: 60,
        working_hours: None,
        user_away_after_minutes: 120,
        pass_timeout_minutes: 20,
        provider: None,
        model: None,
        guidance: None,
        max_routines_per_pass: 0,
        ship_monitor_window_minutes: 60,
        ship_check_every_minutes: 15,
        ..HeadsDownConfig::default()
    }
}

async fn configured(config: HeadsDownConfig) -> Api {
    let api = Api::new().await;
    save_heads_down_config(&api.state.settings, config)
        .await
        .unwrap();
    api
}

async fn save(api: &Api, config: HeadsDownConfig) {
    save_heads_down_config(&api.state.settings, config)
        .await
        .unwrap();
}

async fn run(api: &Api, focus: Option<&str>) -> HeadsDownRun {
    start_run(api.db(), focus, StopAtChange::Keep)
        .await
        .unwrap()
}

async fn pass_with(api: &Api, run: &HeadsDownRun, options: PassOptions) -> PassResult {
    run_pass(&api.state, api.db(), run, options).await.unwrap()
}

async fn pass(api: &Api, run: &HeadsDownRun, model: &Arc<PassModel>) -> PassResult {
    pass_with(
        api,
        run,
        PassOptions {
            model: Some(model.clone()),
            ..PassOptions::default()
        },
    )
    .await
}

fn with_retries(model: &Arc<PassModel>, delays: &[u64]) -> PassOptions {
    PassOptions {
        model: Some(model.clone()),
        retry_delays: Some(
            delays
                .iter()
                .map(|ms| StdDuration::from_millis(*ms))
                .collect(),
        ),
        ..PassOptions::default()
    }
}

async fn passes(api: &Api) -> Vec<HeadsDownPass> {
    list_passes(api.db(), 50).await.unwrap()
}

async fn latest(api: &Api) -> HeadsDownPass {
    passes(api).await.into_iter().next().unwrap()
}

async fn stream(api: &Api, title: &str) -> Uuid {
    create_stream(api.db(), CreateStreamInput::new(title))
        .await
        .unwrap()
        .id
}

fn ask_which_channel(stream: Uuid) -> AssistantPart {
    call_part(
        "c1",
        "ask_user",
        json!({ "question": "Which channel?", "situation": "The billing PR is ready", "streamId": stream }),
    )
}

async fn patch(db: &PgPool, stream: Uuid, patch: UpdateStreamInput) {
    update_stream(db, stream, patch, UpdateOptions::default())
        .await
        .unwrap()
        .unwrap();
}

async fn set_paused(db: &PgPool, stream: Uuid, paused: bool) {
    let input = UpdateStreamInput {
        paused: Some(paused),
        ..UpdateStreamInput::default()
    };
    patch(db, stream, input).await;
}

async fn close(db: &PgPool, stream: Uuid) {
    let input = UpdateStreamInput {
        status: Some(WorkStreamStatus::Done),
        ..UpdateStreamInput::default()
    };
    patch(db, stream, input).await;
}

/// The routines folder this test's state reads, made ready for files.
fn routines_dir(api: &Api) -> std::path::PathBuf {
    let dir = api.state.heads_down.routines.dir.clone();
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A merge-feedback loader that answers `unchecked`, recording what it was asked.
fn recording_loader(
    unchecked: Option<&str>,
) -> (MergeFeedbackLoader, Arc<Mutex<Vec<MergeSubject>>>) {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let unchecked = unchecked.map(str::to_string);
    let seen = asked.clone();
    let loader: MergeFeedbackLoader = Arc::new(move |subject| {
        seen.lock().unwrap().push(subject);
        let unchecked = unchecked.clone();
        async move {
            MergeFeedbackResult {
                prs: vec![],
                unchecked,
                checked: None,
            }
        }
        .boxed()
    });
    (loader, asked)
}

const PASS_WORKSPACE_ID: &str = "11111111-1111-4111-8111-111111111111";

mod a_heads_down_pass {
    use super::*;

    #[tokio::test]
    async fn reads_a_comment_with_its_stream_and_keeps_it_while_the_stream_is_open() {
        let api = configured(base_config()).await;
        let db = api.db();
        let run = run(&api, Some("ship billing")).await;
        let stream = stream(&api, "Invoice export").await;
        add_stream_comment(db, stream, "Ask Sam to review")
            .await
            .unwrap();
        let model = PassModel::new(vec![finish(), stop()]);

        pass(&api, &run, &model).await;
        let first = model.prompt(0);
        assert!(first.contains("New comments the user left on particular work streams"));
        assert!(first.contains(&format!("Stream {stream} (active)")));
        assert!(first.contains("Ask Sam to review"));
        assert!(!first.contains("New messages from the user"));
        let shown = comments_by_stream(db, &[stream], 10).await.unwrap();
        assert!(shown[&stream][0].seen_at.is_some());

        stop_run(db).await.unwrap();
        let run = start_run(db, Some("a later run"), StopAtChange::Keep)
            .await
            .unwrap();
        let later = PassModel::new(vec![finish(), stop()]);
        pass(&api, &run, &later).await;
        assert!(!later.prompt(0).contains("New comments the user left"));
        assert!(later.prompt(0).contains("Earlier comments the user left"));

        close(db, stream).await;
        let after_close = PassModel::new(vec![finish(), stop()]);
        pass(&api, &run, &after_close).await;
        assert!(!after_close.prompt(0).contains("Ask Sam to review"));
    }

    #[tokio::test]
    async fn holds_a_paused_streams_comments_until_it_resumes() {
        let api = configured(base_config()).await;
        let db = api.db();
        let run = run(&api, Some("ship billing")).await;
        let stream = stream(&api, "Invoice export").await;
        set_paused(db, stream, true).await;
        add_stream_comment(db, stream, "Ask Sam to review")
            .await
            .unwrap();
        let model = PassModel::new(vec![finish(), stop()]);
        pass(&api, &run, &model).await;
        assert!(!model.prompt(0).contains("Ask Sam to review"));
        let shown = comments_by_stream(db, &[stream], 10).await.unwrap();
        assert!(shown[&stream][0].seen_at.is_none());

        set_paused(db, stream, false).await;
        let resumed = PassModel::new(vec![finish(), stop()]);
        pass(&api, &run, &resumed).await;
        assert!(resumed.prompt(0).contains("Ask Sam to review"));

        set_paused(db, stream, true).await;
        let paused_again = PassModel::new(vec![finish(), stop()]);
        pass(&api, &run, &paused_again).await;
        assert!(!paused_again.prompt(0).contains("Ask Sam to review"));
    }

    #[tokio::test]
    async fn still_reads_a_comment_left_as_its_stream_closed() {
        let api = configured(base_config()).await;
        let db = api.db();
        let run = run(&api, Some("ship billing")).await;
        let stream = stream(&api, "Invoice export").await;
        add_stream_comment(db, stream, "Also update the docs")
            .await
            .unwrap();
        close(db, stream).await;
        let model = PassModel::new(vec![finish(), stop()]);
        pass(&api, &run, &model).await;
        let prompt = model.prompt(0);
        assert!(prompt.contains(&format!("Stream {stream} (done)")));
        assert!(prompt.contains("Also update the docs"));
    }

    #[tokio::test]
    async fn asks_without_waiting_queues_what_needs_approval_and_ends_with_notes_and_a_sleep() {
        let api = configured(base_config()).await;
        let db = api.db();
        let run = run(&api, Some("ship billing")).await;
        let stream = stream(&api, "ship billing").await;
        add_message(db, "Prioritise the billing PR").await.unwrap();
        let model = PassModel::new(vec![
            parts(vec![
                call_part(
                    "c1",
                    "ask_user",
                    json!({
                        "question": "Where should I ask for review?",
                        "situation": "The billing PR is ready",
                        "streamId": stream,
                        "options": ["#billing-reviews", "ask Sam"],
                    }),
                ),
                call_part(
                    "c2",
                    "archive_workspace",
                    json!({ "workspaceId": PASS_WORKSPACE_ID, "callReason": "the work is merged" }),
                ),
                call_part(
                    "c3",
                    "finish_pass",
                    json!({ "notes": "Asked where to request review.", "sleepMinutes": 10, "reason": "waiting on the user" }),
                ),
            ]),
            stop(),
        ]);

        let result = pass(&api, &run, &model).await;

        let questions: Vec<(String, Option<String>, String)> = sqlx::query_as(
            "SELECT kind::text, action, status::text FROM heads_down_questions q ORDER BY q.kind",
        )
        .fetch_all(db)
        .await
        .unwrap();
        assert_eq!(
            questions,
            [
                ("question".into(), None, "open".into()),
                (
                    "approval".into(),
                    Some("archive_workspace".into()),
                    "open".into()
                ),
            ]
        );
        let stream = get_stream(db, stream).await.unwrap().unwrap().stream;
        assert_eq!(stream.status, WorkStreamStatus::WaitingOnUser);
        assert!(unseen_messages(db, 20).await.unwrap().is_empty());

        let pass = latest(&api).await;
        assert_eq!(
            pass.notes.as_deref(),
            Some("Asked where to request review.")
        );
        assert_eq!(pass.error, None);
        // Every stream now waits on the user, so it sleeps at least the idle time.
        assert_eq!(result.sleep_minutes, 60);
        assert!(
            result.sleep_reason.contains("every stream is waiting"),
            "{}",
            result.sleep_reason
        );
        // The pass's transcript is a hidden session, kept out of the chat list.
        assert!(list_sessions(db).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn is_told_of_a_reply_the_user_agreed_to_until_it_is_posted() {
        let api = configured(base_config()).await;
        let db = api.db();
        let run = run(&api, None).await;
        let args = json!({ "channel_id": "C1", "text": "Up in five minutes" });
        let asked = ask_question(
            db,
            &QuestionInput {
                action: Some("mcp:work:slack_post_message".into()),
                tool_args: Some(args),
                ..QuestionInput::question("Send this message?")
            },
        )
        .await
        .unwrap();
        let answer = AnswerInput {
            choice: Some(SEND_IT.into()),
            answer: None,
        };
        answer_question(db, asked.id, &answer).await.unwrap();

        // Two passes, as when the first stops before it posts.
        for _ in 0..2 {
            let model = PassModel::new(vec![stop()]);
            pass(&api, &run, &model).await;
            assert!(model.prompt(0).contains("Up in five minutes"));
        }
        sqlx::query("UPDATE heads_down_questions SET used_at = now()")
            .execute(db)
            .await
            .unwrap();
        let model = PassModel::new(vec![stop()]);
        pass(&api, &run, &model).await;
        assert!(!model.prompt(0).contains("Up in five minutes"));
    }

    #[tokio::test]
    async fn records_a_pass_that_ended_without_finish_pass_as_an_error_and_sleeps_as_if_idle() {
        let api = configured(base_config()).await;
        let run = run(&api, None).await;
        stream(&api, "ship billing").await;

        let result = pass(&api, &run, &PassModel::new(vec![stop()])).await;

        assert!(latest(&api).await.error.is_some());
        assert_eq!(result.sleep_minutes, 60);
    }

    #[tokio::test]
    async fn stops_a_pass_that_runs_past_its_timeout_and_records_it_as_out_of_time() {
        let api = configured(base_config()).await;
        let run = run(&api, None).await;

        pass_with(
            &api,
            &run,
            PassOptions {
                model: Some(PassModel::new(vec![hanging()])),
                timeout: Some(StdDuration::from_millis(50)),
                ..PassOptions::default()
            },
        )
        .await;

        let error = latest(&api).await.error.unwrap();
        assert!(error.contains("ran out of time"), "{error}");
    }

    #[tokio::test]
    async fn keeps_what_a_pass_did_when_the_provider_fails_it_part_way() {
        let api = configured(base_config()).await;
        let db = api.db();
        let run = run(&api, None).await;
        let stream = stream(&api, "ship billing").await;
        let model = PassModel::new(vec![
            parts(vec![
                ask_which_channel(stream),
                call_part("c2", "get_work_stream", json!({ "streamId": "not-a-uuid" })),
            ]),
            invalid_request(),
        ]);

        pass_with(&api, &run, with_retries(&model, &[0, 0])).await;

        let pass = latest(&api).await;
        let error = pass.error.clone().unwrap();
        assert!(error.contains("invalid request"), "{error}");
        let session = pass.chat_session_id.unwrap();
        let transcript = get_messages(db, session).await.unwrap();
        let kept = transcript
            .iter()
            .find(|m| m.role == Role::Assistant)
            .unwrap();
        assert!(
            kept.content.contains("Failed here: invalid request"),
            "{}",
            kept.content
        );
        let calls: Vec<(String, String)> = kept
            .tool_calls
            .as_ref()
            .unwrap()
            .iter()
            .map(|c| {
                (
                    c.name.clone(),
                    json!(c.status).as_str().unwrap().to_string(),
                )
            })
            .collect();
        assert_eq!(
            calls,
            [
                ("ask_user".into(), "ok".into()),
                ("get_work_stream".into(), "error".into())
            ]
        );
        // Not a provider hiccup, so it isn't tried again.
        assert_eq!(model.calls().len(), 2);

        let summaries = pass_call_summaries(db, &[session]).await.unwrap();
        let summary = &summaries[&session];
        assert_eq!(summary.call_count, 2);
        let failed: Vec<Option<String>> = summary
            .failed_calls
            .iter()
            .map(|c| c.name.clone())
            .collect();
        assert_eq!(failed, [Some("get_work_stream".to_string())]);
    }

    #[tokio::test]
    async fn picks_a_pass_up_again_after_a_transient_provider_error_telling_it_which_calls_went_through()
     {
        let api = configured(base_config()).await;
        let db = api.db();
        let run = run(&api, None).await;
        let stream = stream(&api, "ship billing").await;
        let model = PassModel::new(vec![
            parts(vec![ask_which_channel(stream)]),
            overloaded(),
            parts(vec![call_part(
                "c2",
                "finish_pass",
                json!({ "notes": "Asked.", "sleepMinutes": 10, "reason": "waiting" }),
            )]),
            stop(),
        ]);

        pass_with(&api, &run, with_retries(&model, &[0, 0])).await;

        let pass = latest(&api).await;
        assert_eq!(pass.notes.as_deref(), Some("Asked."));
        assert_eq!(pass.error, None);
        let session = pass.chat_session_id.unwrap();
        let transcript = get_messages(db, session).await.unwrap();
        let users: Vec<&str> = transcript
            .iter()
            .filter(|m| m.role == Role::User)
            .map(|m| m.content.as_str())
            .collect();
        let retry_prompt = users[1];
        assert!(retry_prompt.contains("Overloaded"), "{retry_prompt}");
        assert!(retry_prompt.contains("done: ask_user"), "{retry_prompt}");
        // The first attempt's calls are kept, then the retry's own.
        let replies: Vec<_> = transcript
            .iter()
            .filter(|m| m.role == Role::Assistant)
            .collect();
        assert!(
            replies[0].content.contains("Failed here: Overloaded"),
            "{}",
            replies[0].content
        );
        let names: Vec<&str> = replies[0]
            .tool_calls
            .as_ref()
            .unwrap()
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(names, ["ask_user"]);
        // Three of the four model calls answered, over both of the pass's turns.
        crate::common::until("the pass's token use", || async {
            let listed = api.get("/api/heads-down/passes").await.1;
            let usage = &listed[0]["usage"];
            (usage["inputTokens"] == 30).then(|| {
                assert_eq!(usage["outputTokens"], 6);
                assert_eq!(usage["costUsd"], Value::Null);
                assert_eq!(usage["models"], json!(["test"]));
                assert_eq!(usage["steps"], 3);
                assert_eq!(
                    usage["toolsOffered"],
                    model.calls()[0]
                        .tools
                        .len()
                        .max(model.calls()[2].tools.len())
                );
            })
        })
        .await;
        // The retry's first model call is the one that sees the list.
        assert!(model.prompt(2).contains("done: ask_user"));
        let summaries = pass_call_summaries(db, &[session]).await.unwrap();
        assert_eq!(summaries[&session].call_count, 2);
        assert!(summaries[&session].failed_calls.is_empty());
    }

    #[tokio::test]
    async fn shows_no_usage_when_the_provider_reports_none() {
        let api = configured(base_config()).await;
        let run = run(&api, None).await;
        pass(
            &api,
            &run,
            &PassModel::without_usage(vec![finish(), stop()]),
        )
        .await;
        // Its count would have been stored before the next pass's.
        pass(&api, &run, &PassModel::new(vec![finish(), stop()])).await;
        crate::common::until("the second pass's token use", || async {
            let listed = api.get("/api/heads-down/passes").await.1;
            (!listed[0]["usage"].is_null()).then(|| assert_eq!(listed[1]["usage"], Value::Null))
        })
        .await;
    }

    #[tokio::test]
    async fn records_the_failure_once_its_retries_run_out() {
        let api = configured(base_config()).await;
        let run = run(&api, None).await;
        stream(&api, "ship billing").await;
        let model = PassModel::new(vec![overloaded()]);

        let result = pass_with(&api, &run, with_retries(&model, &[0, 0])).await;

        assert_eq!(model.calls().len(), 3);
        let passes = passes(&api).await;
        assert_eq!(passes.len(), 1);
        let error = passes[0].error.clone().unwrap();
        assert!(error.contains("Overloaded"), "{error}");
        assert_eq!(result.sleep_minutes, 60);
    }

    #[tokio::test]
    async fn doesnt_retry_or_count_as_failed_when_the_provider_fails_after_finish_pass() {
        let api = configured(base_config()).await;
        let run = run(&api, None).await;
        stream(&api, "ship billing").await;
        let model = PassModel::new(vec![
            parts(vec![call_part(
                "c1",
                "finish_pass",
                json!({ "notes": "All waiting.", "sleepMinutes": 30, "reason": "idle" }),
            )]),
            overloaded(),
        ]);

        pass_with(&api, &run, with_retries(&model, &[0, 0])).await;

        assert_eq!(model.calls().len(), 2);
        let pass = latest(&api).await;
        assert_eq!(pass.notes.as_deref(), Some("All waiting."));
        assert_eq!(pass.error, None);
    }

    #[tokio::test]
    async fn stops_at_once_when_the_user_stops_it_while_it_waits_to_retry() {
        let api = configured(base_config()).await;
        let run = run(&api, None).await;
        stream(&api, "ship billing").await;
        let model = PassModel::new(vec![overloaded()]);
        let state = api.state.clone();
        let failed = model.clone();
        let stopper = tokio::spawn(async move {
            failed.until_called().await;
            state.heads_down.abort_pass();
            std::time::Instant::now()
        });

        let result = pass_with(&api, &run, with_retries(&model, &[60_000])).await;
        let stopped_at = stopper.await.unwrap();

        assert!(stopped_at.elapsed() < StdDuration::from_secs(5));
        assert_eq!(model.calls().len(), 1);
        assert_eq!(result.sleep_reason, STOPPED_BY_USER);
        let pass = latest(&api).await;
        assert_eq!(pass.error, None);
        let transcript = get_messages(api.db(), pass.chat_session_id.unwrap())
            .await
            .unwrap();
        assert_eq!(
            transcript.iter().filter(|m| m.role == Role::User).count(),
            1
        );
    }

    #[tokio::test]
    async fn tells_the_next_pass_what_a_failed_one_got_through() {
        let api = configured(base_config()).await;
        let run = run(&api, None).await;
        let stream = stream(&api, "ship billing").await;
        let failing = PassModel::new(vec![
            parts(vec![ask_which_channel(stream)]),
            invalid_request(),
        ]);
        pass_with(&api, &run, with_retries(&failing, &[0, 0])).await;

        let next = PassModel::new(vec![stop()]);
        pass(&api, &run, &next).await;

        let prompt = next.prompt(0);
        assert!(
            prompt.contains("The last pass failed before it finished"),
            "{prompt}"
        );
        assert!(prompt.contains("Error: invalid request"), "{prompt}");
        assert!(prompt.contains("done: ask_user"), "{prompt}");
    }

    const SHOWN_BEFORE: &str = "already shown to a pass that didn't finish";

    /// A pass that makes one call, then hits an error it can't retry.
    fn fails_after_a_call() -> Arc<PassModel> {
        PassModel::new(vec![
            parts(vec![call_part("c1", "list_work_streams", json!({}))]),
            invalid_request(),
        ])
    }

    fn finish_with_notes(notes: &str) -> Arc<PassModel> {
        PassModel::new(vec![
            parts(vec![call_part(
                "f1",
                "finish_pass",
                json!({ "notes": notes, "sleepMinutes": 30, "reason": "done" }),
            )]),
            stop(),
        ])
    }

    #[tokio::test]
    async fn gives_an_answer_to_every_pass_until_one_finishes_saying_it_was_shown_before() {
        let api = configured(base_config()).await;
        let run = run(&api, None).await;
        let question = ask_question(api.db(), &QuestionInput::question("Which channel?"))
            .await
            .unwrap();
        answer(api.db(), question.id, choice("#billing-reviews"))
            .await
            .unwrap();

        // No model read it, so the next pass gets it as new.
        let unread = PassModel::new(vec![invalid_request()]);
        pass_with(&api, &run, with_retries(&unread, &[])).await;
        assert!(unread.prompt(0).contains("Answer: #billing-reviews"));

        let failing = fails_after_a_call();
        pass_with(&api, &run, with_retries(&failing, &[])).await;
        assert!(failing.prompt(0).contains("Answer: #billing-reviews"));
        assert!(!failing.prompt(0).contains(SHOWN_BEFORE));

        // The next failure hides the call from "the last pass failed".
        let failing_again = PassModel::new(vec![invalid_request()]);
        pass_with(&api, &run, with_retries(&failing_again, &[])).await;

        let next = PassModel::new(vec![finish(), stop()]);
        pass(&api, &run, &next).await;
        assert!(next.prompt(0).contains("Answer: #billing-reviews"));
        assert!(next.prompt(0).contains(SHOWN_BEFORE));
        assert!(next.prompt(0).contains("Other calls made since"));
        assert!(next.prompt(0).contains("- done: list_work_streams("));

        let after = PassModel::new(vec![finish(), stop()]);
        pass(&api, &run, &after).await;
        assert!(!after.prompt(0).contains("#billing-reviews"));
    }

    #[tokio::test]
    async fn gives_an_answer_that_came_during_a_pass_to_the_next_one_as_new() {
        let api = configured(base_config()).await;
        let run = run(&api, None).await;
        let question = ask_question(api.db(), &QuestionInput::question("Which channel?"))
            .await
            .unwrap();
        let model = PassModel::new(vec![
            Turn::Hang(Some(StdDuration::from_millis(500))),
            finish(),
        ]);
        let (db, running) = (api.db().clone(), model.clone());
        let answering = tokio::spawn(async move {
            running.until_called().await;
            answer(&db, question.id, choice("#billing-reviews"))
                .await
                .unwrap();
        });
        pass(&api, &run, &model).await;
        answering.await.unwrap();

        let next = PassModel::new(vec![finish(), stop()]);
        pass(&api, &run, &next).await;
        assert!(next.prompt(0).contains("Answer: #billing-reviews"));
        assert!(!next.prompt(0).contains(SHOWN_BEFORE));
    }

    #[tokio::test]
    async fn gives_an_answer_again_after_the_user_stops_the_pass_that_had_it() {
        let api = configured(base_config()).await;
        let run = run(&api, None).await;
        let question = ask_question(api.db(), &QuestionInput::question("Which channel?"))
            .await
            .unwrap();
        answer(api.db(), question.id, choice("#billing-reviews"))
            .await
            .unwrap();
        let model = PassModel::new(vec![Turn::Hang(None)]);
        let (state, running) = (api.state.clone(), model.clone());
        let stopper = tokio::spawn(async move {
            running.until_called().await;
            state.heads_down.abort_pass();
        });
        pass(&api, &run, &model).await;
        stopper.await.unwrap();

        let next = PassModel::new(vec![finish(), stop()]);
        pass(&api, &run, &next).await;
        assert!(next.prompt(0).contains("Answer: #billing-reviews"));
    }

    #[tokio::test]
    async fn says_a_repeated_approvals_call_was_already_started() {
        let api = configured(base_config()).await;
        let run = run(&api, None).await;
        let args = json!({ "workspaceId": PASS_WORKSPACE_ID });
        let question = ask_question(api.db(), &approval("archive_workspace", args.clone()))
            .await
            .unwrap();
        answer(api.db(), question.id, choice("approve"))
            .await
            .unwrap();
        assert!(
            spend_approval(api.db(), "archive_workspace", None, &args, run.started_at.0)
                .await
                .unwrap()
        );
        let model = PassModel::new(vec![finish(), stop()]);
        pass(&api, &run, &model).await;
        assert!(model.prompt(0).contains("its call was already started"));
        assert!(!model.prompt(0).contains("Calls the user approved"));
    }

    #[tokio::test]
    async fn tells_the_next_pass_about_a_question_the_user_dismissed() {
        let api = configured(base_config()).await;
        let run = run(&api, None).await;
        let question = ask_question(api.db(), &QuestionInput::question("Which channel?"))
            .await
            .unwrap();
        dismiss_question(api.db(), question.id).await.unwrap();

        let model = PassModel::new(vec![finish(), stop()]);
        pass(&api, &run, &model).await;
        assert!(model.prompt(0).contains("The user dismissed these"));
        assert!(model.prompt(0).contains("Which channel?"));

        let after = PassModel::new(vec![finish(), stop()]);
        pass(&api, &run, &after).await;
        assert!(!after.prompt(0).contains("Which channel?"));
    }

    #[tokio::test]
    async fn doesnt_say_the_user_dismissed_approvals_retired_because_the_tool_changed() {
        let api = configured(base_config()).await;
        let run = run(&api, None).await;
        let ask = async |hash: &str| {
            let input = QuestionInput {
                tool_hash: Some(hash.into()),
                ..approval("mcp:slack:post_message", json!({ "text": "hi" }))
            };
            ask_question(api.db(), &input).await.unwrap().id
        };
        // The first is retired while open, the second once answered.
        ask("h1").await;
        let second = ask("h2").await;
        answer(api.db(), second, choice("approve")).await.unwrap();
        ask("h3").await;
        let statuses: Vec<String> =
            sqlx::query_scalar("SELECT status::text FROM heads_down_questions ORDER BY created_at")
                .fetch_all(api.db())
                .await
                .unwrap();
        assert_eq!(statuses, ["dismissed", "dismissed", "open"]);

        let model = PassModel::new(vec![finish(), stop()]);
        pass(&api, &run, &model).await;
        assert!(model.prompt(0).contains("Still waiting on the user"));
        assert!(!model.prompt(0).contains("The user dismissed these"));
    }

    #[tokio::test]
    async fn keeps_showing_the_last_notes_left_after_passes_that_left_none() {
        let api = configured(base_config()).await;
        let run = run(&api, None).await;
        pass(&api, &run, &finish_with_notes("Sam reviews billing PRs.")).await;
        pass_with(
            &api,
            &run,
            with_retries(&PassModel::new(vec![invalid_request()]), &[]),
        )
        .await;
        pass(&api, &run, &PassModel::new(vec![finish(), stop()])).await;

        let next = finish_with_notes("Asked Sam.");
        pass(&api, &run, &next).await;
        assert!(next.prompt(0).contains("Sam reviews billing PRs."));

        let after = PassModel::new(vec![finish(), stop()]);
        pass(&api, &run, &after).await;
        assert!(after.prompt(0).contains("Asked Sam."));
        assert!(!after.prompt(0).contains("Sam reviews billing PRs."));
    }

    #[tokio::test]
    async fn keeps_its_tools_mounted_for_as_long_as_it_runs() {
        let api = configured(base_config()).await;
        let run = run(&api, None).await;
        let model = PassModel::new(vec![Turn::Hang(None)]);
        let (state, db, running) = (api.state.clone(), api.db().clone(), model.clone());
        let hours_later = std::time::Instant::now() + StdDuration::from_secs(4 * 60 * 60);
        let checker = tokio::spawn(async move {
            running.until_called().await;
            let session: Uuid = sqlx::query_scalar("SELECT chat_session_id FROM heads_down_passes")
                .fetch_one(&db)
                .await
                .unwrap();
            let mounted = state
                .mounted_tools
                .active_at(&session.to_string(), hours_later);
            state.heads_down.abort_pass();
            (session.to_string(), mounted)
        });
        pass(&api, &run, &model).await;
        let (session, mounted) = checker.await.unwrap();
        assert!(mounted.contains(&"builtin:list_work_streams".to_string()));
        assert!(api.state.mounted_tools.active(&session).is_empty());
    }

    #[tokio::test]
    async fn hands_the_pass_the_users_guidance_and_shows_the_merge_it_announces() {
        let api = configured(HeadsDownConfig {
            guidance: Some("Merging docs PRs in acme/docs is fine any time.".into()),
            ..base_config()
        })
        .await;
        let run = run(&api, None).await;
        let model = PassModel::new(vec![
            parts(vec![
                call_part(
                    "m1",
                    "announce_merge",
                    json!({ "repo": "acme/docs", "number": 4, "risk": "low", "why": "Docs only" }),
                ),
                call_part(
                    "m2",
                    "finish_pass",
                    json!({ "sleepMinutes": 30, "reason": "merged" }),
                ),
            ]),
            stop(),
        ]);
        let (loader, _) = recording_loader(None);

        pass_with(
            &api,
            &run,
            PassOptions {
                model: Some(model.clone()),
                merge_feedback: Some(loader),
                ..PassOptions::default()
            },
        )
        .await;

        assert!(
            model
                .prompt(0)
                .contains("Merging docs PRs in acme/docs is fine any time.")
        );
        let (title, payload): (String, Value) =
            sqlx::query_as("SELECT title, payload FROM attention_items WHERE kind::text = 'info'")
                .fetch_one(api.db())
                .await
                .unwrap();
        assert_eq!(title, "Heads down is merging acme/docs#4");
        assert_eq!(payload["headsDownMerge"]["risk"], "low");
        assert_eq!(payload["headsDownMerge"]["number"], 4);
    }

    #[tokio::test]
    async fn checks_a_merge_it_announces_for_open_review_feedback_and_holds_it() {
        let api = configured(base_config()).await;
        let run = run(&api, None).await;
        let model = PassModel::new(vec![
            parts(vec![
                call_part(
                    "m1",
                    "announce_merge",
                    json!({ "repo": "acme/docs", "number": 4, "risk": "low", "why": "Docs only" }),
                ),
                call_part(
                    "m2",
                    "finish_pass",
                    json!({ "sleepMinutes": 30, "reason": "held" }),
                ),
            ]),
            stop(),
        ]);
        let (loader, asked) = recording_loader(Some("no token"));

        pass_with(
            &api,
            &run,
            PassOptions {
                model: Some(model.clone()),
                merge_feedback: Some(loader),
                ..PassOptions::default()
            },
        )
        .await;

        assert_eq!(
            *asked.lock().unwrap(),
            [MergeSubject::Pr {
                repo: "acme/docs".into(),
                number: 4,
                github_only: false
            }]
        );
        assert!(model.prompt(1).contains("Not announced"));
        let infos: i64 =
            sqlx::query_scalar("SELECT count(*) FROM attention_items WHERE kind::text = 'info'")
                .fetch_one(api.db())
                .await
                .unwrap();
        assert_eq!(infos, 0);
    }

    #[tokio::test]
    async fn gives_the_next_pass_the_directions_the_user_denied_a_held_merge_with() {
        let api = configured(base_config()).await;
        let run = run(&api, None).await;
        let instruction = "Merge the PR now.";
        let asks = PassModel::new(vec![
            parts(vec![
                call_part(
                    "s1",
                    "send_workspace_instruction",
                    json!({
                        "workspaceId": PASS_WORKSPACE_ID,
                        "instruction": instruction,
                        "callReason": "it is approved",
                    }),
                ),
                call_part(
                    "s2",
                    "finish_pass",
                    json!({ "sleepMinutes": 30, "reason": "merging" }),
                ),
            ]),
            stop(),
        ]);
        let (loader, _) = recording_loader(Some("no token"));
        pass_with(
            &api,
            &run,
            PassOptions {
                model: Some(asks),
                merge_feedback: Some(loader),
                ..PassOptions::default()
            },
        )
        .await;

        let held: Uuid = sqlx::query_scalar("SELECT id FROM heads_down_questions")
            .fetch_one(api.db())
            .await
            .unwrap();
        answer_question(
            api.db(),
            held,
            &AnswerInput {
                choice: Some("deny".into()),
                answer: Some("Fix the null check first".into()),
            },
        )
        .await
        .unwrap();

        let next = PassModel::new(vec![stop()]);
        pass(&api, &run, &next).await;
        let prompt = next.prompt(0);
        assert!(prompt.contains("Answer: deny (Fix the null check first)"));
        assert!(prompt.contains("so it is held"));
        assert!(prompt.contains(instruction));
    }

    #[tokio::test]
    async fn checks_a_merge_the_pass_tells_a_session_to_make_and_holds_it_for_the_user() {
        let api = configured(base_config()).await;
        let run = run(&api, None).await;
        let model = PassModel::new(vec![
            parts(vec![
                call_part(
                    "s1",
                    "send_workspace_instruction",
                    json!({
                        "workspaceId": PASS_WORKSPACE_ID,
                        "instruction": "Merge the PR now.",
                        "callReason": "it is approved",
                    }),
                ),
                call_part(
                    "s2",
                    "finish_pass",
                    json!({ "sleepMinutes": 30, "reason": "merging" }),
                ),
            ]),
            stop(),
        ]);
        let (loader, asked) = recording_loader(Some("no token"));

        pass_with(
            &api,
            &run,
            PassOptions {
                model: Some(model.clone()),
                merge_feedback: Some(loader),
                ..PassOptions::default()
            },
        )
        .await;

        assert_eq!(
            *asked.lock().unwrap(),
            [MergeSubject::Workspace {
                workspace_id: PASS_WORKSPACE_ID.parse().unwrap(),
                names_other_prs: false
            }]
        );
        let payload: Value = sqlx::query_scalar(
            "SELECT payload FROM attention_items WHERE kind::text = 'permission'",
        )
        .fetch_one(api.db())
        .await
        .unwrap();
        assert_eq!(payload["headsDownMergeReview"]["unchecked"], "no token");
    }

    #[tokio::test]
    async fn records_a_pass_for_a_run_already_stopped_as_stopped_by_the_user_not_failed() {
        let api = configured(base_config()).await;
        let run = run(&api, None).await;
        sqlx::query("UPDATE heads_down_runs SET status = 'stopped', stopped_at = now()")
            .execute(api.db())
            .await
            .unwrap();

        let result = pass(&api, &run, &PassModel::new(vec![stop()])).await;

        assert_eq!(latest(&api).await.error, None);
        assert_eq!(result.sleep_reason, STOPPED_BY_USER);
    }

    #[tokio::test]
    async fn records_a_pass_for_a_paused_run_as_stopped_by_the_user_not_failed() {
        let api = configured(base_config()).await;
        let run = run(&api, None).await;
        pause_run(api.db()).await.unwrap();

        let result = pass(&api, &run, &PassModel::new(vec![stop()])).await;

        assert_eq!(latest(&api).await.error, None);
        assert_eq!(result.sleep_reason, STOPPED_BY_USER);
    }

    async fn run_stopping_in(api: &Api, ms: i64) -> HeadsDownRun {
        start_run(
            api.db(),
            None,
            StopAtChange::Set(Some(Utc::now() + Duration::milliseconds(ms))),
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn doesnt_start_a_pass_a_moment_before_the_runs_stop_time() {
        let api = configured(base_config()).await;
        let run = run_stopping_in(&api, 500).await;

        let result = pass(&api, &run, &PassModel::new(vec![hanging()])).await;

        assert_eq!(result.sleep_reason, REACHED_STOP_TIME);
    }

    #[tokio::test]
    async fn ends_a_pass_at_the_runs_stop_time_as_reaching_it_rather_than_failing() {
        let api = configured(base_config()).await;
        let run = run_stopping_in(&api, 1_500).await;

        let result = pass(&api, &run, &PassModel::new(vec![hanging()])).await;

        assert_eq!(latest(&api).await.error, None);
        assert_eq!(result.sleep_reason, REACHED_STOP_TIME);
    }

    #[tokio::test]
    async fn ends_a_pass_at_a_stop_time_set_while_it_runs() {
        let api = configured(base_config()).await;
        let run = run(&api, None).await;
        let model = PassModel::new(vec![hanging()]);
        let state = api.state.clone();
        let db = api.db().clone();
        let running = model.clone();
        let setter = tokio::spawn(async move {
            running.until_called().await;
            set_heads_down_stop_time(
                &state,
                &db,
                Some(Utc::now() + Duration::milliseconds(1_200)),
            )
            .await
            .unwrap();
        });

        let result = pass(&api, &run, &model).await;
        setter.await.unwrap();

        assert_eq!(result.sleep_reason, REACHED_STOP_TIME);
    }

    #[tokio::test]
    async fn lets_a_pass_run_on_when_its_stop_time_is_cleared_while_it_runs() {
        let api = configured(base_config()).await;
        let run = run(&api, None).await;
        let model = PassModel::new(vec![Turn::Hang(Some(StdDuration::from_millis(2_500)))]);
        let state = api.state.clone();
        let db = api.db().clone();
        let running = model.clone();
        // Set once the pass runs, so the pass can't spend it getting ready.
        let clearer = tokio::spawn(async move {
            running.until_called().await;
            set_heads_down_stop_time(
                &state,
                &db,
                Some(Utc::now() + Duration::milliseconds(1_200)),
            )
            .await
            .unwrap();
            set_heads_down_stop_time(&state, &db, None).await.unwrap();
        });

        let result = pass(&api, &run, &model).await;
        clearer.await.unwrap();

        // It went on until the model ended the turn, past the old stop time.
        assert_ne!(result.sleep_reason, REACHED_STOP_TIME);
        assert!(latest(&api).await.error.is_some());
    }

    /// The run the loop handed the pass is from before the pass got ready, and
    /// a stop time changed meanwhile reaches no handler.
    #[tokio::test]
    async fn ends_a_pass_at_a_stop_time_set_while_it_got_ready() {
        let api = configured(base_config()).await;
        let read_earlier = run(&api, None).await;
        run_stopping_in(&api, 1_200).await;

        let result = pass(&api, &read_earlier, &PassModel::new(vec![hanging()])).await;

        assert_eq!(result.sleep_reason, REACHED_STOP_TIME);
    }

    #[tokio::test]
    async fn lets_a_pass_run_on_when_its_stop_time_was_cleared_while_it_got_ready() {
        let api = configured(base_config()).await;
        let read_earlier = run_stopping_in(&api, 1_500).await;
        start_run(api.db(), None, StopAtChange::Set(None))
            .await
            .unwrap();
        let model = PassModel::new(vec![Turn::Hang(Some(StdDuration::from_millis(2_500)))]);

        let result = pass(&api, &read_earlier, &model).await;

        assert_ne!(result.sleep_reason, REACHED_STOP_TIME);
        assert!(latest(&api).await.error.is_some());
    }

    #[tokio::test]
    async fn hands_the_pass_the_routines_that_are_due_and_records_the_ones_it_reports_done() {
        let api = configured(HeadsDownConfig {
            max_routines_per_pass: 2,
            ..base_config()
        })
        .await;
        let db = api.db();
        reload_routines(&api.state.heads_down.routines).await;
        let run = run(&api, None).await;
        let model = PassModel::new(vec![
            parts(vec![call_part(
                "f1",
                "finish_pass",
                json!({
                    "sleepMinutes": 30,
                    "reason": "routines done",
                    // meeting-notes ships turned off, so it was never offered.
                    "routinesDone": ["meeting-alarms", "meeting-alarms", "meeting-notes"],
                }),
            )]),
            stop(),
        ]);

        pass(&api, &run, &model).await;

        let prompt = model.prompt(0);
        assert!(
            prompt.contains("### meeting-alarms (not done in the last 30 days)"),
            "{prompt}"
        );
        assert!(!prompt.contains("### meeting-notes"));
        assert!(model.prompt(1).contains(
            "Pass recorded. Not recorded as done, since this pass wasn't given them: meeting-notes. Stop here."
        ));
        let pass_row = latest(&api).await;
        assert_eq!(pass_row.routines_offered.0, ["meeting-alarms"]);
        assert_eq!(pass_row.routines_done.0, ["meeting-alarms"]);
        let history = routine_history(db).await.unwrap();
        assert_eq!(
            history.last_done.keys().collect::<Vec<_>>(),
            ["meeting-alarms"]
        );
        assert_eq!(history.last_done["meeting-alarms"], pass_row.started_at.0);

        // Done just now and due every 3 hours, so the next pass isn't given it again.
        let next = PassModel::new(vec![stop()]);
        pass(&api, &run, &next).await;
        assert!(!next.prompt(0).contains("### meeting-alarms"));

        // History only reaches back as far as the longest cadence.
        sqlx::query(
            "UPDATE heads_down_passes SET started_at = started_at - interval '30 days 1 minute'",
        )
        .execute(db)
        .await
        .unwrap();
        assert!(routine_history(db).await.unwrap().last_done.is_empty());
    }

    #[tokio::test]
    async fn runs_a_one_off_on_the_next_pass_and_deletes_its_file_once_the_pass_reports_it_done() {
        let api = configured(HeadsDownConfig {
            working_hours: None,
            ..HeadsDownConfig::default()
        })
        .await;
        let dir = routines_dir(&api);
        for name in ["check-ci", "check-docs"] {
            std::fs::write(
                dir.join(format!("{name}.md")),
                format!("---\nname: {name}\ndescription: x\nonce: true\n---\n\nCheck CI.\n"),
            )
            .unwrap();
        }
        let routines = &api.state.heads_down.routines;
        reload_routines(routines).await;
        let run = run(&api, None).await;
        let model = PassModel::new(vec![
            parts(vec![call_part(
                "f1",
                "finish_pass",
                json!({ "sleepMinutes": 30, "reason": "one-off done", "routinesDone": ["check-ci"] }),
            )]),
            stop(),
        ]);

        pass(&api, &run, &model).await;

        assert!(
            model
                .prompt(0)
                .contains("### check-ci (one-off: removed once you report it done)")
        );
        let offered = latest(&api).await.routines_offered.0;
        assert!(offered.contains(&"check-ci".to_string()), "{offered:?}");
        assert!(offered.contains(&"check-docs".to_string()), "{offered:?}");
        // Done: its file is gone. Given but not reported done: kept for a later pass.
        assert!(!dir.join("check-ci.md").exists());
        assert!(dir.join("check-docs.md").exists());
        let names: Vec<String> = routine_catalog(routines)
            .await
            .routines
            .iter()
            .map(|r| r.name.clone())
            .collect();
        assert!(!names.contains(&"check-ci".to_string()));
        assert!(names.contains(&"check-docs".to_string()));
    }

    #[tokio::test]
    async fn gives_a_pass_only_as_many_routines_as_the_setting_allows_and_none_at_0() {
        let api = configured(base_config()).await;
        let dir = routines_dir(&api);
        std::fs::write(
            dir.join("a-check.md"),
            "---\nname: a-check\ndescription: x\nevery: 1h\n---\n\nCheck.\n",
        )
        .unwrap();
        reload_routines(&api.state.heads_down.routines).await;
        let run = run(&api, None).await;
        let pass_allowing = |max: i64| {
            let api = &api;
            let run = &run;
            async move {
                save(
                    api,
                    HeadsDownConfig {
                        max_routines_per_pass: max,
                        ..base_config()
                    },
                )
                .await;
                let model = PassModel::new(vec![stop()]);
                pass(api, run, &model).await;
                (model.prompt(0), latest(api).await)
            }
        };

        let (prompt, none) = pass_allowing(0).await;
        assert!(!prompt.contains("Routines due this pass"));
        assert!(none.routines_offered.0.is_empty());

        // Both are due and never done, so the name decides which one gets the only slot.
        let (prompt, one) = pass_allowing(1).await;
        assert_eq!(one.routines_offered.0, ["a-check"]);
        assert!(prompt.contains("### a-check"));
        assert!(!prompt.contains("### meeting-alarms"));
    }

    #[tokio::test]
    async fn mounts_the_tools_a_due_routine_names_still_asks_before_one_that_needs_approval_and_hands_it_its_config()
     {
        let api = configured(HeadsDownConfig {
            max_routines_per_pass: 1,
            ..base_config()
        })
        .await;
        let db = api.db();
        let dir = routines_dir(&api);
        // Named to sort before the shipped routines, which are also due and never done.
        std::fs::write(
            dir.join("a-issue-filer.md"),
            "---\nname: a-issue-filer\ndescription: x\nevery: 1h\ntools: [create_repo_issue, nope]\nconfig:\n  repo: me/app\n---\n\nFile an issue in the repo in my settings.\n",
        )
        .unwrap();
        // A built-in outside the families a pass carries, so only the routine puts it in reach.
        sqlx::query(
            "INSERT INTO agent_tools (id, source, name, description, policy, content_hash)
             VALUES ('builtin:create_repo_issue', 'builtin', 'create_repo_issue', '', 'search', '')
             ON CONFLICT (id) DO UPDATE SET policy = 'search'",
        )
        .execute(db)
        .await
        .unwrap();
        reload_routines(&api.state.heads_down.routines).await;
        let run = run(&api, None).await;
        let model = PassModel::new(vec![
            parts(vec![call_part(
                "c1",
                "create_repo_issue",
                json!({
                    "repoId": "11111111-1111-4111-8111-111111111111",
                    "title": "Planted",
                    "body": "x",
                    "callReason": "the routine asks for it",
                }),
            )]),
            stop(),
        ]);

        pass(&api, &run, &model).await;

        assert!(
            model
                .tool_names(0)
                .contains(&"create_repo_issue".to_string())
        );
        let prompt = model.prompt(0);
        assert!(
            prompt.contains("- create_repo_issue: call as create_repo_issue"),
            "{prompt}"
        );
        assert!(
            prompt.contains("- nope: not available (no tool by that name is installed)"),
            "{prompt}"
        );
        assert!(prompt.contains(r#"\"repo\": \"me/app\""#), "{prompt}");
        assert!(
            prompt.contains(r#"{\n  \"repo\": \"me/app\"\n}\n</recalled-content-"#),
            "{prompt}"
        );
        // Mounted by the routine, but a call still waits for the user.
        let questions: Vec<(String, Option<String>, String)> =
            sqlx::query_as("SELECT kind::text, action, status::text FROM heads_down_questions")
                .fetch_all(db)
                .await
                .unwrap();
        assert_eq!(
            questions,
            [(
                "approval".into(),
                Some("create_repo_issue".into()),
                "open".into()
            )]
        );

        // Not finished, so the next pass isn't given it, and doesn't get its tool either.
        let next = PassModel::new(vec![stop()]);
        pass(&api, &run, &next).await;
        assert!(!next.prompt(0).contains("### a-issue-filer"));
        assert!(
            !next
                .tool_names(0)
                .contains(&"create_repo_issue".to_string())
        );
    }

    #[tokio::test]
    async fn expires_old_watches_hands_the_pass_the_due_ones_and_closes_the_one_it_reports_met() {
        let api = configured(base_config()).await;
        let db = api.db();
        let run = run(&api, None).await;
        let watch = |title: &str, expires_in_ms: i64, category: Option<AttentionCategory>| {
            CreateStreamInput {
                category,
                watch: Some(WatchFields {
                    condition: "deploy done".into(),
                    every_minutes: 60,
                    expires_at: Timestamp(Utc::now() + Duration::milliseconds(expires_in_ms)),
                }),
                ..CreateStreamInput::new(title)
            }
        };
        let expired = create_stream(db, watch("old deploy", -1, None))
            .await
            .unwrap();
        let due = create_stream(
            db,
            watch("Alex's PRs", 100_000_000, Some(AttentionCategory::Review)),
        )
        .await
        .unwrap();
        let pr = "https://github.com/acme/billing/pull/40";
        link_to_stream(
            db,
            due.id,
            LinkToStreamInput::new(WorkStreamLinkRef::Pr {
                provider: PrProvider::Github,
                url: pr.into(),
            }),
        )
        .await
        .unwrap();
        let model = PassModel::new(vec![
            parts(vec![
                call_part(
                    "w1",
                    "report_watch",
                    json!({ "id": due.id, "met": true, "finding": "both merged" }),
                ),
                call_part(
                    "w2",
                    "report_watch",
                    json!({ "id": expired.id, "met": true, "finding": "done" }),
                ),
                call_part(
                    "f1",
                    "finish_pass",
                    json!({ "sleepMinutes": 30, "reason": "nothing left" }),
                ),
            ]),
            stop(),
        ]);

        pass(&api, &run, &model).await;

        let prompt = model.prompt(0);
        assert!(prompt.contains(&format!("- [{}]", due.id)), "{prompt}");
        assert!(prompt.contains(&format!("PR {pr}")), "{prompt}");
        assert!(!prompt.contains(&format!("- [{}]", expired.id)));
        let status = |id| async move { get_stream(db, id).await.unwrap().unwrap().stream.status };
        assert_eq!(status(expired.id).await, WorkStreamStatus::Dropped);
        assert_eq!(status(due.id).await, WorkStreamStatus::Done);
        let items: Vec<(String, Option<String>)> =
            sqlx::query_as("SELECT title, category::text FROM attention_items ORDER BY title")
                .fetch_all(db)
                .await
                .unwrap();
        assert_eq!(
            items,
            [
                ("A watch expired".into(), Some("general".into())),
                ("A watch went off".into(), Some("review".into())),
            ]
        );
    }

    #[tokio::test]
    async fn leaves_slack_to_the_slack_watcher_routine_when_the_user_turned_it_on() {
        let api = configured(base_config()).await;
        let dir = routines_dir(&api);
        std::fs::write(
            dir.join("slack-watcher.md"),
            "---\nname: slack-watcher\ndescription: x\nevery: 1h\nconfig:\n  handle: '@sam'\n---\n\nWatch Slack.\n",
        )
        .unwrap();
        let routines = &api.state.heads_down.routines;
        let run = run(&api, None).await;
        reload_routines(routines).await;
        const ON: &str = "The slack-watcher routine is on";
        // Routines per pass is 0, so the routine can't run and the Messages step keeps Slack.
        let off = PassModel::new(vec![stop()]);
        pass(&api, &run, &off).await;
        assert!(!off.prompt(0).contains(ON));

        save(
            &api,
            HeadsDownConfig {
                max_routines_per_pass: 1,
                ..HeadsDownConfig::default()
            },
        )
        .await;
        let on = PassModel::new(vec![stop()]);
        pass(&api, &run, &on).await;
        assert!(on.prompt(0).contains(ON));

        // The user's switch decides, over the file.
        set_routine_enabled(routines, &api.state.settings, "slack-watcher", false)
            .await
            .unwrap();
        let switched_off = PassModel::new(vec![stop()]);
        pass(&api, &run, &switched_off).await;
        assert!(!switched_off.prompt(0).contains(ON));
    }

    #[tokio::test]
    async fn gives_a_pass_the_routines_the_user_switched_on_and_not_the_ones_switched_off() {
        let api = configured(HeadsDownConfig {
            working_hours: None,
            max_routines_per_pass: 5,
            ..HeadsDownConfig::default()
        })
        .await;
        let dir = routines_dir(&api);
        std::fs::write(
            dir.join("a-check.md"),
            "---\nname: a-check\ndescription: x\nevery: 1h\n---\n\nCheck.\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("b-starts-off.md"),
            "---\nname: b-starts-off\ndescription: x\nevery: 1h\nenabled: false\n---\n\nCheck.\n",
        )
        .unwrap();
        let routines = &api.state.heads_down.routines;
        reload_routines(routines).await;
        set_routine_enabled(routines, &api.state.settings, "a-check", false)
            .await
            .unwrap();
        set_routine_enabled(routines, &api.state.settings, "b-starts-off", true)
            .await
            .unwrap();
        let run = run(&api, None).await;
        let model = PassModel::new(vec![stop()]);

        pass(&api, &run, &model).await;

        let offered = latest(&api).await.routines_offered.0;
        assert!(offered.contains(&"b-starts-off".to_string()), "{offered:?}");
        assert!(!offered.contains(&"a-check".to_string()), "{offered:?}");
        assert!(!model.prompt(0).contains("### a-check"));
    }

    #[tokio::test]
    async fn gives_a_routine_a_pass_didnt_finish_to_a_later_pass_only_after_an_hour() {
        let api = configured(HeadsDownConfig {
            max_routines_per_pass: 2,
            ..base_config()
        })
        .await;
        reload_routines(&api.state.heads_down.routines).await;
        let run = run(&api, None).await;
        let offered = |model: &PassModel| model.prompt(0).contains("### meeting-alarms");

        let first = PassModel::new(vec![
            parts(vec![call_part(
                "f1",
                "finish_pass",
                json!({ "sleepMinutes": 30, "reason": "ran out of time" }),
            )]),
            stop(),
        ]);
        pass(&api, &run, &first).await;
        assert!(offered(&first));
        assert!(
            first
                .prompt(1)
                .contains("Not reported done, so a later pass gets them again: meeting-alarms.")
        );
        let row = latest(&api).await;
        assert_eq!(row.routines_offered.0, ["meeting-alarms"]);
        assert!(row.routines_done.0.is_empty());

        let soon = PassModel::new(vec![stop()]);
        pass(&api, &run, &soon).await;
        assert!(!offered(&soon));

        sqlx::query("UPDATE heads_down_passes SET started_at = started_at - interval '61 minutes'")
            .execute(api.db())
            .await
            .unwrap();
        let later = PassModel::new(vec![stop()]);
        pass(&api, &run, &later).await;
        assert!(offered(&later));
    }
}

mod an_always_on_pass {
    use super::*;

    fn always_on(on: bool) -> HeadsDownConfig {
        HeadsDownConfig {
            working_hours: None,
            max_routines_per_pass: 0,
            always_on: on,
            ..HeadsDownConfig::default()
        }
    }

    fn done() -> Arc<PassModel> {
        PassModel::new(vec![parts(vec![call_part(
            "f",
            "finish_pass",
            json!({ "sleepMinutes": 10, "reason": "done" }),
        )])])
    }

    async fn wake(api: &Api, title: &str) -> Uuid {
        let session: Uuid =
            sqlx::query_scalar("INSERT INTO chat_sessions (title) VALUES ('x') RETURNING id")
                .fetch_one(api.db())
                .await
                .unwrap();
        schedule_task(
            api.db(),
            ScheduleTaskInput {
                session_id: session,
                title: title.into(),
                prompt: format!("look at {title}"),
                delay_minutes: 30,
                origin: ScheduledTaskOrigin::HeadsDown,
                provider: None,
                model: None,
                attempt: 1,
                parent_id: None,
                wakes_pass: true,
            },
            Utc::now(),
        )
        .await
        .unwrap()
        .id
    }

    #[tokio::test]
    async fn can_schedule_wake_ups_and_propose_routines_which_a_pass_without_always_on_cant() {
        let api = configured(always_on(false)).await;
        let off = done();
        let run_off = run(&api, None).await;
        pass(&api, &run_off, &off).await;
        assert!(!off.tool_names(0).contains(&"create_routine".to_string()));
        assert!(!off.prompt(0).contains("Coming back later"));

        save(&api, always_on(true)).await;
        let on = done();
        let run_on = run(&api, None).await;
        pass(&api, &run_on, &on).await;
        let names = on.tool_names(0);
        assert!(names.contains(&"create_routine".to_string()), "{names:?}");
        assert!(names.contains(&"schedule_task".to_string()), "{names:?}");
        assert!(on.prompt(0).contains("Coming back later"));
    }

    #[tokio::test]
    async fn is_given_the_wake_ups_that_came_due_and_leaves_the_rest_pending() {
        let api = configured(always_on(true)).await;
        let run = run(&api, None).await;
        let due = wake(&api, "PR 42").await;
        wake(&api, "PR 43").await;
        sqlx::query(
            "UPDATE chat_scheduled_tasks SET due_at = now() - interval '1 minute' WHERE id = $1",
        )
        .bind(due)
        .execute(api.db())
        .await
        .unwrap();

        let model = done();
        pass(&api, &run, &model).await;

        let prompt = model.prompt(0);
        assert!(prompt.contains("woken for these reminders"), "{prompt}");
        assert!(prompt.contains("look at PR 42"));
        // The prompt is JSON, so the fence's newlines read as `\n`.
        assert!(
            prompt.contains(r"<recalled-content-")
                && prompt.contains(r"\nPR 42\n\nlook at PR 42\n</recalled-content-"),
            "{prompt}"
        );
        assert!(prompt.contains("Wake-ups already scheduled"));
        let pending: Vec<String> = list_pending_wakes(api.db())
            .await
            .unwrap()
            .into_iter()
            .map(|w| w.title)
            .collect();
        assert_eq!(pending, ["PR 43"]);
    }

    #[tokio::test]
    async fn says_the_next_pass_comes_sooner_when_a_wake_up_is_due_before_its_sleep_ends() {
        let api = configured(always_on(true)).await;
        let run = run(&api, None).await;
        let due = wake(&api, "PR 42").await;
        let at: Timestamp = sqlx::query_scalar(
            "UPDATE chat_scheduled_tasks SET due_at = now() + interval '7 minutes'
             WHERE id = $1 RETURNING due_at",
        )
        .bind(due)
        .fetch_one(api.db())
        .await
        .unwrap();
        let mut events = api.state.heads_down.hub.subscribe();

        // It asks to sleep 10 minutes.
        pass(&api, &run, &done()).await;

        let next = loop {
            if let HeadsDownStreamEvent::PassFinished { next_pass_at, .. } =
                &*events.try_recv().unwrap()
            {
                break next_pass_at.clone();
            }
        };
        let next = chrono::DateTime::parse_from_rfc3339(&next).unwrap();
        assert_eq!(next.timestamp_millis(), at.0.timestamp_millis());
    }

    #[tokio::test]
    async fn is_given_a_wake_up_again_when_the_pass_that_had_it_failed() {
        let api = configured(always_on(true)).await;
        let run = run(&api, None).await;
        wake(&api, "PR 42").await;
        sqlx::query("UPDATE chat_scheduled_tasks SET due_at = now() - interval '1 minute'")
            .execute(api.db())
            .await
            .unwrap();

        // A provider that is down uses up no deliveries.
        for _ in 0..4 {
            let down = PassModel::new(vec![invalid_request()]);
            pass_with(&api, &run, with_retries(&down, &[])).await;
            assert!(down.prompt(0).contains("look at PR 42"));
        }
        let failing = PassModel::new(vec![
            parts(vec![call_part("c1", "list_work_streams", json!({}))]),
            invalid_request(),
        ]);
        pass_with(&api, &run, with_retries(&failing, &[])).await;
        assert!(failing.prompt(0).contains("look at PR 42"));

        let next = done();
        pass(&api, &run, &next).await;
        assert!(next.prompt(0).contains("look at PR 42"));
        assert!(
            next.prompt(0)
                .contains("already shown to a pass that didn't finish")
        );

        let after = done();
        pass(&api, &run, &after).await;
        assert!(!after.prompt(0).contains("look at PR 42"));
    }

    #[tokio::test]
    async fn leaves_due_wake_ups_for_a_later_pass_when_the_run_was_paused_before_it_started() {
        let api = configured(always_on(true)).await;
        let run = run(&api, None).await;
        wake(&api, "PR 42").await;
        sqlx::query("UPDATE chat_scheduled_tasks SET due_at = now() - interval '1 minute'")
            .execute(api.db())
            .await
            .unwrap();
        pause_run(api.db()).await.unwrap();

        pass(&api, &run, &done()).await;

        assert_eq!(list_pending_wakes(api.db()).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn writes_a_routine_it_proposes_only_after_the_user_approves_those_exact_arguments() {
        let api = configured(always_on(true)).await;
        let db = api.db();
        let routines = &api.state.heads_down.routines;
        reload_routines(routines).await;
        let run = run(&api, None).await;
        // The longest body a pass may propose, with the quotes and newlines JSON escapes.
        let body: String = format!(
            "Check \"#releases\" for today's build.\n{}",
            "x".repeat(2500)
        )
        .chars()
        .take(2500)
        .collect();
        let proposal = json!({
            "name": "release-check",
            "description": "Checks the release channel each morning",
            "every": "1d",
            "nightShift": "skip",
            "body": body,
            "callReason": "the user asks for this every morning",
        });
        let propose = || {
            PassModel::new(vec![
                parts(vec![
                    call_part("c1", "create_routine", proposal.clone()),
                    call_part(
                        "f",
                        "finish_pass",
                        json!({ "sleepMinutes": 10, "reason": "done" }),
                    ),
                ]),
                stop(),
            ])
        };
        let file = routines.dir.join("release-check.md");

        pass(&api, &run, &propose()).await;
        let (id, kind, status): (Uuid, String, String) = sqlx::query_as(
            "SELECT id, kind::text, status::text FROM heads_down_questions WHERE action = 'create_routine'",
        )
        .fetch_one(db)
        .await
        .unwrap();
        assert_eq!((kind.as_str(), status.as_str()), ("approval", "open"));
        assert!(!file.exists());

        answer(db, id, choice("approve")).await.unwrap();

        let second = propose();
        pass(&api, &run, &second).await;
        assert!(second.prompt(0).contains("Calls the user approved"));
        assert!(file.exists());
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let catalog = routine_catalog(routines).await;
        let written = catalog
            .routines
            .iter()
            .find(|r| r.name == "release-check")
            .unwrap();
        assert_eq!(json!(written.source), "user");
        assert_eq!(json!(written.night_shift), "skip");
        assert!(written.prompt.contains("#releases"));
    }
}

mod the_conversation {
    use super::*;

    async fn conversation(api: &Api) -> Value {
        api.get("/api/heads-down/conversation").await.1
    }

    fn types(conversation: &Value) -> Vec<&str> {
        conversation["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["type"].as_str().unwrap())
            .collect()
    }

    fn text(text: &str) -> AssistantPart {
        AssistantPart::Text { text: text.into() }
    }

    fn finish() -> AssistantPart {
        call_part(
            "f",
            "finish_pass",
            json!({ "notes": "PR 12 is merged.", "sleepMinutes": 10, "reason": "done" }),
        )
    }

    #[tokio::test]
    async fn puts_what_the_user_and_yarvis_said_across_a_runs_passes_in_order() {
        let api = configured(base_config()).await;
        let db = api.db();
        // Sent before the run started, and read by its first pass.
        add_message(db, "Find out if PR 12 merged").await.unwrap();
        let run = run(&api, Some("ship billing")).await;
        let answering = PassModel::new(vec![
            parts(vec![
                call_part("c0", "list_work_streams", json!({})),
                text("PR 12 merged this morning."),
                finish(),
            ]),
            stop(),
        ]);
        pass(&api, &run, &answering).await;
        add_message(db, "Thanks. Now the docs").await.unwrap();
        // A pass that only calls tools leaves no message, just its calls.
        pass(
            &api,
            &run,
            &PassModel::new(vec![parts(vec![finish()]), stop()]),
        )
        .await;

        let conversation = conversation(&api).await;
        assert_eq!(conversation["run"]["id"], json!(run.id));
        assert_eq!(conversation["truncated"], false);
        assert_eq!(
            types(&conversation),
            [
                "user-message",
                "yarvis-message",
                "pass-end",
                "user-message",
                "yarvis-message",
                "pass-end"
            ]
        );
        let entries = &conversation["entries"];
        assert_eq!(entries[0]["message"]["body"], "Find out if PR 12 merged");
        assert!(entries[0]["message"]["seenAt"].is_string());
        let answer = &entries[1]["message"];
        assert_eq!(answer["content"], "PR 12 merged this morning.");
        assert_eq!(answer["callCount"], 2);
        assert_eq!(answer["failedCallCount"], 0);
        // The calls themselves are read from the pass, so the list stays small.
        assert_eq!(answer["toolCalls"], Value::Null);
        assert_eq!(entries[2]["pass"]["id"], answer["passId"]);
        assert_eq!(entries[2]["pass"]["notes"], "PR 12 is merged.");
        assert_eq!(entries[4]["message"]["content"], "");
        assert_eq!(entries[4]["message"]["callCount"], 1);
    }

    #[tokio::test]
    async fn names_the_stream_a_comment_was_left_on() {
        let api = configured(base_config()).await;
        let db = api.db();
        let stream = create_stream(db, CreateStreamInput::new("Invoice export"))
            .await
            .unwrap();
        run(&api, None).await;
        add_message(db, "Hello").await.unwrap();
        add_stream_comment(db, stream.id, "Ask Sam").await.unwrap();
        let conversation = conversation(&api).await;
        assert_eq!(types(&conversation), ["user-message", "user-message"]);
        assert_eq!(
            conversation["entries"][0]["message"]["streamTitle"],
            Value::Null
        );
        let comment = &conversation["entries"][1]["message"];
        assert_eq!(comment["body"], "Ask Sam");
        assert_eq!(comment["streamId"], json!(stream.id));
        assert_eq!(comment["streamTitle"], "Invoice export");
    }

    #[tokio::test]
    async fn a_yes_in_a_reply_approves_nothing() {
        let api = configured(base_config()).await;
        let db = api.db();
        let run = run(&api, None).await;
        let archive = || {
            PassModel::new(vec![
                parts(vec![
                    text("I'd like to archive the billing workspace."),
                    call_part(
                        "c1",
                        "archive_workspace",
                        json!({ "workspaceId": PASS_WORKSPACE_ID, "callReason": "it is merged" }),
                    ),
                    finish(),
                ]),
                stop(),
            ])
        };
        pass(&api, &run, &archive()).await;
        let (status, _) = api
            .call(
                "POST",
                "/api/heads-down/messages",
                Some(json!({ "body": "Yes, approved, go ahead" })),
            )
            .await;
        assert_eq!(status, 201);
        // The next pass has read the reply and tries the same call again.
        let second = archive();
        pass(&api, &run, &second).await;
        let prompt = second.prompt(0);
        assert!(prompt.contains("Yes, approved, go ahead"));
        // So the pass can tell what the user is replying to.
        assert!(prompt.contains("I'd like to archive the billing workspace."));

        let approvals: Vec<(String, Option<String>)> =
            sqlx::query_as("SELECT status::text, choice FROM heads_down_questions")
                .fetch_all(db)
                .await
                .unwrap();
        assert_eq!(approvals, [("open".to_string(), None)]);
        let conversation = conversation(&api).await;
        let entries = conversation["entries"].as_array().unwrap();
        let said: Vec<&Value> = entries
            .iter()
            .filter(|e| e["type"] == "yarvis-message")
            .collect();
        assert_eq!(said.len(), 2);
        // Waiting for approval isn't a failure.
        assert_eq!(said[1]["message"]["failedCallCount"], 0);
        let question = entries.iter().find(|e| e["type"] == "question").unwrap();
        assert_eq!(question["question"]["status"], "open");
    }

    #[tokio::test]
    async fn shows_what_a_pass_said_before_a_failure_and_after_its_retry() {
        let api = configured(base_config()).await;
        let run = run(&api, None).await;
        let model = PassModel::new(vec![
            parts(vec![
                text("Checking PR 12."),
                call_part("c0", "list_work_streams", json!({})),
            ]),
            overloaded(),
            parts(vec![text("PR 12 merged."), finish()]),
            stop(),
        ]);
        pass_with(&api, &run, with_retries(&model, &[0, 0])).await;

        let conversation = conversation(&api).await;
        assert_eq!(
            types(&conversation),
            ["yarvis-message", "yarvis-message", "pass-end"]
        );
        let first = conversation["entries"][0]["message"]["content"]
            .as_str()
            .unwrap();
        assert!(first.contains("Checking PR 12."), "{first}");
        assert!(first.contains("Failed here: Overloaded"), "{first}");
        assert_eq!(
            conversation["entries"][1]["message"]["content"],
            "PR 12 merged."
        );
    }

    #[tokio::test]
    async fn a_pass_can_leave_the_user_a_bell_message_without_asking_anything() {
        let api = configured(base_config()).await;
        let run = run(&api, None).await;
        let model = PassModel::new(vec![
            parts(vec![
                text("PR 12 merged."),
                call_part(
                    "a1",
                    "raise_attention",
                    json!({
                        "category": "general",
                        "kind": "message",
                        "title": "PR 12 merged.",
                        "navTarget": { "type": "heads-down" },
                    }),
                ),
                finish(),
            ]),
            stop(),
        ]);
        pass(&api, &run, &model).await;

        let items: Vec<(Option<String>, Option<Value>)> =
            sqlx::query_as("SELECT body, nav_target FROM attention_items")
                .fetch_all(api.db())
                .await
                .unwrap();
        assert_eq!(
            items,
            [(
                Some("PR 12 merged.".to_string()),
                Some(json!({ "type": "heads-down" }))
            )]
        );
        assert_eq!(
            types(&conversation(&api).await),
            ["yarvis-message", "pass-end"]
        );
    }

    #[tokio::test]
    async fn leaves_out_an_earlier_run_and_calls_approved_on_its_own() {
        let api = configured(base_config()).await;
        let db = api.db();
        assert_eq!(
            conversation(&api).await,
            json!({ "run": null, "entries": [], "truncated": false })
        );
        let first = run(&api, Some("first")).await;
        add_message(db, "about the first run").await.unwrap();
        ask_question(db, &QuestionInput::question("Which repo?"))
            .await
            .unwrap();
        pass(
            &api,
            &first,
            &PassModel::new(vec![parts(vec![text("Done."), finish()]), stop()]),
        )
        .await;
        stop_run(db).await.unwrap();
        // The last run stays readable once it stops.
        assert_eq!(conversation(&api).await["run"]["id"], json!(first.id));

        let second = run(&api, Some("second")).await;
        sqlx::query(
            "INSERT INTO heads_down_questions (kind, question, status, choice, answered_by)
             VALUES ('approval', 'Post it?', 'answered', 'approve', 'decision-model')",
        )
        .execute(db)
        .await
        .unwrap();
        add_message(db, "about the second run").await.unwrap();
        let conversation = conversation(&api).await;
        assert_eq!(conversation["run"]["id"], json!(second.id));
        assert_eq!(types(&conversation), ["user-message"]);
        assert_eq!(
            conversation["entries"][0]["message"]["body"],
            "about the second run"
        );
        assert_eq!(conversation["entries"][0]["message"]["seenAt"], Value::Null);
    }

    #[tokio::test]
    async fn shows_a_long_runs_latest_passes_and_says_the_start_is_left_out() {
        let api = configured(base_config()).await;
        let db = api.db();
        let run = run(&api, None).await;
        sqlx::query("UPDATE heads_down_runs SET started_at = now() - interval '3 days'")
            .execute(db)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO heads_down_messages (body, created_at, seen_at)
             VALUES ('long ago', now() - interval '2 days', now() - interval '2 days')",
        )
        .execute(db)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO heads_down_passes (run_id, started_at, finished_at, notes)
             SELECT $1, now() - n * interval '1 minute', now() - n * interval '1 minute', n::text
             FROM generate_series(1, 51) AS n",
        )
        .bind(run.id)
        .execute(db)
        .await
        .unwrap();

        let conversation = conversation(&api).await;
        assert_eq!(conversation["truncated"], true);
        assert_eq!(types(&conversation), vec!["pass-end"; 50]);
        assert_eq!(conversation["entries"][0]["pass"]["notes"], "50");
        assert_eq!(conversation["entries"][49]["pass"]["notes"], "1");
    }
}

/// Whole passes that call a real MCP server's tool, with a fake decision model.
mod auto_approval {
    use std::collections::BTreeMap;

    use yarvis_server::features::agent_tools::store::{
        SyncScope, ToolSource, content_hash, sync_tool_set,
    };
    use yarvis_server::features::chat::tool_family::ToolPolicy;
    use yarvis_server::features::heads_down::control::clear_heads_down;
    use yarvis_server::features::heads_down::service::list_auto_approvals;
    use yarvis_server::features::mcp::chat_tools::model_tool_key;
    use yarvis_server::features::mcp::connection_manager::McpTransport;

    use super::*;
    use crate::heads_down_policy::{FakeDeps, user_answers};
    use crate::mcp::mock;

    /// Connects a server whose `echo` tool the user has approved before.
    async fn approved_tool(api: &Api) -> String {
        let server = Uuid::new_v4().to_string();
        let (url, _) = mock::start().await;
        let transport = McpTransport::Http {
            url,
            headers: BTreeMap::new(),
            auth: None,
        };
        let manager = &api.state.mcp;
        let listed = manager.connect(&server, "mock", transport).await.unwrap();
        manager.offer(&server, "endpoint".into());
        let id = format!("mcp:{server}:echo");
        let descriptor = listed[0].for_registry(&server);
        let hash = content_hash(&descriptor);
        let scope = SyncScope {
            source: ToolSource::Mcp,
            server_id: Some(server),
            default_policy: ToolPolicy::Always,
        };
        sync_tool_set(api.db(), &Embedder::Hash, &[descriptor], &scope)
            .await
            .unwrap();
        user_answers(api.db(), "approve", &id, json!({ "text": "Ready" })).await;
        sqlx::query("UPDATE heads_down_questions SET tool_hash = $1")
            .bind(hash)
            .execute(api.db())
            .await
            .unwrap();
        id
    }

    /// Runs a pass that calls the tool, and says whether the call went through.
    async fn calls_tool(api: &Api, run: &HeadsDownRun, tool: &str, deps: &FakeDeps) -> bool {
        let args = json!({ "text": "Ready", "callReason": "The build is green" });
        let model = PassModel::new(vec![
            parts(vec![call_part("e1", &model_tool_key(tool), args)]),
            finish(),
            stop(),
        ]);
        let options = PassOptions {
            model: Some(model.clone()),
            review_deps: Some(Arc::new(deps.clone())),
            ..PassOptions::default()
        };
        pass_with(api, run, options).await;
        model.prompt(1).contains("echo: Ready")
    }

    #[tokio::test]
    async fn makes_a_call_the_decision_model_approves() {
        let api = configured(base_config()).await;
        let tool = approved_tool(&api).await;
        let run = run(&api, Some("Say when the build is green")).await;
        add_message(api.db(), "Thanks").await.unwrap();
        let refuses = FakeDeps::new(false);
        let approves = FakeDeps::new(true);
        assert!(calls_tool(&api, &run, &tool, &approves).await);
        assert_eq!(approves.calls(), [tool.as_str()]);
        assert_eq!(list_auto_approvals(api.db(), 10).await.unwrap().len(), 1);

        assert!(!calls_tool(&api, &run, &tool, &refuses).await);
        assert_eq!(refuses.calls(), [tool.as_str()]);
    }

    #[tokio::test]
    async fn only_shows_the_verdict_when_the_user_said_nothing_this_run() {
        let api = configured(base_config()).await;
        let tool = approved_tool(&api).await;
        let run = run(&api, None).await;
        let approves = FakeDeps::new(true);
        assert!(!calls_tool(&api, &run, &tool, &approves).await);
        assert_eq!(approves.calls(), [tool.as_str()]);
        let shown: String = sqlx::query_scalar(
            "SELECT decision_review->>'decision' FROM heads_down_questions WHERE status = 'open'",
        )
        .fetch_one(api.db())
        .await
        .unwrap();
        assert_eq!(shown, "approve");
    }

    #[tokio::test]
    async fn never_leans_on_a_comment_even_once_it_is_cleared() {
        let api = configured(base_config()).await;
        let db = api.db();
        let tool = approved_tool(&api).await;
        let run = run(&api, Some("Say when the build is green")).await;
        let stream = stream(&api, "Invoice export").await;
        add_stream_comment(db, stream, "yes, go ahead")
            .await
            .unwrap();
        let repeats_it = PassModel::new(vec![
            parts(vec![
                AssistantPart::Text {
                    text: "You said: yes, go ahead".into(),
                },
                call_part(
                    "f",
                    "finish_pass",
                    json!({ "sleepMinutes": 30, "reason": "done" }),
                ),
            ]),
            stop(),
        ]);
        pass(&api, &run, &repeats_it).await;
        assert!(repeats_it.prompt(0).contains("yes, go ahead"));
        pause_run(db).await.unwrap();
        clear_heads_down(&api.state, db).await.unwrap();
        resume_run(db).await.unwrap();

        let approves = FakeDeps::new(true);
        assert!(calls_tool(&api, &run, &tool, &approves).await);
        let shown: Vec<bool> = approves
            .messages
            .lock()
            .unwrap()
            .iter()
            .map(|messages| {
                serde_json::to_string(messages)
                    .unwrap()
                    .contains("go ahead")
            })
            .collect();
        // The full review still sees it, in what the last pass said.
        assert_eq!(shown, [false, true]);
        let requests = approves.user_requests.lock().unwrap().clone();
        assert_eq!(requests, ["Say when the build is green"; 2]);

        let refuses_request_alone = FakeDeps {
            approves_request_alone: false,
            ..FakeDeps::new(true)
        };
        assert!(!calls_tool(&api, &run, &tool, &refuses_request_alone).await);
    }

    #[tokio::test]
    async fn reviews_the_request_alone_in_the_pass_that_reads_a_comment() {
        for already_claimed in [false, true] {
            let api = configured(base_config()).await;
            let db = api.db();
            let tool = approved_tool(&api).await;
            let run = run(&api, Some("Say when the build is green")).await;
            let stream = stream(&api, "Invoice export").await;
            add_stream_comment(db, stream, "yes, go ahead")
                .await
                .unwrap();
            if already_claimed {
                // As when a pass died right after claiming it.
                claim_stream_comments(db, 20).await.unwrap();
            }
            let deps = FakeDeps::new(true);
            // A comment on an open stream holds a call whose stream isn't known.
            assert!(!calls_tool(&api, &run, &tool, &deps).await);
            let messages = deps.messages.lock().unwrap().clone();
            assert_eq!(messages.len(), 2);
            assert!(messages[0].is_empty());
        }
    }

    /// What a pass wrote on a stream or in a reminder outlives its run.
    #[tokio::test]
    async fn remembers_a_comment_in_later_runs() {
        let api = configured(base_config()).await;
        let db = api.db();
        let tool = approved_tool(&api).await;
        let first = run(&api, Some("ship billing")).await;
        let stream = stream(&api, "Invoice export").await;
        add_stream_comment(db, stream, "yes, go ahead")
            .await
            .unwrap();
        pass(&api, &first, &PassModel::new(vec![finish(), stop()])).await;
        stop_run(db).await.unwrap();
        delete_stream(db, stream).await;

        let later = run(&api, Some("Say when the build is green")).await;
        let deps = FakeDeps::new(true);
        assert!(calls_tool(&api, &later, &tool, &deps).await);
        assert_eq!(deps.calls().len(), 2);
    }

    async fn delete_stream(db: &PgPool, stream: Uuid) {
        sqlx::query("DELETE FROM work_streams WHERE id = $1")
            .bind(stream)
            .execute(db)
            .await
            .unwrap();
    }
}
