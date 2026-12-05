//! Small helpers shared by the tool families of the modules ported before
//! chat (tasks, projects, todos, events, memory, alarms, calendar).

use chrono::NaiveDate;
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_llm::generate::ToolError;

use crate::AppState;

/// The pattern zod's `isoDate` regex emitted for a `YYYY-MM-DD` date.
pub const ISO_DATE_PATTERN: &str = r"^\d{4}-\d{2}-\d{2}$";

/// The app database, or a tool failure when it isn't ready.
pub fn pool(state: &AppState) -> Result<PgPool, ToolError> {
    state
        .db
        .pool()
        .cloned()
        .map_err(|e| ToolError::Failed(e.to_string()))
}

/// A database error as a tool failure.
pub fn failed(error: impl std::fmt::Display) -> ToolError {
    ToolError::Failed(error.to_string())
}

/// A `YYYY-MM-DD` date that is also a real calendar day.
pub fn iso_date(raw: &str, field: &str) -> Result<NaiveDate, ToolError> {
    let shaped = raw.len() == 10
        && raw.bytes().enumerate().all(|(i, b)| {
            if i == 4 || i == 7 {
                b == b'-'
            } else {
                b.is_ascii_digit()
            }
        });
    shaped
        .then(|| NaiveDate::parse_from_str(raw, "%Y-%m-%d").ok())
        .flatten()
        .ok_or_else(|| ToolError::InvalidInput(format!("{field}: YYYY-MM-DD")))
}

/// An id the sidecar passed straight to Postgres. A string that isn't a uuid
/// can't name a row, so it reads as "not found" (`None`) rather than failing.
pub fn loose_uuid(raw: &str) -> Option<Uuid> {
    Uuid::parse_str(raw).ok()
}

/// A datetime carrying `Z` or an offset, as `yarvis_llm::schema::DATETIME_PATTERN` requires.
pub fn offset_datetime(raw: &str, field: &str) -> Result<yarvis_db::Timestamp, ToolError> {
    chrono::DateTime::parse_from_rfc3339(raw)
        .map(|t| yarvis_db::Timestamp(t.with_timezone(&chrono::Utc)))
        .map_err(|_| {
            ToolError::InvalidInput(format!("{field}: an ISO 8601 datetime with an offset"))
        })
}

/// A schema for a string that is one of `values`, for `#[schemars(schema_with)]`.
pub fn string_enum(values: &[&str]) -> schemars::Schema {
    schemars::json_schema!({ "type": "string", "enum": values })
}

pub fn priority_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    string_enum(&["urgent", "high", "medium", "low"])
}
