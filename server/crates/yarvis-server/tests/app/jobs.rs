//! Tests for the job scheduler and `/api/jobs`.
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
use yarvis_server::features::jobs::agent_jobs::{
    AgentJobInput, create_agent_job, job_scheduler_name,
};
use yarvis_server::features::jobs::registry::{all_jobs, all_jobs_with_agent_jobs, find_any_job};
use yarvis_server::features::jobs::schedule::{JobSchedule, every_hours};
use yarvis_server::features::jobs::scheduler::{
    JobDefinition, JobLane, JobResult, JobTrigger, RunOutcome, RunStatus, Scheduler, job_statuses,
    run_job,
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
        lane: JobLane::Independent,
    }
}

async fn finish(started: Vec<tokio::task::JoinHandle<()>>) {
    for run in started {
        run.await.unwrap();
    }
}

/// Ticks and waits for everything the tick started.
pub async fn tick(scheduler: &Scheduler, jobs: &[JobDefinition], api: &Api) {
    finish(scheduler.tick(jobs, &api.state, Utc::now()).await.unwrap()).await;
}

/// What the gated jobs did, in order, and the gate that holds each one open.
struct Gated {
    log: Arc<std::sync::Mutex<Vec<String>>>,
    gate: tokio::sync::watch::Sender<Vec<&'static str>>,
}

impl Gated {
    fn new() -> Self {
        Self {
            log: Arc::default(),
            gate: tokio::sync::watch::channel(Vec::new()).0,
        }
    }

    /// Due on every tick. Logs its start, waits for `open`, logs its end.
    fn job(&self, name: &'static str, lane: JobLane) -> JobDefinition {
        let (log, gate) = (self.log.clone(), self.gate.subscribe());
        let run = move |_| {
            let (log, mut gate) = (log.clone(), gate.clone());
            async move {
                log.lock().unwrap().push(format!("{name} started"));
                gate.wait_for(|open| open.contains(&name)).await.unwrap();
                log.lock().unwrap().push(format!("{name} ended"));
                Ok(JobResult::default())
            }
        };
        JobDefinition {
            lane,
            ..job(name, JobSchedule::Interval(Duration::ZERO), run)
        }
    }

    fn open(&self, name: &'static str) {
        self.gate.send_modify(|open| open.push(name));
    }

    fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }

    fn count(&self, entry: &str) -> usize {
        self.log().iter().filter(|e| *e == entry).count()
    }

    async fn until(&self, entry: &str) {
        crate::common::until(entry, || async { (self.count(entry) > 0).then_some(()) }).await;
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
        .connect_with((*api.db().connect_options()).clone())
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
    let gated = Gated::new();
    let jobs = [gated.job("slow", JobLane::Independent)];
    // Two schedulers on one database, as two instances would be.
    let first = Scheduler::default()
        .tick(&jobs, &api.state, Utc::now())
        .await
        .unwrap();
    gated.until("slow started").await;
    let second = Scheduler::default()
        .tick(&jobs, &api.state, Utc::now())
        .await
        .unwrap();
    assert_eq!(
        second.len(),
        1,
        "due to the second too, so the lease decides"
    );
    finish(second).await;
    gated.open("slow");
    finish(first).await;
    assert_eq!(gated.count("slow started"), 1);
}

// What a tick runs side by side, and what waits.

#[tokio::test]
async fn a_slow_job_doesnt_hold_up_a_quick_one() {
    let api = Api::new().await;
    let gated = Gated::new();
    let jobs = [
        gated.job("slow", JobLane::Independent),
        gated.job("quick", JobLane::Independent),
    ];
    gated.open("quick");
    let scheduler = Scheduler::default();
    let first = scheduler.tick(&jobs, &api.state, Utc::now()).await.unwrap();
    gated.until("quick ended").await;
    // Its marker clears just after it ends, so wait for that before ticking.
    let mut first = first.into_iter();
    let slow = first.next().unwrap();
    finish(first.collect()).await;
    tick(&scheduler, &jobs, &api).await;
    assert_eq!(gated.count("quick ended"), 2);
    assert_eq!(gated.count("slow ended"), 0);
    gated.open("slow");
    slow.await.unwrap();
}

#[tokio::test]
async fn doesnt_start_a_running_job_again_even_with_its_lease_gone() {
    let api = Api::new().await;
    let gated = Gated::new();
    let jobs = [gated.job("slow", JobLane::Independent)];
    let scheduler = Scheduler::default();
    let first = scheduler.tick(&jobs, &api.state, Utc::now()).await.unwrap();
    gated.until("slow started").await;
    // As after the machine slept through the lease.
    sqlx::query("UPDATE job_runs SET lease_until = now() - interval '1 minute'")
        .execute(api.db())
        .await
        .unwrap();
    let second = scheduler.tick(&jobs, &api.state, Utc::now()).await.unwrap();
    assert!(second.is_empty());

    gated.open("slow");
    finish(first).await;
    tick(&scheduler, &jobs, &api).await;
    assert_eq!(
        gated.count("slow started"),
        2,
        "it can run once it has ended"
    );
}

#[tokio::test]
async fn runs_two_model_jobs_at_once_and_queues_the_rest_once() {
    let api = Api::new().await;
    let gated = Gated::new();
    let models = [
        gated.job("model-1", JobLane::Model),
        gated.job("model-2", JobLane::Model),
    ];
    let scheduler = Scheduler::default();
    let mut started = scheduler
        .tick(&models, &api.state, Utc::now())
        .await
        .unwrap();
    gated.until("model-1 started").await;
    gated.until("model-2 started").await;

    let rest = [
        gated.job("model-3", JobLane::Model),
        gated.job("quick", JobLane::Independent),
    ];
    gated.open("quick");
    for _ in 0..2 {
        started.extend(scheduler.tick(&rest, &api.state, Utc::now()).await.unwrap());
        started.pop().expect("quick").await.unwrap();
    }
    assert_eq!(gated.count("quick ended"), 2);
    assert_eq!(gated.count("model-3 started"), 0);
    // Waiting takes no lease, so a run by hand still goes ahead.
    assert!(get_job_run(api.db(), "model-3").await.unwrap().is_none());

    for name in ["model-1", "model-3", "model-2"] {
        gated.open(name);
        gated.until(&format!("{name} ended")).await;
    }
    finish(started).await;
    assert_eq!(gated.count("model-3 started"), 1);
    let log = gated.log();
    let at = |entry: &str| log.iter().position(|e| e == entry).unwrap();
    assert!(at("model-1 ended") < at("model-3 started"), "{log:?}");
}

#[tokio::test]
async fn a_memory_job_waits_for_a_model_slot() {
    let api = Api::new().await;
    let gated = Gated::new();
    let scheduler = Scheduler::default();
    let models = [
        gated.job("model-1", JobLane::Model),
        gated.job("model-2", JobLane::Model),
    ];
    let mut started = scheduler
        .tick(&models, &api.state, Utc::now())
        .await
        .unwrap();
    gated.until("model-1 started").await;
    gated.until("model-2 started").await;
    let memory = [gated.job("memory", JobLane::Memory)];
    started.extend(
        scheduler
            .tick(&memory, &api.state, Utc::now())
            .await
            .unwrap(),
    );
    // A whole run of another job later, it still hasn't started.
    gated.open("quick");
    tick(
        &scheduler,
        &[gated.job("quick", JobLane::Independent)],
        &api,
    )
    .await;
    assert_eq!(gated.count("memory started"), 0);
    for name in ["memory", "model-1", "model-2"] {
        gated.open(name);
    }
    finish(started).await;
    let log = gated.log();
    let memory_started = log.iter().position(|e| e == "memory started").unwrap();
    assert!(
        log[..memory_started].iter().any(|e| e.ends_with("ended")),
        "{log:?}"
    );
}

#[tokio::test]
async fn a_memory_job_that_fails_doesnt_stop_the_ones_after_it() {
    let api = Api::new().await;
    let runs = Arc::new(AtomicUsize::new(0));
    let memory = |job: JobDefinition| JobDefinition {
        lane: JobLane::Memory,
        ..job
    };
    let jobs = [
        memory(job("fails", every_hours(1), |_| async {
            Err("boom".into())
        })),
        memory(job("panics", every_hours(1), |_| async { panic!("boom") })),
        memory(counter("last", runs.clone())),
    ];
    tick(&Scheduler::default(), &jobs, &api).await;
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    for name in ["fails", "panics"] {
        let run = get_job_run(api.db(), name).await.unwrap().unwrap();
        assert_eq!(run.last_status.as_deref(), Some("error"), "{name}");
    }
}

#[tokio::test]
async fn skips_a_queued_job_that_was_run_by_hand_while_it_waited() {
    let api = Api::new().await;
    let gated = Gated::new();
    let scheduler = Scheduler::default();
    let busy = [
        gated.job("model-1", JobLane::Model),
        gated.job("model-2", JobLane::Model),
    ];
    let mut started = scheduler.tick(&busy, &api.state, Utc::now()).await.unwrap();
    gated.until("model-1 started").await;
    gated.until("model-2 started").await;

    let runs = Arc::new(AtomicUsize::new(0));
    let queued = JobDefinition {
        lane: JobLane::Model,
        ..counter("queued", runs.clone())
    };
    started.extend(
        scheduler
            .tick(std::slice::from_ref(&queued), &api.state, Utc::now())
            .await
            .unwrap(),
    );
    // The slots don't apply to a run by hand.
    run_job(&queued, &api.state, Utc::now(), JobTrigger::Manual)
        .await
        .unwrap();
    gated.open("model-1");
    gated.open("model-2");
    finish(started).await;
    assert_eq!(runs.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn runs_the_memory_jobs_in_order_across_ticks() {
    let api = Api::new().await;
    let gated = Gated::new();
    let scheduler = Scheduler::default();
    let jobs = ["sync", "digest", "rollup"].map(|name| gated.job(name, JobLane::Memory));
    let mut started = scheduler
        .tick(&jobs[..2], &api.state, Utc::now())
        .await
        .unwrap();
    gated.until("sync started").await;
    // The rollup comes due while the digest is still to come.
    started.extend(scheduler.tick(&jobs, &api.state, Utc::now()).await.unwrap());
    // Opened last first, so only the lane can keep the order.
    for name in ["rollup", "digest", "sync"] {
        gated.open(name);
    }
    finish(started).await;
    assert_eq!(
        gated.log(),
        [
            "sync started",
            "sync ended",
            "digest started",
            "digest ended",
            "rollup started",
            "rollup ended",
        ]
    );
}

#[tokio::test]
async fn a_scheduled_job_that_panics_can_run_on_the_next_tick() {
    let api = Api::new().await;
    let runs = Arc::new(AtomicUsize::new(0));
    let panicking = {
        let runs = runs.clone();
        job(
            "test-panics",
            JobSchedule::Interval(Duration::ZERO),
            move |_| {
                runs.fetch_add(1, Ordering::SeqCst);
                async { panic!("boom") }
            },
        )
    };
    let scheduler = Scheduler::default();
    for _ in 0..2 {
        tick(&scheduler, std::slice::from_ref(&panicking), &api).await;
    }
    assert_eq!(runs.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn renews_the_lease_of_a_run_that_outlasts_it() {
    let api = Api::new().await;
    let gated = Gated::new();
    let mut long = gated.job("long", JobLane::Independent);
    long.lease = Some(Duration::from_secs(3));
    let running = {
        let state = api.state.clone();
        tokio::spawn(async move { run_job(&long, &state, Utc::now(), JobTrigger::Manual).await })
    };
    gated.until("long started").await;
    crate::common::until("the run to outlast its first lease", || async {
        let run = get_job_run(api.db(), "long").await.unwrap().unwrap();
        let held = run.lease_until.unwrap().0 - run.last_started_at.unwrap().0;
        (held.num_milliseconds() > 3_500).then_some(())
    })
    .await;
    assert!(
        claim_job(api.db(), "long", DEFAULT_LEASE)
            .await
            .unwrap()
            .is_none()
    );
    gated.open("long");
    running.await.unwrap().unwrap();
    let run = get_job_run(api.db(), "long").await.unwrap().unwrap();
    assert!(run.lease_until.is_none());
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
async fn reports_each_run_to_the_agent_field_page_ending_in_done_or_error() {
    let api = Api::new().await;
    let ok = job("test-ok", every_hours(4), |_| async {
        Ok(JobResult::default())
    });
    let fails = job("test-fails", every_hours(4), |_| async {
        Err("boom".to_string())
    });
    let mut seen = api.state.activity.subscribe();
    run_job(&ok, &api.state, Utc::now(), JobTrigger::Manual)
        .await
        .unwrap();
    run_job(&fails, &api.state, Utc::now(), JobTrigger::Schedule)
        .await
        .unwrap();
    let mut events = Vec::new();
    while let Ok(event) = seen.try_recv() {
        events.push((
            event.source,
            serde_json::to_value(event.kind).unwrap(),
            event.label,
        ));
    }
    let expected = [
        ("job test-ok", "spawn", "manual"),
        ("job test-ok", "done", "ok"),
        ("job test-fails", "spawn", "schedule"),
        ("job test-fails", "error", "job failed"),
    ]
    .map(|(source, kind, label)| (source.to_string(), json!(kind), label.to_string()));
    assert_eq!(events, expected);
}

#[tokio::test]
async fn runs_only_what_is_due() {
    let api = Api::new().await;
    let runs = Arc::new(AtomicUsize::new(0));
    let jobs = [counter("test-counter", runs.clone())];

    let scheduler = Scheduler::default();
    tick(&scheduler, &jobs, &api).await;
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    // Not due again for four hours, so a second tick is a no-op.
    tick(&scheduler, &jobs, &api).await;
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
    assert!(before.iter().all(|s| s.next_run_at.is_none()));

    claim_job(api.db(), "test-a", DEFAULT_LEASE).await.unwrap();
    let after = job_statuses(&jobs, api.db(), Utc::now()).await.unwrap();
    let a = after.iter().find(|s| s.name == "test-a").unwrap();
    assert!(a.running);
    assert!(!a.due);
    assert!(a.next_run_at.unwrap().0 > Utc::now());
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

// registry.test.ts

#[test]
fn runs_the_memory_jobs_after_what_they_read() {
    let names: Vec<_> = all_jobs()
        .into_iter()
        .filter(|j| j.lane == JobLane::Memory)
        .map(|j| j.name)
        .collect();
    assert_eq!(
        names,
        [
            "github-review-sync",
            "cc-session-digest",
            "consolidate-events",
            "daily-rollup",
        ]
    );
}

async fn tick_names(api: &Api) -> Vec<String> {
    all_jobs_with_agent_jobs(&api.state)
        .await
        .into_iter()
        .map(|j| j.name.into_owned())
        .collect()
}

#[tokio::test]
async fn adds_the_users_jobs_to_the_ones_that_ship_as_code() {
    let api = Api::new().await;
    let job = create_agent_job(api.db(), agent_job_store::input())
        .await
        .unwrap();
    let names = tick_names(&api).await;
    assert!(names.contains(&"consolidate-events".to_string()));
    assert!(names.contains(&job_scheduler_name(job.id)));
}

#[tokio::test]
async fn leaves_a_paused_job_out() {
    let api = Api::new().await;
    let paused = AgentJobInput {
        name: "paused".into(),
        enabled: false,
        ..agent_job_store::input()
    };
    let paused = create_agent_job(api.db(), paused).await.unwrap();
    let names = tick_names(&api).await;
    assert!(!names.contains(&job_scheduler_name(paused.id)));
    let built_in: Vec<String> = all_jobs()
        .into_iter()
        .chain(yarvis_server::features::factory::instance_jobs(&api.state))
        .map(|j| j.name.into_owned())
        .collect();
    assert_eq!(names, built_in);
}

#[tokio::test]
async fn resolves_a_paused_job_so_it_can_still_be_tried_by_hand() {
    let api = Api::new().await;
    let paused = AgentJobInput {
        enabled: false,
        ..agent_job_store::input()
    };
    let paused = create_agent_job(api.db(), paused).await.unwrap();
    assert!(
        find_any_job(&api.state, &job_scheduler_name(paused.id))
            .await
            .is_some()
    );
}

#[tokio::test]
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

// config.test.ts

mod config {
    use yarvis_server::features::jobs::config::{
        JobConfig, JobConfigUpdate, get_job_config, save_job_config,
    };
    use yarvis_server::settings::SettingsStore;

    fn settings(dir: &tempfile::TempDir) -> SettingsStore {
        SettingsStore::new(dir.path().join("settings.json"))
    }

    #[tokio::test]
    async fn returns_the_built_in_defaults_when_nothing_is_saved() {
        let dir = tempfile::tempdir().unwrap();
        let config = get_job_config(&settings(&dir)).await.unwrap();
        assert_eq!(config, JobConfig::default());
        assert!(!config.cc_digest_enabled);
        assert!(config.cc_digest_project_dirs.is_empty());
        assert!(!config.cc_digest_all_workspaces);
    }

    #[tokio::test]
    async fn saves_and_reads_back_the_config() {
        let dir = tempfile::tempdir().unwrap();
        let store = settings(&dir);
        let saved = save_job_config(
            &store,
            JobConfigUpdate {
                cc_digest_enabled: true,
                cc_digest_project_dirs: vec!["-Users-me-project".into()],
                cc_digest_all_workspaces: Some(true),
            },
        )
        .await
        .unwrap();
        assert!(saved.cc_digest_enabled);
        assert_eq!(saved.cc_digest_project_dirs, vec!["-Users-me-project"]);
        assert!(saved.cc_digest_all_workspaces);
        assert_eq!(get_job_config(&store).await.unwrap(), saved);
    }

    #[tokio::test]
    async fn keeps_a_single_stored_config_across_saves() {
        let dir = tempfile::tempdir().unwrap();
        let store = settings(&dir);
        for dirs in [["a"], ["b"]] {
            save_job_config(
                &store,
                JobConfigUpdate {
                    cc_digest_enabled: true,
                    cc_digest_project_dirs: dirs.map(String::from).to_vec(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        }
        assert_eq!(
            get_job_config(&store).await.unwrap(),
            JobConfig {
                cc_digest_enabled: true,
                cc_digest_project_dirs: vec!["b".into()],
                cc_digest_all_workspaces: false,
            }
        );
    }
}

// agentJobs.test.ts: the store. Running a job is 3E's.

mod agent_job_store {
    use chrono::{Duration as Days, Utc};
    use yarvis_server::features::jobs::agent_jobs::*;
    use yarvis_server::features::jobs::scheduler::JobTrigger;
    use yarvis_server::features::jobs::store::{DEFAULT_LEASE, claim_job};

    use crate::common::features::Api;

    pub(super) fn input() -> AgentJobInput {
        AgentJobInput {
            name: "morning sweep".into(),
            description: None,
            cron: "0 9 * * *".into(),
            prompt: "summarize what is waiting for me".into(),
            enabled: true,
            target: AgentJobTarget::Yarvis { specialist: None },
        }
    }

    async fn lease_age_secs(api: &Api, id: uuid::Uuid) -> i64 {
        sqlx::query_scalar(
            "SELECT extract(epoch FROM now() - last_started_at)::bigint FROM job_runs WHERE name = $1",
        )
        .bind(job_scheduler_name(id))
        .fetch_one(api.db())
        .await
        .unwrap()
    }

    /// Moves the anchor that creating the job set back a month.
    async fn backdate_anchor(api: &Api, id: uuid::Uuid) {
        let moved = sqlx::query(
            "UPDATE job_runs SET last_started_at = now() - interval '30 days' WHERE name = $1",
        )
        .bind(job_scheduler_name(id))
        .execute(api.db())
        .await
        .unwrap()
        .rows_affected();
        assert_eq!(moved, 1, "creating the job should have anchored it");
    }

    #[tokio::test]
    async fn round_trips_a_yarvis_job() {
        let api = Api::new().await;
        let target = AgentJobTarget::Yarvis {
            specialist: Some("planner".into()),
        };
        let job = create_agent_job(
            api.db(),
            AgentJobInput {
                target: target.clone(),
                ..input()
            },
        )
        .await
        .unwrap();
        assert_eq!(job.target, target);
        assert_eq!(list_agent_jobs(api.db()).await.unwrap()[0].id, job.id);
    }

    #[tokio::test]
    async fn round_trips_a_claude_code_job_with_its_directory() {
        let api = Api::new().await;
        let target = AgentJobTarget::ClaudeCode {
            cwd: "/Users/me/dev/app".into(),
            model: None,
            permission_mode: Some("plan".into()),
        };
        let job = create_agent_job(
            api.db(),
            AgentJobInput {
                target: target.clone(),
                ..input()
            },
        )
        .await
        .unwrap();
        assert_eq!(job.target, target);
        assert_eq!(
            get_agent_job(api.db(), job.id)
                .await
                .unwrap()
                .unwrap()
                .target,
            target
        );
    }

    #[tokio::test]
    async fn changes_a_jobs_backend_on_update() {
        let api = Api::new().await;
        let job = create_agent_job(api.db(), input()).await.unwrap();
        let updated = update_agent_job(
            api.db(),
            job.id,
            AgentJobInput {
                target: AgentJobTarget::ClaudeCode {
                    cwd: "/tmp".into(),
                    model: Some("sonnet".into()),
                    permission_mode: None,
                },
                ..input()
            },
        )
        .await
        .unwrap()
        .unwrap();
        assert!(matches!(updated.target, AgentJobTarget::ClaudeCode { .. }));
    }

    #[tokio::test]
    async fn takes_the_jobs_runs_with_it_when_it_is_deleted() {
        let api = Api::new().await;
        let job = create_agent_job(api.db(), input()).await.unwrap();
        start_agent_job_run(api.db(), job.id, JobTrigger::Manual, Utc::now())
            .await
            .unwrap();
        assert!(delete_agent_job(api.db(), job.id).await.unwrap());
        assert!(
            list_agent_job_runs(api.db(), job.id, 50)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn lists_a_config_this_build_cant_read_as_a_job_that_wont_run() {
        let api = Api::new().await;
        let job = create_agent_job(api.db(), input()).await.unwrap();
        sqlx::query("UPDATE scheduled_jobs SET agent_kind = 'somebody-elses-agent' WHERE id = $1")
            .bind(job.id)
            .execute(api.db())
            .await
            .unwrap();
        let listed = &list_agent_jobs(api.db()).await.unwrap()[0];
        assert_eq!(
            listed.target,
            AgentJobTarget::Yarvis {
                specialist: Some(UNREADABLE_TARGET.into())
            }
        );
    }

    #[test]
    fn reads_a_malformed_config_tolerantly() {
        let target = read_target(
            "claude-code",
            &serde_json::json!({ "cwd": 7, "model": "", "permissionMode": "yolo" }),
        );
        assert_eq!(
            target,
            AgentJobTarget::ClaudeCode {
                cwd: String::new(),
                model: None,
                permission_mode: None,
            }
        );
    }

    #[tokio::test]
    async fn re_anchors_the_schedule_when_a_paused_job_is_switched_back_on() {
        let api = Api::new().await;
        let paused = AgentJobInput {
            enabled: false,
            ..input()
        };
        let job = create_agent_job(api.db(), paused).await.unwrap();
        // A month-old start would otherwise make the 09:00 firing overdue the
        // moment the job is switched back on.
        backdate_anchor(&api, job.id).await;
        update_agent_job(api.db(), job.id, input()).await.unwrap();
        assert!(lease_age_secs(&api, job.id).await < 60);
    }

    #[tokio::test]
    async fn re_anchors_when_the_schedule_itself_changes() {
        let api = Api::new().await;
        let job = create_agent_job(api.db(), input()).await.unwrap();
        backdate_anchor(&api, job.id).await;
        let evening = AgentJobInput {
            cron: "0 18 * * *".into(),
            ..input()
        };
        update_agent_job(api.db(), job.id, evening).await.unwrap();
        assert!(lease_age_secs(&api, job.id).await < 60);
    }

    #[tokio::test]
    async fn leaves_the_anchor_alone_for_an_edit_that_doesnt_change_when_it_runs() {
        let api = Api::new().await;
        let job = create_agent_job(api.db(), input()).await.unwrap();
        backdate_anchor(&api, job.id).await;
        let renamed = AgentJobInput {
            name: "renamed".into(),
            ..input()
        };
        update_agent_job(api.db(), job.id, renamed).await.unwrap();
        assert!(lease_age_secs(&api, job.id).await > 60);
    }

    #[tokio::test]
    async fn takes_the_lease_row_with_the_job_when_it_is_deleted() {
        let api = Api::new().await;
        let job = create_agent_job(api.db(), input()).await.unwrap();
        claim_job(api.db(), &job_scheduler_name(job.id), DEFAULT_LEASE)
            .await
            .unwrap();
        delete_agent_job(api.db(), job.id).await.unwrap();
        let leases: i64 = sqlx::query_scalar("SELECT count(*) FROM job_runs WHERE name = $1")
            .bind(job_scheduler_name(job.id))
            .fetch_one(api.db())
            .await
            .unwrap();
        assert_eq!(leases, 0);
    }

    #[tokio::test]
    async fn closes_a_run_left_open_by_an_app_that_stopped_mid_run() {
        let api = Api::new().await;
        let job = create_agent_job(api.db(), input()).await.unwrap();
        let hour_ago = Utc::now() - Days::hours(1);
        start_agent_job_run(api.db(), job.id, JobTrigger::Schedule, hour_ago)
            .await
            .unwrap();
        let failed = fail_stale_runs(api.db(), job.id, Utc::now() - Days::minutes(1))
            .await
            .unwrap();
        assert_eq!(failed, 1);
        let runs = list_agent_job_runs(api.db(), job.id, 50).await.unwrap();
        assert_eq!(runs[0].status, "error");
    }

    #[tokio::test]
    async fn drops_runs_past_the_age_ceiling_even_when_few_have_been_kept() {
        let api = Api::new().await;
        let job = create_agent_job(api.db(), input()).await.unwrap();
        let long_ago = Utc::now() - Days::days(200);
        start_agent_job_run(api.db(), job.id, JobTrigger::Schedule, long_ago)
            .await
            .unwrap();
        start_agent_job_run(api.db(), job.id, JobTrigger::Schedule, Utc::now())
            .await
            .unwrap();
        prune_agent_job_runs(api.db(), job.id, MAX_RUNS_KEPT, Utc::now())
            .await
            .unwrap();
        assert_eq!(
            list_agent_job_runs(api.db(), job.id, 50)
                .await
                .unwrap()
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn keeps_only_the_most_recent_runs() {
        let api = Api::new().await;
        let job = create_agent_job(api.db(), input()).await.unwrap();
        for i in 0..5 {
            let at = Utc::now() - Days::seconds(i);
            start_agent_job_run(api.db(), job.id, JobTrigger::Schedule, at)
                .await
                .unwrap();
        }
        prune_agent_job_runs(api.db(), job.id, 2, Utc::now())
            .await
            .unwrap();
        let runs = list_agent_job_runs(api.db(), job.id, 50).await.unwrap();
        assert_eq!(runs.len(), 2);
        assert!(runs[0].started_at > runs[1].started_at);
    }

    #[tokio::test]
    async fn records_a_runs_outcome() {
        let api = Api::new().await;
        let job = create_agent_job(api.db(), input()).await.unwrap();
        let run = start_agent_job_run(api.db(), job.id, JobTrigger::Manual, Utc::now())
            .await
            .unwrap();
        assert_eq!(run.status, "running");
        assert_eq!(run.trigger, "manual");
        finish_agent_job_run(api.db(), run.id, AgentJobRunStatus::Ok, Some("done"), None)
            .await
            .unwrap();
        let run = get_agent_job_run(api.db(), run.id).await.unwrap().unwrap();
        assert_eq!(run.status, "ok");
        assert_eq!(run.output.as_deref(), Some("done"));
        assert!(run.finished_at.is_some());
    }

    #[test]
    fn keeps_both_ends_of_an_over_long_answer() {
        let truncated = truncate_output(&format!("{}{}", "a".repeat(100), "b".repeat(100)), 20);
        assert!(truncated.starts_with("aaaa"));
        assert!(truncated.ends_with("bbbb"));
        assert!(truncated.contains("truncated"));
        assert_eq!(truncate_output("short", 20), "short");
    }

    #[test]
    fn names_a_jobs_lease_after_its_id() {
        let id = uuid::Uuid::new_v4();
        let name = job_scheduler_name(id);
        assert_eq!(name, format!("agent-job:{id}"));
        assert_eq!(job_id_from_scheduler_name(&name), Some(id));
        assert_eq!(job_id_from_scheduler_name("consolidate-events"), None);
        assert_eq!(job_id_from_scheduler_name("agent-job:nope"), None);
    }

    // "what the panel is shown"

    #[tokio::test]
    async fn gives_each_job_its_next_firing_and_last_run() {
        let api = Api::new().await;
        let job = create_agent_job(api.db(), input()).await.unwrap();
        start_agent_job_run(api.db(), job.id, JobTrigger::Manual, Utc::now())
            .await
            .unwrap();
        let statuses = agent_job_statuses(api.db(), Utc::now()).await.unwrap();
        let status = &statuses[0];
        assert!(status.cron_valid);
        assert!(status.next_run_at.is_some());
        assert!(status.running);
        assert_eq!(status.last_run.as_ref().unwrap().job_id, job.id);
    }

    #[tokio::test]
    async fn stops_calling_a_run_running_once_it_cannot_still_be_going() {
        let api = Api::new().await;
        let job = create_agent_job(api.db(), input()).await.unwrap();
        let hour_ago = Utc::now() - Days::hours(1);
        start_agent_job_run(api.db(), job.id, JobTrigger::Schedule, hour_ago)
            .await
            .unwrap();
        let statuses = agent_job_statuses(api.db(), Utc::now()).await.unwrap();
        assert!(!statuses[0].running);
    }

    #[tokio::test]
    async fn has_no_next_firing_for_a_disabled_job() {
        let api = Api::new().await;
        let paused = AgentJobInput {
            enabled: false,
            ..input()
        };
        create_agent_job(api.db(), paused).await.unwrap();
        let statuses = agent_job_statuses(api.db(), Utc::now()).await.unwrap();
        assert!(statuses[0].next_run_at.is_none());
    }

    #[tokio::test]
    async fn pairs_each_job_with_its_own_latest_run() {
        let api = Api::new().await;
        let a = create_agent_job(api.db(), input()).await.unwrap();
        let b_input = AgentJobInput {
            name: "b".into(),
            ..input()
        };
        let b = create_agent_job(api.db(), b_input).await.unwrap();
        let older = Utc::now() - Days::minutes(5);
        start_agent_job_run(api.db(), a.id, JobTrigger::Schedule, older)
            .await
            .unwrap();
        let newest = start_agent_job_run(api.db(), a.id, JobTrigger::Manual, Utc::now())
            .await
            .unwrap();
        let statuses = agent_job_statuses(api.db(), Utc::now()).await.unwrap();
        let of = |id| statuses.iter().find(|s| s.job.id == id).unwrap();
        assert_eq!(of(a.id).last_run.as_ref().unwrap().id, newest.id);
        assert!(of(b.id).last_run.is_none());
    }
}

// routes.test.ts: "scheduled agent job routes" and the config routes.

mod agent_job_routes {
    use axum::http::StatusCode;
    use serde_json::{Value, json};
    use yarvis_server::features::jobs::store::{DEFAULT_LEASE, claim_job, get_job_run};
    use yarvis_server::settings::SettingsStore;

    use crate::common::features::Api;

    fn body() -> Value {
        json!({
            "name": "morning sweep",
            "cron": "0 9 * * *",
            "prompt": "summarize what is waiting for me",
            "enabled": true,
            "target": { "kind": "yarvis", "specialist": null },
        })
    }

    fn body_with(over: Value) -> Value {
        let mut body = body();
        for (k, v) in over.as_object().unwrap() {
            body[k] = v.clone();
        }
        body
    }

    async fn create(api: &Api, body: Value) -> String {
        let (status, created) = api.call("POST", "/api/jobs/agent-jobs", Some(body)).await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        created["job"]["id"].as_str().unwrap().to_string()
    }

    async fn status_of(api: &Api, method: &str, path: &str, body: Option<Value>) -> StatusCode {
        api.call(method, path, body).await.0
    }

    #[tokio::test]
    async fn requires_authentication() {
        let api = Api::new().await;
        let (status, _) = api.call_as(None, "GET", "/api/jobs/agent-jobs", None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn creates_a_job_and_lists_it_with_its_next_firing() {
        let api = Api::new().await;
        create(&api, body()).await;
        let (status, listed) = api.get("/api/jobs/agent-jobs").await;
        assert_eq!(status, StatusCode::OK);
        let jobs = listed["jobs"].as_array().unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0]["job"]["name"], "morning sweep");
        assert_eq!(
            jobs[0]["job"]["target"],
            json!({ "kind": "yarvis", "specialist": null })
        );
        assert_eq!(jobs[0]["cronValid"], true);
        assert!(jobs[0]["nextRunAt"].is_string());
        assert!(jobs[0]["lastRun"].is_null());
        assert_eq!(jobs[0]["running"], false);
    }

    #[tokio::test]
    async fn refuses_a_schedule_the_runner_could_not_honor() {
        let api = Api::new().await;
        let bad = body_with(json!({ "cron": "every other tuesday" }));
        assert_eq!(
            status_of(&api, "POST", "/api/jobs/agent-jobs", Some(bad)).await,
            StatusCode::BAD_REQUEST
        );
    }

    #[tokio::test]
    async fn refuses_an_unknown_agent_backend() {
        let api = Api::new().await;
        let bad = body_with(json!({ "target": { "kind": "somebody-elses-agent", "cwd": "/tmp" } }));
        assert_eq!(
            status_of(&api, "POST", "/api/jobs/agent-jobs", Some(bad)).await,
            StatusCode::BAD_REQUEST
        );
    }

    #[tokio::test]
    async fn refuses_a_claude_code_job_with_no_working_directory() {
        let api = Api::new().await;
        let bad = body_with(json!({ "target": { "kind": "claude-code", "cwd": "" } }));
        assert_eq!(
            status_of(&api, "POST", "/api/jobs/agent-jobs", Some(bad)).await,
            StatusCode::BAD_REQUEST
        );
    }

    #[tokio::test]
    async fn refuses_a_model_that_would_read_as_another_flag() {
        let api = Api::new().await;
        let bad = body_with(json!({
            "target": { "kind": "claude-code", "cwd": "/tmp", "model": "--dangerously-skip-permissions" }
        }));
        assert_eq!(
            status_of(&api, "POST", "/api/jobs/agent-jobs", Some(bad)).await,
            StatusCode::BAD_REQUEST
        );
    }

    #[tokio::test]
    async fn trims_what_it_stores_and_keeps_a_claude_code_target() {
        let api = Api::new().await;
        let id = create(
            &api,
            body_with(json!({
                "name": "  spaced  ",
                "target": { "kind": "claude-code", "cwd": " /tmp ", "model": "sonnet", "permissionMode": "plan" }
            })),
        )
        .await;
        let (_, listed) = api.get("/api/jobs/agent-jobs").await;
        let job = &listed["jobs"][0]["job"];
        assert_eq!(job["id"], id.as_str());
        assert_eq!(job["name"], "spaced");
        assert_eq!(
            job["target"],
            json!({ "kind": "claude-code", "cwd": "/tmp", "model": "sonnet", "permissionMode": "plan" })
        );
    }

    #[tokio::test]
    async fn refuses_an_unknown_permission_mode() {
        let api = Api::new().await;
        let bad = body_with(json!({
            "target": { "kind": "claude-code", "cwd": "/tmp", "permissionMode": "yolo" }
        }));
        assert_eq!(
            status_of(&api, "POST", "/api/jobs/agent-jobs", Some(bad)).await,
            StatusCode::BAD_REQUEST
        );
    }

    #[tokio::test]
    async fn updates_a_job() {
        let api = Api::new().await;
        let id = create(&api, body()).await;
        let edit = body_with(json!({ "name": "evening sweep", "enabled": false }));
        let (status, updated) = api
            .call("PUT", &format!("/api/jobs/agent-jobs/{id}"), Some(edit))
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(updated["job"]["name"], "evening sweep");
        assert_eq!(updated["job"]["enabled"], false);
    }

    #[tokio::test]
    async fn turns_a_job_off_and_on_without_touching_the_rest() {
        let api = Api::new().await;
        let id = create(&api, body()).await;
        let (_, before) = api.get("/api/jobs/agent-jobs").await;
        let path = format!("/api/jobs/agent-jobs/{id}/enabled");
        for enabled in [false, true] {
            // Long ago, so switching it back on has to anchor it again.
            sqlx::query("UPDATE job_runs SET last_started_at = now() - interval '30 days'")
                .execute(api.db())
                .await
                .unwrap();
            let (status, saved) = api
                .call("PUT", &path, Some(json!({ "enabled": enabled })))
                .await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(saved["job"]["enabled"], enabled);
            assert_eq!(saved["job"]["prompt"], before["jobs"][0]["job"]["prompt"]);
        }
        let recent: bool = sqlx::query_scalar(
            "SELECT last_started_at > now() - interval '1 minute' FROM job_runs WHERE name = $1",
        )
        .bind(format!("agent-job:{id}"))
        .fetch_one(api.db())
        .await
        .unwrap();
        assert!(recent);
        let missing = "/api/jobs/agent-jobs/00000000-0000-0000-0000-000000000000/enabled";
        let off = Some(json!({ "enabled": false }));
        assert_eq!(
            status_of(&api, "PUT", missing, off).await,
            StatusCode::NOT_FOUND
        );
    }

    #[tokio::test]
    async fn deletes_a_job() {
        let api = Api::new().await;
        let id = create(&api, body()).await;
        let (status, deleted) = api
            .call("DELETE", &format!("/api/jobs/agent-jobs/{id}"), None)
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(deleted, json!({ "deleted": true }));
        let (_, listed) = api.get("/api/jobs/agent-jobs").await;
        assert!(listed["jobs"].as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn answers_404_for_a_job_that_isnt_there() {
        let api = Api::new().await;
        let missing = "00000000-0000-0000-0000-000000000000";
        for (method, path, body) in [
            ("GET", format!("/api/jobs/agent-jobs/{missing}/runs"), None),
            ("DELETE", format!("/api/jobs/agent-jobs/{missing}"), None),
            (
                "PUT",
                format!("/api/jobs/agent-jobs/{missing}"),
                Some(body()),
            ),
            ("POST", format!("/api/jobs/agent-jobs/{missing}/run"), None),
        ] {
            assert_eq!(
                status_of(&api, method, &path, body).await,
                StatusCode::NOT_FOUND,
                "{method} {path}"
            );
        }
    }

    #[tokio::test]
    async fn serves_a_jobs_history() {
        let api = Api::new().await;
        let id = create(&api, body()).await;
        let (status, history) = api.get(&format!("/api/jobs/agent-jobs/{id}/runs")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(history, json!({ "runs": [] }));
    }

    #[tokio::test]
    async fn records_a_run_and_serves_its_history() {
        let api = Api::new().await;
        let id = create(&api, body()).await;
        // No provider is configured here, so the run fails. That is the path
        // worth checking: the history has to hold a failure as readably as a
        // success, since that is what a user comes to the panel to find out.
        let (status, outcome) = api
            .call("POST", &format!("/api/jobs/agent-jobs/{id}/run"), None)
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(outcome["status"], "error");

        let (_, history) = api.get(&format!("/api/jobs/agent-jobs/{id}/runs")).await;
        let runs = history["runs"].as_array().unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0]["status"], "error");
        assert_eq!(runs[0]["trigger"], "manual");
        assert!(!runs[0]["error"].as_str().unwrap().is_empty());
    }

    #[tokio::test]
    async fn runs_a_paused_job_on_demand_since_trying_one_before_scheduling_it_is_the_point() {
        let api = Api::new().await;
        let id = create(
            &api,
            body_with(json!({ "name": "paused sweep", "enabled": false })),
        )
        .await;
        let (status, _) = api
            .call("POST", &format!("/api/jobs/agent-jobs/{id}/run"), None)
            .await;
        assert_eq!(status, StatusCode::OK);
        let (_, history) = api.get(&format!("/api/jobs/agent-jobs/{id}/runs")).await;
        assert_eq!(history["runs"].as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn answers_409_while_a_copy_of_the_job_is_already_running() {
        let api = Api::new().await;
        let id = create(&api, body()).await;
        claim_job(api.db(), &format!("agent-job:{id}"), DEFAULT_LEASE)
            .await
            .unwrap();
        let (status, outcome) = api
            .call("POST", &format!("/api/jobs/agent-jobs/{id}/run"), None)
            .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(outcome["status"], "busy");
    }

    #[tokio::test]
    async fn still_lists_the_jobs_this_repo_ships_as_code() {
        let api = Api::new().await;
        let (_, listed) = api.get("/api/jobs").await;
        let jobs = listed["jobs"].as_array().unwrap();
        assert!(jobs.iter().any(|job| job["name"] == "consolidate-events"));
    }

    #[tokio::test]
    async fn refuses_a_second_job_with_the_same_name_rather_than_failing_on_the_index() {
        let api = Api::new().await;
        create(&api, body()).await;
        let (status, refused) = api.call("POST", "/api/jobs/agent-jobs", Some(body())).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(refused["error"], "a job with that name already exists");

        let other = create(&api, body_with(json!({ "name": "other" }))).await;
        let (status, _) = api
            .call(
                "PUT",
                &format!("/api/jobs/agent-jobs/{other}"),
                Some(body()),
            )
            .await;
        assert_eq!(status, StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn answers_400_not_500_for_an_id_that_isnt_a_uuid() {
        let api = Api::new().await;
        for (method, path, body) in [
            ("GET", "/api/jobs/agent-jobs/nope/runs", None),
            ("DELETE", "/api/jobs/agent-jobs/nope", None),
            ("PUT", "/api/jobs/agent-jobs/nope", Some(body())),
            ("POST", "/api/jobs/agent-jobs/nope/run", None),
        ] {
            assert_eq!(
                status_of(&api, method, path, body).await,
                StatusCode::BAD_REQUEST,
                "{method} {path}"
            );
        }
    }

    #[tokio::test]
    async fn re_anchors_through_the_route_when_a_paused_job_is_resumed() {
        let api = Api::new().await;
        let id = create(&api, body_with(json!({ "enabled": false }))).await;
        let name = format!("agent-job:{id}");
        // Saving a job anchors it, or it would never come due (#626).
        let saved = get_job_run(api.db(), &name).await.unwrap().unwrap();
        assert!(saved.last_started_at.is_some());
        assert!(saved.lease_until.is_none(), "anchoring takes no lease");
        sqlx::query(
            "UPDATE job_runs SET last_started_at = now() - interval '30 days' WHERE name = $1",
        )
        .bind(&name)
        .execute(api.db())
        .await
        .unwrap();
        api.call("PUT", &format!("/api/jobs/agent-jobs/{id}"), Some(body()))
            .await;
        let run = get_job_run(api.db(), &name).await.unwrap().unwrap();
        assert!(run.last_started_at.unwrap() > saved.last_started_at.unwrap());
        assert!(run.lease_until.is_none(), "anchoring takes no lease");
    }

    // The config routes.

    fn with_settings(api: &mut Api, dir: &tempfile::TempDir) {
        api.state.settings = SettingsStore::new(dir.path().join("settings.json"));
        api.state.claude_home = dir.path().join("claude");
    }

    #[tokio::test]
    async fn serves_the_default_config_and_the_projects_there_are_to_allow() {
        let mut api = Api::new().await;
        let dir = tempfile::tempdir().unwrap();
        with_settings(&mut api, &dir);
        let project = dir.path().join("claude/projects/-Users-me-app");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("s1.jsonl"), "{}\n").unwrap();

        let (status, body) = api.get("/api/jobs/config").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body["config"],
            json!({
                "ccDigestEnabled": false,
                "ccDigestProjectDirs": [],
                "ccDigestAllWorkspaces": false,
            })
        );
        let available = body["availableProjectDirs"].as_array().unwrap();
        assert_eq!(available.len(), 1);
        assert_eq!(available[0]["dir"], "-Users-me-app");
    }

    #[tokio::test]
    async fn saves_the_config() {
        let mut api = Api::new().await;
        let dir = tempfile::tempdir().unwrap();
        with_settings(&mut api, &dir);
        let config = json!({
            "ccDigestEnabled": true,
            "ccDigestProjectDirs": ["-Users-me-app"],
            "ccDigestAllWorkspaces": true,
        });
        let (status, body) = api
            .call("PUT", "/api/jobs/config", Some(config.clone()))
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["config"], config);
        assert_eq!(api.get("/api/jobs/config").await.1["config"], config);
    }

    #[tokio::test]
    async fn a_save_from_a_client_without_the_workspaces_choice_keeps_it() {
        let mut api = Api::new().await;
        let dir = tempfile::tempdir().unwrap();
        with_settings(&mut api, &dir);
        for (choice, enabled) in [(Some(true), true), (None, false)] {
            let mut config = json!({ "ccDigestEnabled": enabled, "ccDigestProjectDirs": [] });
            if let Some(choice) = choice {
                config["ccDigestAllWorkspaces"] = json!(choice);
            }
            let (status, _) = api.call("PUT", "/api/jobs/config", Some(config)).await;
            assert_eq!(status, StatusCode::OK);
        }
        let config = &api.get("/api/jobs/config").await.1["config"];
        assert_eq!(config["ccDigestEnabled"], false);
        assert_eq!(config["ccDigestAllWorkspaces"], true);
    }

    #[tokio::test]
    async fn refuses_a_project_dir_that_is_a_path() {
        let mut api = Api::new().await;
        let dir = tempfile::tempdir().unwrap();
        with_settings(&mut api, &dir);
        for dirs in [json!(["../secrets"]), json!(["a/b"]), json!([""])] {
            let config = json!({ "ccDigestEnabled": true, "ccDigestProjectDirs": dirs });
            assert_eq!(
                status_of(&api, "PUT", "/api/jobs/config", Some(config)).await,
                StatusCode::BAD_REQUEST,
                "{dirs}"
            );
        }
        let missing_field = json!({ "ccDigestEnabled": true });
        assert_eq!(
            status_of(&api, "PUT", "/api/jobs/config", Some(missing_field)).await,
            StatusCode::BAD_REQUEST
        );
    }

    #[tokio::test]
    async fn saving_the_config_needs_admin() {
        let mut api = Api::new().await;
        let dir = tempfile::tempdir().unwrap();
        with_settings(&mut api, &dir);
        let chat = api
            .token_with(&[
                yarvis_server::auth::Scope::Read,
                yarvis_server::auth::Scope::Chat,
            ])
            .await;
        let config = json!({ "ccDigestEnabled": true, "ccDigestProjectDirs": [] });
        let (status, _) = api
            .call_as(Some(&chat), "PUT", "/api/jobs/config", Some(config))
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = api
            .call_as(Some(&chat), "POST", "/api/jobs/agent-jobs", Some(body()))
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
}
