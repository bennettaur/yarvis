//! Tests for the work stream routes.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use futures_util::future::BoxFuture;
use http_body_util::BodyExt;
use serde_json::json;
use tower::ServiceExt;
use yarvis_forge::azure::{ClientError, Request as AzureRequest, Response, Transport};
use yarvis_forge::github::GithubEndpoints;
use yarvis_server::auth::Scope;
use yarvis_server::features::github::State as Forge;
use yarvis_server::features::work_streams::quick_task::Decider;
use yarvis_server::features::work_streams::routes::router_with;
use yarvis_server::features::work_streams::service::*;
use yarvis_server::features::work_streams::ship::{ShipPr, initial_ship};
use yarvis_server::features::work_streams::types::WorkStreamStatus;

use super::*;

async fn new_stream(api: &Api, title: &str, status: Option<WorkStreamStatus>) -> WorkStream {
    create_stream(
        api.db(),
        CreateStreamInput {
            status,
            ..CreateStreamInput::new(title)
        },
    )
    .await
    .unwrap()
}

async fn stream_count(api: &Api) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM work_streams")
        .fetch_one(api.db())
        .await
        .unwrap()
}

fn listed_ids(body: &Value) -> Vec<String> {
    body.as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap().to_string())
        .collect()
}

// /api/work-streams

#[tokio::test]
async fn lists_open_streams_and_lets_the_user_close_one() {
    let api = Api::new().await;
    let stream = new_stream(&api, "ship billing", None).await;
    let (_, listed) = api.get("/api/work-streams").await;
    assert_eq!(listed_ids(&listed), vec![stream.id.to_string()]);

    let (status, _) = api
        .call(
            "PATCH",
            &format!("/api/work-streams/{}", stream.id),
            Some(json!({ "status": "dropped" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(api.get("/api/work-streams").await.1, json!([]));
}

#[tokio::test]
async fn reads_one_stream_and_lists_closed_ones_when_asked() {
    let api = Api::new().await;
    let stream = new_stream(&api, "old work", Some(WorkStreamStatus::Done)).await;
    let (_, one) = api.get(&format!("/api/work-streams/{}", stream.id)).await;
    assert_eq!(one["links"], json!([]));
    let (_, closed) = api.get("/api/work-streams?status=done").await;
    assert_eq!(listed_ids(&closed), vec![stream.id.to_string()]);
}

#[tokio::test]
async fn answers_404_for_a_stream_that_doesnt_exist_and_400_for_a_bad_patch() {
    let api = Api::new().await;
    let missing = "00000000-0000-4000-8000-000000000000";
    assert_eq!(
        api.get(&format!("/api/work-streams/{missing}")).await.0,
        StatusCode::NOT_FOUND
    );
    let stream = new_stream(&api, "ship billing", None).await;
    let (status, _) = api
        .call(
            "PATCH",
            &format!("/api/work-streams/{}", stream.id),
            Some(json!({ "status": "paused" })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn pauses_and_resumes_a_stream_keeping_its_status() {
    let api = Api::new().await;
    let stream = new_stream(
        &api,
        "ship billing",
        Some(WorkStreamStatus::WaitingOnOthers),
    )
    .await;
    let path = format!("/api/work-streams/{}", stream.id);
    assert_eq!(
        api.call("PATCH", &path, Some(json!({ "paused": "yes" })))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    let (_, paused) = api
        .call("PATCH", &path, Some(json!({ "paused": true })))
        .await;
    assert_eq!(paused["status"], "waiting-on-others");
    assert!(paused["pausedAt"].is_string());
    let (_, resumed) = api
        .call("PATCH", &path, Some(json!({ "paused": false })))
        .await;
    assert_eq!(resumed["pausedAt"], Value::Null);
}

#[tokio::test]
async fn rejects_an_unknown_status_filter_and_a_malformed_id() {
    let api = Api::new().await;
    assert_eq!(
        api.get("/api/work-streams?status=nope").await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        api.get("/api/work-streams/not-a-uuid").await.0,
        StatusCode::NOT_FOUND
    );
}

// quick task

fn proposal() -> Value {
    json!({
        "title": "Merge the billing PR",
        "kind": "ship",
        "focus": "Get it merged once CI is green.",
        "priority": "high",
        "links": [
            { "ref": { "kind": "pr", "provider": "github", "url": "https://github.com/o/r/pull/5" }, "title": "r #5" },
        ],
    })
}

#[tokio::test]
async fn creates_nothing_when_proposing_and_a_stream_with_its_links_on_confirm() {
    let api = Api::new().await;
    let mut bad = proposal();
    bad["title"] = json!("");
    assert_eq!(
        api.call("POST", "/api/work-streams/quick-task", Some(bad))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(stream_count(&api).await, 0);

    let (status, stream) = api
        .call("POST", "/api/work-streams/quick-task", Some(proposal()))
        .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(stream["summary"], "Get it merged once CI is green.");
    assert_eq!(stream["kind"], "work");
    assert_eq!(stream["ship"]["repo"], "o/r");
    assert_eq!(stream["ship"]["number"], 5);
    assert_eq!(stream["ship"]["stage"], "ci");
    assert_eq!(stream["nextAction"], "Get CI green");
    // The user marks a PR safe to ship themselves; confirming a task doesn't.
    assert_eq!(stream["ship"]["safeToShip"], Value::Null);
    let kinds: Vec<_> = stream["links"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["kind"].clone())
        .collect();
    assert_eq!(kinds, vec![json!("pr")]);
}

fn github_pr(url: &str) -> Value {
    json!({ "ref": { "kind": "pr", "provider": "github", "url": url } })
}

#[tokio::test]
async fn refuses_a_second_ship_task_for_a_pr_until_the_first_one_closes() {
    let api = Api::new().await;
    let path = "/api/work-streams/quick-task";
    let (_, first) = api.call("POST", path, Some(proposal())).await;
    let mut again = proposal();
    again["links"] = json!([github_pr("https://github.com/O/R/pull/5/files")]);
    let (status, body) = api.call("POST", path, Some(again.clone())).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"], "Heads-down mode is already shipping O/R#5.");
    assert_eq!(stream_count(&api).await, 1);

    let id = first["id"].as_str().unwrap();
    api.call(
        "PATCH",
        &format!("/api/work-streams/{id}"),
        Some(json!({ "status": "dropped" })),
    )
    .await;
    let (status, _) = api.call("POST", path, Some(again)).await;
    assert_eq!(status, StatusCode::CREATED);
}

#[tokio::test]
async fn refuses_a_ship_task_without_exactly_one_github_pr() {
    let api = Api::new().await;
    let azure = json!({ "ref": { "kind": "pr", "provider": "azure",
        "url": "https://dev.azure.com/o/p/_git/r/pullrequest/5" } });
    let two = json!([
        github_pr("https://github.com/o/r/pull/5"),
        github_pr("https://github.com/o/r/pull/6")
    ]);
    for (links, expected) in [
        (json!([]), "needs a link to a GitHub PR"),
        (json!([azure]), "needs a link to a GitHub PR"),
        (two, "takes one PR"),
    ] {
        let mut body = proposal();
        body["links"] = links;
        let (status, answer) = api
            .call("POST", "/api/work-streams/quick-task", Some(body))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(
            answer["error"].as_str().unwrap().contains(expected),
            "{answer}"
        );
    }
    assert_eq!(stream_count(&api).await, 0);
}

#[tokio::test]
async fn saves_a_watch_task_as_a_watch_for_its_focus_or_its_title() {
    let api = Api::new().await;
    for (focus, condition) in [
        ("CI passes on o/r#5", "CI passes on o/r#5"),
        (" ", "Tell me when CI passes"),
    ] {
        let mut body = proposal();
        body["kind"] = json!("watch");
        body["title"] = json!("Tell me when CI passes");
        body["focus"] = json!(focus);
        let (status, stream) = api
            .call("POST", "/api/work-streams/quick-task", Some(body))
            .await;
        assert_eq!(status, StatusCode::CREATED, "{stream}");
        assert_eq!(stream["kind"], "watch");
        assert_eq!(stream["watchCondition"], condition);
        assert_eq!(stream["watchEveryMinutes"], 60);
        let expires_at: chrono::DateTime<chrono::Utc> =
            stream["expiresAt"].as_str().unwrap().parse().unwrap();
        let days = (expires_at - chrono::Utc::now()).num_minutes() as f64 / 1440.0;
        assert!((days - 7.0).abs() < 0.1, "{days}");
        assert_eq!(stream["ship"], Value::Null);
        assert_eq!(stream["links"].as_array().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn rejects_a_pr_link_that_is_not_http_s() {
    let api = Api::new().await;
    let mut body = proposal();
    body["links"] =
        json!([{ "ref": { "kind": "pr", "provider": "github", "url": "javascript:alert(1)" } }]);
    assert_eq!(
        api.call("POST", "/api/work-streams/quick-task", Some(body))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
}

async fn propose_with(api: &Api, decider: Decider, body: Value) -> (StatusCode, Value) {
    let request = Request::builder()
        .method("POST")
        .uri("/quick-task/propose")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = router_with(Some(decider))
        .with_state(api.state.clone())
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn proposes_without_writing_anything_and_reports_a_failed_model_call() {
    let api = Api::new().await;
    let ok: Decider = Arc::new(|_| {
        Box::pin(async {
            Ok(json!({
                "title": "Merge the billing PR",
                "kind": "ship",
                "focus": "Get it merged once CI is green.",
                "priority": "high",
                "workspace": false,
                "prUrls": [],
                "tickets": [],
            }))
        })
    });
    let body = json!({ "message": "ship it", "provider": "p", "model": "m" });
    let (status, proposed) = propose_with(&api, ok.clone(), body.clone()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(proposed["title"], "Merge the billing PR");
    // The model said ship, but there is no PR to ship.
    assert_eq!(proposed["kind"], "general");
    assert_eq!(stream_count(&api).await, 0);

    let (status, _) = propose_with(
        &api,
        ok,
        json!({ "message": "", "provider": "p", "model": "m" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let failing: Decider = Arc::new(|_| Box::pin(async { Err("model down".to_string()) }));
    assert_eq!(
        propose_with(&api, failing, body).await.0,
        StatusCode::BAD_GATEWAY
    );
}

#[tokio::test]
async fn refuses_to_save_a_link_to_a_workspace_that_doesnt_exist() {
    let api = Api::new().await;
    let mut body = proposal();
    body["links"] = json!([{ "ref": { "kind": "workspace", "workspaceId": "00000000-0000-4000-8000-000000000000" } }]);
    assert_eq!(
        api.call("POST", "/api/work-streams/quick-task", Some(body))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(stream_count(&api).await, 0);
}

// /api/work-streams/:id/safe-to-ship

#[tokio::test]
async fn removing_a_mark_needs_approve_and_pausing_only_chat() {
    let api = Api::new().await;
    let ship = initial_ship(ShipPr {
        repo: "acme/api".into(),
        number: 12,
        url: PR_URL.into(),
    });
    let stream = create_stream(
        api.db(),
        CreateStreamInput {
            ship: Some(ship),
            ..CreateStreamInput::new("Ship acme/api#12")
        },
    )
    .await
    .unwrap();
    let chat = api.token_with(&[Scope::Read, Scope::Chat]).await;
    let approver = api.token_with(&[Scope::Read, Scope::Approve]).await;
    let path = format!("/api/work-streams/{}", stream.id);
    let mark = format!("{path}/safe-to-ship");

    let (status, _) = api.call_as(Some(&chat), "DELETE", &mark, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = api.call_as(Some(&approver), "DELETE", &mark, None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, paused) = api
        .call_as(Some(&chat), "PATCH", &path, Some(json!({ "paused": true })))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(paused["pausedAt"].is_string());
}

#[tokio::test]
async fn takes_back_a_safe_to_ship_mark_and_refuses_one_on_a_stream_that_isnt_shipping() {
    use yarvis_server::features::work_streams::ship::{ShipPr, initial_ship};
    use yarvis_server::features::work_streams::types::{SafeToShip, WorkStreamShip};

    let api = Api::new().await;
    let plain = new_stream(&api, "not shipping", None).await;
    let (status, _) = api
        .call(
            "POST",
            &format!("/api/work-streams/{}/safe-to-ship", plain.id),
            Some(json!({ "headSha": "abc123" })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let missing = "00000000-0000-4000-8000-000000000000";
    let (status, _) = api
        .call(
            "DELETE",
            &format!("/api/work-streams/{missing}/safe-to-ship"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let ship = WorkStreamShip {
        safe_to_ship: Some(SafeToShip {
            head_sha: "abc123".into(),
            at: "2026-11-23T10:00:00.000Z".into(),
        }),
        ..initial_ship(ShipPr {
            repo: "acme/api".into(),
            number: 12,
            url: PR_URL.into(),
        })
    };
    let shipping = create_stream(
        api.db(),
        CreateStreamInput {
            ship: Some(ship),
            ..CreateStreamInput::new("Ship acme/api#12")
        },
    )
    .await
    .unwrap();
    let (_, listed) = api.get(&format!("/api/work-streams/{}", shipping.id)).await;
    assert_eq!(listed["ship"]["safeToShip"]["headSha"], "abc123");
    let (status, cleared) = api
        .call(
            "DELETE",
            &format!("/api/work-streams/{}/safe-to-ship", shipping.id),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cleared["ship"].get("safeToShip"), None);
}

#[tokio::test]
async fn marks_only_the_commit_the_user_was_shown() {
    let (api, fake) = crate::github::setup(Some("t")).await;
    fake.always(json!({ "data": { "repository": { "pullRequest": {
        "number": 12, "headRefOid": "def456", "headRefName": "feature", "baseRefName": "main",
    } } } }));
    let plain = new_stream(&api, "not shipping", None).await;
    let ship = initial_ship(ShipPr {
        repo: "acme/api".into(),
        number: 12,
        url: PR_URL.into(),
    });
    let shipping = create_stream(
        api.db(),
        CreateStreamInput {
            ship: Some(ship),
            ..CreateStreamInput::new("Ship acme/api#12")
        },
    )
    .await
    .unwrap();
    let path = |id: &str| format!("/api/work-streams/{id}/safe-to-ship");
    let safe_path = path(&shipping.id.to_string());
    let stored = async || {
        let (_, stream) = api.get(&format!("/api/work-streams/{}", shipping.id)).await;
        stream["ship"]["safeToShip"]["headSha"].clone()
    };

    assert_eq!(
        api.get(&safe_path).await,
        (StatusCode::OK, json!({ "headSha": "def456" }))
    );
    assert_eq!(
        api.get(&path(&plain.id.to_string())).await.0,
        StatusCode::BAD_REQUEST
    );
    let missing = path("00000000-0000-4000-8000-000000000000");
    assert_eq!(api.get(&missing).await.0, StatusCode::NOT_FOUND);

    for body in [None, Some(json!({})), Some(json!({ "headSha": "" }))] {
        let (status, _) = api.call("POST", &safe_path, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    let older = json!({ "headSha": "abc123" });
    let (status, refused) = api.call("POST", &safe_path, Some(older)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(refused["error"].as_str().unwrap().contains("newer commit"));
    assert_eq!(stored().await, Value::Null);

    let shown = json!({ "headSha": "def456" });
    let (status, _) = api.call("POST", &safe_path, Some(shown)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(stored().await, "def456");
}

const TEST_MERGED: &str = "1111111111111111111111111111111111111111";
const PUSHED: &str = "2222222222222222222222222222222222222222";

/// Azure DevOps after a push its test merge hasn't caught up with.
struct AzureBehindAPush;

impl Transport for AzureBehindAPush {
    fn send(&self, request: AzureRequest) -> BoxFuture<'_, Result<Response, ClientError>> {
        let body = if request.url.contains("/refs?") {
            json!({ "value": [{ "name": "refs/heads/feature", "objectId": PUSHED }] })
        } else {
            json!({
                "pullRequestId": 3,
                "status": "active",
                "sourceRefName": "refs/heads/feature",
                "targetRefName": "refs/heads/main",
                "lastMergeSourceCommit": { "commitId": TEST_MERGED },
                "lastMergeTargetCommit": { "commitId": TEST_MERGED },
            })
        };
        Box::pin(async move {
            Ok(Response {
                status: 200,
                body: body.to_string().into_bytes(),
            })
        })
    }
}

#[tokio::test]
async fn reads_an_azure_prs_head_from_its_branch_not_its_last_test_merge() {
    let (mut api, _, _dir) = crate::azure::configured().await;
    api.state.forge =
        Forge::with_azure_transport(GithubEndpoints::default(), Arc::new(AzureBehindAPush));
    let ship = initial_ship(ShipPr {
        repo: "acme/Shop/web".into(),
        number: 3,
        url: "https://dev.azure.com/acme/Shop/_git/web/pullrequest/3".into(),
    });
    let shipping = create_stream(
        api.db(),
        CreateStreamInput {
            ship: Some(ship),
            ..CreateStreamInput::new("Ship web#3")
        },
    )
    .await
    .unwrap();
    let path = format!("/api/work-streams/{}/safe-to-ship", shipping.id);

    assert_eq!(
        api.get(&path).await,
        (StatusCode::OK, json!({ "headSha": PUSHED }))
    );
    let outdated = json!({ "headSha": TEST_MERGED });
    let (status, _) = api.call("POST", &path, Some(outdated)).await;
    assert_eq!(status, StatusCode::CONFLICT);
}
