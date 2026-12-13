//! A run's steps and requests. A step is one agent session doing one job; a
//! request is anything waiting on the user. A run's own status changes only
//! together with its live step's, in the functions here and in `store.rs`.

use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::types::Json;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;
use yarvis_db::Timestamp;
use yarvis_llm::schema::InputValidator;

use crate::features::workspaces::poller::MAX_PR_NUMBER;

/// Longest summary a session may report. It shows on the run's row.
pub const MAX_SUMMARY_CHARS: usize = 2000;
/// Longest question or escalation body a session may write.
pub const MAX_REQUEST_BODY_CHARS: usize = 4000;
/// Longest label on a request's option button.
pub const MAX_OPTION_CHARS: usize = 80;
pub const MAX_OPTIONS: usize = 3;
/// Longest answer the user may send back.
pub const MAX_ANSWER_CHARS: usize = 4000;

/// What a step does. Each kind has its own schema for the `data` a session
/// reports, and its own tools.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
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

/// What a session reports with `factory_complete_step`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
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

#[derive(Debug, Clone, PartialEq, sqlx::FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FactoryStep {
    pub id: Uuid,
    pub run_id: Uuid,
    pub kind: String,
    /// `running`, `waiting`, `done`, `failed` or `cancelled`.
    pub status: String,
    pub outcome: Option<String>,
    /// The session's own words, or the app's when code settled the step.
    pub summary: Option<String>,
    pub data: Option<Value>,
    pub workspace_id: Option<Uuid>,
    #[serde(skip)]
    pub session_key: Option<String>,
    #[serde(skip)]
    pub unreported_turns: i32,
    pub created_at: Timestamp,
    pub started_at: Timestamp,
    #[serde(skip)]
    pub running_since: Timestamp,
    pub finished_at: Option<Timestamp>,
    pub updated_at: Timestamp,
}

/// The step a terminal is bound to, as the MCP endpoint reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoundStep {
    pub id: Uuid,
    pub run_id: Uuid,
    pub kind: StepKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RequestKind {
    Question,
    Escalation,
}

impl RequestKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Question => "question",
            Self::Escalation => "escalation",
        }
    }
}

/// One of a request's answer buttons.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestOption {
    pub label: String,
    #[serde(default)]
    pub recommended: bool,
}

#[derive(Debug, Clone, PartialEq, sqlx::FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FactoryRequest {
    pub id: Uuid,
    pub run_id: Uuid,
    pub step_id: Option<Uuid>,
    pub kind: String,
    /// `open`, `answered` or `cancelled`.
    pub status: String,
    /// Written by the app.
    pub title: String,
    /// Written by the session, for a question; by the app, for an escalation.
    pub body: Option<String>,
    pub options: Json<Vec<RequestOption>>,
    pub answer: Option<String>,
    pub choice: Option<String>,
    pub answered_by: Option<String>,
    pub answered_via: Option<String>,
    pub created_at: Timestamp,
    pub answered_at: Option<Timestamp>,
    /// The run's repo and ticket, for display.
    pub repo_owner: String,
    pub repo_name: String,
    pub source_number: i32,
    pub source_title: String,
}

macro_rules! select_request {
    ($rest:literal) => {
        concat!(
            "SELECT q.*, r.owner AS repo_owner, r.repo AS repo_name,
                    f.source_number, f.source_title
             FROM factory_requests q
             JOIN factory_runs f ON f.id = q.run_id
             JOIN repos r ON r.id = f.repo_id ",
            $rest
        )
    };
}

/// The dedupe key of a request's bell item.
pub fn request_dedupe_key(id: Uuid) -> String {
    format!("factory-request:{id}")
}

/// The session key a build step's workspace agent runs under.
pub fn agent_session_key(workspace_id: Uuid) -> String {
    format!("ws-claude:{workspace_id}")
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

/// The running step `session_key` is bound to.
pub async fn bound_step(db: &PgPool, session_key: &str) -> sqlx::Result<Option<BoundStep>> {
    let row: Option<(Uuid, Uuid, String)> = sqlx::query_as(
        "SELECT id, run_id, kind FROM factory_steps
         WHERE session_key = $1 AND status = 'running'",
    )
    .bind(session_key)
    .fetch_optional(db)
    .await?;
    Ok(row.and_then(|(id, run_id, kind)| {
        StepKind::parse(&kind).map(|kind| BoundStep { id, run_id, kind })
    }))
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

pub async fn get_request(db: &PgPool, id: Uuid) -> sqlx::Result<Option<FactoryRequest>> {
    sqlx::query_as(select_request!("WHERE q.id = $1"))
        .bind(id)
        .fetch_optional(db)
        .await
}

/// Open requests, oldest first, which is the order to answer them in.
pub async fn open_requests(db: &PgPool) -> sqlx::Result<Vec<FactoryRequest>> {
    sqlx::query_as(select_request!(
        "WHERE q.status = 'open' ORDER BY q.created_at, q.id"
    ))
    .fetch_all(db)
    .await
}

/// The open request holding up a step, if any.
pub async fn open_request_for_step(
    db: &PgPool,
    step_id: Uuid,
) -> sqlx::Result<Option<FactoryRequest>> {
    sqlx::query_as(select_request!(
        "WHERE q.step_id = $1 AND q.status = 'open'"
    ))
    .bind(step_id)
    .fetch_optional(db)
    .await
}

pub struct NewRequest<'a> {
    pub run_id: Uuid,
    pub step_id: Uuid,
    pub kind: RequestKind,
    pub title: &'a str,
    pub body: Option<&'a str>,
    pub options: &'a [RequestOption],
}

/// Files a request against a step that is still live. `None` when the step
/// has moved on or already has an open request.
pub async fn insert_request(
    conn: &mut PgConnection,
    input: &NewRequest<'_>,
) -> sqlx::Result<Option<Uuid>> {
    sqlx::query_scalar(
        "INSERT INTO factory_requests (run_id, step_id, kind, title, body, options)
         SELECT $1, $2, $3, $4, $5, $6
         WHERE EXISTS (SELECT 1 FROM factory_steps
                       WHERE id = $2 AND status IN ('running', 'waiting'))
         ON CONFLICT (step_id) WHERE status = 'open' DO NOTHING
         RETURNING id",
    )
    .bind(input.run_id)
    .bind(input.step_id)
    .bind(input.kind.as_str())
    .bind(input.title)
    .bind(input.body)
    .bind(Json(input.options))
    .fetch_optional(conn)
    .await
}

/// Cancels a run's open requests, returning their ids so the caller can clear
/// their bell items once the transaction commits.
pub async fn cancel_open_requests(
    conn: &mut PgConnection,
    run_id: Uuid,
) -> sqlx::Result<Vec<Uuid>> {
    sqlx::query_scalar(
        "UPDATE factory_requests SET status = 'cancelled'
         WHERE run_id = $1 AND status = 'open' RETURNING id",
    )
    .bind(run_id)
    .fetch_all(conn)
    .await
}

/// Ends a run's live step with `status`. Code settling a step leaves
/// `outcome` alone and adds `summary` only when the session wrote none.
pub async fn end_live_step(
    conn: &mut PgConnection,
    run_id: Uuid,
    status: &str,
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
    pub status: &'a str,
    pub outcome: StepOutcome,
    pub summary: &'a str,
    pub data: Option<&'a Value>,
}

/// Records a report on a step still running for that terminal. False when the
/// step has moved on, which also means another report got there first.
pub async fn record_report(conn: &mut PgConnection, report: &Report<'_>) -> sqlx::Result<bool> {
    let finished = matches!(report.status, "done" | "failed");
    let rows = sqlx::query(
        "UPDATE factory_steps
         SET status = $3, outcome = $4, summary = $5, data = $6, unreported_turns = 0,
             finished_at = CASE WHEN $7 THEN now() END, updated_at = now()
         WHERE id = $1 AND session_key = $2 AND status = 'running'",
    )
    .bind(report.step_id)
    .bind(report.session_key)
    .bind(report.status)
    .bind(report.outcome.as_str())
    .bind(report.summary)
    .bind(report.data)
    .bind(finished)
    .execute(conn)
    .await?
    .rows_affected();
    Ok(rows == 1)
}

/// Counts a turn the session ended without reporting. Returns the step and
/// the new count, or `None` when no step is running for that terminal.
pub async fn count_unreported_turn(
    db: &PgPool,
    session_key: &str,
) -> sqlx::Result<Option<(FactoryStep, i32)>> {
    let step: Option<FactoryStep> = sqlx::query_as(
        "UPDATE factory_steps
         SET unreported_turns = unreported_turns + 1, updated_at = now()
         WHERE session_key = $1 AND status = 'running'
         RETURNING *",
    )
    .bind(session_key)
    .fetch_optional(db)
    .await?;
    Ok(step.map(|s| {
        let turns = s.unreported_turns;
        (s, turns)
    }))
}

/// Holds a running step for the user. False when it had moved on.
pub async fn hold_step(conn: &mut PgConnection, step_id: Uuid) -> sqlx::Result<bool> {
    let rows = sqlx::query(
        "UPDATE factory_steps SET status = 'waiting', updated_at = now()
         WHERE id = $1 AND status = 'running'",
    )
    .bind(step_id)
    .execute(conn)
    .await?
    .rows_affected();
    Ok(rows == 1)
}

/// Puts a waiting step back to running, bound to its terminal again, with a
/// fresh time limit. False when it had moved on.
pub async fn resume_step(conn: &mut PgConnection, step_id: Uuid) -> sqlx::Result<bool> {
    let rows = sqlx::query(
        "UPDATE factory_steps
         SET status = 'running', running_since = now(), unreported_turns = 0,
             updated_at = now()
         WHERE id = $1 AND status = 'waiting'",
    )
    .bind(step_id)
    .execute(conn)
    .await?
    .rows_affected();
    Ok(rows == 1)
}

/// Records the user's answer on an open request. False when it was already
/// answered or cancelled.
pub async fn record_answer(
    conn: &mut PgConnection,
    id: Uuid,
    answer: Option<&str>,
    choice: Option<&str>,
) -> sqlx::Result<bool> {
    let rows = sqlx::query(
        "UPDATE factory_requests
         SET status = 'answered', answer = $2, choice = $3,
             answered_by = 'user', answered_via = 'factory-page', answered_at = now()
         WHERE id = $1 AND status = 'open'",
    )
    .bind(id)
    .bind(answer)
    .bind(choice)
    .execute(conn)
    .await?
    .rows_affected();
    Ok(rows == 1)
}

/// Cuts `text` to `max` characters, marking the cut.
pub fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut cut: String = text.chars().take(max.saturating_sub(1)).collect();
    cut.push('…');
    cut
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
    fn truncate_marks_a_cut_and_leaves_short_text_alone() {
        assert_eq!(truncate("short", 10), "short");
        assert_eq!(truncate("abcdef", 4), "abc…");
    }
}
