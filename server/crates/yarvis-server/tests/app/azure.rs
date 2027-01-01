//! Tests for Azure DevOps routes. Azure is a fake transport that records each
//! request and answers with a fixed status, since the client refuses any org
//! URL but Azure DevOps's own.

use std::sync::{Arc, Mutex};

use axum::http::StatusCode;
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use yarvis_forge::azure::{ClientError, Request, Response, Transport};
use yarvis_forge::github::GithubEndpoints;
use yarvis_server::features::azure::service::{
    StarInput, add_star, create_filter, delete_filter, list_filters, list_stars, remove_star,
};
use yarvis_server::features::github::State as Forge;
use yarvis_server::secret_blob::{SecretBlob, Store};
use yarvis_server::secret_store::memory::MemoryBackend;
use yarvis_server::settings::SettingsStore;

use crate::common::features::Api;

#[derive(Clone, Debug)]
pub(crate) struct Call {
    pub(crate) url: String,
    pub(crate) method: String,
    pub(crate) body: Value,
}

#[derive(Default)]
pub(crate) struct FakeAzure {
    calls: Mutex<Vec<Call>>,
    status: Mutex<u16>,
    body: Mutex<Option<Value>>,
}

impl FakeAzure {
    pub(crate) fn answer(&self, status: u16) {
        *self.status.lock().unwrap() = status;
    }

    /// The body every later call gets, `{}` until this is set.
    pub(crate) fn answer_with(&self, body: Value) {
        *self.body.lock().unwrap() = Some(body);
    }

    pub(crate) fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }
}

impl Transport for FakeAzure {
    fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, ClientError>> {
        self.calls.lock().unwrap().push(Call {
            url: request.url,
            method: request.method.to_string(),
            body: request
                .body
                .as_deref()
                .and_then(|b| serde_json::from_slice(b).ok())
                .unwrap_or(Value::Null),
        });
        let status = *self.status.lock().unwrap();
        let body = self.body.lock().unwrap().clone().unwrap_or(json!({}));
        Box::pin(async move {
            Ok(Response {
                status,
                body: body.to_string().into_bytes(),
            })
        })
    }
}

/// An app whose Azure is the fake, with `token` and `org_url` set.
pub(crate) async fn setup(
    token: Option<&str>,
    org_url: Option<&str>,
) -> (Api, Arc<FakeAzure>, tempfile::TempDir) {
    let fake = Arc::new(FakeAzure::default());
    fake.answer(200);
    let dir = tempfile::tempdir().unwrap();
    let settings_path = dir.path().join("settings.json");
    let settings = match org_url {
        Some(url) => json!({ "azureDevopsOrgUrl": url }),
        None => json!({}),
    };
    std::fs::write(&settings_path, settings.to_string()).unwrap();
    let settings = SettingsStore::new(settings_path);
    let secrets = match token {
        Some(token) => json!({ "azure_devops_token": token }),
        None => json!({}),
    };

    let mut api = Api::new().await;
    api.state.secrets = SecretBlob::with_store(
        Store {
            label: "the test store",
            backend: MemoryBackend::holding(&secrets.to_string()),
        },
        settings.clone(),
    );
    api.state.settings = settings;
    api.state.forge = Forge::with_azure_transport(GithubEndpoints::default(), fake.clone());
    (api, fake, dir)
}

pub(crate) async fn configured() -> (Api, Arc<FakeAzure>, tempfile::TempDir) {
    setup(Some("pat"), Some("https://dev.azure.com/acme")).await
}

/// The server's environment stands in for a missing saved value, so a
/// "not configured" check means nothing when it has one.
fn env_has(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| !v.is_empty())
}

const PR: &str = "/api/azure/pr/Shop/web/1";

// --- azure route validation ---

#[tokio::test]
async fn rejects_a_non_numeric_pull_request_id_with_400() {
    let (api, _, _dir) = configured().await;
    let (status, _) = api.get("/api/azure/pr/Shop/web/abc/detail").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn rejects_a_pull_request_id_below_1_with_400() {
    let (api, _, _dir) = configured().await;
    let (status, _) = api.get("/api/azure/pr/Shop/web/0/detail").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn rejects_a_project_or_repo_segment_containing_traversal_with_400() {
    let (api, fake, _dir) = configured().await;
    let (status, _) = api.get("/api/azure/pr/Shop/we..b/1/detail").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(fake.calls().is_empty());
}

#[tokio::test]
async fn rejects_a_file_path_with_a_traversal_segment_with_400() {
    let (api, fake, _dir) = configured().await;
    let (status, _) = api
        .get(&format!("{PR}/file?path=..%2F..%2Fetc%2Fpasswd"))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(fake.calls().is_empty());
}

#[tokio::test]
async fn rejects_a_comment_with_a_line_below_1_with_400() {
    let (api, _, _dir) = configured().await;
    let (status, _) = api
        .call(
            "POST",
            &format!("{PR}/comments"),
            Some(json!({ "path": "src/app.ts", "line": 0, "body": "hi" })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn rejects_a_comment_range_that_crosses_sides_with_400() {
    let (api, _, _dir) = configured().await;
    let (status, _) = api
        .call(
            "POST",
            &format!("{PR}/comments"),
            Some(json!({
                "path": "src/app.ts", "line": 9, "side": "RIGHT",
                "startLine": 4, "startSide": "LEFT", "body": "hi",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn rejects_a_comment_range_that_ends_where_it_starts_with_400() {
    let (api, _, _dir) = configured().await;
    let (status, _) = api
        .call(
            "POST",
            &format!("{PR}/comments"),
            Some(json!({ "path": "src/app.ts", "line": 4, "startLine": 4, "body": "hi" })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn rejects_a_thread_id_that_isnt_a_plain_number_with_400() {
    let (api, _, _dir) = configured().await;
    let (status, _) = api
        .call("POST", &format!("{PR}/threads/1e3/resolve"), None)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn rejects_a_non_numeric_thread_id_with_400() {
    let (api, _, _dir) = configured().await;
    let (status, _) = api
        .call("POST", &format!("{PR}/threads/abc/resolve"), None)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn rejects_an_empty_reply_with_400() {
    let (api, _, _dir) = configured().await;
    let (status, _) = api
        .call(
            "POST",
            &format!("{PR}/threads/3/replies"),
            Some(json!({ "body": "" })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn lists_files_bare_unless_the_commit_is_asked_for() {
    let (api, _, _dir) = configured().await;
    let (status, body) = api.get(&format!("{PR}/files")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!([]));
    let (status, body) = api.get(&format!("{PR}/files?withHead=true")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({ "headSha": null, "files": [], "incomplete": false })
    );
}

#[tokio::test]
async fn rejects_a_file_diff_at_something_that_isnt_a_commit_with_400() {
    let (api, fake, _dir) = configured().await;
    let (status, _) = api.get(&format!("{PR}/file?path=a.ts&ref=main")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(fake.calls().is_empty());
}

#[tokio::test]
async fn refuses_a_comment_on_a_commit_azure_has_no_push_of_and_says_to_reload() {
    let (api, fake, _dir) = configured().await;
    let (status, body) = api
        .call(
            "POST",
            &format!("{PR}/comments"),
            Some(json!({ "path": "a.ts", "line": 1, "body": "hi", "headSha": "a".repeat(40) })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(body["error"].as_str().unwrap().contains("Reload"));
    assert!(fake.calls().iter().all(|call| call.method == "GET"));
}

#[tokio::test]
async fn rejects_a_vote_value_outside_the_allowed_enum_with_400() {
    let (api, _, _dir) = configured().await;
    let (status, _) = api
        .call("POST", &format!("{PR}/vote"), Some(json!({ "vote": 7 })))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn rejects_vote_minus_10_without_a_body_with_400() {
    let (api, _, _dir) = configured().await;
    let (status, body) = api
        .call("POST", &format!("{PR}/vote"), Some(json!({ "vote": -10 })))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().unwrap().contains("rejecting"));
}

#[tokio::test]
async fn refuses_a_summary_for_a_pull_request_in_a_different_org_with_400() {
    let (api, fake, _dir) = configured().await;
    let (status, body) = api.get(&format!("{PR}/summary?org=other")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().unwrap().contains("set up for acme"));
    assert!(fake.calls().is_empty());
}

#[tokio::test]
async fn rejects_vote_minus_10_with_a_whitespace_only_body_with_400() {
    let (api, _, _dir) = configured().await;
    let (status, _) = api
        .call(
            "POST",
            &format!("{PR}/vote"),
            Some(json!({ "vote": -10, "body": "   \n  " })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

/// An Azure whose PR 1 was last pushed to at `head`.
fn pr_at(fake: &FakeAzure, head: &str) {
    fake.answer_with(json!({
        "authenticatedUser": { "id": "user-1" }, "pullRequestId": 1,
        "sourceRefName": "refs/heads/fix",
        "status": "active",
        "value": [{ "name": "refs/heads/fix", "objectId": head }],
    }));
}

fn votes_cast(fake: &FakeAzure) -> usize {
    fake.calls().iter().filter(|c| c.method == "PUT").count()
}

#[tokio::test]
async fn approves_only_while_the_pr_is_at_the_commit_the_client_showed() {
    let (api, fake, _dir) = configured().await;
    let (read, pushed) = ("a".repeat(40), "b".repeat(40));
    for vote in [10, 5] {
        pr_at(&fake, &pushed);
        let before = votes_cast(&fake);
        let body = json!({ "vote": vote, "headSha": read });
        let (status, refused) = api
            .call("POST", &format!("{PR}/vote"), Some(body.clone()))
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "{refused}");
        assert!(refused["error"].as_str().unwrap().contains("New commits"));
        assert_eq!(votes_cast(&fake), before);

        pr_at(&fake, &read);
        let (status, _) = api.call("POST", &format!("{PR}/vote"), Some(body)).await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(votes_cast(&fake), before + 1);
    }
}

#[tokio::test]
async fn refuses_an_approving_vote_that_names_no_commit() {
    let (api, fake, _dir) = configured().await;
    pr_at(&fake, &"a".repeat(40));
    let (status, body) = api
        .call("POST", &format!("{PR}/vote"), Some(json!({ "vote": 10 })))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().unwrap().contains("headSha"));
    assert_eq!(votes_cast(&fake), 0);
}

#[tokio::test]
async fn casts_no_approving_vote_when_the_prs_commit_cant_be_read() {
    let (api, fake, _dir) = configured().await;
    let url = format!("{PR}/vote");
    let approve = || {
        let body = json!({ "vote": 10, "headSha": "a".repeat(40) });
        api.call("POST", &url, Some(body))
    };
    fake.answer_with(json!({ "authenticatedUser": { "id": "user-1" }, "pullRequestId": 1 }));
    let (status, body) = approve().await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("didn't say which commit")
    );
    fake.answer(500);
    let (status, _) = approve().await;
    assert!(!status.is_success());
    assert_eq!(votes_cast(&fake), 0);
}

#[tokio::test]
async fn clears_a_vote_without_naming_a_commit() {
    let (api, fake, _dir) = configured().await;
    pr_at(&fake, &"b".repeat(40));
    let (status, _) = api
        .call("POST", &format!("{PR}/vote"), Some(json!({ "vote": 0 })))
        .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(votes_cast(&fake), 1);
}

#[tokio::test]
async fn still_rejects_a_pr_that_was_pushed_to() {
    let (api, fake, _dir) = configured().await;
    pr_at(&fake, &"b".repeat(40));
    let body = json!({ "vote": -10, "body": "no", "headSha": "a".repeat(40) });
    let (status, _) = api.call("POST", &format!("{PR}/vote"), Some(body)).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(votes_cast(&fake), 1);
}

// --- azure comment thread routes ---

#[tokio::test]
async fn replies_under_the_parent_comment_the_caller_names() {
    let (api, fake, _dir) = configured().await;
    let (status, _) = api
        .call(
            "POST",
            &format!("{PR}/threads/3/replies"),
            Some(json!({ "body": "agreed", "parentCommentId": 4 })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let call = &fake.calls()[0];
    assert!(call.url.contains("/pullRequests/1/threads/3/comments"));
    assert_eq!(
        call.body,
        json!({ "content": "agreed", "parentCommentId": 4, "commentType": 1 })
    );
}

#[tokio::test]
async fn reopens_a_thread_as_active() {
    let (api, fake, _dir) = configured().await;
    let (status, _) = api
        .call("POST", &format!("{PR}/threads/3/unresolve"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    let call = &fake.calls()[0];
    assert_eq!(call.method, "PATCH");
    assert_eq!(call.body["status"], 1);
}

#[tokio::test]
async fn reports_azure_refusing_a_resolve_as_a_token_problem() {
    let (api, fake, _dir) = configured().await;
    fake.answer(403);
    let (status, body) = api
        .call("POST", &format!("{PR}/threads/3/resolve"), None)
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(body["reason"], "unauthorized");
}

#[tokio::test]
async fn reports_azure_rejecting_the_token_as_a_502_with_reason_unauthorized() {
    let (api, fake, _dir) = configured().await;
    fake.answer(401);
    let (status, body) = api.get("/api/azure/viewer").await;
    // Not a 401, which clients read as their own device being signed out.
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(body["reason"], "unauthorized");
    assert_eq!(body["error"], "azure devops rejected the token");

    let (status, _) = api
        .call_as(Some("not-a-token"), "GET", "/api/azure/viewer", None)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn logs_a_reply_as_a_comment_marked_as_a_reply() {
    let (api, _, _dir) = configured().await;
    api.call(
        "POST",
        &format!("{PR}/threads/3/replies"),
        Some(json!({ "body": "agreed" })),
    )
    .await;
    let (kind, payload): (String, Value) = sqlx::query_as("SELECT type, payload FROM events")
        .fetch_one(api.db())
        .await
        .unwrap();
    assert_eq!(kind, "pr.commented");
    assert_eq!(
        payload,
        json!({ "ref": "az:acme/Shop/web/1", "reply": true })
    );
}

// --- azure not-configured handling ---

#[tokio::test]
async fn requires_the_bearer_token() {
    let (api, _, _dir) = configured().await;
    let (status, _) = api.call_as(None, "GET", "/api/azure/viewer", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn reports_a_missing_token_with_reason_missing_token() {
    if env_has("AZURE_DEVOPS_TOKEN") {
        return;
    }
    let (api, _, _dir) = setup(None, Some("https://dev.azure.com/acme")).await;
    let (status, body) = api.get("/api/azure/viewer").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["reason"], "missing_token");
}

#[tokio::test]
async fn reports_a_missing_org_url_with_reason_missing_org_url() {
    if env_has("AZURE_DEVOPS_ORG_URL") {
        return;
    }
    let (api, _, _dir) = setup(Some("pat"), None).await;
    let (status, body) = api.get("/api/azure/viewer").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["reason"], "missing_org_url");
}

#[tokio::test]
async fn treats_a_non_https_non_azure_org_url_as_an_invalid_org_url() {
    let (api, fake, _dir) = setup(Some("pat"), Some("http://evil.example.com")).await;
    let (status, body) = api.get("/api/azure/viewer").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().unwrap().contains("not configured"));
    assert_eq!(body["reason"], "invalid_org_url");
    assert!(fake.calls().is_empty());
}

// --- azure service ---

#[tokio::test]
async fn creates_lists_and_deletes_saved_filters() {
    let api = Api::new().await;
    let filter = create_filter(api.db(), "Mine", "mine", None).await.unwrap();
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
                org: "acme",
                project: "Shop",
                repo: "web",
                pr_id: 7,
                title: Some("Feat"),
                url: Some("u"),
            },
        )
        .await
        .unwrap();
    }
    assert_eq!(list_stars(api.db()).await.unwrap().len(), 1);
    assert!(
        remove_star(api.db(), "acme", "Shop", "web", 7)
            .await
            .unwrap()
    );
    assert!(list_stars(api.db()).await.unwrap().is_empty());
}

#[tokio::test]
async fn filters_and_stars_round_trip_through_the_routes() {
    let (api, _, _dir) = configured().await;
    let (status, _) = api
        .call(
            "POST",
            "/api/azure/filters",
            Some(json!({ "name": "Review", "scope": "elsewhere" })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, filter) = api
        .call(
            "POST",
            "/api/azure/filters",
            Some(json!({ "name": "Review", "scope": "review", "project": "Shop" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(filter["project"], "Shop");
    assert_eq!(api.get("/api/azure/filters").await.1[0]["scope"], "review");

    let star = json!({ "org": "acme", "project": "Shop", "repo": "web", "prId": 7 });
    assert_eq!(
        api.call("POST", "/api/azure/stars", Some(star)).await.0,
        StatusCode::CREATED
    );
    assert_eq!(api.get("/api/azure/stars").await.1[0]["prId"], 7);
    let (_, removed) = api
        .call("DELETE", "/api/azure/stars/acme/Shop/web/7", None)
        .await;
    assert_eq!(removed, json!({ "deleted": true }));
}
