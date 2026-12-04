//! Cron expressions for the user's own scheduled jobs.
//!
//! The jobs that ship as code use the interval and daily shapes in
//! `schedule.rs`, which suit work whose timing nobody has an opinion about. A
//! job a person writes is the opposite case ("weekdays at 08:45", "the first
//! of the month"), so those carry a cron expression instead.
//!
//! Evaluated in the zone of the `now` the caller passes, which is the
//! machine's local zone in the scheduler: the user writes "08:45" meaning the
//! clock in front of them, DST shifts included.
//! Ported from `sidecar/src/jobs/cron.ts`.

use chrono::{DateTime, TimeZone, Utc};
use croner::Cron;

/// Guards against a pathological expression before it reaches the parser.
const MAX_EXPRESSION_CHARS: usize = 200;

/// Why an expression won't compile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronProblem {
    pub message: String,
}

/// Compiles an expression, or says why it won't. Callers validate on write so
/// a job is never stored with a schedule the tick would refuse; the tick
/// checks again because an older build could have written the row.
pub fn parse_cron(expression: &str) -> Result<Cron, CronProblem> {
    let trimmed = expression.trim();
    if trimmed.is_empty() {
        return Err(problem("cron expression is empty"));
    }
    if trimmed.chars().count() > MAX_EXPRESSION_CHARS {
        return Err(problem(format!(
            "cron expression is longer than {MAX_EXPRESSION_CHARS} chars"
        )));
    }
    trimmed.parse::<Cron>().map_err(|e| problem(e.to_string()))
}

fn problem(message: impl Into<String>) -> CronProblem {
    CronProblem {
        message: message.into(),
    }
}

pub fn is_valid_cron(expression: &str) -> bool {
    parse_cron(expression).is_ok()
}

/// The next firing strictly after `from`, in `from`'s zone, or `None` when
/// the expression is invalid or never fires again.
pub fn next_cron_run<Tz: TimeZone>(expression: &str, from: &DateTime<Tz>) -> Option<DateTime<Tz>> {
    parse_cron(expression)
        .ok()?
        .find_next_occurrence(from, false)
        .ok()
}

/// Whether a cron job should start now.
///
/// Asked as "was there a firing between the last start and now", not "does
/// this minute match", so a machine asleep at 08:45 still runs the job when
/// it wakes. Comparing against the last start means a job fires at most once
/// per firing time.
///
/// A job that has never run waits for its next firing rather than running at
/// once, unlike the built-in jobs. A user's job runs a prompt with side
/// effects they timed on purpose; saving it at 17:00 is no reason to run the
/// 08:45 job.
pub fn is_cron_due<Tz: TimeZone>(
    expression: &str,
    last_started_at: Option<DateTime<Utc>>,
    now: &DateTime<Tz>,
) -> bool {
    let since = match last_started_at {
        Some(last) => last.with_timezone(&now.timezone()),
        None => now.clone(),
    };
    next_cron_run(expression, &since).is_some_and(|next| next <= *now)
}

#[cfg(test)]
mod tests {
    use chrono::{Datelike, FixedOffset, Timelike};

    use super::*;

    /// A fixed zone, so the tests read the same on any machine.
    fn at(raw: &str) -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339(&format!("{raw}-05:00")).unwrap()
    }

    fn utc(raw: &str) -> Option<DateTime<Utc>> {
        Some(at(raw).with_timezone(&Utc))
    }

    // cron.test.ts: "cron expressions"

    #[test]
    fn accepts_a_five_field_expression() {
        assert!(is_valid_cron("45 8 * * 1-5"));
    }

    #[test]
    fn rejects_nonsense() {
        assert!(!is_valid_cron("every tuesday"));
        assert!(!is_valid_cron(""));
    }

    #[test]
    fn reports_why_an_expression_wont_compile() {
        assert!(parse_cron("99 * * * *").is_err());
    }

    #[test]
    fn refuses_an_expression_past_the_length_cap() {
        let long = format!("0 9 * * {}1", "1,".repeat(100));
        assert!(
            parse_cron(&long)
                .unwrap_err()
                .message
                .contains("longer than")
        );
    }

    #[test]
    fn finds_the_next_firing_after_a_given_instant() {
        let next = next_cron_run("0 9 * * *", &at("2026-03-04T08:00:00")).unwrap();
        assert_eq!(next.hour(), 9);
        assert_eq!(next.day(), 4);
    }

    #[test]
    fn has_no_next_firing_for_an_invalid_expression() {
        assert!(next_cron_run("nope", &Utc::now()).is_none());
    }

    // cron.test.ts: "whether a cron job is due"

    const EVERY_9AM: &str = "0 9 * * *";

    #[test]
    fn waits_for_the_next_scheduled_time_when_the_job_has_never_run() {
        assert!(!is_cron_due(EVERY_9AM, None, &at("2026-03-04T09:00:00")));
    }

    #[test]
    fn is_due_once_the_scheduled_time_has_passed_since_the_last_run() {
        let last = utc("2026-03-03T09:00:00");
        assert!(is_cron_due(EVERY_9AM, last, &at("2026-03-04T09:00:30")));
    }

    #[test]
    fn is_not_due_again_within_the_same_firing() {
        let last = utc("2026-03-04T09:00:00");
        assert!(!is_cron_due(EVERY_9AM, last, &at("2026-03-04T15:00:00")));
    }

    #[test]
    fn fires_late_rather_than_skipping_a_firing_the_machine_slept_through() {
        let last = utc("2026-03-03T09:00:00");
        // Woke at 14:00, hours after the 09:00 firing.
        assert!(is_cron_due(EVERY_9AM, last, &at("2026-03-04T14:00:00")));
    }

    #[test]
    fn is_never_due_on_an_expression_that_no_longer_parses() {
        assert!(!is_cron_due(
            "nope",
            utc("2020-01-01T00:00:00"),
            &Utc::now()
        ));
    }

    #[test]
    fn reads_the_hour_in_nows_zone() {
        // 09:00 at -05:00 is 14:00 UTC, so a 9am job is due then and not at
        // 09:00 UTC.
        let last = utc("2026-03-03T09:00:00");
        assert!(is_cron_due(EVERY_9AM, last, &at("2026-03-04T09:00:00")));
        assert!(!is_cron_due(EVERY_9AM, last, &at("2026-03-04T04:30:00")));
    }
}
