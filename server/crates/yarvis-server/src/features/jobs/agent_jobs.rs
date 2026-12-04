//! Ported from `sidecar/src/jobs/agentJobs.ts`.

use crate::AppState;
use crate::features::jobs::scheduler::JobDefinition;

/// The user's enabled scheduled jobs, as the scheduler runs them. Each one
/// leases under `agent-job:<id>`.
pub async fn enabled_job_definitions(_state: &AppState) -> Result<Vec<JobDefinition>, String> {
    // F0-STUB: jobs::agent_jobs::enabled_job_definitions (3E). Empty until
    // then, so the built-in jobs still run on every tick.
    Ok(Vec::new())
}

/// A user's job by its scheduler name (`agent-job:<id>`), a disabled one
/// included, for run now. `None` for a name that isn't one or an unknown id.
pub async fn job_definition_by_scheduler_name(
    _state: &AppState,
    _name: &str,
) -> Result<Option<JobDefinition>, String> {
    // F0-STUB: jobs::agent_jobs::job_definition_by_scheduler_name (3E).
    Ok(None)
}
