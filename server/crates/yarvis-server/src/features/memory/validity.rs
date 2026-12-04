//! Whether a memory's claim holds at an instant, and the validity window a
//! tool caller asks for, turned into the timestamps a memory stores.

use std::sync::LazyLock;

use chrono::{DateTime, Local, NaiveDateTime, TimeZone, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};

/// Whether a memory's claim holds at a given instant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Validity {
    Current,
    Upcoming,
    Expired,
}

/// The end of a window is exclusive: a window that closes at `at` has closed.
pub fn validity_at(
    valid_from: DateTime<Utc>,
    valid_until: Option<DateTime<Utc>>,
    at: DateTime<Utc>,
) -> Validity {
    if valid_from > at {
        return Validity::Upcoming;
    }
    if valid_until.is_some_and(|until| until <= at) {
        return Validity::Expired;
    }
    Validity::Current
}

/// ISO 8601 durations limited to weeks, days, hours and minutes. Months and
/// years vary in length, so those go through an explicit `validUntil` instead.
static ISO_DURATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^P(?:([0-9]+)W)?(?:([0-9]+)D)?(?:T(?:([0-9]+)H)?(?:([0-9]+)M)?)?$")
        .expect("the duration pattern compiles")
});

const MINUTE_MS: f64 = 60_000.0;

/// The longest window a claim can be given. A claim meant to hold longer should
/// leave the window out, and the cap stops one confirmation from pinning a
/// memory as current for centuries.
const MAX_WINDOW_MS: f64 = 10.0 * 365.0 * 24.0 * 60.0 * MINUTE_MS;

/// Milliseconds in an ISO 8601 duration like `PT1H` or `P1DT12H`, or `None`
/// if it isn't a usable one. The parts are read as floats, as JavaScript's
/// `Number` did, so a huge part lands past the cap instead of overflowing.
pub fn parse_duration(text: &str) -> Option<i64> {
    let captures = ISO_DURATION.captures(text)?;
    let part = |i: usize| {
        captures
            .get(i)
            .map_or(0.0, |m| m.as_str().parse::<f64>().unwrap_or(f64::INFINITY))
    };
    let ms = (((part(1) * 7.0 + part(2)) * 24.0 + part(3)) * 60.0 + part(4)) * MINUTE_MS;
    (ms > 0.0 && ms <= MAX_WINDOW_MS).then_some(ms as i64)
}

/// Parses an ISO 8601 datetime. One without an offset is read in the server's
/// timezone, which is the user's own machine.
pub fn parse_instant(text: &str) -> Option<DateTime<Utc>> {
    if let Ok(t) = DateTime::parse_from_rfc3339(text) {
        return Some(t.with_timezone(&Utc));
    }
    let naive = NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.f")
        .or_else(|_| NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M"))
        .ok()?;
    Local
        .from_local_datetime(&naive)
        .earliest()
        .map(|t| t.with_timezone(&Utc))
}

/// The validity fields a tool call may carry.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidityWindowRequest {
    pub valid_from: Option<String>,
    pub valid_for: Option<String>,
    pub valid_until: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ResolvedValidityWindow {
    pub valid_from: Option<DateTime<Utc>>,
    pub valid_until: Option<DateTime<Utc>>,
}

/// `measured_from` is where a window without its own `validFrom` starts: now,
/// or a later start for a memory that hasn't begun to hold yet. The error is
/// the message the tool answers with.
pub fn resolve_validity_window(
    request: &ValidityWindowRequest,
    measured_from: DateTime<Utc>,
) -> Result<ResolvedValidityWindow, &'static str> {
    if request.valid_for.is_some() && request.valid_until.is_some() {
        return Err("give validFor or validUntil, not both");
    }
    let valid_from = match &request.valid_from {
        Some(raw) => Some(parse_instant(raw).ok_or("validFrom must be an ISO 8601 datetime")?),
        None => None,
    };
    let start = valid_from.unwrap_or(measured_from);

    let valid_until = if let Some(valid_for) = &request.valid_for {
        let ms = parse_duration(valid_for)
            .ok_or("validFor must be a duration between a minute and ten years")?;
        Some(start + chrono::Duration::milliseconds(ms))
    } else if let Some(raw) = &request.valid_until {
        let until = parse_instant(raw).ok_or("validUntil must be an ISO 8601 datetime")?;
        let window_ms = (until - start).num_milliseconds() as f64;
        if window_ms <= 0.0 {
            return Err("validUntil must be after the claim starts");
        }
        if window_ms > MAX_WINDOW_MS {
            return Err("validUntil can be at most ten years after the claim starts");
        }
        Some(until)
    } else {
        None
    };
    Ok(ResolvedValidityWindow {
        valid_from,
        valid_until,
    })
}
