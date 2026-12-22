//! The local event log: meaningful actions are recorded here so the
//! consolidation job can later turn them into memories. Private and on the
//! device; UI navigation and Omni layout building are deliberately not
//! events.
//!
//! This is the `events` table in the app schema, not the server's own
//! [`crate::events`] stream that clients subscribe to.
//!
//! Some of this has no caller here yet: [`REVIEW_EVENT_TYPES`] and
//! [`count_events_by_type`] are for the planner, [`last_workspace_views`] for
//! workspaces, and the `oldest_first`/`without_external_id` filters for the
//! consolidation and GitHub review sync jobs. They moved with the rest of the
//! service so those modules find them here.

pub mod tools;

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

/// Declares [`EventType`] and [`EVENT_TYPES`] from one list, so the enum and
/// the names the route accepts can't drift apart.
macro_rules! event_types {
    ($($variant:ident = $name:literal,)*) => {
        /// The types the log accepts. The HTTP route takes only these, so a
        /// client can't fill the log with arbitrary types, and code can only
        /// emit one that is listed. Dotted `domain.action` names: the
        /// consolidation job groups by the leading domain, so a new type
        /// belongs under an existing prefix wherever one fits.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum EventType {
            $($variant,)*
        }

        impl EventType {
            pub fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $name,)*
                }
            }

            pub fn parse(name: &str) -> Option<Self> {
                match name {
                    $($name => Some(Self::$variant),)*
                    _ => None,
                }
            }
        }

        pub const EVENT_TYPES: &[&str] = &[$($name,)*];
    };
}

event_types! {
    ChatStarted = "chat.started",
    TaskCreated = "task.created",
    TaskCompleted = "task.completed",
    TaskRolledOver = "task.rolled_over",
    PrViewed = "pr.viewed",
    PrGuideGenerated = "pr.guide.generated",
    PrGuideViewed = "pr.guide.viewed",
    PrInsightCreated = "pr.insight.created",
    PrInsightViewed = "pr.insight.viewed",
    PrCommented = "pr.commented",
    PrApproved = "pr.approved",
    PrChangesRequested = "pr.changes_requested",
    PrReviewCommented = "pr.review_commented",
    PrMarkedReady = "pr.marked_ready",
    PrMerged = "pr.merged",
    IssueCreated = "issue.created",
    IssueUpdated = "issue.updated",
    IssueCommented = "issue.commented",
    IssueWorkStarted = "issue.work_started",
    JiraIssueCreated = "jira.issue.created",
    JiraIssueUpdated = "jira.issue.updated",
    JiraIssueCommented = "jira.issue.commented",
    JiraWorkStarted = "jira.work_started",
    AzureBoardsItemCreated = "azure_boards.item.created",
    AzureBoardsItemUpdated = "azure_boards.item.updated",
    AzureBoardsItemCommented = "azure_boards.item.commented",
    AzureBoardsWorkStarted = "azure_boards.work_started",
    WorkspaceCreated = "workspace.created",
    WorkspaceRepoAdded = "workspace.repo_added",
    WorkspaceSessionStarted = "workspace.session_started",
    WorkspaceInstructionSent = "workspace.instruction_sent",
    WorkspaceSynced = "workspace.synced",
    WorkspaceCommentAdded = "workspace.comment_added",
    WorkspaceArchived = "workspace.archived",
    WorkspaceViewed = "workspace.viewed",
    CalendarEventCreated = "calendar.event_created",
    TodoCreated = "todo.created",
    TodoUpdated = "todo.updated",
    TodoClosed = "todo.closed",
    ArtifactCreated = "artifact.created",
    ArtifactUpdated = "artifact.updated",
    WorkStreamCreated = "work_stream.created",
    WorkStreamClosed = "work_stream.closed",
    ProjectCreated = "project.created",
    ProjectUpdated = "project.updated",
    ProjectItemAdded = "project.item_added",
    MemoryConsolidated = "memory.consolidated",
    CcSessionSummarized = "cc.session_summarized",
    SuggestionDismissed = "suggestion.dismissed",
    AlarmCreated = "alarm.created",
}

/// The types that count as reviewing someone else's code, for the planner's
/// "little review this week" check.
pub const REVIEW_EVENT_TYPES: &[EventType] = &[
    EventType::PrViewed,
    EventType::PrCommented,
    EventType::PrApproved,
    EventType::PrChangesRequested,
    EventType::PrReviewCommented,
    EventType::PrGuideGenerated,
    EventType::PrInsightCreated,
];

/// Upper bound on a single list response, so the log can't be read whole.
const MAX_LIMIT: i64 = 1000;
const DEFAULT_LIMIT: i64 = 100;

/// A longer search is cut to this many characters; anything longer is a
/// paste, not a query.
const MAX_SEARCH_CHARS: usize = 200;

/// Worded as the web and Mac filters word it.
const RANGE_REVERSED: &str = "The end of the range is before its start.";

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

#[derive(Debug, Clone)]
pub struct NewEvent<'a> {
    pub kind: EventType,
    /// Where it came from, e.g. "chat", "tasks", "github", "alarms".
    pub source: Option<&'a str>,
    pub payload: Option<Value>,
    /// When the action happened; now when absent.
    pub occurred_at: Option<Timestamp>,
    /// The provider's id for the action, so a second report of it is dropped.
    pub external_id: Option<&'a str>,
}

impl NewEvent<'_> {
    pub fn new(kind: EventType) -> Self {
        Self {
            kind,
            source: None,
            payload: None,
            occurred_at: None,
            external_id: None,
        }
    }
}

/// Inserts an event and returns the row. Fails on an `external_id` the log
/// already holds; use [`record_event_once`] when that's expected.
pub async fn record_event(db: &PgPool, event: &NewEvent<'_>) -> sqlx::Result<EventRow> {
    sqlx::query_as(
        "INSERT INTO events (type, source, payload, occurred_at, external_id)
         VALUES ($1, $2, $3, coalesce($4, now()), $5) RETURNING *",
    )
    .bind(event.kind.as_str())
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
    .bind(event.kind.as_str())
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
        tracing::error!("[events] failed to record {}: {e}", event.kind.as_str());
    }
}

#[derive(Debug, Default, Clone)]
pub struct ListEvents {
    pub types: Vec<EventType>,
    pub since: Option<Timestamp>,
    pub until: Option<Timestamp>,
    /// Like `until`, but leaves out the bound itself. A browser asking for
    /// whole minutes passes the minute after the last one it wants.
    pub before: Option<Timestamp>,
    /// Substring match against the type, source and serialized payload.
    pub search: Option<String>,
    /// Only events not yet folded into memory.
    pub unprocessed_only: bool,
    /// Only events the app logged itself, with no provider id: the GitHub
    /// review sync looks for these to give them the id it reads back.
    pub without_external_id: bool,
    pub limit: Option<i64>,
    pub offset: Option<i64>,
    /// Oldest first, the order a consolidation run reads in.
    pub oldest_first: bool,
}

/// The WHERE clause shared by listing and counting, so a page's total is never
/// computed over a different filter than its rows.
fn push_where_clause(query: &mut QueryBuilder<Postgres>, options: &ListEvents) {
    query.push(" WHERE true");
    if !options.types.is_empty() {
        let names: Vec<&str> = options.types.iter().map(|t| t.as_str()).collect();
        query.push(" AND type = ANY(").push_bind(names).push(")");
    }
    if let Some(since) = options.since {
        query.push(" AND occurred_at >= ").push_bind(since);
    }
    if let Some(until) = options.until {
        query.push(" AND occurred_at <= ").push_bind(until);
    }
    if let Some(before) = options.before {
        query.push(" AND occurred_at < ").push_bind(before);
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
        // can't turn into a wildcard scan. One bound parameter, used three
        // times.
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
            .push(" AND (SELECT bool_or(field ILIKE p) FROM (SELECT ")
            .push_bind(pattern)
            .push(
                "::text AS p) AS search, \
                 unnest(ARRAY[type, coalesce(source, ''), coalesce(payload::text, '')]) AS field)",
            );
    }
}

pub async fn list_events(db: &PgPool, options: &ListEvents) -> sqlx::Result<Vec<EventRow>> {
    let mut query = QueryBuilder::new("SELECT * FROM events");
    push_where_clause(&mut query, options);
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
    push_where_clause(&mut query, options);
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
    push_where_clause(&mut query, options);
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
    let kind = EventType::parse(&body.kind)
        .ok_or_else(|| ApiError::bad_request(format!("unknown event type: {}", body.kind)))?;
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
            source: body.source.as_deref(),
            payload: body.payload.map(Value::Object),
            occurred_at,
            ..NewEvent::new(kind)
        },
    )
    .await?;
    Ok((StatusCode::CREATED, Json(row)))
}

#[derive(Serialize)]
struct ListResponse {
    #[serde(flatten)]
    page: EventPage,
    limit: i64,
    offset: i64,
}

/// `?type=` (repeatable), `?since=`/`?until=` (ISO, inclusive) or `?before=`
/// (ISO, exclusive), `?q=`, `?unprocessed=true`, `?limit=` (clamped) and
/// `?offset=`. Answers with the page and the total.
async fn list_route(
    State(state): State<AppState>,
    query: QueryPairs,
) -> ApiResult<Json<ListResponse>> {
    let types = query
        .all("type")
        .map(|name| EventType::parse(name).ok_or_else(|| ApiError::bad_request("unknown type")))
        .collect::<ApiResult<Vec<_>>>()?;
    let limit = match query.get("limit").map(str::parse::<i64>) {
        Some(Ok(n)) if n > 0 => n.min(MAX_LIMIT),
        _ => DEFAULT_LIMIT,
    };
    let offset = match query.get("offset").map(str::parse::<i64>) {
        Some(Ok(n)) if n >= 0 => n,
        _ => 0,
    };
    let timestamp_param = |key| query.get(key).and_then(Timestamp::parse);
    let (since, until, before) = (
        timestamp_param("since"),
        timestamp_param("until"),
        timestamp_param("before"),
    );
    // An empty answer would read as "nothing happened".
    if since.is_some_and(|since| {
        until.is_some_and(|until| until < since) || before.is_some_and(|before| before <= since)
    }) {
        return Err(ApiError::bad_request(RANGE_REVERSED));
    }
    let options = ListEvents {
        types,
        since,
        until,
        before,
        search: query
            .get("q")
            .map(|q| q.chars().take(MAX_SEARCH_CHARS).collect()),
        unprocessed_only: query.get("unprocessed") == Some("true"),
        limit: Some(limit),
        offset: Some(offset),
        ..ListEvents::default()
    };
    let page = page_events(state.db.pool()?, &options).await?;
    Ok(Json(ListResponse {
        page,
        limit,
        offset,
    }))
}
