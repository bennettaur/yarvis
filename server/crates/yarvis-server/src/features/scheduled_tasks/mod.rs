//! Prompts the chat agent schedules for itself, run later as turns in their chat.
//! Ported from `sidecar/src/scheduledTasks/`.

pub mod job;
pub mod message;
pub mod service;
pub mod tools;

use crate::features::jobs::scheduler::JobDefinition;

pub fn jobs() -> Vec<JobDefinition> {
    vec![job::scheduled_tasks_job(job::default_turn_runner())]
}
