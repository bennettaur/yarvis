//! Questions the assistant and coding agents ask the user through the
//! attention bell. The agent side asks and waits through `ask_user` (the
//! chat built-ins in [`tools`], and the MCP endpoint); the routes here are
//! what the answer dialog reads and replies with, under `/api/questions`.
//! Ported from `sidecar/src/questions/`.

pub mod contract;
pub mod service;
pub mod state;
pub mod tools;

pub use service::*;
pub use state::State;

use axum::body::Bytes;
use axum::extract::{Path, State as AxumState};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use uuid::Uuid;

use super::{QueryPairs, json_body, parse_uuid};
use crate::AppState;
use crate::error::{ApiError, ApiResult};

/// `/api/sidecar/api/questions`.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(list_route))
        .route("/{id}", get(get_route))
        .route("/{id}/answer", post(answer_route))
        .route("/{id}/decline", post(decline_route))
}

fn question_id(raw: &str) -> Result<Uuid, ApiError> {
    parse_uuid(raw).ok_or_else(|| ApiError::bad_request("must be a uuid"))
}

/// `?sessionKey=` lists that session's pending questions.
async fn list_route(
    AxumState(state): AxumState<AppState>,
    query: QueryPairs,
) -> ApiResult<Json<Vec<AgentQuestion>>> {
    let session_key = query
        .get("sessionKey")
        .filter(|k| !k.is_empty())
        .ok_or_else(|| ApiError::bad_request("sessionKey is required"))?;
    Ok(Json(
        list_pending_questions(state.db.pool()?, session_key).await?,
    ))
}

async fn get_route(
    AxumState(state): AxumState<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<AgentQuestion>> {
    let id = question_id(&id)?;
    get_question(state.db.pool()?, id)
        .await?
        .map(Json)
        .ok_or_else(ApiError::not_found)
}

/// Bounds match what `ask_user` accepts: up to 4 questions of up to 6
/// options.
#[derive(Deserialize)]
struct AnswerBody {
    answers: Vec<contract::QuestionAnswer>,
}

impl AnswerBody {
    fn validate(&self) -> Result<(), ApiError> {
        let too_big = self.answers.len() > 4
            || self.answers.iter().any(|a| {
                a.selected.len() > 6
                    || a.selected.iter().any(|s| s.chars().count() > 80)
                    || a.text.as_ref().is_some_and(|t| t.chars().count() > 4000)
            });
        if too_big {
            return Err(ApiError::bad_request(
                "answers must be at most 4, each picking at most 6 labels of up to 80 characters and up to 4000 characters of text",
            ));
        }
        Ok(())
    }
}

async fn answer_route(
    AxumState(state): AxumState<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<Json<AgentQuestion>> {
    let id = question_id(&id)?;
    let body: AnswerBody = json_body(&body)?;
    body.validate()?;
    reply(&state, id, QuestionReply::Answered(body.answers)).await
}

async fn decline_route(
    AxumState(state): AxumState<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<AgentQuestion>> {
    let id = question_id(&id)?;
    reply(&state, id, QuestionReply::Declined).await
}

async fn reply(state: &AppState, id: Uuid, reply: QuestionReply) -> ApiResult<Json<AgentQuestion>> {
    match reply_to_question(state.db.pool()?, &state.questions, id, reply).await {
        Ok(row) => Ok(Json(row)),
        Err(ReplyError::NotFound) => Err(ApiError::new(
            axum::http::StatusCode::NOT_FOUND,
            "no such question",
        )),
        Err(ReplyError::NotPending(message)) => Err(ApiError::conflict(message)),
        Err(ReplyError::Invalid(message)) => Err(ApiError::bad_request(message)),
        Err(ReplyError::Db(e)) => Err(e.into()),
    }
}
