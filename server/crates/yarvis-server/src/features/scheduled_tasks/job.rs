//! Runs the scheduled tasks that have come due, each as a turn in the chat
//! that scheduled it, and rings the attention bell with what it found.
//!
//! The turn has nobody at the other end to approve anything, so
//! `run_agent_turn` gives it only the read-only tools a scheduled task may
//! use and no MCP tools.

use std::sync::Arc;
use std::time::Duration;

use chrono::SecondsFormat;
use futures_util::future::{BoxFuture, join_all};
use futures_util::{FutureExt, StreamExt};
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;
use yarvis_llm::error::{describe_error, redact_secrets};
use yarvis_llm::registry::{default_provider_model, resolve_model};

use super::service::{
    ChatScheduledTask, MAX_SCHEDULED_TASK_ATTEMPTS, claim_due_scheduled_tasks, collapse_whitespace,
    has_follow_up, record_scheduled_task_error,
};
use crate::AppState;
use crate::features::attention::nav_target::AttentionNavTarget;
use crate::features::attention::service::{
    AttentionCategory, AttentionKind, AttentionSource, NewAttention, create_attention,
};
use crate::features::chat::agent::{AgentEvent, AgentTurnParams, ModelRef, run_agent_turn};
use crate::features::chat::config::get_chat_budget;
use crate::features::chat::tool_family::ScheduledTaskOrigin;
use crate::features::chat::types::{ChatMessageMetadata, MessageSource, ScheduledTaskMarker};
use crate::features::jobs::scheduler::{JobDefinition, JobLane, JobResult};
use crate::features::llm::provider_context;

/// Tasks started per tick. The rest wait a minute for the next one.
const MAX_PER_RUN: usize = 5;

/// How long one task's turn gets before it is abandoned.
const SCHEDULED_TASK_TURN_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// Steps a task's turn gets, well under a typed turn's budget: it should read
/// a few things and report, and a chain of them repeats up to
/// `MAX_SCHEDULED_TASK_ATTEMPTS` times.
const SCHEDULED_TASK_MAX_STEPS: u32 = 10;

/// How much of the reply the notification carries; the rest is in the chat.
const MAX_BODY_CHARS: usize = 300;

const TIMED_OUT: &str = "the scheduled task timed out";

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ScheduledTaskTurnOutcome {
    /// The reply the turn ended with.
    pub reply: Option<String>,
    /// Set when the turn called `request_attention`.
    pub attention_reason: Option<String>,
    /// Set when the turn could not run or the model failed.
    pub error: Option<String>,
}

pub struct TurnInput {
    pub state: AppState,
    pub scheduled_task: ChatScheduledTask,
    /// Cancelled when the turn runs past its timeout.
    pub cancel: CancellationToken,
}

/// Runs one task's turn. An `Err` is a turn that broke outright, reported
/// the same way as an outcome with an error.
pub type ScheduledTaskTurnRunner = Arc<
    dyn Fn(TurnInput) -> BoxFuture<'static, Result<ScheduledTaskTurnOutcome, String>> + Send + Sync,
>;

/// The text the task's turn is stored as. The header is what tells the user
/// that this was the assistant's own note and not something they typed.
pub fn scheduled_task_message(scheduled_task: &ChatScheduledTask) -> String {
    let run = if scheduled_task.attempt > 1 {
        format!(", run {}", scheduled_task.attempt)
    } else {
        String::new()
    };
    format!(
        "[Scheduled task: {}{run}, scheduled {}]\n{}",
        scheduled_task.title,
        scheduled_task
            .created_at
            .to_rfc3339_opts(SecondsFormat::Millis, true),
        scheduled_task.prompt
    )
}

fn error_outcome(error: impl Into<String>) -> ScheduledTaskTurnOutcome {
    ScheduledTaskTurnOutcome {
        error: Some(error.into()),
        ..Default::default()
    }
}

async fn run_scheduled_task_turn(input: TurnInput) -> Result<ScheduledTaskTurnOutcome, String> {
    let TurnInput {
        state,
        scheduled_task: task,
        cancel,
    } = input;
    let ctx = provider_context(&state.secrets, &state.settings)
        .await
        .map_err(|e| e.to_string())?;
    let chosen = match (&task.provider, &task.model) {
        (Some(provider), Some(model)) => Some((provider.clone(), model.clone())),
        _ => default_provider_model(&ctx).map(|d| (d.provider, d.model)),
    };
    let Some((provider, model_id)) = chosen else {
        return Ok(error_outcome("no chat model is configured"));
    };
    let model = match resolve_model(&ctx, &provider, &model_id, None) {
        Ok(model) => model,
        Err(e) => {
            return Ok(error_outcome(format!(
                "model unavailable ({provider} / {model_id}): {}",
                describe_error(&e)
            )));
        }
    };
    let mut budget = get_chat_budget(&state.settings, &ctx, &provider, &model_id)
        .await
        .map_err(|e| e.to_string())?;
    budget.max_steps = budget.max_steps.min(SCHEDULED_TASK_MAX_STEPS);

    let mut params = AgentTurnParams::new(
        state.clone(),
        model,
        task.session_id,
        scheduled_task_message(&task),
    );
    params.budget = budget;
    params.model_ref = Some(ModelRef {
        provider,
        model: model_id,
    });
    params.user_metadata = Some(ChatMessageMetadata {
        source: Some(MessageSource::ScheduledTask),
        scheduled_task: Some(ScheduledTaskMarker {
            id: task.id.to_string(),
            attempt: u32::try_from(task.attempt).unwrap_or(0),
            origin: task.origin,
        }),
        ..ChatMessageMetadata::default()
    });
    params.cancel = cancel.clone();
    params.provider_ctx = Some(Arc::new(ctx));

    let mut outcome = ScheduledTaskTurnOutcome::default();
    let mut turn = run_agent_turn(params);
    while let Some(event) = turn.next().await {
        match event {
            AgentEvent::Done { text, .. } => outcome.reply = Some(text),
            AgentEvent::Attention { reason } => outcome.attention_reason = reason,
            AgentEvent::Error { message, .. } => outcome.error = Some(message),
            _ => {}
        }
    }
    // A cancel ends the turn the way a user's Stop does, and the error it
    // reports says so; this one wasn't the user's doing.
    if cancel.is_cancelled() {
        outcome.error = Some(TIMED_OUT.to_string());
    }
    Ok(outcome)
}

/// Settles after the timeout even if the turn doesn't. Cancelling only stops
/// work that listens for it, and a tool stuck on a slow call would otherwise
/// keep every later scheduled task waiting.
async fn with_hard_timeout(
    run: &ScheduledTaskTurnRunner,
    state: &AppState,
    scheduled_task: &ChatScheduledTask,
) -> ScheduledTaskTurnOutcome {
    let cancel = CancellationToken::new();
    let turn = run(TurnInput {
        state: state.clone(),
        scheduled_task: scheduled_task.clone(),
        cancel: cancel.clone(),
    });
    // A panicking runner is a turn that broke, not a tick that dies.
    let turn = std::panic::AssertUnwindSafe(turn).catch_unwind();
    match tokio::time::timeout(SCHEDULED_TASK_TURN_TIMEOUT, turn).await {
        Ok(Ok(Ok(outcome))) => outcome,
        Ok(Ok(Err(error))) => error_outcome(error),
        Ok(Err(_)) => error_outcome("the scheduled task's turn failed"),
        Err(_) => {
            cancel.cancel();
            error_outcome(TIMED_OUT)
        }
    }
}

/// Where the bell item takes the user. A heads-down pass's chat is hidden, so
/// its tasks open the Heads down page; any other opens the chat the task ran
/// in.
fn nav_target_for(scheduled_task: &ChatScheduledTask) -> AttentionNavTarget {
    match scheduled_task.origin {
        ScheduledTaskOrigin::HeadsDown => AttentionNavTarget::HeadsDown,
        ScheduledTaskOrigin::Chat => AttentionNavTarget::Chat {
            session_id: Some(scheduled_task.session_id.to_string()),
        },
    }
}

/// The notification body. It is model text written after reading third-party
/// content and is shown in the bell and as an OS notification, so it is kept
/// to one redacted line; the full answer is in the chat.
fn notification_body(text: Option<&str>) -> Option<String> {
    let line = redact_secrets(&collapse_whitespace(text.unwrap_or_default()));
    if line.is_empty() {
        return None;
    }
    Some(match line.char_indices().nth(MAX_BODY_CHARS) {
        Some((cut, _)) => format!("{}…", &line[..cut]),
        None => line,
    })
}

async fn notify_task_result(
    db: &PgPool,
    scheduled_task: &ChatScheduledTask,
    kind: AttentionKind,
    title: String,
    body: Option<String>,
) -> sqlx::Result<()> {
    create_attention(
        db,
        NewAttention {
            session_key: Some(format!("scheduled-task:{}", scheduled_task.id)),
            body,
            nav_target: Some(nav_target_for(scheduled_task).to_value()),
            ..NewAttention::new(
                AttentionSource::ChatAgent,
                kind,
                AttentionCategory::General,
                title,
            )
        },
    )
    .await?;
    Ok(())
}

async fn run_due_scheduled_task(
    state: &AppState,
    db: &PgPool,
    scheduled_task: &ChatScheduledTask,
    run_turn: &ScheduledTaskTurnRunner,
) -> sqlx::Result<()> {
    let outcome = with_hard_timeout(run_turn, state, scheduled_task).await;
    if let Some(error) = outcome.error {
        let error = redact_secrets(&error);
        tracing::error!("[scheduled-tasks] {} failed: {error}", scheduled_task.id);
        // Deleting the chat cancelled the task, so there is no failure to report.
        if !record_scheduled_task_error(db, scheduled_task.id, &error).await? {
            return Ok(());
        }
        // The user is expecting to hear back; a task that broke must not look
        // like one that is still waiting.
        return notify_task_result(
            db,
            scheduled_task,
            AttentionKind::Error,
            format!("Yarvis · scheduled task failed: {}", scheduled_task.title),
            Some(error),
        )
        .await;
    }
    // A task that only scheduled its next run, with nothing to say, has
    // nothing for the user yet: a CI watch would otherwise ring the bell every
    // ten minutes.
    if outcome.attention_reason.is_none() && has_follow_up(db, scheduled_task).await? {
        return Ok(());
    }
    // The title is always ours, naming the task the user agreed to; what the
    // model said goes in the body, so an injected line can't pose as an app
    // alert.
    let stopped = outcome.attention_reason.is_none()
        && scheduled_task.attempt >= MAX_SCHEDULED_TASK_ATTEMPTS as i32;
    let title = if stopped {
        format!(
            "Yarvis · stopped after {MAX_SCHEDULED_TASK_ATTEMPTS} runs: {}",
            scheduled_task.title
        )
    } else {
        format!("Yarvis · {}", scheduled_task.title)
    };
    let body = notification_body(
        outcome
            .attention_reason
            .as_deref()
            .or(outcome.reply.as_deref()),
    );
    notify_task_result(db, scheduled_task, AttentionKind::Info, title, body).await
}

/// The runner that drives a real chat turn.
pub fn default_turn_runner() -> ScheduledTaskTurnRunner {
    Arc::new(|input| run_scheduled_task_turn(input).boxed())
}

pub fn scheduled_tasks_job(run_turn: ScheduledTaskTurnRunner) -> JobDefinition {
    JobDefinition {
        name: "scheduled-tasks".into(),
        description: "Runs the tasks the assistant scheduled for itself in a chat.".into(),
        // Due on every scheduler tick.
        schedule: crate::features::jobs::schedule::JobSchedule::Interval(Duration::ZERO),
        // How long a crashed batch blocks the next one. A live one renews it.
        lease: Some(SCHEDULED_TASK_TURN_TIMEOUT * MAX_PER_RUN as u32 + Duration::from_secs(60)),
        // Not `Model`: a reminder shouldn't wait behind a long agent job.
        lane: JobLane::Independent,
        run: Arc::new(move |ctx| {
            let run_turn = run_turn.clone();
            async move {
                let db = ctx.state.db.pool().map_err(|e| e.to_string())?.clone();
                let due = claim_due_scheduled_tasks(&db, ctx.now, MAX_PER_RUN as i64)
                    .await
                    .map_err(|e| e.to_string())?;
                if due.is_empty() {
                    return Ok(JobResult {
                        skipped: true,
                        ..Default::default()
                    });
                }
                // One chat's tasks run in order: two turns at once would each
                // replay a history missing the other's messages.
                let mut by_session: Vec<Vec<&ChatScheduledTask>> = Vec::new();
                for task in &due {
                    match by_session
                        .iter_mut()
                        .find(|group| group[0].session_id == task.session_id)
                    {
                        Some(group) => group.push(task),
                        None => by_session.push(vec![task]),
                    }
                }
                let results: Vec<sqlx::Result<()>> =
                    join_all(by_session.into_iter().map(|group| {
                        let (state, db, run_turn) = (&ctx.state, &db, &run_turn);
                        async move {
                            for task in group {
                                run_due_scheduled_task(state, db, task, run_turn).await?;
                            }
                            sqlx::Result::Ok(())
                        }
                    }))
                    .await;
                let failed: Vec<_> = results.into_iter().filter_map(Result::err).collect();
                for error in &failed {
                    tracing::error!(
                        "[scheduled-tasks] could not record an outcome: {}",
                        redact_secrets(&error.to_string())
                    );
                }
                let mut detail = format!("ran {} scheduled task(s)", due.len());
                if !failed.is_empty() {
                    detail.push_str(&format!(", {} chat(s) failed to record", failed.len()));
                }
                Ok(JobResult {
                    detail: Some(detail),
                    ..Default::default()
                })
            }
            .boxed()
        }),
    }
}
