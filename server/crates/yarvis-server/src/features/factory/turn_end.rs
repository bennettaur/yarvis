//! What the factory does with a step's session hooks: a turn that ends
//! without a report, and a session that gets back to work while its step
//! waits on the user. Both arrive through the attention ingest's settled
//! route, which has verified the session key.
//!
//! A waiting step has no time limit, since the user is the one being waited
//! on. A builder that asks and keeps working is a different case: any tool
//! call, or a turn end after the one in which it went waiting, puts the step
//! back to running, with a fresh clock and turn count. Its question stays
//! open.

use sqlx::PgPool;

use super::protocol::{
    REMINDER, TURNS_BEFORE_ESCALATING, send_to_session, unreported_escalation_body,
};
use super::report::ReportError;
use super::requests::{
    BodySource, NewRequest, RequestKind, RequestPurpose, escalation_options, insert_request,
    ring_for,
};
use super::steps::{
    FactoryStep, StepStatus, close_held_turn, count_unreported_turn, hold_step,
    live_step_for_session, lock_run, resume_step,
};
use super::store::{get_run_for, insert_event};
use crate::AppState;

/// The factory's own tools. Calling them is reporting, not working, so it
/// never puts a waiting step back to running.
const FACTORY_TOOLS: &[&str] = &[
    "factory_get_context",
    "factory_complete_step",
    "factory_ask_human",
];

/// What [`on_turn_end`] did.
#[derive(Debug, PartialEq, Eq)]
pub enum TurnEnd {
    /// No live step for that terminal.
    NotBound,
    /// The turn in which the step went waiting ended, as expected.
    HeldTurnClosed,
    Reminded {
        delivered: bool,
    },
    Escalated,
    /// The run is paused: no reminder and no escalation. Resuming it tells
    /// a builder whose publish was refused to report again.
    Paused,
}

/// A session's turn ended (its Stop hook fired). A running step whose session
/// didn't report gets one reminder; the next time, the step is held and the
/// user asked. The engine decides this rather than a model, because the
/// session that didn't report is the only model in the run.
pub async fn on_turn_end(state: &AppState, session_key: &str) -> Result<TurnEnd, ReportError> {
    let db = state
        .db
        .pool()
        .map_err(|e| ReportError::Caller(e.to_string()))?;
    let Some(step) = live_step_for_session(db, session_key).await? else {
        return Ok(TurnEnd::NotBound);
    };
    if step.status == StepStatus::Waiting {
        if close_held_turn(db, step.id).await? {
            return Ok(TurnEnd::HeldTurnClosed);
        }
        // A turn ended after the one that went waiting: the session worked.
        resume_for_activity(db, &step).await?;
    }
    if get_run_for(db, step.run_id, step.ticket_id)
        .await?
        .is_some_and(|run| run.paused_at.is_some())
    {
        return Ok(TurnEnd::Paused);
    }
    let Some(step) = count_unreported_turn(db, step.id).await? else {
        return Ok(TurnEnd::NotBound);
    };
    if step.unreported_turns < TURNS_BEFORE_ESCALATING {
        let delivered = match step.workspace_id {
            Some(workspace_id) => send_to_session(state, workspace_id, REMINDER).await,
            None => false,
        };
        let detail = if delivered {
            "delivered"
        } else {
            "not delivered"
        };
        insert_event(db, step.run_id, step.ticket_id, "reminded", Some(detail)).await?;
        return Ok(TurnEnd::Reminded { delivered });
    }
    escalate(db, &step).await
}

/// Holds the step and asks the user. App text only.
async fn escalate(db: &PgPool, step: &FactoryStep) -> Result<TurnEnd, ReportError> {
    let Some(run) = get_run_for(db, step.run_id, step.ticket_id).await? else {
        return Ok(TurnEnd::NotBound);
    };
    let mut tx = db.begin().await?;
    if lock_run(&mut tx, run.id).await?.as_deref() != Some("building")
        || !hold_step(&mut tx, step.id).await?
    {
        return Ok(TurnEnd::NotBound);
    }
    let label = if step.ticket_id.is_some() {
        run.ticket_label()
    } else {
        run.plan_label()
    };
    let title = format!("Factory {} needs you: {label}", step.kind);
    let body = unreported_escalation_body();
    let request = insert_request(
        &mut tx,
        &NewRequest {
            run_id: run.id,
            step_id: step.id,
            kind: RequestKind::Escalation,
            title: &title,
            body: &body,
            body_source: BodySource::App,
            purpose: RequestPurpose::Unreported,
            options: &escalation_options(),
        },
    )
    .await?;
    tx.commit().await?;
    insert_event(
        db,
        run.id,
        step.ticket_id,
        "escalated",
        Some("unreported turns"),
    )
    .await?;
    if let Some(id) = request {
        ring_for(db, id).await;
    }
    Ok(TurnEnd::Escalated)
}

/// A session used a tool (its PostToolUse hook fired). True when that put
/// its waiting step back to running.
pub async fn on_tool_use(
    state: &AppState,
    session_key: &str,
    tool_name: &str,
) -> Result<bool, ReportError> {
    if is_factory_tool(tool_name) {
        return Ok(false);
    }
    let db = state
        .db
        .pool()
        .map_err(|e| ReportError::Caller(e.to_string()))?;
    match live_step_for_session(db, session_key).await? {
        Some(step) if step.status == StepStatus::Waiting => resume_for_activity(db, &step).await,
        _ => Ok(false),
    }
}

/// An MCP tool reaches the hook as `mcp__<server>__<tool>`.
fn is_factory_tool(tool_name: &str) -> bool {
    let bare = tool_name.rsplit("__").next().unwrap_or(tool_name);
    FACTORY_TOOLS.contains(&bare)
}

async fn resume_for_activity(db: &PgPool, step: &FactoryStep) -> Result<bool, ReportError> {
    let mut tx = db.begin().await?;
    if lock_run(&mut tx, step.run_id).await?.as_deref() != Some("building") {
        return Ok(false);
    }
    let resumed = resume_step(&mut tx, step.id, false).await?;
    tx.commit().await?;
    if resumed {
        insert_event(
            db,
            step.run_id,
            step.ticket_id,
            "resumed",
            Some("the builder is working again"),
        )
        .await?;
    }
    Ok(resumed)
}

/// Runs [`on_turn_end`] in the background, for the hook route, which answers
/// the hook straight away.
pub fn turn_ended(state: &AppState, session_key: &str) {
    if state.db.pool().is_err() {
        return;
    }
    let state = state.clone();
    let session_key = session_key.to_string();
    tokio::spawn(async move {
        if let Err(e) = on_turn_end(&state, &session_key).await {
            tracing::warn!("[factory] couldn't handle a turn's end: {e:?}");
        }
    });
}

/// Runs [`on_tool_use`] in the background, for the hook route.
pub fn tool_used(state: &AppState, session_key: &str, tool_name: &str) {
    if state.db.pool().is_err() {
        return;
    }
    let state = state.clone();
    let session_key = session_key.to_string();
    let tool_name = tool_name.to_string();
    tokio::spawn(async move {
        if let Err(e) = on_tool_use(&state, &session_key, &tool_name).await {
            tracing::warn!("[factory] couldn't handle a tool call: {e:?}");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_factorys_own_tools_are_not_work() {
        assert!(is_factory_tool("mcp__yarvis__factory_complete_step"));
        assert!(is_factory_tool("factory_ask_human"));
        assert!(!is_factory_tool("Bash"));
        assert!(!is_factory_tool("mcp__yarvis__link_pull_request"));
    }
}
