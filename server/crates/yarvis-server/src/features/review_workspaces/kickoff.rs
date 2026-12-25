//! Starting a PR's verification report from somewhere other than its review
//! workspace, such as the assistant. It finds or makes the workspace, waits
//! for the checkout in the background, and reports back through the
//! attention bell, since whoever asked has usually moved on by the time the
//! report is written.
//!
//! The in-flight state here is per server. A chat turn runs in one instance,
//! and `start_verification` joins a section's run that another instance
//! already has going.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::json;
use tokio::task::JoinHandle;
use uuid::Uuid;

use super::checklist::{ChecklistItem, verification_checklist};
use super::service::{
    ReviewDeps, ReviewResult, ReviewWorkspaceError, ReviewWorkspacePr, WORKSPACE_ACTIVE,
    create_review_workspace, get_review_pr, list_review_workspaces, locator_for, resume_if_stalled,
    review_deps,
};
use super::verification::run::{
    DefaultVerificationDeps, StartVerificationOptions, VerificationDeps, start_verification,
};
use super::verification::second_opinion::is_judged;
use super::verification::{ReportSection, VerificationSize, normalize_sections};
use crate::AppState;
use crate::features::agent_runs::service::get_agent_run_summary;
use crate::features::attention::service::{
    AttentionCategory, AttentionKind, AttentionScope, AttentionSource, AttentionStatus,
    NewAttention, clear_attention_scope, create_attention,
};
use crate::features::lib::keyed_lock::KeyedLock;
use crate::features::pr::models::{RunChoice, over_budget};
use crate::features::pr::types::PrRef;
use crate::features::workspaces::service::find_repo_for_pr;

/// Longest the background wait gives a clone and checkout before giving up.
pub const CHECKOUT_WAIT: Duration = Duration::from_secs(15 * 60);
const CHECKOUT_POLL: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Default)]
pub struct KickoffOptions {
    pub sections: Option<Vec<ReportSection>>,
    /// The user agreed, after being told why, to a run that needs their go-ahead.
    pub confirmed: bool,
    /// Run the sections again even where they have a result for the PR's
    /// current head.
    pub rerun: bool,
    /// The caller reports the outcome itself (the verification queue), so no
    /// bell rings for this PR.
    pub quiet: bool,
    /// A model or effort for every section started, over the user's settings.
    pub choice: RunChoice,
    /// The user asked for this run, rather than review prep starting it.
    pub user_asked: bool,
}

/// What a kickoff and the queue need beyond the state: the review and
/// verification dependencies (a test's, else the real ones), and how often
/// and how long to wait for a checkout.
#[derive(Clone)]
pub struct KickoffDeps {
    pub review: Arc<dyn ReviewDeps>,
    pub verification: Arc<dyn VerificationDeps>,
    pub poll: Duration,
    pub wait: Duration,
}

impl KickoffDeps {
    pub fn for_state(state: &AppState) -> Self {
        let rw = &state.review_workspaces;
        Self {
            review: review_deps(state),
            verification: rw.verification_deps.clone().unwrap_or_else(|| {
                Arc::new(DefaultVerificationDeps {
                    state: state.clone(),
                })
            }),
            poll: rw.kickoff_timing.poll,
            wait: rw.kickoff_timing.wait,
        }
    }
}

/// How often a background wait looks at the checkout, and for how long.
/// Tests shorten both.
#[derive(Debug, Clone, Copy)]
pub struct KickoffTiming {
    pub poll: Duration,
    pub wait: Duration,
}

impl Default for KickoffTiming {
    fn default() -> Self {
        Self {
            poll: CHECKOUT_POLL,
            wait: CHECKOUT_WAIT,
        }
    }
}

/// Per-server kickoff state, on `review_workspaces::State`.
#[derive(Clone, Default)]
pub struct Kickoffs {
    /// Serializes find-or-create per PR, so two quick asks share one workspace.
    lock: KeyedLock,
    /// The options each background wait will start with, by PR. A later ask
    /// replaces them, so the sections or re-run it names aren't lost.
    checkout_waits: Arc<Mutex<HashMap<String, KickoffOptions>>>,
    /// Checkout waits and completion bells still going, so tests can wait
    /// them out.
    background: Arc<Mutex<Vec<JoinHandle<()>>>>,
}

impl Kickoffs {
    fn waits(&self) -> std::sync::MutexGuard<'_, HashMap<String, KickoffOptions>> {
        self.checkout_waits
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    fn in_background(&self, work: impl std::future::Future<Output = ()> + Send + 'static) {
        let handle = tokio::spawn(work);
        let mut background = self.background.lock().unwrap_or_else(|e| e.into_inner());
        background.retain(|h| !h.is_finished());
        background.push(handle);
    }

    /// Resolves once every checkout wait and completion bell started here has
    /// ended. For tests: one left running writes into the next test's rows.
    pub async fn settled(&self) {
        loop {
            let handles: Vec<JoinHandle<()>> =
                std::mem::take(&mut *self.background.lock().unwrap_or_else(|e| e.into_inner()));
            if handles.is_empty() {
                return;
            }
            for handle in handles {
                let _ = handle.await;
            }
        }
    }
}

/// The size facts the model gets to relay. The file lists in
/// [`VerificationSize`] are left out: they are paths the PR's author chose.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SizeSummary {
    pub files: usize,
    pub changed_lines: u64,
    pub large: bool,
    pub over_budget: bool,
    pub estimated_cost_usd: f64,
    /// How much of the estimate is the claim ledger's extra agents.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claim_ledger_extra_usd: Option<f64>,
    /// Left out when the user set none, so the model has no budget to quote.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub budget_usd: Option<f64>,
}

/// The size facts, with the estimate for the sections about to run, on the
/// model the run picked, rather than for the defaults.
fn summarize(
    size: &VerificationSize,
    sections: &[ReportSection],
    choice: &RunChoice,
) -> SizeSummary {
    let estimated_cost_usd = size.cost_of(sections, choice.model);
    SizeSummary {
        files: size.files,
        changed_lines: size.changed_lines,
        large: size.large,
        over_budget: over_budget(estimated_cost_usd, size.budget_usd),
        estimated_cost_usd,
        claim_ledger_extra_usd: size.ledger_extra(sections, choice.model),
        budget_usd: size.budget_usd,
    }
}

/// Why a run waits for the user: a large PR, an estimate over their budget for
/// the sections about to run, a PR that couldn't be sized, or a repo the user
/// never registered, since the name may have come from text someone else
/// wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConfirmReason {
    Large,
    OverBudget,
    Unsized,
    UnregisteredRepo,
}

/// What happened to each section asked for, so the model can say which ones run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SectionOutcomes {
    pub started: Vec<ReportSection>,
    /// Already had a run going, which they joined.
    pub running: Vec<ReportSection>,
    /// Already had a result for the PR's current head.
    pub current: Vec<ReportSection>,
    /// Their run couldn't start.
    pub failed: Vec<ReportSection>,
}

/// Each section runs on its own. `run_ids` are the runs behind the sections
/// started or running; a run from before sections ran on their own covers
/// several.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Ran {
    pub workspace_id: Uuid,
    pub pr_id: Uuid,
    pub run_ids: Vec<Uuid>,
    pub sections: SectionOutcomes,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub enum KickoffResult {
    Started(Ran),
    /// No section was started: each already has a run going, or a current result.
    AlreadyRunning(Ran),
    /// Every section asked for already has a result for the PR's current head.
    Exists(Ran),
    /// The checkout isn't ready yet; the report starts on its own once it is.
    #[serde(rename_all = "camelCase")]
    WaitingForCheckout {
        workspace_id: Uuid,
        pr_id: Uuid,
        created_workspace: bool,
    },
    #[serde(rename_all = "camelCase")]
    NeedsConfirmation {
        reason: ConfirmReason,
        /// `None` before a workspace exists, for an unregistered repo.
        workspace_id: Option<Uuid>,
        pr_id: Option<Uuid>,
        size: Option<SizeSummary>,
    },
    Error {
        error: String,
    },
}

/// The active review workspace already holding `pr_ref`, most recently
/// opened first.
pub async fn find_review_workspace_pr(
    state: &AppState,
    pr_ref: &PrRef,
) -> ReviewResult<Option<(Uuid, Uuid)>> {
    let key = pr_ref.key();
    for ws in list_review_workspaces(state.db.pool()?, false).await? {
        if ws.workspace.status != WORKSPACE_ACTIVE {
            continue;
        }
        if let Some(pr) = ws.prs.iter().find(|p| p.0.ref_key == key) {
            return Ok(Some((ws.workspace.id, pr.0.id)));
        }
    }
    Ok(None)
}

/// "repo#12", the name the PRs tab gives a review workspace it creates.
pub fn short_pr_name(pr_ref: &PrRef) -> String {
    match pr_ref {
        PrRef::Github { repo, number, .. } => format!("{repo}#{number}"),
        PrRef::Azure { repo, pr_id, .. } => format!("{repo}#{pr_id}"),
    }
}

fn pr_name(pr: &ReviewWorkspacePr) -> String {
    let title = pr.title.trim();
    if title.is_empty() {
        pr.ref_key.clone()
    } else {
        title.to_string()
    }
}

fn session_key_for(pr: &ReviewWorkspacePr) -> String {
    format!("pr-verification:{}", pr.ref_key)
}

/// Starts the verification report for `pr_ref`, with the state's deps.
pub async fn kick_off_verification(
    state: &AppState,
    pr_ref: &PrRef,
    options: KickoffOptions,
) -> ReviewResult<KickoffResult> {
    kick_off_verification_with(state, pr_ref, options, &KickoffDeps::for_state(state)).await
}

/// Starts the verification report for `pr_ref`, or says why it didn't.
pub async fn kick_off_verification_with(
    state: &AppState,
    pr_ref: &PrRef,
    options: KickoffOptions,
    deps: &KickoffDeps,
) -> ReviewResult<KickoffResult> {
    let kickoffs = &state.review_workspaces.kickoffs;
    let _guard = kickoffs.lock.lock(&pr_ref.key()).await;
    let db = state.db.pool()?;
    let mut created_workspace = false;
    let (workspace_id, pr_id) = match find_review_workspace_pr(state, pr_ref).await? {
        Some(found) => found,
        None => {
            let registered = find_repo_for_pr(db, &locator_for(pr_ref)).await?.is_some();
            if !options.confirmed && !registered {
                return Ok(KickoffResult::NeedsConfirmation {
                    reason: ConfirmReason::UnregisteredRepo,
                    workspace_id: None,
                    pr_id: None,
                    size: None,
                });
            }
            let ws = create_review_workspace(
                state,
                &short_pr_name(pr_ref),
                std::slice::from_ref(pr_ref),
                None,
                &deps.review,
            )
            .await?;
            let Some(pr) = ws.prs.first() else {
                return Ok(KickoffResult::Error {
                    error: "the review workspace was created without the PR".into(),
                });
            };
            created_workspace = true;
            (ws.workspace.id, pr.id)
        }
    };

    let pr = get_review_pr(db, workspace_id, pr_id).await?;
    // The reason is in the attention item and the workspace's log. It quotes
    // git, which can echo the author's branch name, so the model doesn't get it.
    if pr.has_checkout_failed() {
        return Ok(KickoffResult::Error {
            error: "the checkout failed; open the PR's review workspace to see why and retry"
                .into(),
        });
    }
    if pr.is_checked_out() {
        return start_report(state, &pr, &options, deps).await;
    }

    let already_waiting = kickoffs.waits().contains_key(&pr.ref_key);
    // Before the entry is set, so a failure here leaves no wait that isn't running.
    if !already_waiting {
        resume_if_stalled(state, &pr, &deps.review).await?;
    }
    // Never `confirmed`: nobody has seen the PR's size yet, so a yes given now
    // (to an unregistered repo) can't also be a yes to its cost.
    kickoffs.waits().insert(
        pr.ref_key.clone(),
        KickoffOptions {
            confirmed: false,
            ..options
        },
    );
    if !already_waiting {
        let state = state.clone();
        let deps = deps.clone();
        let key = pr.ref_key.clone();
        let pr = pr.clone();
        kickoffs.in_background(async move {
            start_when_checked_out(&state, pr, &deps).await;
            state.review_workspaces.kickoffs.waits().remove(&key);
        });
    }
    Ok(KickoffResult::WaitingForCheckout {
        workspace_id,
        pr_id,
        created_workspace,
    })
}

async fn start_report(
    state: &AppState,
    pr: &ReviewWorkspacePr,
    options: &KickoffOptions,
    deps: &KickoffDeps,
) -> ReviewResult<KickoffResult> {
    let db = state.db.pool()?;
    let (workspace_id, pr_id) = (pr.workspace_id, pr.id);
    let registry = &state.agent_runs.registry;
    let checklist = verification_checklist(
        state,
        workspace_id,
        pr_id,
        deps.review.as_ref(),
        deps.verification.as_ref(),
        |id| registry.is_live(&id.to_string()),
    )
    .await?;
    let asked = normalize_sections(options.sections.as_deref(), &checklist.default_sections);
    let items: Vec<_> = checklist
        .items
        .iter()
        .filter(|item| asked.contains(&item.section))
        .collect();
    // Any instance's run counts, as it does for start_verification, which joins it.
    let running: Vec<&ChecklistItem> = items.iter().copied().filter(|i| is_running(i)).collect();
    let current: Vec<&ChecklistItem> = items
        .iter()
        .copied()
        .filter(|i| !is_running(i) && is_current(i, &checklist.items))
        .collect();
    let mut pending: Vec<ReportSection> = items
        .iter()
        .filter(|i| !is_running(i) && (options.rerun || !is_current(i, &checklist.items)))
        .map(|i| i.section)
        .collect();
    // The checklist leaves out a second opinion that is off. start_verification
    // refuses it with the reason, rather than the ask being dropped here.
    pending.extend(
        asked
            .iter()
            .filter(|s| !items.iter().any(|i| i.section == **s)),
    );
    let mut outcomes = SectionOutcomes {
        running: running.iter().map(|item| item.section).collect(),
        current: if options.rerun {
            Vec::new()
        } else {
            current.iter().map(|item| item.section).collect()
        },
        ..SectionOutcomes::default()
    };
    let running_ids: Vec<Uuid> = running
        .iter()
        .filter_map(|item| item.latest.as_ref().map(|run| run.id))
        .collect();

    if pending.is_empty() {
        let mut run_ids = running_ids.clone();
        run_ids.extend(
            current
                .iter()
                .filter_map(|item| item.result.as_ref().map(|run| run.id)),
        );
        dedupe(&mut run_ids);
        let ran = Ran {
            workspace_id,
            pr_id,
            run_ids,
            sections: outcomes,
        };
        return Ok(if running.is_empty() {
            KickoffResult::Exists(ran)
        } else {
            KickoffResult::AlreadyRunning(ran)
        });
    }
    if !options.confirmed {
        let summary = checklist
            .size
            .as_ref()
            .map(|size| summarize(size, &pending, &options.choice));
        let reason = match &summary {
            None => Some(ConfirmReason::Unsized),
            Some(s) if s.large => Some(ConfirmReason::Large),
            Some(s) if s.over_budget => Some(ConfirmReason::OverBudget),
            Some(_) => None,
        };
        if let Some(reason) = reason {
            return Ok(KickoffResult::NeedsConfirmation {
                reason,
                workspace_id: Some(workspace_id),
                pr_id: Some(pr_id),
                size: summary,
            });
        }
    }
    // An earlier failure's bell item would otherwise sit beside this run's result.
    let session_key = session_key_for(pr);
    clear_attention_scope(
        db,
        AttentionScope {
            session_key: Some(&session_key),
            workspace_id: None,
        },
        AttentionStatus::Resolved,
    )
    .await?;
    let started = start_verification(
        state,
        workspace_id,
        pr_id,
        deps.review.as_ref(),
        deps.verification.as_ref(),
        StartVerificationOptions {
            sections: Some(pending),
            choice: options.choice,
            user_asked: options.user_asked,
            ..StartVerificationOptions::default()
        },
    )
    .await?;
    // Only follow runs this call started. One already going was started by an
    // earlier ask, which follows it, or from the tab, where the user is watching.
    let fresh: Vec<_> = started.runs.iter().filter(|r| !r.existing).collect();
    if (!fresh.is_empty() || !started.failed.is_empty()) && !options.quiet {
        let state = state.clone();
        let pr = pr.clone();
        let run_ids: Vec<Uuid> = fresh.iter().map(|r| r.run_id).collect();
        let not_started = started.failed.len();
        state
            .review_workspaces
            .kickoffs
            .clone()
            .in_background(async move {
                notify_when_done(&state, &pr, &run_ids, not_started).await;
            });
    }
    outcomes.started = fresh.iter().map(|r| r.section).collect();
    outcomes.running.extend(
        started
            .runs
            .iter()
            .filter(|r| r.existing)
            .map(|r| r.section),
    );
    outcomes.failed = started.failed.iter().map(|f| f.section).collect();
    let mut run_ids = running_ids;
    run_ids.extend(started.runs.iter().map(|r| r.run_id));
    dedupe(&mut run_ids);
    let ran = Ran {
        workspace_id,
        pr_id,
        run_ids,
        sections: outcomes,
    };
    Ok(if fresh.is_empty() {
        KickoffResult::AlreadyRunning(ran)
    } else {
        KickoffResult::Started(ran)
    })
}

fn is_running(item: &ChecklistItem) -> bool {
    item.latest
        .as_ref()
        .is_some_and(|run| run.status == "running")
}

/// Whether an item's result still stands. A second opinion also goes out of date
/// when a check it judges has run again, even on the same commit.
fn is_current(item: &ChecklistItem, all: &[ChecklistItem]) -> bool {
    let Some(run) = item.result.as_ref().filter(|run| run.current) else {
        return false;
    };
    item.section != ReportSection::SecondOpinion
        || !all
            .iter()
            .filter(|other| is_judged(other.section))
            .filter_map(|other| other.result.as_ref())
            .any(|other| other.started_at > run.started_at)
}

fn dedupe(ids: &mut Vec<Uuid>) {
    let mut seen = std::collections::HashSet::new();
    ids.retain(|id| seen.insert(*id));
}

const NOT_STARTED: &str = "Verification report not started";

/// Polls until the PR is checked out, then starts the report with the latest
/// ask's options.
async fn start_when_checked_out(state: &AppState, initial: ReviewWorkspacePr, deps: &KickoffDeps) {
    let deadline = Instant::now() + deps.wait;
    let mut pr = initial;
    let outcome: ReviewResult<()> = async {
        while !pr.is_checked_out() {
            if pr.has_checkout_failed() {
                // git's message can echo the author's branch name; the
                // workspace shows it.
                notify(
                    state,
                    &pr,
                    AttentionKind::Error,
                    NOT_STARTED,
                    Some("The checkout failed. Open the review workspace to see why and retry."),
                )
                .await?;
                return Ok(());
            }
            if Instant::now() > deadline {
                notify(
                    state,
                    &pr,
                    AttentionKind::Error,
                    NOT_STARTED,
                    Some("The checkout didn't finish. Open the review workspace to retry it."),
                )
                .await?;
                return Ok(());
            }
            tokio::time::sleep(deps.poll).await;
            pr = get_review_pr(state.db.pool()?, pr.workspace_id, pr.id).await?;
        }
        let options = state
            .review_workspaces
            .kickoffs
            .waits()
            .get(&pr.ref_key)
            .cloned()
            .unwrap_or_default();
        let result = start_report(state, &pr, &options, deps).await?;
        if let KickoffResult::NeedsConfirmation { size, reason, .. } = &result
            && !options.quiet
        {
            notify(
                state,
                &pr,
                AttentionKind::Info,
                "Verification report needs your go-ahead",
                Some(&go_ahead_detail(*reason, size.as_ref())),
            )
            .await?;
        }
        Ok(())
    }
    .await;
    if let Err(e) = outcome {
        tracing::error!("[verification] background start failed: {e}");
        let _ = notify(
            state,
            &pr,
            AttentionKind::Error,
            NOT_STARTED,
            Some("Starting the report failed. See Settings → Diagnostics."),
        )
        .await;
    }
}

fn go_ahead_detail(reason: ConfirmReason, size: Option<&SizeSummary>) -> String {
    let ask = "Run it from the review workspace, or ask again and confirm.";
    let Some(size) = size else {
        return format!("Its size couldn't be worked out. {ask}");
    };
    let why = if reason == ConfirmReason::Large {
        "It's a large PR"
    } else {
        "It's over your budget"
    };
    let budget = size
        .budget_usd
        .map(|b| format!(" against a ${b:.2} budget"))
        .unwrap_or_default();
    let ledger = size
        .claim_ledger_extra_usd
        .map(|usd| format!(", ${usd:.2} of it for the claim ledger's extra agents"))
        .unwrap_or_default();
    format!(
        "{why}: {} files, {} changed lines, about ${:.2}{budget}{ledger}. {ask}",
        size.files, size.changed_lines, size.estimated_cost_usd
    )
}

/// Waits for a run this server is running to end. A run another instance
/// runs, or one already over, returns at once.
pub async fn follow_to_end(state: &AppState, run_id: Uuid) {
    if let Some(mut events) = state.agent_runs.registry.follow(&run_id.to_string()) {
        while events.recv().await.is_some() {}
    }
}

/// Rings the bell once every run this module started has ended; whoever
/// asked has usually moved on. A section whose run couldn't start counts as
/// failed, so a report missing it is never announced as ready.
async fn notify_when_done(
    state: &AppState,
    pr: &ReviewWorkspacePr,
    run_ids: &[Uuid],
    not_started: usize,
) {
    let outcome: ReviewResult<()> = async {
        // A run's row is written before the registry lets it go.
        futures_util::future::join_all(run_ids.iter().map(|id| follow_to_end(state, *id))).await;
        let db = state.db.pool()?;
        let mut statuses = Vec::new();
        for id in run_ids {
            statuses.push(get_agent_run_summary(db, *id).await?.map(|run| run.status));
        }
        let failed = statuses
            .iter()
            .filter(|s| s.as_deref() == Some("failed"))
            .count()
            + not_started;
        let total = run_ids.len() + not_started;
        if failed == 0 && statuses.iter().all(|s| s.as_deref() == Some("succeeded")) {
            notify(
                state,
                pr,
                AttentionKind::Completed,
                "Verification report ready",
                None,
            )
            .await?;
        } else if failed > 0 {
            // A run's error can quote what the agent read, so the bell gets a fixed line.
            let which = if total == 1 {
                "The check".to_string()
            } else {
                format!("{failed} of the {total} checks")
            };
            notify(
                state,
                pr,
                AttentionKind::Error,
                "Verification report failed",
                Some(&format!(
                    "{which} failed. Open the review workspace to see why."
                )),
            )
            .await?;
        } else if statuses
            .iter()
            .any(|s| !matches!(s.as_deref(), Some("succeeded" | "cancelled")))
        {
            // The rest were cancelled, which the user did and needs no bell,
            // or ended some way a run shouldn't, which is logged.
            tracing::error!("[verification] runs {run_ids:?} ended as {statuses:?}; not notifying");
        }
        Ok(())
    }
    .await;
    if let Err(e) = outcome {
        tracing::error!("[verification] could not report the runs' end: {e}");
    }
}

/// The PR's title is the author's text, so it goes in the body, never the
/// title, where it could pose as an app alert.
async fn notify(
    state: &AppState,
    pr: &ReviewWorkspacePr,
    kind: AttentionKind,
    title: &str,
    detail: Option<&str>,
) -> ReviewResult<()> {
    let name = pr_name(pr);
    create_attention(
        state.db.pool()?,
        NewAttention {
            session_key: Some(session_key_for(pr)),
            body: Some(match detail {
                Some(detail) => format!("{name}: {detail}"),
                None => name,
            }),
            nav_target: Some(json!({
                "type": "review-workspace",
                "workspaceId": pr.workspace_id,
                "prId": pr.id,
                "tab": "verification",
            })),
            ..NewAttention::new(
                AttentionSource::System,
                kind,
                AttentionCategory::Review,
                title,
            )
        },
    )
    .await
    .map_err(ReviewWorkspaceError::from)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_go_ahead_says_how_much_of_the_cost_is_the_claim_ledgers() {
        let size = |claim_ledger_extra_usd| SizeSummary {
            files: 3,
            changed_lines: 40,
            large: true,
            over_budget: false,
            estimated_cost_usd: 2.0,
            claim_ledger_extra_usd,
            budget_usd: None,
        };
        let with = go_ahead_detail(ConfirmReason::Large, Some(&size(Some(0.5))));
        assert!(
            with.contains("about $2.00, $0.50 of it for the claim ledger's extra agents."),
            "{with}"
        );
        let without = go_ahead_detail(ConfirmReason::Large, Some(&size(None)));
        assert!(without.contains("about $2.00. "), "{without}");
    }
}
