/// Single-flight sets for conflict fixes, check fixes and guided reviews, and provider marks.
#[derive(Clone, Default)]
pub struct State {
    pub guides_in_flight: super::guide_run::GuidesInFlight,
}
