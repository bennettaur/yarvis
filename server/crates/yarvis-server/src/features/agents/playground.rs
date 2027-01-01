//! The decision playground, mounted under `/api/decision-playground`: asks
//! the saved decision model one question, to see how it answers before a
//! feature relies on it. It runs whether or not that feature is switched on,
//! but only on the saved decision model, so what it shows is what the
//! feature would get.

use std::time::Instant;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use yarvis_llm::decision::resolve_decision_model;
use yarvis_llm::error::redact_secrets;

use super::catalog::SpecialistKind;
use super::decide::{
    AskDecision, CHOICE_PATTERN, DecisionOption, MAX_INPUT_CHARS, MAX_INSTRUCTIONS_CHARS,
    MAX_OPTION_DESCRIPTION_CHARS, MAX_OPTIONS, ask_decision, decision_model_config,
    options_problem, specialist_options, specialist_worst_first,
};
use crate::AppState;
use crate::features::llm::provider_context;

pub fn router() -> Router<AppState> {
    Router::new().route("/", post(try_decision))
}

/// A decision specialist by name, whose own `choices` apply unless options
/// are given, or instructions written on the spot, which need options.
#[derive(Deserialize)]
#[serde(untagged)]
enum TryBody {
    Specialist(SpecialistBody),
    Instructions(InstructionsBody),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SpecialistBody {
    specialist: String,
    input: String,
    options: Option<Vec<DecisionOption>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InstructionsBody {
    instructions: String,
    input: String,
    options: Vec<DecisionOption>,
}

type Reply = (StatusCode, Json<Value>);

fn error(status: StatusCode, message: impl Into<String>) -> Reply {
    (status, Json(json!({ "error": message.into() })))
}

fn chars(text: &str) -> usize {
    text.chars().count()
}

/// The limits zod held the body to, as one message.
fn body_problem(body: &TryBody) -> Option<String> {
    let (input, options) = match body {
        TryBody::Specialist(b) => {
            let len = chars(&b.specialist);
            if !(1..=64).contains(&len) {
                return Some("specialist must be 1 to 64 characters".into());
            }
            (&b.input, b.options.as_deref())
        }
        TryBody::Instructions(b) => {
            let len = chars(b.instructions.trim());
            if !(1..=MAX_INSTRUCTIONS_CHARS).contains(&len) {
                return Some(format!(
                    "instructions must be 1 to {MAX_INSTRUCTIONS_CHARS} characters"
                ));
            }
            (&b.input, Some(b.options.as_slice()))
        }
    };
    if !(1..=MAX_INPUT_CHARS).contains(&chars(input)) {
        return Some(format!("input must be 1 to {MAX_INPUT_CHARS} characters"));
    }
    let options = options?;
    if !(2..=MAX_OPTIONS).contains(&options.len()) {
        return Some(format!("options must list 2 to {MAX_OPTIONS} options"));
    }
    for option in options {
        if !CHOICE_PATTERN.is_match(&option.value) {
            return Some(format!(
                "option \"{}\" must be letters, digits, '_', '.' or '-'",
                option.value
            ));
        }
        if option
            .description
            .as_deref()
            .is_some_and(|d| chars(d) > MAX_OPTION_DESCRIPTION_CHARS)
        {
            return Some(format!(
                "an option's description can be at most {MAX_OPTION_DESCRIPTION_CHARS} characters"
            ));
        }
    }
    None
}

async fn try_decision(State(state): State<AppState>, body: Bytes) -> Reply {
    let body: TryBody = match serde_json::from_slice(&body) {
        Ok(body) => body,
        Err(_) => {
            return error(
                StatusCode::BAD_REQUEST,
                "send either a specialist and input, or instructions, input and options",
            );
        }
    };
    if let Some(problem) = body_problem(&body) {
        return error(StatusCode::BAD_REQUEST, problem);
    }

    let ctx = match provider_context(&state.secrets, &state.settings).await {
        Ok(ctx) => ctx,
        Err(e) => {
            tracing::warn!("[decision] playground couldn't read the provider settings: {e}");
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "couldn't read the provider settings",
            );
        }
    };
    let saved = decision_model_config(&state).await;
    let Some(selection) = resolve_decision_model(&ctx, saved.model.as_ref()) else {
        return error(StatusCode::CONFLICT, "no usable decision model is selected");
    };

    let (instructions, input, options, worst_first) = match body {
        TryBody::Specialist(b) => {
            let specialist = super::find_specialist(&state, &b.specialist)
                .await
                .filter(|s| s.kind == SpecialistKind::Decision);
            let Some(specialist) = specialist else {
                return error(
                    StatusCode::NOT_FOUND,
                    format!("no decision specialist named \"{}\"", b.specialist),
                );
            };
            let options = specialist_options(&specialist, b.options);
            (
                specialist.prompt,
                b.input,
                options,
                specialist_worst_first(&specialist.name),
            )
        }
        TryBody::Instructions(b) => (b.instructions, b.input, b.options, &[][..]),
    };
    // A specialist with no `choices` asked without options, or options
    // listed twice.
    if let Some(problem) = options_problem(&options) {
        return error(StatusCode::BAD_REQUEST, problem);
    }

    // Cancelled when the client goes away and axum drops this handler.
    let cancel = CancellationToken::new();
    let _cancel_on_drop = cancel.clone().drop_guard();
    let started = Instant::now();
    let answer = ask_decision(
        &ctx,
        &selection,
        AskDecision {
            instructions: &instructions,
            input: &input,
            options: &options,
            worst_first,
            cancel,
        },
    )
    .await;
    let elapsed_ms = started.elapsed().as_millis() as u64;
    match answer {
        Ok(answer) => (
            StatusCode::OK,
            Json(json!({
                "choice": answer.choice,
                "reason": answer.reason,
                "model": selection,
                "elapsedMs": elapsed_ms,
            })),
        ),
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "error": redact_secrets(&e.to_string()), "elapsedMs": elapsed_ms })),
        ),
    }
}
