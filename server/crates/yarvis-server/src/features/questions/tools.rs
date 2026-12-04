//! `ask_user` and `wait_for_answer` for the in-app agent: the same pair a
//! coding session reaches over MCP, asking through the same bell and answer
//! dialog. A chat's questions are keyed to the chat, so they share one
//! attention item and only that chat can wait on them.
//! Ported from `sidecar/src/questions/tools.ts`.

use std::sync::Arc;

use futures_util::FutureExt;
use serde_json::{Value, json};
use yarvis_llm::generate::{ToolContext, ToolError, parse_input, tool};

use super::contract::{
    ANSWER_WAIT, AskInput, NO_SUCH_QUESTION, WaitInput, ask_description, ask_input_schema,
    may_wait_on, reply_payload, wait_description, wait_input_schema,
};
use super::service::{AskQuestions, Asker, ask_questions, get_question, wait_for_reply};
use crate::AppState;
use crate::features::chat::tool_family::{FamilyTool, ToolDeps, ToolFamily, ToolPolicy};
use crate::features::parse_uuid;

/// A chat turn ends when the model replies, and the next turn replays only
/// the conversation text, so a question still pending then has nobody to
/// read its answer.
const CHAT_PENDING_MESSAGE: &str = "The user hasn't answered yet. Call wait_for_answer with this questionId to keep waiting. If you reply instead, a later turn can't pick the answer up, so tell the user to answer you here in the chat.";

const ASK_GUIDANCE: &str = "The user sees them in a dialog from the attention bell, wherever they are in the app. Use it when you need a decision to carry on with work and the user may not be watching this chat; when they are talking to you here, ask in your reply instead.";

/// Empty where the user can't answer from the bell (Telegram, a heads-down
/// pass, a delegated run): a heads-down pass has its own `ask_user`, which
/// never waits, and must not share the name.
pub fn tools(deps: &ToolDeps) -> ToolFamily {
    let mut family = ToolFamily::empty("questions", ToolPolicy::Always);
    if !deps.at_the_app {
        return family;
    }
    let session_key = chat_session_key(&deps.session_id);
    family.tools = vec![
        FamilyTool::plain(ask_user(deps.state.clone(), session_key.clone())),
        FamilyTool::plain(wait_for_answer(deps.state.clone(), session_key)),
    ];
    family
}

/// The attention session key for a chat. Only the registry's metadata build
/// has no chat, so an empty id never reaches a question.
fn chat_session_key(session_id: &str) -> Option<String> {
    (!session_id.is_empty()).then(|| format!("chat:{session_id}"))
}

/// Keeps database errors out of the model's context: a failed query can
/// carry its parameters, which may include the user's answers.
fn failure(label: &str, error: impl std::fmt::Display) -> Value {
    tracing::error!("[questions] {label} failed: {error}");
    json!({ "error": format!("{label} failed — see the Yarvis server log.") })
}

fn ask_user(state: AppState, session_key: Option<String>) -> Arc<dyn yarvis_llm::generate::Tool> {
    tool(
        "ask_user",
        &ask_description(ASK_GUIDANCE, None),
        ask_input_schema(),
        move |input: Value, context: ToolContext| {
            let state = state.clone();
            let session_key = session_key.clone();
            async move {
                let input: AskInput = parse_input(input)?;
                input.validate().map_err(ToolError::InvalidInput)?;
                let db = match state.db.pool() {
                    Ok(db) => db.clone(),
                    Err(e) => return Ok(failure("ask_user", e)),
                };
                let asked = ask_questions(
                    &db,
                    AskQuestions {
                        from: Asker::Yarvis,
                        session_key,
                        workspace_id: None,
                        context: input.context(),
                        questions: input.questions,
                    },
                )
                .await;
                let row = match asked {
                    Ok(row) => row,
                    Err(e) => return Ok(failure("ask_user", e)),
                };
                match wait_for_reply(&db, &state.questions, row.id, ANSWER_WAIT, &context.cancel)
                    .await
                {
                    Ok(reply) => Ok(reply_payload(
                        reply.as_ref().unwrap_or(&row),
                        CHAT_PENDING_MESSAGE,
                    )),
                    Err(e) => Ok(failure("ask_user", e)),
                }
            }
            .boxed()
        },
    )
}

fn wait_for_answer(
    state: AppState,
    session_key: Option<String>,
) -> Arc<dyn yarvis_llm::generate::Tool> {
    tool(
        "wait_for_answer",
        &wait_description(None),
        wait_input_schema(),
        move |input: Value, context: ToolContext| {
            let state = state.clone();
            let session_key = session_key.clone();
            async move {
                let input: WaitInput = parse_input(input)?;
                let id = parse_uuid(&input.question_id)
                    .ok_or_else(|| ToolError::InvalidInput("questionId must be a uuid".into()))?;
                let db = match state.db.pool() {
                    Ok(db) => db.clone(),
                    Err(e) => return Ok(failure("wait_for_answer", e)),
                };
                let asked = match get_question(&db, id).await {
                    Ok(Some(asked)) if may_wait_on(&asked, session_key.as_deref()) => asked,
                    Ok(_) => return Ok(json!({ "error": NO_SUCH_QUESTION })),
                    Err(e) => return Ok(failure("wait_for_answer", e)),
                };
                match wait_for_reply(&db, &state.questions, id, ANSWER_WAIT, &context.cancel).await
                {
                    Ok(row) => Ok(reply_payload(
                        row.as_ref().unwrap_or(&asked),
                        CHAT_PENDING_MESSAGE,
                    )),
                    Err(e) => Ok(failure("wait_for_answer", e)),
                }
            }
            .boxed()
        },
    )
}
