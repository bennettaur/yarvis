//! Tests for re-reviews, the since-review reads and verification feedback.

#[path = "review_workspaces_rereview_feedback.rs"]
mod feedback;
// The review-workspace test remote. `review_workspaces_core` keeps its
// `fixture` module private, so it is loaded here a second time.
#[allow(clippy::duplicate_mod)]
#[path = "review_workspaces_core/fixture.rs"]
mod fixture;
#[path = "review_workspaces_rereview_pr_mark.rs"]
mod pr_mark;
#[path = "review_workspaces_rereview_run.rs"]
mod run;
#[path = "review_workspaces_rereview_since.rs"]
mod since;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;
use yarvis_server::AppState;
use yarvis_server::features::pr::review_marks::ReviewMarkProvider;
use yarvis_server::features::pr::types::{CommitsSince, PrRef, ViewerReview};
use yarvis_server::features::review_workspaces::State as ReviewState;
use yarvis_server::features::review_workspaces::git::{
    GitCredentials, ReviewGit, ReviewGitOptions, review_git,
};
use yarvis_server::features::review_workspaces::service::{PrMeta, ReviewDeps, ReviewResult};
use yarvis_server::features::review_workspaces::{feedback as feedback_routes, since_reads};
use yarvis_server::features::workspaces::State as WorkspacesState;

use crate::common::features::Api;
use fixture::TestRemote;

/// The 2D routes on their own, at the path the sidecar served them
/// (`/api/review-workspaces`), until they are merged into
/// `review_workspaces::routes::router`.
fn routes(state: AppState) -> Router {
    Router::new()
        .nest(
            "/api/review-workspaces",
            since_reads::router().merge(feedback_routes::router()),
        )
        .with_state(state)
}

/// Sends a request to [`routes`]; `path` starts `/api/`.
pub async fn call(api: &Api, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
    let body = body.map_or_else(Body::empty, |b| Body::from(b.to_string()));
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(body)
        .unwrap();
    let response = routes(api.state.clone()).oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

pub fn github(number: i64) -> PrRef {
    PrRef::Github {
        owner: "o".into(),
        repo: "r".into(),
        number,
    }
}

/// The viewer's reviews the fake provider reports.
#[derive(Default)]
pub struct FakeMarks {
    pub reviews: Mutex<Vec<ViewerReview>>,
}

#[async_trait]
impl ReviewMarkProvider for FakeMarks {
    async fn viewer_reviews(&self, _pr_ref: &PrRef) -> Result<Vec<ViewerReview>, String> {
        Ok(self.reviews.lock().unwrap().clone())
    }

    async fn commits_since(
        &self,
        _pr_ref: &PrRef,
        _sha: &str,
        _head: &str,
    ) -> Result<CommitsSince, String> {
        Ok(CommitsSince {
            exists: true,
            commits: None,
            rewritten: false,
        })
    }

    async fn head_sha(&self, _pr_ref: &PrRef) -> Result<Option<String>, String> {
        Ok(None)
    }
}

/// The provider faked, git real against the test remote.
struct FakeDeps {
    remote_url: String,
    marks: Arc<FakeMarks>,
}

#[async_trait]
impl ReviewDeps for FakeDeps {
    async fn load_pr(&self, _pr_ref: &PrRef) -> ReviewResult<PrMeta> {
        Ok(PrMeta {
            title: "Feature work".into(),
            author: "octocat".into(),
            head_ref: "feature".into(),
            base_ref: "main".into(),
            from_fork: true,
        })
    }

    async fn remote_url_for(&self, _pr_ref: &PrRef) -> ReviewResult<String> {
        Ok(self.remote_url.clone())
    }

    async fn credentials_for(&self, _pr_ref: &PrRef) -> Option<GitCredentials> {
        None
    }

    async fn setup_script_for(&self, _pr_ref: &PrRef) -> ReviewResult<Option<String>> {
        Ok(None)
    }

    fn git(&self, _options: &ReviewGitOptions) -> ReviewGit {
        review_git(&ReviewGitOptions {
            allow_file_protocol: true,
            ..ReviewGitOptions::default()
        })
    }

    async fn end_claude_session(&self, _workspace_id: Uuid) -> Result<(), String> {
        Ok(())
    }

    async fn mark_provider(&self, _pr_ref: &PrRef) -> Option<Arc<dyn ReviewMarkProvider>> {
        Some(self.marks.clone())
    }
}

/// An app whose review workspaces clone from a local test remote, under a
/// temp root of their own.
pub struct Env {
    pub api: Api,
    pub _root: tempfile::TempDir,
    pub remote: TestRemote,
    pub marks: Arc<FakeMarks>,
}

/// A review workspace holding PR #1, cloned and checked out.
pub struct ReadyPr {
    pub ws: String,
    pub pr: String,
    pub head_sha: String,
}

impl ReadyPr {
    /// The PR's route prefix, under `/api/review-workspaces`.
    pub fn base(&self) -> String {
        format!("/api/review-workspaces/{}/prs/{}", self.ws, self.pr)
    }
}

impl Env {
    pub async fn new() -> Self {
        let mut api = Api::new().await;
        let root = tempfile::Builder::new()
            .prefix("yarvis-review-root-")
            .tempdir()
            .unwrap();
        let remote = TestRemote::new();
        let marks = Arc::new(FakeMarks::default());
        api.state.workspaces = WorkspacesState::with_root(root.path());
        api.state.review_workspaces = ReviewState::default().with_review_deps(Arc::new(FakeDeps {
            remote_url: remote.url.clone(),
            marks: marks.clone(),
        }));
        Self {
            api,
            _root: root,
            remote,
            marks,
        }
    }

    /// A request to the whole app, for the routes 2A owns.
    pub async fn app_call(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        self.api.call(method, path, body).await
    }

    /// A request to the 2D routes.
    pub async fn call(&self, method: &str, path: &str) -> (StatusCode, Value) {
        call(&self.api, method, path, None).await
    }

    /// A GET to the 2D routes that has to succeed.
    pub async fn get_ok(&self, path: &str) -> Value {
        let (status, body) = self.call("GET", path).await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
        body
    }

    /// The progress stream's last event, once it ends.
    async fn wait_until_synced(&self, ws: &str, pr: &str) {
        let request = Request::builder()
            .method("GET")
            .uri(format!(
                "/api/sidecar/api/review-workspaces/{ws}/prs/{pr}/progress"
            ))
            .header("host", "localhost")
            .header("authorization", format!("Bearer {}", self.api.token))
            .body(Body::empty())
            .unwrap();
        let response = yarvis_server::app(self.api.state.clone())
            .oneshot(request)
            .await
            .unwrap();
        let bytes = tokio::time::timeout(Duration::from_secs(60), response.into_body().collect())
            .await
            .expect("the progress stream ends")
            .unwrap()
            .to_bytes();
        let last = String::from_utf8_lossy(&bytes)
            .lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .map(|data| serde_json::from_str::<Value>(data.trim()).unwrap())
            .rfind(|event| event["type"] != "ping")
            .expect("a done event");
        assert_eq!(
            (&last["type"], &last["status"]),
            (&json!("done"), &json!("ready")),
            "{last}"
        );
    }

    pub async fn ready_pr(&self) -> ReadyPr {
        let refs = json!([{ "provider": "github", "owner": "o", "repo": "r", "number": 1 }]);
        let (status, ws) = self
            .app_call(
                "POST",
                "/api/review-workspaces",
                Some(json!({ "name": "Review", "refs": refs })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{ws}");
        let ws_id = ws["id"].as_str().unwrap().to_string();
        let pr = ws["prs"][0]["id"].as_str().unwrap().to_string();
        self.wait_until_synced(&ws_id, &pr).await;
        let head_sha = self.head_of(&pr).await;
        ReadyPr {
            ws: ws_id,
            pr,
            head_sha,
        }
    }

    pub async fn head_of(&self, pr: &str) -> String {
        sqlx::query_scalar("SELECT head_sha FROM review_workspace_prs WHERE id = $1::uuid")
            .bind(pr)
            .fetch_one(self.api.db())
            .await
            .unwrap()
    }

    pub async fn refresh(&self, ready: &ReadyPr) {
        let (status, body) = self
            .app_call(
                "POST",
                &format!(
                    "/api/review-workspaces/{}/prs/{}/refresh",
                    ready.ws, ready.pr
                ),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        self.wait_until_synced(&ready.ws, &ready.pr).await;
    }

    /// "Mark reviewed here" on the PR's head.
    pub async fn mark_here(&self, ready: &ReadyPr) {
        let (status, body) = self
            .app_call(
                "POST",
                &format!(
                    "/api/review-workspaces/{}/prs/{}/review-mark",
                    ready.ws, ready.pr
                ),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
    }
}
