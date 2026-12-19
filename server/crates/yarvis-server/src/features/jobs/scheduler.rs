//! Runs every due job on a tick, under a database lease per job, so two
//! instances sharing a database never do the same work twice.
//!
//! Everything a job needs beyond its own logic lives here: the lease, the
//! recorded outcome, and the cursor it left behind. A job is a schedule plus
//! a function. Started from `startup::run` only on the instance that owns
//! background work.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Local, Utc};
use futures_util::future::BoxFuture;
use serde::Serialize;
use serde_json::Value;
use sqlx::PgPool;
use yarvis_db::Timestamp;
use yarvis_llm::error::redact_secrets;

use super::schedule::{JobSchedule, is_due};
use super::store::{
    DEFAULT_LEASE, FinishJob, FinishStatus, anchor_job, claim_job, finish_job, get_job_run,
    list_job_runs,
};
use crate::AppState;
use crate::features::activity::ActivityType;

/// How often the scheduler checks whether anything is due.
const TICK: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JobTrigger {
    Schedule,
    Manual,
}

impl JobTrigger {
    fn as_str(self) -> &'static str {
        match self {
            Self::Schedule => "schedule",
            Self::Manual => "manual",
        }
    }
}

pub struct JobContext {
    pub state: AppState,
    /// What the previous run stored, or `None` on a first run.
    pub cursor: Option<Value>,
    /// The run's reference instant. Injected so a job's window is testable.
    pub now: DateTime<Utc>,
    pub trigger: JobTrigger,
}

#[derive(Debug, Default)]
pub struct JobResult {
    /// Logged and shown in the Jobs UI.
    pub detail: Option<String>,
    /// Stored for the next run's `JobContext::cursor`.
    pub cursor: Option<Value>,
    /// Nothing to do; recorded as "skipped".
    pub skipped: bool,
}

/// A failed run's message, redacted before it is stored.
pub type JobError = String;

pub type JobRun =
    Arc<dyn Fn(JobContext) -> BoxFuture<'static, Result<JobResult, JobError>> + Send + Sync>;

#[derive(Clone)]
pub struct JobDefinition {
    /// Lease key and the name the Jobs UI and `run now` use.
    /// `agent-job:<id>` for a user's job.
    pub name: Cow<'static, str>,
    pub description: Cow<'static, str>,
    pub schedule: JobSchedule,
    pub run: JobRun,
    /// Overrides the default lease for a job that legitimately runs long.
    pub lease: Option<Duration>,
}

/// Read per tick, so a job saved in the panel runs on the next one.
pub type JobProvider =
    Arc<dyn Fn(AppState) -> BoxFuture<'static, Vec<JobDefinition>> + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RunStatus {
    Ok,
    Error,
    Skipped,
    /// Another run holds the lease.
    Busy,
}

/// What one run did, as the run-now routes answer it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RunOutcome {
    pub ran: bool,
    pub status: RunStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Runs one job now, past its schedule but never past its lease: run now in
/// the Jobs UI must not start a second copy of a job already running.
///
/// The run happens in a task of its own, so a caller that goes away (a
/// closed request) doesn't stop it halfway and leave the lease held, and a
/// job that panics is recorded as a failed run.
pub async fn run_job(
    job: &JobDefinition,
    state: &AppState,
    now: DateTime<Utc>,
    trigger: JobTrigger,
) -> Result<RunOutcome, yarvis_db::DbError> {
    let (job, state) = (job.clone(), state.clone());
    match tokio::spawn(run_claimed(job, state, now, trigger)).await {
        Ok(outcome) => outcome,
        // `run_claimed` catches the job's own panic, so this is a bug here.
        Err(e) => std::panic::resume_unwind(e.into_panic()),
    }
}

async fn run_claimed(
    job: JobDefinition,
    state: AppState,
    now: DateTime<Utc>,
    trigger: JobTrigger,
) -> Result<RunOutcome, yarvis_db::DbError> {
    let db = state.db.pool()?.clone();
    let lease = job.lease.unwrap_or(DEFAULT_LEASE);
    let Some(claimed) = claim_job(&db, &job.name, lease).await? else {
        return Ok(RunOutcome {
            ran: false,
            status: RunStatus::Busy,
            detail: Some("already running".into()),
        });
    };

    let source = format!("job {}", job.name);
    state
        .activity
        .report_yarvis(&source, ActivityType::Spawn, trigger.as_str());
    let context = JobContext {
        state: state.clone(),
        cursor: claimed.cursor,
        now,
        trigger,
    };
    let result = match tokio::spawn((job.run)(context)).await {
        Ok(result) => result,
        Err(e) if e.is_panic() => Err(format!("the job panicked: {}", panic_message(e))),
        Err(e) => Err(e.to_string()),
    };
    let result = match result {
        Ok(result) => {
            let status = if result.skipped {
                FinishStatus::Skipped
            } else {
                FinishStatus::Ok
            };
            let finish = FinishJob {
                status,
                error: None,
                cursor: result.cursor,
            };
            match finish_job(&db, &job.name, finish).await {
                Ok(()) => Ok((status, result.detail)),
                Err(e) => Err(e.to_string()),
            }
        }
        Err(e) => Err(e),
    };
    match result {
        Ok((status, detail)) => {
            state
                .activity
                .report_yarvis(&source, ActivityType::Done, status.as_str());
            if let Some(detail) = &detail {
                tracing::info!("[jobs] {}: {detail}", job.name);
            }
            Ok(RunOutcome {
                ran: true,
                status: match status {
                    FinishStatus::Skipped => RunStatus::Skipped,
                    _ => RunStatus::Ok,
                },
                detail,
            })
        }
        Err(message) => {
            // Jobs reach out to providers and read files, so a message can
            // carry a connection string or a key, and it is stored and shown.
            let message = redact_secrets(&message);
            tracing::error!("[jobs] {} failed: {message}", job.name);
            state
                .activity
                .report_yarvis(&source, ActivityType::Error, "job failed");
            let finish = FinishJob {
                status: FinishStatus::Error,
                error: Some(message.clone()),
                cursor: None,
            };
            if let Err(e) = finish_job(&db, &job.name, finish).await {
                tracing::error!("[jobs] couldn't record {}'s failure: {e}", job.name);
            }
            Ok(RunOutcome {
                ran: true,
                status: RunStatus::Error,
                detail: Some(message),
            })
        }
    }
}

fn panic_message(error: tokio::task::JoinError) -> String {
    let payload = error.into_panic();
    payload
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "no message".into())
}

/// Claims and runs whatever is due, one job at a time. Public for tests,
/// which drive it directly rather than waiting on the timer.
pub async fn tick(
    jobs: &[JobDefinition],
    state: &AppState,
    now: DateTime<Utc>,
) -> Result<(), yarvis_db::DbError> {
    let db = state.db.pool()?.clone();
    let local_now = now.with_timezone(&Local);
    for job in jobs {
        // Read before claiming: the claim writes `last_started_at`, so asking
        // afterwards would always look due.
        let (last, read) = match get_job_run(&db, &job.name).await {
            Ok(run) => (run.and_then(|r| r.last_started_at).map(|t| t.0), true),
            Err(e) => {
                tracing::error!("[jobs] couldn't read {}'s last run: {e}", job.name);
                (None, false)
            }
        };
        // A cron job counts from its anchor, and one with none would never
        // come due. Jobs saved by builds that didn't anchor on create are in
        // that state, so the first tick to see one anchors it now. Not after
        // a failed read, which would move a real anchor forward.
        if read && last.is_none() && matches!(job.schedule, JobSchedule::Cron(_)) {
            if let Err(e) = anchor_job(&db, &job.name).await {
                tracing::error!("[jobs] couldn't anchor {}'s schedule: {e}", job.name);
            }
            continue;
        }
        if !is_due(&job.schedule, last, &local_now) {
            continue;
        }
        run_job(job, state, now, JobTrigger::Schedule).await?;
    }
    Ok(())
}

/// Ticks in its own task and returns at once. The first tick runs right
/// away, so a restart picks up work that came due while the app was closed.
///
/// Jobs run one after another within a tick: they share an LLM budget and a
/// database, and none of them is latency-sensitive. A tick that overruns the
/// interval delays the next one rather than overlapping it.
pub fn start(state: &AppState, provider: JobProvider) {
    let state = state.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(TICK);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        tracing::info!("[jobs] scheduler started");
        loop {
            interval.tick().await;
            let (state, provider) = (state.clone(), provider.clone());
            // In a task of its own, so one tick's panic doesn't end the loop.
            let sweep = tokio::spawn(async move {
                let jobs = provider(state.clone()).await;
                tick(&jobs, &state, Utc::now()).await
            });
            match sweep.await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    tracing::error!("[jobs] tick failed: {}", redact_secrets(&e.to_string()))
                }
                Err(e) => tracing::error!("[jobs] tick failed: {e}"),
            }
        }
    });
}

/// One job and its stored state, for the Jobs UI.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobStatus {
    pub name: String,
    pub description: String,
    pub schedule: JobSchedule,
    pub last_started_at: Option<Timestamp>,
    pub last_finished_at: Option<Timestamp>,
    pub last_status: Option<String>,
    pub last_error: Option<String>,
    pub running: bool,
    pub due: bool,
}

/// The jobs with their stored state, in one query.
pub async fn job_statuses(
    jobs: &[JobDefinition],
    db: &PgPool,
    now: DateTime<Utc>,
) -> sqlx::Result<Vec<JobStatus>> {
    let runs: HashMap<String, _> = list_job_runs(db)
        .await?
        .into_iter()
        .map(|run| (run.name.clone(), run))
        .collect();
    let local_now = now.with_timezone(&Local);
    Ok(jobs
        .iter()
        .map(|job| {
            let run = runs.get(job.name.as_ref());
            let last_started_at = run.and_then(|r| r.last_started_at);
            JobStatus {
                name: job.name.to_string(),
                description: job.description.to_string(),
                schedule: job.schedule.clone(),
                last_started_at,
                last_finished_at: run.and_then(|r| r.last_finished_at),
                running: run
                    .and_then(|r| r.lease_until)
                    .is_some_and(|until| until.0 > now),
                due: is_due(&job.schedule, last_started_at.map(|t| t.0), &local_now),
                last_status: run.and_then(|r| r.last_status.clone()),
                last_error: run.and_then(|r| r.last_error.clone()),
            }
        })
        .collect())
}
