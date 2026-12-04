//! Ported from `sidecar/src/workspaces/service.ts`.

use crate::AppState;

/// Finishes the issue "Start work" sequences a restart cut off. Returns how many.
pub async fn resume_kick_offs(_state: AppState) -> Result<usize, String> {
    // F0-STUB: workspaces::service::resume_kick_offs
    Ok(0)
}
