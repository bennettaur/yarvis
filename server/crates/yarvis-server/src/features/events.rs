//! The local event log: meaningful actions are recorded here so the
//! consolidation job can later turn them into memories. Private and on the
//! device; UI navigation and Omni layout building are deliberately not
//! events.
//!
//! This is the `events` table in the app schema, not the server's own
//! [`crate::events`] stream that clients subscribe to.

use std::collections::HashMap;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sqlx::{PgPool, Postgres, QueryBuilder};
use uuid::Uuid;
use yarvis_db::Timestamp;

use super::{QueryPairs, json_body};
use crate::AppState;
use crate::error::{ApiError, ApiResult};

/// The types the log accepts. The HTTP route takes only these, so a client
/// can't fill the log with arbitrary types. Dotted `domain.action` names: the
/// consolidation job groups by the leading domain, so a new type belongs under
/// an existing prefix wherever one fits.
pub const EVENT_TYPES: &[&str] = &[
    "chat.started",
    "task.created",
    "task.completed",
    "task.rolled_over",
    "pr.viewed",
    "pr.guide.generated",
    "pr.guide.viewed",
    "pr.insight.created",
    "pr.insight.viewed",
    "pr.commented",
    "pr.approved",
    "pr.changes_requested",
    "pr.review_commented",
    "pr.marked_ready",
    "pr.merged",
    "issue.created",
    "issue.updated",
    "issue.commented",
    "issue.work_started",
    "jira.issue.created",
    "jira.issue.updated",
    "jira.issue.commented",
    "jira.work_started",
    "azure_boards.item.created",
    "azure_boards.item.updated",
    "azure_boards.item.commented",
    "azure_boards.work_started",
    "workspace.created",
    "workspace.repo_added",
    "workspace.session_started",
    "workspace.instruction_sent",
    "workspace.synced",
    "workspace.comment_added",
    "workspace.archived",
    "workspace.viewed",
    "calendar.event_created",
    "todo.created",
    "todo.updated",
    "todo.closed",
    "artifact.created",
    "artifact.updated",
    "work_stream.created",
    "work_stream.closed",
    "project.created",
    "project.updated",
    "project.item_added",
    "memory.consolidated",
    "cc.session_summarized",
    "suggestion.dismissed",
    "alarm.created",
];

/// The types that count as reviewing someone else's code, for the planner's
/// "little review this week" check.
pub const REVIEW_EVENT_TYPES: &[&str] = &[
    "pr.viewed",
    "pr.commented",
    "pr.approved",
    "pr.changes_requested",
    "pr.review_commented",
    "pr.guide.generated",
    "pr.insight.created",
];

pub fn is_event_type(value: &str) -> bool {
    EVENT_TYPES.contains(&value)
}

/// Upper bound on a single list response, so the log can't be read whole.
const MAX_LIMIT: i64 = 1000;
const DEFAULT_LIMIT: i64 = 100;

/// Longest free-text filter accepted; a longer one is a paste, not a query.
const MAX_SEARCH_CHARS: usize = 200;

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct EventRow {
    pub id: Uuid,
    #[serde(rename = "type")]
    #[sqlx(rename = "type")]
    pub kind: String,
    pub source: Option<String>,
    pub payload: Option<Value>,
    pub occurred_at: Timestamp,
    pub processed_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub external_id: Option<String>,
}

#[derive(Debug, Default, Clone)]
pub struct NewEvent<'a> {
    /// One of [`EVENT_TYPES`].
    pub kind: &'a str,
    /// Where it came from, e.g. "chat", "tasks", "github", "alarms".
    pub source: Option<&'a str>,
    pub payload: Option<Value>,
    /// When the action happened; now when absent.
    pub occurred_at: Option<Timestamp>,
    /// The provider's id for the action, so a second report of it is dropped.
    pub external_id: Option<&'a str>,
}

/// Inserts an event and returns the row. Fails on an `external_id` the log
/// already holds; use [`record_event_once`] when that's expected.
pub async fn record_event(db: &PgPool, event: &NewEvent<'_>) -> sqlx::Result<EventRow> {
    sqlx::query_as(
        "INSERT INTO events (type, source, payload, occurred_at, external_id)
         VALUES ($1, $2, $3, coalesce($4, now()), $5) RETURNING *",
    )
    .bind(event.kind)
    .bind(event.source)
    .bind(&event.payload)
    .bind(event.occurred_at)
    .bind(event.external_id)
    .fetch_one(db)
    .await
}

/// Records an action the log may already hold, such as a review submitted in
/// the app and then read back by the GitHub sync. `None` when an event with
/// the same external id exists, which is the expected outcome.
pub async fn record_event_once(
    db: &PgPool,
    event: &NewEvent<'_>,
) -> sqlx::Result<Option<EventRow>> {
    sqlx::query_as(
        "INSERT INTO events (type, source, payload, occurred_at, external_id)
         VALUES ($1, $2, $3, coalesce($4, now()), $5)
         ON CONFLICT (external_id) DO NOTHING RETURNING *",
    )
    .bind(event.kind)
    .bind(event.source)
    .bind(&event.payload)
    .bind(event.occurred_at)
    .bind(event.external_id)
    .fetch_optional(db)
    .await
}

/// For in-process hooks: a logging failure must never break the action that
/// triggered it, so errors are logged and dropped.
pub async fn emit_event(db: &PgPool, event: NewEvent<'_>) {
    let result = if event.external_id.is_some() {
        record_event_once(db, &event).await.map(drop)
    } else {
        record_event(db, &event).await.map(drop)
    };
    if let Err(e) = result {
        tracing::error!("[events] failed to record {}: {e}", event.kind);
    }
}

#[derive(Debug, Default, Clone)]
pub struct ListEvents {
    pub types: Vec<String>,
    pub since: Option<Timestamp>,
    pub until: Option<Timestamp>,
    /// Substring match against the type, source and serialized payload.
    pub search: Option<String>,
    /// Only events not yet folded into memory.
    pub unprocessed_only: bool,
    pub without_external_id: bool,
    pub limit: Option<i64>,
    pub offset: Option<i64>,
    /// Oldest first, the order a consolidation run reads in.
    pub oldest_first: bool,
}

/// The WHERE clause shared by listing and counting, so a page's total is never
/// computed over a different filter than its rows.
fn push_conditions(query: &mut QueryBuilder<Postgres>, options: &ListEvents) {
    query.push(" WHERE true");
    if !options.types.is_empty() {
        query
            .push(" AND type = ANY(")
            .push_bind(options.types.clone())
            .push(")");
    }
    if let Some(since) = options.since {
        query.push(" AND occurred_at >= ").push_bind(since);
    }
    if let Some(until) = options.until {
        query.push(" AND occurred_at <= ").push_bind(until);
    }
    if options.unprocessed_only {
        query.push(" AND processed_at IS NULL");
    }
    if options.without_external_id {
        query.push(" AND external_id IS NULL");
    }
    if let Some(search) = options.search.as_deref().map(str::trim)
        && !search.is_empty()
    {
        // The payload's shape differs per type, so a free-text browse matches
        // its serialized form. `%` and `_` are escaped so a pasted PR title
        // can't turn into a wildcard scan.
        let mut pattern = String::with_capacity(search.len() + 2);
        pattern.push('%');
        for ch in search.chars() {
            if matches!(ch, '\\' | '%' | '_') {
                pattern.push('\\');
            }
            pattern.push(ch);
        }
        pattern.push('%');
        query
            .push(" AND (type ILIKE ")
            .push_bind(pattern.clone())
            .push(" OR coalesce(source, '') ILIKE ")
            .push_bind(pattern.clone())
            .push(" OR coalesce(payload::text, '') ILIKE ")
            .push_bind(pattern)
            .push(")");
    }
}

pub async fn list_events(db: &PgPool, options: &ListEvents) -> sqlx::Result<Vec<EventRow>> {
    let mut query = QueryBuilder::new("SELECT * FROM events");
    push_conditions(&mut query, options);
    query.push(if options.oldest_first {
        " ORDER BY occurred_at ASC"
    } else {
        " ORDER BY occurred_at DESC"
    });
    query
        .push(" LIMIT ")
        .push_bind(options.limit.unwrap_or(DEFAULT_LIMIT))
        .push(" OFFSET ")
        .push_bind(options.offset.unwrap_or(0));
    query.build_query_as().fetch_all(db).await
}

pub async fn count_events(db: &PgPool, options: &ListEvents) -> sqlx::Result<i64> {
    let mut query = QueryBuilder::new("SELECT count(*) FROM events");
    push_conditions(&mut query, options);
    query.build_query_scalar().fetch_one(db).await
}

#[derive(Debug, Serialize)]
pub struct EventPage {
    pub items: Vec<EventRow>,
    pub total: i64,
}

/// One page plus the size of the full match, so the browser can show "page 2
/// of 40" without reading everything.
pub async fn page_events(db: &PgPool, options: &ListEvents) -> sqlx::Result<EventPage> {
    let (items, total) = tokio::try_join!(list_events(db, options), count_events(db, options))?;
    Ok(EventPage { items, total })
}

/// Marks events folded into memory, after a consolidation run stores its
/// summary, so the next run doesn't summarize the same window again.
pub async fn mark_events_processed(db: &PgPool, ids: &[Uuid]) -> sqlx::Result<u64> {
    if ids.is_empty() {
        return Ok(0);
    }
    let done = sqlx::query("UPDATE events SET processed_at = now() WHERE id = ANY($1)")
        .bind(ids)
        .execute(db)
        .await?;
    Ok(done.rows_affected())
}

/// When each workspace was last on screen, from its newest `workspace.viewed`
/// event. A workspace never viewed has no entry.
pub async fn last_workspace_views(db: &PgPool) -> sqlx::Result<HashMap<String, Timestamp>> {
    let rows: Vec<(Option<String>, Option<Timestamp>)> = sqlx::query_as(
        "SELECT payload->>'workspaceId', max(occurred_at) FROM events
         WHERE type = 'workspace.viewed' GROUP BY 1",
    )
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(id, at)| Some((id?, at?)))
        .collect())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EventTypeCount {
    #[serde(rename = "type")]
    pub kind: String,
    pub count: i64,
}

/// Counts by type over a window, which answers "have I reviewed anything this
/// week" without reading every row. Name breaks a tie, so equal counts come
/// back in a stable order.
pub async fn count_events_by_type(
    db: &PgPool,
    options: &ListEvents,
) -> sqlx::Result<Vec<EventTypeCount>> {
    let mut query = QueryBuilder::new("SELECT type, count(*) FROM events");
    push_conditions(&mut query, options);
    query.push(" GROUP BY type ORDER BY count(*) DESC, type ASC");
    let rows: Vec<(String, i64)> = query.build_query_as().fetch_all(db).await?;
    Ok(rows
        .into_iter()
        .map(|(kind, count)| EventTypeCount { kind, count })
        .collect())
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(list_route).post(post_route))
        .route(
            "/types",
            get(|| async { Json(json!({ "types": EVENT_TYPES })) }),
        )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PostBody {
    #[serde(rename = "type")]
    kind: String,
    source: Option<String>,
    payload: Option<Map<String, Value>>,
    /// For backfilled events; now when absent.
    occurred_at: Option<String>,
}

/// Ingestion for events that start in the UI or a native app. Backend actions
/// call [`emit_event`] directly.
async fn post_route(
    State(state): State<AppState>,
    body: Bytes,
) -> ApiResult<(StatusCode, Json<EventRow>)> {
    let body: PostBody = json_body(&body)?;
    if !is_event_type(&body.kind) {
        return Err(ApiError::bad_request(format!(
            "unknown event type: {}",
            body.kind
        )));
    }
    if body.source.as_deref() == Some("") {
        return Err(ApiError::bad_request("source can't be empty"));
    }
    let occurred_at = match body.occurred_at.as_deref() {
        None => None,
        Some(raw) => Some(
            Timestamp::parse(raw)
                .ok_or_else(|| ApiError::bad_request("occurredAt isn't an ISO timestamp"))?,
        ),
    };
    let row = record_event(
        state.db.pool()?,
        &NewEvent {
            kind: &body.kind,
            source: body.source.as_deref(),
            payload: body.payload.map(Value::Object),
            occurred_at,
            external_id: None,
        },
    )
    .await?;
    Ok((StatusCode::CREATED, Json(row)))
}

/// `?type=` (repeatable), `?since=`/`?until=` (ISO), `?q=`, `?unprocessed=true`,
/// `?limit=` (clamped) and `?offset=`. Answers with the page and the total.
async fn list_route(State(state): State<AppState>, query: QueryPairs) -> ApiResult<Json<Value>> {
    let mut types = Vec::new();
    for kind in query.all("type") {
        if !is_event_type(kind) {
            return Err(ApiError::bad_request("unknown type"));
        }
        types.push(kind.to_string());
    }
    let limit = match query.get("limit").map(str::parse::<i64>) {
        Some(Ok(n)) if n > 0 => n.min(MAX_LIMIT),
        _ => DEFAULT_LIMIT,
    };
    let offset = match query.get("offset").map(str::parse::<i64>) {
        Some(Ok(n)) if n >= 0 => n,
        _ => 0,
    };
    let instant = |key| query.get(key).and_then(Timestamp::parse);
    let options = ListEvents {
        types,
        since: instant("since"),
        until: instant("until"),
        search: query
            .get("q")
            .map(|q| q.chars().take(MAX_SEARCH_CHARS).collect()),
        unprocessed_only: query.get("unprocessed") == Some("true"),
        limit: Some(limit),
        offset: Some(offset),
        ..ListEvents::default()
    };
    let page = page_events(state.db.pool()?, &options).await?;
    Ok(Json(json!({
        "items": page.items,
        "total": page.total,
        "limit": limit,
        "offset": offset,
    })))
}
