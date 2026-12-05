//! The classic page's `GET /pr/review-mark`, ported from the "GET
//! /review-mark" tests in `sidecar/src/pr/reviewMarks.test.ts`.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::{Extension, Router};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use yarvis_server::features::pr::review_marks::ReviewMarkProvider;
use yarvis_server::features::pr::types::{CommitsSince, PrRef, ViewerReview};
use yarvis_server::features::review_workspaces::pr_review_mark::{self, MarkProviderOverride};

use crate::common::features::Api;

fn sha(c: char) -> String {
    c.to_string().repeat(40)
}

/// The provider the route reads: one review at `sha('1')`, the head at `sha('2')`.
struct Fake {
    reviews_fail: bool,
    compare_fails: bool,
    compared: AtomicUsize,
}

impl Fake {
    fn new() -> Self {
        Self {
            reviews_fail: false,
            compare_fails: false,
            compared: AtomicUsize::new(0),
        }
    }
}

#[async_trait]
impl ReviewMarkProvider for Fake {
    async fn viewer_reviews(&self, _pr_ref: &PrRef) -> Result<Vec<ViewerReview>, String> {
        if self.reviews_fail {
            return Err("rate limited".into());
        }
        Ok(vec![ViewerReview {
            head_sha: sha('1'),
            merge_base_sha: None,
            submitted_at: "2026-01-01T00:00:00Z".into(),
        }])
    }

    async fn commits_since(
        &self,
        _pr_ref: &PrRef,
        _sha: &str,
        _head: &str,
    ) -> Result<CommitsSince, String> {
        self.compared.fetch_add(1, Ordering::SeqCst);
        if self.compare_fails {
            return Err("rate limited".into());
        }
        Ok(CommitsSince {
            exists: true,
            commits: Some(2),
            rewritten: false,
        })
    }

    async fn head_sha(&self, _pr_ref: &PrRef) -> Result<Option<String>, String> {
        Ok((!self.reviews_fail).then(|| sha('2')))
    }
}

async fn query(api: &Api, provider: &Arc<Fake>, extra: &str) -> (StatusCode, Value) {
    let over: MarkProviderOverride = provider.clone();
    let routes = Router::new()
        .nest("/pr", pr_review_mark::router().layer(Extension(over)))
        .with_state(api.state.clone());
    let request = Request::builder()
        .uri(format!(
            "/pr/review-mark?provider=github&owner=o&repo=r&number=1{extra}"
        ))
        .body(Body::empty())
        .unwrap();
    let response = routes.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn reads_reviews_made_on_the_provider_and_says_how_far_the_pr_has_moved() {
    let api = Api::new().await;
    let fake = Arc::new(Fake::new());
    let (status, body) = query(&api, &fake, &format!("&head={}", sha('2'))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["mark"]["headSha"], sha('1'));
    assert_eq!(body["mark"]["source"], "provider");
    assert_eq!(body["headSha"], sha('2'));
    assert_eq!(body["since"]["commits"], 2);
}

#[tokio::test]
async fn is_up_to_date_when_the_head_is_the_reviewed_commit() {
    let api = Api::new().await;
    let fake = Arc::new(Fake::new());
    let (_, body) = query(&api, &fake, &format!("&head={}", sha('1'))).await;
    assert_eq!(body["since"]["commits"], 0);
    assert_eq!(body["since"]["exists"], true);
}

#[tokio::test]
async fn answers_with_no_mark_and_a_failing_provider_doesnt_fail_it() {
    let api = Api::new().await;
    let fake = Arc::new(Fake {
        reviews_fail: true,
        ..Fake::new()
    });
    let (status, body) = query(&api, &fake, "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({ "mark": null, "headSha": null, "since": null })
    );
}

#[tokio::test]
async fn refuses_a_head_that_isnt_a_sha() {
    let api = Api::new().await;
    let fake = Arc::new(Fake::new());
    assert_eq!(
        query(&api, &fake, "&head=main").await.0,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn asks_the_provider_how_far_the_pr_moved_at_most_once_a_ttl_failures_included() {
    let api = Api::new().await;
    let fake = Arc::new(Fake {
        compare_fails: true,
        ..Fake::new()
    });
    for _ in 0..3 {
        let (_, body) = query(&api, &fake, &format!("&head={}", sha('2'))).await;
        assert_eq!(body["headSha"], sha('2'));
        assert_eq!(body["since"], Value::Null);
    }
    assert_eq!(fake.compared.load(Ordering::SeqCst), 1);
}
