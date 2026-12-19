//! Running claimed tasks: the pump that fills free slots, the heartbeat that
//! keeps a task's claim alive and notices a cancel, and the executors that do
//! the work.

use std::time::Duration;

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;
use yarvis_llm::complexity::resolve_complexity_model;

use super::config::get_offload_config;
use super::store::{self, OffloadTask, TaskStatus};
use crate::AppState;
use crate::features::agents::run::{RunSpecialist, run_specialist};
use crate::features::llm::{get_complexity_model_config, provider_context};

/// How often a running task shows it is alive. Well under
/// [`store::STALE_AFTER_SECS`], which is what fails a task whose server died.
const HEARTBEAT: Duration = Duration::from_secs(15);

/// The shipped specialist the Yarvis agent runs a task as.
pub const OFFLOAD_SPECIALIST: &str = "offload-agent";

/// The `assistant` value for the Yarvis agent.
pub const YARVIS_ASSISTANT: &str = "yarvis";

/// Does one task's work and answers with the text to hand back.
#[async_trait]
pub trait Executor: Send + Sync {
    async fn run(
        &self,
        state: &AppState,
        task: &OffloadTask,
        cancel: CancellationToken,
    ) -> Result<String, String>;
}

/// The Yarvis agent: one specialist run on the configured tier's model.
pub struct YarvisExecutor;

#[async_trait]
impl Executor for YarvisExecutor {
    async fn run(
        &self,
        state: &AppState,
        task: &OffloadTask,
        cancel: CancellationToken,
    ) -> Result<String, String> {
        let config = get_offload_config(state).await?;
        let ctx = provider_context(&state.secrets, &state.settings)
            .await
            .map_err(|e| format!("couldn't read the provider settings: {e}"))?;
        let tiers = get_complexity_model_config(&state.settings)
            .await
            .map_err(|e| format!("couldn't read the complexity models: {e}"))?;
        let model = resolve_complexity_model(&ctx, &tiers, config.yarvis_tier)
            .ok_or("no chat model is configured")?;
        let run = run_specialist(
            state,
            RunSpecialist {
                material: task.context.clone(),
                cancel: Some(cancel),
                model: Some(model),
                ..RunSpecialist::new(OFFLOAD_SPECIALIST, task.task.clone())
            },
        )
        .await?;
        Ok(run.text)
    }
}

/// Starts queued tasks in the background, for a caller that shouldn't wait.
pub fn pump_soon(state: &AppState) {
    let state = state.clone();
    tokio::spawn(async move {
        if let Err(e) = pump(&state).await {
            tracing::warn!("[offload] couldn't start queued tasks: {e}");
        }
    });
}

/// Claims queued tasks while there is a free slot and starts each one on
/// this instance. Answers how many it started.
pub async fn pump(state: &AppState) -> Result<usize, String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let config = get_offload_config(state).await?;
    let mut started = 0;
    while let Some(task) = store::claim_next(db, config.max_concurrent, &state.instance.name)
        .await
        .map_err(|e| e.to_string())?
    {
        let timeout = Duration::from_secs(u64::from(config.timeout_minutes) * 60);
        tokio::spawn(run_task(state.clone(), task, timeout));
        started += 1;
    }
    Ok(started)
}

async fn run_task(state: AppState, task: OffloadTask, timeout: Duration) {
    let Ok(db) = state.db.pool().cloned() else {
        return;
    };
    let id = task.id;
    let cancel = CancellationToken::new();
    state.offload.track(id, cancel.clone());
    let heartbeat = tokio::spawn(keep_alive(db.clone(), id, cancel.clone()));

    let work = state.offload.executor.run(&state, &task, cancel.clone());
    let outcome = tokio::select! {
        outcome = work => outcome,
        // An executor that doesn't watch the token still lets go of the slot.
        _ = cancel.cancelled() => Err("cancelled".into()),
        _ = tokio::time::sleep(timeout) => {
            cancel.cancel();
            Err(format!("timed out after {} minutes", timeout.as_secs() / 60))
        }
    };
    heartbeat.abort();
    state.offload.untrack(id);
    if let Err(e) = store::finish(&db, id, outcome).await {
        tracing::error!("[offload] couldn't record how task {id} ended: {e}");
    }
    // Its slot is free for the next task.
    pump_soon(&state);
}

/// Beats until aborted. Stops the task when its row is no longer running,
/// which is how a cancel sent through another instance reaches it.
async fn keep_alive(db: sqlx::PgPool, id: uuid::Uuid, cancel: CancellationToken) {
    loop {
        tokio::time::sleep(HEARTBEAT).await;
        match store::heartbeat(&db, id).await {
            Ok(Some(TaskStatus::Running)) => {}
            Ok(_) => {
                cancel.cancel();
                return;
            }
            Err(e) => tracing::warn!("[offload] heartbeat for task {id} failed: {e}"),
        }
    }
}
