//! Ported from `sidecar/src/reviewPrep/seen.ts`.

use sqlx::PgPool;

/// Records that the user opened a PR's Since last review tab, which lets the
/// `pr-updates` job start another "What's changed" run for it (`updates.rs`).
/// A PR the job doesn't watch has no row, and nothing is written.
pub async fn note_since_review_tab_opened(db: &PgPool, ref_key: &str) -> sqlx::Result<()> {
    sqlx::query("UPDATE pr_update_watches SET tab_opened_at = now() WHERE ref_key = $1")
        .bind(ref_key)
        .execute(db)
        .await?;
    Ok(())
}
