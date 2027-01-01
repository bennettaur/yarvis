//! The System One API (spec: <https://docs.ollama.com/api/systemone>), which
//! answers typed questions about a shared state instead of generating text.

use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::error::LlmError;
use crate::guarded::post_same_origin;
use crate::http::{HttpClient, json_body, read_json};
use crate::registry::DirectTarget;

/// A yes/no question (the API calls it `noul`), answered with the probability
/// of yes. `criteria` says what each answer means, so the model doesn't guess.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename = "noul")]
pub struct NoulQuestion {
    pub instructions: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub criteria: Option<NoulCriteria>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NoulCriteria {
    #[serde(rename = "true")]
    pub yes: String,
    #[serde(rename = "false")]
    pub no: String,
}

/// Yes/no questions about one shared text. Gemini's Decisions API takes the
/// same request.
pub struct SystemOneRequest<'a> {
    pub target: &'a DirectTarget,
    /// The context every question is asked about.
    pub state: &'a str,
    /// Keyed by name: letters, digits, `_`, `.` or `-`.
    pub questions: &'a BTreeMap<String, NoulQuestion>,
    pub timeout: Duration,
    pub cancel: &'a CancellationToken,
}

#[derive(Serialize)]
struct Body<'a> {
    model: &'a str,
    state: &'a str,
    questions: &'a BTreeMap<String, NoulQuestion>,
}

/// The answers to a set of yes/no questions, in the shape System One and
/// Gemini's Decisions API share.
#[derive(Deserialize)]
pub(crate) struct NoulResponse {
    answers: HashMap<String, Answer>,
}

#[derive(Deserialize)]
struct Answer {
    noul: f64,
}

impl NoulResponse {
    /// Each question's probability of yes, by name. `questions` pairs a
    /// question's name with the key it was sent under. Errors on a missing
    /// answer or a probability outside 0..1, naming `api`.
    pub(crate) fn probabilities<'a>(
        mut self,
        api: &str,
        questions: impl Iterator<Item = (&'a String, String)>,
    ) -> Result<BTreeMap<String, f64>, LlmError> {
        questions
            .map(|(name, key)| {
                let answer = self.answers.remove(&key).ok_or_else(|| {
                    LlmError::invalid_response(format!("{api} returned no answer for {name}"))
                })?;
                if !(0.0..=1.0).contains(&answer.noul) {
                    return Err(LlmError::invalid_response(format!(
                        "{api} returned a probability outside 0..1 for {name}"
                    )));
                }
                Ok((name.clone(), answer.noul))
            })
            .collect()
    }
}

/// Asks every question in one call and returns each one's probability of
/// yes, by name. Errors on a non-2xx status, a reply that is not System One's
/// shape, or a missing answer.
pub async fn system_one_ask(
    http: &HttpClient,
    request: SystemOneRequest<'_>,
) -> Result<BTreeMap<String, f64>, LlmError> {
    let body = json_body(&Body {
        model: &request.target.model,
        state: request.state,
        questions: request.questions,
    })?;
    let url = &request.target.url;
    let scrub = |e| request.target.saved_values().scrub_error(e);
    let response = post_same_origin(
        http,
        url,
        &request.target.headers,
        body,
        request.timeout,
        request.cancel,
    )
    .await
    .map_err(scrub)?;
    let parsed: NoulResponse = read_json(response, url, request.cancel)
        .await
        .map_err(scrub)?;
    parsed.probabilities(
        "System One",
        request.questions.keys().map(|name| (name, name.clone())),
    )
}
