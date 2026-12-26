//! How often a report is made, and the days each one covers.

use chrono::{DateTime, Datelike, Duration, NaiveDate, TimeZone, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReportSchedule {
    #[default]
    Off,
    Weekly,
    Biweekly,
}

impl ReportSchedule {
    fn weeks(self) -> Option<i64> {
        match self {
            Self::Off => None,
            Self::Weekly => Some(1),
            Self::Biweekly => Some(2),
        }
    }
}

/// Days a report made by hand covers with no schedule set.
const DEFAULT_WEEKS: i64 = 2;

/// Two-week periods count from this Monday, so each starts where the last ended.
const FIRST_MONDAY: NaiveDate = NaiveDate::from_ymd_opt(2026, 1, 5).expect("a real date");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Period {
    pub start: DateTime<Utc>,
    /// Not part of the period.
    pub end: DateTime<Utc>,
}

/// The days a scheduled report covers, by the user's calendar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportDays {
    pub start: NaiveDate,
    /// Not one of them.
    pub end: NaiveDate,
}

/// The last whole period before `now`, from Monday to Monday in its zone.
/// `None` when the schedule is off.
pub fn last_finished_period<Tz: TimeZone>(
    schedule: ReportSchedule,
    now: &DateTime<Tz>,
) -> Option<(ReportDays, Period)> {
    let weeks = schedule.weeks()?;
    let today = now.date_naive();
    let monday = today - Duration::days(today.weekday().num_days_from_monday().into());
    let into_period = (monday - FIRST_MONDAY).num_weeks().rem_euclid(weeks);
    let end = monday - Duration::weeks(into_period);
    let start = end - Duration::weeks(weeks);
    let period = Period {
        start: start_of_day(start, now)?,
        end: start_of_day(end, now)?,
    };
    Some((ReportDays { start, end }, period))
}

/// A clock change can skip midnight; the day then starts at the next hour.
fn start_of_day<Tz: TimeZone>(day: NaiveDate, now: &DateTime<Tz>) -> Option<DateTime<Utc>> {
    (0..24)
        .filter_map(|hour| day.and_hms_opt(hour, 0, 0))
        .find_map(|at| now.timezone().from_local_datetime(&at).earliest())
        .map(|at| at.with_timezone(&Utc))
}

/// The days up to `now` that a report made by hand covers.
pub fn period_up_to(schedule: ReportSchedule, now: DateTime<Utc>) -> Period {
    let weeks = schedule.weeks().unwrap_or(DEFAULT_WEEKS);
    Period {
        start: now - Duration::weeks(weeks),
        end: now,
    }
}

#[cfg(test)]
mod tests {
    use chrono::FixedOffset;

    use super::*;

    fn at(raw: &str) -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339(&format!("{raw}-04:00")).unwrap()
    }

    fn period(schedule: ReportSchedule, now: &str) -> (DateTime<Utc>, DateTime<Utc>) {
        let (days, period) = last_finished_period(schedule, &at(now)).unwrap();
        let midnights = midnights(&days.start.to_string(), &days.end.to_string());
        assert_eq!((period.start, period.end), midnights);
        midnights
    }

    fn midnights(start: &str, end: &str) -> (DateTime<Utc>, DateTime<Utc>) {
        let midnight = |day: &str| at(&format!("{day}T00:00:00")).with_timezone(&Utc);
        (midnight(start), midnight(end))
    }

    #[test]
    fn a_weekly_period_ends_on_the_last_monday() {
        let week = midnights("2026-01-12", "2026-01-19");
        for now in ["2026-01-19T00:00:00", "2026-01-25T23:59:00"] {
            assert_eq!(period(ReportSchedule::Weekly, now), week, "{now}");
        }
    }

    #[test]
    fn two_week_periods_follow_on_from_each_other() {
        let first = midnights("2026-01-05", "2026-01-19");
        for now in ["2026-01-19T06:00:00", "2026-02-01T06:00:00"] {
            assert_eq!(period(ReportSchedule::Biweekly, now), first, "{now}");
        }
        assert_eq!(
            period(ReportSchedule::Biweekly, "2026-02-02T06:00:00"),
            midnights("2026-01-19", "2026-02-02")
        );
    }

    #[test]
    fn nothing_is_due_while_the_schedule_is_off() {
        assert_eq!(
            last_finished_period(ReportSchedule::Off, &at("2026-01-19T06:00:00")),
            None
        );
    }
}
