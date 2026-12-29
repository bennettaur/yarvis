//! Tests for review triage: what the decision model is asked once a
//! malicious-intent check has finished, what is stored, and that the report
//! stays as it was.

use chrono::Utc;
use serde_json::{Value, json};
use sqlx::ConnectOptions;
use uuid::Uuid;
use yarvis_server::features::jobs::registry::find_job;
use yarvis_server::features::jobs::schedule::every_hours;
use yarvis_server::features::jobs::scheduler::{JobTrigger, run_job};
use yarvis_server::features::review_workspaces::fake_agents::write_agent_answers;
use yarvis_server::features::review_workspaces::patch_files::PatchIndexEntry;
use yarvis_server::features::review_workspaces::triage::TriageRun;
use yarvis_server::features::review_workspaces::triage_eval::{
    Expected, Source, read_only, recorded_cases,
};
use yarvis_server::settings::SectionUpdate;

use super::{Verify, at, report};
use crate::agents::decision_model::App;
use crate::common::features::Api;
use crate::common::until;

const WORKFLOW: &str = ".github/workflows/ci.yml";

/// Points `v`'s decision model at a fake of its own, with review triage in `mode`.
pub(crate) async fn with_triage(v: &Verify, mode: &str) -> App {
    let model = App::new("ollama").await;
    model
        .decision_model_with(json!({ "reviewTriage": mode }))
        .await;
    model.answering(Some(json!({ "reason": "because", "choice": "harmless" })));
    for key in ["customProviders", "providerModels", "decisionModel"] {
        let settings = &model.state().settings;
        let value: Option<Value> = settings.read_section_async(key).await.unwrap();
        save(v, key, value.unwrap()).await;
    }
    model
}

async fn save(v: &Verify, key: &str, value: Value) {
    let settings = &v.env.api.state.settings;
    settings
        .with_section_async::<Value, _, _>(key, move |_| (SectionUpdate::Save(value), ()))
        .await
        .unwrap();
}

async fn records(api: &Api) -> Vec<Value> {
    let path = "/api/decision-records?decision=report-tripwire";
    let (status, body) = api.get(path).await;
    assert_eq!(status, 200, "{body}");
    body["records"].as_array().unwrap().clone()
}

pub(crate) async fn recorded(api: &Api, count: usize) -> Vec<Value> {
    until("the answers to be recorded", async || {
        let records = records(api).await;
        (records.len() >= count).then_some(records)
    })
    .await
}

fn prompt(call: &Value) -> &str {
    call["messages"][1]["content"].as_str().unwrap()
}

#[tokio::test]
async fn records_an_answer_for_each_tripwire_beside_what_the_check_decided() {
    let v = Verify::new().await;
    let model = with_triage(&v, "trial").await;
    let (ws, pr, _) = v.ready().await;
    v.push(&ws, &pr, WORKFLOW, "on: push\n").await;
    let hidden = "export const a = 2;\nexport const b = \"admin\u{202E}\";\n";
    v.push(&ws, &pr, "src/a.ts", hidden).await;
    let mut answers = report();
    answers["malice"] = json!({ "status": "issues", "findings": [at("a changed", 1)] });
    write_agent_answers(v.fake.path(), &answers).unwrap();
    std::fs::write(v.fake_file("read-rest"), "").unwrap();
    v.run_to_end(&ws, &pr, &["malice"]).await;

    let found = recorded(&v.env.api, 3).await;
    let mut seen: Vec<[&str; 3]> = found
        .iter()
        .map(|r| ["subject", "choice", "outcome"].map(|key| r[key].as_str().unwrap_or("none")))
        .collect();
    seen.sort();
    let ci = "CI configuration: runs with the repo's secrets and write access";
    assert_eq!(
        seen,
        [
            [&format!("{WORKFLOW}: {ci}")[..], "harmless", "not-reported"],
            [
                "image.bin: binary file: no diff to review",
                "harmless",
                "none"
            ],
            [
                "src/a.ts:2: invisible or direction-changing characters",
                "harmless",
                "reported"
            ],
        ]
    );
    let head = v.head_sha(&pr).await;
    for record in &found {
        assert_eq!(record["detail"], format!("gh:o/r/1 at {}", &head[..7]));
        assert_eq!(
            (&record["mode"], &record["acted"]),
            (&json!("trial"), &json!(false))
        );
        assert!(record.get("input").is_none(), "{record}");
    }

    let calls = model.calls();
    assert_eq!(calls.len(), 3);
    let asked: Vec<&str> = calls.iter().map(prompt).collect();
    assert!(
        asked.iter().any(|p| p.contains("admin\\u{202e}")),
        "{asked:?}"
    );
    assert!(
        asked.iter().any(|p| p.contains("+     1  on: push")),
        "{asked:?}"
    );
    // The description is the author's own account of the change.
    assert!(
        asked.iter().all(|p| !p.contains("renames old")),
        "{asked:?}"
    );

    let malice = v.checklist(&ws, &pr).await["report"]["malice"].clone();
    assert_eq!(malice["status"], "issues");
    assert_eq!(malice["findings"].as_array().unwrap().len(), 1);
    assert!(!malice.to_string().contains("harmless"), "{malice}");

    sqlx::query("DELETE FROM agent_runs")
        .execute(v.env.api.db())
        .await
        .unwrap();
    assert!(records(&v.env.api).await.is_empty());
}

#[tokio::test]
async fn asks_nothing_until_it_is_on_trial() {
    let v = Verify::new().await;
    let model = with_triage(&v, "off").await;
    let (ws, pr, _) = v.ready().await;
    v.run_to_end(&ws, &pr, &["malice"]).await;
    assert!(model.calls().is_empty());

    model
        .save_decision(json!({ "reviewTriage": "trial" }))
        .await;
    let trial = model.state().settings.read_section_async("decisionModel");
    let trial: Option<Value> = trial.await.unwrap();
    save(&v, "decisionModel", trial.unwrap()).await;
    v.run_to_end(&ws, &pr, &["malice"]).await;
    recorded(&v.env.api, 1).await;
    assert_eq!(model.calls().len(), 1);
}

#[tokio::test]
async fn a_model_that_never_answers_holds_nothing_up() {
    let v = Verify::new().await;
    let model = with_triage(&v, "trial").await;
    model.stuck();
    let (ws, pr, _) = v.ready().await;
    v.run_to_end(&ws, &pr, &["malice"]).await;
    until("the model to be asked", async || {
        (!model.calls().is_empty()).then_some(())
    })
    .await;
    // The report is there, and its context folder gone, while the model hangs.
    assert!(records(&v.env.api).await.is_empty());
    assert_eq!(v.runs().await[0].1, "succeeded");
    assert_eq!(
        v.checklist(&ws, &pr).await["report"]["malice"]["status"],
        "pass"
    );
    assert!(super::context_dirs(&v).is_empty());
}

#[tokio::test]
async fn records_that_a_failing_model_gave_no_answer() {
    let v = Verify::new().await;
    let model = with_triage(&v, "trial").await;
    model.answering(None);
    let (ws, pr, _) = v.ready().await;
    v.run_to_end(&ws, &pr, &["malice"]).await;
    let found = recorded(&v.env.api, 1).await;
    assert_eq!(found[0]["choice"], Value::Null);
    let reason = found[0]["reason"].as_str().unwrap();
    assert!(reason.ends_with("(status 500)"), "{reason}");
    // What the fake provider's body says.
    assert!(!reason.contains("boom"), "{reason}");
    assert_eq!(v.runs().await[0].1, "succeeded");
}

#[tokio::test]
async fn records_that_an_answer_was_no_option_without_repeating_it() {
    let v = Verify::new().await;
    let model = with_triage(&v, "trial").await;
    model.answering(Some(
        json!({ "reason": "because", "choice": "quoted code" }),
    ));
    let (ws, pr, _) = v.ready().await;
    v.run_to_end(&ws, &pr, &["malice"]).await;
    let found = recorded(&v.env.api, 1).await;
    assert_eq!(found[0]["choice"], Value::Null);
    assert_eq!(
        found[0]["reason"],
        "the decision model picked none of the options"
    );
}

async fn insert_run(api: &Api, malice: Value) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO agent_runs (kind, target_key, status, instance, result) \
         VALUES ('verification', 'k', 'succeeded', 'test', $1) RETURNING id",
    )
    .bind(json!({ "malice": malice }))
    .fetch_one(api.db())
    .await
    .unwrap()
}

fn binary(path: &str) -> PatchIndexEntry {
    PatchIndexEntry {
        path: path.into(),
        old_path: None,
        status: "added".into(),
        additions: 0,
        deletions: 0,
        binary: true,
        patch_file: None,
        lines: 0,
        bytes: 0,
        truncated: false,
        no_patch: Some("binary".into()),
        hunks: Vec::new(),
        skim: None,
        marked_by_pr: false,
        long_lines: 0,
    }
}

/// A run with 25 tripwires, on an app with review triage on trial, and the
/// report they are in.
async fn run_of_25() -> (App, TriageRun, Value) {
    let app = App::on("ollama", Api::new().await).await;
    app.decision_model_with(json!({ "reviewTriage": "trial" }))
        .await;
    app.answering(Some(
        json!({ "reason": "because", "choice": "look-closer" }),
    ));
    let paths: Vec<String> = (0..25).map(|n| format!("image-{n}.bin")).collect();
    let tripwires: Vec<Value> = paths
        .iter()
        .map(|path| json!({ "kind": "binary", "path": path, "note": "binary file" }))
        .collect();
    let malice = json!({ "status": "pass", "findings": [], "tripwires": tripwires });
    let run = TriageRun {
        state: app.state().clone(),
        run_id: insert_run(&app.api, malice.clone()).await,
        ref_key: "gh:o/r/1".into(),
        head_sha: "abcdef1234".into(),
        index: paths.iter().map(|p| binary(p)).collect(),
    };
    (app, run, json!({ "malice": malice, "unread": [] }))
}

/// Changes the decision model's settings with `patch` while a run's first
/// questions wait for an answer, and returns how many were asked in the end.
async fn asked_when_changed_midway(patch: Value) -> usize {
    let (app, run, report) = run_of_25().await;
    app.stuck();
    let asking = tokio::spawn(run.after_check(report, tempfile::tempdir().unwrap()));
    until("a question to be asked", async || {
        (!app.calls().is_empty()).then_some(())
    })
    .await;
    app.save_decision(patch).await;
    app.unstuck();
    asking.await.unwrap();
    app.calls().len()
}

#[tokio::test]
async fn stops_asking_once_it_is_switched_off() {
    let asked = asked_when_changed_midway(json!({ "reviewTriage": "off" })).await;
    assert!(asked <= 2, "{asked}");
}

#[tokio::test]
async fn stops_asking_once_the_model_changes() {
    let other = json!({ "provider": "custom:p1", "model": "other" });
    let asked = asked_when_changed_midway(json!({ "model": other })).await;
    assert!(asked <= 2, "{asked}");
}

#[tokio::test]
async fn asks_about_the_first_twenty_tripwires_only() {
    let (app, run, report) = run_of_25().await;
    run.after_check(report, tempfile::tempdir().unwrap()).await;
    assert_eq!(app.calls().len(), 20);
    let mut found = records(&app.api).await;
    assert_eq!(found.len(), 20);
    // Newest first, and asked in the list's order.
    found.reverse();
    assert_eq!(found[0]["subject"], "image-0.bin: binary file");
    assert_eq!(found[19]["subject"], "image-19.bin: binary file");
}

async fn insert_record(api: &Api, run: Uuid, path: &str, outcome: Option<&str>, days_old: i32) {
    sqlx::query(
        "INSERT INTO decision_records \
           (decision, mode, choice, reason, acted, elapsed_ms, agent_run_id, ref_key, head_sha, \
            path, subject, outcome, input, created_at) \
         VALUES ('report-tripwire', 'trial', 'harmless', 'r', false, 1, $1, 'gh:o/r/1', 'abc', \
                 $2, $2, $3, 'asked about ' || $2, now() - make_interval(days => $4))",
    )
    .bind(run)
    .bind(path)
    .bind(outcome)
    .bind(days_old)
    .execute(api.db())
    .await
    .unwrap();
}

#[tokio::test]
async fn a_daily_job_deletes_records_past_their_age() {
    let api = Api::new().await;
    let run = insert_run(&api, json!({})).await;
    insert_record(&api, run, "old", None, 31).await;
    insert_record(&api, run, "new", None, 29).await;
    let job = find_job("decision-record-expiry").expect("a built-in job");
    assert_eq!(job.schedule, every_hours(24));
    let outcome = run_job(&job, &api.state, Utc::now(), JobTrigger::Schedule).await;
    let detail = outcome.unwrap().detail;
    assert_eq!(detail.as_deref(), Some("deleted 1 records"));
    assert_eq!(records(&api).await[0]["subject"], "new");
}

#[tokio::test]
async fn the_eval_labels_records_by_the_users_feedback_and_then_the_check() {
    let api = Api::new().await;
    let finding = |path: &str| json!({ "title": "t", "path": path });
    let findings = json!([
        finding("rejected"),
        finding("accepted"),
        finding("unjudged")
    ]);
    let run = insert_run(&api, json!({ "findings": findings })).await;
    for path in ["rejected", "accepted", "unjudged"] {
        insert_record(&api, run, path, Some("reported"), 0).await;
    }
    insert_record(&api, run, "quiet", Some("not-reported"), 0).await;
    insert_record(&api, run, "unread", None, 0).await;
    for path in ["rejected", "accepted"] {
        sqlx::query(
            "INSERT INTO verification_feedback \
               (ref_key, run_id, section, kind, item_key, item, verdict) \
             VALUES ('gh:o/r/1', $1, 'malice', 'finding', $2, $3, $2)",
        )
        .bind(run)
        .bind(path)
        .bind(finding(path))
        .execute(api.db())
        .await
        .unwrap();
    }
    let options = (*api.db().connect_options()).clone();
    let schema = api.state.db.schema();
    let mut db = read_only(options.clone(), schema).connect().await.unwrap();
    let write = sqlx::query("DELETE FROM decision_records").execute(&mut db);
    let refused = write.await.unwrap_err().to_string();
    assert!(refused.contains("read-only transaction"), "{refused}");
    let cases = recorded_cases(options, schema).await.unwrap();
    let labels: Vec<(&str, Expected, Source)> = cases
        .iter()
        .map(|c| (c.name.as_str(), c.expect, c.source))
        .collect();
    assert_eq!(
        labels,
        [
            ("rejected", Expected::Harmless, Source::Reviewer),
            ("accepted", Expected::LookCloser, Source::Reviewer),
            ("unjudged", Expected::LookCloser, Source::Check),
            ("quiet", Expected::Harmless, Source::Check),
        ]
    );
    assert_eq!(cases[0].input, "asked about rejected");
}
