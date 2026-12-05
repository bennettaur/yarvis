//! `schedule_task`, `list_scheduled_tasks` and `cancel_scheduled_task`.
//! Ported from `sidecar/src/scheduledTasks/tools.ts`.

use std::sync::Arc;

use chrono::{SecondsFormat, Utc};
use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use yarvis_llm::generate::{Tool, ToolError};
use yarvis_llm::schema::{UuidString, typed_tool};

use super::service::{
    MAX_SCHEDULED_TASK_ATTEMPTS, MIN_RESCHEDULE_DELAY_MINUTES, ScheduleError, ScheduleTaskInput,
    cancel_scheduled_task, list_pending_scheduled_tasks, schedule_task,
};
use crate::AppState;
use crate::features::chat::tool_family::{
    FamilyTool, ScheduledTaskOrigin, ScheduledTaskTurnContext, ToolDeps, ToolFamily, ToolPolicy,
};

pub fn tools(deps: &ToolDeps) -> ToolFamily {
    // Only a chat turn can schedule a task; the others get a context that is
    // never used.
    let turn = deps
        .scheduled_task
        .clone()
        .unwrap_or(ScheduledTaskTurnContext {
            provider: None,
            model: None,
            attempt: 0,
            scheduled_task_id: None,
            origin: ScheduledTaskOrigin::Chat,
        });
    let ctx = Ctx {
        state: deps.state.clone(),
        session_id: deps.session_id.clone(),
        turn: Arc::new(turn),
    };
    let scheduled_ok = |tool| FamilyTool {
        scheduled_task_ok: true,
        ..FamilyTool::plain(tool)
    };
    ToolFamily {
        tools: vec![
            scheduled_ok(schedule(ctx.clone())),
            scheduled_ok(list(ctx.clone())),
            scheduled_ok(cancel(ctx)),
        ],
        ..ToolFamily::empty("scheduledTasks", ToolPolicy::Always)
    }
}

#[derive(Clone)]
struct Ctx {
    state: AppState,
    session_id: String,
    turn: Arc<ScheduledTaskTurnContext>,
}

impl Ctx {
    /// `None` for a delegated specialist, which runs with no chat session.
    fn session(&self) -> Option<Uuid> {
        Uuid::parse_str(&self.session_id).ok()
    }

    /// Only a heads-down pass itself may ask for a pass: a scheduled task's
    /// read-only turn waking the loop would be a way around its tool limits.
    fn is_heads_down_pass(&self) -> bool {
        self.turn.origin == ScheduledTaskOrigin::HeadsDown
            && self.turn.scheduled_task_id.is_none()
            && self.turn.attempt == 0
    }
}

fn failed(error: impl std::fmt::Display) -> ToolError {
    ToolError::Failed(error.to_string())
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct ScheduleInput {
    /// A few words naming the task, shown in the notification, e.g. 'Check PR status'
    #[schemars(length(min = 1, max = 80))]
    title: String,
    /// Self-contained instructions for your future turn: what to look at, with which tool and ids, and what to report
    #[schemars(length(min = 1, max = 2000))]
    prompt: String,
    /// How long from now to run it
    #[schemars(range(min = 1, max = 20160))]
    delay_minutes: i64,
}

// `ScheduleInput` as a heads-down pass sees it. Every other turn gets the
// schema without `wakePass`, so no other model sees the option. A doc comment
// here would become the schema's description.
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct PassScheduleInput {
    /// A few words naming the task, shown in the notification, e.g. 'Check PR status'
    #[schemars(length(min = 1, max = 80))]
    title: String,
    /// Self-contained instructions for your future turn: what to look at, with which tool and ids, and what to report
    #[schemars(length(min = 1, max = 2000))]
    prompt: String,
    /// How long from now to run it
    #[schemars(range(min = 1, max = 20160))]
    delay_minutes: i64,
    /// Heads-down with always-on only. True to wake heads-down mode for a full pass at that time, with this prompt as a reminder of what to look at, instead of running a read-only turn. None of the read-only limits above apply then: the pass runs under its usual rules. At least 5 minutes out.
    wake_pass: Option<bool>,
}

fn schedule_description() -> String {
    format!(
        "Leave yourself a prompt to run later in this same chat. Use it to check on something that takes time (CI finishing, PRs becoming mergeable, a workspace session getting somewhere) or to come back at a useful moment (a mid-week check-in on the goals the user set on Monday). Write the prompt in your own words: what to look at, with which tool and ids, and what to tell the user. When it runs, the user gets a notification that you have something for them. A task watching something unfinished can schedule the next one, at least {MIN_RESCHEDULE_DELAY_MINUTES} minutes out; a chain stops after {MAX_SCHEDULED_TASK_ATTEMPTS} runs. The future turn runs unattended with read-only tools: it can look things up, report and schedule another task, but it cannot start sessions, write tasks or memories, or use external (MCP) tools. Pick a delay that fits how fast the thing changes rather than the shortest one."
    )
}

fn schedule(ctx: Ctx) -> Arc<dyn Tool> {
    let description = schedule_description();
    if ctx.is_heads_down_pass() {
        typed_tool::<PassScheduleInput, _>("schedule_task", &description, move |input, _| {
            run_schedule(
                ctx.clone(),
                ScheduleInput {
                    title: input.title,
                    prompt: input.prompt,
                    delay_minutes: input.delay_minutes,
                },
                input.wake_pass == Some(true),
            )
        })
    } else {
        typed_tool::<ScheduleInput, _>("schedule_task", &description, move |input, _| {
            run_schedule(ctx.clone(), input, false)
        })
    }
}

/// Whether heads-down mode is set to always-on, read the way the heads-down
/// settings read it: anything but a stored `true` is off.
async fn heads_down_always_on(state: &AppState) -> Result<bool, ToolError> {
    let stored = state
        .settings
        .read_section_async::<Value>("headsDown")
        .await
        .map_err(failed)?;
    Ok(stored.is_some_and(|s| s.get("alwaysOn") == Some(&Value::Bool(true))))
}

fn run_schedule(
    ctx: Ctx,
    input: ScheduleInput,
    wakes_pass: bool,
) -> BoxFuture<'static, Result<Value, ToolError>> {
    async move {
        if wakes_pass && !heads_down_always_on(&ctx.state).await? {
            return Ok(
                json!({ "error": "wake-ups need always-on heads-down mode; leave wakePass out" }),
            );
        }
        // A delegated specialist runs with no session. The delegation rules
        // already keep these tools from it; this stops a row being written if
        // that ever changes.
        let Some(session_id) = ctx.session() else {
            return Ok(json!({ "error": "there is no chat to come back to from here" }));
        };
        let db = ctx.state.db.pool().map_err(failed)?;
        let turn = &ctx.turn;
        let scheduled = schedule_task(
            db,
            ScheduleTaskInput {
                session_id,
                title: input.title,
                prompt: input.prompt,
                delay_minutes: input.delay_minutes,
                origin: turn.origin,
                provider: turn.provider.clone(),
                model: turn.model.clone(),
                attempt: turn.attempt + 1,
                parent_id: turn
                    .scheduled_task_id
                    .as_deref()
                    .and_then(|id| Uuid::parse_str(id).ok()),
                wakes_pass,
            },
            Utc::now(),
        )
        .await;
        match scheduled {
            Ok(task) => {
                let mut out = json!({
                    "id": task.id,
                    "dueAt": task.due_at.to_rfc3339_opts(SecondsFormat::Millis, true),
                    "attempt": task.attempt,
                });
                if wakes_pass {
                    out["wakePass"] = true.into();
                }
                Ok(out)
            }
            Err(ScheduleError::Refused(error)) => Ok(json!({ "error": error })),
            Err(e) => Err(failed(e)),
        }
    }
    .boxed()
}

#[derive(Deserialize, JsonSchema)]
#[schemars(extend("properties" = {}, "additionalProperties" = false))]
struct NoInput {}

fn list(ctx: Ctx) -> Arc<dyn Tool> {
    typed_tool::<NoInput, _>(
        "list_scheduled_tasks",
        "List the tasks still waiting to run in this chat, soonest first.",
        move |_, _| {
            let ctx = ctx.clone();
            async move {
                let Some(session_id) = ctx.session() else {
                    return Ok(json!({ "scheduledTasks": [] }));
                };
                let db = ctx.state.db.pool().map_err(failed)?;
                let rows = list_pending_scheduled_tasks(db, session_id)
                    .await
                    .map_err(failed)?;
                let tasks: Vec<Value> = rows
                    .iter()
                    .map(|row| {
                        json!({
                            "id": row.id,
                            "title": row.title,
                            "prompt": row.prompt,
                            "dueAt": row.due_at.to_rfc3339_opts(SecondsFormat::Millis, true),
                            "attempt": row.attempt,
                        })
                    })
                    .collect();
                Ok(json!({ "scheduledTasks": tasks }))
            }
            .boxed()
        },
    )
}

#[derive(Deserialize, JsonSchema)]
struct CancelInput {
    #[schemars(with = "UuidString")]
    id: Uuid,
}

fn cancel(ctx: Ctx) -> Arc<dyn Tool> {
    typed_tool::<CancelInput, _>(
        "cancel_scheduled_task",
        "Cancel a pending scheduled task in this chat, for example when the user says to stop watching something or skip a check-in. Get the id from list_scheduled_tasks.",
        move |input, _| {
            let ctx = ctx.clone();
            async move {
                let Some(session_id) = ctx.session() else {
                    return Ok(json!({ "cancelled": false }));
                };
                let db = ctx.state.db.pool().map_err(failed)?;
                let cancelled = cancel_scheduled_task(db, session_id, input.id)
                    .await
                    .map_err(failed)?;
                Ok(json!({ "cancelled": cancelled }))
            }
            .boxed()
        },
    )
}
