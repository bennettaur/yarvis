//! Tests for the job scheduler and `/api/jobs`.
//! Ported from `sidecar/src/jobs/{store,scheduler,registry,routes}.test.ts`.
//! The job bodies' own tests (consolidation, the session digest) are in
//! `jobs_bodies.rs`.

use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::http::StatusCode;
use chrono::Utc;
use serde_json::{Value, json};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use yarvis_server::features::jobs::registry::{all_jobs, find_any_job};
use yarvis_server::features::jobs::schedule::{JobSchedule, every_hours};
use yarvis_server::features::jobs::scheduler::{
    JobDefinition, JobResult, JobTrigger, RunOutcome, RunStatus, job_statuses, run_job, tick,
};
use yarvis_server::features::jobs::store::{
    DEFAULT_LEASE, FinishJob, FinishStatus, claim_job, finish_job, get_job_run,
};

use crate::common::features::Api;

fn job<F, Fut>(name: &'static str, schedule: JobSchedule, run: F) -> JobDefinition
where
    F: Fn(yarvis_server::features::jobs::scheduler::JobContext) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Result<JobResult, String>> + Send + 'static,
{
    JobDefinition {
        name: Cow::Borrowed(name),
        description: Cow::Borrowed("a test job"),
        schedule,
        run: Arc::new(move |ctx| Box::pin(run(ctx))),
        lease: None,
    }
}

/// A job that counts its runs and reports "ok".
fn counter(name: &'static str, runs: Arc<AtomicUsize>) -> JobDefinition {
    job(name, every_hours(4), move |_| {
        let runs = runs.clone();
        async move {
            runs.fetch_add(1, Ordering::SeqCst);
            Ok(JobResult {
                detail: Some("ok".into()),
                ..JobResult::default()
            })
        }
    })
}

fn finished(status: FinishStatus, cursor: Option<Value>, error: Option<&str>) -> FinishJob {
    FinishJob {
        status,
        error: error.map(str::to_string),
        cursor,
    }
}

/// A second connection pool on the same schema, as a second server instance
/// pointed at the same database would have.
async fn second_instance_pool(api: &Api) -> PgPool {
    let set_path = format!("SET search_path TO \"{}\", public", api.state.db.schema());
    PgPoolOptions::new()
        .max_connections(4)
        .after_connect(move |conn, _| {
            let set_path = set_path.clone();
            Box::pin(async move {
                sqlx::Executor::execute(conn, sqlx::AssertSqlSafe(set_path)).await?;
                Ok(())
            })
        })
        .connect(&yarvis_db::testing::test_database_url())
        .await
        .unwrap()
}

// store.test.ts: "job leases"

#[tokio::test]
async fn lets_one_claimant_in_and_turns_the_second_away() {
    let api = Api::new().await;
    assert!(
        claim_job(api.db(), "consolidate", DEFAULT_LEASE)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        claim_job(api.db(), "consolidate", DEFAULT_LEASE)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn hands_the_lease_on_once_it_has_expired() {
    let api = Api::new().await;
    claim_job(api.db(), "consolidate", DEFAULT_LEASE)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE job_runs SET lease_until = now() - interval '1 minute' WHERE name = 'consolidate'",
    )
    .execute(api.db())
    .await
    .unwrap();
    assert!(
        claim_job(api.db(), "consolidate", DEFAULT_LEASE)
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn releases_the_lease_and_records_the_outcome_and_cursor() {
    let api = Api::new().await;
    claim_job(api.db(), "nightly", DEFAULT_LEASE).await.unwrap();
    let cursor = json!({ "lastSession": "abc" });
    finish_job(
        api.db(),
        "nightly",
        finished(FinishStatus::Ok, Some(cursor.clone()), None),
    )
    .await
    .unwrap();

    let run = get_job_run(api.db(), "nightly").await.unwrap().unwrap();
    assert_eq!(run.last_status.as_deref(), Some("ok"));
    assert!(run.lease_until.is_none());
    assert_eq!(run.cursor, Some(cursor));
    // With the lease gone, the next run can claim it.
    assert!(
        claim_job(api.db(), "nightly", DEFAULT_LEASE)
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn leaves_the_stored_cursor_alone_when_a_run_doesnt_supply_one() {
    let api = Api::new().await;
    claim_job(api.db(), "nightly", DEFAULT_LEASE).await.unwrap();
    finish_job(
        api.db(),
        "nightly",
        finished(FinishStatus::Ok, Some(json!({ "seen": 1 })), None),
    )
    .await
    .unwrap();
    claim_job(api.db(), "nightly", DEFAULT_LEASE).await.unwrap();
    finish_job(
        api.db(),
        "nightly",
        finished(FinishStatus::Error, None, Some("boom")),
    )
    .await
    .unwrap();

    let run = get_job_run(api.db(), "nightly").await.unwrap().unwrap();
    assert_eq!(run.cursor, Some(json!({ "seen": 1 })));
    assert_eq!(run.last_error.as_deref(), Some("boom"));
}

#[tokio::test]
async fn stores_a_null_cursor_as_no_cursor() {
    let api = Api::new().await;
    claim_job(api.db(), "nightly", DEFAULT_LEASE).await.unwrap();
    finish_job(
        api.db(),
        "nightly",
        finished(FinishStatus::Ok, Some(json!({ "seen": 1 })), None),
    )
    .await
    .unwrap();
    claim_job(api.db(), "nightly", DEFAULT_LEASE).await.unwrap();
    finish_job(
        api.db(),
        "nightly",
        finished(FinishStatus::Ok, Some(Value::Null), None),
    )
    .await
    .unwrap();
    let run = get_job_run(api.db(), "nightly").await.unwrap().unwrap();
    assert_eq!(run.cursor, None);
}

// Two instances on one database.

#[tokio::test]
async fn two_instances_racing_for_a_lease_let_exactly_one_in() {
    let api = Api::new().await;
    let other = second_instance_pool(&api).await;
    for round in 0..20 {
        let name = format!("race-{round}");
        let (a, b) = tokio::join!(
            claim_job(api.db(), &name, DEFAULT_LEASE),
            claim_job(&other, &name, DEFAULT_LEASE),
        );
        let winners = [a.unwrap(), b.unwrap()]
            .iter()
            .filter(|claim| claim.is_some())
            .count();
        assert_eq!(winners, 1, "round {round}");
    }
}

#[tokio::test]
async fn a_lease_held_by_one_instance_turns_the_other_away_until_it_is_released() {
    let api = Api::new().await;
    let other = second_instance_pool(&api).await;
    assert!(
        claim_job(api.db(), "shared", DEFAULT_LEASE)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        claim_job(&other, "shared", DEFAULT_LEASE)
            .await
            .unwrap()
            .is_none()
    );
    finish_job(api.db(), "shared", finished(FinishStatus::Ok, None, None))
        .await
        .unwrap();
    assert!(
        claim_job(&other, "shared", DEFAULT_LEASE)
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn an_instance_takes_over_a_lease_the_other_left_to_expire() {
    let api = Api::new().await;
    let other = second_instance_pool(&api).await;
    // As if the first instance crashed mid-run with a one-second lease.
    claim_job(api.db(), "crashed", Duration::from_secs(1))
        .await
        .unwrap();
    assert!(
        claim_job(&other, "crashed", DEFAULT_LEASE)
            .await
            .unwrap()
            .is_none()
    );
    crate::common::until("the lease to expire", || async {
        claim_job(&other, "crashed", DEFAULT_LEASE)
            .await
            .unwrap()
            .map(|_| ())
    })
    .await;
}

#[tokio::test]
async fn two_instances_ticking_at_once_run_a_due_job_once() {
    let api = Api::new().await;
    // A second instance: its own state, the same database.
    let other = api.state.clone();
    let runs = Arc::new(AtomicUsize::new(0));
    let (release, gate) = tokio::sync::watch::channel(false);
    let slow = {
        let runs = runs.clone();
        job("slow", every_hours(4), move |_| {
            let (runs, mut gate) = (runs.clone(), gate.clone());
            async move {
                runs.fetch_add(1, Ordering::SeqCst);
                // Held open until both ticks have had their turn.
                gate.wait_for(|open| *open).await.unwrap();
                Ok(JobResult::default())
            }
        })
    };
    let jobs = [slow];
    let first = {
        let (state, jobs) = (api.state.clone(), jobs.clone());
        tokio::spawn(async move { tick(&jobs, &state, Utc::now()).await })
    };
    crate::common::until("the first tick to start the job", || async {
        (runs.load(Ordering::SeqCst) == 1).then_some(())
    })
    .await;
    tick(&jobs, &other, Utc::now()).await.unwrap();
    release.send(true).unwrap();
    first.await.unwrap().unwrap();
    assert_eq!(runs.load(Ordering::SeqCst), 1);
}

// scheduler.test.ts: "the runner"

#[tokio::test]
async fn refuses_to_start_a_second_copy_of_a_job_already_in_flight() {
    let api = Api::new().await;
    let runs = Arc::new(AtomicUsize::new(0));
    let job = counter("test-busy", runs.clone());
    claim_job(api.db(), "test-busy", DEFAULT_LEASE)
        .await
        .unwrap();
    let outcome = run_job(&job, &api.state, Utc::now(), JobTrigger::Schedule)
        .await
        .unwrap();
    assert_eq!(
        outcome,
        RunOutcome {
            ran: false,
            status: RunStatus::Busy,
            detail: Some("already running".into()),
        }
    );
    assert_eq!(runs.load(Ordering::SeqCst), 0);
}

#[tokio::test]
#[ignore = "needs ActivityHub's publisher from 0G; the scheduler's report_activity is an F0-STUB"]
async fn reports_each_run_to_the_agent_field_page_ending_in_done_or_error() {}

#[tokio::test]
async fn runs_only_what_is_due() {
    let api = Api::new().await;
    let runs = Arc::new(AtomicUsize::new(0));
    let jobs = [counter("test-counter", runs.clone())];

    tick(&jobs, &api.state, Utc::now()).await.unwrap();
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    // Not due again for four hours, so a second tick is a no-op.
    tick(&jobs, &api.state, Utc::now()).await.unwrap();
    assert_eq!(runs.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn reports_each_registered_jobs_state_including_whether_it_is_due() {
    let api = Api::new().await;
    let runs = Arc::new(AtomicUsize::new(0));
    let jobs = [counter("test-a", runs.clone()), counter("test-b", runs)];
    let before = job_statuses(&jobs, api.db(), Utc::now()).await.unwrap();
    assert!(before.iter().all(|s| s.due));
    assert!(before.iter().all(|s| !s.running));

    claim_job(api.db(), "test-a", DEFAULT_LEASE).await.unwrap();
    let after = job_statuses(&jobs, api.db(), Utc::now()).await.unwrap();
    let a = after.iter().find(|s| s.name == "test-a").unwrap();
    assert!(a.running);
    assert!(!a.due);
    assert!(!after.iter().find(|s| s.name == "test-b").unwrap().running);
}

#[tokio::test]
async fn hands_a_run_the_cursor_the_last_one_left() {
    let api = Api::new().await;
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let cursor_job = {
        let seen = seen.clone();
        job("test-cursor", every_hours(4), move |ctx| {
            let seen = seen.clone();
            async move {
                let previous = ctx.cursor.as_ref().and_then(Value::as_u64).unwrap_or(0);
                seen.lock().unwrap().push(ctx.cursor.clone());
                Ok(JobResult {
                    cursor: Some(json!(previous + 1)),
                    ..JobResult::default()
                })
            }
        })
    };
    for _ in 0..2 {
        run_job(&cursor_job, &api.state, Utc::now(), JobTrigger::Manual)
            .await
            .unwrap();
    }
    assert_eq!(*seen.lock().unwrap(), vec![None, Some(json!(1))]);
}

#[tokio::test]
async fn records_a_skipped_run() {
    let api = Api::new().await;
    let skipping = job("test-skip", every_hours(4), |_| async {
        Ok(JobResult {
            skipped: true,
            detail: Some("nothing recorded".into()),
            ..JobResult::default()
        })
    });
    let outcome = run_job(&skipping, &api.state, Utc::now(), JobTrigger::Schedule)
        .await
        .unwrap();
    assert_eq!(outcome.status, RunStatus::Skipped);
    assert_eq!(outcome.detail.as_deref(), Some("nothing recorded"));
    let run = get_job_run(api.db(), "test-skip").await.unwrap().unwrap();
    assert_eq!(run.last_status.as_deref(), Some("skipped"));
}

#[tokio::test]
async fn records_a_failure_redacted_and_releases_the_lease() {
    let api = Api::new().await;
    let failing = job("test-fails", every_hours(4), |_| async {
        Err("couldn't connect to postgres://me:hunter2@db.internal/yarvis".to_string())
    });
    let outcome = run_job(&failing, &api.state, Utc::now(), JobTrigger::Schedule)
        .await
        .unwrap();
    assert_eq!(outcome.status, RunStatus::Error);
    assert!(outcome.ran);
    let run = get_job_run(api.db(), "test-fails").await.unwrap().unwrap();
    assert_eq!(run.last_status.as_deref(), Some("error"));
    let error = run.last_error.unwrap();
    assert!(!error.contains("hunter2"), "{error}");
    // The lease is released either way, so the next tick can try again.
    assert!(run.lease_until.is_none());
}

#[tokio::test]
async fn records_a_job_that_panics_as_a_failed_run() {
    let api = Api::new().await;
    let panicking = job("test-panics", every_hours(4), |_| async {
        panic!("a job body that isn't written yet")
    });
    let outcome = run_job(&panicking, &api.state, Utc::now(), JobTrigger::Schedule)
        .await
        .unwrap();
    assert_eq!(outcome.status, RunStatus::Error);
    assert!(outcome.detail.unwrap().contains("isn't written yet"));
    let run = get_job_run(api.db(), "test-panics").await.unwrap().unwrap();
    assert!(run.lease_until.is_none());
}

#[tokio::test]
async fn honours_a_jobs_own_lease() {
    let api = Api::new().await;
    let mut short = counter("test-lease", Arc::default());
    short.lease = Some(Duration::from_secs(5));
    let (release, gate) = tokio::sync::watch::channel(false);
    short.run = Arc::new(move |_| {
        let mut gate = gate.clone();
        Box::pin(async move {
            gate.wait_for(|open| *open).await.unwrap();
            Ok(JobResult::default())
        })
    });
    let running = {
        let (job, state) = (short.clone(), api.state.clone());
        tokio::spawn(async move { run_job(&job, &state, Utc::now(), JobTrigger::Manual).await })
    };
    let run = crate::common::until("the run to claim its lease", || async {
        get_job_run(api.db(), "test-lease").await.unwrap()
    })
    .await;
    let held = run.lease_until.unwrap().0 - run.last_started_at.unwrap().0;
    assert_eq!(held.num_seconds(), 5);
    release.send(true).unwrap();
    running.await.unwrap().unwrap();
}

// registry.test.ts. The order and the user's jobs need the job bodies and
// `agent_jobs`, which 3E ports.

#[tokio::test]
#[ignore = "needs the github-review-sync and consolidate-events jobs (3E)"]
async fn runs_the_github_review_sync_before_consolidation_reads_the_log() {
    let names: Vec<_> = all_jobs().into_iter().map(|j| j.name).collect();
    let at = |name: &str| names.iter().position(|n| n == name).unwrap();
    assert!(at("github-review-sync") < at("consolidate-events"));
}

#[tokio::test]
#[ignore = "needs agent_jobs (3E)"]
async fn adds_the_users_jobs_to_the_ones_that_ship_as_code() {}

#[tokio::test]
#[ignore = "needs agent_jobs (3E)"]
async fn leaves_a_paused_job_out() {}

#[tokio::test]
#[ignore = "needs agent_jobs (3E)"]
async fn resolves_a_paused_job_so_it_can_still_be_tried_by_hand() {}

#[tokio::test]
#[ignore = "needs the consolidate-events job (3E)"]
async fn still_resolves_the_jobs_that_ship_as_code() {
    let api = Api::new().await;
    assert!(
        find_any_job(&api.state, "consolidate-events")
            .await
            .is_some()
    );
}

#[tokio::test]
async fn has_nothing_for_a_name_that_is_neither() {
    let api = Api::new().await;
    assert!(
        find_any_job(&api.state, "agent-job:00000000-0000-0000-0000-000000000000")
            .await
            .is_none()
    );
    assert!(find_any_job(&api.state, "not-a-job").await.is_none());
}

// routes.test.ts: the built-in job routes. The `/agent-jobs` and `/config`
// routes are 3E's.

#[tokio::test]
async fn the_job_routes_require_authentication() {
    let api = Api::new().await;
    let (status, _) = api.call_as(None, "GET", "/api/jobs", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn lists_the_built_in_jobs_with_their_state() {
    let api = Api::new().await;
    let (status, body) = api.get("/api/jobs").await;
    assert_eq!(status, StatusCode::OK);
    let jobs = body["jobs"].as_array().unwrap();
    assert_eq!(jobs.len(), all_jobs().len());
}

#[tokio::test]
async fn answers_404_for_running_an_unknown_job() {
    let api = Api::new().await;
    let (status, body) = api.call("POST", "/api/jobs/not-a-job/run", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "unknown job");
}

#[tokio::test]
async fn answers_503_without_a_database() {
    let api = Api::without_db().await;
    let (status, _) = api.get("/api/jobs").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
}

#[test]
fn serializes_a_run_outcome_as_the_sidecar_did() {
    let busy = RunOutcome {
        ran: false,
        status: RunStatus::Busy,
        detail: Some("already running".into()),
    };
    assert_eq!(
        serde_json::to_value(busy).unwrap(),
        json!({ "ran": false, "status": "busy", "detail": "already running" })
    );
    let ok = RunOutcome {
        ran: true,
        status: RunStatus::Ok,
        detail: None,
    };
    assert_eq!(
        serde_json::to_value(ok).unwrap(),
        json!({ "ran": true, "status": "ok" })
    );
}
