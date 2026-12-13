//! What the factory asks of the user and how their answers reach the builder.
//! Every open request is a Build item in the bell. Its title is the app's;
//! the session's words stay in the body.

use sqlx::PgPool;
use uuid::Uuid;

use super::engine::tick_soon;
use super::steps::{
    FactoryRequest, MAX_ANSWER_CHARS, RequestKind, RequestOption, get_request, get_step,
    record_answer, request_dedupe_key, resume_step,
};
use super::store::{cancel_run, clear_request_bells, record_event};
use crate::AppState;
use crate::features::attention::nav_target::AttentionNavTarget;
use crate::features::attention::raise::{RaisableKind, RaiseAttention, raise_attention};
use crate::features::attention::service::AttentionCategory;
use crate::features::channel::send::channel_messaging_enabled;
use crate::features::workspaces::claude_session::{
    AgentWorkspace, SendToAgentOptions, agent_tab_pids, send_session_instruction,
    send_to_workspace_agent_with, stop_claude_session,
};
use crate::features::workspaces::service::get_workspace;
use crate::features::workspaces::service::session_side::settings_view;

/// An escalation's options. The first resumes the builder; the second ends
/// the run the way Cancel does.
pub const CONTINUE_OPTION: &str = "Remind and continue";
pub const FAIL_OPTION: &str = "Fail the run";

pub fn escalation_options() -> Vec<RequestOption> {
    vec![
        RequestOption {
            label: CONTINUE_OPTION.into(),
            recommended: true,
        },
        RequestOption {
            label: FAIL_OPTION.into(),
            recommended: false,
        },
    ]
}

/// The ticket a request is about, as titles name it.
pub fn ticket_label(owner: &str, repo: &str, number: i32) -> String {
    format!("{owner}/{repo}#{number}")
}

/// Raises the bell item for an open request.
pub async fn raise_request_bell(db: &PgPool, request: &FactoryRequest) -> sqlx::Result<()> {
    raise_attention(
        db,
        RaiseAttention {
            body: request.body.clone(),
            nav_target: Some(AttentionNavTarget::Factory {
                run_id: request.run_id.to_string(),
            }),
            dedupe_key: Some(request_dedupe_key(request.id)),
            ..RaiseAttention::new(
                AttentionCategory::Build,
                RaisableKind::Action,
                request.title.clone(),
            )
        },
    )
    .await?;
    Ok(())
}

/// Raises the bell for a request just filed. Logged rather than returned:
/// the request is stored and shows on the Factory page either way.
pub async fn ring_for(db: &PgPool, request_id: Uuid) {
    let raised = match get_request(db, request_id).await {
        Ok(Some(request)) => raise_request_bell(db, &request).await,
        Ok(None) => Ok(()),
        Err(e) => Err(e),
    };
    if let Err(e) = raised {
        tracing::warn!("[factory] couldn't raise the bell for request {request_id}: {e}");
    }
}

/// Gives app-written text to a build's agent session. True when it was
/// delivered. The text always comes from the app or the user, never from a
/// model, so it goes through the same core guards as any other send.
pub async fn send_to_builder(state: &AppState, workspace_id: Uuid, text: &str) -> bool {
    let Ok(db) = state.db.pool() else {
        return false;
    };
    let workspace = match get_workspace(db, workspace_id).await {
        Ok(Some(workspace)) => workspace,
        Ok(None) => return false,
        Err(e) => {
            tracing::warn!("[factory] couldn't read workspace {workspace_id}: {e}");
            return false;
        }
    };
    let agent_pids = agent_tab_pids(db, workspace_id).await.unwrap_or_default();
    let settings = settings_view(&workspace);
    let channel = channel_messaging_enabled(state).then_some(&state.channel);
    let sent = send_to_workspace_agent_with(
        Some(db),
        channel,
        AgentWorkspace {
            settings: &settings,
            name: &workspace.name,
        },
        text,
        SendToAgentOptions {
            agent_pids: &agent_pids,
            typed_only: false,
            event_source: "factory",
            event_payload: serde_json::Map::new(),
        },
        |pids| async move { send_session_instruction(state, workspace_id, text, &pids).await },
    )
    .await;
    sent.delivered()
}

#[derive(Debug)]
pub enum AnswerError {
    NotFound,
    /// Already answered or cancelled.
    Closed,
    Invalid(String),
    Db(sqlx::Error),
}

impl From<sqlx::Error> for AnswerError {
    fn from(e: sqlx::Error) -> Self {
        Self::Db(e)
    }
}

/// What answering did.
#[derive(Debug, PartialEq, Eq)]
pub enum Answered {
    /// The builder was given the answer. False when its session couldn't be
    /// reached; the step runs again anyway and the time limit covers it.
    Resumed { delivered: bool },
    /// The user chose to fail the run.
    Cancelled,
}

/// The user's answer to a request: an option label, free text, or both.
pub struct Answer {
    pub choice: Option<String>,
    pub text: Option<String>,
}

/// Records the user's answer and unblocks what the request held up.
pub async fn answer_request(
    state: &AppState,
    id: Uuid,
    answer: Answer,
) -> Result<Answered, AnswerError> {
    let db = state
        .db
        .pool()
        .map_err(|e| AnswerError::Invalid(e.to_string()))?;
    let request = get_request(db, id).await?.ok_or(AnswerError::NotFound)?;
    if request.status != "open" {
        return Err(AnswerError::Closed);
    }
    let text = answer
        .text
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty());
    if text.is_some_and(|t| t.chars().count() > MAX_ANSWER_CHARS) {
        return Err(AnswerError::Invalid(format!(
            "an answer is at most {MAX_ANSWER_CHARS} characters"
        )));
    }
    let choice = answer.choice.as_deref();
    if let Some(choice) = choice
        && !request.options.0.iter().any(|o| o.label == choice)
    {
        return Err(AnswerError::Invalid(format!(
            "\"{choice}\" isn't one of this request's options"
        )));
    }
    let kind = if request.kind == RequestKind::Escalation.as_str() {
        RequestKind::Escalation
    } else {
        RequestKind::Question
    };
    if kind == RequestKind::Question && choice.is_none() && text.is_none() {
        return Err(AnswerError::Invalid(
            "pick an option or write an answer".into(),
        ));
    }
    if kind == RequestKind::Escalation && choice.is_none() {
        return Err(AnswerError::Invalid(format!(
            "choose \"{CONTINUE_OPTION}\" or \"{FAIL_OPTION}\""
        )));
    }

    if kind == RequestKind::Escalation && choice == Some(FAIL_OPTION) {
        let mut tx = db.begin().await?;
        if !record_answer(&mut tx, id, text, choice).await? {
            return Err(AnswerError::Closed);
        }
        tx.commit().await?;
        clear_request_bells(db, &[id]).await;
        // Ended as Cancel ends a run, so its session doesn't carry on.
        if let Some(cancelled) = cancel_run(db, request.run_id).await?
            && let Some(workspace_id) = cancelled.workspace_id
            && let Err(e) = stop_claude_session(state, workspace_id).await
        {
            tracing::warn!("[factory] couldn't stop the failed build's session: {e}");
        }
        tick_soon(state);
        return Ok(Answered::Cancelled);
    }

    let mut tx = db.begin().await?;
    if !record_answer(&mut tx, id, text, choice).await? {
        return Err(AnswerError::Closed);
    }
    let step = match request.step_id {
        Some(step_id) => get_step(db, step_id).await?,
        None => None,
    };
    // A session that asked but hasn't ended its turn yet is still running,
    // and gets the answer all the same.
    let resumed = match &step {
        Some(step) if step.status == "running" => true,
        Some(step) => resume_step(&mut tx, step.id).await?,
        None => false,
    };
    tx.commit().await?;
    clear_request_bells(db, &[id]).await;

    let workspace_id = step.as_ref().and_then(|s| s.workspace_id);
    let delivered = match (resumed, workspace_id) {
        (true, Some(workspace_id)) => {
            let message = resume_message(kind, choice, text);
            let delivered = send_to_builder(state, workspace_id, &message).await;
            let detail = if delivered {
                "delivered"
            } else {
                "not delivered"
            };
            if let Err(e) = record_event(db, request.run_id, "answer_sent", Some(detail)).await {
                tracing::warn!("[factory] couldn't record the answer's delivery: {e}");
            }
            delivered
        }
        _ => false,
    };
    Ok(Answered::Resumed { delivered })
}

/// What the builder is told when the user answers. The lead-in is the app's;
/// the answer is the user's own text, so it isn't fenced.
fn resume_message(kind: RequestKind, choice: Option<&str>, text: Option<&str>) -> String {
    let mut message = match kind {
        RequestKind::Question => "The user answered your question in Yarvis.".to_string(),
        RequestKind::Escalation => {
            "The user looked at this build in Yarvis and wants you to carry on.".to_string()
        }
    };
    if kind == RequestKind::Question
        && let Some(choice) = choice
    {
        message.push_str(&format!(" They chose: {choice}."));
    }
    if let Some(text) = text {
        message.push_str(&format!(" They wrote: {text}"));
    }
    message.push_str(
        " Carry on with the build. When it is finished, or you need the user again, report with factory_complete_step.",
    );
    message
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_question_answer_carries_the_choice_and_the_text() {
        let message = resume_message(
            RequestKind::Question,
            Some("Use Postgres"),
            Some("and keep the old table"),
        );
        assert!(message.starts_with("The user answered your question in Yarvis."));
        assert!(message.contains("They chose: Use Postgres."));
        assert!(message.contains("They wrote: and keep the old table"));
        assert!(message.contains("factory_complete_step"));
    }

    #[test]
    fn an_escalation_answer_names_no_option() {
        let message = resume_message(RequestKind::Escalation, Some(CONTINUE_OPTION), None);
        assert!(!message.contains(CONTINUE_OPTION));
        assert!(message.contains("carry on"));
    }
}
