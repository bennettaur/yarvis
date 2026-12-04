//! Ported from `sidecar/src/agentRuns/service.ts`.

use chrono::{DateTime, Utc};

use crate::AppState;

/// Marks runs a crashed process left running as failed. Returns how many.
pub async fn fail_interrupted_runs(
    _state: &AppState,
    _booted_at: DateTime<Utc>,
) -> Result<usize, String> {
    // F0-STUB: agent_runs::service::fail_interrupted_runs
    Ok(0)
}

/// Drops the stored events of old runs. Returns how many runs it pruned.
pub async fn prune_agent_run_events(_state: AppState) -> Result<usize, String> {
    // F0-STUB: agent_runs::service::prune_agent_run_events
    Ok(0)
}
