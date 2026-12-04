//! Ported from `sidecar/src/pr/guides.ts`.

use crate::AppState;

/// Fails guided reviews a restart left running. Returns how many.
pub async fn sweep_stale_guides(_state: AppState) -> Result<usize, String> {
    // F0-STUB: pr::guides::sweep_stale_guides
    Ok(0)
}
