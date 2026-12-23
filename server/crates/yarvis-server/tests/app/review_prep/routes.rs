use axum::http::StatusCode;
use serde_json::{Value, json};
use yarvis_server::features::pr::types::PrRef;
use yarvis_server::features::review_prep::service::prep_attention_key;
use yarvis_server::settings::SectionUpdate;

use super::{PrepEnv, github};
use crate::common::features::Api;

async fn prep(env: &PrepEnv, pr_ref: &PrRef, state: &str, minutes_ago: i32) {
    let key = pr_ref.key();
    sqlx::query(
        "INSERT INTO review_preps (ref_key, ref, state, risk, backlogged_at, attention_key) \
         VALUES ($1, $2, $3, CASE WHEN $3 = 'ready' THEN 'high' END, \
                 CASE WHEN $3 = 'backlog' THEN now() - make_interval(mins => $4) END, $5)",
    )
    .bind(&key)
    .bind(sqlx::types::Json(pr_ref))
    .bind(state)
    .bind(minutes_ago)
    .bind(prep_attention_key(&key))
    .execute(env.db())
    .await
    .unwrap();
}

#[tokio::test]
async fn lists_what_holds_a_slot_and_the_backlog_oldest_first_leaving_the_rest_out() {
    let env = PrepEnv::new().await;
    prep(&env, &github(1), "ready", 0).await;
    prep(&env, &github(2), "needs-go-ahead", 0).await;
    prep(&env, &github(3), "failed", 0).await;
    prep(&env, &github(4), "released", 0).await;
    prep(&env, &github(5), "backlog", 1).await;
    prep(&env, &github(6), "backlog", 10).await;

    let (status, body) = env.api.get("/api/review-prep/stream").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["maxReady"], 5);
    let mut slots: Vec<Value> = body["slots"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| json!([s["pr"], s["state"], s["risk"]]))
        .collect();
    slots.sort_by_key(|s| s.to_string());
    assert_eq!(
        slots,
        [
            json!(["r#1", "ready", "high"]),
            json!(["r#2", "needs-go-ahead", null])
        ]
    );
    let backlog: Vec<Value> = body["backlog"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["pr"].clone())
        .collect();
    assert_eq!(backlog, [json!("r#6"), json!("r#5")]);
    assert!(body["backlog"][0]["backloggedAt"].is_string());
}

#[tokio::test]
async fn answers_503_without_a_database() {
    let api = Api::without_db().await;
    let (status, _) = api.get("/api/review-prep/stream").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn saves_how_many_prs_stay_ready_and_keeps_the_hand_edited_settings() {
    let api = Api::without_db().await;
    let hand_edited =
        json!({ "maxConcurrentVerifications": 3, "sizeTiers": { "smallMaxLines": 9 } });
    api.state
        .settings
        .with_section_async::<Value, _, _>("reviewPrep", |_| (SectionUpdate::Save(hand_edited), ()))
        .await
        .unwrap();
    let path = "/api/review-prep/config";
    let (status, body) = api.get(path).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["maxReady"], 5);

    let (status, body) = api
        .call("PATCH", path, Some(json!({ "maxReady": 8 })))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["maxReady"], 8);
    let stored: Value = api
        .state
        .settings
        .read_section_async("reviewPrep")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        stored,
        json!({ "maxConcurrentVerifications": 3, "sizeTiers": { "smallMaxLines": 9 }, "maxReady": 8 })
    );

    for edge in [1, 50] {
        let (status, _) = api
            .call("PATCH", path, Some(json!({ "maxReady": edge })))
            .await;
        assert_eq!(status, StatusCode::OK, "{edge}");
    }
    for refused in [json!(0), json!(51), json!("8")] {
        let (status, _) = api
            .call("PATCH", path, Some(json!({ "maxReady": refused })))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    }
    assert_eq!(api.get(path).await.1["maxReady"], 50);
}
