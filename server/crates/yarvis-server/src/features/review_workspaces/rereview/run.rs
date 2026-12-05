//! Starting a re-review and looking up a PR's latest, and their routes.
//!
//! Ported from the run half of `sidecar/src/reviewWorkspaces/rereview.ts` and
//! its routes in `routes.ts`.

use std::sync::{Arc, LazyLock, Mutex};

use async_trait::async_trait;
use axum::extract::{Path, State as AxumState};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Json, Router};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_agent_cli::args::RunPolicy;
use yarvis_agent_cli::plugins::PluginName;

use super::{
    Counted, ProviderIdentity, REREVIEW_AGENT, REREVIEW_RUN_KIND, RereviewAnswer, RereviewAudit,
    RereviewDetail, RereviewInput, RereviewSince, build_rereview_material, checked_rereview,
    checked_viewer, rereview_answer_schema, rereview_max_turns, rereview_read_bytes,
    rereview_target_key,
};
use crate::AppState;
use crate::error::ApiResult;
use crate::features::QueryPairs;
use crate::features::agent_runs::service::{
    AgentRunSummary, ClaudeRunOptions, OutputSpec, RunActivity, RunDeps, get_agent_run_summary,
    start_claude_run,
};
use crate::features::azure::{AzureGate, azure_client};
use crate::features::github::github_client;
use crate::features::lib::keyed_lock::KeyedLock;
use crate::features::pr::models::{RereviewRunConfig, get_rereview_run_config};
use crate::features::pr::source::pr_source_for;
use crate::features::pr::types::{PrDetail, PrRef};
use crate::features::review_workspaces::agent_context::{
    REREVIEW_CONTEXT_DIR_PREFIX, REREVIEW_RUN_TIMEOUT,
};
use crate::features::review_workspaces::coverage::{ReadVolume, Where, coverage_of, safe_coverage};
use crate::features::review_workspaces::patch_files::{
    READER_BUDGET_BYTES, WriteOptions, size_text, write_patch_files,
};
use crate::features::review_workspaces::review_marks::latest_mark;
use crate::features::review_workspaces::routes_support::{fail, from_query, pr_ids};
use crate::features::review_workspaces::service::{
    ReviewDeps, ReviewResult, ReviewWorkspaceError, classify_bulk, get_review_pr, require_ready_pr,
    review_deps, safe_message,
};
use crate::features::review_workspaces::since_reads::{review_since_review, review_since_sources};
use crate::features::review_workspaces::verification::run::{
    record_read_volumes, require_checkout,
};
use crate::features::review_workspaces::verification::{
    PatchSizing, SizedFile, estimate_run_cost_usd, sized_file_bytes,
};

const ALLOWED_TOOLS: [&str; 3] = ["Read", "Grep", "Glob"];
const DISALLOWED_TOOLS: [&str; 7] = [
    "Bash",
    "Write",
    "Edit",
    "NotebookEdit",
    "WebFetch",
    "WebSearch",
    "Agent",
];

/// What a re-review needs from outside: the provider and the settings.
/// Behind a trait so tests can fake them.
#[async_trait]
pub trait RereviewDeps: Send + Sync {
    /// The PR's description and comments from its provider.
    async fn load_detail(&self, pr_ref: &PrRef) -> Result<PrDetail, String>;
    /// Who the user is on the PR's provider, which decides whose comments are judged.
    async fn viewer(&self, pr_ref: &PrRef) -> Result<ProviderIdentity, String>;
    async fn settings(&self) -> Result<RereviewRunConfig, String>;
    /// Passed to the run; tests swap in a fake `claude`.
    fn run_deps(&self) -> RunDeps {
        RunDeps::default()
    }
    /// How much interdiff one agent may read; tests lower it.
    fn reader_budget_bytes(&self) -> usize {
        READER_BUDGET_BYTES
    }
}

/// The real provider and settings.
pub struct DefaultRereviewDeps {
    pub state: AppState,
}

#[async_trait]
impl RereviewDeps for DefaultRereviewDeps {
    async fn load_detail(&self, pr_ref: &PrRef) -> Result<PrDetail, String> {
        let source = pr_source_for(&self.state, pr_ref).await?;
        source.detail().await.map_err(|e| safe_message(&e))
    }

    async fn viewer(&self, pr_ref: &PrRef) -> Result<ProviderIdentity, String> {
        match pr_ref {
            PrRef::Github { .. } => {
                let client = github_client(&self.state)
                    .await?
                    .ok_or_else(|| "github token not configured".to_string())?;
                let viewer = client.viewer().await.map_err(|e| safe_message(&e))?;
                Ok(ProviderIdentity::login(&viewer.login))
            }
            PrRef::Azure { org, .. } => {
                let client = azure_client(&self.state)
                    .await?
                    .map_err(|gate| match gate {
                        AzureGate::InvalidOrgUrl
                        | AzureGate::MissingToken
                        | AzureGate::MissingOrgUrl => "azure devops not configured".to_string(),
                    })?;
                if client.org() != org {
                    return Err("pull request belongs to a different azure organization".into());
                }
                let viewer = client.viewer().await.map_err(|e| safe_message(&e))?;
                Ok(ProviderIdentity {
                    login: viewer.login,
                    id: viewer.id,
                })
            }
        }
    }

    async fn settings(&self) -> Result<RereviewRunConfig, String> {
        get_rereview_run_config(&self.state.settings)
            .await
            .map_err(|e| e.to_string())
    }
}

/// The PR's newest re-review run, optionally only one in `status` or over one range.
async fn latest_run_id(
    db: &PgPool,
    ref_key: &str,
    status: Option<&str>,
    target_key: Option<&str>,
) -> sqlx::Result<Option<Uuid>> {
    sqlx::query_scalar(
        "SELECT id FROM agent_runs WHERE kind = $1 AND meta->>'refKey' = $2 \
         AND ($3::text IS NULL OR status = $3) AND ($4::text IS NULL OR target_key = $4) \
         ORDER BY started_at DESC LIMIT 1",
    )
    .bind(REREVIEW_RUN_KIND)
    .bind(ref_key)
    .bind(status)
    .bind(target_key)
    .fetch_optional(db)
    .await
}

async fn record_audit(db: &PgPool, run_id: Uuid, audit: &RereviewAudit) -> sqlx::Result<()> {
    if audit.changes() == 0 && !audit.verdict_overridden {
        return Ok(());
    }
    tracing::info!(
        "[rereview] run {run_id}: {} comments unanswered, {} unknown and {} repeated ids, \
         {} verdicts downgraded, {} changes dropped, {} files unclassified, {} unexamined{}",
        audit.missing_ids.len(),
        audit.unknown_ids.len(),
        audit.duplicate_ids.len(),
        audit.downgraded.len(),
        audit.dropped_changes.len(),
        audit.unclassified_paths.len(),
        audit.unexamined_paths.len(),
        if audit.verdict_overridden {
            ", verdict overridden"
        } else {
            ""
        }
    );
    sqlx::query("UPDATE agent_runs SET meta = meta || $2::jsonb WHERE id = $1")
        .bind(run_id)
        .bind(json!({ "audit": audit }))
        .execute(db)
        .await?;
    Ok(())
}

/// One check-and-start at a time per PR, so two clicks can't start two runs.
static PR_LOCK: LazyLock<KeyedLock> = LazyLock::new(KeyedLock::new);

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartedRereview {
    pub run_id: Uuid,
    /// True when a run over the same range was already going and nothing new started.
    pub existing: bool,
    pub from_head_sha: String,
    pub to_head_sha: String,
}

/// Shared between the run's finishing step and the task that tidies up once it ends.
#[derive(Default)]
struct RunRecord {
    audit: RereviewAudit,
    volumes: Vec<ReadVolume>,
}

fn provider_error(what: &str) -> impl FnOnce(String) -> ReviewWorkspaceError + '_ {
    move |e| {
        ReviewWorkspaceError::bad_gateway(format!("could not read {what}: {}", safe_message(&e)))
    }
}

/// Starts a re-review of what changed since the last review (or since `from`,
/// a recorded review's commit), or returns the run already going over the
/// same range. Needs the checkout, the PR's comments and who the viewer is:
/// without the comments there is nothing to judge, so a provider failure fails
/// the start rather than the run.
pub async fn start_rereview(
    state: &AppState,
    workspace_id: Uuid,
    pr_id: Uuid,
    review_deps: &dyn ReviewDeps,
    deps: &dyn RereviewDeps,
    from: Option<&str>,
) -> ReviewResult<StartedRereview> {
    let db = state.db.pool()?;
    let first = get_review_pr(db, workspace_id, pr_id).await?;
    let _guard = PR_LOCK.lock(&first.ref_key).await;
    let pr = get_review_pr(db, workspace_id, pr_id).await?;
    require_checkout(state.workspaces.root(), &pr)?;
    let since = review_since_review(state, workspace_id, pr_id, review_deps, from).await?;
    if since.from_head_sha == since.to_head_sha {
        return Err(ReviewWorkspaceError::conflict(
            "nothing has changed since that review",
        ));
    }
    let target_key = rereview_target_key(&pr.ref_key, &since.from_head_sha, &since.to_head_sha);
    let started = |run_id, existing| StartedRereview {
        run_id,
        existing,
        from_head_sha: since.from_head_sha.clone(),
        to_head_sha: since.to_head_sha.clone(),
    };
    if let Some(running) =
        latest_run_id(db, &pr.ref_key, Some("running"), Some(&target_key)).await?
    {
        return Ok(started(running, true));
    }

    let (sources, detail, viewer, settings) = tokio::join!(
        review_since_sources(state, workspace_id, pr_id, review_deps, (&since).into()),
        deps.load_detail(&pr.pr_ref),
        deps.viewer(&pr.pr_ref),
        deps.settings(),
    );
    let sources = sources?;
    let detail = detail.map_err(provider_error("the pull request's comments"))?;
    let viewer = viewer.map_err(provider_error("who you are on the provider"))?;
    let settings = settings.map_err(ReviewWorkspaceError::internal)?;

    // Removed when dropped: on any failure below, or once the run ends.
    let context = tempfile::Builder::new()
        .prefix(REREVIEW_CONTEXT_DIR_PREFIX)
        .tempdir()
        .map_err(ReviewWorkspaceError::internal)?;
    let context_dir = context.path().to_string_lossy().into_owned();
    let viewer = checked_viewer(&pr.pr_ref, viewer)?;
    let header = |path: &str| format!("diff --git a/{path} b/{path}");
    let mut write = WriteOptions::new("interdiff");
    write.header = Some(&header);
    let index = write_patch_files(context.path(), sources.sources, write)
        .await
        .map_err(|e| ReviewWorkspaceError::internal(e.to_string()))?;
    let detail = RereviewDetail::from(detail);
    let rereview_since = RereviewSince {
        from_head_sha: since.from_head_sha.clone(),
        to_head_sha: since.to_head_sha.clone(),
        rebased: since.rebased,
        base_moved: since.base_moved,
        commits: since.commits.clone(),
        removed_commits: since.removed_commits.clone(),
    };
    let reviewed_at = since.mark.created_at.to_js_string();
    let material = build_rereview_material(
        &RereviewInput {
            viewer: &viewer,
            detail: &detail,
            since: &rereview_since,
            reviewed_at: Some(&reviewed_at),
            index: &index,
            messages: &sources.messages,
        },
        &context_dir,
    );
    let write_file = |name: &str, text: &str| {
        std::fs::write(context.path().join(name), text).map_err(ReviewWorkspaceError::internal)
    };
    write_file("rereview.md", &material.context_file)?;
    write_file("index.md", &material.index_file)?;
    let reading = rereview_read_bytes(&index);
    let budget = deps.reader_budget_bytes();
    if reading > budget {
        return Err(ReviewWorkspaceError::conflict(format!(
            "what changed since the review is too much for one agent to read (about {} of \
             interdiffs, past {}); review it in the Since last review tab instead",
            size_text(reading),
            size_text(budget)
        )));
    }

    let mut limits = material.limits;
    limits.checkout_dir = Some(pr.worktree_path.clone());
    let record = Arc::new(Mutex::new(RunRecord::default()));
    let output = OutputSpec::new(rereview_answer_schema(&limits), |answer| {
        serde_json::from_value::<RereviewAnswer>(answer.clone())
            .map(|_| answer)
            .map_err(|e| e.to_string())
    });
    let meta = json!({
        "workspaceId": pr.workspace_id,
        "prId": pr.id,
        "refKey": pr.ref_key,
        "fromHeadSha": since.from_head_sha,
        "toHeadSha": since.to_head_sha,
        "comments": limits.items.len(),
        "settled": limits.settled.len(),
        "changedFiles": index.len(),
        "binaryFiles": index.iter().filter(|e| e.binary).count(),
        "truncatedFiles": index.iter().filter(|e| e.truncated).count(),
        "contextChars": material.context_file.encode_utf16().count(),
        "patchBytes": index.iter().map(|e| e.bytes).sum::<usize>(),
    });
    let max_turns = rereview_max_turns(&index);
    let finish_output = {
        let record = record.clone();
        let cwd = pr.worktree_path.clone();
        let context_dir = context_dir.clone();
        Box::new(move |answer: Value, activity: &RunActivity| {
            let answer: RereviewAnswer =
                serde_json::from_value(answer).map_err(|e| e.to_string())?;
            let counted = safe_coverage("rereview", || {
                coverage_of(
                    &index,
                    activity,
                    Where {
                        cwd: &cwd,
                        context_dir: &context_dir,
                    },
                    None,
                )
            });
            let mut record = record.lock().expect("run record lock");
            record.volumes = counted.volumes;
            let checked = checked_rereview(
                &answer,
                &limits,
                &mut record.audit,
                Some(Counted {
                    coverage: counted.coverage,
                    touched: counted.touched,
                }),
            );
            serde_json::to_value(checked).map_err(|e| e.to_string())
        }) as Box<dyn FnOnce(Value, &RunActivity) -> Result<Value, String> + Send>
    };
    let options = ClaudeRunOptions {
        kind: REREVIEW_RUN_KIND.into(),
        target_key,
        cwd: pr.worktree_path.clone(),
        prompt: material.prompt,
        policy: RunPolicy {
            add_dirs: vec![context_dir.clone()],
            agent: Some(REREVIEW_AGENT.into()),
            allowed_tools: ALLOWED_TOOLS.map(String::from).into(),
            disallowed_tools: DISALLOWED_TOOLS.map(String::from).into(),
            model: Some(settings.model.as_str().into()),
            max_turns: Some(max_turns),
            ..RunPolicy::default()
        },
        output: Some(output),
        finish_output: Some(finish_output),
        plugins: vec![PluginName::YarvisReview],
        timeout: REREVIEW_RUN_TIMEOUT,
        meta,
    };
    let handle = start_claude_run(state, options, deps.run_deps())
        .await
        .map_err(ReviewWorkspaceError::internal)?;

    let db = db.clone();
    let run_id = handle.id;
    tokio::spawn(async move {
        // The context folder goes when this task ends, whatever the outcome.
        let _context = context;
        let _ = handle.done.await;
        let RunRecord { audit, volumes } =
            std::mem::take(&mut *record.lock().expect("run record lock"));
        if let Err(e) = record_read_volumes(&db, run_id, &volumes).await {
            tracing::error!("[rereview] could not record the read volumes: {e}");
        }
        if let Err(e) = record_audit(&db, run_id, &audit).await {
            tracing::error!("[rereview] could not record the audit: {e}");
        }
    });
    Ok(started(run_id, false))
}

/// The facts the warning before a re-review states.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RereviewSize {
    pub files: usize,
    pub changed_lines: u64,
    /// Files with no text interdiff.
    pub binary: Vec<String>,
    /// Files with a version too large to compare, so no interdiff.
    pub no_interdiff: Vec<String>,
    /// Bulk the agent only skims.
    pub skimmed: Vec<String>,
    /// About how much interdiff the one agent would read.
    pub read_bytes: u64,
    /// Past what one agent can hold: the run refuses to start.
    pub over_agent_budget: bool,
    pub estimated_cost_usd: f64,
    pub budget_usd: f64,
    pub over_budget: bool,
}

/// [`RereviewSize`] for the range from the last review (or `from`) to the
/// head, from the since-review listing's counts (cached once the tab has shown
/// it) and the same bulk rule the run uses.
async fn rereview_size(
    state: &AppState,
    workspace_id: Uuid,
    pr_id: Uuid,
    review_deps: &dyn ReviewDeps,
    settings: &RereviewRunConfig,
    reader_budget_bytes: usize,
    from: Option<&str>,
) -> ReviewResult<RereviewSize> {
    let since = review_since_review(state, workspace_id, pr_id, review_deps, from).await?;
    let ready = require_ready_pr(state, workspace_id, pr_id, review_deps).await?;
    let paths: Vec<String> = since.files.iter().map(|f| f.path.clone()).collect();
    let bulk = classify_bulk(
        state,
        &ready.runners,
        &ready.clone_path,
        &since.to_merge_base,
        &since.to_head_sha,
        &paths,
    )
    .await;
    let skims = |path: &str| bulk.get(path).is_some_and(|b| b.skim.is_some());
    let text: Vec<_> = since
        .files
        .iter()
        .filter(|f| !f.binary && !f.too_large)
        .collect();
    let read_bytes: u64 = text
        .iter()
        .map(|f| {
            let sized = SizedFile {
                path: f.path.clone(),
                binary: false,
                additions: f.additions,
                deletions: f.deletions,
            };
            sized_file_bytes(&sized, false, skims(&f.path), PatchSizing::DEFAULT)
        })
        .sum();
    let estimated_cost_usd = estimate_run_cost_usd(settings.model, read_bytes);
    Ok(RereviewSize {
        files: since.files.len(),
        changed_lines: text.iter().map(|f| f.additions + f.deletions).sum(),
        binary: since
            .files
            .iter()
            .filter(|f| f.binary)
            .map(|f| f.path.clone())
            .collect(),
        no_interdiff: since
            .files
            .iter()
            .filter(|f| f.too_large)
            .map(|f| f.path.clone())
            .collect(),
        skimmed: text
            .iter()
            .filter(|f| skims(&f.path))
            .map(|f| f.path.clone())
            .collect(),
        read_bytes,
        over_agent_budget: read_bytes > reader_budget_bytes as u64,
        estimated_cost_usd,
        budget_usd: settings.max_budget_usd,
        over_budget: estimated_cost_usd > settings.max_budget_usd,
    })
}

/// A run with the range it covered, from its meta.
fn with_range(run: &AgentRunSummary) -> Value {
    let mut body = json!(run);
    let range = |key: &str| run.meta.get(key).cloned().unwrap_or(Value::Null);
    body["fromHeadSha"] = range("fromHeadSha");
    body["toHeadSha"] = range("toHeadSha");
    body
}

/// The PR's most recent re-review and last good one, and whether either covers
/// the range now. Without `from`, the last review is read as `since-review`
/// reads it, provider reviews included.
///
/// `run` is the newest run, with its range and whether it is live here;
/// `lastSucceeded` the newest that finished with an answer, so a failed or
/// cancelled re-run doesn't hide the last good one; `size` what a re-review
/// of the range now would read and cost, `null` when it can't be sized.
pub async fn latest_rereview(
    state: &AppState,
    workspace_id: Uuid,
    pr_id: Uuid,
    review_deps: &dyn ReviewDeps,
    deps: &dyn RereviewDeps,
    from: Option<&str>,
) -> ReviewResult<Value> {
    let db = state.db.pool()?;
    let pr = get_review_pr(db, workspace_id, pr_id).await?;
    let mut size = None;
    if pr.status == "ready" {
        // A failure (no review recorded, say) only costs the warning.
        let sized = match deps.settings().await {
            Ok(settings) => {
                rereview_size(
                    state,
                    workspace_id,
                    pr_id,
                    review_deps,
                    &settings,
                    deps.reader_budget_bytes(),
                    from,
                )
                .await
            }
            Err(e) => Err(ReviewWorkspaceError::internal(e)),
        };
        match sized {
            Ok(s) => size = Some(s),
            Err(e) if e.status().is_none() => {
                tracing::error!(
                    "[rereview] could not size the re-review: {}",
                    safe_message(&e)
                );
            }
            Err(_) => {}
        }
    }
    let from_head_sha = match from {
        Some(from) => Some(from.to_string()),
        None => latest_mark(state, &pr.pr_ref, review_deps)
            .await?
            .map(|m| m.head_sha),
    };
    let current_key = match (&from_head_sha, &pr.head_sha) {
        (Some(from), Some(head)) => Some(rereview_target_key(&pr.ref_key, from, head)),
        _ => None,
    };
    let run = match latest_run_id(db, &pr.ref_key, None, None).await? {
        Some(id) => get_agent_run_summary(db, id).await?,
        None => None,
    };
    let succeeded = match &run {
        Some(run) if run.status == "succeeded" => Some(run.clone()),
        _ => match latest_run_id(db, &pr.ref_key, Some("succeeded"), None).await? {
            Some(id) => get_agent_run_summary(db, id).await?,
            None => None,
        },
    };
    let covers = |run: &AgentRunSummary| current_key.as_deref() == Some(run.target_key.as_str());
    let registry = &state.agent_runs.registry;
    Ok(json!({
        "run": run.as_ref().map(|r| {
            let mut body = with_range(r);
            body["live"] = json!(registry.is_live(&r.id.to_string()));
            body
        }),
        "fromHeadSha": from_head_sha,
        "headSha": pr.head_sha,
        "current": run.as_ref().is_some_and(covers),
        "lastSucceeded": succeeded.as_ref().map(|r| {
            let ranged = with_range(r);
            json!({
                "run": json!(r),
                "fromHeadSha": ranged["fromHeadSha"],
                "toHeadSha": ranged["toHeadSha"],
                "current": covers(r),
            })
        }),
        "size": size,
    }))
}

/// Records that the user opened a PR's Since last review tab, which lets the
/// `pr-updates` job start another "What's changed" run for it. A PR the job
/// doesn't watch has no row, and nothing is written. Belongs to `review_prep`
/// (`sidecar/src/reviewPrep/seen.ts`), which is not ported yet.
async fn note_since_review_tab_opened(db: &PgPool, ref_key: &str) -> sqlx::Result<()> {
    sqlx::query("UPDATE pr_update_watches SET tab_opened_at = now() WHERE ref_key = $1")
        .bind(ref_key)
        .execute(db)
        .await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------

/// The re-review routes, merged into `review_workspaces::routes::router`. A
/// test layers an `Extension<Arc<dyn RereviewDeps>>` over them to fake the
/// provider and `claude`.
pub fn router() -> Router<AppState> {
    Router::new().route(
        "/{id}/prs/{pr_id}/rereview",
        get(latest_route).post(start_route),
    )
}

type DepsOverride = Option<Extension<Arc<dyn RereviewDeps>>>;

fn deps_of(state: &AppState, over: DepsOverride) -> Arc<dyn RereviewDeps> {
    match over {
        Some(Extension(deps)) => deps,
        None => Arc::new(DefaultRereviewDeps {
            state: state.clone(),
        }),
    }
}

/// Starts the "What's changed" re-review over what changed since the last
/// review (or `?from=<sha>`), or answers with the run already going over the
/// same range. Followed on `/api/agent-runs/{runId}/events`.
async fn start_route(
    AxumState(state): AxumState<AppState>,
    Path((id, pr_id)): Path<(String, String)>,
    over: DepsOverride,
    query: QueryPairs,
) -> ApiResult<Response> {
    let (id, pr_id) = pr_ids(&id, &pr_id)?;
    let from = from_query(&query)?;
    let deps = deps_of(&state, over);
    let review = review_deps(&state);
    let started = start_rereview(
        &state,
        id,
        pr_id,
        review.as_ref(),
        deps.as_ref(),
        from.as_deref(),
    )
    .await
    .map_err(fail)?;
    let status = if started.existing {
        StatusCode::OK
    } else {
        StatusCode::ACCEPTED
    };
    Ok((status, Json(json!(started))).into_response())
}

/// The PR's latest re-review and last good one, and whether each covers the
/// range from the last review (or `?from=`) to the head now.
async fn latest_route(
    AxumState(state): AxumState<AppState>,
    Path((id, pr_id)): Path<(String, String)>,
    over: DepsOverride,
    query: QueryPairs,
) -> ApiResult<Json<Value>> {
    let (id, pr_id) = pr_ids(&id, &pr_id)?;
    let from = from_query(&query)?;
    let deps = deps_of(&state, over);
    let review = review_deps(&state);
    let latest = latest_rereview(
        &state,
        id,
        pr_id,
        review.as_ref(),
        deps.as_ref(),
        from.as_deref(),
    )
    .await
    .map_err(fail)?;
    // Only the Since last review tab reads this, so a read means the user opened it.
    let db = state.db.pool()?;
    let pr = get_review_pr(db, id, pr_id).await.map_err(fail)?;
    if let Err(e) = note_since_review_tab_opened(db, &pr.ref_key).await {
        tracing::warn!("[rereview] could not note the tab was opened: {e}");
    }
    Ok(Json(latest))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_send<T: Send>(_: T) {}

    /// The routes run these on a multi-threaded runtime, so they must be Send.
    #[allow(dead_code, unreachable_code, clippy::diverging_sub_expression)]
    fn futures_are_send(state: AppState, deps: Arc<dyn RereviewDeps>) {
        let review = review_deps(&state);
        let id = Uuid::nil();
        assert_send(start_rereview(
            &state,
            id,
            id,
            review.as_ref(),
            deps.as_ref(),
            None,
        ));
        assert_send(latest_rereview(
            &state,
            id,
            id,
            review.as_ref(),
            deps.as_ref(),
            None,
        ));
    }
}
