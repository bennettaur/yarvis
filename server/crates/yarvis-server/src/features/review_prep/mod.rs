//! Review prep: PRs waiting on the user, prepared ahead of time.
//! Ported from `sidecar/src/reviewPrep/`.

pub mod archive;
pub mod candidates;
pub mod config;
pub mod deps;
pub mod routes;
pub mod seen;
pub mod service;
pub mod size_tier;
pub mod state;
pub mod summary;
pub mod tools;
pub mod updates;

pub use state::State;

use axum::Router;

use crate::AppState;
use crate::features::jobs::scheduler::JobDefinition;

/// `/api/sidecar/api/review-prep`.
pub fn router() -> Router<AppState> {
    routes::router()
}

pub fn jobs() -> Vec<JobDefinition> {
    vec![archive::review_prep_job(), updates::pr_updates_job()]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::pr::types::PrRef;

    fn assert_send<T: Send>(_: T) {}

    /// Routes, jobs and `tokio::spawn` need these futures to be `Send`.
    #[allow(dead_code)]
    fn futures_are_send(state: AppState, deps: deps::ReviewPrepDeps, pr: PrRef) {
        let now = chrono::Utc::now();
        assert_send(service::prep_review(&state, &pr, &deps));
        assert_send(service::start_backlogged_preps(&state, &deps));
        assert_send(archive::run_review_prep_upkeep(&state, &deps, now));
        let updates = updates::PrUpdateDeps::for_state(&state);
        assert_send(updates::run_pr_update_watch(&state, &updates, now));
    }
}
