//! Chat sessions and their messages.

use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgPool;
use sqlx::types::Json;
use uuid::Uuid;
use yarvis_db::Timestamp;

use super::running::RunningTurns;
use super::types::{ChatMessageMetadata, MessageSource, ToolActivity};
use crate::features::events::{EventType, NewEvent, emit_event};

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct ChatSession {
    pub id: Uuid,
    pub title: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    /// A heads-down pass's chat, kept out of the list and the activity log.
    pub hidden: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "lowercase")]
#[sqlx(type_name = "message_role", rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
    System,
    Tool,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct ChatMessage {
    pub id: Uuid,
    pub session_id: Uuid,
    pub role: Role,
    pub content: String,
    pub tool_calls: Option<Json<Vec<ToolActivity>>>,
    pub created_at: Timestamp,
    pub metadata: Option<Json<ChatMessageMetadata>>,
}

impl ChatMessage {
    pub fn metadata(&self) -> Option<&ChatMessageMetadata> {
        self.metadata.as_ref().map(|m| &m.0)
    }

    pub fn tool_calls(&self) -> &[ToolActivity] {
        self.tool_calls.as_ref().map_or(&[], |t| &t.0)
    }
}

pub struct NewMessage {
    pub session_id: Uuid,
    pub role: Role,
    pub content: String,
    /// What the assistant ran during the turn this message concluded.
    pub tool_calls: Option<Vec<ToolActivity>>,
    pub metadata: Option<ChatMessageMetadata>,
}

impl NewMessage {
    pub fn new(session_id: Uuid, role: Role, content: impl Into<String>) -> Self {
        Self {
            session_id,
            role,
            content: content.into(),
            tool_calls: None,
            metadata: None,
        }
    }
}

/// Starts a chat session. A hidden one (a heads-down pass) stays out of the
/// chat list and the activity log, since the user didn't start a conversation.
pub async fn create_session(
    db: &PgPool,
    title: Option<&str>,
    hidden: bool,
) -> sqlx::Result<ChatSession> {
    let row: ChatSession =
        sqlx::query_as("INSERT INTO chat_sessions (title, hidden) VALUES ($1, $2) RETURNING *")
            .bind(title)
            .bind(hidden)
            .fetch_one(db)
            .await?;
    if !hidden {
        emit_event(
            db,
            NewEvent {
                source: Some("chat"),
                payload: Some(json!({ "sessionId": row.id })),
                ..NewEvent::new(EventType::ChatStarted)
            },
        )
        .await;
    }
    Ok(row)
}

pub async fn get_session(db: &PgPool, id: Uuid) -> sqlx::Result<Option<ChatSession>> {
    sqlx::query_as("SELECT * FROM chat_sessions WHERE id = $1")
        .bind(id)
        .fetch_optional(db)
        .await
}

pub async fn list_sessions(db: &PgPool) -> sqlx::Result<Vec<ChatSession>> {
    sqlx::query_as("SELECT * FROM chat_sessions WHERE hidden = false ORDER BY updated_at DESC")
        .fetch_all(db)
        .await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteOutcome {
    Deleted,
    NotFound,
    /// A turn is running in it.
    Running,
    /// It is a heads-down pass's transcript.
    HeadsDown,
}

/// Deletes a chat for good, with its messages and the tasks scheduled in it.
/// Records that only point back at it (tasks made there, the Telegram chat
/// it was open in) stay and lose the link, by their foreign keys.
pub async fn delete_session(
    db: &PgPool,
    running: &RunningTurns,
    id: Uuid,
) -> sqlx::Result<DeleteOutcome> {
    let mut tx = db.begin().await?;
    // Locked before the check for a running turn: a turn that starts after the
    // check waits on this lock (`exists_after_deletes`), then finds the chat gone.
    let heads_down: Option<bool> = sqlx::query_scalar(
        "SELECT hidden OR EXISTS (SELECT 1 FROM heads_down_passes WHERE chat_session_id = $1)
         FROM chat_sessions WHERE id = $1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    match heads_down {
        None => return Ok(DeleteOutcome::NotFound),
        Some(true) => return Ok(DeleteOutcome::HeadsDown),
        Some(false) => {}
    }
    if running.is_running(id) {
        return Ok(DeleteOutcome::Running);
    }
    sqlx::query("DELETE FROM chat_sessions WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(DeleteOutcome::Deleted)
}

/// Whether the chat still exists, once any delete in progress has settled. A
/// turn calls this after it is marked running, so a later delete sees it.
pub async fn exists_after_deletes(db: &PgPool, id: Uuid) -> sqlx::Result<bool> {
    let row: Option<i32> =
        sqlx::query_scalar("SELECT 1 FROM chat_sessions WHERE id = $1 FOR KEY SHARE")
            .bind(id)
            .fetch_optional(db)
            .await?;
    Ok(row.is_some())
}

pub async fn get_messages(db: &PgPool, session_id: Uuid) -> sqlx::Result<Vec<ChatMessage>> {
    sqlx::query_as("SELECT * FROM chat_messages WHERE session_id = $1 ORDER BY created_at ASC")
        .bind(session_id)
        .fetch_all(db)
        .await
}

/// Longest title a chat takes from its first prompt. Counted in code points,
/// as Postgres counts them, so migration 0057's backfill cuts at the same
/// place.
pub const PROMPT_TITLE_MAX: usize = 60;

/// Whitespace as Postgres's POSIX classes see it in the backfill: the ASCII
/// set spelled out, never Unicode's.
fn is_blank(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0c' | '\x0b')
}

/// A chat's name, taken from the first line of the prompt that opened it.
/// `None` for a prompt with no text to show.
pub fn title_from_prompt(prompt: &str) -> Option<String> {
    let start = prompt.find(|c: char| !is_blank(c))?;
    let rest = &prompt[start..];
    let first_line = rest.split('\n').next().unwrap_or(rest);
    let mut line = String::with_capacity(first_line.len());
    let mut in_run = false;
    for c in first_line.chars() {
        if matches!(c, ' ' | '\t' | '\r' | '\x0c' | '\x0b') {
            if !in_run {
                line.push(' ');
            }
            in_run = true;
        } else {
            line.push(c);
            in_run = false;
        }
    }
    if line.ends_with(' ') {
        line.pop();
    }
    let chars: Vec<char> = line.chars().collect();
    if chars.len() <= PROMPT_TITLE_MAX {
        return Some(line);
    }
    let mut cut: String = chars[..PROMPT_TITLE_MAX - 1].iter().collect();
    if cut.ends_with(' ') {
        cut.pop();
    }
    cut.push('…');
    Some(cut)
}

/// Whether a message is one the user wrote, and so may name its chat. A
/// scheduled task's prompt is model-written, and a heads-down pass's is the
/// app's.
fn can_name_chat(role: Role, metadata: Option<&ChatMessageMetadata>) -> bool {
    role == Role::User
        && metadata.is_none_or(|m| {
            m.scheduled_task.is_none() && m.source != Some(MessageSource::HeadsDown)
        })
}

pub async fn add_message(db: &PgPool, input: NewMessage) -> sqlx::Result<ChatMessage> {
    let title = if can_name_chat(input.role, input.metadata.as_ref()) {
        title_from_prompt(&input.content)
    } else {
        None
    };
    let mut tx = db.begin().await?;
    let row: ChatMessage = sqlx::query_as(
        "INSERT INTO chat_messages (session_id, role, content, tool_calls, metadata)
         VALUES ($1, $2, $3, $4, $5) RETURNING *",
    )
    .bind(input.session_id)
    .bind(input.role)
    .bind(&input.content)
    .bind(input.tool_calls.map(Json))
    .bind(input.metadata.map(Json))
    .fetch_one(&mut *tx)
    .await?;
    // `now()` rather than a client timestamp: creation uses it too, and a
    // millisecond-truncated bump could sort a just-used chat below one
    // created a moment earlier. An untitled chat is named after the first
    // prompt the user wrote.
    sqlx::query(
        "UPDATE chat_sessions SET updated_at = now(), title = coalesce(title, $2) WHERE id = $1",
    )
    .bind(input.session_id)
    .bind(title)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(row)
}

/// Drops a user message and everything after it, so the conversation can
/// restart from there. False, deleting nothing, when the id isn't a user
/// message in this session: only a turn the user wrote can be replayed, and
/// a client must not reach into another session's history.
pub async fn rewind_to_message(
    db: &PgPool,
    session_id: Uuid,
    message_id: Uuid,
) -> sqlx::Result<bool> {
    // Cut by position in the transcript, not by timestamp: rows written in
    // the same instant would otherwise be over- or under-deleted.
    let history = get_messages(db, session_id).await?;
    let Some(at) = history.iter().position(|m| m.id == message_id) else {
        return Ok(false);
    };
    if history[at].role != Role::User {
        return Ok(false);
    }
    let ids: Vec<Uuid> = history[at..].iter().map(|m| m.id).collect();
    let mut tx = db.begin().await?;
    sqlx::query("DELETE FROM chat_messages WHERE session_id = $1 AND id = ANY($2)")
        .bind(session_id)
        .bind(&ids)
        .execute(&mut *tx)
        .await?;
    // A rewind past the prompt that named the chat takes the name with it,
    // so the next prompt can name it. A title from anywhere else stays.
    let naming = history.iter().enumerate().find_map(|(index, m)| {
        can_name_chat(m.role, m.metadata())
            .then(|| title_from_prompt(&m.content))
            .flatten()
            .map(|title| (index, title))
    });
    if let Some((index, title)) = naming
        && index >= at
    {
        sqlx::query("UPDATE chat_sessions SET title = NULL WHERE id = $1 AND title = $2")
            .bind(session_id)
            .bind(title)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_the_first_non_blank_line_with_its_whitespace_collapsed() {
        assert_eq!(
            title_from_prompt("\n   \n  Plan   my\tweek \nwith details").as_deref(),
            Some("Plan my week")
        );
    }

    #[test]
    fn keeps_a_line_of_exactly_the_cap() {
        let line = "x".repeat(PROMPT_TITLE_MAX);
        assert_eq!(title_from_prompt(&line), Some(line));
    }

    #[test]
    fn cuts_a_longer_line_to_one_short_of_the_cap_plus_an_ellipsis() {
        let line = "x".repeat(PROMPT_TITLE_MAX + 1);
        assert_eq!(
            title_from_prompt(&line),
            Some(format!("{}…", "x".repeat(PROMPT_TITLE_MAX - 1)))
        );
    }

    #[test]
    fn drops_a_space_left_at_the_cut() {
        let kept = format!("Plan {}", "x".repeat(PROMPT_TITLE_MAX - 7));
        assert_eq!(
            title_from_prompt(&format!("{kept} yz")),
            Some(format!("{kept}…"))
        );
    }

    #[test]
    fn counts_an_emoji_as_one_character_and_never_splits_it() {
        let stem = "x".repeat(PROMPT_TITLE_MAX - 2);
        assert_eq!(
            title_from_prompt(&format!("{stem}🙂🙂🙂")),
            Some(format!("{stem}🙂…"))
        );
    }

    #[test]
    fn gives_no_title_for_a_blank_prompt() {
        assert_eq!(title_from_prompt("  \n\t "), None);
    }

    #[test]
    fn treats_only_ascii_whitespace_as_blank_as_the_backfills_sql_does() {
        assert_eq!(title_from_prompt("\u{a0}\nPlan").as_deref(), Some("\u{a0}"));
        assert_eq!(title_from_prompt("Plan\r\nmore").as_deref(), Some("Plan"));
    }
}
