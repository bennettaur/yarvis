//! Runs every due job on a tick, under a database lease per job, so two
//! instances sharing a database never do the same work twice.

use std::borrow::Cow;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures_util::future::BoxFuture;
use serde_json::Value;

use super::schedule::JobSchedule;
use crate::AppState;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JobTrigger {
    Schedule,
    Manual,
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

/// Ticks in its own task and returns at once.
pub fn start(_state: &AppState, _provider: JobProvider) {
    // F0-STUB: jobs::scheduler::start
}
