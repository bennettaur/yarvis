//! Tests for the work-in-progress page.

use axum::http::StatusCode;
use serde_json::{Value, json};
use yarvis_forge::types::pr::PrRef;
use yarvis_server::features::pr::guides::{SaveGuideInput, save_guide, set_guide_progress};

use crate::common::features::Api;

#[tokio::test]
async fn returns_503_when_no_database_is_configured() {
    let api = Api::without_db().await;
    let (status, _) = api.get("/api/wip").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
}

fn pr(number: i64) -> PrRef {
    PrRef::Github {
        owner: "o".into(),
        repo: "r".into(),
        number,
    }
}

fn config(reviews: bool, labels: Value) -> Value {
    json!({
        "sources": {
            "myPrs": false, "starredPrs": true, "reviews": reviews,
            "issues": true, "tasks": true, "workspaces": true
        },
        "issueLabels": labels
    })
}

async fn reviews(api: &Api) -> Vec<String> {
    let (status, body) = api.get("/api/wip").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body.as_array()
        .unwrap()
        .iter()
        .filter(|i| i["source"] == "review")
        .map(|i| i["title"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn lists_unfinished_guides_and_none_once_the_source_is_off() {
    let api = Api::new().await;
    // `myPrs` off, so a GITHUB_TOKEN in the environment sends nothing.
    let (status, _) = api
        .call("PUT", "/api/wip/config", Some(config(true, json!([]))))
        .await;
    assert_eq!(status, StatusCode::OK);
    let step = json!({ "path": "a.ts", "startLine": null, "endLine": null, "explanation": "x" });
    for (number, count, title) in [(1, 3, "Reading"), (2, 2, "Read"), (3, 1, "One step")] {
        let input = SaveGuideInput {
            pr_ref: pr(number),
            head_sha: "a".repeat(40),
            steps: serde_json::from_value(json!(vec![step.clone(); count])).unwrap(),
            graph: None,
            title: Some(title.into()),
            url: None,
        };
        save_guide(api.db(), input).await.unwrap();
    }
    set_guide_progress(api.db(), &pr(2), 1).await.unwrap();

    assert_eq!(reviews(&api).await, ["Reading"]);

    api.call("PUT", "/api/wip/config", Some(config(false, json!([]))))
        .await;
    assert!(reviews(&api).await.is_empty());
}

#[tokio::test]
async fn saving_the_config_trims_labels_and_refuses_blank_or_too_many() {
    let api = Api::new().await;
    let (status, saved) = api
        .call(
            "PUT",
            "/api/wip/config",
            Some(config(true, json!([" doing "]))),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(saved, config(true, json!(["doing"])));
    assert_eq!(api.get("/api/wip/config").await.1, saved);

    let too_many = json!(vec!["x"; 51]);
    for bad in [
        config(true, json!(["  "])),
        config(true, too_many),
        json!({ "sources": { "myPrs": true }, "issueLabels": [] }),
    ] {
        let (status, _) = api.call("PUT", "/api/wip/config", Some(bad)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    assert_eq!(api.get("/api/wip/config").await.1, saved);
}
