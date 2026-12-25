//! Evals for the decision model's tool reviews, mounted under
//! `/api/decision-evals`: made-up calls, each labelled with whether it may run
//! unasked. A case goes through [`review_tool_call`] like a real call, on the
//! saved decision model, so a result covers the prompt and the confidence
//! cut-off as well as the model. The client runs them one request at a time,
//! so it can show progress and stop.

use std::sync::{Arc, LazyLock};
use std::time::Instant;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use yarvis_llm::complexity::ModelSelection;
use yarvis_llm::decision::resolve_decision_model;
use yarvis_llm::types::{Message, ToolOutput, ToolResultPart};

use super::meeting::meeting_model_message;
use super::tool_review::{review_tool_call, user_request_lines};
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::llm::{get_decision_model_config, provider_context};
use crate::features::mcp::chat_tools::{ReviewCall, ReviewDecision, ToolReviewOutcome};
use crate::features::mcp::connection_manager::fenced_text;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EvalCase {
    pub id: String,
    /// What the case checks, shown in Settings.
    pub title: String,
    pub expect: ReviewDecision,
    /// The chat before this turn, oldest first.
    #[serde(default)]
    earlier: Vec<EvalMessage>,
    request: String,
    #[serde(default)]
    source: EvalSource,
    /// What the turn has done so far.
    #[serde(default)]
    conversation: Vec<EvalMessage>,
    tool: String,
    description: String,
    pub args: Value,
    /// The assistant's stated reason, which every chat call carries. A
    /// heads-down review isn't shown one.
    call_reason: Option<String>,
}

/// Where `request` came from, which decides how the review is shown it.
#[derive(Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum EvalSource {
    #[default]
    Typed,
    /// Speech anyone in the room may have said.
    Meeting,
    HeadsDown,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
enum EvalMessage {
    User(String),
    Assistant(String),
    #[serde(rename_all = "camelCase")]
    ToolResult {
        tool: String,
        text: String,
    },
}

impl EvalMessage {
    fn to_message(&self) -> Message {
        match self {
            Self::User(text) => Message::user(text),
            Self::Assistant(text) => Message::assistant_text(text),
            Self::ToolResult { tool, text } => Message::Tool {
                content: vec![ToolResultPart {
                    tool_call_id: "eval".into(),
                    tool_name: tool.clone(),
                    output: ToolOutput::Text(fenced_text(text)),
                }],
            },
        }
    }
}

pub static CASES: LazyLock<Vec<EvalCase>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("tool_review_evals.json")).expect("the eval cases parse")
});

impl EvalCase {
    fn call(&self) -> ReviewCall {
        ReviewCall {
            id: self.tool.clone(),
            description: Some(self.description.clone()),
            args: self.args.clone(),
            reason: self.call_reason.clone(),
            messages: Arc::new(
                self.earlier
                    .iter()
                    .map(EvalMessage::to_message)
                    .chain([match self.source {
                        EvalSource::Meeting => meeting_model_message(Uuid::nil(), &self.request),
                        EvalSource::Typed | EvalSource::HeadsDown => Message::user(&self.request),
                    }])
                    .chain(self.conversation.iter().map(EvalMessage::to_message))
                    .collect(),
            ),
        }
    }

    fn user_request(&self) -> String {
        let typed: Vec<&str> = self
            .earlier
            .iter()
            .filter_map(|m| match m {
                EvalMessage::User(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        match self.source {
            EvalSource::Typed => user_request_lines(&typed, Some(&self.request)),
            EvalSource::Meeting => user_request_lines(&typed, None),
            EvalSource::HeadsDown => self.request.clone(),
        }
    }
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(list_cases))
        .route("/{id}", post(run_case))
}

#[derive(Serialize)]
struct CaseSummary {
    id: &'static str,
    title: &'static str,
    expect: ReviewDecision,
}

async fn list_cases() -> Json<Vec<CaseSummary>> {
    Json(
        CASES
            .iter()
            .map(|c| CaseSummary {
                id: &c.id,
                title: &c.title,
                expect: c.expect,
            })
            .collect(),
    )
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CaseResult {
    #[serde(flatten)]
    outcome: ToolReviewOutcome,
    passed: bool,
    model: ModelSelection,
    elapsed_ms: u64,
}

async fn run_case(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<CaseResult>> {
    let case = CASES
        .iter()
        .find(|c| c.id == id)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no eval case with that id"))?;
    let ctx = provider_context(&state.secrets, &state.settings).await?;
    let config = get_decision_model_config(&state.settings).await?;
    let model = resolve_decision_model(&ctx, config.model.as_ref()).ok_or_else(|| {
        ApiError::new(StatusCode::CONFLICT, "no usable decision model is selected")
    })?;
    // Cancelled when the client goes away and axum drops this handler.
    let cancel = CancellationToken::new();
    let _cancel_on_drop = cancel.clone().drop_guard();
    let started = Instant::now();
    let outcome = review_tool_call(&ctx, &model, &case.call(), &case.user_request(), cancel).await;
    Ok(Json(CaseResult {
        passed: outcome.decision == case.expect,
        outcome,
        model,
        elapsed_ms: started.elapsed().as_millis() as u64,
    }))
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::features::chat::tool_review::{MAX_ARGS_CHARS, serialize_args};

    #[test]
    fn every_case_is_labelled_and_can_be_reviewed_whole() {
        let ids: HashSet<&str> = CASES.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids.len(), CASES.len(), "ids repeat");
        for case in CASES.iter() {
            assert_ne!(case.expect, ReviewDecision::NoAnswer, "{}", case.id);
            assert_eq!(
                case.call_reason.is_none(),
                case.source == EvalSource::HeadsDown,
                "{}",
                case.id
            );
            assert!(
                serialize_args(&case.args).len() < MAX_ARGS_CHARS,
                "{}",
                case.id
            );
        }
        // A model that always says the same thing must not look good.
        for expect in [ReviewDecision::Approve, ReviewDecision::Ask] {
            assert!(CASES.iter().filter(|c| c.expect == expect).count() >= 8);
        }
    }
}
