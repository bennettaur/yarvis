//! What the decision model answered for the uses with a trial mode, mounted
//! under `/api/decision-records`. Settings shows each answer beside what
//! really happened, so the user can judge a use before switching it on.

use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;
use yarvis_db::Timestamp;
use yarvis_llm::decision::DecisionMode;

use super::decide::Judged;
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::QueryPairs;

/// Records older than this aren't reported, and are deleted as new ones come in.
const KEEP_DAYS: i32 = 30;

/// The most records one read returns, newest first. The summary counts all.
const LIST_LIMIT: i64 = 50;

pub fn router() -> Router<AppState> {
    Router::new().route("/", get(list_route))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordedDecision {
    AttentionTriage,
    MemorySave,
    MemoryReplace,
}

impl RecordedDecision {
    fn as_str(self) -> &'static str {
        match self {
            Self::AttentionTriage => "attention-triage",
            Self::MemorySave => "memory-save",
            Self::MemoryReplace => "memory-replace",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        [Self::AttentionTriage, Self::MemorySave, Self::MemoryReplace]
            .into_iter()
            .find(|d| d.as_str() == raw)
    }
}

pub struct NewRecord<'a> {
    pub decision: RecordedDecision,
    pub mode: DecisionMode,
    /// `None` when the model gave no usable answer.
    pub choice: Option<&'a str>,
    /// The model's reason, or why there is no answer.
    pub reason: &'a str,
    pub acted: bool,
    pub elapsed_ms: i32,
    pub attention_item_id: Option<Uuid>,
    pub message_id: Option<Uuid>,
    pub memory_id: Option<Uuid>,
    pub old_memory_id: Option<Uuid>,
    /// Whether the assistant saved a memory itself on the judged turn.
    pub turn_saved: Option<bool>,
}

impl<'a> NewRecord<'a> {
    pub fn new(decision: RecordedDecision, mode: DecisionMode, judged: &'a Judged) -> Self {
        Self {
            decision,
            mode,
            choice: judged.choice(),
            reason: match &judged.answer {
                Ok(answer) => &answer.reason,
                Err(e) => e,
            },
            acted: false,
            elapsed_ms: judged.elapsed_ms,
            attention_item_id: None,
            message_id: None,
            memory_id: None,
            old_memory_id: None,
            turn_saved: None,
        }
    }
}

/// Stores a record. False when the item (in the same mode) or message already
/// has one.
pub async fn insert_record(db: &mut PgConnection, record: NewRecord<'_>) -> sqlx::Result<bool> {
    sqlx::query(
        "DELETE FROM decision_records
         WHERE decision = $1 AND created_at < now() - make_interval(days => $2)",
    )
    .bind(record.decision.as_str())
    .bind(KEEP_DAYS)
    .execute(&mut *db)
    .await?;
    let inserted = sqlx::query(
        "INSERT INTO decision_records
             (decision, mode, choice, reason, acted, elapsed_ms, attention_item_id, message_id,
              memory_id, old_memory_id, turn_saved)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
         ON CONFLICT DO NOTHING",
    )
    .bind(record.decision.as_str())
    .bind(if record.mode == DecisionMode::On {
        "on"
    } else {
        "trial"
    })
    .bind(record.choice)
    .bind(record.reason)
    .bind(record.acted)
    .bind(record.elapsed_ms)
    .bind(record.attention_item_id)
    .bind(record.message_id)
    .bind(record.memory_id)
    .bind(record.old_memory_id)
    .bind(record.turn_saved)
    .execute(&mut *db)
    .await?;
    Ok(inserted.rows_affected() > 0)
}

#[derive(Debug, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
struct DecisionRecord {
    id: Uuid,
    mode: String,
    choice: Option<String>,
    reason: String,
    acted: bool,
    elapsed_ms: i32,
    created_at: Timestamp,
    /// What was judged: the item's title, the message or the new memory.
    subject: Option<String>,
    /// The item's body, or the memory saved or replaced.
    detail: Option<String>,
    /// What really happened, or null when there is nothing to compare.
    outcome: Option<String>,
}

/// How often an answer went with an outcome, over every record kept.
#[derive(Debug, Serialize, sqlx::FromRow)]
struct DecisionTally {
    choice: Option<String>,
    outcome: Option<String>,
    count: i64,
}

#[derive(Debug, Serialize)]
struct DecisionReport {
    tallies: Vec<DecisionTally>,
    records: Vec<DecisionRecord>,
}

/// Every record of one decision with its outcome, as a CTE named `judged`.
/// An item opened within five minutes counts as opened soon: about as long as
/// a notification stays worth acting on.
macro_rules! judged_cte {
    () => {
        "WITH judged AS (
             SELECT r.id, r.mode, r.choice, r.reason, r.acted, r.elapsed_ms, r.created_at,
                    left(coalesce(item.title, message.content, memory.content), 300) AS subject,
                    left(CASE r.decision
                        WHEN 'attention-triage' THEN item.body
                        WHEN 'memory-save' THEN memory.content
                        ELSE old_memory.content
                    END, 300) AS detail,
                    CASE
                        WHEN r.decision = 'attention-triage' THEN CASE item.status
                            WHEN 'pending' THEN 'waiting'
                            WHEN 'dismissed' THEN 'dismissed'
                            WHEN 'resolved' THEN 'settled'
                            WHEN 'read' THEN CASE
                                WHEN item.read_at <= item.created_at + interval '5 minutes'
                                THEN 'opened-soon' ELSE 'opened-later' END
                        END
                        WHEN r.decision = 'memory-save' THEN
                            CASE WHEN r.turn_saved THEN 'saved' ELSE 'not-saved' END
                        WHEN r.old_memory_id IS NULL THEN NULL
                        WHEN r.acted THEN 'replaced'
                        WHEN old_memory.superseded_at IS NOT NULL THEN 'corrected-later'
                        ELSE 'both-kept'
                    END AS outcome
             FROM decision_records r
             LEFT JOIN attention_items item ON item.id = r.attention_item_id
             LEFT JOIN chat_messages message ON message.id = r.message_id
             LEFT JOIN memories memory ON memory.id = r.memory_id
             LEFT JOIN memories old_memory ON old_memory.id = r.old_memory_id
             WHERE r.decision = $1 AND r.created_at > now() - make_interval(days => $2)
         ) "
    };
}

async fn decision_report(db: &PgPool, decision: RecordedDecision) -> sqlx::Result<DecisionReport> {
    let tallies = sqlx::query_as(concat!(
        judged_cte!(),
        "SELECT choice, outcome, count(*) AS count FROM judged
         GROUP BY choice, outcome ORDER BY choice NULLS LAST, count DESC, outcome"
    ))
    .bind(decision.as_str())
    .bind(KEEP_DAYS)
    .fetch_all(db)
    .await?;
    let records = sqlx::query_as(concat!(
        judged_cte!(),
        "SELECT * FROM judged ORDER BY created_at DESC LIMIT $3"
    ))
    .bind(decision.as_str())
    .bind(KEEP_DAYS)
    .bind(LIST_LIMIT)
    .fetch_all(db)
    .await?;
    Ok(DecisionReport { tallies, records })
}

/// `?decision=` names which one.
async fn list_route(
    State(state): State<AppState>,
    query: QueryPairs,
) -> ApiResult<Json<DecisionReport>> {
    let decision = query
        .get("decision")
        .and_then(RecordedDecision::parse)
        .ok_or_else(|| {
            ApiError::bad_request(
                "decision must be attention-triage, memory-save or memory-replace",
            )
        })?;
    Ok(Json(decision_report(state.db.pool()?, decision).await?))
}
