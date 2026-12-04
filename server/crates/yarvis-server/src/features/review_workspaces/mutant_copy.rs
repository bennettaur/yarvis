//! Ported from `sidecar/src/reviewWorkspaces/mutantCopy.ts`.

use crate::AppState;

/// Removes mutant copies no run is using. Returns how many.
pub async fn sweep(_state: &AppState) -> Result<usize, String> {
    // F0-STUB: review_workspaces::mutant_copy::sweep
    Ok(0)
}
