//! What the server does once it is listening: the work that runs before and
//! after the app's migrations, and how far it has got.

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use tokio::sync::{Notify, watch};
use yarvis_llm::error::redact_secrets;

use crate::AppState;
use crate::features::llm::secret_or_env;
use crate::features::{
    agent_runs, agent_tools, agents, alarms, heads_down, jobs, keep_awake, pr, review_prep,
    review_workspaces, telegram, voice, workspaces,
};

/// How far startup has got. AppState holds one as `readiness`, and
/// `/api/sidecar/health` reports it.
#[derive(Clone)]
pub struct Readiness {
    tx: Arc<watch::Sender<Phase>>,
    /// When the process started, for `uptimeMs`.
    started: Instant,
    /// Wakes startup to run the app's migrations again after they failed.
    retry: Arc<Notify>,
}

impl Default for Readiness {
    fn default() -> Self {
        Self {
            tx: Arc::new(watch::Sender::new(Phase::Migrating)),
            started: Instant::now(),
            retry: Arc::new(Notify::new()),
        }
    }
}

impl Readiness {
    pub fn set(&self, phase: Phase) {
        self.tx.send_replace(phase);
    }

    /// Startup failed. `/api/sidecar/health` shows the message, so it is
    /// redacted here: a Postgres error often echoes the connection string,
    /// password included.
    pub fn fail(&self, message: &str) {
        self.set(Phase::Error(redact_secrets(message)));
    }

    pub fn uptime(&self) -> Duration {
        self.started.elapsed()
    }

    pub fn phase(&self) -> Phase {
        self.tx.borrow().clone()
    }

    /// Wakes on every change, for a caller that waits for `Ready`.
    pub fn subscribe(&self) -> watch::Receiver<Phase> {
        self.tx.subscribe()
    }

    /// Asks startup to run the app's migrations again, and reports
    /// `Migrating` until it has. False unless startup failed, so a retry can't
    /// start a second run beside one in progress.
    pub fn request_retry(&self) -> bool {
        let failed = self.tx.send_if_modified(|phase| {
            if matches!(phase, Phase::Error(_)) {
                *phase = Phase::Migrating;
                true
            } else {
                false
            }
        });
        if failed {
            self.retry.notify_one();
        }
        failed
    }

    /// Resolves once a client asks for a retry with [`Self::request_retry`].
    pub async fn retry_requested(&self) {
        self.retry.notified().await;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    Migrating,
    Ready,
    /// The text is redacted before it is set.
    Error(String),
}

impl Phase {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Migrating => "migrating",
            Self::Ready => "ready",
            Self::Error(_) => "error",
        }
    }
}

/// The service name `/api/sidecar/health` reports. Clients show it and nothing
/// checks it.
const SERVICE_NAME: &str = "yarvis-sidecar";

/// How long `/api/db/health` waits for Postgres before calling it unreachable.
const PING_TIMEOUT: Duration = Duration::from_secs(3);

/// `/api/sidecar/health`, `/api/sidecar/api/status`,
/// `/api/sidecar/api/db/health` and `/api/sidecar/api/startup/retry`, by
/// their full paths. Behind the same guard as every feature route, so each
/// needs a device token with `read` (`chat` for the retry).
pub fn router(state: &AppState) -> Router<AppState> {
    Router::new()
        .route("/api/sidecar/health", get(health_route))
        .route("/api/sidecar/api/status", get(status_route))
        .route("/api/sidecar/api/db/health", get(db_health_route))
        .route("/api/sidecar/api/startup/retry", post(retry_route))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::features::scopes::native_guard,
        ))
}

/// `ready` is false while the app's migrations run or after they failed, so
/// clients can hold a loading screen until the API is usable.
async fn health_route(State(state): State<AppState>) -> Json<Value> {
    let phase = state.readiness.phase();
    let mut body = json!({
        "status": "ok",
        "service": SERVICE_NAME,
        "uptimeMs": state.readiness.uptime().as_millis() as u64,
        "ready": phase == Phase::Ready,
        "phase": phase.as_str(),
    });
    if let Phase::Error(message) = &phase {
        // Redacted when set too; this keeps a caller of `set` honest.
        body["error"] = json!(redact_secrets(message));
    }
    Json(body)
}

/// The loading screen's Retry: runs the app's migrations again after they
/// failed, without restarting the server. 409 when startup hasn't failed.
async fn retry_route(State(state): State<AppState>) -> Response {
    if state.readiness.request_retry() {
        StatusCode::ACCEPTED.into_response()
    } else {
        crate::error::ApiError::conflict("startup hasn't failed").into_response()
    }
}

async fn status_route(State(state): State<AppState>) -> Json<Value> {
    Json(status(&state, |var| std::env::var(var).ok()).await)
}

/// `/api/status`'s body. Which built-in providers have a key comes from the
/// secrets store, else `env`.
pub async fn status(state: &AppState, env: impl Fn(&str) -> Option<String>) -> Value {
    let root = state.secrets.read_root_async().await.unwrap_or_else(|e| {
        tracing::warn!("[status] couldn't read the secrets store: {e}");
        Value::Null
    });
    let has = |key, var| secret_or_env(&root, key, var, &env).is_some();
    json!({
        "service": SERVICE_NAME,
        // The server can't start without one.
        "databaseConfigured": true,
        "providers": {
            "anthropic": has("anthropic_api_key", "ANTHROPIC_API_KEY"),
            "gemini": has("gemini_api_key", "GEMINI_API_KEY"),
            "cerebras": has("cerebras_api_key", "CEREBRAS_API_KEY"),
            "huggingface": has("huggingface_api_key", "HUGGINGFACE_API_KEY"),
        },
    })
}

async fn db_health_route(State(state): State<AppState>) -> Json<Value> {
    Json(json!({ "configured": true, "reachable": ping(&state).await }))
}

/// False until the app's tables are migrated, since nothing can use the
/// database before then.
async fn ping(state: &AppState) -> bool {
    let Ok(pool) = state.db.pool() else {
        return false;
    };
    let query = sqlx::query("SELECT 1").execute(pool);
    matches!(tokio::time::timeout(PING_TIMEOUT, query).await, Ok(Ok(_)))
}

/// Runs on every instance, before the app's migrations. The browser
/// discovery file comes first, written by `main` once the session listener
/// binds, since it names that listener's port.
pub fn before_migrations() {
    review_workspaces::agent_context::sweep_context_dirs();
}

/// Runs once the app's migrations are done.
/// `booted_at` is taken before the listener binds, so a sweep can tell a run
/// a crashed process left from one this process started.
pub async fn run(state: AppState, booted_at: DateTime<Utc>) {
    // Every instance.
    tokio::spawn(async {
        use review_workspaces::agent_context::{SECOND_SWEEP_AFTER, sweep_context_dirs};
        tokio::time::sleep(SECOND_SWEEP_AFTER).await;
        let _ = tokio::task::spawn_blocking(sweep_context_dirs).await;
    });
    if let Some(base) = state.settings.path().parent() {
        log_count(
            "factory",
            Ok::<_, String>(crate::pty::sweep_stale_gh_sockets(base)),
        );
    }
    workspaces::symlink_scan::register_alerts(&state);
    review_prep::service::watch_prep_dismissals(&state);
    let s = state.clone();
    tokio::spawn(async move {
        log_count(
            "agent-runs",
            agent_runs::service::fail_interrupted_runs(&s, &s.instance.name, booted_at).await,
        );
        review_workspaces::kickoff::resume_second_opinions(&s).await;
        log_count(
            "mutation-testing",
            review_workspaces::mutation_testing::fail_interrupted_runs(&s, booted_at).await,
        );
        log_count(
            "claim-proof",
            review_workspaces::claim_proof::fail_interrupted_proofs(&s, booted_at).await,
        );
        log_count(
            "mutation-testing",
            review_workspaces::mutant_copy::sweep(&s).await,
        );
        log_count(
            "session-review",
            review_workspaces::service::sweep_drafts(&s).await,
        );
    });
    if !state.instance.background_workers {
        state.readiness.set(Phase::Ready);
        return;
    }
    match workspaces::service::session_side::refresh_mcp_configs(&state).await {
        Ok(0) => {}
        Ok(n) => {
            tracing::info!("[workspaces] brought {n} workspaces' .mcp.json up to date")
        }
        Err(e) => tracing::error!("[workspaces] couldn't refresh the workspaces' .mcp.json: {e}"),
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
    keep_awake::start(&state);
    voice::autostart::start(&state);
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
    spawn_logged(
        "decision-records",
        agents::decision_records::prune_decision_records(state.clone()),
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
