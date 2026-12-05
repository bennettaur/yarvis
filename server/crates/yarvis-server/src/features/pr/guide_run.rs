//! Writing a guided review, shared by the PRs tab's route and the assistant's
//! `start_pr_guided_review` tool so both save, notify and log the same way.
//!
//! Ported from `sidecar/src/pr/guideRun.ts`.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::BoxFuture;
use serde::Serialize;
use serde_json::json;
use sqlx::PgPool;
use yarvis_llm::complexity::ModelSelection;
use yarvis_llm::error::redact_secrets;
use yarvis_llm::http::HttpClient;
use yarvis_llm::model::LanguageModel;
use yarvis_llm::registry::{DirectTarget, model_compact_at_tokens, resolve_model_with_ollama};

use super::guides::{PrGuide, SaveGuideInput, get_guide, save_guide};
use super::models::{PrModelFeature, resolve_pr_model};
use super::resolve_conflicts::pr_web_url;
use super::source::{PrCodeSource, pr_source_for};
use super::tour::{GenerateTourOptions, GenerateTourResult, generate_tour};
use super::types::PrRef;
use crate::AppState;
use crate::features::attention::nav_target::pr_nav_target;
use crate::features::attention::service::{
    AttentionCategory, AttentionKind, AttentionScope, AttentionSource, AttentionStatus,
    NewAttention, clear_attention_scope, create_attention,
};
use crate::features::azure::azure_credentials;
use crate::features::events::{EventType, NewEvent, emit_event};
use crate::features::llm::provider_context;

/// The attention item for a guide is keyed per PR, so re-generating coalesces.
pub fn guide_session_key(pr: &PrRef) -> String {
    format!("pr-guide:{}", pr.key())
}

fn step_count(guide: &PrGuide) -> String {
    match guide.steps.len() {
        1 => "1 step".into(),
        n => format!("{n} steps"),
    }
}

fn provider_name(pr: &PrRef) -> &'static str {
    match pr {
        PrRef::Github { .. } => "github",
        PrRef::Azure { .. } => "azure",
    }
}

fn guide_attention(pr: &PrRef, kind: AttentionKind, title: &str, body: String) -> NewAttention {
    NewAttention {
        session_key: Some(guide_session_key(pr)),
        body: Some(body),
        nav_target: serde_json::to_value(pr_nav_target(pr)).ok(),
        ..NewAttention::new(
            AttentionSource::System,
            kind,
            AttentionCategory::Review,
            title,
        )
    }
}

/// Tells the user a guide they asked for is ready to read. The item is keyed
/// per PR, so regenerating updates it, and reading the guide resolves it: a
/// review the user is partway through is work in progress, not something
/// waiting on them.
async fn announce_guide_ready(db: &PgPool, pr: &PrRef, guide: &PrGuide) -> sqlx::Result<()> {
    // The PR's title is the author's text, so it goes in the body, where it
    // can't pose as an app alert.
    let body = match guide.title.as_deref().filter(|t| !t.is_empty()) {
        Some(title) => format!("{title}: {}", step_count(guide)),
        None => step_count(guide),
    };
    // `Completed` also resolves an earlier run's "Guided review failed" item.
    create_attention(
        db,
        guide_attention(pr, AttentionKind::Completed, "Guided review ready", body),
    )
    .await
    .map(drop)
}

/// Resolves a PR's guide items once the user has started reading the guide.
pub async fn resolve_guide_attention(db: &PgPool, pr: &PrRef) -> sqlx::Result<()> {
    let key = guide_session_key(pr);
    clear_attention_scope(
        db,
        AttentionScope {
            session_key: Some(&key),
            workspace_id: None,
        },
        AttentionStatus::Resolved,
    )
    .await
    .map(drop)
}

/// The model an agent run uses, and what it needs to know about it.
#[derive(Clone)]
pub struct ResolvedPrModel {
    pub selection: ModelSelection,
    pub model: Arc<dyn LanguageModel>,
    /// Set when Ollama serves the model; its native API then writes the final answer.
    pub ollama: Option<DirectTarget>,
    /// How much conversation the catalogue says the model takes.
    pub context_tokens: Option<u64>,
    pub http: HttpClient,
}

/// Resolves the model an agent run should use: the one the caller names,
/// else the one saved for `feature` in Settings, else the default chat model.
/// The error is a message the user can act on — "no LLM provider is
/// configured" is a settings problem, not a server fault.
pub async fn resolve_pr_run_model(
    state: &AppState,
    feature: PrModelFeature,
    provider: Option<&str>,
    model: Option<&str>,
) -> Result<ResolvedPrModel, String> {
    let ctx = provider_context(&state.secrets, &state.settings)
        .await
        .map_err(|e| e.to_string())?;
    let fallback = resolve_pr_model(&state.settings, &ctx, feature)
        .await
        .map_err(|e| e.to_string())?;
    let provider = provider.or(fallback.as_ref().map(|f| f.provider.as_str()));
    let model = model.or(fallback.as_ref().map(|f| f.model.as_str()));
    let (Some(provider), Some(model)) = (provider, model) else {
        return Err("no LLM provider is configured".into());
    };
    // The saved effort belongs to the saved model, not to one the caller named instead.
    let effort = fallback
        .as_ref()
        .filter(|f| f.provider == provider && f.model == model)
        .and_then(|f| f.effort);
    let resolved =
        resolve_model_with_ollama(&ctx, provider, model, effort).map_err(|e| e.message())?;
    Ok(ResolvedPrModel {
        selection: ModelSelection {
            provider: provider.to_string(),
            model: model.to_string(),
            effort,
        },
        model: resolved.model,
        ollama: resolved.ollama,
        context_tokens: model_compact_at_tokens(&ctx, provider, model),
        http: ctx.http.clone(),
    })
}

/// Runs the guide agent; replaced in tests.
pub type RunTour = Arc<
    dyn Fn(
            Arc<dyn LanguageModel>,
            Arc<dyn PrCodeSource>,
            GenerateTourOptions,
        ) -> BoxFuture<'static, Result<GenerateTourResult, String>>
        + Send
        + Sync,
>;

pub struct WriteGuideInput {
    pub pr_ref: PrRef,
    pub source: Arc<dyn PrCodeSource>,
    pub resolved: ResolvedPrModel,
    pub title: Option<String>,
    pub url: Option<String>,
    pub cancel: tokio_util::sync::CancellationToken,
    /// Replaces the guide agent, for tests.
    pub run_tour: Option<RunTour>,
    /// Saves the guide without its "ready" bell item, for a caller that reports it in its own.
    pub quiet: bool,
}

/// Runs the guide agent and saves what it hands in, replacing any guide the
/// PR had. Fails with what the agent run fails with; callers redact before
/// showing it.
pub async fn write_guide(db: &PgPool, input: WriteGuideInput) -> Result<(PrGuide, String), String> {
    let WriteGuideInput {
        pr_ref,
        source,
        resolved,
        title,
        url,
        cancel,
        run_tour,
        quiet,
    } = input;
    let options = GenerateTourOptions {
        cancel,
        // An Ollama model writes its final answer through Ollama's own API,
        // which holds the output to the tour's schema.
        ollama: resolved.ollama.clone(),
        model_name: Some(resolved.selection.model.clone()),
        context_tokens: resolved.context_tokens,
        http: resolved.http.clone(),
    };
    let tour = match run_tour {
        Some(run) => run(resolved.model.clone(), source, options).await,
        None => generate_tour(resolved.model.clone(), source, options).await,
    }?;
    let step_total = tour.steps.len();
    let guide = save_guide(
        db,
        SaveGuideInput {
            pr_ref: pr_ref.clone(),
            head_sha: tour.head_sha.clone(),
            steps: tour.steps,
            graph: tour.graph,
            title: title.clone(),
            url: url.clone(),
        },
    )
    .await
    .map_err(|e| e.to_string())?;
    if !quiet && let Err(e) = announce_guide_ready(db, &pr_ref, &guide).await {
        tracing::error!("[pr] couldn't announce the guide: {e}");
    }
    let mut event = NewEvent::new(EventType::PrGuideGenerated);
    event.source = Some(provider_name(&pr_ref));
    event.payload = Some(json!({
        "ref": pr_ref.key(),
        "title": title,
        "url": url,
        "steps": step_total,
    }));
    emit_event(db, event).await;
    Ok((guide, tour.head_sha))
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub enum GuideKickoff {
    Started,
    AlreadyRunning,
    /// A guide is already saved; writing another would throw away the reader's place in it.
    Exists {
        stale: bool,
        progress: String,
    },
    Error {
        error: String,
    },
}

/// PRs with a guide being written, so a second ask joins the first rather
/// than paying twice. Per process, like the chat turn that asks.
#[derive(Clone, Default)]
pub struct GuidesInFlight(Arc<Mutex<HashSet<String>>>);

/// The right to write one PR's guide, given back when dropped.
pub struct GuideClaim {
    set: GuidesInFlight,
    key: String,
}

impl Drop for GuideClaim {
    fn drop(&mut self) {
        self.set.0.lock().unwrap().remove(&self.key);
    }
}

impl GuidesInFlight {
    /// Claims the right to write `pr`'s guide, or `None` when one is already
    /// being written.
    pub fn claim(&self, pr: &PrRef) -> Option<GuideClaim> {
        let key = pr.key();
        self.0
            .lock()
            .unwrap()
            .insert(key.clone())
            .then(|| GuideClaim {
                set: self.clone(),
                key,
            })
    }
}

/// Longest a background guide run may take before it is given up on.
const GUIDE_TIMEOUT: Duration = Duration::from_secs(15 * 60);

#[derive(Clone, Default)]
pub struct GuideKickoffOptions {
    /// Replace a guide the PR already has.
    pub regenerate: bool,
    /// No bell item when it is ready; a failure still raises one.
    pub quiet: bool,
    /// Replaces the provider, for tests.
    pub source: Option<Arc<dyn PrCodeSource>>,
    /// Replaces the guide agent, for tests.
    pub run_tour: Option<RunTour>,
}

/// Starts writing a guide in the background and answers at once. The guide
/// shows up in the PRs tab and in the attention bell when it is saved. The
/// error is for the log; it may carry a provider's message.
pub async fn kick_off_guide(
    state: &AppState,
    pr: &PrRef,
    options: GuideKickoffOptions,
) -> Result<GuideKickoff, String> {
    // Claimed before the first await, so a second ask in the meantime joins
    // this one. Dropping it on any early return lets the next ask in.
    let Some(claim) = state.pr.guides_in_flight.claim(pr) else {
        return Ok(GuideKickoff::AlreadyRunning);
    };
    let source = match options.source {
        Some(source) => source,
        None => match pr_source_for(state, pr).await {
            Ok(source) => source,
            Err(error) => return Ok(GuideKickoff::Error { error }),
        },
    };
    let detail = source.detail().await.map_err(|e| e.to_string())?;
    let db = state.db.pool().map_err(|e| e.to_string())?.clone();

    if !options.regenerate
        && let Some(existing) = get_guide(&db, pr).await.map_err(|e| e.to_string())?
    {
        return Ok(GuideKickoff::Exists {
            stale: existing.is_stale(&detail.head_sha),
            progress: format!(
                "step {} of {}",
                existing.current_step + 1,
                existing.steps.len()
            ),
        });
    }

    let resolved = match resolve_pr_run_model(state, PrModelFeature::Guide, None, None).await {
        Ok(resolved) => resolved,
        Err(error) => {
            return Ok(GuideKickoff::Error {
                error: redact_secrets(&error),
            });
        }
    };
    let azure_org_url = match pr {
        PrRef::Azure { .. } => azure_credentials(state).await.ok().and_then(|(_, url)| url),
        PrRef::Github { .. } => None,
    };

    // An earlier failure's bell item would otherwise sit beside the new guide's.
    resolve_guide_attention(&db, pr)
        .await
        .map_err(|e| e.to_string())?;

    let input = WriteGuideInput {
        pr_ref: pr.clone(),
        source,
        resolved,
        title: Some(detail.title.clone()),
        url: Some(pr_web_url(pr, azure_org_url.as_deref())),
        cancel: tokio_util::sync::CancellationToken::new(),
        run_tour: options.run_tour,
        quiet: options.quiet,
    };
    let pr = pr.clone();
    tokio::spawn(async move {
        let _claim = claim;
        let cancel = input.cancel.clone();
        let outcome = match tokio::time::timeout(GUIDE_TIMEOUT, write_guide(&db, input)).await {
            Ok(outcome) => outcome.map(drop),
            Err(_) => {
                cancel.cancel();
                Err("the guide run timed out".into())
            }
        };
        if let Err(e) = outcome {
            tracing::error!("[pr] guide generation failed: {}", redact_secrets(&e));
            let body = format!(
                "{}: the agent run failed. See Settings → Diagnostics.",
                detail.title
            );
            let item = guide_attention(&pr, AttentionKind::Error, "Guided review failed", body);
            if let Err(e) = create_attention(&db, item).await {
                tracing::error!("[pr] couldn't report the failed guide: {e}");
            }
        }
    });
    Ok(GuideKickoff::Started)
}
