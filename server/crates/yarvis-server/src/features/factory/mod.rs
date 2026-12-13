//! The factory: a queue of tickets, each built by an agent session in a
//! workspace of its own until it has a draft PR for the user to review.
//! `docs/features/factory.md` describes it for users.

pub mod config;
pub mod engine;
pub mod routes;
pub mod store;

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use futures_util::FutureExt;

use crate::AppState;
use crate::features::jobs::schedule::JobSchedule;
use crate::features::jobs::scheduler::{JobDefinition, JobResult};

/// `/api/sidecar/api/factory`.
pub fn router() -> Router<AppState> {
    routes::router()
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
                Ok(JobResult {
                    cursor: None,
                    skipped: summary.is_empty(),
                    detail: Some(format!(
                        "started {}, {} PR(s) ready, {} failed",
                        summary.started, summary.pr_open, summary.failed
                    )),
                })
            }
            .boxed()
        }),
        lease: None,
    }]
}
