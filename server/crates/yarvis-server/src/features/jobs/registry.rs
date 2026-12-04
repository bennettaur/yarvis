//! Ported from `sidecar/src/jobs/registry.ts`.

use super::scheduler::JobDefinition;
use crate::AppState;

/// The built-in jobs, in the order a tick runs them. GitHub review sync goes
/// first so its reviews are in the event log before consolidation reads it,
/// and the Claude Code session digest goes before the rollup that folds it in.
pub fn all_jobs() -> Vec<JobDefinition> {
    use crate::features::*;
    [
        jobs::github_review_sync::jobs(),
        revert_investigation::jobs(),
        jobs::cc_sessions::jobs(),
        jobs::consolidate::jobs(),
        scheduled_tasks::jobs(),
        review_prep::jobs(),
        digest::jobs(),
    ]
    .concat()
}

/// The built-in jobs, then the user's enabled jobs.
pub async fn all_jobs_with_agent_jobs(_state: &AppState) -> Vec<JobDefinition> {
    unimplemented!("jobs: all_jobs_with_agent_jobs")
}

/// A job by name, including a disabled user job, for "run now".
pub async fn find_any_job(_state: &AppState, _name: &str) -> Option<JobDefinition> {
    unimplemented!("jobs: find_any_job")
}
