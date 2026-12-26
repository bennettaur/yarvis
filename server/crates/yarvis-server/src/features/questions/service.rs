//! Questions an agent asks the user through `ask_user`. Asking stores the
//! question set and raises a `question` attention item, so the bell rings and
//! the panel can open an answer dialog without leaving the current page.
//! Answering stores the reply, resolves the attention item once the session
//! has nothing else waiting, and wakes the tool call blocked on it.

use std::collections::HashSet;
use std::time::Duration;

use serde::Serialize;
use serde_json::json;
use sqlx::types::Json;
use sqlx::{PgExecutor, PgPool};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use yarvis_db::Timestamp;

use super::State;
use super::contract::{QuestionAnswer, QuestionContext, QuestionItem};
use crate::features::attention::category::workspace_category;
use crate::features::attention::nav_target::{AttentionNavTarget, nav_target_for};
use crate::features::attention::{
    AttentionCategory, AttentionKind, AttentionSource, NewAttention, create_attention,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, sqlx::Type)]
#[serde(rename_all = "lowercase")]
#[sqlx(type_name = "agent_question_status", rename_all = "lowercase")]
pub enum QuestionStatus {
    Pending,
    Answered,
    Declined,
}

impl QuestionStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Answered => "answered",
            Self::Declined => "declined",
        }
    }
}

/// One row of `agent_questions`, in the shape Drizzle returned, which the
/// answer dialog decodes.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct AgentQuestion {
    pub id: Uuid,
    pub session_key: Option<String>,
    pub workspace_id: Option<Uuid>,
    pub context: Json<QuestionContext>,
    pub questions: Json<Vec<QuestionItem>>,
    pub status: QuestionStatus,
    pub answers: Option<Json<Vec<QuestionAnswer>>>,
    pub created_at: Timestamp,
    pub answered_at: Option<Timestamp>,
}

/// Who is asking. It decides how the question is labelled and where "Go to
/// session" lands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asker {
    /// A coding agent, over MCP from a terminal session.
    CodingAgent,
    /// The in-app agent, from a chat.
    Yarvis,
}

#[derive(Debug, Clone)]
pub struct AskQuestions {
    pub from: Asker,
    pub session_key: Option<String>,
    pub workspace_id: Option<Uuid>,
    pub context: QuestionContext,
    pub questions: Vec<QuestionItem>,
}

/// Longest a question's text may run in the attention row before it is cut.
const BODY_PREVIEW_CHARS: usize = 140;

fn preview(questions: &[QuestionItem]) -> String {
    let first = questions
        .first()
        .map_or("Has a question for you", |q| q.question.as_str());
    let mut text: String = first.chars().take(BODY_PREVIEW_CHARS).collect();
    if first.chars().count() > BODY_PREVIEW_CHARS {
        text.push('…');
    }
    if questions.len() > 1 {
        format!("{text} (+{} more)", questions.len() - 1)
    } else {
        text
    }
}

/// Where "Go to session" lands: the asking terminal, else its workspace.
fn question_nav_target(
    session_key: Option<&str>,
    workspace_id: Option<Uuid>,
) -> Option<AttentionNavTarget> {
    let workspace = workspace_id.map(|id| id.to_string());
    match session_key {
        Some(key) if !key.is_empty() => Some(nav_target_for(key, workspace.as_deref())),
        _ => workspace.map(|workspace_id| AttentionNavTarget::Workspace { workspace_id }),
    }
}

/// Stores a question set and raises its attention item. A workspace id that
/// names no workspace is dropped rather than failing the foreign key: it
/// comes from a request header, and a question with no workspace is still
/// answerable.
pub async fn ask_questions(db: &PgPool, input: AskQuestions) -> sqlx::Result<AgentQuestion> {
    let workspace = find_workspace(db, input.workspace_id).await?;
    let row = insert_question(db, &input, workspace.as_ref().map(|(id, _)| *id)).await?;
    ring_bell(db, input, workspace, row).await
}

/// [`ask_questions`], unless the scope the question would join already has
/// `max_open` unanswered: a session's own questions, or, with no session,
/// the sessionless questions of the workspace it is stored under. `None`
/// when it is refused. The count and the insert hold a lock on the scope, so
/// concurrent asks take turns instead of all passing the count.
pub async fn ask_questions_capped(
    db: &PgPool,
    input: AskQuestions,
    max_open: i64,
) -> sqlx::Result<Option<AgentQuestion>> {
    let mut tx = db.begin().await?;
    let workspace = find_workspace(&mut *tx, input.workspace_id).await?;
    let workspace_id = workspace.as_ref().map(|(id, _)| *id);
    let scope = match (&input.session_key, workspace_id) {
        (Some(key), _) => format!("agent-questions:session:{key}"),
        (None, Some(id)) => format!("agent-questions:workspace:{id}"),
        (None, None) => "agent-questions:sessionless".to_string(),
    };
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))")
        .bind(&scope)
        .execute(&mut *tx)
        .await?;
    let open: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM agent_questions
         WHERE status = 'pending' AND CASE
             WHEN $1::text IS NOT NULL THEN session_key = $1
             ELSE session_key IS NULL AND workspace_id IS NOT DISTINCT FROM $2
         END",
    )
    .bind(&input.session_key)
    .bind(workspace_id)
    .fetch_one(&mut *tx)
    .await?;
    if open >= max_open {
        return Ok(None);
    }
    let row = insert_question(&mut *tx, &input, workspace_id).await?;
    tx.commit().await?;
    ring_bell(db, input, workspace, row).await.map(Some)
}

/// The workspace's id and name, or `None` when `id` names none.
async fn find_workspace(
    db: impl PgExecutor<'_>,
    id: Option<Uuid>,
) -> sqlx::Result<Option<(Uuid, String)>> {
    match id {
        Some(id) => {
            sqlx::query_as("SELECT id, name FROM workspaces WHERE id = $1")
                .bind(id)
                .fetch_optional(db)
                .await
        }
        None => Ok(None),
    }
}

async fn insert_question(
    db: impl PgExecutor<'_>,
    input: &AskQuestions,
    workspace_id: Option<Uuid>,
) -> sqlx::Result<AgentQuestion> {
    sqlx::query_as(
        "INSERT INTO agent_questions (session_key, workspace_id, context, questions)
         VALUES ($1, $2, $3, $4) RETURNING *",
    )
    .bind(&input.session_key)
    .bind(workspace_id)
    .bind(Json(&input.context))
    .bind(Json(&input.questions))
    .fetch_one(db)
    .await
}

/// Raises a stored question's attention item.
async fn ring_bell(
    db: &PgPool,
    input: AskQuestions,
    workspace: Option<(Uuid, String)>,
    row: AgentQuestion,
) -> sqlx::Result<AgentQuestion> {
    let workspace_id = workspace.as_ref().map(|(id, _)| *id);
    let from_yarvis = input.from == Asker::Yarvis;
    let (source, category, title, nav_target) = if from_yarvis {
        (
            AttentionSource::ChatAgent,
            AttentionCategory::General,
            "Yarvis".to_string(),
            // Names no session: it opens the chat tab on whatever thread it
            // has, which may not be the one that asked.
            Some(AttentionNavTarget::Chat { session_id: None }),
        )
    } else {
        (
            // `claude-hook` is what the hook route ingests; a coding agent's
            // question arrives over MCP instead, which `system` is for.
            AttentionSource::System,
            workspace_category(db, workspace_id).await?,
            workspace
                .map(|(_, name)| name)
                .unwrap_or_else(|| "Claude session".into()),
            question_nav_target(input.session_key.as_deref(), workspace_id),
        )
    };
    create_attention(
        db,
        NewAttention {
            session_key: input.session_key,
            workspace_id,
            body: Some(preview(&input.questions)),
            nav_target: nav_target.map(|t| t.to_value()),
            // A session's question items coalesce into one, so the dialog
            // lists that session's pending questions; a sessionless item is
            // found by this id.
            payload: Some(json!({ "questionId": row.id })),
            ..NewAttention::new(source, AttentionKind::Question, category, title)
        },
    )
    .await?;
    Ok(row)
}

pub async fn get_question(db: &PgPool, id: Uuid) -> sqlx::Result<Option<AgentQuestion>> {
    sqlx::query_as("SELECT * FROM agent_questions WHERE id = $1")
        .bind(id)
        .fetch_optional(db)
        .await
}

/// A session's pending questions, oldest first so the dialog asks them in
/// order.
pub async fn list_pending_questions(
    db: &PgPool,
    session_key: &str,
) -> sqlx::Result<Vec<AgentQuestion>> {
    sqlx::query_as(
        "SELECT * FROM agent_questions WHERE session_key = $1 AND status = 'pending'
         ORDER BY created_at",
    )
    .bind(session_key)
    .fetch_all(db)
    .await
}

/// The session keys with a call waiting on one of their questions. A question
/// asked without waiting doesn't count, since its session carries on.
pub async fn sessions_waiting_on_answer(
    db: &PgPool,
    state: &State,
) -> sqlx::Result<HashSet<String>> {
    let pending: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT id, session_key FROM agent_questions
         WHERE status = 'pending' AND session_key IS NOT NULL",
    )
    .fetch_all(db)
    .await?;
    Ok(pending
        .into_iter()
        .filter(|(id, _)| state.has_waiter(*id))
        .map(|(_, key)| key)
        .collect())
}

/// A session's most recent questions, whatever their status, newest first.
pub async fn list_recent_questions(
    db: &PgPool,
    session_key: &str,
    limit: i64,
) -> sqlx::Result<Vec<AgentQuestion>> {
    sqlx::query_as(
        "SELECT * FROM agent_questions WHERE session_key = $1
         ORDER BY created_at DESC LIMIT $2",
    )
    .bind(session_key)
    .bind(limit)
    .fetch_all(db)
    .await
}

#[derive(Debug, Clone)]
pub enum QuestionReply {
    Answered(Vec<QuestionAnswer>),
    Declined,
}

#[derive(Debug)]
pub enum ReplyError {
    NotFound,
    NotPending(String),
    Invalid(String),
    Db(sqlx::Error),
}

impl From<sqlx::Error> for ReplyError {
    fn from(e: sqlx::Error) -> Self {
        Self::Db(e)
    }
}

/// Checks answers against the questions they reply to: one per question,
/// picked labels must be offered ones, a single-select question takes at
/// most one, and every question gets either a pick or some text.
fn validate_answers(questions: &[QuestionItem], answers: &[QuestionAnswer]) -> Option<String> {
    if answers.len() != questions.len() {
        return Some(format!(
            "expected {} answers, got {}",
            questions.len(),
            answers.len()
        ));
    }
    for (i, (question, answer)) in questions.iter().zip(answers).enumerate() {
        let n = i + 1;
        let offered = |label: &str| question.options.iter().flatten().any(|o| o.label == label);
        if let Some(unknown) = answer.selected.iter().find(|l| !offered(l)) {
            return Some(format!(
                "question {n}: \"{unknown}\" is not one of its options"
            ));
        }
        if !question.multi_select.unwrap_or(false) && answer.selected.len() > 1 {
            return Some(format!("question {n} takes a single choice"));
        }
        if answer.selected.is_empty() && answer.text.as_deref().is_none_or(|t| t.trim().is_empty())
        {
            return Some(format!("question {n} has no answer"));
        }
    }
    None
}

/// Records the user's reply and wakes the waiting tool call. The update only
/// matches a pending row, so two surfaces answering at once can't both win.
pub async fn reply_to_question(
    db: &PgPool,
    state: &State,
    id: Uuid,
    reply: QuestionReply,
) -> Result<AgentQuestion, ReplyError> {
    let existing = get_question(db, id).await?.ok_or(ReplyError::NotFound)?;
    if existing.status != QuestionStatus::Pending {
        return Err(ReplyError::NotPending(format!(
            "question is already {}",
            existing.status.as_str()
        )));
    }
    let (status, answers) = match reply {
        QuestionReply::Answered(answers) => {
            if let Some(problem) = validate_answers(&existing.questions.0, &answers) {
                return Err(ReplyError::Invalid(problem));
            }
            (QuestionStatus::Answered, Some(Json(answers)))
        }
        QuestionReply::Declined => (QuestionStatus::Declined, None),
    };

    let row: AgentQuestion = sqlx::query_as(
        "UPDATE agent_questions SET status = $2, answers = $3, answered_at = now()
         WHERE id = $1 AND status = 'pending' RETURNING *",
    )
    .bind(id)
    .bind(status)
    .bind(answers)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| ReplyError::NotPending("question was already answered".into()))?;

    // The reply is stored, so the agent gets it even if the bell can't be
    // cleared.
    state.wake(id);
    if let Err(e) = resolve_attention_for(db, &row).await {
        tracing::error!("[questions] failed to clear the bell for {id}: {e}");
    }
    Ok(row)
}

/// Resolves the question's attention item once nothing else from its
/// session is waiting. The item is shared by all of a session's questions,
/// so answering the first of two leaves it up for the second.
async fn resolve_attention_for(db: &PgPool, row: &AgentQuestion) -> sqlx::Result<()> {
    // One statement, so a question asked between a "still waiting?" check
    // and the update can't have its bell cleared under it.
    match row.session_key.as_deref().filter(|k| !k.is_empty()) {
        Some(session_key) => {
            sqlx::query(
                "UPDATE attention_items
                 SET status = 'resolved', resolved_at = now(), updated_at = now()
                 WHERE kind = 'question' AND status = 'pending' AND session_key = $1
                   AND NOT EXISTS (SELECT 1 FROM agent_questions
                                   WHERE session_key = $1 AND status = 'pending')",
            )
            .bind(session_key)
            .execute(db)
            .await?;
        }
        None => {
            sqlx::query(
                "UPDATE attention_items
                 SET status = 'resolved', resolved_at = now(), updated_at = now()
                 WHERE kind = 'question' AND status = 'pending'
                   AND payload->>'questionId' = $1",
            )
            .bind(row.id.to_string())
            .execute(db)
            .await?;
        }
    }
    Ok(())
}

/// Waits up to `timeout` for a reply, then returns the row as it stands —
/// still pending if the user hasn't answered. Returns early when `cancel`
/// fires, so a dropped connection or a stopped turn doesn't hold the waiter.
pub async fn wait_for_reply(
    db: &PgPool,
    state: &State,
    id: Uuid,
    timeout: Duration,
    cancel: &CancellationToken,
) -> sqlx::Result<Option<AgentQuestion>> {
    // Registered and armed before the first read, so a reply landing between
    // the read and the wait still wakes it.
    let waiter = state.register(id);
    let notified = waiter.notify().notified();
    tokio::pin!(notified);
    notified.as_mut().enable();

    let current = get_question(db, id).await?;
    if current
        .as_ref()
        .is_none_or(|q| q.status != QuestionStatus::Pending)
        || cancel.is_cancelled()
    {
        return Ok(current);
    }
    tokio::select! {
        _ = notified => {}
        _ = tokio::time::sleep(timeout) => {}
        _ = cancel.cancelled() => {}
    }
    get_question(db, id).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::questions::contract::QuestionOption;

    fn question(options: &[&str], multi: bool) -> QuestionItem {
        QuestionItem {
            question: "Q?".into(),
            header: None,
            options: (!options.is_empty()).then(|| {
                options
                    .iter()
                    .map(|l| QuestionOption {
                        label: l.to_string(),
                        description: None,
                    })
                    .collect()
            }),
            multi_select: multi.then_some(true),
        }
    }

    fn answer(selected: &[&str], text: Option<&str>) -> QuestionAnswer {
        QuestionAnswer {
            selected: selected.iter().map(|s| s.to_string()).collect(),
            text: text.map(str::to_string),
        }
    }

    #[test]
    fn previews_the_first_question_and_counts_the_rest() {
        let long = QuestionItem {
            question: "x".repeat(150),
            ..question(&[], false)
        };
        let text = preview(&[long, question(&[], false)]);
        assert_eq!(text, format!("{}… (+1 more)", "x".repeat(140)));
    }

    #[test]
    fn checks_answers_against_their_questions() {
        let qs = [question(&["A", "B"], false), question(&[], false)];
        assert!(validate_answers(&qs, &[answer(&["A"], None), answer(&[], Some("t"))]).is_none());
        assert!(validate_answers(&qs, &[answer(&["A"], None)]).is_some());
        assert!(validate_answers(&qs, &[answer(&["C"], None), answer(&[], Some("t"))]).is_some());
        assert!(
            validate_answers(&qs, &[answer(&["A", "B"], None), answer(&[], Some("t"))]).is_some()
        );
        assert!(validate_answers(&qs, &[answer(&["A"], None), answer(&[], Some("  "))]).is_some());
        let multi = [question(&["A", "B"], true)];
        assert!(validate_answers(&multi, &[answer(&["A", "B"], None)]).is_none());
    }
}
