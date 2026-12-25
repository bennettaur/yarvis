//! Claude Code introspection routes, mounted under `/api/cc`: read-only
//! access to the local `~/.claude` data (sessions, plans, history). No
//! database required.
//!
//! Any device with the default scope can read every transcript and the whole
//! prompt history through these, as it could through the proxy. Narrowing that
//! is a product decision, not a porting one.

mod line;
mod parse;
mod sessions;

use std::io;

use axum::extract::{Path, State};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{Value, json};

pub use parse::{
    ActivityTurn, ContextUse, HistoryEntry, MAX_CONTEXT_TOKENS, RecentActivity, SessionSummary,
    TranscriptEntry,
};
pub use sessions::{
    PlanInfo, ProjectInfo, SessionFileInfo, cc_project_dir_for, default_claude_home, get_plan,
    get_transcript, latest_session_file, list_plans, list_projects, list_session_files,
    list_sessions, read_context_use, read_session_activity, read_session_activity_by_id,
    recent_history, session_cwd,
};

use super::QueryPairs;
use crate::AppState;
use crate::error::{ApiError, ApiResult};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/projects", get(projects_route))
        .route("/projects/{dir}/sessions", get(sessions_route))
        .route("/projects/{dir}/sessions/{id}", get(transcript_route))
        .route("/plans", get(plans_route))
        .route("/plans/{name}", get(plan_route))
        .route("/history", get(history_route))
}

/// The sessions, transcript and plan routes answer any failure to read what
/// was asked for, a missing file included, with a 400 naming `what`; clients
/// read it that way. Only a failed task is a server error.
fn unreadable(error: io::Error, what: &str) -> ApiError {
    if sessions::is_task_failure(&error) {
        ApiError::internal(error)
    } else {
        ApiError::bad_request(what)
    }
}

async fn projects_route(State(state): State<AppState>) -> ApiResult<Json<Vec<ProjectInfo>>> {
    list_projects(&state.claude_home)
        .await
        .map(Json)
        .map_err(ApiError::internal)
}

async fn sessions_route(
    State(state): State<AppState>,
    Path(dir): Path<String>,
) -> ApiResult<Json<Vec<SessionSummary>>> {
    list_sessions(&state.claude_home, &dir)
        .await
        .map(Json)
        .map_err(|e| unreadable(e, "invalid project"))
}

async fn transcript_route(
    State(state): State<AppState>,
    Path((dir, id)): Path<(String, String)>,
) -> ApiResult<Json<Vec<TranscriptEntry>>> {
    get_transcript(&state.claude_home, &dir, &id)
        .await
        .map(Json)
        .map_err(|e| unreadable(e, "invalid session"))
}

async fn plans_route(State(state): State<AppState>) -> ApiResult<Json<Vec<PlanInfo>>> {
    list_plans(&state.claude_home)
        .await
        .map(Json)
        .map_err(ApiError::internal)
}

async fn plan_route(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> ApiResult<Json<Value>> {
    match get_plan(&state.claude_home, &name).await {
        Ok(content) => Ok(Json(json!({ "name": name, "content": content }))),
        Err(e) => Err(unreadable(e, "invalid plan")),
    }
}

async fn history_route(
    State(state): State<AppState>,
    query: QueryPairs,
) -> ApiResult<Json<Vec<HistoryEntry>>> {
    let limit = history_limit(query.get("limit"));
    recent_history(&state.claude_home, limit, query.get("project"))
        .await
        .map(Json)
        .map_err(ApiError::internal)
}

/// `?limit=` as a count: `Number(raw)` in JavaScript terms (blank is 0, `0x`
/// literals work), a value that isn't a finite number is 50, and a fraction is
/// cut off. Clients depend on these semantics.
fn history_limit(raw: Option<&str>) -> i64 {
    const DEFAULT: i64 = 50;
    let Some(raw) = raw else { return DEFAULT };
    let raw = parse::trim_js(raw);
    let number = if raw.is_empty() {
        0.0
    } else if let Some(n) = radix_number(raw) {
        n
    } else {
        match raw.parse::<f64>() {
            Ok(n) if n.is_finite() => n,
            _ => return DEFAULT,
        }
    };
    number.trunc() as i64
}

/// A `0x`/`0o`/`0b` literal, which `Number()` accepts.
fn radix_number(raw: &str) -> Option<f64> {
    let (radix, digits) = match raw.get(..2)? {
        "0x" | "0X" => (16, &raw[2..]),
        "0o" | "0O" => (8, &raw[2..]),
        "0b" | "0B" => (2, &raw[2..]),
        _ => return None,
    };
    u64::from_str_radix(digits, radix).ok().map(|n| n as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_history_limit_reads_like_javascripts_number() {
        assert_eq!(history_limit(None), 50);
        assert_eq!(history_limit(Some("")), 0);
        assert_eq!(history_limit(Some(" 7 ")), 7);
        assert_eq!(history_limit(Some("1.9")), 1);
        assert_eq!(history_limit(Some("-2")), -2);
        assert_eq!(history_limit(Some("1e2")), 100);
        assert_eq!(history_limit(Some("0x10")), 16);
        for unreadable in ["abc", "NaN", "Infinity", "-Infinity", "1e999"] {
            assert_eq!(history_limit(Some(unreadable)), 50, "{unreadable}");
        }
    }
}
