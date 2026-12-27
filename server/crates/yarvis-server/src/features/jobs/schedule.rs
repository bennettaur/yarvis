//! When a job is due.
//!
//! Three shapes: an interval suits work whose value is freshness
//! (consolidate the last few hours of events), a daily anchor suits work that
//! summarizes a finished day and would write a half-day summary at any other
//! hour, and a cron expression carries the timing a user picked for a job
//! they wrote (`cron.rs`).

use std::time::Duration;

use chrono::{DateTime, TimeZone, Timelike, Utc};
use serde::ser::{Serialize, SerializeMap, Serializer};

use super::cron::{is_cron_due, next_cron_run};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobSchedule {
    /// Work whose value is freshness.
    Interval(Duration),
    /// Due once per local calendar day, from `hour` (0–23). Compares days,
    /// not elapsed time, so a machine asleep at the hour still runs once, late.
    Daily { hour: u32 },
    /// A user's cron expression (croner). Never backfills a first run.
    Cron(String),
}

/// The shape the Jobs UI reads: `{ kind: "interval",
/// everyMs }`, `{ kind: "daily", hour }` or `{ kind: "cron", expression }`.
impl Serialize for JobSchedule {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(2))?;
        match self {
            Self::Interval(every) => {
                map.serialize_entry("kind", "interval")?;
                map.serialize_entry("everyMs", &(every.as_millis() as u64))?;
            }
            Self::Daily { hour } => {
                map.serialize_entry("kind", "daily")?;
                map.serialize_entry("hour", hour)?;
            }
            Self::Cron(expression) => {
                map.serialize_entry("kind", "cron")?;
                map.serialize_entry("expression", expression)?;
            }
        }
        map.end()
    }
}

pub const fn every_hours(hours: u64) -> JobSchedule {
    JobSchedule::Interval(Duration::from_secs(hours * 3600))
}

pub const fn daily_at(hour: u32) -> JobSchedule {
    JobSchedule::Daily { hour }
}

/// Whether a job should start now. A built-in job that has never run is
/// always due, so a fresh install summarizes what it already has rather than
/// waiting out a full interval.
///
/// A daily job is due once the local hour has been reached on a day it hasn't
/// run on yet. Comparing days rather than elapsed time is what lets it
/// survive a machine asleep at the anchor hour: it fires late on the same day
/// instead of being skipped, and still only once.
///
/// Pure. `now` carries its zone, so tests pin the local day.
pub fn is_due<Tz: TimeZone>(
    schedule: &JobSchedule,
    last_started_at: Option<DateTime<Utc>>,
    now: &DateTime<Tz>,
) -> bool {
    match (schedule, last_started_at) {
        // Cron has its own never-run rule: a user's job waits for its next
        // firing, so it is matched before the shared one.
        (JobSchedule::Cron(expression), last) => is_cron_due(expression, last, now),
        (_, None) => true,
        (JobSchedule::Interval(every), Some(last)) => (now.with_timezone(&Utc) - last)
            .to_std()
            .is_ok_and(|elapsed| elapsed >= *every),
        (JobSchedule::Daily { hour }, Some(last)) => {
            now.hour() >= *hour
                && last.with_timezone(&now.timezone()).date_naive() != now.date_naive()
        }
    }
}

/// When a job next comes due by [`is_due`]'s rules, in the past when it already
/// is. `None` when a built-in job has never run, since it is due at once, or
/// when a cron expression never fires again.
pub fn next_due<Tz: TimeZone>(
    schedule: &JobSchedule,
    last_started_at: Option<DateTime<Utc>>,
    now: &DateTime<Tz>,
) -> Option<DateTime<Utc>> {
    let zone = now.timezone();
    match (schedule, last_started_at) {
        (JobSchedule::Cron(expression), last) => {
            let since = last.map_or_else(|| now.clone(), |last| last.with_timezone(&zone));
            next_cron_run(expression, &since).map(|at| at.with_timezone(&Utc))
        }
        (_, None) => None,
        (JobSchedule::Interval(every), Some(last)) => {
            Some(last + chrono::Duration::from_std(*every).ok()?)
        }
        (JobSchedule::Daily { hour }, Some(last)) => {
            let today = now.date_naive();
            let ran_today = last.with_timezone(&zone).date_naive() == today;
            let day = if ran_today { today.succ_opt()? } else { today };
            // A clock change can skip the hour; the job then runs at the next one.
            (*hour..24)
                .filter_map(|hour| day.and_hms_opt(hour, 0, 0))
                .find_map(|at| zone.from_local_datetime(&at).earliest())
                .map(|at| at.with_timezone(&Utc))
        }
    }
}

#[cfg(test)]
mod tests {
    use chrono::FixedOffset;

    use super::*;

    /// A fixed zone, so the local day is the same on any machine.
    fn at(raw: &str) -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339(&format!("{raw}-04:00")).unwrap()
    }

    fn ran(raw: &str) -> Option<DateTime<Utc>> {
        Some(at(raw).with_timezone(&Utc))
    }

    #[test]
    fn treats_a_job_that_has_never_run_as_due() {
        assert!(is_due(&every_hours(4), None, &at("2026-08-24T09:00:00")));
        assert!(is_due(&daily_at(3), None, &at("2026-08-24T01:00:00")));
    }

    #[test]
    fn holds_an_interval_job_until_the_interval_has_elapsed() {
        let schedule = every_hours(4);
        let last = ran("2026-08-24T06:00:00");
        assert!(!is_due(&schedule, last, &at("2026-08-24T09:59:00")));
        assert!(is_due(&schedule, last, &at("2026-08-24T10:00:00")));
    }

    #[test]
    fn holds_a_daily_job_until_its_anchor_hour() {
        let schedule = daily_at(3);
        let last = ran("2026-08-23T03:10:00");
        assert!(!is_due(&schedule, last, &at("2026-08-24T02:59:00")));
        assert!(is_due(&schedule, last, &at("2026-08-24T03:00:00")));
    }

    #[test]
    fn hands_a_cron_schedule_to_the_cron_rules_which_wait_for_a_first_firing() {
        let schedule = JobSchedule::Cron("0 9 * * *".into());
        // Unlike the built-in shapes, a job the user wrote does not backfill.
        assert!(!is_due(&schedule, None, &at("2026-08-24T09:30:00")));
        assert!(is_due(
            &schedule,
            ran("2026-08-23T09:00:00"),
            &at("2026-08-24T09:00:10")
        ));
    }

    #[test]
    fn runs_a_daily_job_once_per_day_even_when_it_fires_late() {
        let schedule = daily_at(3);
        // Machine asleep at 03:00; the job is still due when it wakes at noon.
        assert!(is_due(
            &schedule,
            ran("2026-08-23T03:00:00"),
            &at("2026-08-24T12:00:00")
        ));
        // And not again later the same day.
        assert!(!is_due(
            &schedule,
            ran("2026-08-24T12:00:00"),
            &at("2026-08-24T23:00:00")
        ));
    }

    #[test]
    fn compares_local_days_not_utc_days() {
        // 22:00 at -04:00 is 02:00 UTC the next day. Both runs fall on the
        // same local day, so the second isn't due.
        let schedule = daily_at(3);
        assert!(!is_due(
            &schedule,
            ran("2026-08-24T04:00:00"),
            &at("2026-08-24T22:00:00")
        ));
    }

    #[test]
    fn says_when_a_job_next_comes_due() {
        let now = at("2026-08-24T09:00:00");
        let next = |schedule: &JobSchedule, last| {
            next_due(schedule, last, &now).map(|at| at.with_timezone(&now.timezone()))
        };
        let interval = every_hours(4);
        assert_eq!(
            next(&interval, ran("2026-08-24T06:00:00")),
            Some(at("2026-08-24T10:00:00"))
        );
        assert_eq!(next(&interval, None), None);
        let daily = daily_at(3);
        assert_eq!(
            next(&daily, ran("2026-08-24T03:00:00")),
            Some(at("2026-08-25T03:00:00"))
        );
        // Missed this morning, so it has been due since then.
        assert_eq!(
            next(&daily, ran("2026-08-23T03:00:00")),
            Some(at("2026-08-24T03:00:00"))
        );
        let cron = JobSchedule::Cron("0 12 * * *".into());
        assert_eq!(next(&cron, None), Some(at("2026-08-24T12:00:00")));
    }

    #[test]
    fn serializes_in_the_sidecars_shape() {
        assert_eq!(
            serde_json::to_value(every_hours(4)).unwrap(),
            serde_json::json!({ "kind": "interval", "everyMs": 14_400_000 })
        );
        assert_eq!(
            serde_json::to_value(daily_at(3)).unwrap(),
            serde_json::json!({ "kind": "daily", "hour": 3 })
        );
        assert_eq!(
            serde_json::to_value(JobSchedule::Cron("0 9 * * *".into())).unwrap(),
            serde_json::json!({ "kind": "cron", "expression": "0 9 * * *" })
        );
    }
}
