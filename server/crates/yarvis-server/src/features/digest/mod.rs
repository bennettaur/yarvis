//! Finding the work that fell off the user's radar, reminding them about it,
//! and gathering what they got done.
//! Ported from `sidecar/src/digest/`.

pub mod dismissals;
mod heads_down_stub;
pub mod service;
pub mod stalled;
pub mod summary;
pub mod tools;

use crate::features::jobs::scheduler::JobDefinition;

pub fn jobs() -> Vec<JobDefinition> {
    vec![stalled::stalled_work_job()]
}
