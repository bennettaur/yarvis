//! The factory: a queue of tickets, each built by an agent session in a
//! workspace of its own until it has a draft PR for the user to review.
//! `docs/features/factory.md` describes it for users.

pub mod app_identity;
mod auto_merge;
pub mod breakdown;
pub mod config;
pub mod containers;
pub mod created_issues;
pub mod criteria_review;
pub mod engine;
pub mod feeder;
pub mod follow_up;
pub(crate) mod forge;
pub mod gh_read;
pub mod integration;
pub mod isolation;
pub mod lines;
pub mod metrics;
pub mod notes;
pub mod pr_review;
pub mod protocol;
pub mod publish_scan;
pub mod queue;
pub mod refine;
pub mod report;
pub mod requests;
pub mod retro;
mod review_run;
pub mod routes;
pub mod shaping;
pub mod ship;
pub mod steps;
pub mod store;
pub mod timing;
pub mod tools;
pub mod tracker;
pub mod turn_end;

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use futures_util::FutureExt;

use crate::AppState;
use crate::features::jobs::schedule::JobSchedule;
use crate::features::jobs::scheduler::{JobDefinition, JobLane, JobResult};

/// `/api/sidecar/api/factory`.
pub fn router() -> Router<AppState> {
    routes::router()
        .nest("/containers", containers::router())
        .nest("/shaping", shaping::routes::router())
}

/// Every minute, on every instance: this instance's factory heartbeat. Its
/// lease is named for the instance, so instances sharing a database don't
/// take turns at it as they do at the factory's tick. The reconcile reads it
/// to tell a live instance's build containers from a gone one's.
pub fn instance_jobs(state: &AppState) -> Vec<JobDefinition> {
    vec![JobDefinition {
        name: format!("factory-heartbeat:{}", state.instance.name).into(),
        description: "Every minute, record that this instance is running, so the factory keeps its build containers.".into(),
        schedule: JobSchedule::Interval(Duration::from_secs(60)),
        run: Arc::new(|ctx| {
            async move {
                containers::reconcile::record_heartbeat(&ctx.state).await?;
                Ok(JobResult {
                    cursor: None,
                    skipped: true,
                    detail: None,
                })
            }
            .boxed()
        }),
        lease: None,
        lane: JobLane::Independent,
    }]
}

/// Every minute: settle building runs and start queued ones. Queueing a
/// ticket also ticks straight away, so this mostly catches finished builds.
pub fn jobs() -> Vec<JobDefinition> {
    vec![JobDefinition {
        name: "factory".into(),
        description: "Every minute, check the factory's builds for a linked PR and start the next queued ticket when there is room.".into(),
        schedule: JobSchedule::Interval(Duration::from_secs(60)),
        run: Arc::new(|ctx| {
            async move {
                let summary = engine::tick(&ctx.state).await?;
                // No detail on an idle tick, so the log isn't a line a minute.
                let detail = (!summary.is_empty()).then(|| {
                    format!(
                        "started {}, {} build(s) sent to PR review, {} failed",
                        summary.started, summary.built, summary.failed
                    )
                });
                Ok(JobResult {
                    cursor: None,
                    skipped: summary.is_empty(),
                    detail,
                })
            }
            .boxed()
        }),
        lease: None,
        lane: JobLane::Independent,
    },
    // A job of its own, so a slow tracker holds up no build and the lease keeps
    // two instances from filing or commenting twice.
    JobDefinition {
        name: "factory-trackers".into(),
        description: "Every minute, file factory tickets in their line's tracker, link their PRs and close the ones that merged.".into(),
        schedule: JobSchedule::Interval(Duration::from_secs(60)),
        run: Arc::new(|ctx| {
            async move {
                let changed = tracker::sync(&ctx.state).await?;
                Ok(JobResult {
                    cursor: None,
                    skipped: changed == 0,
                    detail: (changed > 0).then(|| format!("updated {changed} item(s)")),
                })
            }
            .boxed()
        }),
        lease: None,
        lane: JobLane::Independent,
    },
    JobDefinition {
        name: "factory-feeder".into(),
        description: "Every 10 minutes, top up each factory line that has a feeder from its repo's open issues.".into(),
        schedule: JobSchedule::Interval(feeder::FEED_EVERY),
        run: Arc::new(|ctx| {
            async move {
                let summary = feeder::feed(&ctx.state).await?;
                let detail = (!summary.is_empty()).then(|| {
                    format!("fed {}, passed over {}", summary.fed, summary.skipped)
                });
                Ok(JobResult {
                    cursor: None,
                    skipped: summary.is_empty(),
                    detail,
                })
            }
            .boxed()
        }),
        lease: None,
        lane: JobLane::Independent,
    }]
}
