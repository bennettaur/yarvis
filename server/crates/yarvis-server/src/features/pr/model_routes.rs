//! PR review model settings, mounted under `/api/pr-models`. Kept apart from
//! `/api/pr` because that router refuses every request without a database,
//! and these settings live in settings.json.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use axum::body::Bytes;
use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use yarvis_llm::complexity::ModelSelection;

use super::models::{
    ClaudeEffort, HarnessModels, PrModelConfig, PrModelConfigPatch, RereviewRunConfig,
    RereviewRunConfigPatch, RunChoice, VerificationModel, VerificationRunConfig,
    VerificationRunConfigPatch, get_pr_model_config, get_rereview_run_config,
    get_verification_run_config, model_fits_harness, save_pr_model_config,
    save_rereview_run_config, save_verification_run_config, valid_budget, valid_harness_model,
};
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::review_workspaces::checklist::checklist_entry;
use crate::features::review_workspaces::verification::{
    REPORT_SECTIONS, ReportSection, second_opinion, section_run_default,
};
use crate::features::workspaces::harnesses::list_verification_harnesses;
use crate::features::{Patch, json_body};
use crate::harness;

/// `/api/sidecar/api/pr-models`.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(get_models_route).patch(patch_models_route))
        .route(
            "/verification",
            get(get_verification_route).patch(patch_verification_route),
        )
        .route(
            "/rereview",
            get(get_rereview_route).patch(patch_rereview_route),
        )
}

const MAX_ID_CHARS: usize = 128;

/// Some providers (Gemini) put the model id in a request path, so a bad id is
/// refused where it is typed rather than at the first call that uses it.
// The same check as `check_model_id` in `features/llm/routes.rs`.
static MODEL_ID: LazyLock<Regex> = LazyLock::new(|| {
    let segment = "[A-Za-z0-9][A-Za-z0-9._-]*";
    Regex::new(&format!("^{segment}(/{segment})?(:{segment})?$")).expect("model id pattern")
});

fn check_selection(selection: &ModelSelection) -> ApiResult<()> {
    let len = |s: &str| s.chars().count();
    if selection.provider.is_empty() || len(&selection.provider) > MAX_ID_CHARS {
        return Err(ApiError::bad_request(format!(
            "provider id must be 1 to {MAX_ID_CHARS} characters"
        )));
    }
    let model = &selection.model;
    if model.is_empty() || len(model) > MAX_ID_CHARS {
        return Err(ApiError::bad_request(format!(
            "model id must be 1 to {MAX_ID_CHARS} characters"
        )));
    }
    if model.contains("..") {
        return Err(ApiError::bad_request("model id must not contain '..'"));
    }
    if !MODEL_ID.is_match(model) {
        return Err(ApiError::bad_request("model id has an unexpected shape"));
    }
    Ok(())
}

#[derive(Deserialize)]
struct SaveModelsBody {
    #[serde(default)]
    guide: Patch<ModelSelection>,
    #[serde(default)]
    ask: Patch<ModelSelection>,
}

async fn get_models_route(State(state): State<AppState>) -> ApiResult<Json<PrModelConfig>> {
    Ok(Json(get_pr_model_config(&state.settings).await?))
}

async fn patch_models_route(
    State(state): State<AppState>,
    body: Bytes,
) -> ApiResult<Json<PrModelConfig>> {
    let body: SaveModelsBody = json_body(&body)?;
    let mut patch = PrModelConfigPatch::default();
    for (field, value) in [(&mut patch.guide, body.guide), (&mut patch.ask, body.ask)] {
        let value = value.into_option();
        if let Some(Some(selection)) = &value {
            check_selection(selection)?;
        }
        *field = value;
    }
    Ok(Json(save_pr_model_config(&state.settings, patch).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HarnessModelsBody {
    #[serde(default)]
    opus: Patch<String>,
    #[serde(default)]
    sonnet: Patch<String>,
    #[serde(default)]
    haiku: Patch<String>,
}

impl HarnessModelsBody {
    fn into_models(self) -> ApiResult<HarnessModels> {
        let mut models = HarnessModels::new();
        for (tier, model) in [
            (VerificationModel::Opus, self.opus),
            (VerificationModel::Sonnet, self.sonnet),
            (VerificationModel::Haiku, self.haiku),
        ] {
            let Some(model) = model.non_null(tier.as_str())? else {
                continue;
            };
            if !valid_harness_model(&model) {
                return Err(ApiError::bad_request(format!(
                    "{} must be a provider/model id",
                    tier.as_str()
                )));
            }
            models.insert(tier, model);
        }
        Ok(models)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SaveVerificationBody {
    #[serde(default)]
    max_budget_usd: Patch<f64>,
    #[serde(default)]
    sections: Patch<BTreeMap<String, RunChoice>>,
    #[serde(default)]
    harness: Patch<String>,
    #[serde(default)]
    harness_models: Patch<BTreeMap<String, Option<HarnessModelsBody>>>,
    #[serde(default)]
    second_opinion: Patch<SecondOpinionBody>,
    #[serde(default)]
    start_on_link: Patch<bool>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct SecondOpinionBody {
    #[serde(default)]
    enabled: Patch<bool>,
    #[serde(default)]
    harness: Patch<String>,
}

/// One report section's name, label and the run choice it has before the
/// user overrides it.
#[derive(Serialize)]
struct SectionDefault {
    section: &'static str,
    label: &'static str,
    model: VerificationModel,
    effort: ClaudeEffort,
}

/// A harness a verification run can use.
#[derive(Serialize)]
struct VerificationHarness {
    id: String,
    name: String,
    /// `claude-code`, `opencode` or `pi`.
    kind: String,
}

fn section_defaults() -> Vec<SectionDefault> {
    REPORT_SECTIONS
        .into_iter()
        .map(|section| {
            let run = section_run_default(section);
            SectionDefault {
                section: section.as_str(),
                label: checklist_entry(section).label,
                model: run.model,
                effort: run.effort,
            }
        })
        .collect()
}

async fn verification_harnesses(state: &AppState) -> ApiResult<Vec<VerificationHarness>> {
    Ok(list_verification_harnesses(state)
        .into_iter()
        .map(|h| VerificationHarness {
            id: h.id,
            name: h.name,
            kind: match h.kind {
                harness::HarnessKind::ClaudeCode => "claude-code",
                harness::HarnessKind::Opencode => "opencode",
                harness::HarnessKind::Pi => "pi",
                harness::HarnessKind::Custom => "custom",
            }
            .to_string(),
        })
        .collect())
}

/// The settings, with each section's name and default and the harnesses a
/// run can use, so Settings can list them, and the checks the second opinion
/// would share its model with, so Settings can warn about them.
async fn verification_view(
    state: &AppState,
    settings: VerificationRunConfig,
) -> ApiResult<Json<Value>> {
    let mut view = serde_json::to_value(&settings).map_err(ApiError::internal)?;
    view["secondOpinionSameModel"] = json!(second_opinion::checks_on_the_same_model(&settings));
    view["harnesses"] = json!(verification_harnesses(state).await?);
    view["sectionDefaults"] = json!(section_defaults());
    Ok(Json(view))
}

/// `Some(None)` clears the budget: 0, which is how a response says there is none.
fn budget_patch(budget: Patch<f64>) -> ApiResult<Option<Option<f64>>> {
    match budget.non_null("maxBudgetUsd")? {
        None => Ok(None),
        Some(0.0) => Ok(Some(None)),
        Some(b) if valid_budget(b) => Ok(Some(Some(b))),
        Some(_) => Err(ApiError::bad_request("maxBudgetUsd is below the minimum")),
    }
}

async fn get_verification_route(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let settings = get_verification_run_config(&state.settings).await?;
    verification_view(&state, settings).await
}

async fn patch_verification_route(
    State(state): State<AppState>,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    let body: SaveVerificationBody = json_body(&body)?;
    let max_budget_usd = budget_patch(body.max_budget_usd)?;
    let sections = body.sections.non_null("sections")?;
    if let Some(name) = sections
        .iter()
        .flat_map(BTreeMap::keys)
        .find(|name| ReportSection::parse(name).is_none())
    {
        return Err(ApiError::bad_request(format!(
            "\"{name}\" isn't a report section"
        )));
    }
    let harness = body.harness.into_option();
    let start_on_link = body.start_on_link.non_null("startOnLink")?;
    let second_opinion = body
        .second_opinion
        .non_null("secondOpinion")?
        .unwrap_or_default();
    let second_opinion_enabled = second_opinion.enabled.non_null("enabled")?;
    let second_opinion_harness = second_opinion.harness.into_option();
    let picked_harnesses = || {
        [&harness, &second_opinion_harness]
            .into_iter()
            .flatten()
            .flatten()
    };
    if picked_harnesses().any(|id| !harness::is_valid_id(id)) {
        return Err(ApiError::bad_request("harness isn't a harness id"));
    }
    let mut harness_models = None;
    if let Some(models) = body.harness_models.non_null("harnessModels")? {
        let mut parsed = BTreeMap::new();
        for (id, tiers) in models {
            if !harness::is_valid_id(&id) {
                return Err(ApiError::bad_request(format!(
                    "\"{id}\" isn't a harness id"
                )));
            }
            parsed.insert(id, tiers.map(HarnessModelsBody::into_models).transpose()?);
        }
        harness_models = Some(parsed);
    }

    // The core refuses such a harness at run time too; checking here fails
    // the save instead.
    let harnesses = verification_harnesses(&state).await?;
    if let Some(id) = picked_harnesses().find(|id| !harnesses.iter().any(|h| &h.id == *id)) {
        return Err(ApiError::bad_request(format!(
            "\"{id}\" isn't a Claude Code, OpenCode or Pi harness a check can run with"
        )));
    }
    for (id, tiers) in harness_models.iter().flatten() {
        let kind = harnesses
            .iter()
            .find(|h| &h.id == id)
            .map_or("", |h| h.kind.as_str());
        if let Some(wrong) = tiers
            .iter()
            .flatten()
            .map(|(_, model)| model)
            .find(|model| !model_fits_harness(kind, model))
        {
            return Err(ApiError::bad_request(format!(
                "\"{wrong}\" isn't how {id} takes a model: Pi has no #variant"
            )));
        }
    }

    let saved = save_verification_run_config(
        &state.settings,
        VerificationRunConfigPatch {
            max_budget_usd,
            sections,
            harness,
            harness_models,
            second_opinion_enabled,
            second_opinion_harness,
            start_on_link,
        },
    )
    .await?;
    verification_view(&state, saved).await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SaveRereviewBody {
    #[serde(default)]
    model: Patch<VerificationModel>,
    #[serde(default)]
    max_budget_usd: Patch<f64>,
    #[serde(default)]
    auto_start: Patch<bool>,
}

async fn get_rereview_route(State(state): State<AppState>) -> ApiResult<Json<RereviewRunConfig>> {
    Ok(Json(get_rereview_run_config(&state.settings).await?))
}

async fn patch_rereview_route(
    State(state): State<AppState>,
    body: Bytes,
) -> ApiResult<Json<RereviewRunConfig>> {
    let body: SaveRereviewBody = json_body(&body)?;
    let patch = RereviewRunConfigPatch {
        model: body.model.non_null("model")?,
        max_budget_usd: budget_patch(body.max_budget_usd)?,
        auto_start: body.auto_start.non_null("autoStart")?,
    };
    Ok(Json(
        save_rereview_run_config(&state.settings, patch).await?,
    ))
}
