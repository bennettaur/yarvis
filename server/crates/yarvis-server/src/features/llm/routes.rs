//! The model catalog, complexity and decision-model routes. Ported from
//! `sidecar/src/llm/routes.ts`, `complexityRoutes.ts` and `decisionRoutes.ts`.
//! All three read and write `settings.json`, so none needs a database.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get};
use axum::{Json, Router};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use yarvis_llm::catalog::{DEFAULT_PROVIDERS, ModelCapability, ProviderModelInput, default_models};
use yarvis_llm::complexity::{ComplexityModelConfig, ComplexityModelConfigPatch, ModelSelection};
use yarvis_llm::decision::{DecisionModelConfig, DecisionModelConfigPatch};
use yarvis_llm::registry::CUSTOM_PROVIDER_PREFIX;

use super::{
    delete_catalog_model, get_complexity_model_config, get_decision_model_config,
    list_provider_models, reset_catalog_provider, save_catalog_model, save_complexity_model_config,
    save_decision_model_config,
};
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::chat::config::{MAX_COMPACT_AT_TOKENS, MIN_COMPACT_AT_TOKENS};
use crate::features::custom_providers::list_custom_providers;
use crate::features::{Patch, QueryPairs, json_body};

/// `/api/sidecar/api/model-catalog`, `/complexity-models` and `/decision-model`.
/// Merged at the root, since the three are siblings.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/model-catalog", get(catalog_route).put(save_model_route))
        .route("/model-catalog/model", delete(delete_model_route))
        .route(
            "/model-catalog/provider/{provider_id}",
            delete(reset_provider_route),
        )
        .route(
            "/complexity-models",
            get(get_complexity_route).patch(patch_complexity_route),
        )
        .route(
            "/decision-model",
            get(get_decision_route).patch(patch_decision_route),
        )
}

const MAX_ID_CHARS: usize = 128;

/// Some providers (Gemini) put the model id in a request path, so a bad id is
/// refused where it is typed rather than at the first call that uses it.
static MODEL_ID: LazyLock<Regex> = LazyLock::new(|| {
    let segment = "[A-Za-z0-9][A-Za-z0-9._-]*";
    Regex::new(&format!("^{segment}(/{segment})?(:{segment})?$")).expect("model id pattern")
});

fn check_model_id(id: &str) -> ApiResult<()> {
    if id.is_empty() || id.chars().count() > MAX_ID_CHARS {
        return Err(ApiError::bad_request(format!(
            "model id must be 1 to {MAX_ID_CHARS} characters"
        )));
    }
    if id.contains("..") {
        return Err(ApiError::bad_request("model id must not contain '..'"));
    }
    if !MODEL_ID.is_match(id) {
        return Err(ApiError::bad_request("model id has an unexpected shape"));
    }
    Ok(())
}

fn check_provider_id(id: &str) -> ApiResult<()> {
    if id.is_empty() || id.chars().count() > MAX_ID_CHARS {
        return Err(ApiError::bad_request(format!(
            "provider id must be 1 to {MAX_ID_CHARS} characters"
        )));
    }
    Ok(())
}

fn check_selection(selection: Option<&ModelSelection>) -> ApiResult<()> {
    if let Some(selection) = selection {
        check_provider_id(&selection.provider)?;
        check_model_id(&selection.model)?;
    }
    Ok(())
}

/// Both halves: the saved rows and the defaults they replace (the bundled
/// list, or a custom provider's own models), since Settings shows what a
/// provider offers and what it would fall back to.
async fn catalog_route(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let (models, custom) = tokio::join!(
        list_provider_models(&state.settings),
        list_custom_providers(&state.settings),
    );
    let mut defaults: BTreeMap<String, Value> = DEFAULT_PROVIDERS
        .iter()
        .map(|id| (id.to_string(), json!(default_models(id))))
        .collect();
    for row in custom? {
        defaults.insert(
            format!("{CUSTOM_PROVIDER_PREFIX}{}", row.id),
            json!(row.models),
        );
    }
    let capabilities: Vec<&str> = ModelCapability::ALL.iter().map(|c| c.as_str()).collect();
    Ok(Json(json!({
        "capabilities": capabilities,
        "defaults": defaults,
        "models": models?,
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaveModelBody {
    provider_id: String,
    model_id: String,
    capabilities: Vec<ModelCapability>,
    enabled: Option<bool>,
    sort_order: Option<i64>,
    /// Absent keeps the saved value, `null` clears it.
    #[serde(default)]
    compact_at_tokens: Patch<u64>,
}

async fn save_model_route(State(state): State<AppState>, body: Bytes) -> ApiResult<Response> {
    let body: SaveModelBody = json_body(&body)?;
    check_provider_id(&body.provider_id)?;
    check_model_id(&body.model_id)?;
    if body.capabilities.is_empty() {
        return Err(ApiError::bad_request("capabilities must not be empty"));
    }
    if body
        .sort_order
        .is_some_and(|order| !(0..=9999).contains(&order))
    {
        return Err(ApiError::bad_request(
            "sortOrder must be between 0 and 9999",
        ));
    }
    if let Patch::Value(tokens) = body.compact_at_tokens
        && !(MIN_COMPACT_AT_TOKENS..=MAX_COMPACT_AT_TOKENS).contains(&tokens)
    {
        return Err(ApiError::bad_request(format!(
            "compactAtTokens must be between {MIN_COMPACT_AT_TOKENS} and {MAX_COMPACT_AT_TOKENS}"
        )));
    }
    let input = ProviderModelInput {
        provider_id: body.provider_id,
        model_id: body.model_id,
        capabilities: body
            .capabilities
            .iter()
            .map(|c| c.as_str().to_string())
            .collect(),
        enabled: body.enabled,
        sort_order: body.sort_order,
        compact_at_tokens: body.compact_at_tokens.into_option(),
    };
    Ok(Json(save_catalog_model(&state.settings, input).await?).into_response())
}

/// Named by query rather than path: a Hub model id carries a slash
/// (`openai/whisper-large-v3`), which can't be read back out of a path safely.
async fn delete_model_route(
    State(state): State<AppState>,
    query: QueryPairs,
) -> ApiResult<StatusCode> {
    let provider_id = query.get("providerId").unwrap_or_default().to_string();
    let model_id = query.get("modelId").unwrap_or_default().to_string();
    check_provider_id(&provider_id)?;
    check_model_id(&model_id)?;
    if !delete_catalog_model(&state.settings, provider_id, model_id).await? {
        return Err(ApiError::not_found());
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Clears a provider's rows, which returns it to its defaults.
async fn reset_provider_route(
    State(state): State<AppState>,
    Path(provider_id): Path<String>,
) -> ApiResult<Json<Value>> {
    check_provider_id(&provider_id)?;
    let removed = reset_catalog_provider(&state.settings, provider_id).await?;
    Ok(Json(json!({ "removed": removed })))
}

async fn get_complexity_route(
    State(state): State<AppState>,
) -> ApiResult<Json<ComplexityModelConfig>> {
    Ok(Json(get_complexity_model_config(&state.settings).await?))
}

/// A tier set to `null` falls back to the default chat model, so absent and
/// cleared differ.
async fn patch_complexity_route(
    State(state): State<AppState>,
    body: Bytes,
) -> ApiResult<Json<ComplexityModelConfig>> {
    let patch: ComplexityModelConfigPatch = json_body(&body)?;
    for tier in [&patch.low, &patch.medium, &patch.max] {
        check_selection(tier.as_ref().and_then(Option::as_ref))?;
    }
    Ok(Json(
        save_complexity_model_config(&state.settings, patch).await?,
    ))
}

async fn get_decision_route(State(state): State<AppState>) -> ApiResult<Json<DecisionModelConfig>> {
    Ok(Json(get_decision_model_config(&state.settings).await?))
}

async fn patch_decision_route(
    State(state): State<AppState>,
    body: Bytes,
) -> ApiResult<Json<DecisionModelConfig>> {
    let patch: DecisionModelConfigPatch = json_body(&body)?;
    check_selection(patch.model.as_ref().and_then(Option::as_ref))?;
    Ok(Json(
        save_decision_model_config(&state.settings, patch).await?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_the_model_id_shapes_providers_use() {
        for id in [
            "claude-sonnet-4-6",
            "openai/whisper-large-v3",
            "llama3.1:8b",
            "anthropic.claude-sonnet-4-6-v1:0",
        ] {
            assert!(check_model_id(id).is_ok(), "{id}");
        }
    }

    #[test]
    fn refuses_a_path_traversal_or_an_odd_shape() {
        for id in [
            "../../v1beta/other",
            "a..b",
            "/leading",
            "a/b/c",
            "",
            "has space",
        ] {
            assert!(check_model_id(id).is_err(), "{id}");
        }
        assert!(check_model_id(&"a".repeat(129)).is_err());
    }
}
