//! Starts every due job on a tick, side by side, under a database lease per
//! job, so two instances sharing a database never do the same work twice.
//!
//! Everything a job needs beyond its own logic lives here: the lease, the
//! recorded outcome, and the cursor it left behind. A job is a schedule plus
//! a function. Started from `startup::run` only on the instance that owns
//! background work.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Local, Utc};
use futures_util::future::BoxFuture;
use serde::Serialize;
use serde_json::Value;
use sqlx::PgPool;
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;
use yarvis_db::Timestamp;
use yarvis_llm::error::redact_secrets;

use super::schedule::{JobSchedule, is_due, next_due};
use super::store::{
    DEFAULT_LEASE, FinishJob, FinishStatus, JobRunRow, anchor_job, claim_job, finish_job,
    get_job_run, list_job_runs, renew_lease,
};
use crate::AppState;
use crate::features::activity::ActivityType;

/// How often the scheduler checks whether anything is due.
const TICK: Duration = Duration::from_secs(60);

/// How many scheduled `Model` and `Memory` jobs run at once. They share the
/// provider's rate limits with the chat the user is in.
const MODEL_SLOTS: usize = 2;

/// Past any job's own limits. A run that hangs would otherwise keep its lease,
/// its slot and the memory jobs behind it until a restart.
const MAX_RUN: Duration = Duration::from_secs(2 * 60 * 60);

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

/// What a scheduled run waits for. A run by hand waits for nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobLane {
    /// Starts as soon as it is due.
    Independent,
    /// Can call a model for a long time, so it waits for one of the
    /// [`MODEL_SLOTS`].
    Model,
    /// Later ones read what earlier ones wrote, so these run one at a time in
    /// list order. Each takes a model slot, since all but the short GitHub
    /// review sync call a model.
    Memory,
}

#[derive(Clone)]
pub struct JobDefinition {
    /// Lease key and the name the Jobs UI and `run now` use.
    /// `agent-job:<id>` for a user's job.
    pub name: Cow<'static, str>,
    pub description: Cow<'static, str>,
    pub schedule: JobSchedule,
    pub run: JobRun,
    /// Overrides the default lease. A run renews its lease while it goes, so
    /// this is how long a crashed run blocks the next one.
    pub lease: Option<Duration>,
    pub lane: JobLane,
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
    let run = finish_within(MAX_RUN, tokio::spawn((job.run)(context)));
    let result = hold_lease_during(&db, &job.name, lease, run).await;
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

/// The run's result, with a panic as a failure. One still going at `limit` is
/// stopped.
async fn finish_within(
    limit: Duration,
    mut run: JoinHandle<Result<JobResult, JobError>>,
) -> Result<JobResult, JobError> {
    match tokio::time::timeout(limit, &mut run).await {
        Ok(Ok(result)) => result,
        Ok(Err(e)) if e.is_panic() => Err(format!("the job panicked: {}", panic_message(e))),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => {
            run.abort();
            Err(format!(
                "the job took longer than {} minutes and was stopped",
                limit.as_secs() / 60
            ))
        }
    }
}

/// Renews the lease until `run` ends, so a run that outlasts it isn't started
/// again beside itself.
async fn hold_lease_during<T>(
    db: &PgPool,
    name: &str,
    lease: Duration,
    run: impl Future<Output = T>,
) -> T {
    let mut run = std::pin::pin!(run);
    let every = lease / 3;
    let mut renewal = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
    renewal.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            result = &mut run => return result,
            _ = renewal.tick() => {
                if let Err(e) = renew_lease(db, name, lease).await {
                    tracing::warn!(
                        "[jobs] couldn't renew {name}'s lease: {}",
                        redact_secrets(&e.to_string())
                    );
                }
            }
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

/// What outlives a tick: the scheduled jobs still going, and what they wait on.
#[derive(Clone)]
pub struct Scheduler {
    /// Jobs a tick started or queued that haven't ended. The lease only covers
    /// a run once it starts, so this keeps a queued job from queueing twice.
    in_flight: Arc<Mutex<HashSet<String>>>,
    model_slots: Arc<Semaphore>,
    /// Held while one tick's memory jobs run. Memory jobs from a later tick wait
    /// for it, so the rollup still follows a session digest that runs past 03:00.
    memory_turn: Arc<tokio::sync::Mutex<()>>,
}

impl Default for Scheduler {
    fn default() -> Self {
        Self {
            in_flight: Arc::default(),
            model_slots: Arc::new(Semaphore::new(MODEL_SLOTS)),
            memory_turn: Arc::default(),
        }
    }
}

/// Marks a job in flight until dropped, a panic included.
struct InFlight {
    name: String,
    jobs: Arc<Mutex<HashSet<String>>>,
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.name);
    }
}

/// A job a tick found due.
struct DueJob {
    job: JobDefinition,
    now: DateTime<Utc>,
    /// Wall-clock, since an `Instant` stops while a Mac sleeps.
    found_at: DateTime<Utc>,
    _in_flight: InFlight,
}

impl Scheduler {
    /// Starts whatever is due and returns without waiting for it. The handles
    /// are for tests and for logging a panic; dropping them stops nothing.
    pub async fn tick(
        &self,
        jobs: &[JobDefinition],
        state: &AppState,
        now: DateTime<Utc>,
    ) -> Result<Vec<JoinHandle<()>>, yarvis_db::DbError> {
        let db = state.db.pool()?;
        let local_now = now.with_timezone(&Local);
        let runs = job_runs_by_name(db).await?;
        let mut started = Vec::new();
        let mut memory_jobs = Vec::new();
        for job in jobs {
            let last = runs
                .get(job.name.as_ref())
                .and_then(|run| run.last_started_at);
            // A cron job with no anchor would never come due. Jobs saved by
            // builds that didn't anchor on create are like that.
            if last.is_none() && matches!(job.schedule, JobSchedule::Cron(_)) {
                if let Err(e) = anchor_job(db, &job.name).await {
                    tracing::error!("[jobs] couldn't anchor {}'s schedule: {e}", job.name);
                }
                continue;
            }
            if !is_due(&job.schedule, last.map(|t| t.0), &local_now) {
                continue;
            }
            let Some(in_flight) = self.mark_in_flight(&job.name) else {
                continue;
            };
            let due = DueJob {
                job: job.clone(),
                now,
                found_at: Utc::now(),
                _in_flight: in_flight,
            };
            if job.lane == JobLane::Memory {
                memory_jobs.push(due);
                continue;
            }
            let (scheduler, state) = (self.clone(), state.clone());
            started.push(tokio::spawn(async move {
                if let Err(e) = scheduler.run_due(&due, &state).await {
                    log_not_started(&due, &e);
                }
            }));
        }
        if !memory_jobs.is_empty() {
            let (scheduler, state) = (self.clone(), state.clone());
            started.push(tokio::spawn(async move {
                let _turn = scheduler.memory_turn.lock().await;
                for due in memory_jobs {
                    // The rest stay due, and running them now would be out of order.
                    if let Err(e) = scheduler.run_due(&due, &state).await {
                        log_not_started(&due, &e);
                        break;
                    }
                }
            }));
        }
        Ok(started)
    }

    /// `None` when an earlier tick's run of the job hasn't ended.
    fn mark_in_flight(&self, name: &str) -> Option<InFlight> {
        self.in_flight
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(name.to_string())
            .then(|| InFlight {
                name: name.to_string(),
                jobs: self.in_flight.clone(),
            })
    }

    /// Runs a due job once its lane lets it. An `Err` is a job that couldn't
    /// be started; one that failed is recorded by `run_job`.
    async fn run_due(&self, due: &DueJob, state: &AppState) -> Result<(), yarvis_db::DbError> {
        let job = &due.job;
        if job.lane == JobLane::Independent {
            run_job(job, state, due.now, JobTrigger::Schedule).await?;
            return Ok(());
        }
        let _slot = self
            .model_slots
            .acquire()
            .await
            .expect("the slots are never closed");
        // The wait can outlast a whole agent run, so the run counts from now,
        // and the job may have been run by hand, rescheduled or deleted.
        let now = due.now + (Utc::now() - due.found_at).max(chrono::TimeDelta::zero());
        let last = get_job_run(state.db.pool()?, &job.name)
            .await?
            .and_then(|run| run.last_started_at);
        if is_due(&job.schedule, last.map(|t| t.0), &now.with_timezone(&Local)) {
            run_job(job, state, now, JobTrigger::Schedule).await?;
        }
        Ok(())
    }
}

fn log_not_started(due: &DueJob, error: &yarvis_db::DbError) {
    tracing::error!(
        "[jobs] couldn't start {}: {}",
        due.job.name,
        redact_secrets(&error.to_string())
    );
}

/// Ticks in its own task and returns at once. The first tick runs right
/// away, so a restart picks up work that came due while the app was closed.
///
/// A tick only starts jobs, so a slow one never holds up the next tick or
/// another job; [`JobLane`] says which ones wait for each other.
pub fn start(state: &AppState, provider: JobProvider) {
    let state = state.clone();
    tokio::spawn(async move {
        let scheduler = Scheduler::default();
        let mut interval = tokio::time::interval(TICK);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        tracing::info!("[jobs] scheduler started");
        loop {
            interval.tick().await;
            let (state, provider) = (state.clone(), provider.clone());
            let scheduler = scheduler.clone();
            // In a task of its own, so one tick's panic doesn't end the loop.
            let sweep = tokio::spawn(async move {
                let jobs = provider(state.clone()).await;
                scheduler.tick(&jobs, &state, Utc::now()).await
            });
            match sweep.await {
                Ok(Ok(started)) => {
                    for run in started {
                        tokio::spawn(async move {
                            if let Err(e) = run.await {
                                tracing::error!("[jobs] a scheduled run failed: {e}");
                            }
                        });
                    }
                }
                Ok(Err(e)) => {
                    tracing::error!("[jobs] tick failed: {}", redact_secrets(&e.to_string()))
                }
                Err(e) => tracing::error!("[jobs] tick failed: {e}"),
            }
        }
    });
}

async fn job_runs_by_name(db: &PgPool) -> sqlx::Result<HashMap<String, JobRunRow>> {
    Ok(list_job_runs(db)
        .await?
        .into_iter()
        .map(|run| (run.name.clone(), run))
        .collect())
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
    /// When it next comes due, or came due if that has passed. `None` when it
    /// has never run, which makes it due.
    pub next_run_at: Option<Timestamp>,
}

/// The jobs with their stored state, in one query.
pub async fn job_statuses(
    jobs: &[JobDefinition],
    db: &PgPool,
    now: DateTime<Utc>,
) -> sqlx::Result<Vec<JobStatus>> {
    let runs = job_runs_by_name(db).await?;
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
                next_run_at: next_due(&job.schedule, last_started_at.map(|t| t.0), &local_now)
                    .map(Timestamp),
                last_status: run.and_then(|r| r.last_status.clone()),
                last_error: run.and_then(|r| r.last_error.clone()),
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stops_a_run_that_hangs() {
        let (alive, dropped) = tokio::sync::oneshot::channel::<()>();
        let hung = tokio::spawn(async move {
            let _alive = alive;
            std::future::pending().await
        });
        let error = finish_within(Duration::from_millis(1), hung)
            .await
            .unwrap_err();
        assert!(error.contains("was stopped"), "{error}");
        // Closes only once the run itself is gone.
        assert!(dropped.await.is_err());
    }
}
