use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Duration as ChronoDuration, Local, SecondsFormat, Utc};
use futures_util::StreamExt;
use sqlx::PgPool;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use yarvis_db::Timestamp;
use yarvis_llm::error::{describe_error, redact_secrets};
use yarvis_llm::model::LanguageModel;
use yarvis_llm::registry::resolve_model;

use super::auto_approve::{LlmReviewDeps, PassReviewContext, ReviewDeps};
use super::config::{
    HeadsDownConfig, SleepInput, choose_sleep, get_heads_down_config, is_night_shift,
    is_within_working_hours,
};
use super::control::next_pass_at;
use super::conversation::last_said;
use super::hub::HeadsDownStreamEvent;
use super::merge_feedback::{
    MergeFeedbackLoader, PrDetailReader, merge_feedback_loader, provider_loader,
};
use super::pass_record::{AttemptRecord, clip};
use super::pass_tools::{PassOutcome, PassToolDeps, build_pass_tools};
use super::policy::{
    AnnouncedMerges, PASS_REFUSED_TOOLS, PassHookOptions, approvals_since, pass_approval_hooks,
    pass_confirmed_tools,
};
use super::prompt::{
    ALWAYS_ON_INSTRUCTIONS, LastFailure, PASS_INSTRUCTIONS, PassContext, PromptRoutine,
    PromptRoutineTool, PromptWatch, build_pass_prompt, build_retry_prompt,
};
use super::reply_approvals::unposted_replies;
use super::routines::{
    DueInput, SLACK_WATCHER, ToolRow, due_routines, remove_finished_once_routines,
    resolve_routine_tools, routine_catalog, with_switches,
};
use super::service::{
    FinishPassInput, HeadsDownMessage, HeadsDownRun, ListQuestionsOptions, QuestionStatus,
    any_pass_had_comments, claim_stream_comments, earlier_messages, earlier_stream_comments,
    finish_pass, get_active_run, last_finished_pass, last_pass_notes, last_user_activity_at,
    list_questions, mark_messages_seen, mark_pass_had_comments, mark_replies_delivered,
    mark_replies_shown, may_run_passes, ms_until_stop, pass_tool_calls, routine_history,
    start_pass, tool_calls_since, undelivered_replies, unmark_replies_shown, unseen_messages,
    unspent_approvals,
};
use crate::AppState;
use crate::features::agent_tools::store::list_registry_tools_in;
use crate::features::chat::agent::{AgentEvent, AgentTurnParams, ModelRef, run_agent_turn};
use crate::features::chat::builtin_tools::builtin_tool_families;
use crate::features::chat::config::{ChatConfig, DEFAULT_CHAT_CONFIG, get_chat_budget};
use crate::features::chat::service::{
    NewMessage, Role, add_message as add_chat_message, create_session,
};
use crate::features::chat::tool_family::ToolDeps;
use crate::features::chat::tool_review::MAX_REQUEST_CHARS;
use crate::features::chat::types::{ChatMessageMetadata, MessageSource, ToolActivity};
use crate::features::llm::provider_context;
use crate::features::mcp::chat_tools::{McpLiveTool, ToolStandIn};
use crate::features::pr::resolve_conflicts::SendInstruction;
use crate::features::scheduled_tasks::service::{
    claim_due_wakes, list_pending_wakes, mark_wakes_delivered, return_wakes,
};
use crate::features::work_streams::service::{
    ListStreamsOptions, list_streams, load_links_by_stream,
};
use crate::features::work_streams::ship::{PrStateCheck, pr_state_check};
use crate::features::work_streams::types::WorkStreamStatus;
use crate::features::work_streams::watches::{
    MAX_WATCHES_PER_PASS, due_watches, expire_watches, mark_watches_offered,
};
use crate::secret_blob::SecretBlob;
use crate::settings::SettingsStore;

/// The built-in families a pass works with, mounted for it so it doesn't
/// spend steps finding them. Anything else (an MCP Slack server, say) it can
/// still search for and mount itself.
const PASS_FAMILIES: [&str; 8] = [
    "workStreams",
    "artifacts",
    "workspaces",
    "jira",
    "prReview",
    "browser",
    "calendar",
    "alarms",
];

/// Mounted only with always-on, which is what lets a pass schedule its own wake-ups.
const ALWAYS_ON_FAMILIES: [&str; 1] = ["scheduledTasks"];

/// The routine whose pass may prepare reviews without asking (see `policy`).
const REVIEW_PREP_ROUTINE: &str = "review-prep";

/// The sleep reason recorded for a pass the user stopped; the page shows it as stopped.
pub const STOPPED_BY_USER: &str = "stopped by you";

/// The sleep reason recorded for a pass cut short by the run's stop time.
pub const REACHED_STOP_TIME: &str = "reached the stop time";

/// Longest an error is kept on a pass; the full one goes to the log.
const MAX_ERROR_CHARS: usize = 500;

/// Retries per model call on a rate limit or server error, on top of the
/// first try. Five covers about a minute of a provider shedding load.
const PASS_MODEL_RETRIES: u32 = 5;

/// How long to wait before picking a pass up again after the provider failed
/// it mid-stream, where the model call isn't retried. One entry per retry.
/// The call's own retries have already spent about a minute by then, so
/// these give an overloaded provider a few more minutes before the pass
/// gives up.
const PASS_RETRY_DELAYS: [Duration; 2] = [Duration::from_secs(30), Duration::from_secs(120)];

/// A question from an earlier run is stale; a long list would crowd out the work.
const OPEN_QUESTIONS_SHOWN: i64 = 20;

/// How many of Yarvis's own earlier messages a pass is shown.
const LAST_SAID_SHOWN: i64 = 5;
const MESSAGES_SHOWN: i64 = 20;
/// Already read comments shown for each stream.
const EARLIER_COMMENTS_PER_STREAM: i64 = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PassResult {
    pub pass_id: Uuid,
    pub sleep_minutes: i64,
    pub sleep_reason: String,
    pub failure: Option<PassFailure>,
}

/// Why a pass failed. A replay scores what the model did in the first kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PassFailure {
    /// The model ran out of steps, output or time, said nothing, or never
    /// called finish_pass.
    Unfinished,
    /// The provider failed, or the pass couldn't be set up.
    Broken,
}

/// What a replay puts in place of everything a pass reaches outside its own
/// database. Every field is required, so none can be left real by mistake.
#[derive(Clone)]
pub struct PassStandIns {
    /// The model with its budget, since the state's own settings are empty.
    pub model: Arc<dyn LanguageModel>,
    pub budget: ChatConfig,
    pub model_ref: ModelRef,
    /// Swaps every tool the pass is offered, its own and the meta tools included.
    pub tool: ToolStandIn,
    /// The MCP tools it is offered.
    pub live_tools: Vec<McpLiveTool>,
    /// Reads a PR's open review feedback.
    pub pr_detail: PrDetailReader,
    /// Reads whether a PR merged, and its head commit.
    pub check_pr: PrStateCheck,
    /// Types into a workspace's session.
    pub send_instruction: SendInstruction,
}

/// What a test or a replay can swap out. The loop sets only `timeout`.
#[derive(Default)]
pub struct PassOptions {
    /// How long the pass may run; the configured pass timeout when `None`.
    pub timeout: Option<Duration>,
    /// Replaces the configured model.
    pub model: Option<Arc<dyn LanguageModel>>,
    /// Replaces the waits between retries.
    pub retry_delays: Option<Vec<Duration>>,
    /// Replaces the provider loader for merge feedback.
    pub merge_feedback: Option<MergeFeedbackLoader>,
    /// Replaces the decision model's reviewer.
    pub review_deps: Option<Arc<dyn ReviewDeps>>,
    /// Set by a replay, over the fields above. The decision model isn't asked.
    pub stand_ins: Option<PassStandIns>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StoppedBy {
    User,
    StopTime,
}

/// How one turn of a pass ended.
#[derive(Default)]
struct AttemptResult {
    error: Option<String>,
    /// The provider failed at a bad moment, so trying again later may work.
    transient: bool,
    /// The turn saved its own transcript.
    saved: bool,
    /// The model ended the turn with no reply.
    model_stopped: bool,
}

/// The registry ids of the families a pass gets mounted.
fn pass_tool_ids(state: &AppState, always_on: bool) -> Vec<String> {
    let wanted: Vec<&str> = PASS_FAMILIES
        .iter()
        .chain(if always_on {
            &ALWAYS_ON_FAMILIES[..]
        } else {
            &[]
        })
        .copied()
        .collect();
    builtin_tool_families(&ToolDeps::for_metadata(state))
        .into_iter()
        .filter(|family| wanted.contains(&family.name))
        .flat_map(|family| {
            family
                .tools
                .into_iter()
                .map(|t| format!("builtin:{}", t.tool.spec().name))
        })
        .collect()
}

/// Saves what a turn did when it ended without saving it itself, which a
/// turn that fails or is stopped never does. Without this a pass that failed
/// after twenty calls shows nothing at all.
async fn save_attempt_transcript(
    db: &PgPool,
    session_id: Uuid,
    record: &AttemptRecord,
    ending_note: &str,
) -> sqlx::Result<()> {
    let text = record.text.trim();
    if record.activity.is_empty() && text.is_empty() {
        return Ok(());
    }
    let content = [text.to_string(), format!("({ending_note})")]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    let mut message = NewMessage::new(session_id, Role::Assistant, content);
    message.tool_calls = Some(record.activity.clone());
    add_chat_message(db, message).await.map(|_| ())
}

/// The model passes run on, with its budget.
pub async fn pass_model(
    secrets: &SecretBlob,
    settings: &SettingsStore,
    config: &HeadsDownConfig,
) -> Result<(Arc<dyn LanguageModel>, ChatConfig, ModelRef), String> {
    let chosen = pass_model_choice(secrets, settings, config)
        .await?
        .ok_or("no LLM provider is configured")?;
    let ctx = provider_context(secrets, settings)
        .await
        .map_err(|e| e.to_string())?;
    let model = resolve_model(&ctx, &chosen.provider, &chosen.model, None)
        .map_err(|e| describe_error(&e))?;
    let budget = get_chat_budget(settings, &ctx, &chosen.provider, &chosen.model)
        .await
        .map_err(|e| e.to_string())?;
    Ok((
        model,
        budget,
        ModelRef {
            provider: chosen.provider,
            model: chosen.model,
        },
    ))
}

fn publish(state: &AppState, event: HeadsDownStreamEvent) {
    state.heads_down.hub.publish(event);
}

fn iso(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// Redacted and cut short: it is stored, shown, and quoted to the next pass.
fn stored_error(error: &str) -> String {
    clip(&redact_secrets(error), MAX_ERROR_CHARS)
}

/// Why and when the pass was cut short, shared with the handlers that stop it.
#[derive(Clone)]
struct PassStop {
    cancel: CancellationToken,
    stopped_by: Arc<Mutex<Option<StoppedBy>>>,
    stop_timer: Arc<Mutex<StopTimer>>,
    timeout: Duration,
}

#[derive(Default)]
struct StopTimer {
    task: Option<JoinHandle<()>>,
    /// Set once a stop-time change reached the pass, so the pass's own read
    /// of the run, which may be older, can't undo it.
    moved: bool,
}

impl PassStop {
    fn stop(&self, by: StoppedBy) {
        self.stopped_by
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert(by);
        self.cancel.cancel();
    }

    fn stopped_by(&self) -> Option<StoppedBy> {
        *self.stopped_by.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn timed_out(&self) -> bool {
        self.cancel.is_cancelled() && self.stopped_by().is_none()
    }

    /// The run's stop time ends the pass, and moves with it while the pass runs.
    fn move_stop_time(&self, stop_at: Option<DateTime<Utc>>) {
        let mut timer = self.stop_timer.lock().unwrap_or_else(|e| e.into_inner());
        timer.moved = true;
        self.arm(&mut timer, stop_at);
    }

    /// Arms the stop time the pass read for its run, unless a change has already moved it.
    fn arm_read_stop_time(&self, stop_at: Option<DateTime<Utc>>) {
        let mut timer = self.stop_timer.lock().unwrap_or_else(|e| e.into_inner());
        if !timer.moved {
            self.arm(&mut timer, stop_at);
        }
    }

    fn arm(&self, timer: &mut StopTimer, stop_at: Option<DateTime<Utc>>) {
        if let Some(old) = timer.task.take() {
            old.abort();
        }
        let Some(stop_at) = stop_at else { return };
        let until_stop = (stop_at - Utc::now()).to_std().unwrap_or_default();
        // Past the pass timeout it can't matter.
        if until_stop < self.timeout {
            let stop = self.clone();
            timer.task = Some(tokio::spawn(async move {
                tokio::time::sleep(until_stop).await;
                stop.stop(StoppedBy::StopTime);
            }));
        }
    }

    fn disarm(&self) {
        if let Some(task) = self
            .stop_timer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .task
            .take()
        {
            task.abort();
        }
    }

    fn ending_note(&self, error: &str) -> String {
        match self.stopped_by() {
            Some(StoppedBy::User) => "Stopped by you here.".into(),
            Some(StoppedBy::StopTime) => "Stopped at the stop time here.".into(),
            None if self.timed_out() => "Ran out of time here.".into(),
            None => format!("Failed here: {error}"),
        }
    }
}

/// Resolves after `delay`, or as soon as `cancel` fires.
async fn wait(delay: Duration, cancel: &CancellationToken) {
    tokio::select! {
        () = tokio::time::sleep(delay) => {}
        () = cancel.cancelled() => {}
    }
}

/// Runs one pass of the heads-down loop and decides how long to sleep after it.
pub async fn run_pass(
    state: &AppState,
    db: &PgPool,
    run: &HeadsDownRun,
    options: PassOptions,
) -> Result<PassResult, String> {
    let config = get_heads_down_config(&state.settings)
        .await
        .map_err(|e| e.to_string())?;
    let local_now = Local::now();
    let now = local_now.with_timezone(&Utc);
    let routines_store = &state.heads_down.routines;
    let questions = ListQuestionsOptions {
        statuses: vec![QuestionStatus::Open],
        since: Some(run.started_at.0),
        limit: OPEN_QUESTIONS_SHOWN,
    };
    let (messages, earlier, last, open_questions, last_activity, catalog, history) =
        tokio::try_join!(
            unseen_messages(db, MESSAGES_SHOWN),
            earlier_messages(db, run.started_at.0, MESSAGES_SHOWN),
            last_finished_pass(db, run.id),
            list_questions(db, &questions),
            last_user_activity_at(db, run),
            async { Ok(routine_catalog(routines_store).await) },
            routine_history(db),
        )
        .map_err(|e| e.to_string())?;
    let since = approvals_since(run);
    let (replies, last_notes, mut approved_calls, agreed_posts) = tokio::try_join!(
        undelivered_replies(db, run.started_at.0),
        last_pass_notes(db, run.id),
        unspent_approvals(db, since),
        unposted_replies(db, since),
    )
    .map_err(|e| e.to_string())?;
    approved_calls.extend(agreed_posts);
    let reply_ids: Vec<Uuid> = replies.iter().map(|q| q.id).collect();
    let first_shown: Vec<Uuid> = replies
        .iter()
        .filter(|q| q.shown_at.is_none())
        .map(|q| q.id)
        .collect();
    let replies_shown_since = replies.iter().filter_map(|q| q.shown_at).map(|t| t.0).min();
    let (answers, dismissed): (Vec<_>, Vec<_>) = replies
        .into_iter()
        .partition(|q| q.status == QuestionStatus::Answered);
    let within_working_hours = is_within_working_hours(&local_now, config.working_hours.as_ref());
    let during_night_shift = is_night_shift(&local_now, config.night_shift.as_ref());
    let always_on = config.always_on;
    let routines_with_switches = with_switches(&catalog.routines, &config.routines);
    let routines = due_routines(&DueInput {
        routines: &routines_with_switches,
        last_done: &history.last_done,
        last_offered: &history.last_offered,
        now,
        within_working_hours,
        during_night_shift,
        limit: usize::try_from(config.max_routines_per_pass).unwrap_or(0),
    });
    // Most passes have no routine naming a tool, and skip the registry read.
    let registry: Vec<ToolRow> = if routines.iter().any(|r| !r.tools.is_empty()) {
        list_registry_tools_in(db)
            .await
            .map_err(|e| e.to_string())?
            .iter()
            .map(ToolRow::from)
            .collect()
    } else {
        Vec::new()
    };
    let refused: HashSet<String> = PASS_REFUSED_TOOLS
        .iter()
        .map(|name| format!("builtin:{name}"))
        .collect();
    let routine_tools = resolve_routine_tools(&routines, &registry, &refused);
    // Expired first, so a watch past its end is reported as expired rather than checked.
    if let Err(e) = expire_watches(db, Timestamp(now)).await {
        tracing::error!("[heads-down] expiring watches failed: {e}");
    }
    let watches = match due_watches(db, Timestamp(now), MAX_WATCHES_PER_PASS).await {
        Ok(due) => {
            let ids: Vec<Uuid> = due.iter().map(|w| w.id).collect();
            match mark_watches_offered(db, &ids, Timestamp(now)).await {
                Ok(()) => due,
                Err(e) => {
                    tracing::error!("[heads-down] reading due watches failed: {e}");
                    Vec::new()
                }
            }
        }
        Err(e) => {
            tracing::error!("[heads-down] reading due watches failed: {e}");
            Vec::new()
        }
    };
    let watch_ids: Vec<Uuid> = watches.iter().map(|w| w.id).collect();
    let watch_links = load_links_by_stream(db, &watch_ids)
        .await
        .unwrap_or_else(|e| {
            tracing::error!("[heads-down] reading the watches' links failed: {e}");
            Default::default()
        });
    // Only while the routine can actually run and knows whose messages to
    // look for; otherwise the Messages step keeps reading Slack.
    let slack_watcher_on = config.max_routines_per_pass > 0
        && routines_with_switches.iter().any(|r| {
            r.name == SLACK_WATCHER
                && r.enabled
                && (within_working_hours || !r.working_hours_only)
                && r.config.contains_key("handle")
        });
    let minutes_since_user_replied =
        ((now - last_activity).num_milliseconds() as f64 / 60_000.0).round() as i64;
    // A failed pass left no notes of its own, so this one is told what it got through.
    let last_failure = match last
        .as_ref()
        .and_then(|p| Some((p.error.clone()?, p.chat_session_id?)))
    {
        Some((error, session)) => Some(LastFailure {
            error,
            activity: pass_tool_calls(db, session)
                .await
                .map_err(|e| e.to_string())?,
        }),
        None => None,
    };

    let session = create_session(db, Some(&format!("Heads down · {}", iso(now))), true)
        .await
        .map_err(|e| e.to_string())?;
    let routine_names: Vec<String> = routines.iter().map(|r| r.name.clone()).collect();
    let pass = start_pass(db, run.id, session.id, &routine_names)
        .await
        .map_err(|e| e.to_string())?;
    publish(
        state,
        HeadsDownStreamEvent::PassStarted {
            pass_id: pass.id.to_string(),
        },
    );

    let outcome = Arc::new(Mutex::new(PassOutcome::default()));
    let hub = state.heads_down.hub.clone();
    let changed: Arc<dyn Fn() + Send + Sync> =
        Arc::new(move || hub.publish(HeadsDownStreamEvent::Changed));
    let timeout = options.timeout.unwrap_or(Duration::from_secs(
        u64::try_from(config.pass_timeout_minutes).unwrap_or(0) * 60,
    ));
    let stop = PassStop {
        cancel: CancellationToken::new(),
        stopped_by: Arc::default(),
        stop_timer: Arc::default(),
        timeout,
    };
    let timeout_timer = {
        let cancel = stop.cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(timeout).await;
            cancel.cancel();
        })
    };
    let handles = &state.heads_down;
    {
        let stop = stop.clone();
        handles.set_pass_abort(Some(Arc::new(move || stop.stop(StoppedBy::User))));
    }
    {
        let stop = stop.clone();
        handles.set_pass_stop_time_handler(Some(Arc::new(move |at| stop.move_stop_time(at))));
    }
    // Read again now the handler is set: `run` is from before the pass got
    // ready, and a stop time changed since then reached no handler.
    let stop_at = get_active_run(db)
        .await
        .ok()
        .flatten()
        .filter(|active| active.id == run.id)
        .map_or(run.stop_at, |active| active.stop_at);
    stop.arm_read_stop_time(stop_at.map(|t| t.0));
    let announced_merges = AnnouncedMerges::default();
    let pass_started_at = Utc::now();
    let stand_ins = options.stand_ins.as_ref();
    let merge_feedback = match stand_ins {
        Some(s) => merge_feedback_loader(db.clone(), s.pr_detail.clone()),
        None => options
            .merge_feedback
            .clone()
            .unwrap_or_else(|| provider_loader(state, db.clone())),
    };

    let mut prompt_sent = false;
    let mut attempt = AttemptRecord::default();
    // Whether `attempt` is already in the transcript, so a failure after it can't save it twice.
    let mut attempt_saved = false;
    let mut error: Option<(PassFailure, String)> = None;
    let mut wake_ids: Vec<Uuid> = Vec::new();
    // Whether the model said or called anything, so has read the prompt.
    let mut model_answered = false;
    let mounts = state.mounted_tools.hold(&session.id.to_string());

    let body = async {
        // Stopped, paused or past its stop time while the pass was getting
        // ready: its handlers weren't registered yet.
        if !may_run_passes(db, run.id)
            .await
            .map_err(|e| e.to_string())?
        {
            let active = get_active_run(db).await.map_err(|e| e.to_string())?;
            let by = if active.as_ref().is_some_and(|a| a.id == run.id)
                && ms_until_stop(active.as_ref(), Utc::now()) == Some(0)
            {
                StoppedBy::StopTime
            } else {
                StoppedBy::User
            };
            stop.stop(by);
            return Err("stopped before it started".to_string());
        }
        let last_said = last_said(db, run.id, LAST_SAID_SHOWN)
            .await
            .map_err(|e| e.to_string())?;
        let said: Vec<HeadsDownMessage> = earlier.iter().chain(&messages).cloned().collect();
        // Guidance alone, with nothing said this run, mustn't turn on auto-approval.
        let user_said_something =
            run.focus.as_deref().is_some_and(|f| !f.is_empty()) || !said.is_empty();
        let user_request = user_request_for(run, &said, config.guidance.as_deref());
        let (model, budget, model_ref) = match (stand_ins, &options.model) {
            (Some(s), _) => (s.model.clone(), s.budget, Some(s.model_ref.clone())),
            (None, Some(model)) => (model.clone(), DEFAULT_CHAT_CONFIG, None),
            (None, None) => {
                let (model, budget, model_ref) =
                    pass_model(&state.secrets, &state.settings, &config).await?;
                (model, budget, Some(model_ref))
            }
        };
        let session_key = session.id.to_string();
        let mut mounted = pass_tool_ids(state, always_on);
        mounted.extend(routine_tools.ids.iter().cloned());
        state.mounted_tools.mount(&session_key, &mounted);

        // Claimed only once the pass has a model to run on: each claim uses up
        // one of a wake-up's few deliveries.
        let wakes = claim_due_wakes(db, now).await.map_err(|e| e.to_string())?;
        wake_ids = wakes.iter().map(|w| w.id).collect();
        let pending_wakes = list_pending_wakes(db).await.map_err(|e| e.to_string())?;
        mark_replies_shown(db, &reply_ids)
            .await
            .map_err(|e| e.to_string())?;
        // Repeats come with every call made since they were first shown, not
        // only the last pass's: any of those passes may have acted on them.
        let shown_since = wakes
            .iter()
            .filter(|w| w.wake_deliveries > 1)
            .filter_map(|w| w.fired_at)
            .chain(replies_shown_since)
            .min();
        let calls_since_shown = match shown_since {
            Some(since) => {
                let mut except = vec![pass.id];
                // Already listed with its error.
                except.extend(last.as_ref().filter(|p| p.error.is_some()).map(|p| p.id));
                tool_calls_since(db, run.id, since, &except)
                    .await
                    .map_err(|e| e.to_string())?
            }
            None => vec![],
        };
        // Before the claim, so a new comment isn't listed as an earlier one too.
        let earlier_comments = earlier_stream_comments(db, EARLIER_COMMENTS_PER_STREAM)
            .await
            .map_err(|e| e.to_string())?;
        // Marked read as the prompt is built, not after the pass: once a pass
        // has a comment, deleting it wouldn't take it back.
        let comments = claim_stream_comments(db, MESSAGES_SHOWN)
            .await
            .map_err(|e| e.to_string())?;
        if !comments.is_empty() {
            changed();
        }
        if !comments.is_empty() || !earlier_comments.is_empty() {
            mark_pass_had_comments(db, pass.id)
                .await
                .map_err(|e| e.to_string())?;
        }
        let any_pass_had_comments = any_pass_had_comments(db).await.map_err(|e| e.to_string())?;

        let tool_deps = PassToolDeps {
            state: state.clone(),
            db: db.clone(),
            outcome: outcome.clone(),
            on_changed: changed.clone(),
            announced_merges: announced_merges.clone(),
            offered_routines: routine_names.clone(),
            merge_feedback: Some(merge_feedback.clone()),
            offered_watches: watches.iter().map(|w| w.id).collect(),
            always_on,
        };
        let review_deps: Arc<dyn ReviewDeps> = options
            .review_deps
            .clone()
            .unwrap_or_else(|| Arc::new(LlmReviewDeps(state.clone())));
        let confirm_builtins =
            pass_confirmed_tools(&builtin_tool_families(&ToolDeps::for_metadata(state)));
        let instructions = if always_on {
            format!("{PASS_INSTRUCTIONS}\n\n{ALWAYS_ON_INSTRUCTIONS}")
        } else {
            PASS_INSTRUCTIONS.to_string()
        };
        let review_prep_since = routines
            .iter()
            .any(|r| r.name == REVIEW_PREP_ROUTINE)
            .then_some(pass_started_at);

        let mut message = build_pass_prompt(&PassContext {
            now: local_now.fixed_offset(),
            run: run.clone(),
            guidance: config.guidance.clone(),
            within_working_hours,
            during_night_shift,
            always_on,
            minutes_since_user_replied,
            messages: messages.clone(),
            earlier_messages: earlier.clone(),
            comments,
            earlier_comments,
            answers,
            dismissed,
            approved_calls,
            open_questions,
            last_said,
            last_notes,
            last_failure,
            calls_since_shown,
            routines: routines
                .iter()
                .map(|r| PromptRoutine {
                    name: r.name.clone(),
                    prompt: r.prompt.clone(),
                    once: r.once,
                    config: r.config_json(),
                })
                .collect(),
            routines_last_done: history.last_done.clone(),
            routine_tools: routine_tools
                .by_routine
                .iter()
                .map(|(name, matches)| {
                    let shown = matches
                        .iter()
                        .map(|m| PromptRoutineTool {
                            tool: m.tool.clone(),
                            matched_ids: m.matched_ids.clone(),
                            problem: m.problem.clone(),
                        })
                        .collect();
                    (name.clone(), shown)
                })
                .collect(),
            watches: watches
                .iter()
                .map(|w| PromptWatch {
                    id: w.id,
                    title: w.title.clone(),
                    condition: w.watch_condition.clone(),
                    links: watch_links
                        .get(&w.id)
                        .into_iter()
                        .flatten()
                        .filter_map(|link| link.link_ref.target())
                        .collect(),
                    waiting_on: w.waiting_on.clone(),
                    expires_at: w.expires_at.map(|t| t.0),
                })
                .collect(),
            slack_watcher_on,
            wakes,
            pending_wakes,
        });

        let turn_params = |message: String| {
            let mut params =
                AgentTurnParams::new(state.clone(), model.clone(), session.id, message);
            params.model_ref = model_ref.clone();
            params.budget = budget;
            params.user_metadata = Some(ChatMessageMetadata {
                source: Some(MessageSource::HeadsDown),
                ..ChatMessageMetadata::default()
            });
            params.cancel = stop.cancel.clone();
            params.approval = Some(pass_approval_hooks(
                state,
                db.clone(),
                run.clone(),
                changed.clone(),
                PassHookOptions {
                    review: stand_ins.is_none().then(|| PassReviewContext {
                        db: db.clone(),
                        // With nothing the user said this run, no call can be shown to fit it.
                        user_request: if user_said_something {
                            user_request.clone()
                        } else {
                            String::new()
                        },
                        any_pass_had_comments,
                        cancel: stop.cancel.clone(),
                        deps: review_deps.clone(),
                    }),
                    announced_merges: announced_merges.clone(),
                    within_working_hours,
                    merge_feedback: Some(merge_feedback.clone()),
                    send_instruction: stand_ins.map(|s| s.send_instruction.clone()),
                    review_prep_since,
                    check_pr: Some(
                        stand_ins
                            .map_or_else(|| pr_state_check(state.clone()), |s| s.check_pr.clone()),
                    ),
                },
            ));
            params.confirm_builtins = Some(confirm_builtins.clone());
            params.instructions = Some(instructions.clone());
            params.extra_tools = build_pass_tools(&tool_deps);
            params.live_tools = stand_ins.map(|s| s.live_tools.clone());
            params.stand_in = stand_ins.map(|s| s.tool.clone());
            params.max_retries = Some(PASS_MODEL_RETRIES);
            params
        };
        // Every call made this pass, across retries, for the retry prompt.
        let mut calls_this_pass: Vec<ToolActivity> = Vec::new();
        let retry_delays = options
            .retry_delays
            .clone()
            .unwrap_or_else(|| PASS_RETRY_DELAYS.to_vec());
        for retry in 0.. {
            attempt = AttemptRecord::default();
            attempt_saved = false;
            let mut result = AttemptResult::default();
            let mut turn = run_agent_turn(turn_params(message.clone()));
            while let Some(event) = turn.next().await {
                prompt_sent = true;
                attempt.record(&event);
                model_answered |= !attempt.text.is_empty() || !attempt.activity.is_empty();
                if let AgentEvent::Error {
                    message,
                    transient,
                    saved,
                    model_stopped,
                    ..
                } = &event
                {
                    result.error = Some(message.clone());
                    result.transient = *transient;
                    result.saved = *saved;
                    result.model_stopped = *model_stopped;
                }
                publish(
                    state,
                    HeadsDownStreamEvent::PassEvent {
                        pass_id: pass.id.to_string(),
                        event,
                    },
                );
            }
            calls_this_pass.extend(attempt.activity.iter().cloned());
            let Some(failure) = result.error else {
                error = None;
                break;
            };
            if !result.saved {
                save_attempt_transcript(db, session.id, &attempt, &stop.ending_note(&failure))
                    .await
                    .map_err(|e| e.to_string())?;
            }
            attempt_saved = true;
            // Cut short by the stop or the timeout: that is the cancel's doing,
            // and a provider error from an earlier attempt stays the pass's error.
            if stop.cancel.is_cancelled() {
                break;
            }
            let kind = if result.model_stopped {
                PassFailure::Unfinished
            } else {
                PassFailure::Broken
            };
            error = Some((kind, failure.clone()));
            let finished = outcome.lock().unwrap_or_else(|e| e.into_inner()).finished;
            // Once finish_pass has run there is nothing left to retry.
            let delay = retry_delays.get(retry).copied();
            let Some(delay) = delay.filter(|_| !finished && result.transient) else {
                break;
            };
            publish(
                state,
                HeadsDownStreamEvent::PassRetrying {
                    pass_id: pass.id.to_string(),
                    retry_at: iso(Utc::now() + ChronoDuration::from_std(delay).unwrap_or_default()),
                },
            );
            tracing::warn!(
                "[heads-down] pass hit a provider error, retrying in {}s: {failure}",
                delay.as_secs()
            );
            wait(delay, &stop.cancel).await;
            if stop.cancel.is_cancelled() {
                break;
            }
            message = build_retry_prompt(&failure, &calls_this_pass);
        }
        Ok(())
    };
    if let Err(e) = body.await {
        let message = stored_error(&e);
        tracing::error!("[heads-down] pass failed: {message}");
        // A failure caused by the stop or the timeout isn't the pass's own.
        if !stop.cancel.is_cancelled() {
            error = Some((PassFailure::Broken, message.clone()));
        }
        if !attempt_saved
            && let Err(save_error) =
                save_attempt_transcript(db, session.id, &attempt, &stop.ending_note(&message)).await
        {
            tracing::error!(
                "[heads-down] saving the failed pass's transcript failed: {save_error}"
            );
        }
    }
    timeout_timer.abort();
    stop.disarm();
    handles.set_pass_abort(None);
    handles.set_pass_stop_time_handler(None);
    drop(mounts);
    // Seen once a pass has had them in its prompt, even one that failed
    // part-way: re-sending the same instruction every pass would loop on it.
    if prompt_sent {
        let ids: Vec<Uuid> = messages.iter().map(|m| m.id).collect();
        if let Err(e) = mark_messages_seen(db, &ids).await {
            tracing::error!("[heads-down] marking messages seen failed: {e}");
        }
    }

    let outcome = outcome.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let stopped_by = stop.stopped_by();
    // Only now: a pass cut short may not have acted on them, so a later one
    // is given them again.
    if outcome.finished {
        if let Err(e) = mark_replies_delivered(db, &reply_ids).await {
            tracing::error!("[heads-down] marking answers delivered failed: {e}");
        }
        if let Err(e) = mark_wakes_delivered(db, &wake_ids).await {
            tracing::error!("[heads-down] marking wake-ups delivered failed: {e}");
        }
    } else if !model_answered {
        if let Err(e) = unmark_replies_shown(db, &first_shown).await {
            tracing::error!("[heads-down] marking answers unread failed: {e}");
        }
        if let Err(e) = return_wakes(db, &wake_ids).await {
            tracing::error!("[heads-down] giving wake-ups back failed: {e}");
        }
    }
    // Once finish_pass has run, the pass is done: a turn that then ends with
    // no closing text, or fails on a later step, hasn't lost anything. A stop
    // the user asked for, or the stop time they set, is not a failure.
    if outcome.finished || stopped_by.is_some() {
        error = None;
    } else if stop.timed_out() {
        // The turn reports a timeout as a plain stop, which reads as the
        // user's doing, so the timeout is named here, with the provider error
        // before it if there was one.
        let ran_out = format!(
            "ran out of time after {} minutes",
            (timeout.as_secs_f64() / 60.0).round()
        );
        error = Some(match error {
            Some((kind, e)) => (kind, format!("{ran_out} (after: {e})")),
            None => (PassFailure::Unfinished, ran_out),
        });
    } else if error.is_none() {
        error = Some((
            PassFailure::Unfinished,
            "the pass ended without calling finish_pass".into(),
        ));
    }
    let (failure, error) = error
        .map(|(kind, e)| (kind, clip(&e, MAX_ERROR_CHARS)))
        .unzip();
    // The pass is recorded whatever happens here: a failure to read the
    // streams just loses the idle reasons, not the record.
    let awake = list_streams(
        db,
        &ListStreamsOptions {
            awake_at: Some(Timestamp::now()),
            exclude_paused: true,
            ..Default::default()
        },
    )
    .await
    .inspect_err(|e| tracing::error!("[heads-down] reading streams for the sleep failed: {e}"))
    .ok();
    let sleep = choose_sleep(
        &SleepInput {
            // A failed pass sleeps as if idle, so a broken provider isn't retried every few minutes.
            requested_minutes: if error.is_some() {
                Some(config.idle_sleep_minutes)
            } else {
                outcome.sleep_minutes
            },
            within_working_hours,
            // A stream that is active but snoozed (wake_at ahead) can't be pushed now either.
            open_streams: awake.as_ref().map_or(0, Vec::len),
            all_waiting: awake.as_ref().is_none_or(|streams| {
                streams
                    .iter()
                    .all(|s| s.stream.status != WorkStreamStatus::Active)
            }),
            user_away: minutes_since_user_replied >= config.user_away_after_minutes,
            during_night_shift,
        },
        &config,
    );
    let sleep_reason = match (stopped_by, &outcome.reason) {
        (Some(StoppedBy::User), _) => STOPPED_BY_USER.to_string(),
        (Some(StoppedBy::StopTime), _) => REACHED_STOP_TIME.to_string(),
        (None, Some(reason)) => format!("{reason} ({})", sleep.reason),
        (None, None) => sleep.reason.clone(),
    };
    finish_pass(
        db,
        pass.id,
        &FinishPassInput {
            notes: outcome.notes.clone(),
            sleep_minutes: sleep.minutes,
            sleep_reason: sleep_reason.clone(),
            error,
            routines_done: outcome.routines_done.clone(),
        },
    )
    .await
    .map_err(|e| e.to_string())?;
    if let Err(e) = remove_finished_once_routines(
        routines_store,
        &state.settings,
        &outcome.routines_done,
        pass.started_at.0,
    )
    .await
    {
        tracing::error!("[heads-down] removing finished one-off routines failed: {e}");
    }
    let finished = Utc::now();
    let next_pass = next_pass_at(db, &config, finished, sleep.minutes)
        .await
        .unwrap_or(finished + ChronoDuration::minutes(sleep.minutes));
    publish(
        state,
        HeadsDownStreamEvent::PassFinished {
            pass_id: pass.id.to_string(),
            sleep_minutes: sleep.minutes,
            next_pass_at: iso(next_pass),
        },
    );
    Ok(PassResult {
        pass_id: pass.id,
        sleep_minutes: sleep.minutes,
        sleep_reason,
        failure,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelSource {
    Saved,
    Default,
}

/// The model passes run on, and whether it was saved or is the default.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct PassModelChoice {
    pub provider: String,
    pub model: String,
    pub source: ModelSource,
}

/// The saved model, or the default chat model when none is saved. `None`
/// when no provider is configured.
pub async fn pass_model_choice(
    secrets: &SecretBlob,
    settings: &SettingsStore,
    config: &super::config::HeadsDownConfig,
) -> Result<Option<PassModelChoice>, String> {
    if let (Some(provider), Some(model)) = (&config.provider, &config.model) {
        return Ok(Some(PassModelChoice {
            provider: provider.clone(),
            model: model.clone(),
            source: ModelSource::Saved,
        }));
    }
    let ctx = provider_context(secrets, settings)
        .await
        .map_err(|e| e.to_string())?;
    Ok(
        yarvis_llm::registry::default_provider_model(&ctx).map(|d| PassModelChoice {
            provider: d.provider,
            model: d.model,
            source: ModelSource::Default,
        }),
    )
}

/// What the user asked for in this run, in their own words, for the decision
/// model to judge a call against: the focus, their standing guidance, and
/// their messages, oldest first.
pub fn user_request_for(
    run: &HeadsDownRun,
    messages: &[HeadsDownMessage],
    guidance: Option<&str>,
) -> String {
    // The reviewer reads only so much, and keeps the start. The focus and the
    // guidance go first, then as many messages as fit, newest kept: the latest
    // instruction ("stop posting in #billing") is the one that must not be cut.
    let focus = run
        .focus
        .as_deref()
        .filter(|f| !f.is_empty())
        .map(|f| utf16_prefix(f, MAX_REQUEST_CHARS / 2));
    let rules = guidance
        .map(str::trim)
        .filter(|g| !g.is_empty())
        .map(|g| utf16_prefix(g, MAX_REQUEST_CHARS / 4));
    let mut budget = MAX_REQUEST_CHARS as i64
        - focus.map_or(0, utf16_len) as i64
        - rules.map_or(0, utf16_len) as i64;
    let mut newest_first: Vec<_> = messages.iter().collect();
    newest_first.sort_by_key(|m| std::cmp::Reverse(m.created_at.0));
    let mut kept = Vec::new();
    for message in newest_first {
        let cost = utf16_len(&message.body) as i64 + 2;
        if cost > budget {
            break;
        }
        kept.insert(0, message.body.as_str());
        budget -= cost;
    }
    focus
        .into_iter()
        .chain(rules)
        .chain(kept.into_iter().filter(|m| !m.is_empty()))
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// The first `max` UTF-16 units of `text`.
fn utf16_prefix(text: &str, max: usize) -> &str {
    let mut units = 0;
    for (i, c) in text.char_indices() {
        units += c.len_utf16();
        if units > max {
            return &text[..i];
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, Utc};
    use uuid::Uuid;
    use yarvis_db::Timestamp;

    use super::*;
    use crate::features::heads_down::service::RunStatus;

    fn assert_send<T: Send>(_: T) {}

    /// The loop spawns a pass on a multi-threaded runtime, so it must be Send.
    #[allow(dead_code)]
    fn run_pass_is_send(state: AppState, db: PgPool, run: HeadsDownRun) {
        assert_send(run_pass(&state, &db, &run, PassOptions::default()));
    }

    fn run(focus: Option<&str>) -> HeadsDownRun {
        HeadsDownRun {
            id: Uuid::nil(),
            focus: focus.map(Into::into),
            status: RunStatus::Active,
            started_at: Timestamp(DateTime::<Utc>::UNIX_EPOCH),
            stopped_at: None,
            paused_at: None,
            stop_at: None,
        }
    }

    fn message(body: &str, minute: i64) -> HeadsDownMessage {
        HeadsDownMessage {
            id: Uuid::nil(),
            body: body.into(),
            created_at: Timestamp(DateTime::<Utc>::UNIX_EPOCH + chrono::Duration::minutes(minute)),
            seen_at: None,
            stream_id: None,
        }
    }

    #[test]
    fn gives_the_focus_then_the_users_messages_oldest_first() {
        assert_eq!(
            user_request_for(
                &run(Some("Ship billing")),
                &[message("second", 2), message("first", 1)],
                None
            ),
            "Ship billing\n\nfirst\n\nsecond"
        );
    }

    #[test]
    fn drops_the_oldest_messages_first_when_they_dont_all_fit() {
        let long = "x".repeat(3990);
        let request = user_request_for(
            &run(Some("Ship billing")),
            &[message(&long, 1), message("stop posting in #billing", 2)],
            None,
        );
        assert!(request.contains("stop posting in #billing"));
        assert!(!request.contains(&long));
    }

    #[test]
    fn works_with_no_focus() {
        assert_eq!(
            user_request_for(&run(None), &[message("only this", 1)], None),
            "only this"
        );
    }

    #[test]
    fn puts_the_standing_guidance_after_the_focus_so_a_rule_like_no_merges_reaches_the_reviewer() {
        assert_eq!(
            user_request_for(
                &run(Some("Ship billing")),
                &[message("go", 1)],
                Some("Don't merge while the market is open")
            ),
            "Ship billing\n\nDon't merge while the market is open\n\ngo"
        );
    }
}
