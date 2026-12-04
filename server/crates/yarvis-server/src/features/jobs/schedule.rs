//! When a job is due.

use std::time::Duration;

use chrono::{DateTime, TimeZone, Utc};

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

pub const fn every_hours(hours: u64) -> JobSchedule {
    JobSchedule::Interval(Duration::from_secs(hours * 3600))
}

pub const fn daily_at(hour: u32) -> JobSchedule {
    JobSchedule::Daily { hour }
}

/// Pure. `now` carries its zone, so tests pin the local day.
pub fn is_due<Tz: TimeZone>(
    _schedule: &JobSchedule,
    _last_started_at: Option<DateTime<Utc>>,
    _now: &DateTime<Tz>,
) -> bool {
    unimplemented!("jobs: is_due")
}
