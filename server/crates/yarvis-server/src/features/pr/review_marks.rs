//! Review marks: the head commit the user was looking at when they last
//! reviewed a pull request, so a later look can ask what changed since.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_db::Timestamp;
use yarvis_forge::azure::{AzureDevOpsClient, AzureRef, org_from_org_url};
use yarvis_forge::github::GithubClient;

use super::types::{CommitsSince, PrRef, ViewerReview, is_commit_sha};
use crate::AppState;
use crate::error::ApiError;
use crate::features::azure::{azure_client, azure_credentials};
use crate::features::github::github_client;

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

/// Stores the viewer's provider-side reviews as `provider` marks, one per
/// commit, dated by the latest review of it. Idempotent: the partial unique
/// index turns a re-read of the same reviews into at most a later date.
pub async fn store_provider_marks(
    db: &PgPool,
    pr_ref: &PrRef,
    reviews: &[ViewerReview],
) -> sqlx::Result<()> {
    // One row per commit, the latest review's: a conflict update can't touch
    // a row twice in one statement.
    let mut latest: HashMap<&str, (Timestamp, Option<&str>)> = HashMap::new();
    for review in reviews {
        let Some(at) = Timestamp::parse(&review.submitted_at) else {
            continue;
        };
        if !is_commit_sha(&review.head_sha) {
            continue;
        }
        let merge_base = review
            .merge_base_sha
            .as_deref()
            .filter(|sha| is_commit_sha(sha));
        match latest.get(review.head_sha.as_str()) {
            Some((seen, _)) if seen.0 >= at.0 => {}
            _ => {
                latest.insert(&review.head_sha, (at, merge_base));
            }
        }
    }
    if latest.is_empty() {
        return Ok(());
    }
    let mut heads = Vec::new();
    let mut merge_bases = Vec::new();
    let mut created = Vec::new();
    for (head, (at, merge_base)) in latest {
        heads.push(head.to_string());
        merge_bases.push(merge_base.map(str::to_string));
        created.push(at);
    }
    sqlx::query(
        "INSERT INTO pr_review_marks (ref_key, head_sha, merge_base_sha, source, created_at) \
         SELECT $1, head, merge_base, 'provider', at \
         FROM unnest($2::text[], $3::text[], $4::timestamptz[]) AS r(head, merge_base, at) \
         ON CONFLICT (ref_key, head_sha) WHERE source = 'provider' \
         DO UPDATE SET created_at = greatest(pr_review_marks.created_at, excluded.created_at)",
    )
    .bind(pr_ref.key())
    .bind(&heads)
    .bind(&merge_bases)
    .bind(&created)
    .execute(db)
    .await?;
    Ok(())
}

/// What the marks need from a provider; a trait so tests run without one.
/// Errors are already-redacted messages, only ever logged.
#[async_trait]
pub trait ReviewMarkProvider: Send + Sync {
    /// The viewer's submitted reviews and their commits.
    async fn viewer_reviews(&self, pr_ref: &PrRef) -> Result<Vec<ViewerReview>, String>;
    /// How far `head` has moved on from `sha`.
    async fn commits_since(
        &self,
        pr_ref: &PrRef,
        sha: &str,
        head: &str,
    ) -> Result<CommitsSince, String>;
    /// The PR's current head, for a caller that didn't say which one it has.
    async fn head_sha(&self, pr_ref: &PrRef) -> Result<Option<String>, String>;
}

struct GithubMarks(GithubClient);

#[async_trait]
impl ReviewMarkProvider for GithubMarks {
    async fn viewer_reviews(&self, pr_ref: &PrRef) -> Result<Vec<ViewerReview>, String> {
        let PrRef::Github {
            owner,
            repo,
            number,
        } = pr_ref
        else {
            return Err("not a GitHub pull request".into());
        };
        self.0
            .viewer_reviews(owner, repo, *number)
            .await
            .map_err(|e| e.to_string())
    }

    async fn commits_since(
        &self,
        pr_ref: &PrRef,
        sha: &str,
        head: &str,
    ) -> Result<CommitsSince, String> {
        let PrRef::Github { owner, repo, .. } = pr_ref else {
            return Err("not a GitHub pull request".into());
        };
        self.0
            .commits_since(owner, repo, sha, head)
            .await
            .map_err(|e| e.to_string())
    }

    async fn head_sha(&self, pr_ref: &PrRef) -> Result<Option<String>, String> {
        let PrRef::Github {
            owner,
            repo,
            number,
        } = pr_ref
        else {
            return Err("not a GitHub pull request".into());
        };
        let head = self.0.pr_head(owner, repo, *number).await;
        head.map(|h| Some(h.head_sha)).map_err(|e| e.to_string())
    }
}

struct AzureMarks(AzureDevOpsClient);

pub(crate) fn azure_ref(pr_ref: &PrRef) -> Result<AzureRef, String> {
    match pr_ref {
        PrRef::Azure {
            project,
            repo,
            pr_id,
            ..
        } => Ok(AzureRef {
            project: project.clone(),
            repo: repo.clone(),
            pr_id: *pr_id,
        }),
        PrRef::Github { .. } => Err("not an Azure DevOps pull request".into()),
    }
}

#[async_trait]
impl ReviewMarkProvider for AzureMarks {
    async fn viewer_reviews(&self, pr_ref: &PrRef) -> Result<Vec<ViewerReview>, String> {
        self.0
            .viewer_votes(&azure_ref(pr_ref)?)
            .await
            .map_err(|e| e.to_string())
    }

    async fn commits_since(
        &self,
        pr_ref: &PrRef,
        sha: &str,
        _head: &str,
    ) -> Result<CommitsSince, String> {
        self.0
            .commits_since(&azure_ref(pr_ref)?, sha)
            .await
            .map_err(|e| e.to_string())
    }

    async fn head_sha(&self, pr_ref: &PrRef) -> Result<Option<String>, String> {
        let at = azure_ref(pr_ref)?;
        match self.0.pr_head(&at).await {
            Ok(head) => Ok(Some(head.head_sha)),
            // `pr_head` refuses a fork's PR, so this is the commit Azure last
            // merged, which can trail a push.
            Err(yarvis_forge::azure::ClientError::Response(_)) => {
                self.0.head_sha(&at).await.map_err(|e| e.to_string())
            }
            Err(e) => Err(e.to_string()),
        }
    }
}

/// The real provider for `pr_ref`, or `None` when that provider isn't
/// configured: marks recorded through Yarvis still work then, there is just
/// nothing to read back.
pub async fn review_mark_provider(
    state: &AppState,
    pr_ref: &PrRef,
) -> Option<Arc<dyn ReviewMarkProvider>> {
    match pr_ref {
        PrRef::Github { .. } => match github_client(state).await {
            Ok(Some(client)) => Some(Arc::new(GithubMarks(client))),
            _ => None,
        },
        PrRef::Azure { org, .. } => {
            let (_, org_url) = azure_credentials(state).await.ok()?;
            // A ref from another organization than the configured one has no
            // client here.
            if org_from_org_url(&org_url?) != *org {
                return None;
            }
            match azure_client(state).await {
                Ok(Ok(client)) => Some(Arc::new(AzureMarks(client))),
                _ => None,
            }
        }
    }
}

/// How long a provider read of the viewer's reviews stands before it is asked
/// again.
pub const PROVIDER_SYNC_TTL: Duration = Duration::from_secs(60);

/// How long a failed provider read holds off the next try: short, but not
/// every request.
pub const PROVIDER_FAILURE_TTL: Duration = Duration::from_secs(10);

/// Reads the viewer's provider-side reviews into marks, at most once a TTL
/// per pull request: every open of a PR asks for its last review, and both
/// providers rate-limit. A failure is logged and leaves the marks Yarvis has,
/// since reading back is a refinement rather than something to fail the
/// request over. It holds off for the failure TTL, so a rate-limited provider
/// isn't asked again on every request.
#[derive(Clone)]
pub struct ProviderMarkSync {
    ttl: Duration,
    failure_ttl: Duration,
    /// Ref key → when the next read may go to the provider.
    next_at: Arc<Mutex<HashMap<String, Instant>>>,
}

impl Default for ProviderMarkSync {
    fn default() -> Self {
        Self::new(PROVIDER_SYNC_TTL, PROVIDER_FAILURE_TTL)
    }
}

impl ProviderMarkSync {
    pub fn new(ttl: Duration, failure_ttl: Duration) -> Self {
        Self {
            ttl,
            failure_ttl,
            next_at: Arc::default(),
        }
    }

    pub async fn sync(
        &self,
        db: &PgPool,
        pr_ref: &PrRef,
        provider: Option<&dyn ReviewMarkProvider>,
    ) {
        let Some(provider) = provider else {
            return;
        };
        let key = pr_ref.key();
        {
            let mut next_at = self.next_at.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            if next_at.get(&key).is_some_and(|at| now < *at) {
                return;
            }
            next_at.insert(key.clone(), now + self.ttl);
        }
        let stored = match provider.viewer_reviews(pr_ref).await {
            Ok(reviews) => store_provider_marks(db, pr_ref, &reviews)
                .await
                .map_err(|e| e.to_string()),
            Err(e) => Err(e),
        };
        if let Err(e) = stored {
            self.next_at
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(key.clone(), Instant::now() + self.failure_ttl);
            tracing::warn!(
                "[pr] could not read your reviews of {key}: {}",
                yarvis_llm::error::redact_secrets(&e)
            );
        }
    }
}

/// One key's answer, and until when it stands; a failure shortens that.
type HeldAnswer<T> = (Arc<Mutex<Instant>>, Arc<tokio::sync::OnceCell<Option<T>>>);

/// Memoizes a provider answer per key for the TTL (a failure for the failure
/// TTL), so a page polling the same question asks the provider at most that
/// often. A failure is remembered as `None`, already logged.
#[derive(Clone)]
pub struct ProviderThrottle<T> {
    ttl: Duration,
    failure_ttl: Duration,
    answers: Arc<Mutex<HashMap<String, HeldAnswer<T>>>>,
}

impl<T> Default for ProviderThrottle<T> {
    fn default() -> Self {
        Self::new(PROVIDER_SYNC_TTL, PROVIDER_FAILURE_TTL)
    }
}

impl<T> ProviderThrottle<T> {
    pub fn new(ttl: Duration, failure_ttl: Duration) -> Self {
        Self {
            ttl,
            failure_ttl,
            answers: Arc::default(),
        }
    }

    /// Makes the next [`Self::get`] for `key` ask the provider.
    pub fn forget(&self, key: &str) {
        self.answers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(key);
    }

    pub async fn get<F, Fut>(&self, key: &str, ask: F, context: &str) -> Option<T>
    where
        T: Clone,
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<T, String>>,
    {
        let (until, cell) = {
            let mut answers = self.answers.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            let held = answers
                .get(key)
                .filter(|(until, _)| now < *until.lock().unwrap_or_else(|e| e.into_inner()))
                .cloned();
            match held {
                Some(held) => held,
                None => {
                    answers.retain(|_, (until, _)| {
                        now < *until.lock().unwrap_or_else(|e| e.into_inner())
                    });
                    let fresh: HeldAnswer<T> =
                        (Arc::new(Mutex::new(now + self.ttl)), Arc::default());
                    answers.insert(key.to_string(), fresh.clone());
                    fresh
                }
            }
        };
        cell.get_or_init(|| async {
            match ask().await {
                Ok(value) => Some(value),
                Err(e) => {
                    *until.lock().unwrap_or_else(|e| e.into_inner()) =
                        Instant::now() + self.failure_ttl;
                    tracing::warn!("{context}: {}", yarvis_llm::error::redact_secrets(&e));
                    None
                }
            }
        })
        .await
        .clone()
    }
}

/// The classic page's "how far has the PR moved since your review".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderComparison {
    pub head_sha: Option<String>,
    pub since: Option<CommitsSince>,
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
