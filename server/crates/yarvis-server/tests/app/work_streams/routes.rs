//! Tests for the work stream routes.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::json;
use tower::ServiceExt;
use yarvis_server::features::work_streams::quick_task::Decider;
use yarvis_server::features::work_streams::routes::router_with;
use yarvis_server::features::work_streams::service::*;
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
    assert_eq!(
        stream["summary"],
        "Kind: ship. Get it merged once CI is green."
    );
    let kinds: Vec<_> = stream["links"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["kind"].clone())
        .collect();
    assert_eq!(kinds, vec![json!("pr")]);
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
async fn takes_back_a_safe_to_ship_mark_and_refuses_one_on_a_stream_that_isnt_shipping() {
    use yarvis_server::features::work_streams::ship::{ShipPr, initial_ship};
    use yarvis_server::features::work_streams::types::{SafeToShip, WorkStreamShip};

    let api = Api::new().await;
    let plain = new_stream(&api, "not shipping", None).await;
    let (status, _) = api
        .call(
            "POST",
            &format!("/api/work-streams/{}/safe-to-ship", plain.id),
            None,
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
