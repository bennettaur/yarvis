// F0-STUB: stands in for what the digest reads from heads-down mode until
// `heads_down` is ported. Replace each item with the one it names and delete
// this file.

use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_db::Timestamp;

use crate::AppState;

#[derive(Debug, sqlx::FromRow)]
pub struct OpenQuestion {
    pub id: Uuid,
    pub approval: bool,
    pub stream_id: Option<Uuid>,
    pub question: String,
    pub created_at: Timestamp,
}

/// `heads_down::service::list_questions` with its default options. A real
/// query rather than a panic, because every dangling-work read goes through it.
pub async fn open_questions(db: &PgPool) -> sqlx::Result<Vec<OpenQuestion>> {
    sqlx::query_as(
        "SELECT id, kind = 'approval' AS approval, stream_id, question, created_at
         FROM heads_down_questions
         WHERE status = 'open' AND answered_by IS DISTINCT FROM 'decision-model'
         ORDER BY created_at DESC LIMIT 100",
    )
    .fetch_all(db)
    .await
}

/// `heads_down::config::get_heads_down_config` and `is_within_working_hours`.
pub async fn within_working_hours(_state: &AppState, _now: DateTime<Utc>) -> Result<bool, String> {
    unimplemented!("heads_down: get_heads_down_config, is_within_working_hours")
}
