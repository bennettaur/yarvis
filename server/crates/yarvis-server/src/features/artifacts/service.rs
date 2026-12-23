//! Documents the assistant writes for itself or for the user and reads back
//! later: a morning brief, a scratchpad, a running log heads-down mode adds to
//! across passes.
//!
//! Like the agent's todos, these are not exposed over the MCP endpoint. A
//! Claude Code session writing to them would be one agent editing another's
//! notes.

use serde::Serialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_db::Timestamp;

use super::diagram::{
    Diagram, DiagramChanges, DiagramError, apply_diagram_changes, check_diagram, only_adds,
    parse_diagram, parse_elements, serialize_diagram,
};
use super::state::{ArtifactChange, ArtifactsHub};
use crate::features::chat::tool_family::ArtifactWriter;
use crate::features::events::{EventType, NewEvent, emit_event};

/// Caps how big one artifact can get. Reading it back puts the whole thing in
/// the model's context, so past this it should be split or summarized instead.
pub const MAX_ARTIFACT_CHARS: usize = 100_000;

/// How long a heads-down pass or specialist can make an artifact a chat turn
/// created. Half the cap, so the user always has room to keep adding to it.
pub const CHAT_ARTIFACT_RUN_LIMIT: usize = MAX_ARTIFACT_CHARS / 2;

/// How many artifacts a listing returns, newest change first.
pub const ARTIFACT_LIST_LIMIT: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, sqlx::Type)]
#[serde(rename_all = "lowercase")]
#[sqlx(type_name = "artifact_format", rename_all = "lowercase")]
pub enum ArtifactFormat {
    Markdown,
    Excalidraw,
}

impl ArtifactFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Markdown => "markdown",
            Self::Excalidraw => "excalidraw",
        }
    }
}

/// `artifact_writer` as Postgres knows it. `ArtifactWriter` belongs to the
/// chat contract, so the column type lives here and converts.
#[derive(Debug, Clone, Copy, sqlx::Type)]
#[sqlx(type_name = "artifact_writer", rename_all = "kebab-case")]
pub enum WriterColumn {
    Chat,
    HeadsDown,
    Specialist,
}

impl From<WriterColumn> for ArtifactWriter {
    fn from(w: WriterColumn) -> Self {
        match w {
            WriterColumn::Chat => Self::Chat,
            WriterColumn::HeadsDown => Self::HeadsDown,
            WriterColumn::Specialist => Self::Specialist,
        }
    }
}

impl From<ArtifactWriter> for WriterColumn {
    fn from(w: ArtifactWriter) -> Self {
        match w {
            ArtifactWriter::Chat => Self::Chat,
            ArtifactWriter::HeadsDown => Self::HeadsDown,
            ArtifactWriter::Specialist => Self::Specialist,
        }
    }
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct Artifact {
    pub id: Uuid,
    pub title: String,
    pub format: ArtifactFormat,
    pub content: String,
    #[sqlx(try_from = "WriterColumn")]
    pub created_by: ArtifactWriter,
    pub untrusted: bool,
    /// It may quote the user's signed-in browser.
    #[serde(skip)]
    pub from_browser: bool,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// What a listing shows: everything but the content, which can be large.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactSummary {
    pub id: Uuid,
    pub title: String,
    pub format: ArtifactFormat,
    #[sqlx(try_from = "WriterColumn")]
    pub created_by: ArtifactWriter,
    pub untrusted: bool,
    /// It may quote the user's signed-in browser.
    #[serde(skip)]
    pub from_browser: bool,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub length: i32,
}

#[derive(Debug, thiserror::Error)]
pub enum ArtifactError {
    #[error("artifact would exceed {MAX_ARTIFACT_CHARS} characters")]
    TooLarge,
    /// A heads-down pass or specialist tried to rewrite, rename or delete an
    /// artifact a chat turn created.
    #[error("only a chat turn can rewrite, rename or delete an artifact a chat turn created")]
    AppendOnly,
    /// A heads-down pass or specialist tried to grow a chat turn's artifact
    /// past `CHAT_ARTIFACT_RUN_LIMIT`.
    #[error("a run can't grow a chat turn's artifact past {CHAT_ARTIFACT_RUN_LIMIT} characters")]
    RunLimit,
    /// `update_artifact`'s content and append are text edits, which would
    /// corrupt a diagram's JSON.
    #[error("the content of a {}-format artifact can't be edited as text", .0.as_str())]
    NotADocument(ArtifactFormat),
    /// The artifact exists but isn't a diagram, so update_diagram can't change it.
    #[error("that artifact is not a diagram")]
    NotADiagram,
    #[error(transparent)]
    Diagram(#[from] DiagramError),
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

pub type ArtifactResult<T> = Result<T, ArtifactError>;

#[derive(Debug, Clone)]
pub struct NewArtifact {
    pub title: String,
    pub content: Option<String>,
    pub format: ArtifactFormat,
    pub writer: ArtifactWriter,
    /// The writer has read something untrusted, so this text may come from it.
    pub untrusted: bool,
    /// The same, for the user's signed-in browser.
    pub from_browser: bool,
}

impl NewArtifact {
    pub fn markdown(title: impl Into<String>, content: Option<String>) -> Self {
        Self {
            title: title.into(),
            content,
            format: ArtifactFormat::Markdown,
            writer: ArtifactWriter::Chat,
            untrusted: false,
            from_browser: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ArtifactPatch {
    pub title: Option<String>,
    /// Replaces the whole content.
    pub content: Option<String>,
    /// Added to the end of the content, after `content` if both are given.
    pub append: Option<String>,
    pub writer: ArtifactWriter,
    /// The writer has read something untrusted, so this text may come from it.
    pub untrusted: bool,
    /// The same, for the user's signed-in browser.
    pub from_browser: bool,
}

impl Default for ArtifactPatch {
    fn default() -> Self {
        Self {
            title: None,
            content: None,
            append: None,
            writer: ArtifactWriter::Chat,
            untrusted: false,
            from_browser: false,
        }
    }
}

/// An `artifacts` row's columns, as a literal so queries stay static SQL.
macro_rules! columns {
    () => {
        "id, title, format, content, created_by, untrusted, from_browser, created_at, updated_at"
    };
}

fn chars(s: &str) -> usize {
    s.chars().count()
}

/// What an artifact's events record. An untrusted title stays out:
/// search_events returns payloads as they are, and consolidation can turn
/// them into memories.
fn event_payload(row: &Artifact) -> Value {
    let mut payload = json!({ "artifactId": row.id, "createdBy": row.created_by });
    if !row.untrusted {
        payload["title"] = Value::String(row.title.clone());
    }
    payload
}

async fn record(db: &PgPool, kind: EventType, row: &Artifact) {
    emit_event(
        db,
        NewEvent {
            source: Some("artifacts"),
            payload: Some(event_payload(row)),
            ..NewEvent::new(kind)
        },
    )
    .await;
}

pub async fn create_artifact(
    db: &PgPool,
    hub: &ArtifactsHub,
    input: NewArtifact,
) -> ArtifactResult<Artifact> {
    let content = input.content.unwrap_or_default();
    if chars(&content) > MAX_ARTIFACT_CHARS {
        return Err(ArtifactError::TooLarge);
    }
    let row: Artifact = sqlx::query_as(concat!(
        "INSERT INTO artifacts (title, content, format, created_by, untrusted, from_browser)
         VALUES ($1, $2, $3, $4, $5, $6) RETURNING ",
        columns!()
    ))
    .bind(input.title.trim())
    .bind(content)
    .bind(input.format)
    .bind(WriterColumn::from(input.writer))
    .bind(input.writer != ArtifactWriter::Chat || input.untrusted)
    .bind(input.from_browser)
    .fetch_one(db)
    .await?;
    record(db, EventType::ArtifactCreated, &row).await;
    hub.publish(&row.id.to_string(), ArtifactChange::Updated);
    Ok(row)
}

pub async fn get_artifact(db: &PgPool, id: Uuid) -> sqlx::Result<Option<Artifact>> {
    sqlx::query_as(concat!(
        "SELECT ",
        columns!(),
        " FROM artifacts WHERE id = $1"
    ))
    .bind(id)
    .fetch_optional(db)
    .await
}

fn escape_like(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Most recently changed first, so the one being worked on is at the top.
pub async fn list_artifacts(
    db: &PgPool,
    title_contains: Option<&str>,
) -> sqlx::Result<Vec<ArtifactSummary>> {
    let pattern = title_contains
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .map(|q| format!("%{}%", escape_like(q)));
    sqlx::query_as(
        "SELECT id, title, format, created_by, untrusted, from_browser, created_at, updated_at,
                char_length(content) AS length
         FROM artifacts
         WHERE $1::text IS NULL OR title ILIKE $1
         ORDER BY updated_at DESC
         LIMIT $2",
    )
    .bind(pattern)
    .bind(ARTIFACT_LIST_LIMIT as i64)
    .fetch_all(db)
    .await
}

/// Appending happens in SQL rather than as read-then-write, so two passes
/// adding to the same scratchpad at once both land.
///
/// A heads-down pass or specialist can only append to an artifact a chat turn
/// created: a rewrite would wipe the user's document with no history to restore.
pub async fn update_artifact(
    db: &PgPool,
    hub: &ArtifactsHub,
    id: Uuid,
    patch: ArtifactPatch,
) -> ArtifactResult<Option<Artifact>> {
    let append = patch.append.filter(|a| !a.is_empty());
    // Nothing to change: don't bump it to the top of the list or log an edit.
    if patch.title.is_none() && patch.content.is_none() && append.is_none() {
        return Ok(get_artifact(db, id).await?);
    }
    let by_chat = patch.writer == ArtifactWriter::Chat;
    let edits_text = patch.content.is_some() || append.is_some();
    let rewrites = patch.title.is_some() || patch.content.is_some();
    let append_only = !by_chat && rewrites;

    // `next` is the content after the change; the WHERE refuses it past the
    // caps. An append-only writer skips a chat turn's artifact. When no row
    // comes back, the branch below tells "no such artifact" from "refused".
    let row: Option<Artifact> = sqlx::query_as(
        "WITH input AS (SELECT $2::text AS title, $3::text AS content, $4::text AS append)
         UPDATE artifacts a SET
           title = COALESCE(input.title, a.title),
           content = COALESCE(input.content, a.content) || COALESCE(input.append, ''),
           untrusted = a.untrusted OR $5,
           from_browser = a.from_browser OR $11,
           updated_at = now()
         FROM input
         WHERE a.id = $1
           AND (NOT $6 OR a.format = 'markdown')
           AND char_length(COALESCE(input.content, a.content) || COALESCE(input.append, '')) <= $7
           AND (NOT $8 OR a.created_by <> 'chat')
           AND ($9 OR a.created_by <> 'chat'
                OR char_length(COALESCE(input.content, a.content) || COALESCE(input.append, '')) <= $10)
         RETURNING a.id, a.title, a.format, a.content, a.created_by, a.untrusted,
                   a.from_browser, a.created_at, a.updated_at",
    )
    .bind(id)
    .bind(patch.title.as_deref().map(str::trim))
    .bind(patch.content)
    .bind(append)
    .bind(!by_chat || patch.untrusted)
    .bind(edits_text)
    .bind(MAX_ARTIFACT_CHARS as i32)
    .bind(append_only)
    .bind(by_chat)
    .bind(CHAT_ARTIFACT_RUN_LIMIT as i32)
    .bind(patch.from_browser)
    .fetch_optional(db)
    .await?;

    let Some(row) = row else {
        // No row: no such artifact, or one of the checks in the WHERE failed.
        let Some(current) = get_artifact(db, id).await? else {
            return Ok(None);
        };
        if edits_text && current.format != ArtifactFormat::Markdown {
            return Err(ArtifactError::NotADocument(current.format));
        }
        if !by_chat && current.created_by == ArtifactWriter::Chat {
            return Err(if append_only {
                ArtifactError::AppendOnly
            } else {
                ArtifactError::RunLimit
            });
        }
        return Err(ArtifactError::TooLarge);
    };
    record(db, EventType::ArtifactUpdated, &row).await;
    hub.publish(&row.id.to_string(), ArtifactChange::Updated);
    Ok(Some(row))
}

/// A chat turn can delete any artifact. A heads-down pass or specialist can
/// only delete its own: deleting the user's document is as lossy as
/// rewriting it.
pub async fn delete_artifact(
    db: &PgPool,
    hub: &ArtifactsHub,
    id: Uuid,
    writer: ArtifactWriter,
) -> ArtifactResult<bool> {
    if writer == ArtifactWriter::Chat {
        return Ok(delete_artifacts(db, hub, &[id]).await? > 0);
    }
    let deleted = sqlx::query("DELETE FROM artifacts WHERE id = $1 AND created_by <> 'chat'")
        .bind(id)
        .execute(db)
        .await?;
    if deleted.rows_affected() > 0 {
        hub.publish(&id.to_string(), ArtifactChange::Deleted);
        return Ok(true);
    }
    // Nothing deleted: it's gone, or it came from a chat.
    if get_artifact(db, id).await?.is_some() {
        return Err(ArtifactError::AppendOnly);
    }
    Ok(false)
}

/// Deletes every artifact named; returns how many were deleted.
pub async fn delete_artifacts(db: &PgPool, hub: &ArtifactsHub, ids: &[Uuid]) -> sqlx::Result<u64> {
    if ids.is_empty() {
        return Ok(0);
    }
    let deleted: Vec<Uuid> =
        sqlx::query_scalar("DELETE FROM artifacts WHERE id = ANY($1) RETURNING id")
            .bind(ids)
            .fetch_all(db)
            .await?;
    for id in &deleted {
        hub.publish(&id.to_string(), ArtifactChange::Deleted);
    }
    Ok(deleted.len() as u64)
}

#[derive(Debug, Clone)]
pub struct NewDiagram {
    pub title: String,
    /// Element skeletons as a tool call sent them, checked here.
    pub elements: Vec<Value>,
    pub writer: ArtifactWriter,
    pub untrusted: bool,
    pub from_browser: bool,
}

/// Fails with a `DiagramError` naming the first element that is malformed or
/// doesn't fit with the rest.
pub async fn create_diagram(
    db: &PgPool,
    hub: &ArtifactsHub,
    input: NewDiagram,
) -> ArtifactResult<Artifact> {
    let diagram = check_diagram(Diagram {
        elements: parse_elements(&input.elements)?,
    })?;
    create_artifact(
        db,
        hub,
        NewArtifact {
            title: input.title,
            content: Some(serialize_diagram(&diagram)),
            format: ArtifactFormat::Excalidraw,
            writer: input.writer,
            untrusted: input.untrusted,
            from_browser: input.from_browser,
        },
    )
    .await
}

/// Worded for the model, which reads it back as the tool's error.
const ADD_ONLY_BROKEN: &str = "addOnly is set, but this change renames the diagram, removes something, or changes an element that already exists. Leave addOnly out to make that change.";

#[derive(Debug, Clone)]
pub struct DiagramUpdate {
    pub title: Option<String>,
    pub changes: DiagramChanges,
    /// The caller promised the change only adds; refused if it touches
    /// anything already there.
    pub add_only: bool,
    pub writer: ArtifactWriter,
    pub untrusted: bool,
    pub from_browser: bool,
}

impl DiagramUpdate {
    pub fn new(changes: DiagramChanges) -> Self {
        Self {
            title: None,
            changes,
            add_only: false,
            writer: ArtifactWriter::Chat,
            untrusted: false,
            from_browser: false,
        }
    }
}

/// Applies changes to a diagram under a row lock, since each change is a
/// read-modify-write of the whole JSON and two at once would drop one.
///
/// A heads-down pass or specialist can only add elements to a diagram a chat
/// turn created, the diagram version of append-only, and only up to
/// `CHAT_ARTIFACT_RUN_LIMIT` characters. What it adds can still be drawn over
/// what the chat drew; the write marks the diagram untrusted.
///
/// `add_only` is checked here, under the lock, because the approval that
/// `addOnly` skips is decided before the call can see which ids exist.
pub async fn update_diagram(
    db: &PgPool,
    hub: &ArtifactsHub,
    id: Uuid,
    input: DiagramUpdate,
) -> ArtifactResult<Option<Artifact>> {
    let by_chat = input.writer == ArtifactWriter::Chat;
    let nothing_to_change =
        input.title.is_none() && input.changes.upsert.is_empty() && input.changes.remove.is_empty();
    let mut tx = db.begin().await?;
    let current: Option<Artifact> = sqlx::query_as(concat!(
        "SELECT ",
        columns!(),
        " FROM artifacts WHERE id = $1 FOR UPDATE"
    ))
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(current) = current else {
        return Ok(None);
    };
    if current.format != ArtifactFormat::Excalidraw {
        return Err(ArtifactError::NotADiagram);
    }
    // Don't bump it to the top of the list, log an edit or mark it untrusted.
    if nothing_to_change {
        return Ok(Some(current));
    }
    let diagram = parse_diagram(&current.content)?;
    let adds = input.title.is_none() && only_adds(&diagram, &input.changes);
    if input.add_only && !adds {
        return Err(DiagramError(ADD_ONLY_BROKEN.into()).into());
    }
    let edits_chat_diagram = !by_chat && current.created_by == ArtifactWriter::Chat;
    if edits_chat_diagram && !adds {
        return Err(ArtifactError::AppendOnly);
    }
    let content = serialize_diagram(&apply_diagram_changes(&diagram, &input.changes)?);
    let length = chars(&content);
    if length > MAX_ARTIFACT_CHARS {
        return Err(ArtifactError::TooLarge);
    }
    if edits_chat_diagram && length > CHAT_ARTIFACT_RUN_LIMIT {
        return Err(ArtifactError::RunLimit);
    }
    let row: Artifact = sqlx::query_as(concat!(
        "UPDATE artifacts SET
           title = COALESCE($2, title),
           content = $3,
           untrusted = untrusted OR $4,
           from_browser = from_browser OR $5,
           updated_at = now()
         WHERE id = $1 RETURNING ",
        columns!()
    ))
    .bind(id)
    .bind(input.title.as_deref().map(str::trim))
    .bind(content)
    .bind(!by_chat || input.untrusted)
    .bind(input.from_browser)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    record(db, EventType::ArtifactUpdated, &row).await;
    hub.publish(&row.id.to_string(), ArtifactChange::Updated);
    Ok(Some(row))
}

impl From<ArtifactError> for crate::error::ApiError {
    fn from(e: ArtifactError) -> Self {
        match e {
            ArtifactError::Db(e) => e.into(),
            other => Self::internal(other),
        }
    }
}
