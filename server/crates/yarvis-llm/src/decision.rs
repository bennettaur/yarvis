//! The decision model: one model, tagged `decision` in the catalogue, that
//! answers structured judgements for the rest of the app, such as yes/no
//! reviews and the picks decision specialists make. Its selection and the
//! features that use it are one object under the `decisionModel` settings
//! key; reading and writing it is the caller's.

use std::collections::BTreeMap;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::catalog::ModelCapability;
use crate::complexity::{ModelSelection, present};
use crate::error::{LlmError, TransportKind};
use crate::gemini_decisions::gemini_decisions_ask;
use crate::generate::{GenerateOptions, generate_text};
use crate::ollama::{OllamaChatRequest, OllamaMessage, OllamaOptions, ollama_chat};
use crate::registry::{
    ProviderContext, available_providers, gemini_decisions_target_for, resolve_model_with_ollama,
    saved_values_for, system_one_target_for,
};
use crate::system_one::{NoulQuestion, SystemOneRequest, system_one_ask};
use crate::types::{JsonSchemaFormat, Message};

/// How far a use of the decision model goes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DecisionMode {
    #[default]
    Off,
    /// Asks and shows or records the answer, but does nothing with it.
    Trial,
    On,
}

/// The mode of a use that can only be tried. It has no `On`, so a save that
/// asks for one is refused.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TrialMode {
    #[default]
    Off,
    /// Asks and records the answer, but does nothing with it.
    Trial,
}

/// Reads a mode saved while the setting was a checkbox: `true` is `On`.
fn mode_or_flag<'de, D: Deserializer<'de>>(deserializer: D) -> Result<DecisionMode, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Saved {
        Mode(DecisionMode),
        Flag(bool),
    }
    Ok(match Saved::deserialize(deserializer)? {
        Saved::Mode(mode) => mode,
        Saved::Flag(true) => DecisionMode::On,
        Saved::Flag(false) => DecisionMode::Off,
    })
}

fn some_mode_or_flag<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<DecisionMode>, D::Error> {
    mode_or_flag(deserializer).map(Some)
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DecisionModelConfig {
    pub model: Option<ModelSelection>,
    /// Let the decision model approve an MCP tool call before the user is
    /// asked. On trial or on, its verdict is shown with every approval in chat.
    #[serde(deserialize_with = "mode_or_flag")]
    pub auto_approve_tools: DecisionMode,
    /// Let it approve an MCP tool call a heads-down pass would otherwise queue
    /// for the user, when the user has approved that tool in related
    /// situations before. Separate from `auto_approve_tools`: nobody is
    /// watching a pass. On trial or on, its verdict is shown with every
    /// approval a pass queues.
    #[serde(deserialize_with = "mode_or_flag")]
    pub auto_approve_heads_down: DecisionMode,
    /// Let it pick the complexity tier for a delegated run whose specialist
    /// names no model or tier of its own.
    pub route_complexity: bool,
    /// Let it pick the specialist for a delegation that names none.
    pub pick_specialists: bool,
    /// Let it decide that a new attention item needs no notification.
    pub triage_attention: DecisionMode,
    /// Let it save a fact the assistant missed, and replace a stored memory
    /// that a new one makes out of date.
    pub decide_memory: DecisionMode,
    /// Ask it about each place a verification report's malicious-intent check
    /// was told to look at, and record its answer beside the check's.
    pub review_triage: TrialMode,
    /// Let it say whether a web page the assistant fetched looks malicious or
    /// like a prompt injection. Its answer can only add a warning.
    pub check_web_pages: bool,
}

/// A partial save. `model: null` clears the selection; a field left out
/// keeps its stored value.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DecisionModelConfigPatch {
    #[serde(default, deserialize_with = "present")]
    pub model: Option<Option<ModelSelection>>,
    #[serde(default, deserialize_with = "some_mode_or_flag")]
    pub auto_approve_tools: Option<DecisionMode>,
    #[serde(default, deserialize_with = "some_mode_or_flag")]
    pub auto_approve_heads_down: Option<DecisionMode>,
    pub route_complexity: Option<bool>,
    pub pick_specialists: Option<bool>,
    pub triage_attention: Option<DecisionMode>,
    pub decide_memory: Option<DecisionMode>,
    pub review_triage: Option<TrialMode>,
    pub check_web_pages: Option<bool>,
}

impl DecisionModelConfig {
    pub fn apply(mut self, patch: DecisionModelConfigPatch) -> Self {
        if let Some(model) = patch.model {
            self.model = model;
        }
        let flags = [
            (&mut self.route_complexity, patch.route_complexity),
            (&mut self.pick_specialists, patch.pick_specialists),
            (&mut self.check_web_pages, patch.check_web_pages),
        ];
        for (field, value) in flags {
            if let Some(value) = value {
                *field = value;
            }
        }
        let modes = [
            (&mut self.auto_approve_tools, patch.auto_approve_tools),
            (
                &mut self.auto_approve_heads_down,
                patch.auto_approve_heads_down,
            ),
            (&mut self.triage_attention, patch.triage_attention),
            (&mut self.decide_memory, patch.decide_memory),
        ];
        for (field, value) in modes {
            if let Some(value) = value {
                *field = value;
            }
        }
        if let Some(mode) = patch.review_triage {
            self.review_triage = mode;
        }
        self
    }
}

/// How long a call may take when its caller names no limit. Long enough for a
/// small local model to load and answer, short enough that a stuck one falls
/// back to the user's prompt before they wonder what happened.
pub const DECISION_TIMEOUT: Duration = Duration::from_secs(20);

/// Ollama's context window for a decision call. Its default can be smaller
/// than a review prompt, and Ollama drops the overflow from the front without
/// an error, which is where the instructions sit.
pub const OLLAMA_NUM_CTX: u32 = 8192;

/// A verdict is a few booleans and a sentence; anything longer is a model
/// looping.
pub const OLLAMA_NUM_PREDICT: u32 = 256;

/// The saved decision model, or `None` when none is saved or it is no longer
/// a usable `decision` model: untagged in the catalogue, or its provider lost
/// its key. A safety check has to run on the model the user chose for the job.
pub fn resolve_decision_model(
    ctx: &ProviderContext,
    selection: Option<&ModelSelection>,
) -> Option<ModelSelection> {
    let selection = selection?;
    let usable = available_providers(ctx, Some(ModelCapability::Decision))
        .iter()
        .find(|p| p.id == selection.provider)
        .is_some_and(|p| p.available && p.models.iter().any(|m| m.id == selection.model));
    usable.then(|| selection.clone())
}

/// Maps each question's probability of yes, by name, to the answer.
pub type ToAnswer<T> = dyn Fn(&BTreeMap<String, f64>) -> T + Send + Sync;

/// The same judgement as yes/no questions, for a System One or Gemini
/// Decision model, which can't answer to a schema.
pub struct SystemOneDecision<T> {
    pub questions: BTreeMap<String, NoulQuestion>,
    pub to_answer: Box<ToAnswer<T>>,
}

pub struct DecisionRequest<'a, T> {
    pub system: &'a str,
    pub prompt: &'a str,
    /// The JSON schema of `T`, sent to the model to hold its answer to.
    pub schema: &'a Value,
    /// A request without this fails on a System One or Gemini Decision model.
    pub system_one: Option<SystemOneDecision<T>>,
    /// The most tokens an Ollama model may reply with. Defaults to a
    /// verdict's worth; a caller whose answer carries free text and URLs
    /// needs more, or the JSON is cut off mid-answer.
    pub ollama_max_tokens: Option<u32>,
    /// How often a call through a [`crate::model::LanguageModel`] is retried
    /// on a passing failure. `None` is the usual number. Ollama, System One
    /// and Gemini Decision calls are never retried.
    pub max_retries: Option<u32>,
    /// Defaults to [`DECISION_TIMEOUT`]; a caller with nobody waiting on the
    /// answer can give a slow model longer.
    pub timeout: Option<Duration>,
    /// Cancels the call along with the turn it serves.
    pub cancel: CancellationToken,
}

/// Asks the decision model for an answer of type `T`. Errors on any failure,
/// including an answer that doesn't fit `T`, so the caller decides what a
/// missing answer means.
pub async fn decide<T: DeserializeOwned>(
    ctx: &ProviderContext,
    selection: &ModelSelection,
    request: DecisionRequest<'_, T>,
) -> Result<T, LlmError> {
    let cancel = request.cancel.clone();
    let timeout = request.timeout.unwrap_or(DECISION_TIMEOUT);
    // Dropping the call at the deadline drops its request with it.
    tokio::time::timeout(
        timeout,
        decide_inner(ctx, selection, request, timeout, &cancel),
    )
    .await
    .unwrap_or_else(|_| {
        Err(LlmError::Transport {
            message: format!(
                "the decision model gave no answer within {}s",
                timeout.as_secs()
            ),
            kind: TransportKind::Timeout,
            url: None,
        })
    })
}

async fn decide_inner<T: DeserializeOwned>(
    ctx: &ProviderContext,
    selection: &ModelSelection,
    request: DecisionRequest<'_, T>,
    timeout: Duration,
    cancel: &CancellationToken,
) -> Result<T, LlmError> {
    let system_one_target = system_one_target_for(ctx, &selection.provider, &selection.model);
    let gemini_target = gemini_decisions_target_for(ctx, &selection.provider, &selection.model);
    if let Some(target) = gemini_target.as_ref().or(system_one_target.as_ref()) {
        let Some(decision) = request.system_one else {
            return Err(LlmError::Config(
                "this decision can't be asked of a System One or Gemini Decision model".into(),
            ));
        };
        let ask = SystemOneRequest {
            target,
            state: request.prompt,
            questions: &decision.questions,
            timeout,
            cancel,
        };
        let probabilities = if gemini_target.is_some() {
            gemini_decisions_ask(&ctx.http, ask).await?
        } else {
            system_one_ask(&ctx.http, ask).await?
        };
        return Ok((decision.to_answer)(&probabilities));
    }

    // A parse error can quote an answer that repeats the saved values.
    let parse = |text: &str| {
        parse_answer(text).map_err(|e| saved_values_for(ctx, &selection.provider).scrub_error(e))
    };
    let resolved =
        resolve_model_with_ollama(ctx, &selection.provider, &selection.model, selection.effort)?;
    // Ollama's native API holds the answer to the schema, where its
    // OpenAI-compatible endpoint only promises JSON. The native API takes no
    // effort level, so a saved one is dropped.
    if let Some(target) = resolved.ollama {
        let reply = ollama_chat(
            &ctx.http,
            OllamaChatRequest {
                target: &target,
                messages: &[
                    OllamaMessage::new("system", request.system),
                    OllamaMessage::new("user", request.prompt),
                ],
                format: request.schema,
                // A judgement should come out the same way twice.
                options: OllamaOptions {
                    num_ctx: OLLAMA_NUM_CTX,
                    num_predict: request.ollama_max_tokens.unwrap_or(OLLAMA_NUM_PREDICT),
                    temperature: Some(0.0),
                },
                timeout,
                cancel,
            },
        )
        .await?;
        return parse(&reply.content);
    }

    let mut options = GenerateOptions::new(resolved.model);
    options.system = Some(request.system.to_string());
    options.messages = vec![Message::user(request.prompt)];
    options.response_format = Some(JsonSchemaFormat {
        name: "decision".into(),
        schema: request.schema.clone(),
    });
    options.cancel = cancel.clone();
    if let Some(max_retries) = request.max_retries {
        options.max_retries = max_retries;
    }
    let result = generate_text(options).await?;
    parse(&result.text)
}

/// The answer as `T`. A model asked for JSON sometimes wraps it in a markdown
/// fence anyway, so one fence is unwrapped; serde still checks the shape.
fn parse_answer<T: DeserializeOwned>(text: &str) -> Result<T, LlmError> {
    serde_json::from_str(without_fence(text.trim())).map_err(|e| {
        LlmError::invalid_response(format!("the decision model's answer didn't fit: {e}"))
    })
}

/// The inside of a ```` ```json ```` (or bare ```` ``` ````) fence around the
/// whole text, or the text unchanged.
fn without_fence(text: &str) -> &str {
    let Some(rest) = text.strip_prefix("```") else {
        return text;
    };
    let Some(inner) = rest.strip_suffix("```") else {
        return text;
    };
    let inner = inner.strip_prefix("json").unwrap_or(inner);
    match inner
        .strip_prefix('\n')
        .or_else(|| inner.strip_prefix("\r\n"))
    {
        Some(body) => body.trim(),
        None => text,
    }
}
