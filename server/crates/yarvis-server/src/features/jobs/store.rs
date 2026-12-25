//! Lease bookkeeping for the background jobs.
//!
//! Several instances can share one database, and background work already
//! runs on only one of them. A restart, a second dev instance on the same
//! database, or a job that outlives its tick would still double-run without a
//! claim. The claim is one conditional statement, so two processes racing it
//! can't both win.
//!
//! Every time here is the database's clock, not the process's, so two
//! machines whose clocks disagree still agree on when a lease ends.

use std::time::Duration;

use serde_json::Value;
use sqlx::PgPool;
use yarvis_db::Timestamp;

/// How long a claim is held without a renewal before it counts as abandoned.
pub const DEFAULT_LEASE: Duration = Duration::from_secs(15 * 60);

/// The stored state of one job.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct JobRunRow {
    pub name: String,
    pub last_started_at: Option<Timestamp>,
    pub last_finished_at: Option<Timestamp>,
    /// "ok", "error" or "skipped", for the most recent finished run.
    pub last_status: Option<String>,
    pub last_error: Option<String>,
    /// Held while a run is in flight; a crashed run's lease simply expires.
    pub lease_until: Option<Timestamp>,
    /// Whatever the job stored for its next run.
    pub cursor: Option<Value>,
    pub updated_at: Timestamp,
}

const COLUMNS: &str = "name, last_started_at, last_finished_at, last_status, last_error, \
                       lease_until, cursor, updated_at";

/// The stored state for one job, or `None` if it has never been claimed.
pub async fn get_job_run(db: &PgPool, name: &str) -> sqlx::Result<Option<JobRunRow>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM job_runs WHERE name = $1"
    )))
    .bind(name)
    .fetch_optional(db)
    .await
}

pub async fn list_job_runs(db: &PgPool) -> sqlx::Result<Vec<JobRunRow>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM job_runs"
    )))
    .fetch_all(db)
    .await
}

/// Takes the lease for a job. Returns the row when this process won it, and
/// `None` when someone else holds a live one. The insert-on-conflict form
/// does both the first claim and every later one, so there is no separate
/// "register the job" step to skip.
pub async fn claim_job(
    db: &PgPool,
    name: &str,
    lease: Duration,
) -> sqlx::Result<Option<JobRunRow>> {
    // Only when nobody holds the lease or the holder's has expired, which is
    // what lets a crashed run recover without an operator.
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "INSERT INTO job_runs AS j (name, last_started_at, lease_until, updated_at)
         VALUES ($1, now(), now() + make_interval(secs => $2), now())
         ON CONFLICT (name) DO UPDATE
           SET last_started_at = EXCLUDED.last_started_at,
               lease_until = EXCLUDED.lease_until,
               updated_at = EXCLUDED.updated_at
           WHERE j.lease_until IS NULL OR j.lease_until < now()
         RETURNING {COLUMNS}"
    )))
    .bind(name)
    .bind(lease.as_secs_f64())
    .fetch_optional(db)
    .await
}

/// Extends a running job's lease. Only a held one, so a renewal that lands
/// after `finish_job` doesn't take it back.
pub async fn renew_lease(db: &PgPool, name: &str, lease: Duration) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE job_runs SET lease_until = now() + make_interval(secs => $2), updated_at = now()
         WHERE name = $1 AND lease_until IS NOT NULL",
    )
    .bind(name)
    .bind(lease.as_secs_f64())
    .execute(db)
    .await?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FinishStatus {
    Ok,
    Error,
    Skipped,
}

impl FinishStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Error => "error",
            Self::Skipped => "skipped",
        }
    }
}

#[derive(Debug, Clone)]
pub struct FinishJob {
    pub status: FinishStatus,
    pub error: Option<String>,
    /// Replaces the stored cursor when `Some`, `Some(Value::Null)` included;
    /// left alone when `None`.
    pub cursor: Option<Value>,
}

/// Sets when a job's schedule counts from, without taking the lease or
/// recording a run. A cron job is due once a firing falls between this
/// anchor and now, so without one its first firing is always still ahead.
pub async fn anchor_job<'e>(db: impl sqlx::PgExecutor<'e>, name: &str) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO job_runs (name, last_started_at, updated_at) VALUES ($1, now(), now())
         ON CONFLICT (name) DO UPDATE SET last_started_at = now(), updated_at = now()",
    )
    .bind(name)
    .execute(db)
    .await?;
    Ok(())
}

/// Releases the lease and records the outcome.
pub async fn finish_job(db: &PgPool, name: &str, input: FinishJob) -> sqlx::Result<()> {
    let replace_cursor = input.cursor.is_some();
    sqlx::query(
        "UPDATE job_runs
         SET last_finished_at = now(), last_status = $2, last_error = $3,
             lease_until = NULL, updated_at = now(),
             cursor = CASE WHEN $4 THEN NULLIF($5, 'null'::jsonb) ELSE cursor END
         WHERE name = $1",
    )
    .bind(name)
    .bind(input.status.as_str())
    .bind(input.error)
    .bind(replace_cursor)
    .bind(input.cursor)
    .execute(db)
    .await?;
    Ok(())
}
