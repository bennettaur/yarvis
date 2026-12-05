//! Ported from `sidecar/src/pr/guides.ts`.

use sqlx::PgPool;

use super::types::PrRef;
use crate::AppState;

/// Drops the PR's guided review once it has done its job. A failure is
/// logged, never returned: the provider call it follows already went through.
pub async fn retire_guide(db: &PgPool, pr_ref: &PrRef) {
    if let Err(e) = sqlx::query("DELETE FROM pr_guides WHERE ref_key = $1")
        .bind(pr_ref.key())
        .execute(db)
        .await
    {
        tracing::error!("[pr] failed to retire guide: {e}");
    }
}

/// Fails guided reviews a restart left running. Returns how many.
pub async fn sweep_stale_guides(_state: AppState) -> Result<usize, String> {
    // F0-STUB: pr::guides::sweep_stale_guides
    Ok(0)
}
