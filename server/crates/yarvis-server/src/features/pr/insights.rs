//! Storage for answers to questions asked about specific lines of a review.
//!
//! Unlike guides these are not cleaned up when a review ends. An insight is a
//! note about why code is the way it is, and its value outlasts the pull
//! request that prompted it: it is the sort of thing the assistant should
//! still be able to find weeks later when the same code comes up again.
//!
//! Ported from `sidecar/src/pr/insights.ts`.

use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_db::Timestamp;

use super::guides::ref_key;
use super::types::PrRef;

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct PrInsight {
    pub id: Uuid,
    pub ref_key: String,
    pub provider: String,
    pub path: String,
    pub start_line: i32,
    pub end_line: i32,
    pub head_sha: String,
    pub question: String,
    pub answer: String,
    /// When the insight was shared with the pull request's author.
    pub posted_at: Option<Timestamp>,
    pub created_at: Timestamp,
}

#[derive(Debug, Clone)]
pub struct SaveInsightInput {
    pub pr_ref: PrRef,
    pub path: String,
    pub start_line: i32,
    pub end_line: i32,
    pub head_sha: String,
    pub question: String,
    pub answer: String,
}

pub async fn save_insight(db: &PgPool, input: SaveInsightInput) -> sqlx::Result<PrInsight> {
    let provider = match input.pr_ref {
        PrRef::Github { .. } => "github",
        PrRef::Azure { .. } => "azure",
    };
    sqlx::query_as(
        "INSERT INTO pr_insights (ref_key, provider, path, start_line, end_line, head_sha, question, answer)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8) RETURNING *",
    )
    .bind(ref_key(&input.pr_ref))
    .bind(provider)
    .bind(input.path)
    .bind(input.start_line)
    .bind(input.end_line)
    .bind(input.head_sha)
    .bind(input.question)
    .bind(input.answer)
    .fetch_one(db)
    .await
}

/// Every insight on a pull request, newest first.
pub async fn list_insights(db: &PgPool, pr: &PrRef) -> sqlx::Result<Vec<PrInsight>> {
    sqlx::query_as("SELECT * FROM pr_insights WHERE ref_key = $1 ORDER BY created_at DESC")
        .bind(ref_key(pr))
        .fetch_all(db)
        .await
}

/// Finds insights whose question, answer, or path mentions `query`.
///
/// A plain case-insensitive substring match rather than the pgvector search
/// the memory store uses: these are looked up by the thing the user remembers
/// about them (a file name, a function name, a phrase from their own
/// question), and an exact match on that is both cheaper and more predictable
/// than the nearest embedding. Escapes the LIKE wildcards so a path containing
/// `_` matches literally instead of as "any character".
pub async fn search_insights(db: &PgPool, query: &str, limit: i64) -> sqlx::Result<Vec<PrInsight>> {
    let mut term = String::with_capacity(query.len() + 2);
    term.push('%');
    for c in query.chars() {
        if matches!(c, '\\' | '%' | '_') {
            term.push('\\');
        }
        term.push(c);
    }
    term.push('%');
    sqlx::query_as(
        "SELECT * FROM pr_insights
         WHERE question ILIKE $1 OR answer ILIKE $1 OR path ILIKE $1
         ORDER BY created_at DESC LIMIT $2",
    )
    .bind(term)
    .bind(limit)
    .fetch_all(db)
    .await
}

pub async fn get_insight(db: &PgPool, id: Uuid) -> sqlx::Result<Option<PrInsight>> {
    sqlx::query_as("SELECT * FROM pr_insights WHERE id = $1")
        .bind(id)
        .fetch_optional(db)
        .await
}

pub async fn delete_insight(db: &PgPool, id: Uuid) -> sqlx::Result<bool> {
    let result = sqlx::query("DELETE FROM pr_insights WHERE id = $1")
        .bind(id)
        .execute(db)
        .await?;
    Ok(result.rows_affected() > 0)
}

/// Stamps an insight as having been shared with the pull request's author.
/// Only ever set: an insight can't be un-posted, because the comment it
/// produced is on the provider and clearing the stamp here would just lose
/// track of it.
pub async fn mark_insight_posted(db: &PgPool, id: Uuid) -> sqlx::Result<Option<PrInsight>> {
    sqlx::query_as("UPDATE pr_insights SET posted_at = now() WHERE id = $1 RETURNING *")
        .bind(id)
        .fetch_optional(db)
        .await
}
