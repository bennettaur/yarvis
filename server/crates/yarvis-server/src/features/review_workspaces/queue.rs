//! Verifying several pull requests in turn, such as a stack or a list the
//! user names to the assistant. Each PR's checks are a dozen Claude Code runs
//! at once, so the queue starts one PR's checks only after the last PR's have
//! ended, runs one queue at a time, and rings the bell once at the end with
//! how each went.
//!
//! The queue is per server, like the kickoff it is built on: a chat turn runs
//! in one instance, and `start_verification` still refuses a second run of a
//! section across instances.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::Serialize;
use uuid::Uuid;

use super::agent_context::plural;
use super::kickoff::{
    ConfirmReason, KickoffDeps, KickoffOptions, KickoffResult, Ran, SectionOutcomes,
    kick_off_verification_with, run_end, second_opinion_after, short_pr_name,
};
use super::service::{ReviewResult, ReviewWorkspaceError, get_review_pr};
use super::verification::{REPORT_SECTIONS, ReportSection, default_sections};
use crate::AppState;
use crate::features::attention::service::{
    AttentionCategory, AttentionKind, AttentionSource, NewAttention, create_attention,
};
use crate::features::pr::models::RunChoice;
use crate::features::pr::types::PrRef;

/// The named sets of sections, so "a quick look" or "a security pass" means
/// the same every time.
pub const VERIFICATION_PRESETS: [&str; 4] = ["quick", "security", "standard", "full"];

/// A preset's sections, or `None` for a name that isn't one.
pub fn verification_preset(name: &str) -> Option<Vec<ReportSection>> {
    use ReportSection::*;
    match name {
        // What the PR does, what it is made of, and how risky it is.
        "quick" => Some(vec![Summary, ChangeMap, Risk]),
        // Whether it is safe to merge: claims, risk, malicious intent, security, rollout,
        // external services and tests.
        "security" => Some(vec![
            Claims,
            Risk,
            Malice,
            Security,
            Rollout,
            ExternalServices,
            Tests,
        ]),
        // What runs when nothing is picked and the repo has no checks of its own set.
        "standard" => Some(default_sections()),
        // Every section that can start together, the flow diagram included. The
        // second opinion judges the others' results, so it follows them by itself.
        "full" => Some(
            REPORT_SECTIONS
                .into_iter()
                .filter(|s| *s != SecondOpinion)
                .collect(),
        ),
        _ => None,
    }
}

/// Most PRs one queue takes: a deep stack, or a morning's review list.
pub const MAX_QUEUE_PRS: usize = 10;
/// Finished queues kept for status questions; the oldest go first. A running
/// one is never dropped.
const MAX_KEPT_QUEUES: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum QueueItemState {
    Waiting,
    Running,
    Done,
    Failed,
    NeedsConfirmation,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct QueueItem {
    #[serde(rename = "ref")]
    pub pr_ref: PrRef,
    /// "repo#12": built from the ref, never the PR's title, which its author wrote.
    pub name: String,
    pub state: QueueItemState,
    /// Why it failed or needs a go-ahead, in Yarvis's words.
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VerificationQueue {
    pub id: Uuid,
    pub sections: Vec<ReportSection>,
    /// The model or effort every PR's checks run on, over the user's settings.
    #[serde(rename = "override")]
    pub choice: RunChoice,
    pub items: Vec<QueueItem>,
    pub finished: bool,
    pub cancelled: bool,
    /// The runs of the PR being checked now, so cancelling can stop them.
    pub current_run_ids: Vec<Uuid>,
}

type Shared = Arc<Mutex<VerificationQueue>>;

/// This server's queues, oldest first.
#[derive(Clone, Default)]
pub struct Queues(Arc<Mutex<Vec<Shared>>>);

fn locked<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Queues {
    fn find(&self, id: Uuid) -> Option<Shared> {
        locked(&self.0).iter().find(|q| locked(q).id == id).cloned()
    }
}

/// The queue as it stands, or `None` when this server never ran it or has
/// let it go.
pub fn get_verification_queue(state: &AppState, id: Uuid) -> Option<VerificationQueue> {
    let queue = state.review_workspaces.queues.find(id)?;
    let snapshot = locked(&queue).clone();
    Some(snapshot)
}

/// Queues `refs` for verification, in order, and starts the first; or, while
/// another queue is still running, answers with that one (and `true`) and
/// starts nothing. Answers at once; the bell rings when the last PR's checks
/// end. A PR that needs the user's go-ahead (large, over budget, or in a repo
/// they never registered) is skipped and named at the end, since agreeing to
/// a queue isn't agreeing to any one PR's cost.
pub fn start_verification_queue(
    state: &AppState,
    refs: Vec<PrRef>,
    sections: Vec<ReportSection>,
    choice: RunChoice,
) -> ReviewResult<(VerificationQueue, bool)> {
    start_verification_queue_with(state, refs, sections, choice, KickoffDeps::for_state(state))
}

pub fn start_verification_queue_with(
    state: &AppState,
    refs: Vec<PrRef>,
    sections: Vec<ReportSection>,
    choice: RunChoice,
    deps: KickoffDeps,
) -> ReviewResult<(VerificationQueue, bool)> {
    let queues = &state.review_workspaces.queues;
    // Checked and added under one lock, so two asks at once start one queue.
    let shared = {
        let mut all = locked(&queues.0);
        if let Some(running) = all.iter().find(|q| !locked(q).finished) {
            let snapshot = locked(running).clone();
            return Ok((snapshot, true));
        }
        if refs.len() > MAX_QUEUE_PRS {
            return Err(ReviewWorkspaceError::bad_request(format!(
                "a queue takes at most {MAX_QUEUE_PRS} PRs"
            )));
        }
        let mut seen = std::collections::HashSet::new();
        let mut items: Vec<QueueItem> = refs
            .into_iter()
            .filter(|r| seen.insert(r.key()))
            .map(|pr_ref| QueueItem {
                name: short_pr_name(&pr_ref),
                pr_ref,
                state: QueueItemState::Waiting,
                note: None,
            })
            .collect();
        // The first PR is under way from the start, so the answer says so.
        if let Some(first) = items.first_mut() {
            first.state = QueueItemState::Running;
        }
        let shared: Shared = Arc::new(Mutex::new(VerificationQueue {
            id: Uuid::new_v4(),
            sections,
            choice,
            items,
            finished: false,
            cancelled: false,
            current_run_ids: Vec::new(),
        }));
        all.push(shared.clone());
        while all.len() > MAX_KEPT_QUEUES {
            let Some(oldest) = all.iter().position(|q| locked(q).finished) else {
                break;
            };
            all.remove(oldest);
        }
        shared
    };
    let snapshot = locked(&shared).clone();
    let state = state.clone();
    tokio::spawn(async move { run_queue(&state, shared, &deps).await });
    Ok((snapshot, false))
}

/// Stops a queue: the PRs not yet started are dropped, and the checks of the
/// one running now are cancelled. False when there is no such queue running.
pub fn cancel_verification_queue(state: &AppState, id: Uuid) -> bool {
    let Some(queue) = state.review_workspaces.queues.find(id) else {
        return false;
    };
    let run_ids = {
        let mut queue = locked(&queue);
        if queue.finished || queue.cancelled {
            return false;
        }
        queue.cancelled = true;
        for item in &mut queue.items {
            if item.state == QueueItemState::Waiting {
                item.state = QueueItemState::Cancelled;
            }
        }
        queue.current_run_ids.clone()
    };
    for run_id in run_ids {
        state.agent_runs.registry.cancel(&run_id.to_string());
    }
    true
}

async fn run_queue(state: &AppState, queue: Shared, deps: &KickoffDeps) {
    let count = locked(&queue).items.len();
    for i in 0..count {
        let (pr_ref, name, options) = {
            let mut q = locked(&queue);
            if q.cancelled {
                break;
            }
            q.items[i].state = QueueItemState::Running;
            let options = VerifyAndWaitOptions {
                sections: q.sections.clone(),
                choice: q.choice,
                user_asked: true,
            };
            (q.items[i].pr_ref.clone(), q.items[i].name.clone(), options)
        };
        let cancelled = {
            let queue = queue.clone();
            move || locked(&queue).cancelled
        };
        let on_runs = {
            let queue = queue.clone();
            move |run_ids: &[Uuid]| locked(&queue).current_run_ids = run_ids.to_vec()
        };
        let outcome = verify_and_wait(state, &pr_ref, deps, options, &cancelled, &on_runs).await;
        let mut q = locked(&queue);
        match outcome {
            Ok(outcome) => {
                q.items[i].state = outcome.state;
                q.items[i].note = outcome.note;
            }
            Err(e) => {
                tracing::error!("[verification] queue {}: {name} failed: {e}", q.id);
                q.items[i].state = QueueItemState::Failed;
                q.items[i].note =
                    Some("Starting its checks failed. See Settings → Diagnostics.".into());
            }
        }
        q.current_run_ids.clear();
    }
    let finished = {
        let mut q = locked(&queue);
        q.finished = true;
        q.clone()
    };
    if let Err(e) = notify_queue_done(state, &finished).await {
        tracing::error!("[verification] could not report the queue's end: {e}");
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyOutcome {
    pub state: QueueItemState,
    pub note: Option<String>,
}

impl VerifyOutcome {
    fn new(state: QueueItemState, note: Option<&str>) -> Self {
        Self {
            state,
            note: note.map(str::to_string),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct VerifyAndWaitOptions {
    pub sections: Vec<ReportSection>,
    pub choice: RunChoice,
    /// The user asked for this run, rather than review prep starting it.
    pub user_asked: bool,
}

fn confirm_note(reason: ConfirmReason) -> &'static str {
    match reason {
        ConfirmReason::Large => "It's a large PR.",
        ConfirmReason::OverBudget => "It's over your budget.",
        ConfirmReason::Unsized => "Its size couldn't be worked out.",
        ConfirmReason::UnregisteredRepo => "Its repo isn't one you registered.",
    }
}

/// Starts a PR's checks quietly (no bell of their own), waiting for its
/// checkout first if it needs one, and returns once they and the second opinion
/// on them have ended. A PR that needs the user's go-ahead isn't started. `on_runs` is called with the
/// runs it waits on, so the caller can cancel them.
pub async fn verify_and_wait(
    state: &AppState,
    pr_ref: &PrRef,
    deps: &KickoffDeps,
    options: VerifyAndWaitOptions,
    is_cancelled: &(dyn Fn() -> bool + Send + Sync),
    on_runs: &(dyn Fn(&[Uuid]) + Send + Sync),
) -> ReviewResult<VerifyOutcome> {
    let deadline = Instant::now() + deps.wait;
    let kickoff = KickoffOptions {
        sections: Some(options.sections.clone()),
        choice: options.choice,
        user_asked: options.user_asked,
        quiet: true,
        ..KickoffOptions::default()
    };
    let mut result = kick_off_verification_with(state, pr_ref, kickoff.clone(), deps).await?;
    while let KickoffResult::WaitingForCheckout {
        workspace_id,
        pr_id,
        ..
    } = &result
    {
        if is_cancelled() {
            return Ok(VerifyOutcome::new(QueueItemState::Cancelled, None));
        }
        if Instant::now() > deadline {
            return Ok(VerifyOutcome::new(
                QueueItemState::Failed,
                Some("Its checkout didn't finish."),
            ));
        }
        tokio::time::sleep(deps.poll).await;
        let pr = get_review_pr(state.db.pool()?, *workspace_id, *pr_id).await?;
        if pr.has_checkout_failed() {
            return Ok(VerifyOutcome::new(
                QueueItemState::Failed,
                Some("Its checkout failed."),
            ));
        }
        if pr.is_checked_out() {
            // The kickoff's own wait may start the checks first; this call then joins them.
            result = kick_off_verification_with(state, pr_ref, kickoff.clone(), deps).await?;
        }
    }
    let ran = match result {
        KickoffResult::NeedsConfirmation { reason, .. } => {
            return Ok(VerifyOutcome::new(
                QueueItemState::NeedsConfirmation,
                Some(confirm_note(reason)),
            ));
        }
        KickoffResult::Error { error } => {
            return Ok(VerifyOutcome::new(QueueItemState::Failed, Some(&error)));
        }
        KickoffResult::Exists(ran) if ran.judged_run_ids.is_empty() => {
            return Ok(VerifyOutcome::new(
                QueueItemState::Done,
                Some(&kept_note(&ran).unwrap_or_else(|| "Already checked at this commit.".into())),
            ));
        }
        // Reused checks may still need a second opinion.
        KickoffResult::Started(ran)
        | KickoffResult::AlreadyRunning(ran)
        | KickoffResult::Exists(ran) => ran,
        KickoffResult::WaitingForCheckout { .. } => unreachable!("the loop above waits it out"),
    };
    on_runs(&ran.run_ids);
    let note = kept_note(&ran);
    // A PR removed meanwhile gets no second opinion, but its checks still count.
    if let Ok(pr) = get_review_pr(state.db.pool()?, ran.workspace_id, ran.pr_id).await {
        let kickoffs = &state.review_workspaces.kickoffs;
        let checks = kickoffs.awaited(pr, ran.judged_run_ids, ran.run_ids.clone());
        // One that fails folds nothing, so the report is still whole without it.
        second_opinion_after(state, deps, checks, is_cancelled, on_runs).await;
    }
    let mut statuses = Vec::new();
    for id in &ran.run_ids {
        statuses.push(run_end(state, *id, deps.poll).await?);
    }
    if is_cancelled() {
        return Ok(VerifyOutcome::new(QueueItemState::Cancelled, None));
    }
    // A section whose run never started didn't check anything either.
    let not_started = ran.sections.failed.len();
    let total = statuses.len() + not_started;
    let failed = statuses.iter().filter(|s| *s != "succeeded").count() + not_started;
    Ok(if failed == 0 {
        VerifyOutcome::new(QueueItemState::Done, note.as_deref())
    } else {
        VerifyOutcome::new(
            QueueItemState::Failed,
            Some(&format!("{failed} of {total} checks didn't finish.")),
        )
    })
}

/// Says which of the PR's results are from an earlier commit.
fn kept_note(ran: &Ran) -> Option<String> {
    let SectionOutcomes {
        started,
        running,
        current,
        failed,
    } = &ran.sections;
    let total = started.len() + running.len() + current.len() + failed.len();
    let checks = plural(total, "check");
    (ran.reused > 0).then(|| format!("{} of {checks} reused from an earlier commit.", ran.reused))
}

fn state_text(state: QueueItemState) -> &'static str {
    match state {
        QueueItemState::Done => "checked",
        QueueItemState::Failed => "failed",
        QueueItemState::NeedsConfirmation => "needs your go-ahead",
        QueueItemState::Cancelled => "cancelled",
        QueueItemState::Waiting => "waiting",
        QueueItemState::Running => "running",
    }
}

async fn notify_queue_done(state: &AppState, queue: &VerificationQueue) -> ReviewResult<()> {
    let count = |s: QueueItemState| queue.items.iter().filter(|i| i.state == s).count();
    let lines: Vec<String> = queue
        .items
        .iter()
        .map(|i| match &i.note {
            Some(note) => format!("{}: {}. {note}", i.name, state_text(i.state)),
            None => format!("{}: {}", i.name, state_text(i.state)),
        })
        .collect();
    let kind = if count(QueueItemState::Failed) > 0 {
        AttentionKind::Error
    } else if count(QueueItemState::NeedsConfirmation) > 0 || queue.cancelled {
        AttentionKind::Info
    } else {
        AttentionKind::Completed
    };
    let title = format!(
        "Verification queue {}: {} of {} checked",
        if queue.cancelled {
            "cancelled"
        } else {
            "finished"
        },
        count(QueueItemState::Done),
        queue.items.len()
    );
    create_attention(
        state.db.pool()?,
        NewAttention {
            session_key: Some(format!("pr-verification-queue:{}", queue.id)),
            body: Some(lines.join("\n")),
            ..NewAttention::new(
                AttentionSource::System,
                kind,
                AttentionCategory::Review,
                title,
            )
        },
    )
    .await?;
    Ok(())
}
