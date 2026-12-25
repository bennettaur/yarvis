//! Gemini's Decisions API (<https://aistudio.google.com/docs/decisions-api>),
//! which answers typed questions about a shared input instead of generating
//! text. Only the Gemini Decision models serve it, and they serve nothing else.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::error::LlmError;
use crate::guarded::post_same_origin;
use crate::http::{HttpClient, json_body, read_json};
use crate::system_one::{NoulQuestion, NoulResponse, SystemOneRequest};

/// Whether a Gemini model answers decision questions only. Google lists the
/// models by id, and nothing else in the API tells them apart.
pub fn is_gemini_decision_model(model_id: &str) -> bool {
    model_id.starts_with("gemini-decision-")
}

#[derive(Serialize)]
struct Body<'a> {
    model: &'a str,
    input: &'a str,
    questions: BTreeMap<String, Question<'a>>,
}

#[derive(Serialize)]
#[serde(tag = "type", rename = "noul")]
struct Question<'a> {
    instructions: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    criteria: Option<Criteria<'a>>,
}

#[derive(Serialize)]
struct Criteria<'a> {
    true_description: &'a str,
    false_description: &'a str,
}

impl<'a> From<&'a NoulQuestion> for Question<'a> {
    fn from(question: &'a NoulQuestion) -> Self {
        Self {
            instructions: &question.instructions,
            criteria: question.criteria.as_ref().map(|c| Criteria {
                true_description: &c.yes,
                false_description: &c.no,
            }),
        }
    }
}

/// The key a question is sent under. A question's own name can hold a `.`,
/// which the API refuses, and the model never sees the key.
fn question_key(index: usize) -> String {
    format!("q{index}")
}

/// Asks every question in one call and returns each one's probability of
/// yes, by name. Errors on a non-2xx status (a safety block is a 400), a
/// reply of another shape, or a missing answer.
pub async fn gemini_decisions_ask(
    http: &HttpClient,
    request: SystemOneRequest<'_>,
) -> Result<BTreeMap<String, f64>, LlmError> {
    let body = json_body(&Body {
        model: &request.target.model,
        input: request.state,
        questions: request
            .questions
            .values()
            .enumerate()
            .map(|(i, question)| (question_key(i), question.into()))
            .collect(),
    })?;
    let url = &request.target.url;
    let response = post_same_origin(
        http,
        url,
        &request.target.headers,
        body,
        request.timeout,
        request.cancel,
    )
    .await?;
    let parsed: NoulResponse = read_json(response, url, request.cancel).await?;
    parsed.probabilities(
        "Gemini",
        request
            .questions
            .keys()
            .enumerate()
            .map(|(i, name)| (name, question_key(i))),
    )
}
