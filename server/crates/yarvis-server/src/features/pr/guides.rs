//! Storage for generated review guides.
//!
//! A guide is worth keeping (it costs an agent run to produce, and a reviewer
//! comes back to a large PR over days), but only while the review is live. The
//! cleanup paths are all driven by things the app already observes, so there
//! is no poller watching pull requests that have a guide: a review action or a
//! merge goes through this service on its way out, a detail load reports a
//! closed PR, and anything neither of those catches ages out of the sweep.
//!
//! Ported from `sidecar/src/pr/guides.ts`.

use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use sqlx::types::Json;
use uuid::Uuid;
use yarvis_db::Timestamp;

use super::graph::GraphSnapshot;
use super::types::PrRef;
use crate::AppState;

/// A guide untouched for this long is assumed abandoned and swept.
pub const GUIDE_TTL_DAYS: i64 = 30;

fn provider_of(pr: &PrRef) -> &'static str {
    match pr {
        PrRef::Github { .. } => "github",
        PrRef::Azure { .. } => "azure",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PrGuideStepKind {
    #[default]
    Walkthrough,
    Data,
    Tests,
}

/// What a flagged problem is about, so the reader can weigh it before opening it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PrGuideFindingKind {
    ErrorHandling,
    StaleComment,
    TestGap,
    BrittleTest,
    Naming,
    Convention,
    Other,
}

/// Something the agent thinks is wrong with the code a step covers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrGuideFinding {
    pub kind: PrGuideFindingKind,
    pub path: String,
    /// Where the problem is; `None` when it is about the file as a whole.
    pub start_line: Option<i64>,
    pub note: String,
}

/// One stop on a guided review: what to look at, and why it comes here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrGuideStep {
    pub path: String,
    /// Right-side line range the step is about; `None` for a whole-file step.
    pub start_line: Option<i64>,
    pub end_line: Option<i64>,
    /// A sentence or two on what this code does and why it is read at this point.
    pub explanation: String,
    /// Longer background, shown only when the reader asks to expand the step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    /// Absent on guides generated before steps carried a kind; read as a walkthrough.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<PrGuideStepKind>,
    /// Further files this step accounts for, beyond `path`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub covers: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub findings: Option<Vec<PrGuideFinding>>,
}

/// A generated reading order for a pull request, stamped with the commit it
/// was generated against. At most one per pull request.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct PrGuide {
    pub id: Uuid,
    pub ref_key: String,
    pub provider: String,
    pub title: Option<String>,
    pub url: Option<String>,
    pub head_sha: String,
    pub steps: Json<Vec<PrGuideStep>>,
    /// `None` on guides generated before the graph was kept, or when the agent recorded none.
    pub graph: Option<Json<GraphSnapshot>>,
    /// How far the reviewer has read; an index into `steps`.
    pub current_step: i32,
    pub created_at: Timestamp,
    /// Bumped on every progress update, so an abandoned guide can be swept.
    pub updated_at: Timestamp,
}

impl PrGuide {
    /// Whether the reviewer has read to the last step.
    pub fn is_finished(&self) -> bool {
        i64::from(self.current_step) >= self.steps.len() as i64 - 1
    }

    /// True when the guide describes a commit the PR has since moved past.
    pub fn is_stale(&self, head_sha: &str) -> bool {
        is_stale(&self.head_sha, head_sha)
    }
}

/// An empty head sha means the provider hasn't reported one; that is not
/// evidence the guide has gone stale, so it is left alone.
pub fn is_stale(guide_head_sha: &str, head_sha: &str) -> bool {
    !head_sha.is_empty() && guide_head_sha != head_sha
}

#[derive(Debug, Clone)]
pub struct SaveGuideInput {
    pub pr_ref: PrRef,
    pub head_sha: String,
    pub steps: Vec<PrGuideStep>,
    pub graph: Option<GraphSnapshot>,
    pub title: Option<String>,
    pub url: Option<String>,
}

pub async fn get_guide(db: &PgPool, pr: &PrRef) -> sqlx::Result<Option<PrGuide>> {
    sqlx::query_as("SELECT * FROM pr_guides WHERE ref_key = $1")
        .bind(pr.key())
        .fetch_optional(db)
        .await
}

/// Writes a PR's guide, replacing any previous one. Regenerating after a push
/// is the common case, and keeping the old guide beside the new one would
/// leave two competing reading orders for the same pull request. A new guide
/// is a new reading order, so progress through the old one is reset.
pub async fn save_guide(db: &PgPool, input: SaveGuideInput) -> sqlx::Result<PrGuide> {
    sqlx::query_as(
        "INSERT INTO pr_guides (ref_key, provider, title, url, head_sha, steps, graph, current_step)
         VALUES ($1, $2, $3, $4, $5, $6, $7, 0)
         ON CONFLICT (ref_key) DO UPDATE SET
           provider = EXCLUDED.provider,
           title = EXCLUDED.title,
           url = EXCLUDED.url,
           head_sha = EXCLUDED.head_sha,
           steps = EXCLUDED.steps,
           graph = EXCLUDED.graph,
           current_step = 0,
           updated_at = now()
         RETURNING *",
    )
    .bind(input.pr_ref.key())
    .bind(provider_of(&input.pr_ref))
    .bind(input.title)
    .bind(input.url)
    .bind(input.head_sha)
    .bind(Json(input.steps))
    .bind(input.graph.map(Json))
    .fetch_one(db)
    .await
}

/// Records how far the reviewer has read. The step is clamped to the guide,
/// so a client that has fallen behind a regeneration can't park progress past
/// the end of a now-shorter guide.
pub async fn set_guide_progress(
    db: &PgPool,
    pr: &PrRef,
    step: i64,
) -> sqlx::Result<Option<PrGuide>> {
    // One statement, so a regeneration landing between a read and the write
    // can't leave progress clamped to the old guide's length.
    sqlx::query_as(
        "UPDATE pr_guides
         SET current_step = GREATEST(0, LEAST($2, jsonb_array_length(steps) - 1)),
             updated_at = now()
         WHERE ref_key = $1
         RETURNING *",
    )
    .bind(pr.key())
    .bind(step.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32)
    .fetch_optional(db)
    .await
}

pub async fn delete_guide(db: &PgPool, pr: &PrRef) -> sqlx::Result<bool> {
    let result = sqlx::query("DELETE FROM pr_guides WHERE ref_key = $1")
        .bind(pr.key())
        .execute(db)
        .await?;
    Ok(result.rows_affected() > 0)
}

/// Every guide, newest activity first. Backs the assistant's "what am I reviewing".
pub async fn list_guides(db: &PgPool, limit: i64) -> sqlx::Result<Vec<PrGuide>> {
    sqlx::query_as("SELECT * FROM pr_guides ORDER BY updated_at DESC LIMIT $1")
        .bind(limit)
        .fetch_all(db)
        .await
}

/// Drops guides nothing has touched in `ttl_days`. The backstop for pull
/// requests closed on the provider's own site, which the app never sees.
/// Returns how many went.
pub async fn sweep_guides_older_than(db: &PgPool, ttl_days: i64) -> sqlx::Result<u64> {
    let result =
        sqlx::query("DELETE FROM pr_guides WHERE updated_at < now() - make_interval(days => $1)")
            .bind(i32::try_from(ttl_days).unwrap_or(i32::MAX))
            .execute(db)
            .await?;
    Ok(result.rows_affected())
}

/// The startup sweep: drops guides untouched for [`GUIDE_TTL_DAYS`]. Returns
/// how many went.
pub async fn sweep_stale_guides(state: AppState) -> Result<usize, String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    sweep_guides_older_than(db, GUIDE_TTL_DAYS)
        .await
        .map(|n| n as usize)
        .map_err(|e| e.to_string())
}

/// Drops a guide once its pull request is done with: merged, closed, or
/// reviewed. Called from the paths that perform those actions, so finishing a
/// review cleans up after itself.
///
/// Failures are swallowed: not clearing a guide is untidy, but it must never
/// be the reason an approval or a merge reports failure to the user.
pub async fn retire_guide(db: &PgPool, pr: &PrRef) {
    if let Err(e) = delete_guide(db, pr).await {
        tracing::error!("[pr] failed to retire guide: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_stale_once_the_pull_request_has_moved_on() {
        assert!(is_stale(&"a".repeat(40), &"b".repeat(40)));
    }

    #[test]
    fn is_fresh_at_the_commit_it_was_generated_against() {
        assert!(!is_stale(&"a".repeat(40), &"a".repeat(40)));
    }

    // An unreported head commit is not evidence the guide has gone stale, and
    // marking it so would put a warning on every guide the check couldn't run for.
    #[test]
    fn does_not_call_a_guide_stale_when_the_head_is_unknown() {
        assert!(!is_stale(&"a".repeat(40), ""));
    }
}
