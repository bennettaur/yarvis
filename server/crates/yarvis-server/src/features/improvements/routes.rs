//! `/api/improvements`: the suggestions, and the user's answers. The writes
//! are admin only (`features::scopes`).

use axum::extract::{Path, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use yarvis_db::Timestamp;

use super::service::{
    DecideError, SuggestedBy, Suggestion, SuggestionKind, SuggestionStatus, accept_suggestion,
    dismiss_suggestion, list_suggestions,
};
use crate::AppState;
use crate::error::ApiError;
use crate::features::agents::create::specialist_file;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(list))
        .route("/{id}/accept", post(accept))
        .route("/{id}/dismiss", post(dismiss))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SuggestionView {
    id: Uuid,
    kind: SuggestionKind,
    title: String,
    reason: String,
    from_outside_content: bool,
    suggested_by: SuggestedBy,
    status: SuggestionStatus,
    created_at: Timestamp,
    /// For a specialist: where its file would go, and all of it.
    file: Option<FileView>,
}

#[derive(Serialize)]
struct FileView {
    path: String,
    content: String,
}

fn view(state: &AppState, suggestion: Suggestion) -> SuggestionView {
    let file = suggestion.specialist.map(|s| FileView {
        path: state
            .agents
            .dir
            .join(format!("{}.md", s.name))
            .display()
            .to_string(),
        content: specialist_file(&s),
    });
    SuggestionView {
        id: suggestion.id,
        kind: suggestion.kind,
        title: suggestion.title,
        reason: suggestion.reason,
        from_outside_content: suggestion.from_outside_content,
        suggested_by: suggestion.suggested_by,
        status: suggestion.status,
        created_at: suggestion.created_at,
        file,
    }
}

#[derive(Serialize)]
struct Suggestions {
    suggestions: Vec<SuggestionView>,
}

async fn list(State(state): State<AppState>) -> Result<Json<Suggestions>, ApiError> {
    let suggestions = list_suggestions(state.db.pool()?)
        .await
        .map_err(ApiError::internal)?
        .into_iter()
        .map(|s| view(&state, s))
        .collect();
    Ok(Json(Suggestions { suggestions }))
}

fn decision_response(result: Result<(), DecideError>) -> Result<Json<serde_json::Value>, ApiError> {
    match result {
        Ok(()) => Ok(Json(serde_json::json!({ "ok": true }))),
        Err(DecideError::NotFound) => Err(ApiError::not_found()),
        Err(DecideError::Refused(message)) => Err(ApiError::conflict(message)),
        Err(e) => Err(ApiError::internal(e)),
    }
}

#[derive(Deserialize)]
struct AcceptBody {
    /// The specialist file as the page showed it.
    file: Option<String>,
}

async fn accept(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(body): Json<AcceptBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let db = state.db.pool()?;
    decision_response(accept_suggestion(&state, db, id, body.file.as_deref()).await)
}

async fn dismiss(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, ApiError> {
    decision_response(dismiss_suggestion(state.db.pool()?, id).await)
}
