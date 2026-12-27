//! Every job the scheduler knows: the ones that ship as code, then the
//! user's own, which are rows.

use super::agent_jobs;
use super::scheduler::JobDefinition;
use crate::AppState;

/// The built-in jobs. A tick runs the `JobLane::Memory` ones in this order:
/// GitHub review sync goes first so its reviews are in the event log before
/// consolidation reads it, and the Claude Code session digest goes before the
/// rollup that folds it in.
pub fn all_jobs() -> Vec<JobDefinition> {
    use crate::features::*;
    [
        jobs::github_review_sync::jobs(),
        revert_investigation::jobs(),
        factory::jobs(),
        offload::jobs(),
        jobs::cc_sessions::jobs(),
        jobs::consolidate::jobs(),
        scheduled_tasks::jobs(),
        review_prep::jobs(),
        verification_reports::jobs(),
        digest::jobs(),
        workspaces::disk::jobs(),
        workspaces::env_file::jobs(),
        browser::history::jobs(),
        agents::decision_records::jobs(),
    ]
    .concat()
}

/// A built-in job by name.
pub fn find_job(name: &str) -> Option<JobDefinition> {
    all_jobs().into_iter().find(|job| job.name == name)
}

/// The built-in jobs, then the user's enabled jobs. Read per tick so a job
/// saved in the panel runs on the next one.
pub async fn all_jobs_with_agent_jobs(state: &AppState) -> Vec<JobDefinition> {
    let agent_jobs = agent_jobs::enabled_job_definitions(state)
        .await
        .unwrap_or_else(|e| {
            tracing::error!("[jobs] couldn't load the scheduled agent jobs: {e}");
            Vec::new()
        });
    [
        all_jobs(),
        crate::features::factory::instance_jobs(state),
        agent_jobs,
    ]
    .concat()
}

/// A job by name, a user's job by its id included.
///
/// A disabled user job resolves here even though a tick leaves it out: run
/// now is the user asking for this one run, which is how a job gets tried
/// before it goes on a schedule.
pub async fn find_any_job(state: &AppState, name: &str) -> Option<JobDefinition> {
    if let Some(job) = find_job(name) {
        return Some(job);
    }
    agent_jobs::job_definition_by_scheduler_name(state, name)
        .await
        .unwrap_or_else(|e| {
            tracing::error!("[jobs] couldn't look up {name}: {e}");
            None
        })
}
