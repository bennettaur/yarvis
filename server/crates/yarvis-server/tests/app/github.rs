//! Tests for GitHub routes and sign-in. GitHub is a local server that records
//! each request and answers what the test set.

use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use futures_util::future::BoxFuture;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use yarvis_forge::github::GithubEndpoints;
use yarvis_forge::github::device_flow::{DeviceFlowStart, DeviceFlowStatus};
use yarvis_server::features::github::State as Forge;
use yarvis_server::features::github::auth_routes::DeviceFlow;
use yarvis_server::features::github::service::{
    StarInput, add_star, create_filter, delete_filter, list_filters, list_stars, remove_star,
};
use yarvis_server::secret_blob::{SecretBlob, Store};
use yarvis_server::secret_store::memory::MemoryBackend;

use crate::common::features::Api;

#[derive(Clone, Debug)]
pub(crate) struct Seen {
    pub(crate) method: String,
    pub(crate) path: String,
    pub(crate) query: String,
    pub(crate) body: Value,
    /// The `Authorization` header, empty when there was none.
    pub(crate) auth: String,
}

type Answer = Arc<dyn Fn(&Seen) -> Response + Send + Sync>;

#[derive(Clone)]
pub(crate) struct Fake {
    seen: Arc<Mutex<Vec<Seen>>>,
    answer: Arc<Mutex<Answer>>,
}

impl Fake {
    pub(crate) fn answer(&self, answer: impl Fn(&Seen) -> Response + Send + Sync + 'static) {
        *self.answer.lock().unwrap() = Arc::new(answer);
    }

    /// Every request gets `body` with a 200.
    pub(crate) fn always(&self, body: Value) {
        self.answer(move |_| json_reply(200, &body));
    }

    pub(crate) fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }
}

pub(crate) fn json_reply(status: u16, body: &Value) -> Response {
    (
        StatusCode::from_u16(status).unwrap(),
        [("content-type", "application/json")],
        body.to_string(),
    )
        .into_response()
}

async fn fake_github(State(fake): State<Fake>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let body: Bytes = body.collect().await.unwrap().to_bytes();
    let seen = Seen {
        method: parts.method.to_string(),
        path: parts.uri.path().to_string(),
        query: parts.uri.query().unwrap_or_default().to_string(),
        body: serde_json::from_slice(&body).unwrap_or(Value::Null),
        auth: parts
            .headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string(),
    };
    fake.seen.lock().unwrap().push(seen.clone());
    let answer = fake.answer.lock().unwrap().clone();
    answer(&seen)
}

/// An app whose GitHub is the fake, holding `token` (none when `None`).
pub(crate) async fn setup(token: Option<&str>) -> (Api, Fake) {
    setup_with(token, Forge::new).await
}

/// [`setup`], with the GitHub state `forge` builds from the fake's endpoints.
pub(crate) async fn setup_with(
    token: Option<&str>,
    forge: impl FnOnce(GithubEndpoints) -> Forge,
) -> (Api, Fake) {
    let fake = Fake {
        seen: Arc::default(),
        answer: Arc::new(Mutex::new(Arc::new(|_: &Seen| {
            json_reply(404, &json!({ "message": "Not Found" }))
        }))),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = axum::Router::new()
        .fallback(fake_github)
        .with_state(fake.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let mut api = Api::new().await;
    let endpoints = GithubEndpoints::loopback(&base, &format!("{base}/graphql")).unwrap();
    api.state.forge = forge(endpoints);
    with_token(&mut api, token);
    (api, fake)
}

fn with_token(api: &mut Api, token: Option<&str>) {
    let secrets = match token {
        Some(token) => json!({ "github_token": token }).to_string(),
        None => "{}".to_string(),
    };
    api.state.secrets = SecretBlob::with_store(
        Store {
            label: "the test store",
            backend: MemoryBackend::holding(&secrets),
        },
        api.state.settings.clone(),
    );
}

/// `GITHUB_TOKEN` in the test's environment stands in for a missing saved
/// token, so a "no token" check means nothing there.
pub(crate) fn env_has_github_token() -> bool {
    std::env::var("GITHUB_TOKEN").is_ok_and(|t| !t.is_empty())
}

const PR: &str = "/api/github/pr/octo/repo/1";

// --- github review submission validation ---

#[tokio::test]
async fn rejects_request_changes_without_a_body_with_400() {
    let (api, _) = setup(Some("ghp_test")).await;
    let (status, body) = api
        .call(
            "POST",
            &format!("{PR}/reviews"),
            Some(json!({ "event": "REQUEST_CHANGES" })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().unwrap().contains("request changes"));
}

#[tokio::test]
async fn rejects_request_changes_with_a_whitespace_only_body_with_400() {
    let (api, _) = setup(Some("ghp_test")).await;
    let (status, _) = api
        .call(
            "POST",
            &format!("{PR}/reviews"),
            Some(json!({ "event": "REQUEST_CHANGES", "body": "   \n  " })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn rejects_an_unknown_event_value_with_400() {
    let (api, _) = setup(Some("ghp_test")).await;
    let (status, _) = api
        .call(
            "POST",
            &format!("{PR}/reviews"),
            Some(json!({ "event": "BURN_IT_DOWN" })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn rejects_a_non_numeric_pr_number_with_400() {
    let (api, _) = setup(Some("ghp_test")).await;
    let (status, _) = api
        .call(
            "POST",
            "/api/github/pr/octo/repo/abc/reviews",
            Some(json!({ "event": "APPROVE" })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

// --- github viewed-files validation ---

#[tokio::test]
async fn rejects_an_empty_path_with_400() {
    let (api, _) = setup(Some("ghp_test")).await;
    let (status, _) = api
        .call(
            "POST",
            &format!("{PR}/viewed"),
            Some(json!({ "path": "", "viewed": true })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn rejects_a_non_boolean_viewed_flag_with_400() {
    let (api, _) = setup(Some("ghp_test")).await;
    let (status, _) = api
        .call(
            "POST",
            &format!("{PR}/viewed"),
            Some(json!({ "path": "src/app.ts", "viewed": "yes" })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

// --- github merge validation ---

#[tokio::test]
async fn rejects_an_unknown_merge_method_with_400() {
    let (api, _) = setup(Some("ghp_test")).await;
    let (status, _) = api
        .call(
            "POST",
            &format!("{PR}/merge"),
            Some(json!({ "method": "FAST_FORWARD", "headSha": "a".repeat(40) })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn rejects_a_non_numeric_pr_number_on_auto_merge_with_400() {
    let (api, _) = setup(Some("ghp_test")).await;
    let (status, _) = api
        .call(
            "POST",
            "/api/github/pr/octo/repo/abc/auto-merge",
            Some(json!({ "method": "SQUASH" })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn rejects_a_non_numeric_pr_number_on_cancel_auto_merge_with_400() {
    let (api, _) = setup(Some("ghp_test")).await;
    let (status, _) = api
        .call("DELETE", "/api/github/pr/octo/repo/abc/auto-merge", None)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn refuses_a_merge_with_no_head_sha_since_nothing_pins_it() {
    let (api, fake) = setup(Some("ghp_test")).await;
    let (status, _) = api
        .call(
            "POST",
            &format!("{PR}/merge"),
            Some(json!({ "method": "SQUASH" })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(fake.seen().is_empty());
}

#[tokio::test]
async fn rejects_a_head_sha_that_isnt_a_full_commit_sha_with_400() {
    let (api, _) = setup(Some("ghp_test")).await;
    let (status, _) = api
        .call(
            "POST",
            &format!("{PR}/merge"),
            Some(json!({ "method": "SQUASH", "headSha": "main" })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn pins_auto_merge_to_the_reviewed_head() {
    let (api, fake) = setup(Some("ghp_test")).await;
    fake.always(json!({ "data": { "repository": { "pullRequest": { "id": "PR_node" } } } }));
    let head_sha = "b".repeat(40);
    let (status, _) = api
        .call(
            "POST",
            &format!("{PR}/auto-merge"),
            Some(json!({ "method": "SQUASH", "headSha": head_sha })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let last = fake.seen().pop().unwrap();
    assert_eq!(
        last.body["variables"],
        json!({ "id": "PR_node", "method": "SQUASH", "head": head_sha })
    );
}

// --- github close route ---

/// What each GraphQL request the fake saw did, in order.
fn graphql_ops(fake: &Fake) -> Vec<&'static str> {
    fake.seen()
        .iter()
        .map(|seen| {
            let query = seen.body["query"].as_str().unwrap_or_default();
            [
                ("pullRequest(number", "resolveNodeId"),
                ("addComment", "addComment"),
                ("closePullRequest", "closePullRequest"),
            ]
            .into_iter()
            .find(|(needle, _)| query.contains(needle))
            .map_or("other", |(_, op)| op)
        })
        .collect()
}

async fn add_guide(api: &Api) {
    sqlx::query(
        "INSERT INTO pr_guides (ref_key, provider, head_sha, steps) VALUES ('gh:octo/repo/1', 'github', $1, '[]')",
    )
    .bind("a".repeat(40))
    .execute(api.db())
    .await
    .unwrap();
}

async fn guides_left(api: &Api) -> i64 {
    let (left,): (i64,) = sqlx::query_as("SELECT count(*) FROM pr_guides")
        .fetch_one(api.db())
        .await
        .unwrap();
    left
}

#[tokio::test]
async fn closes_a_pr_after_posting_its_comment() {
    let (api, fake) = setup(Some("ghp_test")).await;
    fake.always(json!({ "data": { "repository": { "pullRequest": { "id": "PR_node" } } } }));
    let (status, _) = api
        .call(
            "POST",
            &format!("{PR}/close"),
            Some(json!({ "comment": "Superseded by #2" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        graphql_ops(&fake),
        ["resolveNodeId", "addComment", "closePullRequest"]
    );
    let seen = fake.seen();
    assert_eq!(
        seen[1].body["variables"],
        json!({ "id": "PR_node", "body": "Superseded by #2" })
    );
    assert_eq!(seen[2].body["variables"], json!({ "id": "PR_node" }));
}

#[tokio::test]
async fn closes_a_pr_without_a_comment_when_none_is_given() {
    let (api, fake) = setup(Some("ghp_test")).await;
    fake.always(json!({ "data": { "repository": { "pullRequest": { "id": "PR_node" } } } }));
    for body in [None, Some(json!({ "comment": "   " }))] {
        let (status, _) = api.call("POST", &format!("{PR}/close"), body).await;
        assert_eq!(status, StatusCode::OK);
    }
    assert_eq!(
        graphql_ops(&fake),
        [
            "resolveNodeId",
            "closePullRequest",
            "resolveNodeId",
            "closePullRequest"
        ]
    );
}

#[tokio::test]
async fn leaves_the_pr_open_when_github_refuses_the_comment() {
    let (api, fake) = setup(Some("ghp_test")).await;
    fake.answer(|seen| {
        let query = seen.body["query"].as_str().unwrap_or_default();
        if query.contains("addComment") {
            json_reply(
                200,
                &json!({ "errors": [{ "type": "FORBIDDEN", "message": "locked" }] }),
            )
        } else {
            json_reply(
                200,
                &json!({ "data": { "repository": { "pullRequest": { "id": "PR_node" } } } }),
            )
        }
    });
    let (status, _) = api
        .call(
            "POST",
            &format!("{PR}/close"),
            Some(json!({ "comment": "Closing" })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(!graphql_ops(&fake).contains(&"closePullRequest"));
}

#[tokio::test]
async fn closing_retires_the_prs_guide() {
    let (api, fake) = setup(Some("ghp_test")).await;
    fake.always(json!({ "data": { "repository": { "pullRequest": { "id": "PR_node" } } } }));
    add_guide(&api).await;
    let (status, _) = api.call("POST", &format!("{PR}/close"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(guides_left(&api).await, 0);
}

#[tokio::test]
async fn keeps_the_guide_when_github_refuses_the_close() {
    let (api, fake) = setup(Some("ghp_test")).await;
    fake.answer(|seen| {
        let query = seen.body["query"].as_str().unwrap_or_default();
        if query.contains("closePullRequest") {
            json_reply(
                200,
                &json!({ "errors": [{ "type": "FORBIDDEN", "message": "no" }] }),
            )
        } else {
            json_reply(
                200,
                &json!({ "data": { "repository": { "pullRequest": { "id": "PR_node" } } } }),
            )
        }
    });
    add_guide(&api).await;
    let (status, _) = api.call("POST", &format!("{PR}/close"), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(guides_left(&api).await, 1);
}

#[tokio::test]
async fn reads_a_null_close_body_as_no_comment() {
    let (api, fake) = setup(Some("ghp_test")).await;
    fake.always(json!({ "data": { "repository": { "pullRequest": { "id": "PR_node" } } } }));
    let (status, _) = api
        .call("POST", &format!("{PR}/close"), Some(Value::Null))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(graphql_ops(&fake), ["resolveNodeId", "closePullRequest"]);
}

#[tokio::test]
async fn refuses_a_close_body_that_isnt_json() {
    let (api, fake) = setup(Some("ghp_test")).await;
    let (status, _) = api
        .call_raw("POST", &format!("{PR}/close"), "not json")
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(fake.seen().is_empty());
}

#[tokio::test]
async fn refuses_a_close_comment_over_the_body_limit() {
    let (api, fake) = setup(Some("ghp_test")).await;
    let (status, _) = api
        .call(
            "POST",
            &format!("{PR}/close"),
            Some(json!({ "comment": "x".repeat(65_537) })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(fake.seen().is_empty());
}

// --- github files route ---

#[tokio::test]
async fn returns_the_files_with_the_commit_they_were_read_at() {
    let (api, fake) = setup(Some("ghp_test")).await;
    let head_sha = "f".repeat(40);
    let file = json!({ "filename": "a.ts", "status": "added", "additions": 2, "deletions": 0, "patch": "@@" });
    let (answer_file, answer_sha) = (file.clone(), head_sha.clone());
    fake.answer(move |seen| {
        if seen.path.contains("/files") {
            json_reply(200, &json!([answer_file]))
        } else {
            json_reply(200, &json!({ "head": { "sha": answer_sha } }))
        }
    });
    let (status, body) = api.get(&format!("{PR}/files")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({ "headSha": head_sha, "files": [file], "incomplete": false })
    );
}

// --- github comment thread routes ---

#[tokio::test]
async fn rejects_a_range_that_ends_before_it_starts_with_400() {
    let (api, _) = setup(Some("ghp_test")).await;
    let (status, _) = api
        .call(
            "POST",
            &format!("{PR}/comments"),
            Some(json!({ "path": "a.ts", "line": 4, "startLine": 9, "body": "x" })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn rejects_a_start_side_with_no_start_line_with_400() {
    let (api, _) = setup(Some("ghp_test")).await;
    let (status, _) = api
        .call(
            "POST",
            &format!("{PR}/comments"),
            Some(json!({ "path": "a.ts", "line": 4, "startSide": "LEFT", "body": "x" })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

/// GitHub's REST API: the PR read, then each comment POST in turn.
fn comment_posts(fake: &Fake, replies: Vec<(u16, Value)>) {
    let replies = Arc::new(Mutex::new(replies.into_iter()));
    fake.answer(move |seen| {
        if seen.method != "POST" {
            return json_reply(200, &json!({ "head": { "sha": "c".repeat(40) } }));
        }
        let (status, body) = replies.lock().unwrap().next().unwrap_or((201, json!({})));
        json_reply(status, &body)
    });
}

#[tokio::test]
async fn says_the_comment_went_on_the_file_when_its_line_is_outside_the_diff() {
    let (api, fake) = setup(Some("ghp_test")).await;
    comment_posts(
        &fake,
        vec![
            (
                422,
                json!({
                    "message": "Validation Failed",
                    "errors": ["pull_request_review_thread.line must be part of the diff"],
                }),
            ),
            (201, json!({})),
        ],
    );
    let head_sha = "a".repeat(40);
    let (status, body) = api
        .call(
            "POST",
            &format!("{PR}/comments"),
            Some(json!({ "path": "a.ts", "line": 4, "body": "x", "headSha": head_sha })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body, json!({ "ok": true, "placement": "file" }));
    // Anchored to the head the reviewer saw, so no PR read is needed.
    let commits: Vec<Value> = fake
        .seen()
        .iter()
        .map(|s| s.body["commit_id"].clone())
        .collect();
    assert_eq!(commits, vec![json!(head_sha), json!(head_sha)]);
}

#[tokio::test]
async fn answers_a_refused_comment_with_githubs_reason() {
    let (api, fake) = setup(Some("ghp_test")).await;
    comment_posts(
        &fake,
        vec![(
            422,
            json!({ "message": "Validation Failed", "errors": [{ "field": "path", "code": "invalid" }] }),
        )],
    );
    let (status, body) = api
        .call(
            "POST",
            &format!("{PR}/comments"),
            Some(json!({ "path": "a.ts", "line": 4, "body": "x" })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(body["error"].as_str().unwrap().contains("path invalid"));
}

#[tokio::test]
async fn rejects_a_thread_id_carrying_path_characters_with_400() {
    let (api, fake) = setup(Some("ghp_test")).await;
    // The server refuses an encoded separator anywhere under the API with a
    // 404 before any route runs.
    let (status, _) = api
        .call("POST", &format!("{PR}/threads/T1%2F..%2Fx/resolve"), None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = api
        .call("POST", &format!("{PR}/threads/T1.x/resolve"), None)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(fake.seen().is_empty());
}

#[tokio::test]
async fn rejects_an_empty_reply_with_400() {
    let (api, _) = setup(Some("ghp_test")).await;
    let (status, _) = api
        .call(
            "POST",
            &format!("{PR}/threads/PRRT_1/replies"),
            Some(json!({ "body": "  " })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn resolves_a_thread_through_githubs_mutation() {
    let (api, fake) = setup(Some("ghp_test")).await;
    fake.always(json!({ "data": {} }));
    let (status, _) = api
        .call("POST", &format!("{PR}/threads/PRRT_1/resolve"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    let sent = &fake.seen()[0];
    assert!(
        sent.body["query"]
            .as_str()
            .unwrap()
            .contains("resolveReviewThread")
    );
    assert_eq!(sent.body["variables"], json!({ "id": "PRRT_1" }));
}

#[tokio::test]
async fn reopens_a_thread_through_githubs_mutation() {
    let (api, fake) = setup(Some("ghp_test")).await;
    fake.always(json!({ "data": {} }));
    let (status, _) = api
        .call("POST", &format!("{PR}/threads/PRRT_1/unresolve"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        fake.seen()[0].body["query"]
            .as_str()
            .unwrap()
            .contains("unresolveReviewThread")
    );
}

#[tokio::test]
async fn posts_a_reply_and_answers_201() {
    let (api, fake) = setup(Some("ghp_test")).await;
    fake.always(json!({ "data": {} }));
    let (status, _) = api
        .call(
            "POST",
            &format!("{PR}/threads/PRRT_1/replies"),
            Some(json!({ "body": "done" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let sent = &fake.seen()[0];
    assert!(
        sent.body["query"]
            .as_str()
            .unwrap()
            .contains("addPullRequestReviewThreadReply")
    );
    assert_eq!(
        sent.body["variables"],
        json!({ "id": "PRRT_1", "body": "done" })
    );
}

#[tokio::test]
async fn passes_github_refusing_a_mutation_through_as_forbidden() {
    let (api, fake) = setup(Some("ghp_test")).await;
    fake.always(json!({ "errors": [{ "type": "FORBIDDEN", "message": "not yours" }] }));
    let (status, body) = api
        .call("POST", &format!("{PR}/threads/PRRT_1/resolve"), None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["reason"], "forbidden");
}

// --- github pr config validation ---

#[tokio::test]
async fn rejects_an_empty_review_query_with_400() {
    let (api, _) = setup(Some("ghp_test")).await;
    let (status, _) = api
        .call(
            "PUT",
            "/api/github/config",
            Some(json!({ "reviewQuery": "   ", "reviewingLookbackDays": 30 })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn rejects_a_lookback_outside_the_supported_range_with_400() {
    let (api, _) = setup(Some("ghp_test")).await;
    for days in [json!(0), json!(400), json!(1.5)] {
        let (status, _) = api
            .call(
                "PUT",
                "/api/github/config",
                Some(json!({ "reviewQuery": "is:pr", "reviewingLookbackDays": days })),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "lookback {days}");
    }
}

#[tokio::test]
async fn rejects_a_body_missing_the_lookback_with_400() {
    let (api, _) = setup(Some("ghp_test")).await;
    let (status, _) = api
        .call(
            "PUT",
            "/api/github/config",
            Some(json!({ "reviewQuery": "is:pr" })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn saves_the_config_and_reads_it_back() {
    let (api, _) = setup(Some("ghp_test")).await;
    let (status, defaults) = api.get("/api/github/config").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(defaults["reviewingLookbackDays"], 30);
    let (status, saved) = api
        .call(
            "PUT",
            "/api/github/config",
            Some(json!({ "reviewQuery": "  is:pr org:acme ", "reviewingLookbackDays": 7 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        saved,
        json!({ "reviewQuery": "is:pr org:acme", "reviewingLookbackDays": 7 })
    );
    assert_eq!(api.get("/api/github/config").await.1, saved);
}

// --- github not-configured handling ---

#[tokio::test]
async fn requires_the_bearer_token() {
    let (api, _) = setup(Some("ghp_test")).await;
    let (status, _) = api.call_as(None, "GET", "/api/github/viewer", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn returns_400_when_no_github_token_is_configured() {
    if env_has_github_token() {
        return;
    }
    let (api, fake) = setup(None).await;
    let (status, body) = api
        .call(
            "POST",
            &format!("{PR}/reviews"),
            Some(json!({ "event": "APPROVE" })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["reason"], "missing_token");
    assert!(fake.seen().is_empty());
}

// --- github review submission logging ---

async fn events(api: &Api) -> Vec<(String, Option<String>, Value)> {
    sqlx::query_as("SELECT type, external_id, payload FROM events ORDER BY occurred_at")
        .fetch_all(api.db())
        .await
        .unwrap()
}

#[tokio::test]
async fn logs_the_review_under_its_github_id_which_the_sync_then_recognises() {
    let (api, fake) = setup(Some("ghp_test")).await;
    fake.always(json!({ "id": 9, "node_id": "PRR_9" }));
    let (status, _) = api
        .call(
            "POST",
            "/api/github/pr/o/r/1/reviews",
            Some(json!({ "event": "APPROVE", "headSha": "a".repeat(40) })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let logged = events(&api).await;
    assert_eq!(logged.len(), 1);
    assert_eq!(logged[0].0, "pr.approved");
    assert_eq!(logged[0].1.as_deref(), Some("github:review:PRR_9"));
    assert_eq!(logged[0].2, json!({ "ref": "gh:o/r/1", "hasBody": false }));
}

#[tokio::test]
async fn reviews_the_commit_the_client_showed() {
    let (api, fake) = setup(Some("ghp_test")).await;
    fake.always(json!({ "node_id": "PRR_9" }));
    let head = "a".repeat(40);
    for body in [
        json!({ "event": "APPROVE", "headSha": head }),
        json!({ "event": "COMMENT", "body": "hi" }),
    ] {
        let (status, _) = api
            .call("POST", "/api/github/pr/o/r/1/reviews", Some(body))
            .await;
        assert_eq!(status, StatusCode::CREATED);
    }
    let sent = fake.seen();
    assert_eq!(sent[0].body["commit_id"], head);
    assert!(sent[1].body.get("commit_id").is_none());
}

#[tokio::test]
async fn refuses_an_approval_that_names_no_commit() {
    let (api, fake) = setup(Some("ghp_test")).await;
    fake.always(json!({ "node_id": "PRR_9" }));
    let (status, body) = api
        .call(
            "POST",
            "/api/github/pr/o/r/1/reviews",
            Some(json!({ "event": "APPROVE" })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().unwrap().contains("headSha"));
    assert!(fake.seen().is_empty());
}

#[tokio::test]
async fn reports_a_review_commit_github_refused_and_logs_nothing() {
    let (api, fake) = setup(Some("ghp_test")).await;
    fake.answer(|_| {
        json_reply(
            422,
            &json!({ "message": "Validation Failed", "errors": [{ "field": "commit_id", "code": "invalid" }] }),
        )
    });
    let (status, body) = api
        .call(
            "POST",
            "/api/github/pr/o/r/1/reviews",
            Some(json!({ "event": "APPROVE", "headSha": "a".repeat(40) })),
        )
        .await;
    assert!(!status.is_success());
    assert!(body["error"].as_str().unwrap().contains("Reload to review"));
    assert_eq!(fake.seen().len(), 1);
    assert!(events(&api).await.is_empty());
}

#[tokio::test]
async fn still_logs_the_review_when_githubs_reply_has_no_node_id() {
    let (api, fake) = setup(Some("ghp_test")).await;
    fake.always(json!({}));
    let (status, _) = api
        .call(
            "POST",
            "/api/github/pr/o/r/1/reviews",
            Some(json!({ "event": "APPROVE", "headSha": "a".repeat(40) })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let logged = events(&api).await;
    assert_eq!(logged[0].0, "pr.approved");
    assert_eq!(logged[0].1, None);
}

#[tokio::test]
async fn logs_a_thread_reply_as_a_comment_marked_as_a_reply() {
    let (api, fake) = setup(Some("ghp_test")).await;
    fake.always(json!({ "data": {} }));
    let (status, _) = api
        .call(
            "POST",
            "/api/github/pr/o/r/1/threads/PRRT_1/replies",
            Some(json!({ "body": "done" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let logged = events(&api).await;
    assert_eq!(logged[0].0, "pr.commented");
    assert_eq!(logged[0].2["reply"], true);
}

#[tokio::test]
async fn approving_retires_the_prs_guide() {
    let (api, fake) = setup(Some("ghp_test")).await;
    fake.always(json!({ "node_id": "PRR_1" }));
    sqlx::query(
        "INSERT INTO pr_guides (ref_key, provider, head_sha, steps) VALUES ('gh:o/r/1', 'github', $1, '[]')",
    )
    .bind("a".repeat(40))
    .execute(api.db())
    .await
    .unwrap();
    api.call(
        "POST",
        "/api/github/pr/o/r/1/reviews",
        Some(json!({ "event": "APPROVE", "headSha": "a".repeat(40) })),
    )
    .await;
    let (left,): (i64,) = sqlx::query_as("SELECT count(*) FROM pr_guides")
        .fetch_one(api.db())
        .await
        .unwrap();
    assert_eq!(left, 0);
}

// --- github refusals ---

async fn viewer_answering(
    answer: impl Fn(&Seen) -> Response + Send + Sync + 'static,
) -> (StatusCode, Value) {
    let (api, fake) = setup(Some("ghp_test")).await;
    fake.answer(answer);
    api.get("/api/github/viewer").await
}

#[tokio::test]
async fn _502s_with_a_sign_in_hint_when_github_rejects_the_token() {
    let (status, body) =
        viewer_answering(|_| json_reply(401, &json!({ "message": "Bad credentials" }))).await;
    // Not a 401, which clients read as their own device being signed out.
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(body["reason"], "unauthorized");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("Sign in to GitHub again")
    );
}

/// A 401 only ever means the device token: an unknown one still gets it,
/// even on a route whose GitHub call would also be refused.
#[tokio::test]
async fn an_unknown_device_token_still_gets_a_401() {
    let (api, fake) = setup(Some("ghp_test")).await;
    fake.answer(|_| json_reply(401, &json!({ "message": "Bad credentials" })));
    let (status, _) = api
        .call_as(Some("not-a-token"), "GET", "/api/github/viewer", None)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn _429s_with_the_reset_time_when_the_rate_limit_is_hit() {
    let (status, body) = viewer_answering(|_| {
        let mut headers = HeaderMap::new();
        for (name, value) in [
            ("x-ratelimit-remaining", "0"),
            ("x-ratelimit-reset", "1900000000"),
        ] {
            headers.insert(
                HeaderName::from_static(name),
                HeaderValue::from_static(value),
            );
        }
        (StatusCode::FORBIDDEN, headers, "{}").into_response()
    })
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body["reason"], "rate_limited");
}

#[tokio::test]
async fn _502s_when_github_cant_be_reached() {
    let (mut api, _) = setup(Some("ghp_test")).await;
    // A port nothing listens on.
    let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    api.state.forge =
        Forge::new(GithubEndpoints::loopback(&base, &format!("{base}/graphql")).unwrap());
    let (status, body) = api.get("/api/github/viewer").await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(body["reason"], "upstream_error");
}

// --- github service (filters and stars) ---

#[tokio::test]
async fn creates_lists_and_deletes_saved_filters() {
    let api = Api::new().await;
    let filter = create_filter(api.db(), "Mine", "is:open is:pr author:@me")
        .await
        .unwrap();
    assert_eq!(list_filters(api.db()).await.unwrap().len(), 1);
    assert!(delete_filter(api.db(), filter.id).await.unwrap());
    assert!(list_filters(api.db()).await.unwrap().is_empty());
}

#[tokio::test]
async fn stars_a_pr_idempotently_and_unstars_it() {
    let api = Api::new().await;
    for _ in 0..2 {
        // The second is absorbed by the unique index.
        add_star(
            api.db(),
            StarInput {
                owner: "o",
                repo: "r",
                number: 7,
                title: Some("Feat"),
                url: Some("u"),
            },
        )
        .await
        .unwrap();
    }
    assert_eq!(list_stars(api.db()).await.unwrap().len(), 1);
    assert!(remove_star(api.db(), "o", "r", 7).await.unwrap());
    assert!(list_stars(api.db()).await.unwrap().is_empty());
}

#[tokio::test]
async fn filters_and_stars_round_trip_through_the_routes() {
    let (api, _) = setup(Some("ghp_test")).await;
    let (status, filter) = api
        .call(
            "POST",
            "/api/github/filters",
            Some(json!({ "name": "Mine", "query": "is:pr" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(api.get("/api/github/filters").await.1[0]["name"], "Mine");
    let id = filter["id"].as_str().unwrap();
    let (_, deleted) = api
        .call("DELETE", &format!("/api/github/filters/{id}"), None)
        .await;
    assert_eq!(deleted, json!({ "deleted": true }));
    let (_, not_an_id) = api.call("DELETE", "/api/github/filters/nope", None).await;
    assert_eq!(not_an_id, json!({ "deleted": false }));

    let star = json!({ "owner": "o", "repo": "r", "number": 7, "title": "Feat" });
    assert_eq!(
        api.call("POST", "/api/github/stars", Some(star)).await.0,
        StatusCode::CREATED
    );
    assert_eq!(api.get("/api/github/stars").await.1[0]["number"], 7);
    let (status, _) = api
        .call(
            "POST",
            "/api/github/stars",
            Some(json!({ "owner": "o/..", "repo": "r", "number": 1 })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (_, removed) = api.call("DELETE", "/api/github/stars/o/r/7", None).await;
    assert_eq!(removed, json!({ "deleted": true }));
}

// --- GitHub sign-in routes ---

/// A sign-in that issues one code and is authorized as soon as it starts, or
/// that GitHub refuses with `refusal`.
struct FakeFlow {
    refusal: Option<String>,
    started: Mutex<Vec<String>>,
}

impl FakeFlow {
    fn new(refusal: Option<&str>) -> Arc<Self> {
        Arc::new(Self {
            refusal: refusal.map(str::to_string),
            started: Mutex::default(),
        })
    }
}

impl DeviceFlow for FakeFlow {
    fn start(&self) -> BoxFuture<'_, Result<DeviceFlowStart, String>> {
        Box::pin(async move {
            if let Some(refusal) = &self.refusal {
                return Err(refusal.clone());
            }
            let id = format!("flow-{}", self.started.lock().unwrap().len());
            self.started.lock().unwrap().push(id.clone());
            Ok(DeviceFlowStart {
                id,
                user_code: "ABCD-1234".into(),
                verification_uri: "https://github.com/login/device".into(),
                expires_at: "2026-12-04T00:15:00.000Z".into(),
            })
        })
    }

    fn status(&self, id: &str) -> Option<DeviceFlowStatus> {
        self.started
            .lock()
            .unwrap()
            .iter()
            .any(|started| started == id)
            .then_some(DeviceFlowStatus::Authorized { login: None })
    }

    fn cancel(&self, _id: &str) {}
}

async fn sign_in_app(flow: Option<Arc<dyn DeviceFlow>>) -> Api {
    let mut api = Api::without_db().await;
    api.state.forge = Forge::with_device_flow(GithubEndpoints::default(), flow);
    api
}

#[tokio::test]
async fn turns_sign_in_off_when_the_github_api_is_overridden() {
    let mut api = Api::without_db().await;
    api.state.forge = Forge::new(
        GithubEndpoints::loopback("http://127.0.0.1:9/api", "http://127.0.0.1:9/graphql").unwrap(),
    );
    assert_eq!(
        api.get("/api/github-auth").await.1,
        json!({ "configured": false })
    );
}

#[tokio::test]
async fn says_sign_in_is_off_and_refuses_to_start_when_its_unavailable() {
    let api = sign_in_app(None).await;
    assert_eq!(
        api.get("/api/github-auth").await.1,
        json!({ "configured": false })
    );
    let (status, body) = api.call("POST", "/api/github-auth/device", None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["reason"], "not_configured");
}

#[tokio::test]
async fn returns_the_code_to_show_and_reports_the_outcome_by_id() {
    let api = sign_in_app(Some(FakeFlow::new(None))).await;
    let (status, started) = api.call("POST", "/api/github-auth/device", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(started["userCode"], "ABCD-1234");
    let id = started["id"].as_str().unwrap();
    assert_eq!(
        api.get(&format!("/api/github-auth/device/{id}")).await.1,
        json!({ "state": "authorized", "login": null })
    );
}

#[tokio::test]
async fn _502s_with_githubs_reason_when_github_refuses_the_client_id() {
    let refusal = "GitHub didn't accept the client ID (incorrect_client_credentials)";
    let api = sign_in_app(Some(FakeFlow::new(Some(refusal)))).await;
    let (status, body) = api.call("POST", "/api/github-auth/device", None).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(body["error"].as_str().unwrap().contains("client ID"));
}

#[tokio::test]
async fn _404s_a_sign_in_it_doesnt_know() {
    let api = sign_in_app(Some(FakeFlow::new(None))).await;
    let (status, _) = api.get("/api/github-auth/device/nope").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn cancelling_a_sign_in_answers_204() {
    let api = sign_in_app(Some(FakeFlow::new(None))).await;
    let (status, _) = api
        .call("DELETE", "/api/github-auth/device/anything", None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}
