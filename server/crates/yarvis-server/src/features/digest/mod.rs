//! Finding the work that fell off the user's radar, reminding them about it,
//! and gathering what they got done.

pub mod dismissals;
mod grouping;
pub mod service;
mod sources;
pub mod stalled;
pub mod summary;
pub mod tools;

use std::time::Duration;

use crate::features::jobs::scheduler::JobDefinition;
use crate::features::pr::review_marks::{PROVIDER_FAILURE_TTL, ProviderThrottle};

/// How long a provider's answer stands before it is asked again. The attention
/// bar, the Tasks page and the assistant all read the same list, and every
/// provider rate-limits. Just under the five minutes at which an open bar reloads,
/// so that reload brings news while anything opened in between costs nothing.
/// A refresh the user asks for doesn't wait for it.
const ANSWER_TTL: Duration = Duration::from_secs(4 * 60);

/// How long one read of a provider may hold up the list. The Azure and JIRA
/// clients give up only after minutes of silence, and most GitHub reads never
/// do, so a slow provider is reported like a failed one.
const PROVIDER_TIMEOUT: Duration = Duration::from_secs(15);

/// What JIRA, Azure DevOps and GitHub's label queries last answered, by
/// question and account.
#[derive(Clone)]
pub struct State {
    answers: ProviderThrottle<Vec<service::DanglingItem>>,
    /// A field so a test needn't wait out [`PROVIDER_TIMEOUT`].
    #[doc(hidden)]
    pub provider_timeout: Duration,
}

impl Default for State {
    fn default() -> Self {
        Self {
            answers: ProviderThrottle::new(ANSWER_TTL, PROVIDER_FAILURE_TTL),
            provider_timeout: PROVIDER_TIMEOUT,
        }
    }
}

pub fn jobs() -> Vec<JobDefinition> {
    vec![stalled::stalled_work_job()]
}
