use std::sync::Arc;

use tokio::sync::Semaphore;
use yarvis_agent_cli::AgentRunEvent;

use crate::features::lib::run_registry::{RunRegistry, RunRegistryOptions};

/// Most processes fan-out runs may have going at once, across every run. Each
/// is a few hundred MB, and a big PR's report would otherwise start one per
/// reading group for each of eight sections at once. Twelve lets every default
/// section of a PR with one reading group start straight away.
pub const MAX_FAN_OUT_PROCESSES: usize = 12;

/// Live runs and their followers, and the cap on processes running at once.
#[derive(Clone)]
pub struct State {
    /// This process's runs in flight.
    pub registry: RunRegistry<AgentRunEvent>,
    /// What a fan-out run's processes wait on. Tokio's semaphore hands a freed
    /// permit to the longest waiter, and a waiter that gives up leaves the queue.
    pub slots: Arc<Semaphore>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            registry: RunRegistry::new(RunRegistryOptions {
                history_cap: 500,
                follower_queue_cap: 2_000,
                keep_finished: std::time::Duration::ZERO,
                one_run_per_key: false,
            }),
            slots: Arc::new(Semaphore::new(MAX_FAN_OUT_PROCESSES)),
        }
    }
}
