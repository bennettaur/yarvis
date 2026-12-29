//! Tests for the review prep service. `needsNoReview`'s tests are unit tests in
//! `review_prep::service`.

use std::collections::HashSet;
use std::sync::atomic::Ordering;

use serde_json::{Value, json};
use uuid::Uuid;
use yarvis_server::features::attention::raise::{RaisableKind, RaiseAttention, raise_attention};
use yarvis_server::features::attention::service::{
    AttentionCategory, AttentionStatus, update_attention_status,
};
use yarvis_server::features::pr::models::VerificationRunConfig;
use yarvis_server::features::pr::types::PrRef;
use yarvis_server::features::review_prep::service::{
    BacklogResult, PrepResult, prep_attention_key, prep_review, release_prep, slots_in_use,
    start_backlogged_preps, watch_prep_dismissals,
};
use yarvis_server::features::review_prep::size_tier::SizeTierThresholds;
use yarvis_server::features::review_workspaces::verification::{ReportSection, default_sections};

use super::{EVERY_PR_NORMAL, PrepEnv, github};
use crate::github::setup;
use crate::review_workspaces_core::fixture::sh;

async fn prep(env: &PrepEnv, pr: &PrRef) -> PrepResult {
    prep_review(&env.api.state, pr, &env.deps()).await.unwrap()
}

fn json_of(result: &PrepResult) -> Value {
    serde_json::to_value(result).unwrap()
}

async fn until_state(env: &PrepEnv, pr: &PrRef, state: &str) {
    env.until(&format!("{} to be {state}", pr.key()), || async {
        env.state_of(pr).await.as_deref() == Some(state)
    })
    .await;
}

async fn workspaces(env: &PrepEnv) -> Vec<(Uuid, String)> {
    sqlx::query_as("SELECT id, opened_by FROM review_workspaces ORDER BY created_at")
        .fetch_all(env.db())
        .await
        .unwrap()
}

#[tokio::test]
async fn opens_a_workspace_and_asks_for_a_go_ahead_rather_than_verifying_a_large_pr() {
    let env = PrepEnv::new().await;
    let result = json_of(&prep(&env, &github(1)).await);
    assert_eq!(result["status"], "queued");
    assert_eq!(result["pr"], "r#1");
    assert_eq!(result["createdWorkspace"], true);
    env.settled().await;

    let ws = workspaces(&env).await;
    assert_eq!(ws[0].1, "review-prep");
    let row = env.prep_of(&github(1)).await.unwrap();
    assert_eq!(row.state, "needs-go-ahead");
    assert_eq!(
        row.note.as_deref(),
        Some("It's a large PR. Run the checks from its review workspace.")
    );
    let items = env.attention().await;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["category"], "review");
    assert_eq!(items[0]["kind"], "action");
    assert_eq!(items[0]["title"], "Review prep needs your go-ahead");
    assert_eq!(
        items[0]["body"],
        "r#1: It's a large PR. Run the checks from its review workspace."
    );
    assert_eq!(items[0]["nav_target"]["type"], "review-workspace");
    assert_eq!(items[0]["nav_target"]["workspaceId"], ws[0].0.to_string());
    assert_eq!(env.count("agent_runs").await, 0);
}

#[tokio::test]
async fn runs_the_checks_on_a_normal_pr_with_default_settings() {
    let env = PrepEnv::new().await;
    *env.verification.settings.lock().unwrap() = VerificationRunConfig::default();
    // The remote's PR is large only because of this file.
    env.remote
        .push_to_pr("huge.txt", &"a line of code\n".repeat(300));
    prep(&env, &github(1)).await;
    // Released only once every check is running, so the checkout wait, which
    // starts the checks too, joins them rather than running one again.
    env.until_checks_joined(&github(1)).await;
    env.release();
    env.settled().await;

    let row = env.prep_of(&github(1)).await.unwrap();
    assert_eq!((row.state.as_str(), row.note.as_deref()), ("ready", None));
    let mut ran = run_sections(&env).await;
    ran.dedup();
    // And the second opinion on what they found, before the bell.
    assert_eq!(ran.len(), default_sections().len() + 1);
    let items = env.prep_items().await;
    assert_eq!(items[0]["title"], "Ready for review");
    let (bell_was_last,): (bool,) = sqlx::query_as(
        "SELECT bool_and(coalesce(finished_at <= (SELECT max(created_at) FROM attention_items \
         WHERE title = 'Ready for review'), false)) FROM agent_runs",
    )
    .fetch_one(env.db())
    .await
    .unwrap();
    assert!(bell_was_last);
}

#[tokio::test]
async fn asks_first_when_a_normal_pr_is_over_a_budget_the_user_set() {
    let env = PrepEnv::new().await;
    *env.verification.settings.lock().unwrap() = VerificationRunConfig {
        max_budget_usd: Some(0.25),
        ..VerificationRunConfig::default()
    };
    env.remote
        .push_to_pr("huge.txt", &"a line of code\n".repeat(300));
    prep(&env, &github(1)).await;
    env.settled().await;

    assert_eq!(
        env.state_of(&github(1)).await.as_deref(),
        Some("needs-go-ahead")
    );
    assert_eq!(env.count("agent_runs").await, 0);
}

#[tokio::test]
async fn waits_for_the_checks_to_end_then_raises_the_verdict_must_reads_and_review_time() {
    let env = PrepEnv::new().await;
    env.held_checks(None).await;
    let result = json_of(&prep(&env, &github(1)).await);
    assert_eq!(result["status"], "queued");
    assert_eq!(result["createdWorkspace"], false);
    env.until_checks_joined(&github(1)).await;
    assert!(env.attention().await.is_empty());

    env.release();
    env.settled().await;
    let row = env.prep_of(&github(1)).await.unwrap();
    assert_eq!(row.state, "ready");
    assert_eq!(row.verdict.as_deref(), Some("review-deeper"));
    assert_eq!(row.risk.as_deref(), Some("low"));
    assert!(row.head_sha.is_some_and(|s| !s.is_empty()));
    let items = env.prep_items().await;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["kind"], "action");
    assert_eq!(items[0]["category"], "review");
    assert_eq!(items[0]["title"], "Ready for review");
    assert_eq!(items[0]["risk"], "low");
    let body = items[0]["body"].as_str().unwrap();
    assert!(
        body.starts_with("r#1: Feature work\nVerdict: Review deeper first (1 medium finding, 11 checks covered only part of the change)."),
        "{body}"
    );
    assert!(body.contains("Must read: src/a.ts."), "{body}");
    assert!(body.contains("Estimated review time: about "), "{body}");
    assert!(body.contains("Its setup script hasn't run"), "{body}");
    // The user opened that workspace, so review prep doesn't claim it.
    assert_eq!(workspaces(&env).await[0].1, "user");
}

#[tokio::test]
async fn raises_a_failed_item_with_the_reason_when_the_checks_fail() {
    let env = PrepEnv::new().await;
    *env.verification.program.lock().unwrap() = env.failing_program.clone();
    env.held_checks(None).await;
    prep(&env, &github(1)).await;
    env.until_checks_joined(&github(1)).await;
    env.release();
    env.settled().await;

    let total = default_sections().len();
    // The rollout check found nothing to judge, so no agent ran to fail.
    let note = format!("{} of {total} checks didn't finish.", total - 1);
    let row = env.prep_of(&github(1)).await.unwrap();
    assert_eq!(row.state, "failed");
    assert_eq!(row.note.as_deref(), Some(note.as_str()));
    assert_eq!(row.risk, None);
    let items = env.prep_items().await;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["kind"], "action");
    assert_eq!(items[0]["title"], "Review prep failed");
    assert_eq!(items[0]["risk"], Value::Null);
    assert_eq!(items[0]["body"], format!("r#1: {note}"));
}

#[tokio::test]
async fn doesnt_open_a_workspace_for_a_repo_the_user_never_registered() {
    let env = PrepEnv::new().await;
    env.hooks.unregistered.store(true, Ordering::SeqCst);
    assert_eq!(
        json_of(&prep(&env, &github(1)).await),
        json!({ "status": "needs-go-ahead", "pr": "r#1", "reason": "unregistered-repo" })
    );
    assert_eq!(env.count("review_workspaces").await, 0);
    assert_eq!(env.count("review_preps").await, 0);
}

#[tokio::test]
async fn doesnt_prepare_a_pr_twice() {
    let env = PrepEnv::new().await;
    env.held_checks(None).await;
    prep(&env, &github(1)).await;
    assert_eq!(prep(&env, &github(1)).await.status(), "already-preparing");
    env.release();
    env.settled().await;
    let again = json_of(&prep(&env, &github(1)).await);
    assert_eq!(again["status"], "already-prepared");
    assert_eq!(again["state"], "ready");
    assert_eq!(env.count("review_workspaces").await, 1);
}

#[tokio::test]
async fn prepares_a_whole_stack_in_the_workspace_it_opened_for_the_stack() {
    let env = PrepEnv::new().await;
    *env.hooks.stack.lock().unwrap() = vec![github(1), github(2)];
    let result = json_of(&prep(&env, &github(1)).await);
    assert_eq!(result["status"], "queued");
    assert_eq!(result["createdWorkspace"], true);
    assert_eq!(result["stack"], json!(["r#2"]));
    assert!(
        prep(&env, &github(2))
            .await
            .status()
            .starts_with("already-")
    );
    env.settled().await;
    let ws = workspaces(&env).await;
    assert_eq!(ws.len(), 1);
    let (one, two) = (
        env.prep_of(&github(1)).await.unwrap(),
        env.prep_of(&github(2)).await.unwrap(),
    );
    assert_eq!(one.workspace_id, Some(ws[0].0));
    assert_eq!(two.workspace_id, Some(ws[0].0));
    // PR 2 has no branch on the test remote.
    assert_eq!(two.state, "failed");
    assert!(
        two.note
            .as_deref()
            .is_some_and(|n| n.to_lowercase().contains("checkout failed")),
        "{:?}",
        two.note
    );
}

#[tokio::test]
async fn verifies_only_as_many_prs_at_once_as_the_setting_allows() {
    let env = PrepEnv::new().await;
    env.hooks.max_concurrent.store(1, Ordering::SeqCst);
    env.held_checks(None).await;
    prep(&env, &github(1)).await;
    prep(&env, &github(2)).await;
    env.until_checks_joined(&github(1)).await;
    assert_eq!(env.state_of(&github(2)).await.as_deref(), Some("queued"));

    env.release();
    env.settled().await;
    assert_eq!(env.state_of(&github(1)).await.as_deref(), Some("ready"));
    assert_eq!(env.state_of(&github(2)).await.as_deref(), Some("failed"));
}

async fn run_sections(env: &PrepEnv) -> Vec<String> {
    let rows: Vec<(Value,)> = sqlx::query_as("SELECT meta FROM agent_runs")
        .fetch_all(env.db())
        .await
        .unwrap();
    let mut sections: Vec<String> = rows
        .iter()
        .flat_map(|(meta,)| {
            meta["sections"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter_map(|s| s.as_str().map(String::from))
        })
        .collect();
    sections.sort();
    sections
}

#[tokio::test]
async fn runs_only_the_summary_risk_and_malicious_intent_checks_on_a_small_pr_and_says_so() {
    let env = PrepEnv::new().await;
    *env.hooks.size_tiers.lock().unwrap() = SizeTierThresholds {
        small_max_lines: 1_000_000,
        small_max_files: 1_000,
        ..EVERY_PR_NORMAL
    };
    // The test PR's binary file would make it normal, so the PR drops it.
    let work = &env.remote.work;
    let bare = env.remote.bare.to_string_lossy().into_owned();
    sh(work, &["checkout", "-q", "feature"]);
    sh(work, &["rm", "-q", "image.png"]);
    sh(work, &["commit", "-q", "-m", "no binary"]);
    sh(
        work,
        &["push", "-q", &bare, "feature:refs/pull/1/head", "--force"],
    );
    sh(work, &["checkout", "-q", "main"]);
    env.held_checks(Some(vec![
        ReportSection::Summary,
        ReportSection::Risk,
        ReportSection::Malice,
        ReportSection::Security,
        ReportSection::Rollout,
        ReportSection::ExternalServices,
    ]))
    .await;
    prep(&env, &github(1)).await;
    env.until_checks_joined(&github(1)).await;
    env.release();
    env.settled().await;

    assert_eq!(env.state_of(&github(1)).await.as_deref(), Some("ready"));
    assert_eq!(
        run_sections(&env).await,
        [
            "externalServices",
            "malice",
            "risk",
            "rollout",
            "security",
            "summary"
        ]
    );
    let items = env.prep_items().await;
    let body = items[0]["body"].as_str().unwrap();
    let small =
        regex::Regex::new(r"Small PR \(\d+ changed lines in \d+ files, generated files left out\)")
            .unwrap();
    assert!(small.is_match(body), "{body}");
    // The checks it skipped on purpose aren't counted against the verdict.
    assert!(
        body.contains(
            "only the summary, risk, malicious-intent, security, rollout, external services and the repo's own checks ran"
        ),
        "{body}"
    );
    assert!(!body.contains("without a result"), "{body}");
}

#[tokio::test]
async fn adds_the_flow_diagram_on_a_big_pr_and_starts_no_guided_review() {
    let mut env = PrepEnv::new().await;
    // Writing a guide starts by reading the PR from GitHub, which nothing else here does.
    let (with_github, fake_github) = setup(Some("ghp_test")).await;
    env.api.state.forge = with_github.state.forge.clone();
    env.api.state.secrets = with_github.state.secrets.clone();
    *env.hooks.size_tiers.lock().unwrap() = SizeTierThresholds {
        big_min_files: 1,
        ..EVERY_PR_NORMAL
    };
    let mut sections = default_sections();
    sections.push(ReportSection::Flow);
    env.held_checks(Some(sections)).await;
    prep(&env, &github(1)).await;
    env.until_checks_joined(&github(1)).await;
    env.release();
    env.settled().await;

    assert_eq!(env.state_of(&github(1)).await.as_deref(), Some("ready"));
    assert!(run_sections(&env).await.contains(&"flow".to_string()));
    let items = env.prep_items().await;
    let body = items[0]["body"].as_str().unwrap();
    assert!(body.contains("Big PR ("), "{body}");
    assert!(body.contains("the flow diagram ran too."), "{body}");
    assert!(!body.contains("walkthrough"), "{body}");
    // The checks may ask whether the repo is private, so only reads of the PR count.
    let mut asked = fake_github.seen();
    asked.retain(|s| {
        s.body["query"]
            .as_str()
            .is_some_and(|q| q.contains("pullRequest(number:$number)"))
    });
    assert!(asked.is_empty(), "{asked:?}");
}

#[tokio::test]
async fn doesnt_reopen_a_workspace_the_user_closed_while_it_waited() {
    let env = PrepEnv::new().await;
    env.hooks.max_concurrent.store(1, Ordering::SeqCst);
    env.held_checks(None).await;
    prep(&env, &github(1)).await;
    until_state(&env, &github(1), "verifying").await;
    prep(&env, &github(2)).await;
    let waiting = env.prep_of(&github(2)).await.unwrap();
    assert_eq!(waiting.state, "queued");
    sqlx::query("UPDATE review_workspaces SET status = 'archived' WHERE id = $1")
        .bind(waiting.workspace_id)
        .execute(env.db())
        .await
        .unwrap();

    env.release();
    env.settled().await;
    let row = env.prep_of(&github(2)).await.unwrap();
    assert_eq!(row.state, "done");
    assert_eq!(
        row.note.as_deref(),
        Some("Its review workspace was closed.")
    );
    assert_eq!(env.count("review_workspaces").await, 2);
}

#[tokio::test]
async fn is_one_item_per_pr_updated_in_place_when_the_pr_is_prepared_again() {
    let env = PrepEnv::new().await;
    prep(&env, &github(1)).await;
    env.settled().await;
    // The user archived the workspace; the PR comes back later.
    sqlx::query("UPDATE review_workspaces SET status = 'archived'")
        .execute(env.db())
        .await
        .unwrap();
    sqlx::query("UPDATE review_preps SET state = 'failed' WHERE ref_key = 'gh:o/r/1'")
        .execute(env.db())
        .await
        .unwrap();
    let again = json_of(&prep(&env, &github(1)).await);
    assert_eq!(again["status"], "queued");
    assert_eq!(again["createdWorkspace"], true);
    env.settled().await;
    assert_eq!(env.attention().await.len(), 1);
}

// The review stream

/// PR 1 ends needing a go-ahead (a large PR), which holds its slot.
async fn one_slot_held(env: &PrepEnv) {
    env.hooks.max_ready.store(1, Ordering::SeqCst);
    prep(env, &github(1)).await;
    env.settled().await;
    assert_eq!(
        env.state_of(&github(1)).await.as_deref(),
        Some("needs-go-ahead")
    );
}

async fn release_held(env: &PrepEnv) {
    let id = env.prep_of(&github(1)).await.unwrap().id;
    release_prep(env.db(), id, "Done.", false).await.unwrap();
}

/// Started: anything past the backlog. PRs 2 to 4 have no branch, so they end failed.
async fn started(env: &PrepEnv, pr: &PrRef) -> bool {
    matches!(
        env.state_of(pr).await.as_deref(),
        Some("queued" | "verifying" | "failed")
    )
}

async fn start_backlog(env: &PrepEnv) -> BacklogResult {
    start_backlogged_preps(&env.api.state, &env.deps())
        .await
        .unwrap()
}

#[tokio::test]
async fn backlogs_prs_past_the_limit_without_opening_a_workspace_keeping_each_ones_place() {
    let env = PrepEnv::new().await;
    one_slot_held(&env).await;
    assert_eq!(
        json_of(&prep(&env, &github(2)).await),
        json!({ "status": "backlogged", "pr": "r#2", "position": 1 })
    );
    let first = env.prep_of(&github(2)).await.unwrap();
    assert_eq!(json_of(&prep(&env, &github(3)).await)["position"], 2);
    assert_eq!(
        json_of(&prep(&env, &github(2)).await),
        json!({ "status": "backlogged", "pr": "r#2", "position": 1 })
    );
    let again = env.prep_of(&github(2)).await.unwrap();
    assert_eq!(again.state, "backlog");
    assert_eq!(again.workspace_id, None);
    assert_eq!(again.backlogged_at, first.backlogged_at);
    let (rows,): (i64,) =
        sqlx::query_as("SELECT count(*) FROM review_preps WHERE ref_key = 'gh:o/r/2'")
            .fetch_one(env.db())
            .await
            .unwrap();
    assert_eq!(rows, 1);
    assert_eq!(env.count("review_workspaces").await, 1);
    assert_eq!(start_backlog(&env).await, BacklogResult::default());
}

#[tokio::test]
async fn starts_the_oldest_backlogged_pr_first() {
    let env = PrepEnv::new().await;
    one_slot_held(&env).await;
    prep(&env, &github(3)).await;
    prep(&env, &github(2)).await;
    release_held(&env).await;
    // Held so PR 3 can't fail and free its slot for PR 2 before the checks below.
    env.hold_checkouts();
    assert_eq!(
        start_backlog(&env).await,
        BacklogResult {
            started: 1,
            dropped: 0
        }
    );
    assert!(started(&env, &github(3)).await);
    assert_eq!(env.state_of(&github(2)).await.as_deref(), Some("backlog"));
    env.release_checkouts();
    env.settled().await;
    // PR 3's checkout failed, which freed its slot for PR 2 without a pass or the job.
    assert_eq!(env.state_of(&github(2)).await.as_deref(), Some("failed"));
}

async fn set_status(env: &PrepEnv, id: &str, status: AttentionStatus) {
    let id = Uuid::parse_str(id).unwrap();
    update_attention_status(env.db(), id, status).await.unwrap();
}

#[tokio::test]
async fn frees_a_slot_when_the_user_dismisses_a_prepared_prs_item_and_starts_the_next() {
    let env = PrepEnv::new().await;
    one_slot_held(&env).await;
    prep(&env, &github(2)).await;
    watch_prep_dismissals(&env.api.state);
    let items = env.prep_items().await;
    set_status(
        &env,
        items[0]["id"].as_str().unwrap(),
        AttentionStatus::Dismissed,
    )
    .await;
    let two = github(2);
    env.until("PR 2 to start", || started(&env, &two)).await;
    env.settled().await;
    let row = env.prep_of(&github(1)).await.unwrap();
    assert_eq!(row.state, "released");
    assert_eq!(row.note.as_deref(), Some("You dismissed it."));
}

#[tokio::test]
async fn keeps_the_slot_when_the_item_is_only_read_and_ignores_other_items() {
    let env = PrepEnv::new().await;
    one_slot_held(&env).await;
    prep(&env, &github(2)).await;
    watch_prep_dismissals(&env.api.state);
    let items = env.prep_items().await;
    set_status(
        &env,
        items[0]["id"].as_str().unwrap(),
        AttentionStatus::Read,
    )
    .await;
    let other = raise_attention(
        env.db(),
        RaiseAttention {
            dedupe_key: Some("other:gh:o/r/1".into()),
            ..RaiseAttention::new(
                AttentionCategory::Review,
                RaisableKind::Action,
                "Something else",
            )
        },
    )
    .await
    .unwrap();
    update_attention_status(env.db(), other.id, AttentionStatus::Dismissed)
        .await
        .unwrap();
    // The notices arrive asynchronously here, so give the watcher time to act on them.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    env.settled().await;
    assert_eq!(
        env.state_of(&github(1)).await.as_deref(),
        Some("needs-go-ahead")
    );
    assert_eq!(env.state_of(&github(2)).await.as_deref(), Some("backlog"));
}

#[tokio::test]
async fn doesnt_count_a_failed_prep_against_the_limit() {
    let env = PrepEnv::new().await;
    env.hooks.max_ready.store(1, Ordering::SeqCst);
    prep(&env, &github(2)).await;
    env.settled().await;
    assert_eq!(env.state_of(&github(2)).await.as_deref(), Some("failed"));
    assert_eq!(prep(&env, &github(1)).await.status(), "queued");
    env.settled().await;
}

#[tokio::test]
async fn lets_a_stack_go_past_the_limit_and_starts_nothing_else_until_usage_drops_below_it() {
    let env = PrepEnv::new().await;
    env.hooks.max_ready.store(2, Ordering::SeqCst);
    *env.hooks.stack.lock().unwrap() = vec![github(1), github(2), github(3)];
    env.hold_checkouts();
    let result = json_of(&prep(&env, &github(1)).await);
    assert_eq!(result["status"], "queued");
    assert_eq!(result["stack"], json!(["r#2", "r#3"]));
    assert_eq!(slots_in_use(env.db()).await.unwrap(), 3);
    assert_eq!(prep(&env, &github(4)).await.status(), "backlogged");
    // Only the PR asked for counts toward a heads-down pass's prep limit.
    assert!(
        env.prep_of(&github(1))
            .await
            .unwrap()
            .requested_at
            .is_some()
    );
    assert!(
        env.prep_of(&github(2))
            .await
            .unwrap()
            .requested_at
            .is_none()
    );
    // Layers 2 and 3 fail their checkout, which brings usage to 1 of 2.
    env.release_checkouts();
    env.settled().await;
    assert_eq!(
        env.state_of(&github(1)).await.as_deref(),
        Some("needs-go-ahead")
    );
    assert_eq!(env.state_of(&github(4)).await.as_deref(), Some("failed"));
}

#[tokio::test]
async fn skips_layers_the_user_is_done_with_or_that_dont_need_their_review() {
    let env = PrepEnv::new().await;
    *env.hooks.stack.lock().unwrap() = vec![github(1), github(2), github(3), github(4)];
    sqlx::query(
        "INSERT INTO review_preps (ref_key, ref, state, attention_key) \
         VALUES ('gh:o/r/3', $1, 'done', $2)",
    )
    .bind(sqlx::types::Json(github(3)))
    .bind(prep_attention_key("gh:o/r/3"))
    .execute(env.db())
    .await
    .unwrap();
    *env.hooks.not_needing_review.lock().unwrap() = Some(HashSet::from(["gh:o/r/2".to_string()]));
    let result = json_of(&prep(&env, &github(1)).await);
    assert_eq!(result["status"], "queued");
    assert_eq!(result["stack"], json!(["r#4"]));
    env.settled().await;
    assert!(env.prep_of(&github(2)).await.is_none());
    assert_eq!(env.state_of(&github(3)).await.as_deref(), Some("done"));
}

#[tokio::test]
async fn starts_a_backlogged_stack_whole_taking_its_other_backlogged_layers_with_it() {
    let env = PrepEnv::new().await;
    one_slot_held(&env).await;
    *env.hooks.stack.lock().unwrap() = vec![github(2), github(3)];
    prep(&env, &github(3)).await;
    prep(&env, &github(2)).await;
    release_held(&env).await;

    assert_eq!(
        start_backlog(&env).await,
        BacklogResult {
            started: 1,
            dropped: 0
        }
    );
    assert!(started(&env, &github(3)).await);
    assert!(started(&env, &github(2)).await);
    env.settled().await;
    let (two, three) = (
        env.prep_of(&github(2)).await.unwrap(),
        env.prep_of(&github(3)).await.unwrap(),
    );
    assert_eq!(two.workspace_id, three.workspace_id);
    assert!(two.workspace_id.is_some());
}

#[tokio::test]
async fn puts_a_new_pick_behind_older_backlogged_prs_even_when_a_slot_is_free() {
    let env = PrepEnv::new().await;
    one_slot_held(&env).await;
    prep(&env, &github(2)).await;
    env.hooks.max_ready.store(5, Ordering::SeqCst);
    let result = json_of(&prep(&env, &github(3)).await);
    assert_eq!(result["status"], "backlogged");
    assert_eq!(result["position"], 2);
    env.settled().await;
    assert!(started(&env, &github(2)).await);
    assert!(started(&env, &github(3)).await);
}

#[tokio::test]
async fn starts_one_pr_at_a_time_when_two_arrive_at_once() {
    let env = PrepEnv::new().await;
    env.hooks.max_ready.store(1, Ordering::SeqCst);
    let (first, second) = (github(1), github(2));
    let (one, two) = tokio::join!(prep(&env, &first), prep(&env, &second));
    let mut statuses = [one.status(), two.status()];
    statuses.sort();
    assert_eq!(statuses, ["backlogged", "queued"]);
    env.settled().await;
}

#[tokio::test]
async fn drops_a_backlogged_pr_that_no_longer_needs_the_users_review() {
    let env = PrepEnv::new().await;
    one_slot_held(&env).await;
    prep(&env, &github(2)).await;
    release_held(&env).await;
    *env.hooks.not_needing_review.lock().unwrap() = Some(HashSet::from(["gh:o/r/2".to_string()]));

    assert_eq!(
        start_backlog(&env).await,
        BacklogResult {
            started: 0,
            dropped: 1
        }
    );
    let row = env.prep_of(&github(2)).await.unwrap();
    assert_eq!(row.state, "done");
    assert_eq!(
        row.note.as_deref(),
        Some("It no longer needed your review.")
    );
    assert_eq!(env.count("review_workspaces").await, 1);
}

#[tokio::test]
async fn moves_a_pr_that_fails_to_start_to_the_back_so_it_cant_hold_up_the_rest() {
    let env = PrepEnv::new().await;
    one_slot_held(&env).await;
    prep(&env, &github(2)).await;
    prep(&env, &github(3)).await;
    release_held(&env).await;
    *env.hooks.lookup_fails_for.lock().unwrap() = Some(2);

    assert_eq!(start_backlog(&env).await, BacklogResult::default());
    assert_eq!(env.state_of(&github(2)).await.as_deref(), Some("backlog"));
    assert_eq!(
        start_backlog(&env).await,
        BacklogResult {
            started: 1,
            dropped: 0
        }
    );
    assert!(started(&env, &github(3)).await);
    env.settled().await;
}
