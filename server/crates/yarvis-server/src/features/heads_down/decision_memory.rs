//! Saves the user's answers to a pass's questions as decision memories. An
//! answer takes effect without this, so an embeddings provider that is down
//! only delays the memory: `decision_due_at` on the question keeps it owed
//! until it is saved, across restarts.

use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::service::HeadsDownQuestion;
use crate::AppState;
use crate::features::memory::MemoryKind;
use crate::features::memory::decisions::{DecisionDetail, decision_content, decision_query};
use crate::features::memory::embedder::choose_embedder;
use crate::features::memory::store::{MemoryStore, MemoryWrite};

/// Saves every answer whose memory is due, stopping at the first failure. That
/// one comes due again later, and the loop calls this each time it looks.
pub async fn save_due_decisions(state: &AppState) {
    let Ok(db) = state.db.pool() else { return };
    loop {
        let question = match claim_due_decision(db).await {
            Ok(Some(question)) => question,
            Ok(None) => return,
            Err(e) => {
                tracing::error!("[heads-down] reading answers to remember failed: {e}");
                return;
            }
        };
        if let Err(e) = save_decision(state, db, &question).await {
            tracing::warn!("[heads-down] remembering an answer failed, will retry: {e}");
            return;
        }
    }
}

/// The oldest answer due a save. Claiming one puts its next try 10 minutes
/// out, so nothing else saves it meanwhile, and a crash or failure retries it.
async fn claim_due_decision(db: &PgPool) -> sqlx::Result<Option<HeadsDownQuestion>> {
    sqlx::query_as(
        "UPDATE heads_down_questions SET decision_due_at = now() + interval '10 minutes'
         WHERE id = (
             SELECT id FROM heads_down_questions WHERE decision_due_at <= now()
             ORDER BY decision_due_at LIMIT 1 FOR UPDATE SKIP LOCKED)
         RETURNING *",
    )
    .fetch_optional(db)
    .await
}

async fn save_decision(
    state: &AppState,
    db: &PgPool,
    question: &HeadsDownQuestion,
) -> Result<(), String> {
    // A try that died after the insert left the memory behind, and a second
    // copy would count as another precedent.
    let saved: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM memories WHERE kind = 'decision'
           AND source_ref->>'type' = 'heads-down-question' AND source_ref->>'questionId' = $1",
    )
    .bind(question.id.to_string())
    .fetch_optional(db)
    .await
    .map_err(|e| e.to_string())?;
    let memory_id = match saved {
        Some(id) => id,
        None => add_decision(state, db, question).await?,
    };
    // Dated by the answer: the newest precedent wins, and this may be saved
    // after a later answer was.
    sqlx::query(
        "WITH dated AS (UPDATE memories SET created_at = $3 WHERE id = $2)
         UPDATE heads_down_questions SET decision_due_at = NULL WHERE id = $1",
    )
    .bind(question.id)
    .bind(memory_id)
    .bind(question.answered_at)
    .execute(db)
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

async fn add_decision(
    state: &AppState,
    db: &PgPool,
    question: &HeadsDownQuestion,
) -> Result<Uuid, String> {
    let detail = DecisionDetail {
        situation: question.situation.clone().unwrap_or_default(),
        question: question.question.clone(),
        choice: question.choice.clone().unwrap_or_default(),
        answer: question.answer.clone(),
        action: question.action.clone(),
    };
    let Value::Object(metadata) = json!({ "decision": detail }) else {
        unreachable!()
    };
    let embedder = choose_embedder(state).await.map_err(|e| e.to_string())?;
    let record = MemoryStore::new(db.clone())
        .add(
            &embedder,
            &decision_content(&detail),
            MemoryWrite {
                kind: Some(MemoryKind::Decision),
                source_ref: Some(
                    json!({ "type": "heads-down-question", "questionId": question.id }),
                ),
                metadata: Some(metadata),
                search_text: Some(decision_query(&detail.situation, &detail.question)),
                valid_from: question.answered_at.map(|t| t.0),
                ..MemoryWrite::default()
            },
        )
        .await
        .map_err(|e| e.to_string())?;
    Ok(record.id)
}
