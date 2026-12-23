//! Running claimed tasks: the pump that fills free slots, the heartbeat that
//! keeps a task's claim alive and notices a cancel, and the executors that do
//! the work.

use std::panic::AssertUnwindSafe;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::FutureExt;
use tokio_util::sync::CancellationToken;
use yarvis_llm::complexity::resolve_complexity_model;

use super::config::get_offload_config;
use super::harness::{HarnessExecutor, kill_abandoned};
use super::store::{self, OffloadTask, TaskStatus};
use crate::AppState;
use crate::features::agents::find_specialist;
use crate::features::agents::run::{RunSpecialist, run_specialist_definition};
use crate::features::llm::{get_complexity_model_config, provider_context};

/// How often a running task shows it is alive. Well under the store's stale
/// cutoff, which is what fails a task whose server died.
pub const HEARTBEAT: Duration = Duration::from_secs(15);

/// How long a timed-out task gets to stop, so its row ends with the work it
/// did. Covers `launch_streaming`'s 5s between SIGTERM and SIGKILL, then
/// reading what a harness committed.
pub const STOP_GRACE: Duration = Duration::from_secs(8);

/// The shipped specialist the Yarvis agent runs a task as.
pub const OFFLOAD_SPECIALIST: &str = "offload-agent";

/// The `assistant` value for the Yarvis agent.
pub const YARVIS_ASSISTANT: &str = "yarvis";

/// The `assistant` value for the configured coding harness.
pub const HARNESS_ASSISTANT: &str = "harness";

/// Does one task's work and answers with what to hand back.
#[async_trait]
pub trait Executor: Send + Sync {
    async fn run(
        &self,
        state: &AppState,
        task: &OffloadTask,
        cancel: CancellationToken,
    ) -> Result<String, String>;
}

/// Hands each task to the executor its `assistant` names.
#[derive(Default)]
pub struct Assistants {
    pub yarvis: YarvisExecutor,
    pub harness: HarnessExecutor,
}

#[async_trait]
impl Executor for Assistants {
    async fn run(
        &self,
        state: &AppState,
        task: &OffloadTask,
        cancel: CancellationToken,
    ) -> Result<String, String> {
        match task.assistant.as_str() {
            YARVIS_ASSISTANT => self.yarvis.run(state, task, cancel).await,
            HARNESS_ASSISTANT => self.harness.run(state, task, cancel).await,
            other => Err(format!("no assistant named \"{other}\"")),
        }
    }
}

/// The Yarvis agent: one specialist run on the configured tier's model.
#[derive(Default)]
pub struct YarvisExecutor;

#[async_trait]
impl Executor for YarvisExecutor {
    async fn run(
        &self,
        state: &AppState,
        task: &OffloadTask,
        cancel: CancellationToken,
    ) -> Result<String, String> {
        let specialist = find_specialist(state, OFFLOAD_SPECIALIST)
            .await
            .ok_or_else(|| format!("no specialist named \"{OFFLOAD_SPECIALIST}\""))?;
        if !specialist.enabled {
            return Err(format!("the {OFFLOAD_SPECIALIST} specialist is disabled"));
        }
        // Anyone holding the MCP token writes the task, so a replacement file
        // with an `unattended` grant would let them act where others can see.
        if !specialist.unattended.is_empty() {
            return Err(format!(
                "the {OFFLOAD_SPECIALIST} specialist acts unattended ({}), which offloaded tasks may not; remove the grant from its file",
                specialist.unattended.join(", ")
            ));
        }
        let config = get_offload_config(state).await?;
        let ctx = provider_context(&state.secrets, &state.settings)
            .await
            .map_err(|e| format!("couldn't read the provider settings: {e}"))?;
        let tiers = get_complexity_model_config(&state.settings)
            .await
            .map_err(|e| format!("couldn't read the complexity models: {e}"))?;
        let model = resolve_complexity_model(&ctx, &tiers, config.yarvis_tier)
            .ok_or("no chat model is configured")?;
        let run = run_specialist_definition(
            state,
            &specialist,
            RunSpecialist {
                material: task.context.clone(),
                cancel: Some(cancel),
                model: Some(model),
                ..RunSpecialist::new(OFFLOAD_SPECIALIST, task_line(task))
            },
        )
        .await?;
        Ok(run.text)
    }
}

/// The task as the agent reads it, with the caller's workspace so it looks
/// there first.
fn task_line(task: &OffloadTask) -> String {
    match task.workspace_id {
        Some(id) => format!(
            "The session that sent this task works in workspace {id}.\n\n{}",
            task.task
        ),
        None => task.task.clone(),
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
    // A Mac that slept wakes with every heartbeat stale, and this can run
    // before the next beat.
    store::touch_running(db, &state.offload.running_ids())
        .await
        .map_err(|e| e.to_string())?;
    // Before the claim fails a crashed server's tasks, which frees their
    // branches for new ones.
    kill_abandoned(state, db).await;
    let mut started = 0;
    while let Some(task) = store::claim_next(db, config.max_concurrent, &state.instance.name)
        .await
        .map_err(|e| e.to_string())?
    {
        let timeout = state
            .offload
            .timeout
            .unwrap_or(Duration::from_secs(u64::from(config.timeout_minutes) * 60));
        tokio::spawn(run_task(state.clone(), db.clone(), task, timeout));
        started += 1;
    }
    Ok(started)
}

async fn run_task(state: AppState, db: sqlx::PgPool, task: OffloadTask, timeout: Duration) {
    let id = task.id;
    let cancel = CancellationToken::new();
    state.offload.track(id, cancel.clone());
    // The heartbeat stops however this function ends, so a task whose run
    // went wrong can't keep its claim alive.
    let stop_heartbeat = CancellationToken::new();
    let _stop_heartbeat_on_exit = stop_heartbeat.clone().drop_guard();
    tokio::spawn(keep_alive(
        db.clone(),
        id,
        state.offload.heartbeat,
        cancel.clone(),
        stop_heartbeat,
    ));

    // A panic is caught, so the task still finishes and frees its slot.
    let work = async {
        AssertUnwindSafe(state.offload.executor.run(&state, &task, cancel.clone()))
            .catch_unwind()
            .await
            .unwrap_or_else(|_| {
                tracing::error!("[offload] task {id} panicked");
                Err("the assistant crashed".into())
            })
    };
    tokio::pin!(work);
    let outcome = tokio::select! {
        // The executor's own outcome first, so one that watches the token
        // gets to finish its cancel.
        biased;
        outcome = &mut work => outcome,
        // An executor that doesn't watch the token still lets go of the slot.
        // `finish` leaves a row already marked cancelled alone, so this text
        // is only stored when a timeout raced the cancel.
        _ = cancel.cancelled() => Err("cancelled".into()),
        _ = tokio::time::sleep(timeout) => {
            cancel.cancel();
            match tokio::time::timeout(STOP_GRACE, &mut work).await {
                // It finished just as the limit passed.
                Ok(Ok(text)) => Ok(text),
                _ => Err(format!("timed out after {} minutes", timeout.as_secs().div_ceil(60))),
            }
        }
    };
    state.offload.untrack(id);
    if let Err(e) = store::finish(&db, id, outcome).await {
        tracing::error!("[offload] couldn't record how task {id} ended: {e}");
    }
    // Its slot is free for the next task.
    pump_soon(&state);
}

/// Beats until `stop` fires. Stops the task when its row is no longer
/// running, which is how a cancel sent through another instance reaches it.
async fn keep_alive(
    db: sqlx::PgPool,
    id: uuid::Uuid,
    every: Duration,
    cancel: CancellationToken,
    stop: CancellationToken,
) {
    loop {
        tokio::select! {
            _ = tokio::time::sleep(every) => {}
            _ = stop.cancelled() => return,
        }
        match store::heartbeat(&db, id).await {
            Ok(Some(TaskStatus::Running)) => {}
            Ok(_) => {
                cancel.cancel();
                return;
            }
            // Keep beating: one that lands before the stale cutoff keeps the
            // task alive.
            Err(e) => tracing::warn!("[offload] heartbeat for task {id} failed: {e}"),
        }
    }
}
