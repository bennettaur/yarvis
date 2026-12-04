//! Small helpers shared by the tool families of the modules ported before
//! chat (tasks, projects, todos, events, memory, alarms, calendar).

use chrono::NaiveDate;
use serde::{Deserialize, Deserializer};
use serde_json::Value;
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

/// Tells a field the model left out (`None`) from one it set to `null`
/// (`Some(None)`). Use with `#[serde(default)]`.
pub fn double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// Makes an optional property of `schema` nullable, as zod's
/// `.nullable().optional()` emitted it. `input_schema` drops the `null` an
/// `Option` carries, which is right for a plain `.optional()` field only.
pub fn make_nullable(schema: &mut Value, property: &str) {
    let Some(slot) = schema
        .get_mut("properties")
        .and_then(|p| p.get_mut(property))
    else {
        return;
    };
    let mut inner = slot.take();
    // `#[serde(default)]` on the field adds a `default: null` zod never emitted.
    if let Some(map) = inner.as_object_mut() {
        map.remove("default");
    }
    *slot = serde_json::json!({ "anyOf": [inner, { "type": "null" }] });
}

// The item schema of a list of zod `.uuid()` strings, for `#[schemars(with)]`.
// No doc comment: it would become the schema's description.
#[derive(schemars::JsonSchema)]
#[schemars(extend("format" = "uuid", "pattern" = yarvis_llm::schema::UUID_PATTERN))]
#[allow(dead_code)]
pub struct UuidString(String);

/// zod's `.datetime({ offset: true })`: an ISO 8601 datetime with `Z` or an offset.
pub const DATETIME_PATTERN: &str = r"^(?:(?:\d\d[2468][048]|\d\d[13579][26]|\d\d0[48]|[02468][048]00|[13579][26]00)-02-29|\d{4}-(?:(?:0[13578]|1[02])-(?:0[1-9]|[12]\d|3[01])|(?:0[469]|11)-(?:0[1-9]|[12]\d|30)|(?:02)-(?:0[1-9]|1\d|2[0-8])))T(?:(?:[01]\d|2[0-3]):[0-5]\d:[0-5]\d(?:\.\d+)?(?:Z|([+-](?:[01]\d|2[0-3]):[0-5]\d)))$";

/// A datetime carrying `Z` or an offset, as [`DATETIME_PATTERN`] requires.
pub fn offset_datetime(raw: &str, field: &str) -> Result<yarvis_db::Timestamp, ToolError> {
    chrono::DateTime::parse_from_rfc3339(raw)
        .map(|t| yarvis_db::Timestamp(t.with_timezone(&chrono::Utc)))
        .map_err(|_| {
            ToolError::InvalidInput(format!("{field}: an ISO 8601 datetime with an offset"))
        })
}

/// zod's `.min()`/`.max()` on a string, which count UTF-16 code units.
pub fn check_len(value: &str, min: usize, max: usize, field: &str) -> Result<(), ToolError> {
    let len = value.encode_utf16().count();
    if len < min || len > max {
        return Err(ToolError::InvalidInput(format!(
            "{field} must be {min} to {max} characters"
        )));
    }
    Ok(())
}

/// [`check_len`] for an optional field.
pub fn check_opt_len(
    value: Option<&str>,
    min: usize,
    max: usize,
    field: &str,
) -> Result<(), ToolError> {
    value.map_or(Ok(()), |v| check_len(v, min, max, field))
}

/// zod's `.int().min()/.max()` on an optional number.
pub fn check_range(value: Option<i64>, min: i64, max: i64, field: &str) -> Result<(), ToolError> {
    match value {
        Some(v) if v < min || v > max => Err(ToolError::InvalidInput(format!(
            "{field} must be {min} to {max}"
        ))),
        _ => Ok(()),
    }
}

/// A schema for a string that is one of `values`, for `#[schemars(schema_with)]`.
pub fn string_enum(values: &[&str]) -> schemars::Schema {
    schemars::json_schema!({ "type": "string", "enum": values })
}

pub fn priority_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    string_enum(&["urgent", "high", "medium", "low"])
}
