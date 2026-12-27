//! Offloading: a Claude Code session hands Yarvis a task through the MCP
//! endpoint's `offload_*` tools, so the work runs on a model the user picked
//! (often a local one) instead of using up the session's context. Tasks wait
//! in one queue for the whole database and run at most
//! `offload.maxConcurrent` at once. `docs/features/mcp.md` describes it for
//! users.

pub mod config;
pub mod harness;
pub mod routes;
pub mod runner;
pub mod store;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use futures_util::FutureExt;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use self::runner::{Assistants, Executor};
use crate::AppState;
use crate::features::jobs::schedule::JobSchedule;
use crate::features::jobs::scheduler::{JobDefinition, JobLane, JobResult};

/// `/api/sidecar/api/offload`.
pub fn router() -> Router<AppState> {
    routes::router()
}

/// The tasks this instance is running, and what runs them.
#[derive(Clone)]
pub struct State {
    running: Arc<Mutex<HashMap<Uuid, CancellationToken>>>,
    pub executor: Arc<dyn Executor>,
    heartbeat: Duration,
    /// Replaces `offload.timeoutMinutes` when set.
    timeout: Option<Duration>,
}

impl Default for State {
    fn default() -> Self {
        Self::with_executor(Arc::new(Assistants::default()))
    }
}

impl State {
    /// For tests, which stand in for the model.
    pub fn with_executor(executor: Arc<dyn Executor>) -> Self {
        Self {
            running: Arc::default(),
            executor,
            heartbeat: runner::HEARTBEAT,
            timeout: None,
        }
    }

    /// For tests, which can't wait out a real heartbeat or a timeout of
    /// at least a minute.
    pub fn with_timings(self, heartbeat: Duration, timeout: Duration) -> Self {
        Self {
            heartbeat,
            timeout: Some(timeout),
            ..self
        }
    }

    fn running(&self) -> std::sync::MutexGuard<'_, HashMap<Uuid, CancellationToken>> {
        self.running.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn track(&self, id: Uuid, token: CancellationToken) {
        self.running().insert(id, token);
    }

    fn untrack(&self, id: Uuid) {
        self.running().remove(&id);
    }

    /// The tasks this instance is running.
    fn running_ids(&self) -> Vec<Uuid> {
        self.running().keys().copied().collect()
    }

    /// Stops a task this instance runs. One another instance runs stops at
    /// that instance's next heartbeat, when it sees the row was cancelled.
    pub fn cancel_local(&self, id: Uuid) {
        if let Some(token) = self.running().get(&id) {
            token.cancel();
        }
    }
}

/// Every minute: fail tasks whose server died, and start queued ones. Queueing
/// a task and finishing one also start the next straight away, so this mostly
/// catches a server that stopped mid-task.
pub fn jobs() -> Vec<JobDefinition> {
    vec![JobDefinition {
        name: "offload".into(),
        description: "Every minute, fail offloaded tasks whose server stopped, start queued ones when there is room, and remove finished ones older than a week.".into(),
        schedule: JobSchedule::Interval(Duration::from_secs(60)),
        run: Arc::new(|ctx| {
            async move {
                let db = ctx.state.db.pool().map_err(|e| e.to_string())?;
                // Prune even when starting tasks failed, so one bad tick
                // doesn't hold old rows back.
                let pumped = runner::pump(&ctx.state).await;
                let pruned = store::prune_finished(db).await.map_err(|e| e.to_string())?;
                let started = pumped?;
                Ok(JobResult {
                    cursor: None,
                    skipped: started == 0 && pruned == 0,
                    detail: (started > 0 || pruned > 0)
                        .then(|| format!("started {started}, removed {pruned} old")),
                })
            }
            .boxed()
        }),
        lease: None,
        lane: JobLane::Independent,
    }]
}
