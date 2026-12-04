//! Prompts the chat agent schedules for itself, run later as turns in their chat.
//! Ported from `sidecar/src/scheduledTasks/`.

pub mod message;
pub mod tools;

use crate::features::jobs::scheduler::JobDefinition;

pub fn jobs() -> Vec<JobDefinition> {
    Vec::new()
}
