use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use super::review_marks::{
    ProviderComparison, ProviderMarkSync, ProviderThrottle, ReviewMarkProvider,
};

/// Single-flight sets for conflict fixes, check fixes and guided reviews, and provider marks.
#[derive(Clone, Default)]
pub struct State {
    pub guides_in_flight: super::guide_run::GuidesInFlight,
    /// PRs whose conflicts are being handed to an agent.
    pub conflicts_in_flight: PrInFlight,
    /// PRs whose failing checks are being handed to an agent.
    pub checks_in_flight: PrInFlight,
    /// The one provider-review sync every route shares, so the classic page
    /// and a review workspace don't each ask.
    pub provider_marks: ProviderMarkSync,
    /// The classic page's "how far has the PR moved since your review".
    pub provider_comparisons: ProviderThrottle<ProviderComparison>,
    /// Replaces the guide agent the routes run, for tests.
    pub run_tour: Option<super::guide_run::RunTour>,
    /// Replaces the provider `/review-mark` reads reviews back from, for tests.
    pub mark_provider: Option<MarkProviderFor>,
}

/// The review-mark provider for a PR; see [`State::mark_provider`].
pub type MarkProviderFor =
    Arc<dyn Fn(&super::types::PrRef) -> Option<Arc<dyn ReviewMarkProvider>> + Send + Sync>;

/// PRs one kind of hand-off is already under way for, keyed by `PrRef::key`.
#[derive(Clone, Default)]
pub struct PrInFlight(Arc<Mutex<HashSet<String>>>);

/// One PR's place in a [`PrInFlight`] set, given back when dropped.
pub struct PrInFlightClaim {
    set: PrInFlight,
    key: String,
}

impl Drop for PrInFlightClaim {
    fn drop(&mut self) {
        self.set
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.key);
    }
}

impl PrInFlight {
    /// Claims `pr`, or `None` when it is already claimed.
    pub fn claim(&self, pr: &super::types::PrRef) -> Option<PrInFlightClaim> {
        let key = pr.key();
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.clone())
            .then(|| PrInFlightClaim {
                set: self.clone(),
                key,
            })
    }
}
