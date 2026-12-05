//! The classic PR page's `GET /review-mark`, served under `/api/pr`. Ported
//! from `sidecar/src/pr/routes.ts`; merged into `pr::routes::router`.

use std::sync::Arc;

use axum::extract::State as AxumState;
use axum::routing::get;
use axum::{Extension, Json, Router};
use serde_json::{Value, json};

use super::routes::parse_pr_ref;
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::QueryPairs;
use crate::features::pr::review_marks::{
    ProviderComparison, ReviewMarkProvider, ReviewMarkResponse, latest_review_mark,
    review_mark_provider,
};
use crate::features::pr::types::{CommitsSince, PrRef, is_commit_sha};

pub fn router() -> Router<AppState> {
    Router::new().route("/review-mark", get(review_mark_route))
}

/// The PR ref the classic page puts in its query: `provider=azure` with
/// `org`, `project`, `repo` and `prId`, or GitHub's `owner`, `repo` and `number`.
fn ref_from_query(query: &QueryPairs) -> ApiResult<PrRef> {
    let number = |key: &str| {
        query
            .get(key)
            .and_then(|n| n.parse::<i64>().ok())
            .map_or(Value::Null, Value::from)
    };
    let value = if query.get("provider") == Some("azure") {
        json!({
            "provider": "azure",
            "org": query.get("org"),
            "project": query.get("project"),
            "repo": query.get("repo"),
            "prId": number("prId"),
        })
    } else {
        json!({
            "provider": "github",
            "owner": query.get("owner"),
            "repo": query.get("repo"),
            "number": number("number"),
        })
    };
    parse_pr_ref(&value)
}

/// A test layers an `Extension` of this over the router to fake the provider.
pub type MarkProviderOverride = Arc<dyn ReviewMarkProvider>;

/// The user's last review of a pull request, recorded through Yarvis or read
/// back from the provider, and how far the PR has moved on since, for the
/// classic page's "new commits since your review" note. `head` is the head the
/// page has loaded; without it the provider is asked. `since` is null when the
/// provider couldn't say.
async fn review_mark_route(
    AxumState(state): AxumState<AppState>,
    over: Option<Extension<MarkProviderOverride>>,
    query: QueryPairs,
) -> ApiResult<Json<Value>> {
    let pr_ref = ref_from_query(&query)?;
    let head = query.get("head").map(str::to_string);
    if head.as_deref().is_some_and(|h| !is_commit_sha(h)) {
        return Err(ApiError::bad_request("head must be a full commit sha"));
    }
    let provider = match over {
        Some(Extension(provider)) => Some(provider),
        None => review_mark_provider(&state, &pr_ref).await,
    };
    let db = state.db.pool()?;
    state
        .pr
        .provider_marks
        .sync(db, &pr_ref, provider.as_deref())
        .await;
    let Some(mark) = latest_review_mark(db, &pr_ref).await? else {
        return Ok(Json(
            json!({ "mark": null, "headSha": head, "since": null }),
        ));
    };

    let mark_head = mark.head_sha.clone();
    let at_mark = move |sha: Option<&str>| {
        (sha == Some(mark_head.as_str())).then_some(CommitsSince {
            exists: true,
            commits: Some(0),
            rewritten: false,
        })
    };
    let response = ReviewMarkResponse::from(&mark);
    let Some(provider) = provider.filter(|_| head.as_deref() != Some(mark.head_sha.as_str()))
    else {
        return Ok(Json(json!({
            "mark": response,
            "headSha": head,
            "since": at_mark(head.as_deref()),
        })));
    };
    // Throttled like the sync above: the page asks again on every poll.
    let key = format!(
        "{}:{}:{}",
        pr_ref.key(),
        mark.head_sha,
        head.as_deref().unwrap_or("-")
    );
    let compared = state
        .pr
        .provider_comparisons
        .get(
            &key,
            || async {
                let head_sha = match &head {
                    Some(head) => Some(head.clone()),
                    None => provider.head_sha(&pr_ref).await?,
                };
                let since = match (at_mark(head_sha.as_deref()), &head_sha) {
                    (Some(since), _) => Some(since),
                    (None, Some(sha)) => {
                        Some(provider.commits_since(&pr_ref, &mark.head_sha, sha).await?)
                    }
                    (None, None) => None,
                };
                Ok(ProviderComparison { head_sha, since })
            },
            "could not compare against the last review",
        )
        .await;
    let (head_sha, since) = match compared {
        Some(c) => (c.head_sha.or(head), c.since),
        None => (head, None),
    };
    Ok(Json(json!({
        "mark": response,
        "headSha": head_sha,
        "since": since,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_send<T: Send>(_: T) {}

    /// The route runs on a multi-threaded runtime, so its future must be Send.
    #[allow(dead_code)]
    fn route_is_send(state: AppState, query: QueryPairs) {
        assert_send(review_mark_route(AxumState(state), None, query));
    }
}
