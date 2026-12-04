//! What the server does once it is listening: the work that runs before and
//! after the app's migrations, in the order the sidecar ran it, and how far
//! it has got.

use std::sync::Arc;

use chrono::{DateTime, Utc};
use tokio::sync::watch;

use crate::AppState;
use crate::features::{
    agent_runs, agent_tools, alarms, browser, heads_down, jobs, pr, review_prep, review_workspaces,
    telegram, workspaces,
};

/// How far startup has got. AppState holds one as `readiness`, and
/// `/api/sidecar/health` reports it.
#[derive(Clone)]
pub struct Readiness {
    tx: Arc<watch::Sender<Phase>>,
}

impl Default for Readiness {
    fn default() -> Self {
        Self {
            tx: Arc::new(watch::Sender::new(Phase::Migrating)),
        }
    }
}

impl Readiness {
    pub fn set(&self, phase: Phase) {
        self.tx.send_replace(phase);
    }

    pub fn phase(&self) -> Phase {
        self.tx.borrow().clone()
    }

    /// Wakes on every change, for a caller that waits for `Ready`.
    pub fn subscribe(&self) -> watch::Receiver<Phase> {
        self.tx.subscribe()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    Migrating,
    Ready,
    /// The text is redacted before it is set.
    Error(String),
}

/// Runs on every instance, before the app's migrations.
pub async fn before_migrations(state: &AppState) {
    browser::discovery::write(state).await;
    review_workspaces::agent_context::sweep_context_dirs();
}

/// Runs once the app's migrations are done, in the order the sidecar ran it.
/// `booted_at` is taken before the listener binds, so a sweep can tell a run
/// a crashed process left from one this process started.
pub async fn run(state: AppState, booted_at: DateTime<Utc>) {
    // Every instance.
    workspaces::symlink_scan::register_alerts(&state);
    review_prep::service::watch_prep_dismissals(&state);
    let s = state.clone();
    tokio::spawn(async move {
        log_count(
            "agent-runs",
            agent_runs::service::fail_interrupted_runs(&s, booted_at).await,
        );
        log_count(
            "mutation-testing",
            review_workspaces::mutation_testing::fail_interrupted_runs(&s, booted_at).await,
        );
        log_count(
            "mutation-testing",
            review_workspaces::mutant_copy::sweep(&s).await,
        );
    });
    if !state.instance.background_workers {
        state.readiness.set(Phase::Ready);
        return;
    }
    // Before readiness, so each agent tab is taken back before the frontend
    // can start a fresh session in it.
    workspaces::claude_session::resume_agent_sessions(&state).await;
    state.readiness.set(Phase::Ready);
    if let Err(e) = agent_tools::registry::sync_builtins(&state).await {
        tracing::error!("[agent-tools] couldn't sync the built-in tools: {e}");
    }
    telegram::start(&state);
    jobs::scheduler::start(
        &state,
        Arc::new(|s| Box::pin(async move { jobs::registry::all_jobs_with_agent_jobs(&s).await })),
    );
    workspaces::poller::start(&state);
    heads_down::r#loop::start(&state);
    // Work on a schedule against the shared database runs on one instance
    // only; a second one would race it for each alarm.
    alarms::start_scheduler(&state);
    spawn_logged(
        "kick-offs",
        workspaces::service::resume_kick_offs(state.clone()),
    );
    spawn_logged("guides", pr::guides::sweep_stale_guides(state.clone()));
    spawn_logged(
        "agent-runs",
        agent_runs::service::prune_agent_run_events(state.clone()),
    );
}

fn log_count(scope: &str, result: Result<usize, String>) {
    match result {
        Ok(0) => {}
        Ok(n) => tracing::info!("[{scope}] cleaned up {n} left by the last run"),
        Err(e) => tracing::error!("[{scope}] startup sweep failed: {e}"),
    }
}

fn spawn_logged(
    scope: &'static str,
    sweep: impl std::future::Future<Output = Result<usize, String>> + Send + 'static,
) {
    tokio::spawn(async move { log_count(scope, sweep.await) });
}
