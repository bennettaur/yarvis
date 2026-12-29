//! Tests for the verification reports: what a period counts, and the routes.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::http::StatusCode;
use chrono::{DateTime, Duration, FixedOffset, Utc};
use serde_json::{Value, json};
use uuid::Uuid;
use yarvis_forge::types::pr::{PrRef, ReviewThread};
use yarvis_git::FakeGitRunner;
use yarvis_git::GitRunResult;
use yarvis_git::runner::{exit, stdout};
use yarvis_server::features::agent_runs::service::RunDeps;
use yarvis_server::features::attention::service::{AttentionStatus, ListAttention, list_attention};
use yarvis_server::features::improvements::service::{
    NewSuggestion, SuggestedBy, SuggestionKind, save_suggestion,
};
use yarvis_server::features::pr::models::{DEFAULT_REREVIEW_RUN_CONFIG, RereviewRunConfig};
use yarvis_server::features::review_workspaces::rereview::run::RereviewDeps;
use yarvis_server::features::review_workspaces::rereview::{ProviderIdentity, RereviewDetail};
use yarvis_server::features::verification_reports::missed::add_comments;
use yarvis_server::features::verification_reports::numbers::{
    Outcome, ReportNumbers, gather_numbers,
};
use yarvis_server::features::verification_reports::own_prs::linked_prs;
use yarvis_server::features::verification_reports::period::{Period, ReportSchedule};
use yarvis_server::features::verification_reports::service::{
    DueReport, ReportSettings, make_due_report, make_report_now, mark_opened, read_comments_again,
    retry_suggestions, save_settings,
};
use yarvis_server::features::workspaces::State;

use crate::claude_tasks::{DISPATCHER, result_line};
use crate::common::features::Api;
use crate::jobs_bodies::github_review_sync::{answer, fake_github};

const PR: &str = "gh:acme/web/7";

/// A Tuesday, so the week before last Monday is finished.
fn now() -> DateTime<Utc> {
    "2026-03-17T12:00:00Z".parse().unwrap()
}

/// `days` before the end of the week the report covers.
fn ago(days: i64) -> DateTime<Utc> {
    now() - Duration::days(1 + days)
}

fn week() -> Period {
    Period {
        start: ago(7),
        end: ago(0),
    }
}

fn finding(title: &str, path: &str) -> Value {
    json!({ "title": title, "detail": "", "severity": "high", "path": path, "line": 4 })
}

/// A finished run of the bugs check.
async fn run(
    api: &Api,
    pr: &str,
    head: &str,
    at: DateTime<Utc>,
    viewed: bool,
    findings: Value,
) -> Uuid {
    let mut meta = json!({ "refKey": pr, "headSha": head, "sections": ["bugs"], "format": 2 });
    if viewed {
        meta["viewedAt"] = at.to_rfc3339().into();
    }
    sqlx::query_scalar(
        "INSERT INTO agent_runs \
           (kind, target_key, status, instance, meta, result, cost_usd, started_at, finished_at) \
         VALUES ('verification-report', $1, 'succeeded', 'main', $2, $3, 0.5, $4, $4) RETURNING id",
    )
    .bind(pr)
    .bind(meta)
    .bind(json!({ "bugs": { "status": "issues", "findings": findings } }))
    .bind(at)
    .fetch_one(api.db())
    .await
    .unwrap()
}

/// Records that a run's result was reused at a later commit.
async fn reuse(api: &Api, run: Uuid, head: &str, at: DateTime<Utc>) {
    sqlx::query(
        "UPDATE agent_runs SET meta = jsonb_set(meta, '{holdsAt}', \
           coalesce(meta->'holdsAt', '[]') || $2) WHERE id = $1",
    )
    .bind(run)
    .bind(json!([{ "head": head, "at": at.to_rfc3339() }]))
    .execute(api.db())
    .await
    .unwrap();
}

async fn event(api: &Api, kind: &str, pr: &str, at: DateTime<Utc>) {
    sqlx::query("INSERT INTO events (type, payload, occurred_at) VALUES ($1, $2, $3)")
        .bind(kind)
        .bind(json!({ "ref": pr }))
        .bind(at)
        .execute(api.db())
        .await
        .unwrap();
}

async fn mark(api: &Api, pr: &str, head: &str, at: DateTime<Utc>) {
    sqlx::query(
        "INSERT INTO pr_review_marks (ref_key, head_sha, source, created_at) \
         VALUES ($1, $2, 'comment', $3)",
    )
    .bind(pr)
    .bind(head)
    .bind(at)
    .execute(api.db())
    .await
    .unwrap();
}

/// The user's answer to something `run` said, on the first PR.
async fn feedback(
    api: &Api,
    (run, head, at): (Uuid, &str, DateTime<Utc>),
    (section, kind, item): (&str, &str, Value),
    verdict: &str,
    reason: &str,
) {
    sqlx::query(
        "INSERT INTO verification_feedback \
           (ref_key, run_id, head_sha, section, kind, item_key, item, verdict, reason, \
            created_at, updated_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, nullif($9, ''), $10, $10)",
    )
    .bind(PR)
    .bind(run)
    .bind(head)
    .bind(section)
    .bind(kind)
    .bind(item["title"].as_str().unwrap())
    .bind(&item)
    .bind(verdict)
    .bind(reason)
    .bind(at)
    .execute(api.db())
    .await
    .unwrap();
}

/// The provider with these PRs' comments, and no others.
struct Provider {
    viewer: Result<ProviderIdentity, String>,
    details: HashMap<&'static str, Result<RereviewDetail, String>>,
}

#[async_trait]
impl RereviewDeps for Provider {
    async fn load_detail(&self, pr: &PrRef) -> Result<RereviewDetail, String> {
        let detail = self.details.get(pr.key().as_str()).cloned();
        detail.unwrap_or_else(|| Ok(RereviewDetail::default()))
    }

    async fn viewer(&self, _pr: &PrRef) -> Result<ProviderIdentity, String> {
        self.viewer.clone()
    }

    async fn settings(&self) -> Result<RereviewRunConfig, String> {
        Ok(DEFAULT_REREVIEW_RUN_CONFIG)
    }
}

fn no_comments() -> Provider {
    Provider {
        viewer: Ok(ProviderIdentity::login("me")),
        details: HashMap::new(),
    }
}

/// A review thread by its first comment, on line 40 of a file no check names
/// unless `change` says otherwise.
fn thread(author: &str, body: &str, at: DateTime<Utc>, change: Value) -> ReviewThread {
    let mut thread = json!({
        "id": body, "path": "src/z.ts", "line": 40, "side": "RIGHT",
        "isResolved": false, "isOutdated": false,
        "canReply": true, "canResolve": true, "canUnresolve": false,
        "comments": [{ "id": body, "author": author, "body": body, "createdAt": at.to_rfc3339() }],
    });
    for (key, value) in change.as_object().into_iter().flatten() {
        thread[key] = value.clone();
    }
    serde_json::from_value(thread).unwrap()
}

/// What the report on the week says the checks missed, and the PRs whose
/// comments it couldn't read.
async fn missed(api: &Api, provider: &Provider) -> (Vec<String>, Vec<String>) {
    let (mut numbers, prs) = gather_numbers(api.db(), week()).await.unwrap();
    add_comments(&mut numbers, &prs, &[], provider).await;
    let comments = numbers.missed.into_iter().map(|m| m.comment).collect();
    (comments, numbers.comments_unread)
}

async fn numbers(api: &Api) -> ReportNumbers {
    gather_numbers(api.db(), week()).await.unwrap().0
}

async fn problems(api: &Api) -> Vec<String> {
    let numbers = numbers(api).await;
    numbers.items.into_iter().map(|i| i.title).collect()
}

/// A PR approved two days before the week's end, with one finding.
async fn approved_pr(api: &Api) {
    let found = json!([finding("Retry drops the last item", "src/a.ts")]);
    run(api, PR, "bbb", ago(3), true, found).await;
    event(api, "pr.approved", PR, ago(2)).await;
}

#[tokio::test]
async fn a_problem_posted_on_an_earlier_commit_counts_after_the_fix() {
    let api = Api::new().await;
    let retry = finding("Retry drops the last item", "src/a.ts");
    let token = finding("Token is written to the log", "src/b.ts");
    let first = run(&api, PR, "aaa", ago(5), true, json!([&retry, &token])).await;
    let first = (first, "aaa", ago(5));
    let bug = |item: &Value| ("bugs", "finding", item.clone());
    feedback(&api, first, bug(&retry), "accepted", "").await;
    feedback(&api, first, bug(&token), "rejected", "It's a test token").await;
    let slow = finding("Loop queries once per row", "src/c.ts");
    run(&api, PR, "bbb", ago(3), true, json!([slow, token])).await;
    event(&api, "pr.approved", PR, ago(2)).await;

    let numbers = numbers(&api).await;
    let outcomes: Vec<_> = numbers
        .items
        .iter()
        .map(|i| (i.title.as_str(), i.outcome))
        .collect();
    assert_eq!(
        outcomes,
        [
            ("Loop queries once per row", Outcome::Ignored),
            ("Token is written to the log", Outcome::Rejected),
            ("Retry drops the last item", Outcome::Real),
        ]
    );
    assert_eq!(
        numbers.summary(),
        "1 PR decided. The checks raised 3 items: 1 real, 1 rejected, 1 ignored. $1.00."
    );
    let reasons: Vec<_> = numbers
        .reasons
        .iter()
        .map(|r| (r.check.as_str(), r.pr.as_str(), r.reason.as_str()))
        .collect();
    assert_eq!(reasons, [("Bugs", "acme/web#7", "It's a test token")]);
}

#[tokio::test]
async fn a_commit_whose_draft_comment_was_decided_counts() {
    let api = Api::new().await;
    let found = json!([finding("Token is written to the log", "src/b.ts")]);
    run(&api, PR, "aaa", ago(5), true, found).await;
    sqlx::query(
        "INSERT INTO review_drafts (ref_key, source, source_key, label, path, line, head_sha, \
                                    title, body, status, outcome, posted_at) \
         VALUES ($1, 'verification', 'bugs:x', 'Bugs', 'src/b.ts', 4, 'aaa', \
                 'Token is written to the log', 'b', 'posted', 'posted', $2)",
    )
    .bind(PR)
    .bind(ago(5))
    .execute(api.db())
    .await
    .unwrap();
    approved_pr(&api).await;

    let numbers = numbers(&api).await;
    let outcomes: Vec<_> = numbers.items.iter().map(|i| i.outcome).collect();
    assert_eq!(outcomes, [Outcome::Ignored, Outcome::Real]);
}

#[tokio::test]
async fn a_decision_on_a_commit_with_no_report_counts_the_newest_that_had_one() {
    let api = Api::new().await;
    approved_pr(&api).await;
    let failed = run(
        &api,
        PR,
        "ccc",
        ago(3) + Duration::hours(1),
        false,
        json!([]),
    )
    .await;
    sqlx::query("UPDATE agent_runs SET status = 'failed', result = NULL WHERE id = $1")
        .bind(failed)
        .execute(api.db())
        .await
        .unwrap();
    assert_eq!(problems(&api).await, ["Retry drops the last item"]);
    // The approval recorded its own commit, which was never checked.
    mark(&api, PR, "ddd", ago(2)).await;
    assert_eq!(problems(&api).await, ["Retry drops the last item"]);
}

#[tokio::test]
async fn a_commit_counted_in_an_earlier_period_isnt_counted_again() {
    let api = Api::new().await;
    let old = json!([finding("Token is written to the log", "src/b.ts")]);
    let first = run(&api, PR, "000", ago(12), true, json!([])).await;
    mark(&api, PR, "000", ago(11)).await;
    run(&api, PR, "aaa", ago(10), true, old).await;
    mark(&api, PR, "aaa", ago(9)).await;
    event(&api, "pr.changes_requested", PR, ago(9)).await;
    // An answer given since, on a commit that decision counted.
    let loops = finding("Loop reads past the end", "src/c.ts");
    let answered = (first, "000", ago(4));
    feedback(&api, answered, ("bugs", "finding", loops), "rejected", "").await;
    approved_pr(&api).await;
    assert_eq!(problems(&api).await, ["Retry drops the last item"]);
}

#[tokio::test]
async fn merging_what_was_approved_in_an_earlier_period_adds_nothing() {
    for is_marked in [true, false] {
        let api = Api::new().await;
        let found = json!([finding("Token is written to the log", "src/b.ts")]);
        let report = run(&api, PR, "aaa", ago(10), true, found.clone()).await;
        event(&api, "pr.approved", PR, ago(9)).await;
        if is_marked {
            mark(&api, PR, "aaa", ago(9)).await;
        }
        // Answered after the approval, on the commit it already counted.
        let risk = json!({ "title": "Low risk", "rating": "low" });
        let answered = (report, "aaa", ago(4));
        feedback(&api, answered, ("risk", "riskLevel", risk), "accepted", "").await;
        event(&api, "pr.merged", PR, ago(2)).await;

        let numbers = numbers(&api).await;
        assert_eq!((numbers.prs.len(), numbers.items.len()), (0, 0));
        assert!(numbers.agreement.iter().all(|a| a.answered == 0));
        assert_eq!(numbers.cost_usd, 0.0);
    }
}

#[tokio::test]
async fn only_what_was_there_at_the_decision_counts() {
    let api = Api::new().await;
    let report = run(
        &api,
        PR,
        "aaa",
        ago(3),
        false,
        json!([finding("Retry drops the last item", "src/a.ts")]),
    )
    .await;
    event(&api, "pr.merged", PR, ago(2)).await;
    // So that an unopened report is one, rather than from before it was recorded.
    run(&api, "gh:acme/web/9", "zzz", ago(6), true, json!([])).await;
    sqlx::query("UPDATE agent_runs SET meta = meta || jsonb_build_object('viewedAt', $2::text) WHERE id = $1")
        .bind(report)
        .bind(ago(1).to_rfc3339())
        .execute(api.db())
        .await
        .unwrap();
    // One that finished only after the merge, on the same commit and on a newer one.
    let late = || json!([finding("Token is written to the log", "src/b.ts")]);
    run(&api, PR, "aaa", ago(1), true, late()).await;
    run(&api, PR, "bbb", ago(1), true, late()).await;

    let numbers = numbers(&api).await;
    let items: Vec<_> = numbers
        .items
        .iter()
        .map(|i| (i.title.as_str(), i.outcome))
        .collect();
    assert_eq!(items, [("Retry drops the last item", Outcome::NotOpened)]);
    assert_eq!(numbers.cost_usd, 0.5);
}

async fn raised(api: &Api) -> (Vec<(String, Outcome)>, f64) {
    let (numbers, _) = gather_numbers(api.db(), week()).await.unwrap();
    let items = numbers.items.into_iter().map(|i| (i.title, i.outcome));
    (items.collect(), numbers.cost_usd)
}

#[tokio::test]
async fn a_result_reused_at_the_reviewed_commit_counts_there_once() {
    let api = Api::new().await;
    let retry = finding("Retry drops the last item", "src/a.ts");
    let token = finding("Token is written to the log", "src/b.ts");
    let report = run(&api, PR, "aaa", ago(5), true, json!([&retry, &token])).await;
    reuse(&api, report, "bbb", ago(4)).await;
    // Given on bbb, but stored under the commit the run ran at.
    let bug = ("bugs", "finding", retry);
    feedback(&api, (report, "aaa", ago(3)), bug, "accepted", "").await;
    let looked = run(&api, PR, "aaa", ago(5), true, json!([])).await;
    sqlx::query("UPDATE agent_runs SET kind = 'prevention-suggestions' WHERE id = $1")
        .bind(looked)
        .execute(api.db())
        .await
        .unwrap();
    mark(&api, PR, "bbb", ago(2)).await;
    event(&api, "pr.approved", PR, ago(2)).await;

    let counted = (
        vec![
            ("Retry drops the last item".into(), Outcome::Real),
            ("Token is written to the log".into(), Outcome::Ignored),
        ],
        1.0,
    );
    assert_eq!(raised(&api).await, counted);
    mark(&api, PR, "aaa", ago(5)).await;
    assert_eq!(raised(&api).await, counted);
}

#[tokio::test]
async fn a_result_reused_after_a_decision_counts_again_but_not_its_cost() {
    let api = Api::new().await;
    let retry = finding("Retry drops the last item", "src/a.ts");
    let report = run(&api, PR, "aaa", ago(10), true, json!([&retry])).await;
    let bug = ("bugs", "finding", retry);
    feedback(&api, (report, "aaa", ago(9)), bug, "rejected", "").await;
    let judged = |rating: &str| json!({ "title": rating, "rating": rating });
    let risk = ("risk", "riskLevel", judged("low"));
    feedback(&api, (report, "aaa", ago(9)), risk, "accepted", "").await;
    event(&api, "pr.changes_requested", PR, ago(8)).await;

    reuse(&api, report, "bbb", ago(4)).await;
    event(&api, "pr.approved", PR, ago(2)).await;
    assert_eq!(problems(&api).await, ["Retry drops the last item"]);
    let verdict = ("summary", "verdict", judged("ready"));
    feedback(&api, (report, "aaa", ago(3)), verdict, "accepted", "").await;

    let (numbers, _) = gather_numbers(api.db(), week()).await.unwrap();
    assert_eq!(numbers.prs.len(), 1);
    assert_eq!(numbers.items[0].outcome, Outcome::Rejected);
    assert_eq!(numbers.cost_usd, 0.0);
    // The risk answer was given on the commit the first decision counted.
    let answered: Vec<_> = numbers.agreement.iter().map(|a| a.answered).collect();
    assert_eq!(answered, [1, 0, 0, 0]);
}

#[tokio::test]
async fn an_answer_to_a_reused_result_is_about_the_commit_it_was_given_on() {
    // Fixed on the next commit, or no longer reported by a new run on the same one.
    for next in ["ccc", "bbb"] {
        let api = Api::new().await;
        let retry = finding("Retry drops the last item", "src/a.ts");
        let report = run(&api, PR, "aaa", ago(10), true, json!([&retry])).await;
        event(&api, "pr.changes_requested", PR, ago(8)).await;
        reuse(&api, report, "bbb", ago(5)).await;
        let bug = ("bugs", "finding", retry);
        feedback(&api, (report, "aaa", ago(4)), bug, "accepted", "").await;
        run(&api, PR, next, ago(3), true, json!([])).await;
        event(&api, "pr.approved", PR, ago(2)).await;

        let counted = vec![("Retry drops the last item".into(), Outcome::Real)];
        assert_eq!(raised(&api).await, (counted, 0.5), "{next}");
    }
}

#[tokio::test]
async fn a_result_reused_after_the_decision_wasnt_part_of_it() {
    let api = Api::new().await;
    let retry = finding("Retry drops the last item", "src/a.ts");
    let bugs = run(&api, PR, "aaa", ago(5), true, json!([retry])).await;
    let token = finding("Token is written to the log", "src/b.ts");
    let decided_on = run(&api, PR, "bbb", ago(3), true, json!([token])).await;
    sqlx::query(
        "UPDATE agent_runs SET meta = jsonb_set(meta, '{sections}', '[\"tests\"]'), \
           result = jsonb_build_object('tests', result->'bugs') WHERE id = $1",
    )
    .bind(decided_on)
    .execute(api.db())
    .await
    .unwrap();
    event(&api, "pr.approved", PR, ago(2)).await;
    reuse(&api, bugs, "bbb", ago(1)).await;
    assert_eq!(problems(&api).await, ["Token is written to the log"]);
}

#[tokio::test]
async fn an_old_answer_counts_only_for_the_result_that_was_reused() {
    let api = Api::new().await;
    let retry = finding("Retry drops the last item", "src/a.ts");
    let bugs = run(&api, PR, "aaa", ago(10), true, json!([&retry])).await;
    let bug = ("bugs", "finding", retry.clone());
    feedback(&api, (bugs, "aaa", ago(9)), bug, "accepted", "").await;
    let tests = run(&api, PR, "aaa", ago(10), true, json!([])).await;
    sqlx::query(
        "UPDATE agent_runs SET meta = jsonb_set(meta, '{sections}', '[\"tests\"]'), \
           result = jsonb_build_object('tests', result->'bugs') WHERE id = $1",
    )
    .bind(tests)
    .execute(api.db())
    .await
    .unwrap();
    event(&api, "pr.changes_requested", PR, ago(8)).await;

    reuse(&api, tests, "bbb", ago(4)).await;
    run(&api, PR, "bbb", ago(3), true, json!([retry])).await;
    event(&api, "pr.approved", PR, ago(2)).await;

    let counted = vec![("Retry drops the last item".into(), Outcome::Ignored)];
    assert_eq!(raised(&api).await, (counted, 0.5));
}

#[tokio::test]
async fn looking_for_a_way_to_stop_a_finding_adds_its_cost_and_nothing_else() {
    let api = Api::new().await;
    approved_pr(&api).await;
    let before = numbers(&api).await;

    let found = || json!([finding("Token is written to the log", "src/b.ts")]);
    // On the approved commit, on one that isn't counted, and after the approval.
    for (head, at) in [("bbb", ago(3)), ("aaa", ago(4)), ("bbb", ago(1))] {
        let looked = run(&api, PR, head, at, true, found()).await;
        sqlx::query("UPDATE agent_runs SET kind = 'prevention-suggestions' WHERE id = $1")
            .bind(looked)
            .execute(api.db())
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO prevention_suggestions (repo_key, ref_key, head_sha, run_id, kind, \
               change, findings, joined_check, past_cases, false_alarms, security_evidence, \
               status, decided_at) \
             VALUES ('gh:acme/web', $1, $2, $3, 'test', 'Check the log for tokens', '[]', '{}', \
               '[]', '[]', false, 'dismissed', $4)",
        )
        .bind(PR)
        .bind(head)
        .bind(looked)
        .bind(at)
        .execute(api.db())
        .await
        .unwrap();
    }

    let mut after = numbers(&api).await;
    assert_eq!(after.cost_usd, before.cost_usd + 0.5);
    after.cost_usd = before.cost_usd;
    assert_eq!(
        serde_json::to_value(after).unwrap(),
        serde_json::to_value(before).unwrap()
    );
}

#[tokio::test]
async fn taking_back_an_azure_vote_isnt_a_decision() {
    let api = Api::new().await;
    let pr = "az:acme/shop/web/7";
    let vote = async |vote: i64, at: DateTime<Utc>| {
        sqlx::query("INSERT INTO events (type, payload, occurred_at) VALUES ($1, $2, $3)")
            .bind("pr.changes_requested")
            .bind(json!({ "ref": pr, "vote": vote }))
            .bind(at)
            .execute(api.db())
            .await
            .unwrap();
    };
    let found = json!([finding("Retry drops the last item", "src/a.ts")]);
    run(&api, pr, "aaa", ago(9), true, found).await;
    vote(0, ago(8)).await;
    vote(0, ago(4)).await;
    assert!(problems(&api).await.is_empty());
    // The one before the period doesn't make this commit an old one either.
    vote(-10, ago(3)).await;
    assert_eq!(problems(&api).await, ["Retry drops the last item"]);
}

#[tokio::test]
async fn a_verdict_counts_once_per_commit_wherever_it_was_answered() {
    let api = Api::new().await;
    let report = run(&api, PR, "aaa", ago(5), true, json!([])).await;
    let verdict = |rating: &str| json!({ "title": rating, "rating": rating });
    let at = |days: i64| (report, "aaa", ago(days));
    let said = ("summary", "verdict", verdict("changes_needed"));
    feedback(&api, at(5), said, "rejected", "").await;
    let said = ("risk", "verdict", verdict("ready"));
    feedback(&api, at(4), said, "accepted", "").await;
    let survived = ("tests", "mutation", json!({ "title": "2 survived" }));
    feedback(&api, at(4), survived, "rejected", "Both are logging").await;
    event(&api, "pr.approved", PR, ago(2)).await;

    let numbers = numbers(&api).await;
    let verdicts = &numbers.agreement[0];
    assert_eq!((verdicts.answered, verdicts.agreed), (1, 1));
    assert_eq!(numbers.reasons[0].check, "Mutation testing");
}

#[tokio::test]
async fn an_unopened_report_isnt_ignored_and_one_from_before_opens_were_recorded_is_unknown() {
    let api = Api::new().await;
    let found = || json!([finding("Retry drops the last item", "src/a.ts")]);
    let (before, opened, unopened) = ("gh:acme/web/1", "gh:acme/web/2", "gh:acme/web/3");
    run(&api, before, "aaa", ago(6), false, found()).await;
    event(&api, "pr.merged", before, ago(6)).await;
    run(&api, opened, "bbb", ago(4), true, found()).await;
    event(&api, "pr.merged", opened, ago(3)).await;
    run(&api, unopened, "ccc", ago(4), false, found()).await;
    event(&api, "pr.merged", unopened, ago(2)).await;
    // Decided without a report.
    event(&api, "pr.approved", "gh:acme/web/5", ago(4)).await;

    let numbers = numbers(&api).await;
    let outcomes: Vec<_> = numbers
        .items
        .iter()
        .map(|i| (i.pr.as_str(), i.outcome))
        .collect();
    assert_eq!(
        outcomes,
        [
            ("acme/web#3", Outcome::NotOpened),
            ("acme/web#2", Outcome::Ignored),
            ("acme/web#1", Outcome::Unknown),
        ]
    );
    assert_eq!(numbers.prs.len(), 3);
}

/// A second opinion that disagrees with what the bugs check found.
async fn disprove(api: &Api, bugs: Uuid, found: &Value, head: &str, at: DateTime<Utc>) {
    let second = run(api, PR, head, at, true, json!([])).await;
    let opinion = json!({ "secondOpinion": {
        "status": "pass", "findings": [], "judgedRuns": { "bugs": bugs },
        "verdicts": [{
            "verdict": "disagree", "reason": "It is kept", "path": "src/a.ts", "line": 9,
            "quote": "keep(item);",
            "target": {
                "runId": bugs, "section": "bugs", "title": found["title"],
                "path": found["path"], "line": found["line"],
            },
        }],
    } });
    sqlx::query(
        "UPDATE agent_runs SET result = $2, \
           meta = jsonb_set(meta, '{sections}', '[\"secondOpinion\"]') WHERE id = $1",
    )
    .bind(second)
    .bind(opinion)
    .execute(api.db())
    .await
    .unwrap();
}

#[tokio::test]
async fn a_problem_shown_only_where_its_result_was_reused_still_covers_a_comment() {
    let api = Api::new().await;
    let mut retry = finding("Retry drops the last item", "src/a.ts");
    retry["severity"] = "medium".into();
    retry["security"] = false.into();
    let bugs = run(&api, PR, "aaa", ago(5), true, json!([retry])).await;
    // It folds the problem on aaa, and didn't run on bbb.
    disprove(&api, bugs, &retry, "aaa", ago(5)).await;
    event(&api, "pr.approved", PR, ago(2)).await;
    let detail = RereviewDetail {
        author: "octocat".into(),
        review_threads: vec![thread(
            "me",
            "It is lost",
            ago(3),
            json!({ "path": "src/a.ts", "line": 4 }),
        )],
        ..RereviewDetail::default()
    };
    let mut provider = no_comments();
    provider.details.insert(PR, Ok(detail));
    assert_eq!(missed(&api, &provider).await.0, ["It is lost"]);
    reuse(&api, bugs, "bbb", ago(4)).await;
    assert!(missed(&api, &provider).await.0.is_empty());
}

#[tokio::test]
async fn a_disproved_problem_counts_as_shown_only_when_the_user_agreed_with_it_before() {
    for agreed_before in [true, false] {
        let api = Api::new().await;
        let mut retry = finding("Retry drops the last item", "src/a.ts");
        retry["severity"] = "medium".into();
        retry["security"] = false.into();
        let old = run(&api, PR, "aaa", ago(10), true, json!([retry])).await;
        if agreed_before {
            let on_old = (old, "aaa", ago(9));
            feedback(
                &api,
                on_old,
                ("bugs", "finding", retry.clone()),
                "accepted",
                "",
            )
            .await;
        }
        event(&api, "pr.changes_requested", PR, ago(8)).await;

        // Lines added above it since.
        retry["line"] = 60.into();
        let bugs = run(&api, PR, "bbb", ago(4), true, json!([retry])).await;
        disprove(&api, bugs, &retry, "bbb", ago(3)).await;
        event(&api, "pr.approved", PR, ago(2)).await;
        assert_eq!(problems(&api).await.len(), usize::from(agreed_before));

        let near = thread(
            "me",
            "It is lost",
            ago(3),
            json!({ "path": "src/a.ts", "line": 60 }),
        );
        let detail = RereviewDetail {
            author: "octocat".into(),
            review_threads: vec![near],
            ..RereviewDetail::default()
        };
        let mut provider = no_comments();
        provider.details.insert(PR, Ok(detail));
        let missed = missed(&api, &provider).await.0;
        assert_eq!(missed.len(), usize::from(!agreed_before));
    }
}

#[tokio::test]
async fn running_a_claims_proof_is_neither_an_answer_nor_a_review() {
    let api = Api::new().await;
    approved_pr(&api).await;
    let other = json!([finding("Token is written to the log", "src/b.ts")]);
    let report = run(&api, PR, "aaa", ago(4), true, other).await;
    let counted = async || {
        let numbers = numbers(&api).await;
        serde_json::to_value(numbers).unwrap()
    };
    let before = counted().await;

    sqlx::query(
        "WITH ws AS (INSERT INTO review_workspaces (name) VALUES ('Proof') RETURNING id), \
         pr AS (INSERT INTO review_workspace_prs \
                  (workspace_id, ref_key, ref, color_index, position, status, worktree_path) \
                SELECT id, $1, '{}', 0, 0, 'ready', '/nonexistent' FROM ws \
                RETURNING id, workspace_id) \
         INSERT INTO claim_proofs \
           (workspace_id, pr_id, claims_run_id, head_sha, status, instance, copy_ids, results, \
            started_at) \
         SELECT workspace_id, id, $2, 'aaa', 'done', 'main', '{}', '[]', $3 FROM pr",
    )
    .bind(PR)
    .bind(report)
    .bind(ago(3))
    .execute(api.db())
    .await
    .unwrap();
    assert_eq!(counted().await, before);
}

async fn waiting(api: &Api) -> Vec<Value> {
    let list = ListAttention {
        status: Some(AttentionStatus::Pending),
        ..Default::default()
    };
    list_attention(api.db(), &list)
        .await
        .unwrap()
        .into_iter()
        .filter_map(|i| i.nav_target)
        .collect()
}

/// A program that isn't there, so nothing a test does can start a paid run.
fn no_claude() -> RunDeps {
    RunDeps {
        program: Some("/nonexistent/claude".into()),
        ..RunDeps::default()
    }
}

async fn schedule(api: &Api, schedule: ReportSchedule) {
    save_settings(&api.state, ReportSettings { schedule })
        .await
        .unwrap();
}

#[tokio::test]
async fn a_due_report_is_made_once_and_its_bell_item_goes_when_it_is_opened() {
    let api = Api::new().await;
    approved_pr(&api).await;
    let due = async || {
        make_due_report(&api.state, &now(), None, None, &no_comments(), no_claude())
            .await
            .unwrap()
    };
    let not_due = DueReport::NotDue;
    assert_eq!(due().await, not_due, "off until the user turns it on");

    schedule(&api, ReportSchedule::Weekly).await;
    let DueReport::Made(id) = due().await else {
        panic!("no report was made");
    };
    assert_eq!(due().await, not_due, "the week has its report");
    assert_eq!(
        waiting(&api).await,
        [json!({ "type": "verification-report", "reportId": id })]
    );

    let (status, list) = api.get("/api/verification-reports").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["reports"][0]["openedAt"], Value::Null);
    assert_eq!(list["reports"][0]["startDate"], "2026-03-09");
    assert_eq!(list["reports"][0]["endDate"], "2026-03-16");
    let (_, report) = api.get(&format!("/api/verification-reports/{id}")).await;
    assert_eq!(report["checks"][0]["label"], "Bugs");
    assert_eq!(
        report["prs"][0]["target"],
        json!({ "type": "pr", "owner": "acme", "repo": "web", "number": 7 })
    );

    let opened = format!("/api/verification-reports/{id}/opened");
    assert_eq!(api.call("POST", &opened, None).await.0, StatusCode::OK);
    assert!(waiting(&api).await.is_empty());
    let (_, list) = api.get("/api/verification-reports").await;
    assert!(list["reports"][0]["openedAt"].is_string());
}

#[tokio::test]
async fn no_day_is_in_two_scheduled_reports() {
    let api = Api::new().await;
    approved_pr(&api).await;
    schedule(&api, ReportSchedule::Weekly).await;
    let due = async |now: DateTime<FixedOffset>| {
        make_due_report(&api.state, &now, None, None, &no_comments(), no_claude())
            .await
            .unwrap()
    };
    let hours = |h: i32| FixedOffset::east_opt(h * 3600).unwrap();
    let here = now().with_timezone(&hours(-4));
    assert!(matches!(due(here).await, DueReport::Made(_)));
    // The same week starts at another moment there.
    let away = now().with_timezone(&hours(9));
    assert_eq!(due(away).await, DueReport::NotDue);

    // The two weeks up to March 16 hold the week that has its report.
    schedule(&api, ReportSchedule::Biweekly).await;
    assert_eq!(due(here).await, DueReport::NotDue);
}

#[tokio::test]
async fn a_scheduled_report_waits_for_the_reviews_given_on_github() {
    let api = Api::new().await;
    schedule(&api, ReportSchedule::Weekly).await;
    let found = json!([finding("Retry drops the last item", "src/a.ts")]);
    run(&api, PR, "aaa", ago(3), true, found).await;
    let approval = json!({
        "occurredAt": ago(2),
        "pullRequestReview": { "id": "R_1", "state": "APPROVED", "submittedAt": ago(2) },
        "pullRequest": { "number": 7, "repository": { "name": "web", "owner": { "login": "acme" } } },
    });
    let (down, _) = fake_github(502, json!({})).await;
    let failed = make_due_report(
        &api.state,
        &now(),
        Some(&down),
        None,
        &no_comments(),
        no_claude(),
    )
    .await;
    assert!(failed.is_err());
    let (up, _) = fake_github(200, answer(vec![approval])).await;
    let made = make_due_report(
        &api.state,
        &now(),
        Some(&up),
        None,
        &no_comments(),
        no_claude(),
    )
    .await
    .unwrap();
    assert!(matches!(made, DueReport::Made(_)));
}

#[tokio::test]
async fn an_empty_period_isnt_counted_again() {
    let api = Api::new().await;
    schedule(&api, ReportSchedule::Weekly).await;
    let due = async |empty| {
        make_due_report(&api.state, &now(), None, empty, &no_comments(), no_claude())
            .await
            .unwrap()
    };
    let DueReport::Empty(days) = due(None).await else {
        panic!("there was nothing to report");
    };
    approved_pr(&api).await;
    assert_eq!(due(Some(days)).await, DueReport::NotDue);
}

#[tokio::test]
async fn a_scheduled_report_never_announced_is_and_a_dismissed_one_stays_gone() {
    let api = Api::new().await;
    approved_pr(&api).await;
    schedule(&api, ReportSchedule::Weekly).await;
    let due = async || {
        make_due_report(&api.state, &now(), None, None, &no_comments(), no_claude())
            .await
            .unwrap()
    };
    let DueReport::Made(id) = due().await else {
        panic!("no report was made");
    };
    let sql = async |sql: &'static str| {
        sqlx::query(sql).execute(api.db()).await.unwrap();
    };
    sql("UPDATE attention_items SET status = 'dismissed'").await;
    due().await;
    assert!(waiting(&api).await.is_empty(), "the user dismissed it");

    // As if the server had stopped before telling the user.
    sql("DELETE FROM attention_items").await;
    sql("UPDATE verification_reports SET announced_at = NULL").await;
    due().await;
    assert_eq!(waiting(&api).await.len(), 1);
    assert!(mark_opened(api.db(), id).await.unwrap());
    sql("UPDATE verification_reports SET announced_at = NULL").await;
    due().await;
    assert!(waiting(&api).await.is_empty(), "the user opened it");
}

#[tokio::test]
async fn making_one_now_covers_the_days_up_to_today_or_says_there_is_nothing() {
    let api = Api::new().await;
    let make = async || api.call("POST", "/api/verification-reports", None).await;
    assert_eq!(make().await.0, StatusCode::CONFLICT);

    let yesterday = Utc::now() - Duration::days(1);
    run(&api, PR, "aaa", yesterday, true, json!([])).await;
    event(&api, "pr.approved", PR, yesterday + Duration::hours(1)).await;
    let (status, made) = make().await;
    assert_eq!(status, StatusCode::OK);
    let path = format!("/api/verification-reports/{}", made["id"].as_str().unwrap());
    let (_, report) = api.get(&path).await;
    assert_eq!(
        report["summary"],
        "1 PR decided. The checks raised nothing. $0.50."
    );
    assert_eq!(report["silentChecks"], json!(["Bugs"]));
    assert_eq!(make().await.0, StatusCode::OK, "another one the same day");
}

#[tokio::test]
async fn keeps_the_schedule_and_refuses_one_it_doesnt_know() {
    let api = Api::new().await;
    let path = "/api/verification-reports/settings";
    assert_eq!(api.get(path).await.1, json!({ "schedule": "off" }));
    let put = async |schedule: &str| {
        api.call("PUT", path, Some(json!({ "schedule": schedule })))
            .await
            .0
    };
    assert_eq!(put("biweekly").await, StatusCode::OK);
    assert_eq!(put("hourly").await, StatusCode::BAD_REQUEST);
    assert_eq!(api.get(path).await.1, json!({ "schedule": "biweekly" }));
}

/// A report with `rejected` rejected problems, and a run that answered `result`.
async fn suggested_report(api: &Api, rejected: usize, status: &str, result: Value) -> Uuid {
    let item = json!({
        "section": "bugs", "title": "Retry drops the last item", "path": "src/a.ts", "line": 4,
        "pr": "acme/web#7", "outcome": "rejected",
    });
    let numbers = json!({
        "prs": [{
            "label": "acme/web#7",
            "target": { "type": "pr", "owner": "acme", "repo": "web", "number": 7 },
        }],
        "costUsd": 1.0,
        "checks": [{
            "section": "bugs", "label": "Bugs", "real": 0, "rejected": rejected,
            "ignored": 0, "notOpened": 0, "unknown": 0,
        }],
        "silentChecks": [],
        "failedChecks": [],
        "items": vec![item; rejected],
        "agreement": [],
        "reasons": [],
    });
    let run: Uuid = sqlx::query_scalar(
        "INSERT INTO agent_runs (kind, target_key, status, instance, result) \
         VALUES ('report-suggestions', 'x', $1, 'main', $2) RETURNING id",
    )
    .bind(status)
    .bind(result)
    .fetch_one(api.db())
    .await
    .unwrap();
    sqlx::query_scalar(
        "INSERT INTO verification_reports (period_start, period_end, numbers, suggestion_run_id) \
         VALUES (now() - interval '7 days', now(), $1, $2) RETURNING id",
    )
    .bind(numbers)
    .bind(run)
    .fetch_one(api.db())
    .await
    .unwrap()
}

fn change(title: &str, text: &str, evidence: &[&str]) -> Value {
    json!({ "title": title, "change": text, "evidence": evidence })
}

async fn suggestions(api: &Api, report: Uuid) -> Value {
    let path = format!("/api/verification-reports/{report}");
    api.get(&path).await.1["suggestions"].clone()
}

fn titles(suggestions: &Value) -> Vec<&str> {
    let items = suggestions["items"].as_array().unwrap();
    items.iter().map(|s| s["title"].as_str().unwrap()).collect()
}

#[tokio::test]
async fn keeps_the_suggestions_with_evidence_that_name_nothing_private_and_arent_repeats() {
    let api = Api::new().await;
    let answer = json!({ "suggestions": [
        change("Skip queue retries", "Leave out retries a queue handles.", &["p0", "p1"]),
        change("Skip Acme loops", "Leave out loops.", &["p0"]),
        change("Raise fewer style notes", "Only raise what a linter misses.", &["p99"]),
        change("Queue retries: skip", "The same again.", &["p0"]),
        change("Group duplicates", "Show one per cause.", &["p2"]),
    ]});
    let report = suggested_report(&api, 10, "succeeded", answer.clone()).await;
    let found = suggestions(&api, report).await;
    assert_eq!(found["state"], "done");
    assert_eq!(titles(&found), ["Skip queue retries", "Group duplicates"]);
    assert_eq!(found["items"][0]["evidence"], "Bugs: 2 rejected; on 1 PR");
    let left_out = json!({ "named": 1, "repeated": 1, "unsupported": 1, "overLimit": 0 });
    assert_eq!(found["leftOut"], left_out);
    assert_eq!(
        titles(&suggestions(&api, report).await).len(),
        2,
        "saved once"
    );

    let (_, settings) = api.get("/api/improvements").await;
    assert_eq!(
        settings["suggestions"],
        json!([]),
        "only the report shows them"
    );

    let dismiss = format!(
        "/api/improvements/{}/dismiss",
        found["items"][0]["id"].as_str().unwrap()
    );
    let status = api.call("POST", &dismiss, Some(json!({}))).await.0;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        titles(&suggestions(&api, report).await),
        ["Group duplicates"]
    );
    let next = suggested_report(&api, 10, "succeeded", answer).await;
    assert_eq!(
        titles(&suggestions(&api, next).await),
        [""; 0],
        "a dismissed idea stays gone"
    );
}

#[tokio::test]
async fn a_failed_run_leaves_the_report_and_can_be_tried_again() {
    let api = Api::new().await;
    let few = suggested_report(&api, 9, "failed", Value::Null).await;
    assert_eq!(suggestions(&api, few).await["state"], "tooFewAnswers");
    let running = suggested_report(&api, 10, "running", Value::Null).await;
    assert_eq!(suggestions(&api, running).await["state"], "running");
    let failed = suggested_report(&api, 10, "failed", Value::Null).await;
    let found = suggestions(&api, failed).await;
    assert_eq!(found["state"], "failed");
    assert_eq!(found["error"], "the run was stopped");

    let retry = async |id: Uuid| {
        retry_suggestions(&api.state, id, no_claude())
            .await
            .unwrap()
    };
    assert!(retry(few).await.is_err());
    assert!(retry(running).await.is_err());
    assert_eq!(retry(failed).await, Ok(()));
    let now = crate::common::until("the retry to fail", || async {
        let found = suggestions(&api, failed).await;
        (found["state"] == "failed").then_some(found)
    })
    .await;
    assert_ne!(now["error"], "the run was stopped");
}

/// A program in `folder` that stands in for `claude` and runs `body`.
fn stub_claude(folder: &std::path::Path, body: &str) -> RunDeps {
    let program = folder.join("claude");
    std::fs::write(folder.join("claude.sh"), body).unwrap();
    std::os::unix::fs::symlink(&*DISPATCHER, &program).unwrap();
    RunDeps {
        program: Some(program.to_string_lossy().into_owned()),
        ..RunDeps::default()
    }
}

#[tokio::test]
async fn two_retries_at_once_start_one_run() {
    let api = Api::new().await;
    let report = suggested_report(&api, 10, "failed", Value::Null).await;
    let folder = tempfile::tempdir().unwrap();
    // Still going when the second one asks.
    let deps = stub_claude(folder.path(), "exec sleep 5\n");
    let retry = || retry_suggestions(&api.state, report, deps.clone());
    let (a, b) = tokio::join!(retry(), retry());
    let started = [a.unwrap(), b.unwrap()]
        .iter()
        .filter(|r| r.is_ok())
        .count();
    let runs: i64 =
        sqlx::query_scalar("SELECT count(*) FROM agent_runs WHERE kind = 'report-suggestions'")
            .fetch_one(api.db())
            .await
            .unwrap();
    // The first of the two is the failed one it began with.
    assert_eq!((started, runs), (1, 2));
}

#[tokio::test]
async fn a_claim_reads_as_running_until_it_expires_with_no_run() {
    let api = Api::new().await;
    let report = suggested_report(&api, 10, "failed", Value::Null).await;
    let claimed = async |ago: &str| {
        sqlx::query(
            "UPDATE verification_reports SET suggestion_run_id = NULL, suggestion_error = NULL, \
                    suggestion_claimed_at = now() - $1::interval",
        )
        .bind(ago)
        .execute(api.db())
        .await
        .unwrap();
        suggestions(&api, report).await["state"].clone()
    };
    let retry = || retry_suggestions(&api.state, report, no_claude());
    assert_eq!(claimed("1 minute").await, "running");
    assert!(retry().await.unwrap().is_err());
    assert_eq!(claimed("6 minutes").await, "failed");
    assert_eq!(retry().await.unwrap(), Ok(()));
}

/// Decides a PR today with `count` answers on its claims.
async fn answered_pr(api: &Api, count: usize) {
    let yesterday = Utc::now() - Duration::days(1);
    let report = run(api, PR, "aaa", yesterday, true, json!([])).await;
    for i in 0..count {
        let claim = json!({ "title": format!("Claim {i}") });
        let at = (report, "aaa", yesterday);
        feedback(api, at, ("claims", "claim", claim), "rejected", "").await;
    }
    event(api, "pr.approved", PR, yesterday + Duration::hours(1)).await;
}

#[tokio::test]
async fn ten_answers_start_a_run_whose_suggestions_are_saved_and_nine_start_none() {
    let folder = tempfile::tempdir().unwrap();
    let answer = json!({ "suggestions": [
        change("Skip small claims", "Leave out claims about wording.", &["j3"]),
        change("Skip Acme claims", "Leave out claims.", &["j3"]),
    ]});
    let line = result_line(json!({ "structured_output": answer }));
    let body = format!("cat <<'EOF'\n{line}\nEOF\n");
    let deps = stub_claude(folder.path(), &body);
    let make = async |api: &Api| {
        let made = make_report_now(&api.state, Utc::now(), &no_comments(), deps.clone()).await;
        made.unwrap().unwrap()
    };

    let few = Api::new().await;
    answered_pr(&few, 9).await;
    let report = make(&few).await;
    assert_eq!(suggestions(&few, report).await["state"], "tooFewAnswers");
    let runs: i64 =
        sqlx::query_scalar("SELECT count(*) FROM agent_runs WHERE kind = 'report-suggestions'")
            .fetch_one(few.db())
            .await
            .unwrap();
    assert_eq!(runs, 0);

    let api = Api::new().await;
    answered_pr(&api, 10).await;
    let report = make(&api).await;
    let found = crate::common::until("the suggestions", || async {
        let found = suggestions(&api, report).await;
        (found["state"] != "running").then_some(found)
    })
    .await;
    assert_eq!(found["state"], "done", "{found}");
    assert_eq!(titles(&found), ["Skip small claims"]);
    assert_eq!(
        found["items"][0]["evidence"],
        "agreed with the claims 0 of 10 times"
    );
    assert_eq!(found["leftOut"]["named"], 1);
    assert_eq!(found["costUsd"], 0.01);
}

#[tokio::test]
async fn a_reports_suggestions_dont_use_up_what_a_chat_may_suggest() {
    let api = Api::new().await;
    let words = ["queue", "timeout", "naming", "comment", "import", "retry"];
    let answer: Vec<Value> = words
        .iter()
        .map(|w| change(&format!("Skip {w} notes"), "Leave them out.", &["p0"]))
        .collect();
    let answer = json!({ "suggestions": answer });
    let report = suggested_report(&api, 10, "succeeded", answer).await;
    assert!(titles(&suggestions(&api, report).await).len() > 1);
    let from_chat = NewSuggestion {
        kind: SuggestionKind::Tool,
        title: "Read Figma files".into(),
        reason: "You paste them often.".into(),
        specialist: None,
        from_outside_content: false,
        suggested_by: SuggestedBy::Chat,
    };
    assert!(save_suggestion(api.db(), from_chat).await.unwrap().is_ok());
}

/// Fake git that makes the worktree folders a workspace needs.
pub(crate) fn git() -> FakeGitRunner {
    FakeGitRunner::new(|args| {
        let arg = |i: usize| args.get(i).map(String::as_str);
        match (arg(0), arg(1)) {
            (Some("ls-remote"), _) => stdout("ref: refs/heads/main\tHEAD\n"),
            (Some("show-ref"), _) => exit(1, ""),
            (Some("symbolic-ref"), _) if arg(2).is_some_and(|r| r.starts_with("refs/heads/")) => {
                exit(1, "")
            }
            (Some("rev-list"), Some("--count")) => stdout("0\n"),
            (Some("worktree"), Some("add")) => {
                let path = if arg(2) == Some("-b") { arg(4) } else { arg(2) };
                if let Some(path) = path {
                    std::fs::create_dir_all(path).unwrap();
                }
                GitRunResult::default()
            }
            _ => GitRunResult::default(),
        }
    })
}

#[tokio::test]
async fn ticked_suggestions_start_one_session_told_nothing_about_the_prs() {
    let root = tempfile::tempdir().unwrap();
    let mut api = Api::new().await;
    let started = Arc::new(Mutex::new(Vec::new()));
    let seen = started.clone();
    api.state.workspaces = State::with_root(root.path())
        .with_git(Arc::new(git()))
        .with_starter(move |req| {
            seen.lock().unwrap().push(req.workspace_id);
            Box::pin(async { Ok(()) })
        });
    let answer = json!({ "suggestions": [
        change("Skip queue retries", "Leave out retries a queue handles.", &["p0"]),
        change("Raise fewer style notes", "Only what a linter misses.", &["p2"]),
        change("Group duplicates", "Show one per cause.", &["p1"]),
    ]});
    let report = suggested_report(&api, 10, "succeeded", answer).await;
    let ids = suggestions(&api, report).await["items"].clone();
    let ids = [ids[0]["id"].clone(), ids[1]["id"].clone()];
    let other = json!({ "suggestions": [change("Cite the line", "Say where.", &["p0"])] });
    let other = suggested_report(&api, 10, "succeeded", other).await;
    let foreign = suggestions(&api, other).await["items"][0]["id"].clone();
    let path = format!("/api/verification-reports/{report}/session");
    let start = async || {
        let body = json!({ "suggestionIds": ids });
        api.call("POST", &path, Some(body)).await
    };
    let is_started = async || suggestions(&api, report).await["items"][0]["started"].clone();

    let (status, body) = start().await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "Yarvis's repo isn't registered"
    );
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("bennettaur/yarvis")
    );
    assert_eq!(is_started().await, false, "the tick is given back");

    let clone_url = json!({ "cloneUrl": "https://github.com/bennettaur/yarvis.git" });
    let (status, body) = api.call("POST", "/api/repos", Some(clone_url)).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let mixed = json!({ "suggestionIds": [ids[0], foreign] });
    let (status, _) = api.call("POST", &path, Some(mixed)).await;
    assert_eq!(status, StatusCode::CONFLICT, "one is another report's");
    assert_eq!(is_started().await, false);

    let (status, body) = start().await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        start().await.0,
        StatusCode::CONFLICT,
        "it was started already"
    );
    let workspace = body["workspaceId"].as_str().unwrap().to_string();
    let found = suggestions(&api, report).await;
    assert_eq!(found["items"][0]["workspaceId"], workspace.as_str());
    assert_eq!(found["items"][1]["workspaceId"], workspace.as_str());
    assert_eq!(found["items"][2]["started"], false);
    let dismiss = format!("/api/improvements/{}/dismiss", ids[0].as_str().unwrap());
    let status = api.call("POST", &dismiss, Some(json!({}))).await.0;
    assert_eq!(status, StatusCode::CONFLICT, "a session works on it");
    crate::common::until("the session to start", || async {
        (*started.lock().unwrap() == [workspace.clone()]).then_some(())
    })
    .await;

    let folder: String = sqlx::query_scalar("SELECT root_path FROM workspaces WHERE id = $1::uuid")
        .bind(&workspace)
        .fetch_one(api.db())
        .await
        .unwrap();
    let brief = std::fs::read_to_string(format!("{folder}/.yarvis/brief.md")).unwrap();
    assert!(brief.contains("Leave out retries a queue handles."));
    assert!(brief.contains("Only what a linter misses."));
    assert!(brief.contains("<suggestions-"), "it is fenced");
    assert!(brief.contains("Evidence: Bugs: 1 rejected; on 1 PR"));
    for private in [
        "acme",
        "src/a.ts",
        "Retry drops the last item",
        "Group duplicates",
    ] {
        assert!(!brief.contains(private), "{private}");
    }
}

#[tokio::test]
async fn a_comment_counts_as_missed_only_where_the_report_showed_nothing() {
    let api = Api::new().await;
    event(&api, "pr.changes_requested", PR, ago(9)).await;
    approved_pr(&api).await;
    let at = ago(3);
    let mine = |body: &str, change: Value| thread("Me", body, at, change);
    let replied = json!([
        { "id": "1", "author": "octocat", "body": "Why not?", "createdAt": at.to_rfc3339() },
        { "id": "2", "author": "me", "body": "No reason", "createdAt": at.to_rfc3339() },
    ]);
    // The finding is on line 4 of src/a.ts.
    let threads = vec![
        mine("Nothing shown in this file", json!({})),
        mine("Far from the finding", json!({ "path": "src/a.ts" })),
        mine("By the finding", json!({ "path": "src/a.ts", "line": 9 })),
        mine(
            "Around the finding",
            json!({ "path": "src/a.ts", "startLine": 1 }),
        ),
        mine(
            "Outdated, in its file",
            json!({ "path": "src/a.ts", "line": null }),
        ),
        mine(
            "Moved away from the finding",
            json!({ "path": "src/a.ts", "line": 80, "originalLine": 5 }),
        ),
        mine(
            "Moved to the finding",
            json!({ "path": "src/a.ts", "line": 4, "originalLine": 80 }),
        ),
        mine(
            "Outdated, written far from the finding",
            json!({ "path": "src/a.ts", "line": null, "originalLine": 80 }),
        ),
        mine(
            "Outdated, written around the finding",
            json!({
                "path": "src/a.ts", "line": null, "originalLine": 20, "originalStartLine": 1,
            }),
        ),
        mine(
            "On old code in the finding's file",
            json!({ "path": "src/a.ts", "side": "LEFT" }),
        ),
        mine("On old code elsewhere", json!({ "side": "LEFT" })),
        mine("On the whole PR", json!({ "path": null, "line": null })),
        mine("**Moved** (verification report: Bugs, high)", json!({})),
        mine("A reply", json!({ "comments": replied })),
        thread("octocat", "Someone else's", at, json!({})),
        thread("me", "After the approval", ago(1), json!({})),
        thread("me", "Before the last decision", ago(10), json!({})),
    ];
    let mut provider = no_comments();
    let detail = RereviewDetail {
        author: "octocat".into(),
        review_threads: threads,
        ..RereviewDetail::default()
    };
    provider.details.insert(PR, Ok(detail.clone()));
    let (comments, unread) = missed(&api, &provider).await;
    assert_eq!(
        comments,
        [
            "Nothing shown in this file",
            "Far from the finding",
            "Moved to the finding",
            "Outdated, written far from the finding",
            "On old code elsewhere",
        ]
    );
    assert!(unread.is_empty());

    // Notes on their own PR are for its reviewers.
    let own = RereviewDetail {
        author: "me".into(),
        ..detail
    };
    provider.details.insert(PR, Ok(own));
    assert!(missed(&api, &provider).await.0.is_empty());
}

/// Links a PR of the acme/web repo to a workspace, last polled at `polled`.
async fn link(api: &Api, number: i32, polled: DateTime<Utc>) {
    sqlx::query(
        "WITH ws AS (INSERT INTO workspaces (name, slug, root_path) \
                     VALUES ('w' || $1, 'w' || $1, '/nonexistent') RETURNING id), \
         repo AS (INSERT INTO repos (name, owner, repo, clone_url, primary_clone_path) \
                  VALUES ('web', 'acme', 'web', 'https://github.com/acme/web.git', '/x') \
                  ON CONFLICT (owner, repo) DO UPDATE SET name = 'web' \
                  RETURNING id), \
         wr AS (INSERT INTO workspace_repos (workspace_id, repo_id, branch, base_branch, worktree_path) \
                SELECT ws.id, repo.id, 'b', 'main', '/nonexistent' FROM ws, repo RETURNING id) \
         INSERT INTO workspace_repo_pr (workspace_repo_id, pr_number, updated_at) \
         SELECT id, $1, $2 FROM wr",
    )
    .bind(number)
    .bind(polled)
    .execute(api.db())
    .await
    .unwrap();
}

#[tokio::test]
async fn what_reviewers_found_on_the_users_own_pr_is_reported_without_a_decision() {
    let api = Api::new().await;
    let found = json!([finding("Retry drops the last item", "src/a.ts")]);
    run(&api, PR, "aaa", ago(5), false, found).await;
    link(&api, 7, ago(1)).await;
    let by = |author: &str, body: &str, days: i64| thread(author, body, ago(days), json!({}));
    let own = RereviewDetail {
        author: "me".into(),
        review_threads: vec![
            by("octocat", "Drops the last page", 3),
            by("scanner[bot]", "Unbounded loop", 3),
            by("me", "A note for reviewers", 3),
            by("octocat", "Before the checks ran", 6),
            by("octocat", "After the period", -1),
            thread(
                "octocat",
                "What the report said",
                ago(3),
                json!({ "path": "src/a.ts", "line": 5 }),
            ),
        ],
        ..RereviewDetail::default()
    };
    // Linked for a session that works on it, but someone else's.
    let other = "gh:acme/web/8";
    run(&api, other, "bbb", ago(5), false, json!([])).await;
    link(&api, 8, ago(1)).await;
    let others = RereviewDetail {
        author: "hubot".into(),
        ..own.clone()
    };
    // Closed before the period.
    let closed = "gh:acme/web/9";
    run(&api, closed, "ccc", ago(12), false, json!([])).await;
    link(&api, 9, ago(10)).await;
    // The checks never ran on it.
    link(&api, 10, ago(1)).await;
    let mut provider = no_comments();
    for pr in [PR, closed, "gh:acme/web/10"] {
        provider.details.insert(pr, Ok(own.clone()));
    }
    provider.details.insert(other, Ok(others));

    schedule(&api, ReportSchedule::Weekly).await;
    let made = make_due_report(&api.state, &now(), None, None, &provider, no_claude()).await;
    let Ok(DueReport::Made(id)) = made else {
        panic!("{made:?}");
    };
    let report = api.get(&format!("/api/verification-reports/{id}")).await.1;
    let found: Vec<_> = (report["reviewersFound"].as_array().unwrap().iter())
        .map(|f| {
            (
                f["author"].as_str().unwrap(),
                f["comment"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        found,
        [
            ("octocat", "Drops the last page"),
            ("scanner[bot]", "Unbounded loop")
        ]
    );
    assert_eq!(report["ownPrs"][0]["label"], "acme/web#7");
    assert_eq!(report["ownPrs"].as_array().unwrap().len(), 1);
    assert_eq!(
        report["summary"],
        "On 1 PR of your own, reviewers left 2 comments where the report showed nothing."
    );
    assert_eq!(report["missed"], json!([]));
}

#[tokio::test]
async fn an_own_pr_nobody_found_anything_on_makes_no_report_by_itself() {
    let api = Api::new().await;
    schedule(&api, ReportSchedule::Weekly).await;
    run(&api, PR, "aaa", ago(5), false, json!([])).await;
    link(&api, 7, ago(1)).await;
    let mut provider = no_comments();
    provider.details.insert(PR, Ok(own_pr(Vec::new())));
    let due = make_due_report(&api.state, &now(), None, None, &provider, no_claude()).await;
    assert!(matches!(due, Ok(DueReport::Empty(_))));
}

fn own_pr(threads: Vec<ReviewThread>) -> RereviewDetail {
    RereviewDetail {
        author: "me".into(),
        review_threads: threads,
        ..RereviewDetail::default()
    }
}

#[tokio::test]
async fn an_own_pr_that_couldnt_be_read_is_read_again() {
    let api = Api::new().await;
    schedule(&api, ReportSchedule::Weekly).await;
    approved_pr(&api).await;
    let own = "gh:acme/web/8";
    run(&api, own, "bbb", ago(5), false, json!([])).await;
    link(&api, 8, ago(1)).await;
    let mut provider = no_comments();
    provider.details.insert(own, Err("rate limited".into()));
    let made = make_due_report(&api.state, &now(), None, None, &provider, no_claude()).await;
    let Ok(DueReport::Made(id)) = made else {
        panic!("{made:?}");
    };
    let read = async || api.get(&format!("/api/verification-reports/{id}")).await.1;
    assert_eq!(read().await["commentsUnread"], json!(["acme/web#8"]));

    let found = thread("octocat", "Drops a page", ago(3), json!({}));
    provider.details.insert(own, Ok(own_pr(vec![found])));
    assert!(read_comments_again(api.db(), id, &provider).await.unwrap());
    let report = read().await;
    assert_eq!(report["commentsUnread"], json!([]));
    assert_eq!(report["reviewersFound"][0]["comment"], "Drops a page");
}

#[tokio::test]
async fn an_unreadable_pr_alone_holds_the_report_for_a_day_and_never_makes_one() {
    let api = Api::new().await;
    schedule(&api, ReportSchedule::Weekly).await;
    run(&api, PR, "aaa", ago(5), false, json!([])).await;
    link(&api, 7, ago(1)).await;
    let mut provider = no_comments();
    provider.details.insert(PR, Err("no access".into()));
    let due = async |at: DateTime<Utc>| {
        make_due_report(&api.state, &at, None, None, &provider, no_claude())
            .await
            .unwrap()
    };
    // The Monday after the week.
    assert_eq!(due(now() - Duration::days(1)).await, DueReport::Unread);
    assert!(matches!(due(now()).await, DueReport::Empty(_)));
}

#[tokio::test]
async fn a_reviewers_comment_is_in_one_period_and_a_merged_own_pr_is_listed_once() {
    let api = Api::new().await;
    run(&api, PR, "aaa", ago(5), true, json!([])).await;
    link(&api, 7, ago(-3)).await;
    // Registered with other capitals than the checks ran with.
    sqlx::query("UPDATE repos SET owner = 'Acme', clone_url = 'https://github.com/Acme/Web.git'")
        .execute(api.db())
        .await
        .unwrap();
    event(&api, "pr.merged", PR, ago(1)).await;
    let minutes = Duration::minutes(2);
    let mut provider = no_comments();
    let own = own_pr(vec![
        thread("scanner[bot]", "Soon after", ago(5) + minutes, json!({})),
        thread("octocat", "At the end", ago(0) + minutes, json!({})),
        thread("octocat", "The week after", ago(-3), json!({})),
    ]);
    provider.details.insert("gh:Acme/Web/7", Ok(own.clone()));
    provider.details.insert(PR, Ok(own));
    let found = async |period: Period| {
        let (mut numbers, prs) = gather_numbers(api.db(), period).await.unwrap();
        let linked = linked_prs(api.db(), period).await.unwrap();
        add_comments(&mut numbers, &prs, &linked, &provider).await;
        assert!(numbers.missed.is_empty());
        assert_eq!(numbers.own_prs.len(), 1);
        let found = numbers.reviewers_found.into_iter().map(|f| f.comment);
        found.collect::<Vec<_>>()
    };
    let next = Period {
        start: week().end,
        end: week().end + Duration::days(7),
    };
    assert_eq!(found(week()).await, ["Soon after", "At the end"]);
    assert_eq!(found(next).await, ["The week after"]);
}

#[tokio::test]
async fn an_azure_comment_is_the_users_by_identity_and_not_by_display_name() {
    let api = Api::new().await;
    let pr = "az:acme/shop/web/7";
    run(&api, pr, "aaa", ago(3), true, json!([])).await;
    event(&api, "pr.approved", pr, ago(2)).await;
    let by = |id: &str, number: &str, body: &str| {
        let comment = json!([{
            "id": number, "author": "Sam Doe", "authorId": id, "body": body,
            "createdAt": ago(3).to_rfc3339(),
        }]);
        thread("", body, ago(3), json!({ "comments": comment }))
    };
    let mut provider = no_comments();
    provider.viewer = Ok(ProviderIdentity {
        login: "Sam Doe".into(),
        id: Some("id-1".into()),
    });
    let detail = RereviewDetail {
        author: "Sam Doe".into(),
        author_id: Some("id-2".into()),
        review_threads: vec![
            by("id-1", "1", "Mine"),
            by("id-2", "1", "Their namesake's"),
            by("id-1", "2", "A reply to a deleted comment"),
        ],
        ..RereviewDetail::default()
    };
    provider.details.insert(pr, Ok(detail));
    assert_eq!(missed(&api, &provider).await.0, ["Mine"]);
}

#[tokio::test]
async fn a_report_is_made_without_the_comments_it_couldnt_read_and_names_their_prs() {
    let api = Api::new().await;
    schedule(&api, ReportSchedule::Weekly).await;
    approved_pr(&api).await;
    let cut = "gh:acme/web/8";
    run(&api, cut, "ccc", ago(4), true, json!([])).await;
    event(&api, "pr.approved", cut, ago(3)).await;
    let mut provider = no_comments();
    provider.details.insert(PR, Err("no access".into()));
    let detail = RereviewDetail {
        author: "octocat".into(),
        review_threads: vec![thread("me", "Round this up", ago(4), json!({}))],
        review_threads_truncated: true,
        ..RereviewDetail::default()
    };
    provider.details.insert(cut, Ok(detail));
    let made = make_due_report(&api.state, &now(), None, None, &provider, no_claude()).await;
    let Ok(DueReport::Made(id)) = made else {
        panic!("{made:?}");
    };
    let report = api.get(&format!("/api/verification-reports/{id}")).await.1;
    assert_eq!(
        report["missed"],
        json!([{ "pr": "acme/web#8", "path": "src/z.ts", "line": 40, "comment": "Round this up" }])
    );
    assert_eq!(
        report["commentsUnread"],
        json!(["acme/web#7", "acme/web#8"])
    );
}

#[tokio::test]
async fn a_report_from_before_comments_were_read_still_opens() {
    let api = Api::new().await;
    schedule(&api, ReportSchedule::Weekly).await;
    approved_pr(&api).await;
    make_due_report(&api.state, &now(), None, None, &no_comments(), no_claude())
        .await
        .unwrap();
    let id: Uuid = sqlx::query_scalar(
        "UPDATE verification_reports SET numbers = numbers - 'missed' - 'commentsUnread' \
         RETURNING id",
    )
    .fetch_one(api.db())
    .await
    .unwrap();
    let (status, report) = api.get(&format!("/api/verification-reports/{id}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(report["missed"], json!([]));
}

#[tokio::test]
async fn a_problem_shown_on_a_commit_the_user_didnt_review_still_covers_a_comment() {
    let api = Api::new().await;
    let found = json!([finding("Token is written to the log", "src/z.ts")]);
    run(&api, PR, "aaa", ago(5), false, found).await;
    approved_pr(&api).await;
    // Reported only after the approval.
    let late = json!([finding("Loop reads past the end", "src/late.ts")]);
    run(&api, PR, "ccc", ago(1), true, late).await;
    let detail = RereviewDetail {
        author: "octocat".into(),
        review_threads: vec![
            thread("me", "Don't log this", ago(3), json!({ "line": 4 })),
            thread(
                "me",
                "Off by one",
                ago(3),
                json!({ "path": "src/late.ts", "line": 4 }),
            ),
        ],
        ..RereviewDetail::default()
    };
    let mut provider = no_comments();
    provider.details.insert(PR, Ok(detail));
    assert_eq!(missed(&api, &provider).await.0, ["Off by one"]);
    assert_eq!(problems(&api).await, ["Retry drops the last item"]);
}

#[tokio::test]
async fn a_problem_folded_by_an_earlier_rejection_still_covers_a_comment() {
    let api = Api::new().await;
    let mut token = finding("Token is written to the log", "src/a.ts");
    token["severity"] = "medium".into();
    token["security"] = false.into();
    let first = run(&api, PR, "aaa", ago(5), true, json!([token])).await;
    let mut rejected = token.clone();
    rejected["rating"] = "medium".into();
    let answer = ("bugs", "finding", rejected);
    feedback(&api, (first, "aaa", ago(5)), answer, "rejected", "").await;
    // Lines added above it since.
    token["line"] = 60.into();
    run(&api, PR, "bbb", ago(3), true, json!([token])).await;
    event(&api, "pr.approved", PR, ago(2)).await;
    let on = |body: &str, line: i64| {
        let change = json!({ "path": "src/a.ts", "line": line });
        thread("me", body, ago(3), change)
    };
    let detail = RereviewDetail {
        author: "octocat".into(),
        review_threads: vec![on("By the folded one", 61), on("Elsewhere", 100)],
        ..RereviewDetail::default()
    };
    let mut provider = no_comments();
    provider.details.insert(PR, Ok(detail));
    assert_eq!(missed(&api, &provider).await.0, ["Elsewhere"]);
}

#[tokio::test]
async fn comments_that_couldnt_be_read_are_read_again_when_asked() {
    let api = Api::new().await;
    schedule(&api, ReportSchedule::Weekly).await;
    approved_pr(&api).await;
    let other = "gh:acme/web/8";
    run(&api, other, "ccc", ago(4), true, json!([])).await;
    event(&api, "pr.approved", other, ago(3)).await;
    let saying = |body: &str, is_cut: bool| RereviewDetail {
        author: "octocat".into(),
        review_threads: vec![thread("me", body, ago(4), json!({}))],
        review_threads_truncated: is_cut,
        ..RereviewDetail::default()
    };
    let mut provider = no_comments();
    provider.details.insert(PR, Ok(saying("First", false)));
    provider.details.insert(other, Ok(saying("Second", true)));
    provider.viewer = Err("rate limited".into());
    let made = make_due_report(&api.state, &now(), None, None, &provider, no_claude()).await;
    let Ok(DueReport::Made(id)) = made else {
        panic!("{made:?}");
    };
    let read = async || {
        let report = api.get(&format!("/api/verification-reports/{id}")).await.1;
        let comments = report["missed"].as_array().unwrap().iter();
        let comments: Vec<String> = comments
            .map(|m| m["comment"].as_str().unwrap().to_string())
            .collect();
        let unread = json!([report["commentsUnread"], report["accountsUnread"]]);
        (comments, unread)
    };
    let both = json!([["acme/web#7", "acme/web#8"], ["GitHub"]]);
    assert_eq!(read().await, (vec![], both));

    provider.viewer = Ok(ProviderIdentity::login("me"));
    assert!(read_comments_again(api.db(), id, &provider).await.unwrap());
    let texts = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let one = json!([["acme/web#8"], []]);
    assert_eq!(read().await, (texts(&["First", "Second"]), one));

    // Only the one read in part is read again, and it isn't listed twice.
    provider.details.insert(PR, Err("no access".into()));
    provider.details.insert(other, Ok(saying("Second", false)));
    assert!(read_comments_again(api.db(), id, &provider).await.unwrap());
    assert_eq!(read().await, (texts(&["First", "Second"]), json!([[], []])));
    let nowhere = read_comments_again(api.db(), Uuid::new_v4(), &provider).await;
    assert!(!nowhere.unwrap());
}
