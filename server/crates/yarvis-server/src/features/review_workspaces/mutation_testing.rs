//! Ported from `sidecar/src/reviewWorkspaces/mutationTesting.ts`.

use chrono::{DateTime, Utc};

use crate::AppState;

/// Marks runs a crashed process left running as failed. Returns how many.
pub async fn fail_interrupted_runs(
    _state: &AppState,
    _booted_at: DateTime<Utc>,
) -> Result<usize, String> {
    // F0-STUB: review_workspaces::mutation_testing::fail_interrupted_runs
    Ok(0)
}
