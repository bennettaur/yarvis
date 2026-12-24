//! The conversation behind a heads-down run. Each pass runs in a hidden chat
//! session of its own, so this puts a run's passes, the user's messages and
//! the questions it asked into one list in time order. Reading it changes
//! nothing.

use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_db::Timestamp;

use super::service::{
    HeadsDownMessage, HeadsDownPass, HeadsDownQuestion, HeadsDownRun, ListQuestionsOptions,
    QuestionStatus, list_questions,
};
use crate::features::chat::agent::NO_REPLY;
use crate::features::chat::types::CUT_SHORT_RESULT;

const MAX_PASSES: usize = 50;
// Far more than 50 passes gather, so a cut here isn't reported as `truncated`.
const MAX_USER_MESSAGES: i64 = 200;
const MAX_QUESTIONS: i64 = 200;

/// What Yarvis said in a pass. Only counts its tool calls: their results can
/// run to megabytes across a run, so a client reads them from the pass when
/// the user opens them.
#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct YarvisMessage {
    /// The message's id in the pass's transcript.
    pub id: Uuid,
    pub pass_id: Uuid,
    /// Empty when the pass only called tools.
    pub content: String,
    pub created_at: Timestamp,
    pub call_count: i64,
    pub failed_call_count: i64,
    /// Calls whose result never came back, so they may have gone through.
    pub no_result_call_count: i64,
}

/// What the user said, to the whole run or on one work stream.
#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct UserMessage {
    #[sqlx(flatten)]
    #[serde(flatten)]
    pub message: HeadsDownMessage,
    /// The stream it was left on; `None` when it is for the whole run.
    pub stream_title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum ConversationEntry {
    UserMessage { message: UserMessage },
    YarvisMessage { message: YarvisMessage },
    Question { question: HeadsDownQuestion },
    PassEnd { pass: HeadsDownPass },
}

impl ConversationEntry {
    fn at(&self) -> Timestamp {
        match self {
            Self::UserMessage { message } => message.message.created_at,
            Self::YarvisMessage { message } => message.created_at,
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
    // Where the listed part of the run starts. `None` before the first run.
    let since = match (&run, passes.last()) {
        (_, Some(oldest)) if truncated => Some(oldest.started_at),
        (Some(run), _) => Some(run.started_at),
        (None, _) => None,
    };
    let pass_ids: Vec<Uuid> = passes.iter().map(|p| p.id).collect();

    let (messages, said, questions) = tokio::try_join!(
        user_messages(db, since),
        yarvis_messages(db, &pass_ids),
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
            said.into_iter()
                .map(without_placeholder)
                .filter(|message| !message.content.is_empty() || message.call_count > 0)
                .map(|message| ConversationEntry::YarvisMessage { message }),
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

/// The last messages Yarvis wrote in a run, oldest first. A pass starts with
/// no memory of earlier ones, and the user may be replying to what they said.
pub async fn last_said(db: &PgPool, run_id: Uuid, limit: i64) -> sqlx::Result<Vec<String>> {
    let mut said: Vec<String> = sqlx::query_scalar(
        "SELECT m.content
         FROM heads_down_passes p JOIN chat_messages m ON m.session_id = p.chat_session_id
         WHERE p.run_id = $1 AND m.role = 'assistant' AND m.content <> ''
           AND NOT starts_with(m.content, $2)
         ORDER BY m.created_at DESC LIMIT $3",
    )
    .bind(run_id)
    .bind(format!("({NO_REPLY}"))
    .bind(limit)
    .fetch_all(db)
    .await?;
    said.reverse();
    Ok(said)
}

/// A message belongs to the run whose pass read it, so one sent before the
/// run started still shows. One no pass has read yet is waiting for this run
/// or the next, and is all that shows when `since` is `None`.
async fn user_messages(db: &PgPool, since: Option<Timestamp>) -> sqlx::Result<Vec<UserMessage>> {
    sqlx::query_as(
        "SELECT m.*, s.title AS stream_title
         FROM heads_down_messages m LEFT JOIN work_streams s ON s.id = m.stream_id
         WHERE m.seen_at IS NULL OR m.seen_at >= $1
         ORDER BY m.created_at DESC LIMIT $2",
    )
    .bind(since)
    .bind(MAX_USER_MESSAGES)
    .fetch_all(db)
    .await
}

/// Counts calls as `pass_call_summaries` does: one that waits for the user's
/// approval is neither failed nor missing a result.
///
/// The prompt a pass started from is a `user` row the app wrote, so only
/// assistant rows are read.
async fn yarvis_messages(db: &PgPool, pass_ids: &[Uuid]) -> sqlx::Result<Vec<YarvisMessage>> {
    sqlx::query_as(
        "SELECT m.id, p.id AS pass_id, m.content, m.created_at,
             jsonb_array_length(coalesce(m.tool_calls, '[]'::jsonb))::bigint AS call_count,
             calls.failed AS failed_call_count, calls.no_result AS no_result_call_count
         FROM heads_down_passes p JOIN chat_messages m ON m.session_id = p.chat_session_id
         CROSS JOIN LATERAL (
             SELECT count(*) FILTER (WHERE c->>'status' = 'error'
                        AND c->>'result' IS DISTINCT FROM $2) AS failed,
                 count(*) FILTER (WHERE c->>'status' = 'pending'
                        OR (c->>'status' = 'error' AND c->>'result' = $2)) AS no_result
             FROM jsonb_array_elements(coalesce(m.tool_calls, '[]'::jsonb)) AS c) AS calls
         WHERE p.id = ANY($1) AND m.role = 'assistant'
         ORDER BY m.created_at",
    )
    .bind(pass_ids)
    .bind(CUT_SHORT_RESULT)
    .fetch_all(db)
    .await
}

/// Calls the decision model approved are left out: the page lists those
/// under "Approved on its own".
async fn questions_since(
    db: &PgPool,
    since: Option<Timestamp>,
) -> sqlx::Result<Vec<HeadsDownQuestion>> {
    let Some(since) = since else {
        return Ok(Vec::new());
    };
    let options = ListQuestionsOptions {
        statuses: vec![
            QuestionStatus::Open,
            QuestionStatus::Answered,
            QuestionStatus::Dismissed,
        ],
        since: Some(since.0),
        limit: MAX_QUESTIONS,
    };
    list_questions(db, &options).await
}

/// A turn that said nothing is saved with a note saying so. That is normal
/// for a pass, which ends on a tool call, and isn't something Yarvis said.
fn without_placeholder(mut message: YarvisMessage) -> YarvisMessage {
    if message.content.starts_with(&format!("({NO_REPLY}")) {
        message.content.clear();
    }
    message
}
