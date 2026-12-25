//! The attention stream's storage. Producers (a Claude Code hook through the
//! ingest route, the in-app chat agent, background work) create
//! items; the UI lists pending items, follows the live stream and moves an
//! item along as the user reads, resolves or dismisses it.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{PgPool, Postgres, QueryBuilder};
use uuid::Uuid;
use yarvis_db::Timestamp;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "kebab-case")]
#[sqlx(type_name = "attention_source", rename_all = "kebab-case")]
pub enum AttentionSource {
    ClaudeHook,
    ChatAgent,
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "lowercase")]
#[sqlx(type_name = "attention_kind", rename_all = "lowercase")]
pub enum AttentionKind {
    Permission,
    Idle,
    Completed,
    Error,
    Info,
    Question,
    Action,
    Message,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "lowercase")]
#[sqlx(type_name = "attention_status", rename_all = "lowercase")]
pub enum AttentionStatus {
    Pending,
    Read,
    Resolved,
    Dismissed,
}

impl AttentionStatus {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "pending" => Some(Self::Pending),
            "read" => Some(Self::Read),
            "resolved" => Some(Self::Resolved),
            "dismissed" => Some(Self::Dismissed),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "lowercase")]
#[sqlx(type_name = "attention_category", rename_all = "lowercase")]
pub enum AttentionCategory {
    Review,
    Build,
    Slack,
    General,
}

/// One row of `attention_items`, in the shape (and field order) Drizzle
/// returned, which the web UI and the native apps decode.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct AttentionItem {
    pub id: Uuid,
    /// The cursor the stream is ordered by, newest first.
    pub seq: i64,
    pub source: AttentionSource,
    /// The raising PTY session's id; null for sourceless nudges.
    pub session_key: Option<String>,
    pub workspace_id: Option<Uuid>,
    pub kind: AttentionKind,
    pub category: AttentionCategory,
    pub title: String,
    pub body: Option<String>,
    pub status: AttentionStatus,
    pub nav_target: Option<Value>,
    /// A prepared PR's verification risk level, which the UI colours the item by.
    pub risk: Option<String>,
    pub payload: Option<Value>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub read_at: Option<Timestamp>,
    pub resolved_at: Option<Timestamp>,
    /// The decision model judged this not worth a notification. It still
    /// shows in the bar like any other item.
    pub quiet: bool,
    /// This server is still asking the decision model about the item, so a
    /// client shows it but waits for its next frame before notifying.
    #[sqlx(skip)]
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub deciding: bool,
}

#[derive(Debug, Clone)]
pub struct NewAttention {
    pub source: AttentionSource,
    pub session_key: Option<String>,
    pub workspace_id: Option<Uuid>,
    pub kind: AttentionKind,
    pub category: AttentionCategory,
    pub title: String,
    pub body: Option<String>,
    pub nav_target: Option<Value>,
    pub risk: Option<String>,
    pub payload: Option<Value>,
}

impl NewAttention {
    pub fn new(
        source: AttentionSource,
        kind: AttentionKind,
        category: AttentionCategory,
        title: impl Into<String>,
    ) -> Self {
        Self {
            source,
            session_key: None,
            workspace_id: None,
            kind,
            category,
            title: title.into(),
            body: None,
            nav_target: None,
            risk: None,
            payload: None,
        }
    }
}

/// Creates an item, coalescing so a session that re-prompts doesn't stack
/// duplicates: at most one pending item per (session key, kind). A
/// `completed` item also resolves the session's other pending items, since a
/// finished session isn't waiting on any of them.
///
/// Returns the inserted row, or the pending one it updated.
pub async fn create_attention(db: &PgPool, input: NewAttention) -> sqlx::Result<AttentionItem> {
    let now = Timestamp::now();
    let mut tx = db.begin().await?;
    if input.kind == AttentionKind::Completed
        && let Some(session_key) = &input.session_key
    {
        sqlx::query(
            "UPDATE attention_items SET status = 'resolved', resolved_at = $2, updated_at = $2
             WHERE session_key = $1 AND status = 'pending' AND kind <> 'completed'",
        )
        .bind(session_key)
        .bind(now)
        .execute(&mut *tx)
        .await?;
    }
    // The partial unique index covers only pending rows, and NULL session
    // keys are distinct, so sourceless nudges never collapse into each other.
    let row: AttentionItem = sqlx::query_as(
        "INSERT INTO attention_items
             (source, session_key, workspace_id, kind, category, title, body, nav_target, risk, payload)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
         ON CONFLICT (session_key, kind) WHERE status = 'pending' DO UPDATE SET
             category = EXCLUDED.category, title = EXCLUDED.title, body = EXCLUDED.body,
             nav_target = EXCLUDED.nav_target, risk = EXCLUDED.risk,
             payload = EXCLUDED.payload, updated_at = $11,
             -- That judgement was about the old text.
             quiet = false
         RETURNING *",
    )
    .bind(input.source)
    .bind(input.session_key)
    .bind(input.workspace_id)
    .bind(input.kind)
    .bind(input.category)
    .bind(input.title)
    .bind(input.body)
    .bind(input.nav_target)
    .bind(input.risk)
    .bind(input.payload)
    .bind(now)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(row)
}

#[derive(Debug, Default)]
pub struct ListAttention {
    pub status: Option<AttentionStatus>,
    /// Only the items one workspace raised.
    pub workspace_id: Option<Uuid>,
    /// At most [`MAX_LIST_LIMIT`]; that many when unset or zero.
    pub limit: Option<i64>,
}

/// The most one list returns.
pub const MAX_LIST_LIMIT: i64 = 500;

/// Newest first, by `seq`.
pub async fn list_attention(
    db: &PgPool,
    options: &ListAttention,
) -> sqlx::Result<Vec<AttentionItem>> {
    let limit = options
        .limit
        .filter(|l| *l > 0)
        .map_or(MAX_LIST_LIMIT, |l| l.min(MAX_LIST_LIMIT));
    let mut query: QueryBuilder<Postgres> =
        QueryBuilder::new("SELECT * FROM attention_items WHERE true");
    if let Some(status) = options.status {
        query.push(" AND status = ").push_bind(status);
    }
    if let Some(workspace_id) = options.workspace_id {
        query.push(" AND workspace_id = ").push_bind(workspace_id);
    }
    query.push(" ORDER BY seq DESC LIMIT ").push_bind(limit);
    query.build_query_as().fetch_all(db).await
}

/// Which pending items a scoped clear covers. A session key clears one
/// terminal tab; a workspace clears everything the workspace raised,
/// its individual sessions included.
#[derive(Debug, Default, Clone, Copy)]
pub struct AttentionScope<'a> {
    pub session_key: Option<&'a str>,
    pub workspace_id: Option<Uuid>,
}

/// Moves every pending item in a scope to `status` in one statement: what
/// viewing a workspace (or the tab that raised the flag) does, and what the
/// panel's group dismiss uses. An empty scope matches nothing rather than
/// the whole stream.
///
/// Both fields set match their union, not their intersection; the route
/// refuses that combination so the reading is never ambiguous. Marking a
/// scope read leaves its `question` items pending: seeing the session
/// doesn't answer its question, only a reply or an explicit dismiss does.
pub async fn clear_attention_scope(
    db: &PgPool,
    scope: AttentionScope<'_>,
    status: AttentionStatus,
) -> sqlx::Result<Vec<AttentionItem>> {
    let session_key = scope.session_key.filter(|k| !k.is_empty());
    if session_key.is_none() && scope.workspace_id.is_none() {
        return Ok(Vec::new());
    }
    let mut query = set_status(status);
    query.push(" WHERE status = 'pending' AND (");
    let mut any = query.separated(" OR ");
    if let Some(session_key) = session_key {
        any.push("session_key = ")
            .push_bind_unseparated(session_key);
    }
    if let Some(workspace_id) = scope.workspace_id {
        any.push("workspace_id = ")
            .push_bind_unseparated(workspace_id);
    }
    query.push(")");
    if status == AttentionStatus::Read {
        query.push(" AND kind <> 'question'");
    }
    query.push(" RETURNING *");
    query.build_query_as().fetch_all(db).await
}

/// Resolves a session's pending permission item once none of its prompts is
/// waiting any more, along with its idle item: Claude Code raises that one
/// when a prompt sits unanswered, and the session isn't idle once the prompt
/// is answered.
pub async fn resolve_answered_prompt_items(
    db: &PgPool,
    session_key: &str,
) -> sqlx::Result<Vec<AttentionItem>> {
    sqlx::query_as(
        "UPDATE attention_items SET status = 'resolved', resolved_at = $2, updated_at = $2
         WHERE session_key = $1 AND kind IN ('permission', 'idle') AND status = 'pending'
         RETURNING *",
    )
    .bind(session_key)
    .bind(Timestamp::now())
    .fetch_all(db)
    .await
}

/// `None` when there is no such item.
pub async fn update_attention_status(
    db: &PgPool,
    id: Uuid,
    status: AttentionStatus,
) -> sqlx::Result<Option<AttentionItem>> {
    let mut query = set_status(status);
    query
        .push(" WHERE id = ")
        .push_bind(id)
        .push(" RETURNING *");
    query.build_query_as().fetch_optional(db).await
}

/// `UPDATE ... SET` for a status change. Reading stamps `read_at`; resolving
/// or dismissing stamps `resolved_at`.
fn set_status(status: AttentionStatus) -> QueryBuilder<Postgres> {
    let now = Timestamp::now();
    let mut query = QueryBuilder::new("UPDATE attention_items SET status = ");
    query
        .push_bind(status)
        .push(", updated_at = ")
        .push_bind(now);
    match status {
        AttentionStatus::Read => {
            query.push(", read_at = ").push_bind(now);
        }
        AttentionStatus::Resolved | AttentionStatus::Dismissed => {
            query.push(", resolved_at = ").push_bind(now);
        }
        AttentionStatus::Pending => {}
    }
    query
}
