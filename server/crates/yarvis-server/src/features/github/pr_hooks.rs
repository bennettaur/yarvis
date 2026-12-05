//! What the GitHub and Azure review routes do to the rest of the PR review
//! machinery once a provider call has gone through: retire the guided review
//! and record where the reviewer looked.

use serde::Deserialize;
use sqlx::PgPool;
use yarvis_forge::types::pr::{PrRef, is_commit_sha};

use crate::AppState;
use crate::error::ApiError;

/// The sidecar's `refKey`: the same string the frontend derives for a PR.
pub fn ref_key(pr: &PrRef) -> String {
    match pr {
        PrRef::Github {
            owner,
            repo,
            number,
        } => format!("gh:{owner}/{repo}/{number}"),
        PrRef::Azure {
            org,
            project,
            repo,
            pr_id,
        } => format!("az:{org}/{project}/{repo}/{pr_id}"),
    }
}

/// Drops the PR's guided review once it has done its job. A failure is
/// logged, never returned: the provider call it follows already went through.
pub async fn retire_guide(db: &PgPool, pr: &PrRef) {
    if let Err(e) = sqlx::query("DELETE FROM pr_guides WHERE ref_key = $1")
        .bind(ref_key(pr))
        .execute(db)
        .await
    {
        tracing::error!("[pr] failed to retire guide: {e}");
    }
}

/// The commits a review or comment request says the page was showing. Every
/// field is optional, since an older client sends none.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeenCommits {
    pub head_sha: Option<String>,
    pub base_sha: Option<String>,
    pub merge_base_sha: Option<String>,
}

impl SeenCommits {
    /// Refuses a field that isn't a full commit sha, as the sidecar's schema did.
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeenSource {
    Review,
    Comment,
}

/// Records where the user reviewed: the head the page said it was showing,
/// else `provider_sha`, the commit the provider attached the review to.
/// Never fails, since the review it follows is already posted.
pub async fn record_seen(
    _state: &AppState,
    _pr: &PrRef,
    _seen: &SeenCommits,
    _provider_sha: Option<&str>,
    _source: SeenSource,
) {
    // F0-STUB: review marks. `pr::review_marks::seen_mark_input` and
    // `review_workspaces::review_marks::mark_reviewed` have no Rust yet.
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ref_keys_match_the_frontends() {
        let gh = PrRef::Github {
            owner: "o".into(),
            repo: "r".into(),
            number: 7,
        };
        let az = PrRef::Azure {
            org: "acme".into(),
            project: "p".into(),
            repo: "r".into(),
            pr_id: 3,
        };
        assert_eq!(ref_key(&gh), "gh:o/r/7");
        assert_eq!(ref_key(&az), "az:acme/p/r/3");
    }
}
