//! The `reflect-report` job.

use std::sync::Arc;

use chrono::Local;
use futures_util::FutureExt;
use serde_json::json;

use super::service::{DueReport, make_due_report};
use crate::features::agent_runs::service::RunDeps;
use crate::features::github::github_client;
use crate::features::jobs::schedule::every_hours;
use crate::features::jobs::scheduler::{JobContext, JobDefinition, JobLane, JobResult};
use crate::features::review_workspaces::rereview::run::DefaultRereviewDeps;

pub fn reflect_report_job() -> JobDefinition {
    JobDefinition {
        name: "reflect-report".into(),
        description: "When reports are on in Reflect, makes the one for the week or two weeks that just ended and tells you it is ready.".into(),
        // Hourly, so one GitHub couldn't be read for is only an hour late.
        schedule: every_hours(1),
        run: Arc::new(|ctx| run(ctx).boxed()),
        lease: None,
        lane: JobLane::Independent,
    }
}

async fn run(ctx: JobContext) -> Result<JobResult, String> {
    let github = github_client(&ctx.state).await?;
    // The last period found with nothing to report, so it isn't counted every hour.
    let empty = (ctx.cursor.as_ref())
        .and_then(|cursor| serde_json::from_value(cursor.get("empty")?.clone()).ok());
    let now = ctx.now.with_timezone(&Local);
    let provider = DefaultRereviewDeps {
        state: ctx.state.clone(),
    };
    let deps = RunDeps::default();
    let due = make_due_report(&ctx.state, &now, github.as_ref(), empty, &provider, deps).await?;
    Ok(match due {
        DueReport::Made(_) => JobResult {
            detail: Some("made a report".into()),
            ..Default::default()
        },
        DueReport::Empty(days) => JobResult {
            skipped: true,
            detail: Some("no decided PR had a report, and reviewers found nothing on yours".into()),
            cursor: Some(json!({ "empty": days })),
        },
        DueReport::Unread => JobResult {
            skipped: true,
            detail: Some("couldn't read the comments on your PRs, trying again in an hour".into()),
            ..Default::default()
        },
        DueReport::NotDue => JobResult {
            skipped: true,
            ..Default::default()
        },
    })
}
