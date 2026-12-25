use axum::http::StatusCode;
use chrono::Duration;
use serde_json::{Value, json};
use uuid::Uuid;
use yarvis_db::Timestamp;
use yarvis_server::features::review_workspaces::feedback::{
    FeedbackInput, MAX_FEEDBACK_READ, feedback_since, mark_viewed, save_feedback,
};

use super::call;
use crate::common::features::Api;

const REF_KEY: &str = "gh:o/r/1";

struct Seeded {
    ws: Uuid,
    pr: Uuid,
    run: Uuid,
}

impl Seeded {
    fn path(&self) -> String {
        format!(
            "/api/review-workspaces/{}/prs/{}/verification/feedback",
            self.ws, self.pr
        )
    }
}

async fn seed(api: &Api, ref_key: &str, sections: &[&str]) -> Seeded {
    let db = api.db();
    let ws: Uuid =
        sqlx::query_scalar("INSERT INTO review_workspaces (name) VALUES ('Review') RETURNING id")
            .fetch_one(db)
            .await
            .unwrap();
    let pr: Uuid = sqlx::query_scalar(
        "INSERT INTO review_workspace_prs \
         (workspace_id, ref_key, ref, color_index, position, worktree_path) \
         VALUES ($1, $2, $3, 0, 0, '/tmp/none') RETURNING id",
    )
    .bind(ws)
    .bind(ref_key)
    .bind(json!({ "provider": "github", "owner": "o", "repo": "r", "number": 1 }))
    .fetch_one(db)
    .await
    .unwrap();
    let run: Uuid = sqlx::query_scalar(
        "INSERT INTO agent_runs (kind, target_key, status, instance, meta) \
         VALUES ('verification-report', $1, 'succeeded', 'test', $2) RETURNING id",
    )
    .bind(format!("{ref_key}@abc"))
    .bind(json!({ "refKey": ref_key, "headSha": "abc", "sections": sections, "format": 2 }))
    .fetch_one(db)
    .await
    .unwrap();
    Seeded { ws, pr, run }
}

/// The concern the tests give feedback on, with `extra` merged in.
fn concern(run: Uuid, extra: Value) -> Value {
    let mut body = json!({
        "section": "risk",
        "kind": "concern",
        "itemKey": "concern:Voice keeps sending:src/x.ts:12",
        "item": {
            "title": "Voice keeps sending",
            "detail": "The mic stays live.",
            "path": "src/x.ts",
            "line": 12
        },
        "runId": run,
    });
    for (k, v) in extra.as_object().unwrap() {
        body[k] = v.clone();
    }
    body
}

async fn put(api: &Api, path: &str, body: Value) -> (StatusCode, Value) {
    call(api, "PUT", path, Some(body)).await
}

fn minutes(n: i64) -> Timestamp {
    Timestamp(Timestamp::now().0 + Duration::minutes(n))
}

#[tokio::test]
async fn records_a_rejection_with_its_reason_then_a_change_of_mind_on_one_row() {
    let api = Api::new().await;
    let s = seed(&api, REF_KEY, &["risk"]).await;
    let path = s.path();

    let (status, rejected) = put(
        &api,
        &path,
        concern(
            s.run,
            json!({ "verdict": "rejected", "reason": "The mic is stopped on unmount." }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(rejected["verdict"], "rejected");
    assert_eq!(rejected["reason"], "The mic is stopped on unmount.");
    assert_eq!(rejected["actions"], json!([]));

    let (status, rerated) = put(
        &api,
        &path,
        concern(
            s.run,
            json!({
                "verdict": "rerated",
                "rating": "low",
                "reason": "Real, but only with continuous voice on."
            }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(rerated["verdict"], "rerated");
    assert_eq!(rerated["rating"], "low");

    let (_, list) = call(&api, "GET", &path, None).await;
    let feedback = list["feedback"].as_array().unwrap();
    assert_eq!(feedback.len(), 1);
    assert_eq!(feedback[0]["verdict"], "rerated");
    assert_eq!(feedback[0]["rating"], "low");
    assert_eq!(
        feedback[0]["reason"],
        "Real, but only with continuous voice on."
    );
}

#[tokio::test]
async fn keeps_each_action_once_beside_the_verdict() {
    let api = Api::new().await;
    let s = seed(&api, REF_KEY, &["risk"]).await;
    let path = s.path();
    let accepted = concern(s.run, json!({ "verdict": "accepted" }));
    assert_eq!(put(&api, &path, accepted).await.0, StatusCode::OK);
    let posted = concern(s.run, json!({ "action": "posted-pr" }));
    assert_eq!(put(&api, &path, posted.clone()).await.0, StatusCode::OK);
    let (_, again) = put(&api, &path, posted).await;
    assert_eq!(again["verdict"], "accepted");
    assert_eq!(again["actions"], json!(["posted-pr"]));
}

#[tokio::test]
async fn refuses_a_run_that_isnt_this_prs_verification_run() {
    let api = Api::new().await;
    let s = seed(&api, REF_KEY, &["risk"]).await;
    let other = seed(&api, "gh:o/r/2", &["risk"]).await;
    let body = concern(other.run, json!({ "verdict": "accepted" }));
    assert_eq!(put(&api, &s.path(), body).await.0, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn refuses_feedback_that_gives_neither_a_verdict_nor_an_action_and_a_rerate_with_no_rating() {
    let api = Api::new().await;
    let s = seed(&api, REF_KEY, &["risk"]).await;
    let path = s.path();
    assert_eq!(
        put(&api, &path, concern(s.run, json!({}))).await.0,
        StatusCode::BAD_REQUEST
    );
    let rerated = concern(s.run, json!({ "verdict": "rerated" }));
    assert_eq!(put(&api, &path, rerated).await.0, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn gives_a_reflection_what_was_said_since_a_date_leaving_out_cleared_rows() {
    let api = Api::new().await;
    let s = seed(&api, REF_KEY, &["risk"]).await;
    let path = s.path();
    let rejected = concern(
        s.run,
        json!({ "verdict": "rejected", "reason": "Wrong file." }),
    );
    put(&api, &path, rejected).await;
    let other = json!({ "itemKey": "concern:other", "item": { "title": "Other", "detail": "" } });
    let mut accepted = concern(s.run, other.clone());
    accepted["verdict"] = "accepted".into();
    put(&api, &path, accepted).await;
    let mut cleared = concern(s.run, other);
    cleared["verdict"] = Value::Null;
    put(&api, &path, cleared).await;

    let since = feedback_since(api.db(), minutes(-1), MAX_FEEDBACK_READ)
        .await
        .unwrap();
    assert!(!since.truncated);
    let [f] = since.feedback.as_slice() else {
        panic!("one row: {:?}", since.feedback);
    };
    assert_eq!(f.ref_key, REF_KEY);
    assert_eq!(f.section, "risk");
    assert_eq!(f.kind, "concern");
    assert_eq!(f.verdict.as_deref(), Some("rejected"));
    assert_eq!(f.reason.as_deref(), Some("Wrong file."));
    assert_eq!(f.item["title"], "Voice keeps sending");
    let later = feedback_since(api.db(), minutes(1), MAX_FEEDBACK_READ)
        .await
        .unwrap();
    assert!(later.feedback.is_empty());
}

#[tokio::test]
async fn keeps_both_of_two_first_saves_made_at_once() {
    let api = Api::new().await;
    let s = seed(&api, REF_KEY, &["risk"]).await;
    let input = |extra: Value| FeedbackInput::parse(&concern(s.run, extra)).unwrap();
    let posted = input(json!({ "action": "posted-pr" }));
    let added = input(json!({ "action": "added-workspace" }));
    let accepted = input(json!({ "verdict": "accepted" }));
    let db = api.db();
    let (a, b, c) = tokio::join!(
        save_feedback(db, s.ws, s.pr, &posted, Timestamp::now()),
        save_feedback(db, s.ws, s.pr, &added, Timestamp::now()),
        save_feedback(db, s.ws, s.pr, &accepted, Timestamp::now()),
    );
    a.unwrap();
    b.unwrap();
    c.unwrap();
    let (_, list) = call(&api, "GET", &s.path(), None).await;
    let feedback = list["feedback"].as_array().unwrap();
    assert_eq!(feedback.len(), 1);
    assert_eq!(feedback[0]["verdict"], "accepted");
    let mut actions: Vec<&str> = feedback[0]["actions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap())
        .collect();
    actions.sort();
    assert_eq!(actions, ["added-workspace", "posted-pr"]);
}

#[tokio::test]
async fn refuses_a_section_the_run_didnt_write() {
    let api = Api::new().await;
    let s = seed(&api, REF_KEY, &["risk"]).await;
    let body = concern(
        s.run,
        json!({ "section": "tests", "kind": "finding", "verdict": "accepted" }),
    );
    assert_eq!(put(&api, &s.path(), body).await.0, StatusCode::BAD_REQUEST);
}

/// A mutation run of `s`'s PR. A failed or running one can have a partial `summary`.
async fn mutation_run(api: &Api, s: &Seeded, status: &str, summary: Option<Value>) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO mutation_runs (workspace_id, pr_id, ref_key, head_sha, status, instance, summary) \
         SELECT $1, $2, ref_key, 'def', $4, 'test', $3 \
         FROM review_workspace_prs WHERE id = $2 RETURNING id",
    )
    .bind(s.ws)
    .bind(s.pr)
    .bind(summary)
    .bind(status)
    .fetch_one(api.db())
    .await
    .unwrap()
}

#[tokio::test]
async fn takes_feedback_on_the_verdict_risk_level_and_impact_with_the_pr_and_run() {
    let api = Api::new().await;
    let s = seed(&api, REF_KEY, &["risk"]).await;
    for kind in ["verdict", "riskLevel", "impact"] {
        let body = concern(
            s.run,
            json!({ "kind": kind, "itemKey": kind, "verdict": "accepted" }),
        );
        let (status, saved) = put(&api, &s.path(), body).await;
        assert_eq!(status, StatusCode::OK, "{kind}: {saved}");
        assert_eq!(saved["kind"], kind);
        assert_eq!(saved["refKey"], REF_KEY);
        assert_eq!(saved["runId"], json!(s.run));
    }
}

#[tokio::test]
async fn takes_feedback_on_what_the_description_leaves_out() {
    let api = Api::new().await;
    let s = seed(&api, REF_KEY, &["claims"]).await;
    let body = concern(
        s.run,
        json!({ "section": "claims", "kind": "unclaimed", "itemKey": "k", "verdict": "rejected", "reason": "It does." }),
    );
    let (status, saved) = put(&api, &s.path(), body).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["kind"], "unclaimed");
}

#[tokio::test]
async fn takes_mutation_feedback_only_against_a_finished_mutation_run_of_the_pr() {
    let api = Api::new().await;
    let s = seed(&api, REF_KEY, &["tests"]).await;
    let other = seed(&api, "gh:o/r/2", &["tests"]).await;
    let summary = || Some(json!({ "verdict": "weak" }));
    let done = mutation_run(&api, &s, "succeeded", summary()).await;
    let body = |run: Uuid| {
        concern(
            run,
            json!({ "section": "tests", "kind": "mutation", "itemKey": "mutation", "verdict": "rejected" }),
        )
    };

    let (status, saved) = put(&api, &s.path(), body(done)).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["runId"], json!(done));
    let head: Option<String> =
        sqlx::query_scalar("SELECT head_sha FROM verification_feedback WHERE run_id = $1")
            .bind(done)
            .fetch_one(api.db())
            .await
            .unwrap();
    assert_eq!(head.as_deref(), Some("def"));

    let empty = mutation_run(&api, &s, "succeeded", None).await;
    let failed = mutation_run(&api, &s, "failed", summary()).await;
    let running = mutation_run(&api, &s, "running", summary()).await;
    let elsewhere = mutation_run(&api, &other, "succeeded", summary()).await;
    for run in [empty, failed, running, elsewhere, s.run] {
        assert_eq!(
            put(&api, &s.path(), body(run)).await.0,
            StatusCode::BAD_REQUEST
        );
    }
}

#[tokio::test]
async fn answers_404_for_a_pr_in_another_workspace_and_lists_only_the_prs_own_feedback() {
    let api = Api::new().await;
    let a = seed(&api, REF_KEY, &["risk"]).await;
    let b = seed(&api, "gh:o/r/2", &["risk"]).await;
    put(
        &api,
        &a.path(),
        concern(a.run, json!({ "verdict": "accepted" })),
    )
    .await;
    put(
        &api,
        &b.path(),
        concern(b.run, json!({ "verdict": "rejected" })),
    )
    .await;
    let crossed = format!(
        "/api/review-workspaces/{}/prs/{}/verification/feedback",
        b.ws, a.pr
    );
    assert_eq!(
        call(&api, "GET", &crossed, None).await.0,
        StatusCode::NOT_FOUND
    );
    let (_, list) = call(&api, "GET", &a.path(), None).await;
    let verdicts: Vec<&Value> = list["feedback"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| &f["verdict"])
        .collect();
    assert_eq!(verdicts, [&json!("accepted")]);
}

#[tokio::test]
async fn clears_the_rating_and_reason_with_the_verdict_and_keeps_the_latest_item_text() {
    let api = Api::new().await;
    let s = seed(&api, REF_KEY, &["risk"]).await;
    let path = s.path();
    let rerated = json!({ "verdict": "rerated", "rating": "low", "reason": "r" });
    put(&api, &path, concern(s.run, rerated)).await;
    let (_, rejected) = put(
        &api,
        &path,
        concern(s.run, json!({ "verdict": "rejected" })),
    )
    .await;
    assert_eq!(rejected["verdict"], "rejected");
    assert_eq!(rejected["rating"], Value::Null);
    assert_eq!(rejected["reason"], Value::Null);
    let (_, cleared) = put(
        &api,
        &path,
        concern(
            s.run,
            json!({
                "item": {
                    "title": "Voice keeps sending",
                    "detail": "The mic stays live after unmount.",
                    "path": "src/x.ts",
                    "line": 12
                },
                "verdict": null,
                "action": "asked"
            }),
        ),
    )
    .await;
    assert_eq!(cleared["verdict"], Value::Null);
    assert_eq!(cleared["rating"], Value::Null);
    assert_eq!(cleared["reason"], Value::Null);
    assert_eq!(cleared["actions"], json!(["asked"]));
    assert_eq!(
        cleared["item"]["detail"],
        "The mic stays live after unmount."
    );
}

#[tokio::test]
async fn gives_a_reflection_rows_with_only_an_action_and_says_when_it_cut_the_list() {
    let api = Api::new().await;
    let s = seed(&api, REF_KEY, &["risk"]).await;
    let path = s.path();
    put(&api, &path, concern(s.run, json!({ "action": "asked" }))).await;
    let newer = json!({
        "itemKey": "concern:newer",
        "item": { "title": "Newer", "detail": "" },
        "verdict": "accepted"
    });
    put(&api, &path, concern(s.run, newer)).await;
    let since = minutes(-1);
    let all = feedback_since(api.db(), since, MAX_FEEDBACK_READ)
        .await
        .unwrap();
    let asked = all
        .feedback
        .iter()
        .find(|f| f.item_key == "concern:Voice keeps sending:src/x.ts:12")
        .expect("the action-only row");
    assert_eq!(asked.verdict, None);
    assert_eq!(asked.actions, ["asked"]);
    let cut = feedback_since(api.db(), since, 1).await.unwrap();
    assert!(cut.truncated);
    let titles: Vec<&Value> = cut.feedback.iter().map(|f| &f.item["title"]).collect();
    assert_eq!(titles, [&json!("Newer")]);
}

async fn run_meta(api: &Api, run: Uuid) -> Value {
    sqlx::query_scalar("SELECT meta FROM agent_runs WHERE id = $1")
        .bind(run)
        .fetch_one(api.db())
        .await
        .unwrap()
}

#[tokio::test]
async fn keeps_when_a_runs_results_were_first_seen_and_the_rest_of_the_run() {
    let api = Api::new().await;
    let s = seed(&api, REF_KEY, &["risk"]).await;
    let first = minutes(-5);
    for at in [first, Timestamp::now()] {
        mark_viewed(api.db(), s.ws, s.pr, &[s.run], at)
            .await
            .unwrap();
    }
    let meta = run_meta(&api, s.run).await;
    assert_eq!(meta["viewedAt"], first.to_js_string());
    assert_eq!(meta["refKey"], REF_KEY);
    assert_eq!(meta["sections"], json!(["risk"]));
}

#[tokio::test]
async fn marks_only_the_prs_own_runs_as_seen() {
    let api = Api::new().await;
    let s = seed(&api, REF_KEY, &["risk"]).await;
    let other = seed(&api, "gh:o/r/2", &["risk"]).await;
    let path = s.path().replace("/feedback", "/viewed");
    let body = json!({ "runIds": [s.run, other.run] });
    let (status, _) = call(&api, "POST", &path, Some(body)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(run_meta(&api, s.run).await["viewedAt"].is_string());
    assert!(run_meta(&api, other.run).await.get("viewedAt").is_none());

    let malformed = json!({ "runIds": ["not-a-uuid"] });
    let (status, _) = call(&api, "POST", &path, Some(malformed)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn leaves_another_kind_of_run_on_the_pr_unmarked() {
    let api = Api::new().await;
    let s = seed(&api, REF_KEY, &["risk"]).await;
    let replay: Uuid = sqlx::query_scalar(
        "INSERT INTO agent_runs (kind, target_key, status, instance, meta) \
         VALUES ('verification-replay', 'replay', 'succeeded', 'test', $1) RETURNING id",
    )
    .bind(json!({ "refKey": REF_KEY }))
    .fetch_one(api.db())
    .await
    .unwrap();
    mark_viewed(api.db(), s.ws, s.pr, &[replay], Timestamp::now())
        .await
        .unwrap();
    assert_eq!(run_meta(&api, replay).await, json!({ "refKey": REF_KEY }));
}

#[tokio::test]
async fn marks_nothing_for_a_pr_named_under_another_workspace() {
    let api = Api::new().await;
    let s = seed(&api, REF_KEY, &["risk"]).await;
    let other = seed(&api, "gh:o/r/2", &["risk"]).await;
    let path = format!(
        "/api/review-workspaces/{}/prs/{}/verification/viewed",
        other.ws, s.pr
    );
    let body = json!({ "runIds": [s.run] });
    let (status, _) = call(&api, "POST", &path, Some(body)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(run_meta(&api, s.run).await.get("viewedAt").is_none());
}
