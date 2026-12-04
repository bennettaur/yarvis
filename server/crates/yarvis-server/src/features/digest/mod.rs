//! The stalled-work digest.
//! Ported from `sidecar/src/digest/`.

pub mod tools;

use crate::features::jobs::scheduler::JobDefinition;

pub fn jobs() -> Vec<JobDefinition> {
    Vec::new()
}
