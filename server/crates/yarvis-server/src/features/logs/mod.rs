//! The bounded, redacted tail of the server's log that `/api/logs` serves.
//! The Diagnostics view reads it so a failure can be looked at from inside
//! the app. Ported from `sidecar/src/lib/log.ts` and `logs/routes.ts`.

pub mod state;

pub use state::{LogEntry, LogLevel, LogQuery, LogTail, RedactingWriter, TailLayer};

use axum::extract::{Query, State};
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use crate::AppState;
use crate::error::ApiError;

/// `/api/sidecar/api/logs`.
pub fn router() -> Router<AppState> {
    Router::new().route("/", get(recent))
}

/// The query as sent; every value is checked by hand, as the sidecar's zod
/// schema did, so a bad one is a 400 rather than ignored.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawQuery {
    min_level: Option<String>,
    scope: Option<String>,
    contains: Option<String>,
    after: Option<String>,
    limit: Option<String>,
}

#[derive(Serialize)]
struct RecentLogs {
    entries: Vec<LogEntry>,
    scopes: Vec<String>,
}

/// Needs no database: reading the log is how a server that couldn't reach its
/// database gets diagnosed.
async fn recent(
    State(state): State<AppState>,
    Query(raw): Query<RawQuery>,
) -> Result<Json<RecentLogs>, ApiError> {
    let query = parse_query(raw).map_err(ApiError::bad_request)?;
    Ok(Json(RecentLogs {
        entries: state.log_tail.recent(&query),
        scopes: state.log_tail.known_scopes(),
    }))
}

fn parse_query(raw: RawQuery) -> Result<LogQuery, String> {
    let min_level = raw
        .min_level
        .map(|level| {
            LogLevel::parse(&level)
                .ok_or_else(|| "minLevel must be one of debug, info, warn, error".to_string())
        })
        .transpose()?;
    let scope = raw.scope.map(|s| capped(s, 32, "scope")).transpose()?;
    let contains = raw
        .contains
        .map(|s| capped(s, 200, "contains"))
        .transpose()?;
    let after = raw
        .after
        .map(|a| {
            a.trim()
                .parse::<u64>()
                .map_err(|_| "after must be a whole number of 0 or more".to_string())
        })
        .transpose()?;
    let limit = raw
        .limit
        .map(|l| match l.trim().parse::<usize>() {
            Ok(n) if (1..=2000).contains(&n) => Ok(n),
            _ => Err("limit must be a whole number from 1 to 2000".to_string()),
        })
        .transpose()?;
    Ok(LogQuery {
        min_level,
        scope,
        contains,
        after,
        limit,
    })
}

/// zod's `.max()` counts code points.
fn capped(value: String, max: usize, name: &str) -> Result<String, String> {
    if value.chars().count() > max {
        Err(format!("{name} must be at most {max} characters"))
    } else {
        Ok(value)
    }
}
