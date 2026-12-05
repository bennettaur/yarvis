//! Review marks as a review workspace uses them: the last review of a PR and
//! the commit it was at, kept alive in the review clone.
//! Ported from `sidecar/src/reviewWorkspaces/reviewMarks.ts`.

use serde::Serialize;
use uuid::Uuid;

use super::git::ReviewGitOptions;
use super::service::{
    PR_READY, ReviewDeps, ReviewResult, ReviewWorkspaceError, get_review_pr, keep_reviewed_commit,
    ref_dom_key, require_ready_pr, review_clone_path, review_deps, safe_message,
};
use super::since_review::{ensure_commit, pin_reviewed_commit};
use crate::AppState;
use crate::features::pr::review_marks::{
    PrReviewMark, RecordMarkError, ReviewMarkInput, ReviewMarkResponse, ReviewMarkSource,
    latest_review_mark, record_review_mark,
};
use crate::features::pr::types::PrRef;

/// Pins `sha` in the PR repo's review clone, when there is one: a mark made
/// from the classic page is still worth keeping alive for the next review
/// workspace. `None` when there is no clone; false when the commit can't be
/// had.
async fn pin_in_clone(
    state: &AppState,
    pr_ref: &PrRef,
    sha: &str,
    deps: &dyn ReviewDeps,
) -> ReviewResult<Option<bool>> {
    let clone_path = review_clone_path(state.workspaces.root(), pr_ref)?;
    if !clone_path.join(".git").exists() {
        return Ok(None);
    }
    let runners = deps.git(&ReviewGitOptions {
        credentials: deps.credentials_for(pr_ref).await,
        ..ReviewGitOptions::default()
    });
    Ok(Some(
        keep_reviewed_commit(state, &runners, &clone_path, pr_ref, sha).await?,
    ))
}

/// Records a mark for a review or comment that has already gone through, and
/// pins its commit in the background. Never fails: the review is posted
/// whatever happens here, so a failure is logged rather than reported as the
/// review failing.
pub async fn mark_reviewed(state: &AppState, input: ReviewMarkInput) -> Option<PrReviewMark> {
    let recorded = match state.db.pool() {
        Ok(db) => record_review_mark(db, &input).await,
        Err(e) => {
            tracing::warn!("[review-workspaces] could not record the review mark: {e}");
            return None;
        }
    };
    let mark = match recorded {
        Ok(mark) => mark,
        Err(e) => {
            tracing::warn!(
                "[review-workspaces] could not record the review mark: {}",
                safe_message(&e)
            );
            return None;
        }
    };
    let state = state.clone();
    tokio::spawn(async move {
        let deps = review_deps(&state);
        if let Err(e) = pin_in_clone(&state, &input.pr_ref, &input.head_sha, deps.as_ref()).await {
            tracing::warn!(
                "[review-workspaces] could not keep the reviewed commit: {}",
                safe_message(&e)
            );
        }
    });
    Some(mark)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LastReview {
    pub mark: Option<ReviewMarkResponse>,
    /// The review clone has the mark's commit (fetching it if it had to; the
    /// next refresh pins it); `None` before the PR is cloned.
    pub sha_exists: Option<bool>,
    /// The commit the checkout is at.
    pub head_sha: Option<String>,
    /// The mark is at the checkout's head: nothing to see since.
    pub up_to_date: bool,
}

/// The PR's latest mark, with the viewer's reviews on the provider read in
/// first (at most once a minute).
pub async fn latest_mark(
    state: &AppState,
    pr_ref: &PrRef,
    deps: &dyn ReviewDeps,
) -> ReviewResult<Option<PrReviewMark>> {
    let db = state.db.pool()?;
    let provider = deps.mark_provider(pr_ref).await;
    state
        .pr
        .provider_marks
        .sync(db, pr_ref, provider.as_deref())
        .await;
    Ok(latest_review_mark(db, pr_ref).await?)
}

pub async fn review_last_review(
    state: &AppState,
    workspace_id: Uuid,
    pr_id: Uuid,
    deps: &dyn ReviewDeps,
) -> ReviewResult<LastReview> {
    let pr = get_review_pr(state.db.pool()?, workspace_id, pr_id).await?;
    let Some(mark) = latest_mark(state, &pr.pr_ref, deps).await? else {
        return Ok(LastReview {
            mark: None,
            sha_exists: None,
            head_sha: pr.head_sha,
            up_to_date: false,
        });
    };
    // A read: fetches the commit if it must, without the clone lock, and
    // leaves pinning it to the refresh or the mark that records it.
    let sha_exists = if pr.status == PR_READY {
        let runners = deps.git(&ReviewGitOptions {
            credentials: deps.credentials_for(&pr.pr_ref).await,
            ..ReviewGitOptions::default()
        });
        let clone_path = review_clone_path(state.workspaces.root(), &pr.pr_ref)?;
        Some(ensure_commit(&runners, &clone_path, &mark.head_sha).await?)
    } else {
        None
    };
    Ok(LastReview {
        up_to_date: pr.head_sha.as_deref() == Some(mark.head_sha.as_str()),
        mark: Some(ReviewMarkResponse::from(&mark)),
        sha_exists,
        head_sha: pr.head_sha,
    })
}

/// "Mark reviewed here": a manual mark at the commit the checkout is at.
pub async fn mark_review_pr_here(
    state: &AppState,
    workspace_id: Uuid,
    pr_id: Uuid,
    deps: &dyn ReviewDeps,
) -> ReviewResult<ReviewMarkResponse> {
    let ready = require_ready_pr(state, workspace_id, pr_id, deps).await?;
    let input = ReviewMarkInput {
        pr_ref: ready.pr.pr_ref.clone(),
        head_sha: ready.head_sha.clone(),
        base_sha: ready.pr.base_sha.clone(),
        merge_base_sha: Some(ready.merge_base_sha.clone()),
        source: ReviewMarkSource::Manual,
    };
    let mark = match record_review_mark(state.db.pool()?, &input).await {
        Ok(mark) => mark,
        Err(RecordMarkError::NotASha) => {
            return Err(ReviewWorkspaceError::bad_request("not a commit sha"));
        }
        Err(RecordMarkError::Db(e)) => return Err(e.into()),
    };
    {
        let _guard = state
            .review_workspaces
            .clone_lock
            .lock(&ready.clone_path.to_string_lossy())
            .await;
        pin_reviewed_commit(
            &ready.runners,
            &ready.clone_path,
            &ref_dom_key(&ready.pr.pr_ref),
            &ready.head_sha,
        )
        .await?;
    }
    Ok(ReviewMarkResponse::from(&mark))
}
