use super::review_marks::{ProviderComparison, ProviderMarkSync, ProviderThrottle};

/// Single-flight sets for conflict fixes, check fixes and guided reviews, and provider marks.
#[derive(Clone, Default)]
pub struct State {
    pub guides_in_flight: super::guide_run::GuidesInFlight,
    /// The one provider-review sync every route shares, so the classic page
    /// and a review workspace don't each ask.
    pub provider_marks: ProviderMarkSync,
    /// The classic page's "how far has the PR moved since your review".
    pub provider_comparisons: ProviderThrottle<ProviderComparison>,
}
