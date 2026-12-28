//! The user's own scheduled jobs: a cron schedule, a prompt, and the agent
//! that runs it.
//!
//! The jobs that ship as code are a schedule plus a function. These are the
//! same thing built from a row, which lets the scheduler lease and run both
//! alike. A row runs under the scheduler name `agent-job:<id>`, which ties it
//! to its lease in `job_runs`. It comes from the id rather than the user's
//! title, so renaming a job doesn't orphan its lease.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Local, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use yarvis_db::Timestamp;
use yarvis_llm::error::redact_secrets;

use super::cron::{is_valid_cron, next_cron_run};
use super::runners::{AgentJobRunInput, RunnerSet, default_runners};
use super::schedule::JobSchedule;
use super::scheduler::{JobContext, JobDefinition, JobError, JobLane, JobResult, JobTrigger};
use super::store::anchor_job;
use crate::AppState;

/// Prefix of the scheduler name a stored job runs under.
pub const AGENT_JOB_PREFIX: &str = "agent-job:";

pub fn job_scheduler_name(id: Uuid) -> String {
    format!("{AGENT_JOB_PREFIX}{id}")
}

/// The job id inside a scheduler name, or `None` when the name isn't one of
/// ours or the id isn't a UUID.
pub fn job_id_from_scheduler_name(name: &str) -> Option<Uuid> {
    crate::features::parse_uuid(name.strip_prefix(AGENT_JOB_PREFIX)?)
}

/// Permission modes `claude --permission-mode` accepts.
pub const CLAUDE_PERMISSION_MODES: &[&str] = &[
    "acceptEdits",
    "auto",
    "bypassPermissions",
    "manual",
    "dontAsk",
    "plan",
];

/// Which agent runs a job, and what that agent needs to know. Stored as the
/// row's `agent_config`, discriminated by `agent_kind`. A yarvis job with no
/// specialist runs against the default agent; a Claude Code job always needs
/// a directory, because a headless run's whole context is where it starts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum AgentJobTarget {
    #[serde(rename = "yarvis")]
    Yarvis { specialist: Option<String> },
    #[serde(rename = "claude-code", rename_all = "camelCase")]
    ClaudeCode {
        cwd: String,
        model: Option<String>,
        /// One of [`CLAUDE_PERMISSION_MODES`].
        permission_mode: Option<String>,
    },
}

impl AgentJobTarget {
    fn kind(&self) -> &'static str {
        match self {
            Self::Yarvis { .. } => "yarvis",
            Self::ClaudeCode { .. } => "claude-code",
        }
    }

    /// The target without its `kind`, as `agent_config` holds it.
    fn config(&self) -> Value {
        let mut value = serde_json::to_value(self).expect("a target serializes");
        if let Some(object) = value.as_object_mut() {
            object.remove("kind");
        }
        value
    }
}

/// The specialist name given to a row whose `agent_kind` this build doesn't
/// know. No specialist file can have this name, so the run fails with a
/// readable error instead of falling through to a backend the row never
/// asked for.
pub const UNREADABLE_TARGET: &str = "\u{0}unreadable";

/// Reads a row's stored config back into a target.
///
/// Tolerant on purpose: a row written by an older build, or edited by hand,
/// must still list and still be deletable rather than break the whole panel.
/// A shape that can't be understood reads as a yarvis job with an unusable
/// specialist name, so it is listed but never run against the default
/// agent's whole tool surface.
pub fn read_target(kind: &str, config: &Value) -> AgentJobTarget {
    let text = |key: &str| {
        config
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    match kind {
        "claude-code" => AgentJobTarget::ClaudeCode {
            cwd: text("cwd").unwrap_or_default(),
            model: text("model"),
            permission_mode: text("permissionMode")
                .filter(|mode| CLAUDE_PERMISSION_MODES.contains(&mode.as_str())),
        },
        "yarvis" => AgentJobTarget::Yarvis {
            specialist: text("specialist"),
        },
        _ => AgentJobTarget::Yarvis {
            specialist: Some(UNREADABLE_TARGET.into()),
        },
    }
}

/// A stored job with its config read back as a target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentJob {
    pub id: Uuid,
    pub name: String,
    pub description: Option<String>,
    /// Evaluated in the machine's local time zone.
    pub cron: String,
    /// The instructions handed to the agent on every run.
    pub prompt: String,
    pub enabled: bool,
    pub target: AgentJobTarget,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(sqlx::FromRow)]
struct JobRow {
    id: Uuid,
    name: String,
    description: Option<String>,
    cron: String,
    agent_kind: String,
    agent_config: Value,
    prompt: String,
    enabled: bool,
    created_at: Timestamp,
    updated_at: Timestamp,
}

impl From<JobRow> for AgentJob {
    fn from(row: JobRow) -> Self {
        Self {
            target: read_target(&row.agent_kind, &row.agent_config),
            id: row.id,
            name: row.name,
            description: row.description,
            cron: row.cron,
            prompt: row.prompt,
            enabled: row.enabled,
            created_at: row.created_at,
            updated_at: row.updated_at,
        }
    }
}

const JOB_COLUMNS: &str = "id, name, description, cron, agent_kind, agent_config, prompt, enabled, created_at, updated_at";

/// What the panel submits for a new or edited job, already validated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentJobInput {
    pub name: String,
    pub description: Option<String>,
    pub cron: String,
    pub prompt: String,
    pub enabled: bool,
    pub target: AgentJobTarget,
}

pub async fn list_agent_jobs(db: &PgPool) -> sqlx::Result<Vec<AgentJob>> {
    let rows: Vec<JobRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {JOB_COLUMNS} FROM scheduled_jobs ORDER BY name"
    )))
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().map(AgentJob::from).collect())
}

pub async fn get_agent_job(db: &PgPool, id: Uuid) -> sqlx::Result<Option<AgentJob>> {
    let row: Option<JobRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {JOB_COLUMNS} FROM scheduled_jobs WHERE id = $1"
    )))
    .bind(id)
    .fetch_optional(db)
    .await?;
    Ok(row.map(AgentJob::from))
}

/// A duplicate name fails with Postgres's unique violation (23505).
///
/// Anchors the schedule in the same transaction. A cron job that has never
/// started waits for a firing after its anchor, so without one it would wait
/// forever: each tick would ask for a firing after that tick's own "now".
pub async fn create_agent_job(db: &PgPool, input: AgentJobInput) -> sqlx::Result<AgentJob> {
    let mut tx = db.begin().await?;
    let row: JobRow = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "INSERT INTO scheduled_jobs (name, description, cron, prompt, enabled, agent_kind, agent_config)
         VALUES ($1, $2, $3, $4, $5, $6, $7)
         RETURNING {JOB_COLUMNS}"
    )))
    .bind(&input.name)
    .bind(&input.description)
    .bind(&input.cron)
    .bind(&input.prompt)
    .bind(input.enabled)
    .bind(input.target.kind())
    .bind(input.target.config())
    .fetch_one(&mut *tx)
    .await?;
    anchor_job(&mut *tx, &job_scheduler_name(row.id)).await?;
    tx.commit().await?;
    Ok(row.into())
}

/// Saves an edit, and re-anchors the schedule when the edit changes what
/// "due" means.
///
/// A cron job is due when a firing fell between its last start and now, so a
/// job paused for a month, or one whose expression just changed, would be due
/// the moment it is saved, firing the 08:45 prompt at 17:00. Stamping the
/// lease's `last_started_at` at the edit makes the next firing the first one
/// after it, which is the rule a new job gets too.
pub async fn update_agent_job(
    db: &PgPool,
    id: Uuid,
    input: AgentJobInput,
) -> sqlx::Result<Option<AgentJob>> {
    let before = get_agent_job(db, id).await?;
    let row: Option<JobRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "UPDATE scheduled_jobs
         SET name = $2, description = $3, cron = $4, prompt = $5, enabled = $6,
             agent_kind = $7, agent_config = $8, updated_at = now()
         WHERE id = $1
         RETURNING {JOB_COLUMNS}"
    )))
    .bind(id)
    .bind(&input.name)
    .bind(&input.description)
    .bind(&input.cron)
    .bind(&input.prompt)
    .bind(input.enabled)
    .bind(input.target.kind())
    .bind(input.target.config())
    .fetch_optional(db)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let resumed = before.as_ref().is_some_and(|b| !b.enabled && input.enabled);
    let rescheduled = before.as_ref().is_some_and(|b| b.cron != input.cron);
    if resumed || rescheduled {
        anchor_job(db, &job_scheduler_name(id)).await?;
    }
    Ok(Some(row.into()))
}

/// Turns a job on or off and leaves the rest of it as stored, so a client with
/// an old copy can't undo a newer edit. Resuming one anchors its schedule, as
/// [`update_agent_job`] does.
pub async fn set_agent_job_enabled(
    db: &PgPool,
    id: Uuid,
    enabled: bool,
) -> sqlx::Result<Option<AgentJob>> {
    let before = get_agent_job(db, id).await?;
    let row: Option<JobRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "UPDATE scheduled_jobs SET enabled = $2, updated_at = now()
         WHERE id = $1
         RETURNING {JOB_COLUMNS}"
    )))
    .bind(id)
    .bind(enabled)
    .fetch_optional(db)
    .await?;
    if row.is_some() && enabled && before.is_some_and(|b| !b.enabled) {
        anchor_job(db, &job_scheduler_name(id)).await?;
    }
    Ok(row.map(AgentJob::from))
}

/// Deletes a job, its history (through the runs table's cascade), and its
/// lease row, which has no foreign key to cascade through. Skipping the lease
/// would leave `job_runs` collecting names that resolve to nothing.
pub async fn delete_agent_job(db: &PgPool, id: Uuid) -> sqlx::Result<bool> {
    let mut tx = db.begin().await?;
    let deleted = sqlx::query("DELETE FROM scheduled_jobs WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if deleted == 0 {
        return Ok(false);
    }
    sqlx::query("DELETE FROM job_runs WHERE name = $1")
        .bind(job_scheduler_name(id))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(true)
}

/// One run of a user's job. `job_runs` keeps only a job's latest outcome;
/// these are kept because a user job's output is its product.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct AgentJobRun {
    pub id: Uuid,
    pub job_id: Uuid,
    /// "schedule" or "manual".
    pub trigger: String,
    /// "running", "ok" or "error".
    pub status: String,
    /// The agent's answer, redacted and truncated before it is stored.
    pub output: Option<String>,
    pub error: Option<String>,
    pub started_at: Timestamp,
    pub finished_at: Option<Timestamp>,
}

const RUN_COLUMNS: &str = "id, job_id, trigger, status, output, error, started_at, finished_at";

/// How many runs the history route returns.
pub const RUNS_LISTED: i64 = 50;

/// Most recent first.
pub async fn list_agent_job_runs(
    db: &PgPool,
    job_id: Uuid,
    limit: i64,
) -> sqlx::Result<Vec<AgentJobRun>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {RUN_COLUMNS} FROM scheduled_job_runs
         WHERE job_id = $1 ORDER BY started_at DESC LIMIT $2"
    )))
    .bind(job_id)
    .bind(limit)
    .fetch_all(db)
    .await
}

pub async fn get_agent_job_run(db: &PgPool, run_id: Uuid) -> sqlx::Result<Option<AgentJobRun>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {RUN_COLUMNS} FROM scheduled_job_runs WHERE id = $1"
    )))
    .bind(run_id)
    .fetch_optional(db)
    .await
}

/// Opens a run row, so a job in flight shows before it finishes.
pub async fn start_agent_job_run(
    db: &PgPool,
    job_id: Uuid,
    trigger: JobTrigger,
    started_at: DateTime<Utc>,
) -> sqlx::Result<AgentJobRun> {
    let trigger = match trigger {
        JobTrigger::Schedule => "schedule",
        JobTrigger::Manual => "manual",
    };
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "INSERT INTO scheduled_job_runs (job_id, trigger, status, started_at)
         VALUES ($1, $2, 'running', $3)
         RETURNING {RUN_COLUMNS}"
    )))
    .bind(job_id)
    .bind(trigger)
    .bind(started_at)
    .fetch_one(db)
    .await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentJobRunStatus {
    Ok,
    Error,
}

pub async fn finish_agent_job_run(
    db: &PgPool,
    run_id: Uuid,
    status: AgentJobRunStatus,
    output: Option<&str>,
    error: Option<&str>,
) -> sqlx::Result<()> {
    let status = match status {
        AgentJobRunStatus::Ok => "ok",
        AgentJobRunStatus::Error => "error",
    };
    sqlx::query(
        "UPDATE scheduled_job_runs SET status = $2, output = $3, error = $4, finished_at = now()
         WHERE id = $1",
    )
    .bind(run_id)
    .bind(status)
    .bind(output)
    .bind(error)
    .execute(db)
    .await?;
    Ok(())
}

/// Closes runs an app that stopped mid-run left reading "running".
///
/// A run row opens before the agent starts and closes when it answers, so a
/// process killed in between leaves one that nothing will ever close. A run
/// still open well past the lease is recorded as an error on that job's next
/// sweep.
pub async fn fail_stale_runs(
    db: &PgPool,
    job_id: Uuid,
    older_than: DateTime<Utc>,
) -> sqlx::Result<u64> {
    Ok(sqlx::query(
        "UPDATE scheduled_job_runs
         SET status = 'error',
             error = 'the run did not finish — the app stopped before it reported back',
             finished_at = now()
         WHERE job_id = $1 AND status = 'running' AND started_at < $2",
    )
    .bind(job_id)
    .bind(older_than)
    .execute(db)
    .await?
    .rows_affected())
}

/// Runs kept per job; older ones are dropped as new ones are recorded.
pub const MAX_RUNS_KEPT: i64 = 100;

/// How long a run is kept whatever the count. An answer can quote whatever
/// the agent read (files, a ticket, an inbox), so a weekly job shouldn't still
/// hold what it saw two years ago just because it has run fewer than
/// [`MAX_RUNS_KEPT`] times.
pub const MAX_RUN_AGE: Duration = Duration::from_secs(90 * 24 * 60 * 60);

/// Drops a job's runs past [`MAX_RUN_AGE`], then all but its newest `keep`.
pub async fn prune_agent_job_runs(
    db: &PgPool,
    job_id: Uuid,
    keep: i64,
    now: DateTime<Utc>,
) -> sqlx::Result<()> {
    let cutoff = now - chrono::Duration::from_std(MAX_RUN_AGE).expect("90 days fits");
    sqlx::query("DELETE FROM scheduled_job_runs WHERE job_id = $1 AND started_at < $2")
        .bind(job_id)
        .bind(cutoff)
        .execute(db)
        .await?;
    sqlx::query(
        "DELETE FROM scheduled_job_runs
         WHERE job_id = $1 AND id NOT IN (
           SELECT id FROM scheduled_job_runs WHERE job_id = $1
           ORDER BY started_at DESC LIMIT $2
         )",
    )
    .bind(job_id)
    .bind(keep)
    .execute(db)
    .await?;
    Ok(())
}

/// Ceiling on stored output. An agent asked to review a repository can
/// answer at length, and the answer is kept for a hundred runs.
pub const MAX_STORED_OUTPUT_CHARS: usize = 20_000;

/// Keeps both ends of an over-long answer: the opening and the conclusion.
pub fn truncate_output(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_string();
    }
    let half = max / 2;
    let head: String = text.chars().take(half).collect();
    let tail: String = text.chars().skip(count - half).collect();
    format!("{head}\n\n…(truncated)…\n\n{tail}")
}

/// How long an agent gets before its run is abandoned.
pub const RUN_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// How long a crashed run blocks the job's next one. A live run renews it.
pub const AGENT_JOB_LEASE: Duration = Duration::from_secs(20 * 60);

/// A job and what the panel shows beside it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentJobStatus {
    pub job: AgentJob,
    /// `None` for a disabled job, or one whose expression no longer parses
    /// or never fires again.
    pub next_run_at: Option<Timestamp>,
    pub cron_valid: bool,
    pub last_run: Option<AgentJobRun>,
    pub running: bool,
}

/// Every job with its latest run, in two queries.
pub async fn agent_job_statuses(
    db: &PgPool,
    now: DateTime<Utc>,
) -> sqlx::Result<Vec<AgentJobStatus>> {
    let jobs = list_agent_jobs(db).await?;
    let latest: Vec<AgentJobRun> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT DISTINCT ON (job_id) {RUN_COLUMNS} FROM scheduled_job_runs
         ORDER BY job_id, started_at DESC"
    )))
    .fetch_all(db)
    .await?;
    let mut latest: HashMap<Uuid, AgentJobRun> =
        latest.into_iter().map(|run| (run.job_id, run)).collect();
    let local_now = now.with_timezone(&Local);
    Ok(jobs
        .into_iter()
        .map(|job| {
            let last_run = latest.remove(&job.id);
            // A run row is closed by the job's next run, so a job interrupted
            // and then paused would read "running" forever. Past the timeout
            // it can't still be going, whatever the row says.
            let running = last_run.as_ref().is_some_and(|run| {
                run.status == "running"
                    && (now - run.started_at.0)
                        .to_std()
                        .map_or(true, |age| age <= RUN_TIMEOUT)
            });
            AgentJobStatus {
                cron_valid: is_valid_cron(&job.cron),
                next_run_at: job
                    .enabled
                    .then(|| next_cron_run(&job.cron, &local_now))
                    .flatten()
                    .map(|next| Timestamp(next.with_timezone(&Utc))),
                last_run,
                running,
                job,
            }
        })
        .collect())
}

/// Wraps a stored job as a scheduler job definition.
///
/// Everything the user sees about a run (that it started, what the agent
/// said, why it failed) is written here rather than in the runner, so both
/// backends produce the same history. `job_runs` still records the latest
/// outcome for the lease; this adds the row the panel reads.
pub fn to_job_definition(job: AgentJob, runners: RunnerSet, timeout: Duration) -> JobDefinition {
    let job = Arc::new(job);
    JobDefinition {
        name: job_scheduler_name(job.id).into(),
        description: job
            .description
            .clone()
            .unwrap_or_else(|| job.name.clone())
            .into(),
        schedule: JobSchedule::Cron(job.cron.clone()),
        lease: Some(AGENT_JOB_LEASE),
        lane: JobLane::Model,
        run: Arc::new(move |ctx| {
            Box::pin(run_agent_job(job.clone(), ctx, runners.clone(), timeout))
        }),
    }
}

async fn run_agent_job(
    job: Arc<AgentJob>,
    ctx: JobContext,
    runners: RunnerSet,
    timeout: Duration,
) -> Result<JobResult, JobError> {
    let db = ctx.state.db.pool().map_err(|e| e.to_string())?.clone();
    // A scheduled run can wait a while for its turn, so it runs the job as the
    // user has it now, or not at all.
    let job = match ctx.trigger {
        JobTrigger::Manual => job,
        JobTrigger::Schedule => match get_agent_job(&db, job.id)
            .await
            .map_err(|e| e.to_string())?
        {
            Some(current) if current.enabled => Arc::new(current),
            _ => {
                return Ok(JobResult {
                    skipped: true,
                    ..Default::default()
                });
            }
        },
    };
    let stale_before =
        ctx.now - chrono::Duration::from_std(timeout).unwrap_or(chrono::Duration::MAX);
    fail_stale_runs(&db, job.id, stale_before)
        .await
        .map_err(|e| e.to_string())?;
    let run = start_agent_job_run(&db, job.id, ctx.trigger, ctx.now)
        .await
        .map_err(|e| e.to_string())?;
    if matches!(&job.target, AgentJobTarget::Yarvis { specialist: Some(s) } if s == UNREADABLE_TARGET)
    {
        let message =
            "this job's agent configuration was written by another version and can't be read";
        finish_agent_job_run(&db, run.id, AgentJobRunStatus::Error, None, Some(message))
            .await
            .map_err(|e| e.to_string())?;
        return Err(message.into());
    }

    let cancel = CancellationToken::new();
    let input = AgentJobRunInput {
        state: ctx.state.clone(),
        target: job.target.clone(),
        prompt: job.prompt.clone(),
        cancel: cancel.clone(),
        timeout,
    };
    let runner = runners.for_target(&job.target);
    // Cancelled rather than dropped at the deadline, so a runner gets to stop
    // what it started (a Claude Code process group) before it returns.
    let deadline = {
        let cancel = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(timeout).await;
            cancel.cancel();
        })
    };
    let answer = runner(input).await;
    deadline.abort();
    let answer = match answer {
        Err(_) if cancel.is_cancelled() => Err(format!(
            "the run took longer than {} minute(s) and was stopped",
            timeout.as_secs().div_ceil(60)
        )),
        answer => answer,
    };
    match answer {
        Ok(output) => {
            // The output is model-composed from material the agent read, and it
            // is stored and shown; a provider error or a leaked env var reaching
            // it would be kept, so it gets the redaction error text gets.
            let output = truncate_output(&redact_secrets(&output), MAX_STORED_OUTPUT_CHARS);
            finish_agent_job_run(&db, run.id, AgentJobRunStatus::Ok, Some(&output), None)
                .await
                .map_err(|e| e.to_string())?;
            prune_agent_job_runs(&db, job.id, MAX_RUNS_KEPT, Utc::now())
                .await
                .map_err(|e| e.to_string())?;
            Ok(JobResult {
                detail: Some(format!("{}: {} chars", job.name, output.chars().count())),
                ..Default::default()
            })
        }
        Err(error) => {
            let message = redact_secrets(&error);
            finish_agent_job_run(&db, run.id, AgentJobRunStatus::Error, None, Some(&message))
                .await
                .map_err(|e| e.to_string())?;
            prune_agent_job_runs(&db, job.id, MAX_RUNS_KEPT, Utc::now())
                .await
                .map_err(|e| e.to_string())?;
            Err(message)
        }
    }
}

/// The user's enabled scheduled jobs, as the scheduler runs them. Each one
/// leases under `agent-job:<id>`.
pub async fn enabled_job_definitions(state: &AppState) -> Result<Vec<JobDefinition>, String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let jobs = list_agent_jobs(db).await.map_err(|e| e.to_string())?;
    let runners = default_runners();
    Ok(jobs
        .into_iter()
        .filter(|job| job.enabled)
        .map(|job| to_job_definition(job, runners.clone(), RUN_TIMEOUT))
        .collect())
}

/// A user's job by its scheduler name (`agent-job:<id>`), a disabled one
/// included, for run now. `None` for a name that isn't one or an unknown id.
pub async fn job_definition_by_scheduler_name(
    state: &AppState,
    name: &str,
) -> Result<Option<JobDefinition>, String> {
    let Some(id) = job_id_from_scheduler_name(name) else {
        return Ok(None);
    };
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let job = get_agent_job(db, id).await.map_err(|e| e.to_string())?;
    Ok(job.map(|job| to_job_definition(job, default_runners(), RUN_TIMEOUT)))
}
