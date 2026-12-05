//! Review marks: the head commit the user was looking at when they last
//! reviewed a pull request, so a later look can ask what changed since.
//! Ported from `sidecar/src/pr/reviewMarks.ts`.

use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_db::Timestamp;

use super::types::{PrRef, is_commit_sha};
use crate::error::ApiError;

/// Where an in-app mark came from. Provider marks are read, never recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewMarkSource {
    Review,
    Comment,
    /// "Mark reviewed here" in a review workspace.
    Manual,
}

impl ReviewMarkSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Review => "review",
            Self::Comment => "comment",
            Self::Manual => "manual",
        }
    }
}

/// A mark to record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewMarkInput {
    pub pr_ref: PrRef,
    pub head_sha: String,
    pub base_sha: Option<String>,
    pub merge_base_sha: Option<String>,
    pub source: ReviewMarkSource,
}

/// The commits a review or comment request says the page was showing, so the
/// mark records what the reviewer looked at rather than wherever the
/// provider's head had moved by the time the request landed. Flatten it into
/// a request body. Every field is optional, since an older client sends none.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeenCommits {
    pub head_sha: Option<String>,
    pub base_sha: Option<String>,
    pub merge_base_sha: Option<String>,
}

impl SeenCommits {
    /// Refuses a field that isn't a full commit sha.
    pub fn validate(&self) -> Result<(), ApiError> {
        for sha in [&self.head_sha, &self.base_sha, &self.merge_base_sha]
            .into_iter()
            .flatten()
        {
            if !is_commit_sha(sha) {
                return Err(ApiError::bad_request("expected a full commit sha"));
            }
        }
        Ok(())
    }
}

/// The sha a review route should record: what the page showed, else what the
/// provider used.
pub fn seen_head(claimed: Option<&str>, fallback: Option<&str>) -> Option<String> {
    claimed
        .filter(|sha| is_commit_sha(sha))
        .or(fallback.filter(|sha| is_commit_sha(sha)))
        .map(str::to_string)
}

/// The mark a review or comment route records: at the head the page said it
/// was showing, else at `fallback` (the provider's commit for it). `None` when
/// neither is a commit, so nothing is recorded.
pub fn seen_mark_input(
    pr_ref: &PrRef,
    seen: &SeenCommits,
    fallback: Option<&str>,
    source: ReviewMarkSource,
) -> Option<ReviewMarkInput> {
    let head_sha = seen_head(seen.head_sha.as_deref(), fallback)?;
    // The page's base and merge-base belong to the head it sent, not to the provider's.
    let own = seen.head_sha.as_deref() == Some(head_sha.as_str());
    Some(ReviewMarkInput {
        pr_ref: pr_ref.clone(),
        head_sha,
        base_sha: seen.base_sha.clone().filter(|_| own),
        merge_base_sha: seen.merge_base_sha.clone().filter(|_| own),
        source,
    })
}

/// A `pr_review_marks` row. `source` is `review`, `comment` or `provider`.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct PrReviewMark {
    pub id: Uuid,
    pub ref_key: String,
    pub head_sha: String,
    pub base_sha: Option<String>,
    pub merge_base_sha: Option<String>,
    pub source: String,
    pub created_at: Timestamp,
}

/// The mark as the API shows it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewMarkResponse {
    pub head_sha: String,
    pub base_sha: Option<String>,
    pub merge_base_sha: Option<String>,
    pub source: String,
    pub created_at: Timestamp,
}

impl From<&PrReviewMark> for ReviewMarkResponse {
    fn from(mark: &PrReviewMark) -> Self {
        Self {
            head_sha: mark.head_sha.clone(),
            base_sha: mark.base_sha.clone(),
            merge_base_sha: mark.merge_base_sha.clone(),
            source: mark.source.clone(),
            created_at: mark.created_at,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RecordMarkError {
    #[error("not a commit sha")]
    NotASha,
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

/// Records a mark. A sha that isn't one is refused rather than stored for git
/// to choke on later.
pub async fn record_review_mark(
    db: &PgPool,
    input: &ReviewMarkInput,
) -> Result<PrReviewMark, RecordMarkError> {
    let shas = [
        Some(&input.head_sha),
        input.base_sha.as_ref(),
        input.merge_base_sha.as_ref(),
    ];
    if shas.into_iter().flatten().any(|sha| !is_commit_sha(sha)) {
        return Err(RecordMarkError::NotASha);
    }
    Ok(sqlx::query_as(
        "INSERT INTO pr_review_marks (ref_key, head_sha, base_sha, merge_base_sha, source) \
         VALUES ($1, $2, $3, $4, $5) RETURNING *",
    )
    .bind(input.pr_ref.key())
    .bind(&input.head_sha)
    .bind(&input.base_sha)
    .bind(&input.merge_base_sha)
    .bind(input.source.as_str())
    .fetch_one(db)
    .await?)
}

pub async fn latest_review_mark(db: &PgPool, pr_ref: &PrRef) -> sqlx::Result<Option<PrReviewMark>> {
    sqlx::query_as(
        "SELECT * FROM pr_review_marks WHERE ref_key = $1 ORDER BY created_at DESC LIMIT 1",
    )
    .bind(pr_ref.key())
    .fetch_optional(db)
    .await
}

/// Fills in a merge-base the mark was recorded without, once a checkout has
/// worked it out.
pub async fn set_mark_merge_base(db: &PgPool, id: Uuid, merge_base_sha: &str) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE pr_review_marks SET merge_base_sha = $2 WHERE id = $1 AND merge_base_sha IS NULL",
    )
    .bind(id)
    .bind(merge_base_sha)
    .execute(db)
    .await?;
    Ok(())
}

/// The latest mark of `pr_ref` at `head_sha`, or `None` when no review of that
/// commit is recorded.
pub async fn find_review_mark(
    db: &PgPool,
    pr_ref: &PrRef,
    head_sha: &str,
) -> sqlx::Result<Option<PrReviewMark>> {
    sqlx::query_as(
        "SELECT * FROM pr_review_marks WHERE ref_key = $1 AND head_sha = $2 \
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(pr_ref.key())
    .bind(head_sha)
    .fetch_optional(db)
    .await
}

/// The distinct commits of `pr_ref`'s most recent marks, newest first: what a
/// review clone keeps pinned.
pub async fn recent_mark_shas(
    db: &PgPool,
    pr_ref: &PrRef,
    limit: i64,
) -> sqlx::Result<Vec<String>> {
    let rows: Vec<(String,)> = sqlx::query_as(
        "SELECT head_sha FROM pr_review_marks WHERE ref_key = $1 \
         ORDER BY created_at DESC LIMIT $2",
    )
    .bind(pr_ref.key())
    .bind(limit * 4)
    .fetch_all(db)
    .await?;
    let mut seen = std::collections::HashSet::new();
    Ok(rows
        .into_iter()
        .map(|(sha,)| sha)
        .filter(|sha| seen.insert(sha.clone()))
        .take(limit as usize)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pr() -> PrRef {
        PrRef::Github {
            owner: "o".into(),
            repo: "r".into(),
            number: 1,
        }
    }

    fn sha(c: char) -> String {
        c.to_string().repeat(40)
    }

    fn seen(head: Option<String>) -> SeenCommits {
        SeenCommits {
            head_sha: head,
            base_sha: Some(sha('b')),
            merge_base_sha: Some(sha('c')),
        }
    }

    #[test]
    fn records_the_head_the_page_showed_with_its_base_and_merge_base() {
        let input = seen_mark_input(
            &pr(),
            &seen(Some(sha('a'))),
            Some(&sha('f')),
            ReviewMarkSource::Review,
        )
        .unwrap();
        assert_eq!(input.head_sha, sha('a'));
        assert_eq!(input.base_sha, Some(sha('b')));
        assert_eq!(input.merge_base_sha, Some(sha('c')));
        assert_eq!(input.source, ReviewMarkSource::Review);
    }

    // The page's base and merge-base describe its own head, so they don't
    // travel with the provider's.
    #[test]
    fn falls_back_to_the_providers_commit_without_the_pages_bases() {
        let input = seen_mark_input(
            &pr(),
            &seen(None),
            Some(&sha('f')),
            ReviewMarkSource::Comment,
        )
        .unwrap();
        assert_eq!(input.head_sha, sha('f'));
        assert_eq!(input.base_sha, None);
        assert_eq!(input.merge_base_sha, None);
    }

    #[test]
    fn ignores_a_claimed_head_that_isnt_a_commit() {
        let input = seen_mark_input(
            &pr(),
            &seen(Some("main".into())),
            Some(&sha('f')),
            ReviewMarkSource::Review,
        )
        .unwrap();
        assert_eq!(input.head_sha, sha('f'));
    }

    #[test]
    fn records_nothing_when_neither_is_a_commit() {
        assert_eq!(
            seen_mark_input(&pr(), &seen(None), Some("nope"), ReviewMarkSource::Review),
            None
        );
        assert_eq!(
            seen_mark_input(&pr(), &seen(None), None, ReviewMarkSource::Review),
            None
        );
    }

    #[test]
    fn refuses_a_seen_field_that_isnt_a_full_sha() {
        let mut bad = seen(Some(sha('a')));
        bad.base_sha = Some("abc".into());
        assert!(bad.validate().is_err());
        assert!(seen(Some(sha('a'))).validate().is_ok());
    }
}
