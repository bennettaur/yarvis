//! The hourly `revert-investigation` job.
//! Ported from `sidecar/src/revertInvestigation/job.ts`.

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures_util::FutureExt;
use serde_json::{Value, json};

use super::service::{StartDeps, detect_reverts, settle_finished};
use crate::features::jobs::schedule::JobSchedule;
use crate::features::jobs::scheduler::{JobDefinition, JobResult};

const HOUR: chrono::Duration = chrono::Duration::hours(1);

/// How far back a first run looks.
const BACKFILL: chrono::Duration = chrono::Duration::days(3);

/// Each run re-reads this much before the last one ended; known reverts are skipped.
const OVERLAP: chrono::Duration = chrono::Duration::hours(6);

fn since_from(cursor: Option<&Value>, now: DateTime<Utc>) -> DateTime<Utc> {
    cursor
        .and_then(|c| c.get("nextSince"))
        .and_then(Value::as_str)
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|at| at.with_timezone(&Utc))
        .unwrap_or(now - BACKFILL)
}

pub fn revert_investigation_job(deps: StartDeps) -> JobDefinition {
    JobDefinition {
        name: "revert-investigation".into(),
        description: "Every hour, look for reverts of PRs you shipped in your registered repos and ask whether to investigate them. Tells you when an investigation's write-up is ready.".into(),
        schedule: JobSchedule::Interval(Duration::from_secs(HOUR.num_seconds() as u64)),
        run: Arc::new(move |ctx| {
            let deps = deps.clone();
            async move {
                let since = since_from(ctx.cursor.as_ref(), ctx.now);
                let found = detect_reverts(&ctx.state, since, &deps).await?;
                let db = ctx.state.db.pool().map_err(|e| e.to_string())?;
                let ready = settle_finished(db).await.map_err(|e| e.to_string())?;
                let notes = if found.errors.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", found.errors.join("; "))
                };
                Ok(JobResult {
                    // Always advances: the overlap re-reads the last few hours, and a
                    // repo that keeps failing must not hold every other repo's window open.
                    cursor: Some(json!({
                        "nextSince": (ctx.now - OVERLAP)
                            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
                    })),
                    skipped: found.detected == 0 && ready == 0 && found.errors.is_empty(),
                    detail: Some(format!(
                        "found {} revert(s), {ready} write-up(s) ready{notes}",
                        found.detected
                    )),
                })
            }
            .boxed()
        }),
        lease: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_first_run_looks_back_three_days() {
        let now = Utc::now();
        assert_eq!(since_from(None, now), now - BACKFILL);
    }

    #[test]
    fn a_later_run_starts_from_the_cursor() {
        let now = Utc::now();
        let cursor = json!({ "nextSince": "2026-01-02T03:04:05.000Z" });
        assert_eq!(
            since_from(Some(&cursor), now).to_rfc3339(),
            "2026-01-02T03:04:05+00:00"
        );
    }

    #[test]
    fn an_unreadable_cursor_falls_back_to_the_backfill() {
        let now = Utc::now();
        let cursor = json!({ "nextSince": "yesterday" });
        assert_eq!(since_from(Some(&cursor), now), now - BACKFILL);
    }
}
