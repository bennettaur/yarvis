//! The conversation behind a heads-down run. Each pass runs in a hidden chat
//! session of its own, so this puts a run's passes, the user's messages and
//! the questions it asked into one list in time order. Reading it changes
//! nothing.

use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_db::Timestamp;

use super::service::{HeadsDownMessage, HeadsDownPass, HeadsDownQuestion, HeadsDownRun};
use crate::features::chat::agent::NO_REPLY;

/// The same number the pass list shows.
const MAX_PASSES: usize = 50;
const MAX_USER_MESSAGES: i64 = 200;
const MAX_QUESTIONS: i64 = 200;

/// What Yarvis said in a pass. Only counts its tool calls: their results can
/// run to megabytes across a run, so a client reads them from the pass when
/// the user opens them.
#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct PassReply {
    /// The message's id in the pass's transcript.
    pub id: Uuid,
    pub pass_id: Uuid,
    /// Empty when the pass only called tools.
    pub content: String,
    pub created_at: Timestamp,
    pub call_count: i64,
    /// Calls that failed or weren't allowed.
    pub failed_call_count: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum ConversationEntry {
    UserMessage { message: HeadsDownMessage },
    Reply { reply: PassReply },
    Question { question: HeadsDownQuestion },
    PassEnd { pass: HeadsDownPass },
}

impl ConversationEntry {
    fn at(&self) -> Timestamp {
        match self {
            Self::UserMessage { message } => message.created_at,
            Self::Reply { reply } => reply.created_at,
            Self::Question { question } => question.created_at,
            Self::PassEnd { pass } => pass.finished_at.unwrap_or(pass.started_at),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunConversation {
    /// The run going now, or the last one. `None` before the first run.
    pub run: Option<HeadsDownRun>,
    /// Oldest first.
    pub entries: Vec<ConversationEntry>,
    /// The run has more passes than are listed, so its start is left out.
    pub truncated: bool,
}

/// The conversation of the run going now, or of the last one.
pub async fn latest_run_conversation(db: &PgPool) -> sqlx::Result<RunConversation> {
    let run: Option<HeadsDownRun> =
        sqlx::query_as("SELECT * FROM heads_down_runs ORDER BY started_at DESC LIMIT 1")
            .fetch_optional(db)
            .await?;
    let mut passes: Vec<HeadsDownPass> = match &run {
        Some(run) => {
            sqlx::query_as(
                "SELECT * FROM heads_down_passes WHERE run_id = $1
                 ORDER BY started_at DESC LIMIT $2",
            )
            .bind(run.id)
            .bind(MAX_PASSES as i64 + 1)
            .fetch_all(db)
            .await?
        }
        None => Vec::new(),
    };
    let truncated = passes.len() > MAX_PASSES;
    passes.truncate(MAX_PASSES);
    let since = match (&run, passes.last()) {
        (_, Some(oldest)) if truncated => Some(oldest.started_at),
        (Some(run), _) => Some(run.started_at),
        (None, _) => None,
    };
    let pass_ids: Vec<Uuid> = passes.iter().map(|p| p.id).collect();

    let (messages, replies, questions) = tokio::try_join!(
        user_messages(db, since),
        pass_replies(db, &pass_ids),
        questions_since(db, since),
    )?;

    let mut entries: Vec<ConversationEntry> = messages
        .into_iter()
        .map(|message| ConversationEntry::UserMessage { message })
        .chain(
            questions
                .into_iter()
                .map(|question| ConversationEntry::Question { question }),
        )
        .chain(
            replies
                .into_iter()
                .map(without_placeholder)
                .filter(|reply| !reply.content.is_empty() || reply.call_count > 0)
                .map(|reply| ConversationEntry::Reply { reply }),
        )
        .chain(
            passes
                .into_iter()
                .filter(|pass| pass.finished_at.is_some())
                .map(|pass| ConversationEntry::PassEnd { pass }),
        )
        .collect();
    entries.sort_by_key(ConversationEntry::at);
    Ok(RunConversation {
        run,
        entries,
        truncated,
    })
}

/// A message belongs to the run whose pass read it, so one sent before the
/// run started still shows. One no pass has read yet is waiting for this run
/// or the next.
async fn user_messages(
    db: &PgPool,
    since: Option<Timestamp>,
) -> sqlx::Result<Vec<HeadsDownMessage>> {
    sqlx::query_as(
        "SELECT * FROM heads_down_messages WHERE seen_at IS NULL OR seen_at >= $1
         ORDER BY created_at DESC LIMIT $2",
    )
    .bind(since)
    .bind(MAX_USER_MESSAGES)
    .fetch_all(db)
    .await
}

/// The prompt a pass started from is a `user` row the app wrote, so only
/// assistant rows are read.
async fn pass_replies(db: &PgPool, pass_ids: &[Uuid]) -> sqlx::Result<Vec<PassReply>> {
    sqlx::query_as(
        "SELECT m.id, p.id AS pass_id, m.content, m.created_at,
             jsonb_array_length(coalesce(m.tool_calls, '[]'::jsonb))::bigint AS call_count,
             (SELECT count(*) FROM jsonb_array_elements(coalesce(m.tool_calls, '[]'::jsonb)) AS c
              WHERE c->>'status' IN ('error', 'denied')) AS failed_call_count
         FROM heads_down_passes p JOIN chat_messages m ON m.session_id = p.chat_session_id
         WHERE p.id = ANY($1) AND m.role = 'assistant'
         ORDER BY m.created_at",
    )
    .bind(pass_ids)
    .fetch_all(db)
    .await
}

/// Calls the decision model approved are left out: the page lists those
/// under "Approved on its own".
async fn questions_since(
    db: &PgPool,
    since: Option<Timestamp>,
) -> sqlx::Result<Vec<HeadsDownQuestion>> {
    sqlx::query_as(
        "SELECT * FROM heads_down_questions
         WHERE created_at >= $1 AND answered_by IS DISTINCT FROM 'decision-model'
         ORDER BY created_at DESC LIMIT $2",
    )
    .bind(since)
    .bind(MAX_QUESTIONS)
    .fetch_all(db)
    .await
}

/// A turn that said nothing is saved with a note saying so. That is normal
/// for a pass, which ends on a tool call, and isn't something Yarvis said.
fn without_placeholder(mut reply: PassReply) -> PassReply {
    if reply.content.starts_with(&format!("({NO_REPLY}")) {
        reply.content.clear();
    }
    reply
}
