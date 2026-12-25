//! Work streams: the threads of work heads-down mode pushes forward, each with
//! the tickets, workspaces, PRs and messages it involves.
//!
//! Like the assistant's todos, this is the assistant's working state, so it isn't
//! exposed over the MCP endpoint. Unlike a todo, a stream is about work that
//! lives elsewhere, and its links say where.
//!
//! Only opening and closing a stream go to the activity log. A heads-down pass
//! updates its streams every few minutes, and logging each update would bury
//! what the user actually did.

use std::collections::HashMap;

use serde::Serialize;
use serde_json::{Value, json};
use sqlx::types::Json;
use sqlx::{PgPool, Postgres, QueryBuilder};
use uuid::Uuid;
use yarvis_db::Timestamp;

use super::types::{
    WorkStreamKind, WorkStreamLinkKind, WorkStreamLinkRef, WorkStreamLinkSource, WorkStreamNote,
    WorkStreamShip, WorkStreamStatus,
};
use crate::features::attention::service::AttentionCategory;
use crate::features::events::{EventType, NewEvent, emit_event};
use crate::features::todos::Priority;

/// Statuses that mean a stream is still live, for the default listing.
pub const OPEN_STREAM_STATUSES: [WorkStreamStatus; 3] = [
    WorkStreamStatus::Active,
    WorkStreamStatus::WaitingOnUser,
    WorkStreamStatus::WaitingOnOthers,
];

/// One row of `work_streams`, in the shape (and field order) Drizzle returned.
#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct WorkStream {
    pub id: Uuid,
    pub title: String,
    pub summary: Option<String>,
    pub kind: WorkStreamKind,
    pub status: WorkStreamStatus,
    pub priority: Priority,
    pub project_id: Option<Uuid>,
    /// What kind of work the stream is, which its sessions' and questions'
    /// attention items take on.
    pub category: Option<AttentionCategory>,
    /// The next step the assistant means to take.
    pub next_action: Option<String>,
    /// Who or what the stream is waiting on, when it is waiting.
    pub waiting_on: Option<String>,
    /// Not worth revisiting before this.
    pub wake_at: Option<Timestamp>,
    /// Append-only, so a stream carries why it is where it is across passes.
    #[sqlx(json)]
    pub notes: Vec<WorkStreamNote>,
    /// Set while the user has paused the stream; heads-down mode leaves it alone.
    pub paused_at: Option<Timestamp>,
    pub watch_condition: Option<String>,
    pub watch_every_minutes: Option<i32>,
    /// When a watch gives up and closes, telling the user it expired.
    pub expires_at: Option<Timestamp>,
    #[sqlx(json(nullable))]
    pub ship: Option<WorkStreamShip>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub closed_at: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct WorkStreamLink {
    pub id: Uuid,
    pub stream_id: Uuid,
    pub kind: WorkStreamLinkKind,
    pub ref_key: String,
    #[sqlx(json, rename = "ref")]
    #[serde(rename = "ref")]
    pub link_ref: WorkStreamLinkRef,
    /// A human-readable name: the ticket or PR title, the channel. Third-party text.
    pub title: Option<String>,
    /// What was last seen of it, in the assistant's words.
    pub state: Option<String>,
    /// When `state` was last recorded.
    pub observed_at: Option<Timestamp>,
    pub created_by: WorkStreamLinkSource,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkStreamWithLinks {
    #[serde(flatten)]
    pub stream: WorkStream,
    pub links: Vec<WorkStreamLink>,
}

impl std::ops::Deref for WorkStreamWithLinks {
    type Target = WorkStream;

    fn deref(&self) -> &WorkStream {
        &self.stream
    }
}

#[derive(Debug, Clone)]
pub struct CreateStreamInput {
    pub title: String,
    pub summary: Option<String>,
    pub status: Option<WorkStreamStatus>,
    pub priority: Option<Priority>,
    /// The kind of work, which attention items about the stream take on.
    pub category: Option<AttentionCategory>,
    pub project_id: Option<Uuid>,
    pub next_action: Option<String>,
    pub waiting_on: Option<String>,
    pub wake_at: Option<Timestamp>,
    pub note: Option<String>,
    /// Makes it a ship stream for one PR.
    pub ship: Option<WorkStreamShip>,
    /// Makes the stream a watch; see `watches.rs`.
    pub watch: Option<WatchFields>,
}

impl CreateStreamInput {
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            summary: None,
            status: None,
            priority: None,
            category: None,
            project_id: None,
            next_action: None,
            waiting_on: None,
            wake_at: None,
            note: None,
            ship: None,
            watch: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct WatchFields {
    /// What to look for, in the user's words.
    pub condition: String,
    /// How long between checks.
    pub every_minutes: i32,
    pub expires_at: Timestamp,
}

/// A patch for [`update_stream`]. `None` leaves a field alone; `Some(None)`
/// clears a nullable one.
#[derive(Debug, Clone, Default)]
pub struct UpdateStreamInput {
    pub title: Option<String>,
    pub summary: Option<Option<String>>,
    pub status: Option<WorkStreamStatus>,
    pub priority: Option<Priority>,
    pub category: Option<Option<AttentionCategory>>,
    pub project_id: Option<Option<Uuid>>,
    pub next_action: Option<Option<String>>,
    pub waiting_on: Option<Option<String>>,
    pub wake_at: Option<Option<Timestamp>>,
    /// Pauses or resumes the stream. Only the user does this.
    pub paused: Option<bool>,
    /// Appended to the notes rather than replacing them.
    pub note: Option<String>,
    /// Written only by `ship.rs`, which decides the stages.
    pub ship: Option<Option<WorkStreamShip>>,
}

#[derive(Debug, Clone, Default)]
pub struct ListStreamsOptions {
    /// The open ones when `None`.
    pub statuses: Option<Vec<WorkStreamStatus>>,
    pub project_id: Option<Uuid>,
    /// Only streams that are awake at this instant: no `wakeAt`, or one already passed.
    pub awake_at: Option<Timestamp>,
    /// Leave out the streams the user paused.
    pub exclude_paused: bool,
    /// Only streams of this kind.
    pub kind: Option<WorkStreamKind>,
}

#[derive(Debug, Clone, Default)]
pub struct UpdateOptions {
    /// Writes nothing when the user has paused the stream, even between the
    /// read and the write.
    pub unless_paused: bool,
    /// Writes only while `ship` is still this, so two updates can't lose one
    /// another's. `Some(None)` expects no ship.
    pub expected_ship: Option<Option<WorkStreamShip>>,
}

#[derive(Debug, Clone)]
pub struct LinkToStreamInput {
    pub link_ref: WorkStreamLinkRef,
    pub title: Option<String>,
    pub state: Option<String>,
    /// Who is making the link.
    pub created_by: WorkStreamLinkSource,
}

impl LinkToStreamInput {
    pub fn new(link_ref: WorkStreamLinkRef) -> Self {
        Self {
            link_ref,
            title: None,
            state: None,
            created_by: WorkStreamLinkSource::Chat,
        }
    }
}

/// A link's identity within a stream. Two refs with the same key are the same
/// thing seen twice, so the second write updates the first link.
pub fn ref_key_of(link_ref: &WorkStreamLinkRef) -> String {
    // JSON, not a joined string: a channel or permalink can contain any separator.
    let parts: Value = match link_ref {
        // JIRA keys are case-insensitive; GitHub and Azure ones have no letters to differ by.
        WorkStreamLinkRef::Ticket { provider, key, .. } => {
            json!(["ticket", provider, key.trim().to_uppercase()])
        }
        WorkStreamLinkRef::Workspace { workspace_id } => json!(["workspace", workspace_id]),
        WorkStreamLinkRef::Pr { url, .. } => json!(["pr", canonical_pr_url(url)]),
        WorkStreamLinkRef::Message {
            channel,
            conversation,
            message_ref,
            ..
        } => json!(["message", channel, conversation, message_ref]),
        WorkStreamLinkRef::ReviewRequest {
            channel,
            conversation,
            message_ref,
            ..
        } => json!(["review-request", channel, conversation, message_ref]),
    };
    parts.to_string()
}

/// A PR's URL without what varies between links to the same PR: a trailing
/// slash, a sub-page (`/files`), a query or an anchor. GitHub PRs end at
/// `/pull/N` and Azure ones at `/pullrequest/N`.
pub fn canonical_pr_url(url: &str) -> String {
    let trimmed = url.trim();
    pr_url_prefix(trimmed).unwrap_or(trimmed).to_lowercase()
}

/// The PR part of a URL, `https://host/.../pull/N`, with its case kept; `None`
/// when the URL isn't one.
pub fn pr_url_prefix(url: &str) -> Option<&str> {
    static PREFIX: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)^https?://[^?#]*?/(?:pull|pullrequest)/\d+").expect("valid")
    });
    PREFIX.find(url).map(|m| m.as_str())
}

fn note_at(text: &str, at: Timestamp) -> WorkStreamNote {
    WorkStreamNote {
        at: at.to_js_string(),
        text: text.to_string(),
    }
}

async fn emit_closed(db: &PgPool, row: &WorkStream, with_kind: bool) {
    let mut payload = json!({ "streamId": row.id, "title": row.title, "status": row.status });
    if with_kind {
        payload["kind"] = json!(row.kind);
    }
    emit_event(
        db,
        NewEvent {
            source: Some("work_streams"),
            payload: Some(payload),
            ..NewEvent::new(EventType::WorkStreamClosed)
        },
    )
    .await;
}

pub(crate) async fn emit_watch_closed(db: &PgPool, row: &WorkStream) {
    emit_closed(db, row, true).await;
}

pub async fn create_stream(db: &PgPool, input: CreateStreamInput) -> sqlx::Result<WorkStream> {
    let row = create_stream_in(db, input).await?;
    emit_created(db, &row).await;
    Ok(row)
}

async fn create_stream_in<'e, E>(db: E, input: CreateStreamInput) -> sqlx::Result<WorkStream>
where
    E: sqlx::PgExecutor<'e>,
{
    let now = Timestamp::now();
    // A watch waits on the world from the start, so it doesn't count as work to push.
    let status = input.status.unwrap_or(if input.watch.is_some() {
        WorkStreamStatus::WaitingOnOthers
    } else {
        WorkStreamStatus::Active
    });
    let notes: Vec<WorkStreamNote> = input
        .note
        .as_deref()
        .filter(|n| !n.is_empty())
        .map(|n| vec![note_at(n, now)])
        .unwrap_or_default();
    let kind = if input.watch.is_some() {
        WorkStreamKind::Watch
    } else {
        WorkStreamKind::Work
    };
    sqlx::query_as(
        "INSERT INTO work_streams (kind, watch_condition, watch_every_minutes, expires_at,
            title, summary, status, priority, category, project_id, next_action, waiting_on,
            wake_at, ship, notes, closed_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16)
         RETURNING *",
    )
    .bind(kind)
    .bind(input.watch.as_ref().map(|w| w.condition.trim().to_string()))
    .bind(input.watch.as_ref().map(|w| w.every_minutes))
    .bind(input.watch.as_ref().map(|w| w.expires_at))
    .bind(input.title.trim())
    .bind(input.summary)
    .bind(status)
    .bind(input.priority.unwrap_or(Priority::Medium))
    .bind(input.category)
    .bind(input.project_id)
    .bind(input.next_action)
    .bind(input.waiting_on)
    .bind(input.wake_at)
    .bind(input.ship.map(Json))
    .bind(Json(notes))
    .bind(status.is_closed().then_some(now))
    .fetch_one(db)
    .await
}

async fn emit_created(db: &PgPool, row: &WorkStream) {
    emit_event(
        db,
        NewEvent {
            source: Some("work_streams"),
            payload: Some(json!({
                "streamId": row.id,
                "title": row.title,
                "priority": row.priority,
                "kind": row.kind,
            })),
            ..NewEvent::new(EventType::WorkStreamCreated)
        },
    )
    .await;
}

pub async fn load_links_by_stream(
    db: &PgPool,
    stream_ids: &[Uuid],
) -> sqlx::Result<HashMap<Uuid, Vec<WorkStreamLink>>> {
    let mut by_stream: HashMap<Uuid, Vec<WorkStreamLink>> = HashMap::new();
    if stream_ids.is_empty() {
        return Ok(by_stream);
    }
    let rows: Vec<WorkStreamLink> = sqlx::query_as(
        "SELECT * FROM work_stream_links WHERE stream_id = ANY($1) ORDER BY created_at ASC",
    )
    .bind(stream_ids)
    .fetch_all(db)
    .await?;
    for row in rows {
        by_stream.entry(row.stream_id).or_default().push(row);
    }
    Ok(by_stream)
}

pub async fn get_stream(db: &PgPool, id: Uuid) -> sqlx::Result<Option<WorkStreamWithLinks>> {
    let Some(stream) = get_stream_row(db, id).await? else {
        return Ok(None);
    };
    let mut links = load_links_by_stream(db, &[stream.id]).await?;
    Ok(Some(WorkStreamWithLinks {
        links: links.remove(&stream.id).unwrap_or_default(),
        stream,
    }))
}

async fn get_stream_row(db: &PgPool, id: Uuid) -> sqlx::Result<Option<WorkStream>> {
    sqlx::query_as("SELECT * FROM work_streams WHERE id = $1")
        .bind(id)
        .fetch_optional(db)
        .await
}

/// Open streams by default, most urgent first, then the ones touched longest
/// ago, which are most likely to need a look.
pub async fn list_streams(
    db: &PgPool,
    options: &ListStreamsOptions,
) -> sqlx::Result<Vec<WorkStreamWithLinks>> {
    let statuses = options
        .statuses
        .clone()
        .unwrap_or_else(|| OPEN_STREAM_STATUSES.to_vec());
    let mut query = QueryBuilder::<Postgres>::new("SELECT * FROM work_streams WHERE TRUE");
    if !statuses.is_empty() {
        query
            .push(" AND status = ANY(")
            .push_bind(statuses)
            .push(")");
    }
    if let Some(project_id) = options.project_id {
        query.push(" AND project_id = ").push_bind(project_id);
    }
    if options.exclude_paused {
        query.push(" AND paused_at IS NULL");
    }
    if let Some(kind) = options.kind {
        query.push(" AND kind = ").push_bind(kind);
    }
    if let Some(awake_at) = options.awake_at {
        query
            .push(" AND (wake_at IS NULL OR wake_at <= ")
            .push_bind(awake_at)
            .push(")");
    }
    query.push(" ORDER BY priority ASC, updated_at ASC");
    let rows: Vec<WorkStream> = query.build_query_as().fetch_all(db).await?;
    let ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
    let mut links = load_links_by_stream(db, &ids).await?;
    Ok(rows
        .into_iter()
        .map(|stream| WorkStreamWithLinks {
            links: links.remove(&stream.id).unwrap_or_default(),
            stream,
        })
        .collect())
}

/// Applies a patch to a stream. `None` when there is no such stream, or with
/// `unless_paused` when the user has paused it, even between the read and the
/// write.
///
/// Closing a stream clears its safe-to-ship mark, since the go-ahead was for
/// the work as it stood. Reopening clears it too, for a stream closed with its
/// mark still on.
pub async fn update_stream(
    db: &PgPool,
    id: Uuid,
    patch: UpdateStreamInput,
    options: UpdateOptions,
) -> sqlx::Result<Option<WorkStream>> {
    let Some(existing) = get_stream_row(db, id).await? else {
        return Ok(None);
    };
    let now = Timestamp::now();
    let closing = patch.status.is_some_and(WorkStreamStatus::is_closed);
    let reopening = patch.status.is_some() && !closing && existing.status.is_closed();

    let mut q = QueryBuilder::<Postgres>::new("UPDATE work_streams SET updated_at = ");
    q.push_bind(now);
    if let Some(title) = &patch.title {
        q.push(", title = ").push_bind(title.trim().to_string());
    }
    if let Some(summary) = patch.summary {
        q.push(", summary = ").push_bind(summary);
    }
    if let Some(status) = patch.status {
        q.push(", status = ").push_bind(status);
    }
    if let Some(priority) = patch.priority {
        q.push(", priority = ").push_bind(priority);
    }
    if let Some(category) = patch.category {
        q.push(", category = ").push_bind(category);
    }
    if let Some(project_id) = patch.project_id {
        q.push(", project_id = ").push_bind(project_id);
    }
    if let Some(next_action) = patch.next_action {
        q.push(", next_action = ").push_bind(next_action);
    }
    if let Some(waiting_on) = patch.waiting_on {
        q.push(", waiting_on = ").push_bind(waiting_on);
    }
    if let Some(wake_at) = patch.wake_at {
        q.push(", wake_at = ").push_bind(wake_at);
    }
    if let Some(paused) = patch.paused {
        // Pausing a stream that is already paused keeps when it was first paused.
        let paused_at = paused.then(|| existing.paused_at.unwrap_or(now));
        q.push(", paused_at = ").push_bind(paused_at);
    }
    if let Some(mut ship) = patch.ship {
        if (closing || reopening)
            && let Some(new_ship) = ship.as_mut()
        {
            new_ship.safe_to_ship = None;
        }
        q.push(", ship = ").push_bind(ship.map(Json));
    } else if closing {
        q.push(", ship = ship - 'safeToShip'");
    } else if patch.status.is_some() {
        // Reads the row's status in the write, so a stream closed since the
        // read above counts as reopened. A patch with a ship has `expected_ship`
        // to catch that.
        q.push(", ship = CASE WHEN status = ANY(")
            .push_bind(OPEN_STREAM_STATUSES.to_vec())
            .push(") THEN ship ELSE ship - 'safeToShip' END");
    }
    if let Some(note) = patch.note.as_deref().filter(|n| !n.is_empty()) {
        let mut notes = existing.notes.clone();
        notes.push(note_at(note, now));
        q.push(", notes = ").push_bind(Json(notes));
    }
    if closing && existing.closed_at.is_none() {
        q.push(", closed_at = ").push_bind(now);
    }
    if reopening {
        q.push(", closed_at = NULL");
    }
    q.push(" WHERE id = ").push_bind(id);
    if options.unless_paused {
        q.push(" AND paused_at IS NULL");
    }
    match options.expected_ship {
        None => {}
        Some(None) => {
            q.push(" AND ship IS NULL");
        }
        Some(Some(ship)) => {
            q.push(" AND ship = ").push_bind(Json(ship)).push("::jsonb");
        }
    }
    q.push(" RETURNING *");
    let row: Option<WorkStream> = q.build_query_as().fetch_optional(db).await?;
    if let Some(row) = &row
        && closing
        && existing.closed_at.is_none()
    {
        emit_closed(db, row, false).await;
    }
    Ok(row)
}

/// Drops every open stream, so heads-down mode starts the next run with none.
/// Dropped rather than deleted, so each still reaches the activity log as
/// closed. Watches stay: each is something the user asked to hear about, not
/// work a run took on. Clears safe-to-ship marks, as [`update_stream`] does.
pub async fn drop_open_streams(db: &PgPool) -> sqlx::Result<Vec<WorkStream>> {
    let rows: Vec<WorkStream> = sqlx::query_as(
        "UPDATE work_streams SET status = 'dropped', closed_at = now(), updated_at = now(),
             ship = ship - 'safeToShip'
         WHERE status = ANY($1) AND kind = 'work' RETURNING *",
    )
    .bind(OPEN_STREAM_STATUSES.to_vec())
    .fetch_all(db)
    .await?;
    for row in &rows {
        emit_closed(db, row, false).await;
    }
    Ok(rows)
}

const UPSERT_LINK: &str = "INSERT INTO work_stream_links
        (stream_id, kind, ref_key, ref, title, state, observed_at, created_by)
     VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
     ON CONFLICT (stream_id, ref_key) DO UPDATE SET
        -- A pass can't rewrite what the user linked, only add to its state.
        ref = CASE WHEN excluded.created_by = 'chat' OR work_stream_links.created_by = 'heads-down'
              THEN excluded.ref ELSE work_stream_links.ref END,
        title = coalesce(excluded.title, work_stream_links.title),
        state = coalesce(excluded.state, work_stream_links.state),
        -- A link the user's chat made stays theirs when a pass touches it again,
        -- and becomes theirs when they link what a pass had linked.
        created_by = CASE WHEN excluded.created_by = 'chat' THEN 'chat'::work_stream_link_source
              ELSE work_stream_links.created_by END,
        observed_at = coalesce(excluded.observed_at, work_stream_links.observed_at),
        updated_at = $9
     RETURNING *";

/// Links something to a stream, or updates the link when the stream already
/// has it. A title or state left out keeps the one already recorded.
pub async fn link_to_stream(
    db: &PgPool,
    stream_id: Uuid,
    input: LinkToStreamInput,
) -> sqlx::Result<WorkStreamLink> {
    let mut tx = db.begin().await?;
    let link = link_in(&mut tx, stream_id, input).await?;
    tx.commit().await?;
    Ok(link)
}

async fn link_in(
    tx: &mut sqlx::PgConnection,
    stream_id: Uuid,
    input: LinkToStreamInput,
) -> sqlx::Result<WorkStreamLink> {
    let now = Timestamp::now();
    let observed_at = input.state.is_some().then_some(now);
    let link: WorkStreamLink = sqlx::query_as(UPSERT_LINK)
        .bind(stream_id)
        .bind(input.link_ref.kind())
        .bind(ref_key_of(&input.link_ref))
        .bind(Json(&input.link_ref))
        .bind(input.title)
        .bind(input.state)
        .bind(observed_at)
        .bind(input.created_by)
        .bind(now)
        .fetch_one(&mut *tx)
        .await?;
    // Linking something to a stream is activity on it, for the oldest-first ordering.
    sqlx::query("UPDATE work_streams SET updated_at = $1 WHERE id = $2")
        .bind(now)
        .bind(stream_id)
        .execute(&mut *tx)
        .await?;
    Ok(link)
}

/// Creates a stream and its links in one transaction, so a link that fails to
/// save doesn't leave a bare stream behind for a retry to duplicate.
pub async fn create_stream_with_links(
    db: &PgPool,
    input: CreateStreamInput,
    links: Vec<LinkToStreamInput>,
) -> sqlx::Result<WorkStreamWithLinks> {
    let mut tx = db.begin().await?;
    let stream = create_stream_in(&mut *tx, input).await?;
    let mut saved = Vec::with_capacity(links.len());
    for link in links {
        saved.push(link_in(&mut tx, stream.id, link).await?);
    }
    tx.commit().await?;
    emit_created(db, &stream).await;
    Ok(WorkStreamWithLinks {
        stream,
        links: saved,
    })
}

/// Whether a stream exists, without loading its links.
pub async fn stream_exists(db: &PgPool, id: Uuid) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM work_streams WHERE id = $1)")
        .bind(id)
        .fetch_one(db)
        .await
}

/// The stream a link belongs to, or `None` when there is no such link.
pub async fn stream_of_link(db: &PgPool, link_id: Uuid) -> sqlx::Result<Option<WorkStream>> {
    sqlx::query_as(
        "SELECT s.* FROM work_stream_links l JOIN work_streams s ON s.id = l.stream_id
         WHERE l.id = $1",
    )
    .bind(link_id)
    .fetch_optional(db)
    .await
}

pub async fn unlink_from_stream(db: &PgPool, link_id: Uuid) -> sqlx::Result<bool> {
    let deleted = sqlx::query("DELETE FROM work_stream_links WHERE id = $1")
        .bind(link_id)
        .execute(db)
        .await?;
    Ok(deleted.rows_affected() > 0)
}

/// The streams something is linked to, newest activity first: "which stream
/// is this PR part of?"
pub async fn find_streams_linked_to(
    db: &PgPool,
    link_ref: &WorkStreamLinkRef,
) -> sqlx::Result<Vec<WorkStream>> {
    sqlx::query_as(
        "SELECT s.* FROM work_stream_links l JOIN work_streams s ON s.id = l.stream_id
         WHERE l.ref_key = $1 ORDER BY s.updated_at DESC",
    )
    .bind(ref_key_of(link_ref))
    .fetch_all(db)
    .await
}
