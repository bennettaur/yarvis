//! A run's steps. A step is one agent session doing one job; requests, what a
//! run waits on the user for, are in `requests.rs`.
//!
//! Who moves each status:
//!
//! | What    | Change                       | Moved by                                            |
//! |---------|------------------------------|-----------------------------------------------------|
//! | run     | queued → building            | the engine's claim (`store::claim_next`)            |
//! | run     | building → pr_open           | the session reporting done, or the engine settling  |
//! |         |                              | a linked PR after an unreported turn                |
//! | run     | building → failed            | the session reporting failed; the engine (workspace |
//! |         |                              | error, archived, time limit); the user failing it   |
//! |         |                              | from an escalation                                  |
//! | run     | queued/building → cancelled  | the user's Cancel                                   |
//! | step    | → running                    | recording the workspace (`store::set_workspace`)    |
//! | step    | running → waiting            | the session reporting waiting_for_human or blocked, |
//! |         |                              | or a second turn end without a report               |
//! | step    | waiting → running            | the user's answer, or the session working again     |
//! | step    | running → done/failed        | the session's report, with the run                  |
//! | step    | live → done/failed/cancelled | the run ending (`store::end_building_run`)          |
//! | request | → open                       | factory_ask_human, a blocked report, an escalation  |
//! | request | open → answered              | the user                                            |
//! | request | open → cancelled             | the run ending                                      |
//!
//! A run never ends without its live step ending in the same transaction. A
//! step can move between running and waiting while its run stays building.
//! Every transaction that changes a run and its step locks the run row first
//! ([`lock_run`]), so two of them can't deadlock.

use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;
use yarvis_db::Timestamp;
use yarvis_llm::schema::InputValidator;

use crate::features::workspaces::poller::MAX_PR_NUMBER;

/// Longest summary a session may report. It shows on the run's row.
pub const MAX_SUMMARY_CHARS: usize = 2000;

/// What a step does. Each kind has its own schema for the `data` a session
/// reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepKind {
    Build,
}

impl StepKind {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "build" => Some(Self::Build),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Build => "build",
        }
    }

    /// Checks the `data` a session reported for a step of this kind.
    pub fn check_data(self, data: &Value) -> Result<(), String> {
        let validator = match self {
            Self::Build => &*BUILD_DATA,
        };
        validator.validate(data)
    }
}

static BUILD_DATA: LazyLock<InputValidator> = LazyLock::new(|| {
    InputValidator::new(&json!({
        "type": "object",
        "properties": {
            "prNumber": { "type": "integer", "minimum": 1, "maximum": MAX_PR_NUMBER },
        },
        // The validator only strips unknown keys under `additionalProperties:
        // false`, so unknown keys are refused by name.
        "propertyNames": { "enum": ["prNumber"] },
    }))
    .expect("the build data schema compiles")
});

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "factory_step_status", rename_all = "snake_case")]
pub enum StepStatus {
    Running,
    /// Held for the user. Still bound to its terminal, but the factory tools
    /// refuse calls until it runs again.
    Waiting,
    Done,
    Failed,
    Cancelled,
}

/// What a session reports with `factory_complete_step`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StepOutcome {
    Done,
    WaitingForHuman,
    Blocked,
    Failed,
}

impl StepOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::WaitingForHuman => "waiting_for_human",
            Self::Blocked => "blocked",
            Self::Failed => "failed",
        }
    }
}

/// The status a report moves a running step to.
pub fn step_status_after(outcome: StepOutcome) -> StepStatus {
    match outcome {
        StepOutcome::Done => StepStatus::Done,
        StepOutcome::Failed => StepStatus::Failed,
        StepOutcome::WaitingForHuman | StepOutcome::Blocked => StepStatus::Waiting,
    }
}

#[derive(Debug, Clone, PartialEq, sqlx::FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FactoryStep {
    pub id: Uuid,
    pub run_id: Uuid,
    pub kind: String,
    pub status: StepStatus,
    /// What the session reported. Null until it reports, and on a step the
    /// app settled.
    pub outcome: Option<String>,
    /// The session's own words when `outcome` is set; otherwise the app's.
    pub summary: Option<String>,
    pub data: Option<Value>,
    pub workspace_id: Option<Uuid>,
    #[serde(skip)]
    pub session_key: Option<String>,
    #[serde(skip)]
    pub unreported_turns: i32,
    #[serde(skip)]
    pub held_turn_ended: bool,
    pub created_at: Timestamp,
    #[serde(skip)]
    pub running_since: Timestamp,
    pub finished_at: Option<Timestamp>,
    pub updated_at: Timestamp,
}

/// The live step a terminal is bound to, as the MCP endpoint reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoundStep {
    pub id: Uuid,
    pub run_id: Uuid,
    pub kind: StepKind,
    pub status: StepStatus,
    /// The run's repo was private when queued. Unknown counts as public.
    pub private_repo: bool,
}

/// The session key a build step's workspace agent runs under.
pub fn agent_session_key(workspace_id: Uuid) -> String {
    format!("ws-claude:{workspace_id}")
}

/// Locks a run's row for the rest of the transaction and returns its status.
/// Taken first by every transaction that changes a run and its step.
pub async fn lock_run(conn: &mut PgConnection, run_id: Uuid) -> sqlx::Result<Option<String>> {
    sqlx::query_scalar("SELECT status FROM factory_runs WHERE id = $1 FOR UPDATE")
        .bind(run_id)
        .fetch_optional(conn)
        .await
}

/// Locks a step's row, after its run's, and returns its status.
pub async fn lock_step(conn: &mut PgConnection, step_id: Uuid) -> sqlx::Result<Option<StepStatus>> {
    sqlx::query_scalar("SELECT status FROM factory_steps WHERE id = $1 FOR UPDATE")
        .bind(step_id)
        .fetch_optional(conn)
        .await
}

/// Starts a run's build step, bound to its workspace's agent terminal.
pub async fn start_build_step(
    conn: &mut PgConnection,
    run_id: Uuid,
    workspace_id: Uuid,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO factory_steps (run_id, kind, workspace_id, session_key)
         VALUES ($1, 'build', $2, $3)",
    )
    .bind(run_id)
    .bind(workspace_id)
    .bind(agent_session_key(workspace_id))
    .execute(conn)
    .await?;
    Ok(())
}

/// The live step `session_key` is bound to.
pub async fn bound_step(db: &PgPool, session_key: &str) -> sqlx::Result<Option<BoundStep>> {
    let row: Option<(Uuid, Uuid, String, StepStatus, Option<bool>)> = sqlx::query_as(
        "SELECT s.id, s.run_id, s.kind, s.status, f.repo_private
         FROM factory_steps s JOIN factory_runs f ON f.id = s.run_id
         WHERE s.session_key = $1 AND s.status IN ('running', 'waiting')",
    )
    .bind(session_key)
    .fetch_optional(db)
    .await?;
    Ok(row.and_then(|(id, run_id, kind, status, private)| {
        StepKind::parse(&kind).map(|kind| BoundStep {
            id,
            run_id,
            kind,
            status,
            private_repo: private == Some(true),
        })
    }))
}

/// The live step `session_key` is bound to, as a full row.
pub async fn live_step_for_session(
    db: &PgPool,
    session_key: &str,
) -> sqlx::Result<Option<FactoryStep>> {
    sqlx::query_as(
        "SELECT * FROM factory_steps
         WHERE session_key = $1 AND status IN ('running', 'waiting')",
    )
    .bind(session_key)
    .fetch_optional(db)
    .await
}

pub async fn get_step(db: &PgPool, id: Uuid) -> sqlx::Result<Option<FactoryStep>> {
    sqlx::query_as("SELECT * FROM factory_steps WHERE id = $1")
        .bind(id)
        .fetch_optional(db)
        .await
}

/// The steps of each run, oldest first.
pub async fn steps_for_runs(db: &PgPool, run_ids: &[Uuid]) -> sqlx::Result<Vec<FactoryStep>> {
    sqlx::query_as("SELECT * FROM factory_steps WHERE run_id = ANY($1) ORDER BY created_at, id")
        .bind(run_ids)
        .fetch_all(db)
        .await
}

/// Ends a run's live step with `status`. Code settling a step leaves
/// `outcome` alone and adds `summary` only when the session wrote none.
pub async fn end_live_step(
    conn: &mut PgConnection,
    run_id: Uuid,
    status: StepStatus,
    summary: Option<&str>,
) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE factory_steps
         SET status = $2, summary = COALESCE(summary, $3),
             finished_at = now(), updated_at = now()
         WHERE run_id = $1 AND status IN ('running', 'waiting')",
    )
    .bind(run_id)
    .bind(status)
    .bind(summary)
    .execute(conn)
    .await?;
    Ok(())
}

/// What a running step's session reported.
pub struct Report<'a> {
    pub step_id: Uuid,
    pub session_key: &'a str,
    pub outcome: StepOutcome,
    pub summary: &'a str,
    pub data: &'a Value,
}

/// Records a report on a step still running for that terminal. False when the
/// step has moved on. A waiting_for_human report also needs the step's open
/// question, checked in the same statement, so an answer that lands first
/// makes the report fail rather than leave the step waiting on nothing.
pub async fn record_report(conn: &mut PgConnection, report: &Report<'_>) -> sqlx::Result<bool> {
    let status = step_status_after(report.outcome);
    let finished = matches!(status, StepStatus::Done | StepStatus::Failed);
    let rows = sqlx::query(
        "UPDATE factory_steps
         SET status = $3, outcome = $4, summary = $5, data = $6, unreported_turns = 0,
             held_turn_ended = false,
             finished_at = CASE WHEN $7 THEN now() END,
             updated_at = now()
         WHERE id = $1 AND session_key = $2 AND status = 'running'
           AND ($4 <> 'waiting_for_human' OR EXISTS (
                SELECT 1 FROM factory_requests
                WHERE step_id = $1 AND status = 'open' AND kind = 'question'))",
    )
    .bind(report.step_id)
    .bind(report.session_key)
    .bind(status)
    .bind(report.outcome.as_str())
    .bind(report.summary)
    .bind(report.data)
    .bind(finished)
    .execute(conn)
    .await?
    .rows_affected();
    Ok(rows == 1)
}

/// Counts a turn the session ended without reporting, on a running step.
/// Returns the step with its new count.
pub async fn count_unreported_turn(
    db: &PgPool,
    step_id: Uuid,
) -> sqlx::Result<Option<FactoryStep>> {
    sqlx::query_as(
        "UPDATE factory_steps
         SET unreported_turns = unreported_turns + 1, updated_at = now()
         WHERE id = $1 AND status = 'running'
         RETURNING *",
    )
    .bind(step_id)
    .fetch_optional(db)
    .await
}

/// Records that the turn in which a step went waiting has ended. False when
/// it was already recorded or the step isn't waiting.
pub async fn close_held_turn(db: &PgPool, step_id: Uuid) -> sqlx::Result<bool> {
    let rows = sqlx::query(
        "UPDATE factory_steps SET held_turn_ended = true, updated_at = now()
         WHERE id = $1 AND status = 'waiting' AND NOT held_turn_ended",
    )
    .bind(step_id)
    .execute(db)
    .await?
    .rows_affected();
    Ok(rows == 1)
}

/// Holds a running step for the user after its turn ended. False when it had
/// moved on.
pub async fn hold_step(conn: &mut PgConnection, step_id: Uuid) -> sqlx::Result<bool> {
    let rows = sqlx::query(
        "UPDATE factory_steps
         SET status = 'waiting', held_turn_ended = true, updated_at = now()
         WHERE id = $1 AND status = 'running'",
    )
    .bind(step_id)
    .execute(conn)
    .await?
    .rows_affected();
    Ok(rows == 1)
}

/// Puts a waiting step back to running with a fresh time limit and turn
/// count. False when it wasn't waiting.
pub async fn resume_step(conn: &mut PgConnection, step_id: Uuid) -> sqlx::Result<bool> {
    let rows = sqlx::query(
        "UPDATE factory_steps
         SET status = 'running', running_since = now(), unreported_turns = 0,
             held_turn_ended = false, updated_at = now()
         WHERE id = $1 AND status = 'waiting'",
    )
    .bind(step_id)
    .execute(conn)
    .await?
    .rows_affected();
    Ok(rows == 1)
}

/// Starts a running step's unreported-turn count again, for an answer that
/// reaches a session still at work.
pub async fn reset_unreported_turns(conn: &mut PgConnection, step_id: Uuid) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE factory_steps SET unreported_turns = 0, updated_at = now()
         WHERE id = $1 AND status = 'running'",
    )
    .bind(step_id)
    .execute(conn)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_data_takes_a_pr_number_and_nothing_else() {
        assert!(StepKind::Build.check_data(&json!({})).is_ok());
        assert!(
            StepKind::Build
                .check_data(&json!({ "prNumber": 12 }))
                .is_ok()
        );
        assert!(
            StepKind::Build
                .check_data(&json!({ "prNumber": 0 }))
                .is_err()
        );
        assert!(
            StepKind::Build
                .check_data(&json!({ "prNumber": "12" }))
                .is_err()
        );
        assert!(StepKind::Build.check_data(&json!({ "other": 1 })).is_err());
        assert!(StepKind::Build.check_data(&json!([1])).is_err());
    }

    #[test]
    fn a_report_moves_the_step_to_the_matching_status() {
        assert_eq!(step_status_after(StepOutcome::Done), StepStatus::Done);
        assert_eq!(step_status_after(StepOutcome::Failed), StepStatus::Failed);
        assert_eq!(step_status_after(StepOutcome::Blocked), StepStatus::Waiting);
        assert_eq!(
            step_status_after(StepOutcome::WaitingForHuman),
            StepStatus::Waiting
        );
    }
}
