//! Timestamps as the clients have always read them.
//!
//! The sidecar sent JavaScript `Date`s, which serialize with exactly three
//! fractional digits and a `Z` (`2026-09-01T09:00:00.000Z`). Postgres keeps
//! microseconds, and chrono's own serializer would print them, so every
//! timestamp a route returns goes through [`Timestamp`] to keep that shape.

use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, sqlx::Type)]
#[sqlx(transparent)]
pub struct Timestamp(pub DateTime<Utc>);

impl Timestamp {
    pub fn now() -> Self {
        Self(Utc::now())
    }

    /// Parses the ISO forms JavaScript's `new Date(string)` accepts and the
    /// clients send: a full timestamp with an offset, or a bare date, which
    /// JavaScript reads as midnight UTC.
    pub fn parse(raw: &str) -> Option<Self> {
        if let Ok(t) = DateTime::parse_from_rfc3339(raw) {
            return Some(Self(t.with_timezone(&Utc)));
        }
        let date = chrono::NaiveDate::parse_from_str(raw, "%Y-%m-%d").ok()?;
        Some(Self(date.and_hms_opt(0, 0, 0)?.and_utc()))
    }

    pub fn to_js_string(self) -> String {
        self.0.to_rfc3339_opts(SecondsFormat::Millis, true)
    }
}

/// Panics for a time outside chrono's range (years around ±262,000), which a
/// file's modification time never is.
impl From<std::time::SystemTime> for Timestamp {
    fn from(time: std::time::SystemTime) -> Self {
        Self(time.into())
    }
}

impl Serialize for Timestamp {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_js_string())
    }
}

impl<'de> Deserialize<'de> for Timestamp {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).ok_or_else(|| serde::de::Error::custom("not an ISO 8601 timestamp"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_like_a_javascript_date() {
        let t = Timestamp::parse("2026-09-01T09:00:00.123456+02:00").unwrap();
        assert_eq!(
            serde_json::to_string(&t).unwrap(),
            "\"2026-09-01T07:00:00.123Z\""
        );
    }

    #[test]
    fn a_bare_date_is_midnight_utc_as_javascript_reads_it() {
        let t = Timestamp::parse("2026-09-01").unwrap();
        assert_eq!(t.to_js_string(), "2026-09-01T00:00:00.000Z");
    }

    #[test]
    fn an_offset_is_converted_to_utc() {
        let t = Timestamp::parse("2026-09-01T09:00:00+02:00").unwrap();
        assert_eq!(t.to_js_string(), "2026-09-01T07:00:00.000Z");
    }

    #[test]
    fn what_isnt_a_timestamp_is_refused() {
        assert!(Timestamp::parse("tomorrow").is_none());
        assert!(Timestamp::parse("").is_none());
        // JavaScript would read this as local time, which a server can't
        // know for the client, so it is refused rather than guessed at.
        assert!(Timestamp::parse("2026-09-01T09:00:00").is_none());
    }
}
