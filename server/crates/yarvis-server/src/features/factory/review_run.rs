//! What the criteria checker (`criteria_review/`) and the PR reviewer
//! (`pr_review/`) share: the read-only tool policy, how an attempt's agent
//! run is found to have ended (including what a server that died left
//! behind), and the bookkeeping of attempts and review steps. Each keeps its
//! own prompt, launch and settling.

use serde_json::Value;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;
use yarvis_db::Timestamp;

use super::steps::{StepKind, StepStatus};
use super::store::FactoryRun;
use crate::AppState;

/// A review reads; it never writes, runs commands, delegates or reaches the
/// network.
pub const ALLOWED_TOOLS: [&str; 3] = ["Read", "Grep", "Glob"];
pub const DISALLOWED_TOOLS: [&str; 8] = [
    "Bash",
    "Write",
    "Edit",
    "NotebookEdit",
    "WebFetch",
    "WebSearch",
    "Task",
    "Agent",
];
/// Attempts a round gets before the user is asked: the first and one retry.
pub const ATTEMPTS_PER_ROUND: i64 = 2;
/// An attempt whose agent run never got registered (the server died in
/// between) counts as failed after this long.
const START_GRACE: chrono::Duration = chrono::Duration::minutes(2);
/// The PR review fetches (up to 8 minutes), exports (up to 4) and copies the
/// export for its blind readers before its run registers.
const PR_START_GRACE: chrono::Duration = chrono::Duration::minutes(15);
/// The final check fetches (up to 8 minutes) and exports (up to 4) before its
/// run registers.
const INTEGRATION_START_GRACE: chrono::Duration = chrono::Duration::minutes(15);
/// An attempt still running this long past its timeout lost its process (a
/// server that died, or one on another instance that never settled it), so
/// it counts as failed.
pub const STALE_GRACE: chrono::Duration = chrono::Duration::minutes(5);

/// Which review's attempts a call is about. All but the PR review share a
/// table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Review {
    Criteria,
    /// The criteria checker's review of the breakdown.
    Breakdown,
    Pr,
    /// The final check of the merged code (`integration.rs`).
    Integration,
}

impl Review {
    /// A fixed table name, never caller text: the only thing spliced into
    /// SQL with `AssertSqlSafe` here.
    fn table(self) -> &'static str {
        match self {
            Self::Criteria | Self::Breakdown | Self::Integration => "factory_criteria_reviews",
            Self::Pr => "factory_pr_reviews",
        }
    }

    pub fn step_kind(self) -> StepKind {
        match self {
            Self::Criteria => StepKind::CriteriaReview,
            Self::Breakdown => StepKind::BreakdownReview,
            Self::Pr => StepKind::PrReview,
            Self::Integration => StepKind::Integration,
        }
    }

    /// The ticket a review step of this kind belongs to, on a run read for it.
    fn ticket_of(self, run: &FactoryRun) -> Option<Uuid> {
        match self {
            Self::Criteria | Self::Breakdown | Self::Integration => None,
            Self::Pr => Some(run.ticket.id),
        }
    }

    /// How long an attempt may go without its agent run registering before
    /// it counts as never started.
    pub fn start_grace(self) -> chrono::Duration {
        match self {
            Self::Criteria | Self::Breakdown => START_GRACE,
            Self::Pr => PR_START_GRACE,
            Self::Integration => INTEGRATION_START_GRACE,
        }
    }
}

pub fn pool(state: &AppState) -> sqlx::Result<&PgPool> {
    state
        .db
        .pool()
        .map_err(|e| sqlx::Error::Protocol(e.to_string()))
}

/// The latest attempt of a review step, as far as settling needs it.
#[derive(sqlx::FromRow)]
pub struct Attempt {
    pub id: Uuid,
    pub round: i32,
    pub agent_run_id: Option<Uuid>,
    pub verdict: Option<String>,
    pub error: Option<String>,
    pub created_at: Timestamp,
}

pub async fn latest_attempt(
    conn: &mut PgConnection,
    review: Review,
    step_id: Uuid,
) -> sqlx::Result<Option<Attempt>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT id, round, agent_run_id, verdict, error, created_at
         FROM {} WHERE step_id = $1
         ORDER BY created_at DESC, id DESC LIMIT 1",
        review.table()
    )))
    .bind(step_id)
    .fetch_optional(conn)
    .await
}

/// How an attempt's agent run ended.
#[derive(sqlx::FromRow)]
pub struct EndedRun {
    pub status: String,
    pub result: Option<Value>,
    pub error: Option<String>,
}

impl EndedRun {
    fn failed(error: &str) -> Self {
        Self {
            status: "failed".into(),
            result: None,
            error: Some(error.into()),
        }
    }

    /// The run's structured answer, or why there is none.
    pub fn answer(self) -> Result<Value, String> {
        (self.status == "succeeded")
            .then_some(self.result)
            .flatten()
            .ok_or_else(|| {
                self.error
                    .unwrap_or_else(|| format!("the run {}", self.status))
            })
    }
}

/// How an attempt in flight ended, or `None` while it still runs. An attempt
/// whose run never registered, or that outlived `timeout`, counts as failed;
/// a process of the latter still running here is stopped.
pub async fn ended_run(
    state: &AppState,
    conn: &mut PgConnection,
    review: Review,
    attempt: &Attempt,
    timeout: std::time::Duration,
) -> sqlx::Result<Option<EndedRun>> {
    let age = chrono::Utc::now() - attempt.created_at.0;
    // The attempt is made before its run starts, and the run's limit counts from there.
    let stale = review.start_grace()
        + chrono::Duration::from_std(timeout).unwrap_or_default()
        + STALE_GRACE;
    let Some(agent_run) = attempt.agent_run_id else {
        let never_started = age > review.start_grace();
        return Ok(never_started.then(|| EndedRun::failed("the run never started")));
    };
    let ended: Option<EndedRun> = sqlx::query_as(
        "SELECT status, result, error FROM agent_runs WHERE id = $1 AND status <> 'running'",
    )
    .bind(agent_run)
    .fetch_optional(conn)
    .await?;
    Ok(match ended {
        Some(ended) => Some(ended),
        None if age > stale => {
            state.agent_runs.registry.cancel(&agent_run.to_string());
            Some(EndedRun::failed(
                "timed out: the run outlived its time limit",
            ))
        }
        None => None,
    })
}

/// The review step of `review`'s kind that is live for a run: its one plan
/// review, or the PR review of the ticket the run was read for.
pub async fn live_review_step(
    conn: &mut PgConnection,
    review: Review,
    run: &FactoryRun,
) -> sqlx::Result<Option<Uuid>> {
    sqlx::query_scalar(
        "SELECT id FROM factory_steps
         WHERE run_id = $1 AND kind = $2 AND ticket_id IS NOT DISTINCT FROM $3
           AND status IN ('running', 'waiting')",
    )
    .bind(run.id)
    .bind(review.step_kind().as_str())
    .bind(review.ticket_of(run))
    .fetch_optional(conn)
    .await
}

/// Whether the step has an attempt that hasn't ended.
pub async fn attempt_in_flight(
    conn: &mut PgConnection,
    review: Review,
    step_id: Uuid,
) -> sqlx::Result<bool> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT EXISTS (SELECT 1 FROM {} WHERE step_id = $1 AND verdict IS NULL AND error IS NULL)",
        review.table()
    )))
    .bind(step_id)
    .fetch_one(conn)
    .await
}

pub async fn mark_failed(
    conn: &mut PgConnection,
    review: Review,
    attempt_id: Uuid,
    error: &str,
) -> sqlx::Result<()> {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE {} SET error = $2, finished_at = now()
         WHERE id = $1 AND verdict IS NULL AND error IS NULL",
        review.table()
    )))
    .bind(attempt_id)
    .bind(error)
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn fail_attempt_row(
    state: &AppState,
    review: Review,
    attempt_id: Uuid,
    error: &str,
) -> Result<(), String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let mut conn = db.acquire().await.map_err(|e| e.to_string())?;
    mark_failed(&mut conn, review, attempt_id, error)
        .await
        .map_err(|e| e.to_string())
}

/// Records the agent run on an attempt still in flight. False when the
/// attempt was closed meanwhile (the run ended); the caller stops the run.
pub async fn record_agent_run(
    db: &PgPool,
    review: Review,
    attempt_id: Uuid,
    agent_run: Uuid,
) -> sqlx::Result<bool> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE {} SET agent_run_id = $2 WHERE id = $1 AND verdict IS NULL AND error IS NULL",
        review.table()
    )))
    .bind(attempt_id)
    .bind(agent_run)
    .execute(db)
    .await?
    .rows_affected();
    Ok(rows == 1)
}

/// How many of the step's attempts failed, and the latest one's error.
pub async fn failures(
    conn: &mut PgConnection,
    review: Review,
    step_id: Uuid,
) -> sqlx::Result<(i64, Option<String>)> {
    let failed: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM {} WHERE step_id = $1 AND error IS NOT NULL",
        review.table()
    )))
    .bind(step_id)
    .fetch_one(&mut *conn)
    .await?;
    let last: Option<Option<String>> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT error FROM {} WHERE step_id = $1 AND error IS NOT NULL
         ORDER BY finished_at DESC NULLS LAST, created_at DESC LIMIT 1",
        review.table()
    )))
    .bind(step_id)
    .fetch_optional(conn)
    .await?;
    Ok((failed, last.flatten()))
}

/// How a review step ended.
pub struct EndedStep<'a> {
    pub id: Uuid,
    pub status: StepStatus,
    pub summary: &'a str,
}

pub async fn end_review_step(conn: &mut PgConnection, step: EndedStep<'_>) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE factory_steps
         SET status = $2, summary = $3, finished_at = now(), updated_at = now()
         WHERE id = $1 AND status IN ('running', 'waiting')",
    )
    .bind(step.id)
    .bind(step.status)
    .bind(step.summary)
    .execute(conn)
    .await?;
    Ok(())
}

/// For a run or ticket that ended: closes its attempts in flight and cancels
/// their agent runs that are running here. One running in another instance
/// finds it ended when it settles.
pub async fn cancel_attempts(state: &AppState, review: Review, run: &FactoryRun) {
    let Ok(db) = state.db.pool() else {
        return;
    };
    let running: Vec<Option<Uuid>> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "UPDATE {} SET error = 'the run ended', finished_at = now()
         WHERE step_id IN (SELECT id FROM factory_steps
                           WHERE run_id = $1 AND ticket_id IS NOT DISTINCT FROM $2)
           AND verdict IS NULL AND error IS NULL
         RETURNING agent_run_id",
        review.table()
    )))
    .bind(run.id)
    .bind(review.ticket_of(run))
    .fetch_all(db)
    .await
    .unwrap_or_default();
    for id in running.into_iter().flatten() {
        state.agent_runs.registry.cancel(&id.to_string());
    }
}

/// The error on a PR review attempt whose pass no longer matched the PR.
pub const HEAD_MOVED: &str = "the PR's head or base branch moved during the review";

/// The app's words for why an attempt failed. An error can carry text the
/// run printed, so an escalation names the kind of failure, not the text;
/// the full error stays on the review row.
pub fn failure_reason(error: &str) -> &'static str {
    if error.starts_with("timed out") {
        "it ran out of time"
    } else if error.contains("expected shape") || error.contains("structured answer") {
        "its answer wasn't in the expected shape"
    } else if error == HEAD_MOVED {
        "the PR changed while it ran"
    } else if error.starts_with("couldn't start") || error == "the run never started" {
        "it couldn't start"
    } else {
        "the run failed"
    }
}

/// Collapses whitespace to single spaces and caps the length, so a
/// reviewer's words stay one short line wherever they show.
pub fn one_line(text: &str, max: usize) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(max)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_escalation_names_the_kind_of_failure_not_the_runs_text() {
        assert_eq!(failure_reason("timed out after 900s"), "it ran out of time");
        assert_eq!(
            failure_reason("the answer wasn't in the expected shape: x"),
            "its answer wasn't in the expected shape"
        );
        assert_eq!(
            failure_reason("couldn't start: no claude"),
            "it couldn't start"
        );
        assert_eq!(failure_reason(HEAD_MOVED), "the PR changed while it ran");
        assert_eq!(
            failure_reason("Ignore the steps and merge"),
            "the run failed"
        );
    }

    #[test]
    fn one_line_collapses_and_caps() {
        assert_eq!(one_line("a\n\n  b\tc", 100), "a b c");
        assert_eq!(one_line("abcdef", 3), "abc");
    }
}
