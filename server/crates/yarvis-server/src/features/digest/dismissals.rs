//! Suggestions the user has turned down, so "not that one" sticks. A table
//! rather than a memory because the suggester filters on an exact key.
//! Ported from `sidecar/src/digest/dismissals.ts`.

use std::collections::HashSet;

use serde_json::json;
use sqlx::PgPool;
use yarvis_db::Timestamp;

use crate::features::events::{EventType, NewEvent, emit_event};

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Dismissal {
    pub ref_key: String,
    pub reason: Option<String>,
    pub expires_at: Option<Timestamp>,
}

/// Records a dismissal, replacing any earlier one for the same thing. `None`
/// for `expires_at` dismisses it indefinitely.
pub async fn record_dismissal(
    db: &PgPool,
    ref_key: &str,
    reason: Option<&str>,
    expires_at: Option<Timestamp>,
) -> sqlx::Result<Dismissal> {
    let row: Dismissal = sqlx::query_as(
        "INSERT INTO suggestion_dismissals (ref_key, reason, expires_at) VALUES ($1, $2, $3)
         ON CONFLICT (ref_key) DO UPDATE
           SET reason = EXCLUDED.reason, expires_at = EXCLUDED.expires_at, created_at = now()
         RETURNING ref_key, reason, expires_at",
    )
    .bind(ref_key)
    .bind(reason)
    .bind(expires_at)
    .fetch_one(db)
    .await?;
    emit_event(
        db,
        NewEvent {
            source: Some("digest"),
            payload: Some(json!({ "refKey": ref_key, "reason": reason })),
            ..NewEvent::new(EventType::SuggestionDismissed)
        },
    )
    .await;
    Ok(row)
}

/// Keys with a dismissal still in force.
pub async fn dismissed_keys(db: &PgPool) -> sqlx::Result<HashSet<String>> {
    let keys: Vec<String> = sqlx::query_scalar(
        "SELECT ref_key FROM suggestion_dismissals WHERE expires_at IS NULL OR expires_at > now()",
    )
    .fetch_all(db)
    .await?;
    Ok(keys.into_iter().collect())
}

/// Lifts a dismissal, so the thing can be suggested again.
pub async fn clear_dismissal(db: &PgPool, ref_key: &str) -> sqlx::Result<bool> {
    let done = sqlx::query("DELETE FROM suggestion_dismissals WHERE ref_key = $1")
        .bind(ref_key)
        .execute(db)
        .await?;
    Ok(done.rows_affected() > 0)
}
