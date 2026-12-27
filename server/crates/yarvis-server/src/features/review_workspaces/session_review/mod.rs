//! Reviewing a coding session's own commit before its PR opens. It runs the
//! same sections a PR's report has, against a checkout of the commit, with
//! the draft title and description in place of the PR's. `attach.rs` hands
//! the runs to the PR once it is linked.
//!
//! The runs are found again by what they reviewed: the branch, the commit, the
//! base and, for a section that reads it, the description. So asking twice
//! about one commit joins or returns the same runs.

pub mod attach;
pub mod findings;
mod target;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use tokio::sync::watch;
use uuid::Uuid;

use super::checklist::{
    RunRow, SectionAnswer, assemble_report, checklist_entry, draft_run_rows, first_pass_from,
    incomplete, newest_answers,
};
use super::kickoff::{KickoffDeps, follow_to_end};
use super::service::{
    ReviewWorkspaceError, ReviewWorkspacePr, check_out_draft, remove_draft, safe_message,
};
use super::verification::run::{
    FailedCheck, StartVerificationOptions, StartedCheck, StartedVerification, VerificationDeps,
    start_checks,
};
use super::verification::second_opinion::{FirstPass, is_judged};
use super::verification::{
    RepoVerificationSettings, ReportSection, reads_story, repo_section_refusal,
};
use crate::AppState;
use crate::features::agent_runs::service::RunDeps;
use crate::features::core::HarnessRunEnv;
use crate::features::lib::keyed_lock::KeyedLock;
use crate::features::pr::models::VerificationRunConfig;
use crate::features::pr::tickets::{LinkedTickets, TicketedPr};
use crate::features::pr::types::{PrDetail, PrRef};

use findings::{SessionFinding, session_findings};
use target::resolve;
pub use target::{BaseFrom, Target};

/// What a session asks to have reviewed.
#[derive(Debug, Clone, Default)]
pub struct ReviewRequest {
    /// A repo's folder or name, or the folder of a worktree added beside it.
    pub repo: String,
    pub title: String,
    pub body: String,
    pub base: Option<String>,
    /// Run the checks again that failed or didn't finish on this commit.
    pub retry_failed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SessionReviewError {
    /// The caller can fix it by asking differently; the message is for them.
    #[error("{0}")]
    Refused(String),
    /// Anything else; the detail is for the log.
    #[error("{0}")]
    Failed(String),
}

impl From<ReviewWorkspaceError> for SessionReviewError {
    fn from(e: ReviewWorkspaceError) -> Self {
        match e {
            ReviewWorkspaceError::Refused { .. } => Self::Refused(safe_message(&e)),
            _ => Self::Failed(e.to_string()),
        }
    }
}

impl From<sqlx::Error> for SessionReviewError {
    fn from(e: sqlx::Error) -> Self {
        Self::Failed(e.to_string())
    }
}

/// How far a review has got before its runs are on record.
#[derive(Debug, Clone)]
enum Start {
    /// Checking the commit out and starting its runs.
    Starting,
    /// Its runs are going or over, but for the checks that couldn't start.
    Started(Vec<FailedCheck>),
    Failed(SessionReviewError),
}

/// The reviews this server is running, on `review_workspaces::State`. Another
/// instance's are seen through their runs.
#[derive(Clone, Default)]
pub struct SessionReviews {
    /// Starting a branch's runs, or handing them to its PR, one at a time.
    lock: KeyedLock,
    going: Arc<Mutex<HashMap<String, watch::Receiver<Start>>>>,
    checkouts: Arc<Mutex<HashSet<Uuid>>>,
    /// One automatic report starts at a time (`attach.rs`).
    auto_start: Arc<tokio::sync::Mutex<()>>,
}

impl SessionReviews {
    fn going(&self) -> std::sync::MutexGuard<'_, HashMap<String, watch::Receiver<Start>>> {
        self.going.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn checkouts(&self) -> std::sync::MutexGuard<'_, HashSet<Uuid>> {
        self.checkouts.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether this server is still using the checkout, so a sweep leaves it.
    pub fn has_checkout(&self, id: Uuid) -> bool {
        self.checkouts().contains(&id)
    }

    /// Whether nothing is under way and no checkout is left. For tests.
    pub fn is_idle(&self) -> bool {
        self.going().is_empty() && self.checkouts().is_empty()
    }
}

/// Takes a review off the registry when its task ends, however it ends.
struct Going {
    reviews: SessionReviews,
    key: String,
}

impl Drop for Going {
    fn drop(&mut self) {
        self.reviews.going().remove(&self.key);
    }
}

/// Keeps a checkout from the sweep until it is removed.
struct Checkout {
    reviews: SessionReviews,
    id: Uuid,
}

impl Drop for Checkout {
    fn drop(&mut self) {
        self.reviews.checkouts().remove(&self.id);
    }
}

/// A short hash for a key.
fn hash_of(parts: &[&str]) -> String {
    let mut hash = format!("{:x}", Sha256::digest(parts.join("\n").as_bytes()));
    hash.truncate(24);
    hash
}

/// The title and description a section read, as one value to compare. A
/// provider may change line endings and trailing space.
fn story_hash(title: &str, body: &str) -> String {
    let body: Vec<&str> = body.trim().lines().map(str::trim_end).collect();
    hash_of(&[title.trim(), &body.join("\n")])
}

/// A review a session asked for, joined or started.
pub struct SessionReview {
    target: Target,
    start: watch::Receiver<Start>,
}

/// Starts the review of a session's commit, or joins the one already going.
/// The work goes on without the caller.
pub async fn begin(
    state: &AppState,
    workspace_id: Uuid,
    request: ReviewRequest,
) -> Result<SessionReview, SessionReviewError> {
    let deps = KickoffDeps::for_state(state);
    let retry_failed = request.retry_failed;
    let target = resolve(state, workspace_id, request, deps.verification.as_ref()).await?;
    let reviews = &state.review_workspaces.session_reviews;
    let key = target.ref_key();
    let mut going = reviews.going();
    if let Some(start) = going.get(&key) {
        let start = start.clone();
        drop(going);
        return Ok(SessionReview { target, start });
    }
    let (tx, start) = watch::channel(Start::Starting);
    going.insert(key.clone(), start.clone());
    drop(going);
    let guard = Going {
        reviews: reviews.clone(),
        key,
    };
    let (state, for_task) = (state.clone(), target.clone());
    tokio::spawn(async move {
        let _guard = guard;
        run_review(&state, &for_task, retry_failed, &deps, &tx).await;
    });
    Ok(SessionReview { target, start })
}

/// Starts what the commit still needs, then stays until those runs are over so
/// their checkout can go.
async fn run_review(
    state: &AppState,
    target: &Target,
    retry_failed: bool,
    deps: &KickoffDeps,
    tx: &watch::Sender<Start>,
) {
    let reviews = &state.review_workspaces.session_reviews;
    let lock = reviews.lock.lock(&target.draft_key()).await;
    let sections = match sections_to_run(state, target, retry_failed, deps).await {
        Ok(sections) => sections,
        Err(e) => {
            tx.send_replace(Start::Failed(e));
            return;
        }
    };
    if sections.is_empty() {
        tx.send_replace(Start::Started(Vec::new()));
        return;
    }
    let id = Uuid::new_v4();
    reviews.checkouts().insert(id);
    let _checkout = Checkout {
        reviews: reviews.clone(),
        id,
    };
    let pr = match check_out_draft(state, deps.review.as_ref(), id, &target.commit()).await {
        Ok(pr) => pr,
        Err(e) => {
            tx.send_replace(Start::Failed(target.checkout_error(e)));
            return;
        }
    };
    let (last, first): (Vec<_>, Vec<_>) = sections
        .into_iter()
        .partition(|s| *s == ReportSection::SecondOpinion);
    let started = if first.is_empty() {
        Ok(StartedVerification::default())
    } else {
        start_runs(state, target, &pr, first, None, deps).await
    };
    drop(lock);
    match started {
        Ok(started) => {
            let mut failed = started.failed;
            if last.is_empty() {
                tx.send_replace(Start::Started(failed));
                follow_all(state, &started.runs).await;
            } else {
                follow_all(state, &started.runs).await;
                let second = start_second_opinion(state, target, &pr, deps).await;
                let runs = second.unwrap_or_else(|error| {
                    failed.push(FailedCheck {
                        section: ReportSection::SecondOpinion,
                        error,
                    });
                    Vec::new()
                });
                tx.send_replace(Start::Started(failed));
                follow_all(state, &runs).await;
            }
        }
        Err(e) => {
            tx.send_replace(Start::Failed(e));
        }
    }
    remove_draft(state, deps.review.as_ref(), &pr).await;
}

async fn follow_all(state: &AppState, runs: &[StartedCheck]) {
    let runs = runs.iter().map(|r| follow_to_end(state, r.run_id));
    futures_util::future::join_all(runs).await;
}

/// Has the second opinion judge what the checks found, once they have ended.
/// No run when none of them left an answer to judge.
async fn start_second_opinion(
    state: &AppState,
    target: &Target,
    pr: &ReviewWorkspacePr,
    deps: &KickoffDeps,
) -> Result<Vec<StartedCheck>, String> {
    let reviews = &state.review_workspaces.session_reviews;
    let _lock = reviews.lock.lock(&target.draft_key()).await;
    let logged = |e: SessionReviewError| {
        tracing::error!("[session-review] could not start the second opinion: {e}");
        match e {
            SessionReviewError::Refused(why) => why,
            SessionReviewError::Failed(_) => "it could not start".to_string(),
        }
    };
    let Some(first_pass) = to_judge(state, target).await.map_err(logged)? else {
        return Ok(Vec::new());
    };
    let sections = vec![ReportSection::SecondOpinion];
    let started = start_runs(state, target, pr, sections, Some(first_pass), deps).await;
    Ok(started.map_err(logged)?.runs)
}

/// What a second opinion on the commit would judge. A check that doesn't read
/// the description may have run under an earlier one.
async fn to_judge(
    state: &AppState,
    target: &Target,
) -> Result<Option<FirstPass>, SessionReviewError> {
    let db = state.db.pool().map_err(ReviewWorkspaceError::from)?;
    let rows = runs_for(db, target).await?;
    Ok(first_pass_from(db, &rows, &target.head_sha).await?)
}

async fn start_runs(
    state: &AppState,
    target: &Target,
    pr: &ReviewWorkspacePr,
    sections: Vec<ReportSection>,
    first_pass: Option<FirstPass>,
    deps: &KickoffDeps,
) -> Result<StartedVerification, SessionReviewError> {
    if pr.merge_base_sha == pr.head_sha {
        return Err(SessionReviewError::Refused(format!(
            "{} has no commits that {} doesn't, so there is nothing to review.",
            target.branch, target.base
        )));
    }
    let draft = DraftDeps {
        inner: deps.verification.clone(),
        detail: target.as_pr_detail(),
    };
    let options = StartVerificationOptions {
        sections: Some(sections),
        meta: target.run_meta(),
        first_pass,
        ..StartVerificationOptions::default()
    };
    let checkouts = state.review_workspaces.checkouts.count(&pr.worktree_path);
    let review = deps.review.as_ref();
    Ok(start_checks(state, pr.clone(), checkouts, review, &draft, options).await?)
}

/// The sections a session's review has: the repo's defaults, and the second
/// opinion when it is on, as on a PR.
async fn review_sections(
    db: &PgPool,
    pr_ref: &PrRef,
    deps: &dyn VerificationDeps,
) -> sqlx::Result<Vec<ReportSection>> {
    let repo: RepoVerificationSettings = deps.repo_settings(db, pr_ref).await?;
    let mut sections: Vec<ReportSection> = repo
        .default_sections
        .iter()
        .copied()
        .filter(|s| *s != ReportSection::SecondOpinion && repo_section_refusal(*s, &repo).is_none())
        .collect();
    let is_on = deps
        .settings()
        .await
        .is_ok_and(|s| s.second_opinion.enabled);
    if is_on && sections.iter().any(|s| is_judged(*s)) {
        sections.push(ReportSection::SecondOpinion);
    }
    Ok(sections)
}

/// Whether a run's answer for `section` is about this description.
fn fits_story(row: &RunRow, section: ReportSection, story: &str) -> bool {
    !reads_story(section) || row.meta.get("storyHash").and_then(Value::as_str) == Some(story)
}

/// The runs that stand for this commit and description, newest first. Each run
/// of a review writes one section.
async fn runs_for(db: &PgPool, target: &Target) -> sqlx::Result<Vec<RunRow>> {
    let story = target.story_hash();
    let rows = draft_run_rows(db, &target.draft_key(), &target.head_sha, &target.base).await?;
    Ok(rows
        .into_iter()
        .filter(|row| {
            super::verification::run_sections(&row.meta)
                .into_iter()
                .all(|s| fits_story(row, s, &story))
        })
        .collect())
}

async fn sections_to_run(
    state: &AppState,
    target: &Target,
    retry_failed: bool,
    deps: &KickoffDeps,
) -> Result<Vec<ReportSection>, SessionReviewError> {
    let db = state.db.pool().map_err(ReviewWorkspaceError::from)?;
    let sections = review_sections(db, &target.pr_ref, deps.verification.as_ref()).await?;
    let rows = runs_for(db, target).await?;
    let checks = check_states(db, &sections, &rows, &[]).await?;
    let is_due = |section: ReportSection| {
        let runs = rows.iter().any(|r| r.writes(section));
        let unfinished = checks
            .iter()
            .any(|c| c.section == section && c.state != CheckState::Running);
        !runs || (retry_failed && unfinished)
    };
    let (second, mut due): (Vec<_>, Vec<_>) = sections
        .into_iter()
        .partition(|s| *s == ReportSection::SecondOpinion);
    due.retain(|s| is_due(*s));
    if let [second] = second[..] {
        // What it judged is out of date once a check it judges runs again.
        let judges_anew = due.iter().any(|s| is_judged(*s));
        if judges_anew || (is_due(second) && to_judge(state, target).await?.is_some()) {
            due.push(second);
        }
    }
    Ok(due)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckState {
    Running,
    /// It gave no answer.
    Failed,
    /// Its answer covers only part of the change.
    Incomplete,
}

/// A check without a whole answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UnfinishedCheck {
    pub section: ReportSection,
    pub label: &'static str,
    pub state: CheckState,
    /// Why, in Yarvis's own words. A run's own error can quote what it read.
    pub why: Option<String>,
}

/// The sections still running, failed or incomplete.
async fn check_states(
    db: &PgPool,
    sections: &[ReportSection],
    rows: &[RunRow],
    not_started: &[FailedCheck],
) -> sqlx::Result<Vec<UnfinishedCheck>> {
    let answers = newest_answers(db, rows).await?;
    let mut checks = Vec::new();
    for section in sections.iter().copied() {
        let latest = rows.iter().find(|r| r.writes(section));
        let answer = answers.get(&section);
        let refused = not_started.iter().find(|f| f.section == section);
        let (state, why) = match (latest, answer) {
            _ if refused.is_some() => (CheckState::Failed, refused.map(|f| f.error.clone())),
            // It runs only when there is something to judge.
            (None, _) if section == ReportSection::SecondOpinion => continue,
            (Some(row), _) if row.status == "running" => (CheckState::Running, None),
            (_, Some((_, report))) => match incomplete(report, section) {
                Some(why) => (CheckState::Incomplete, Some(why)),
                None => continue,
            },
            _ => (CheckState::Failed, Some("its run gave no answer".into())),
        };
        checks.push(UnfinishedCheck {
            section,
            label: checklist_entry(section).label,
            state,
            why,
        });
    }
    Ok(checks)
}

/// What the review says about the commit so far.
#[derive(Debug, Clone, PartialEq)]
pub struct ReviewedChanges {
    pub target: Target,
    pub findings: Vec<SessionFinding>,
    pub checks: Vec<UnfinishedCheck>,
}

impl ReviewedChanges {
    pub fn running(&self) -> bool {
        self.checks.iter().any(|c| c.state == CheckState::Running)
    }

    /// Whether anything keeps the session from pushing.
    pub fn holds_push(&self) -> bool {
        !self.checks.is_empty() || self.findings.iter().any(SessionFinding::holds)
    }
}

impl SessionReview {
    /// Waits until every check has ended, looking every `poll`.
    pub async fn finished(
        &self,
        state: &AppState,
        poll: Duration,
    ) -> Result<(), SessionReviewError> {
        let mut start = self.start.clone();
        while matches!(*start.borrow_and_update(), Start::Starting) {
            if start.changed().await.is_err() {
                break;
            }
        }
        while self.report(state).await?.running() {
            tokio::time::sleep(poll).await;
        }
        Ok(())
    }

    /// The findings and unfinished checks as they stand.
    pub async fn report(&self, state: &AppState) -> Result<ReviewedChanges, SessionReviewError> {
        let db = state.db.pool().map_err(ReviewWorkspaceError::from)?;
        let deps = KickoffDeps::for_state(state);
        let target = self.target.clone();
        let sections = review_sections(db, &target.pr_ref, deps.verification.as_ref()).await?;
        let start = self.start.borrow().clone();
        let (starting, not_started) = match start {
            Start::Failed(e) => return Err(e),
            Start::Starting if self.start.has_changed().is_err() => {
                return Err(SessionReviewError::Failed("the review stopped".into()));
            }
            Start::Starting => (true, Vec::new()),
            Start::Started(failed) => (false, failed),
        };
        let rows = runs_for(db, &target).await?;
        let mut checks = check_states(db, &sections, &rows, &not_started).await?;
        if starting {
            for check in &mut checks {
                if !rows.iter().any(|r| r.writes(check.section)) {
                    check.state = CheckState::Running;
                    check.why = None;
                }
            }
            // An earlier one may be on record, about answers that are being replaced.
            let second = ReportSection::SecondOpinion;
            if sections.contains(&second) {
                checks.retain(|c| c.section != second);
                checks.push(UnfinishedCheck {
                    section: second,
                    label: checklist_entry(second).label,
                    state: CheckState::Running,
                    why: None,
                });
            }
        }
        let results = newest_answers(db, &rows).await?;
        let answers: Vec<SectionAnswer> = sections
            .iter()
            .filter_map(|section| {
                let (row, report) = results.get(section)?;
                Some(SectionAnswer::of(
                    *section,
                    row,
                    report,
                    Some(&target.head_sha),
                ))
            })
            .collect();
        let findings = match assemble_report(&answers, Some(&target.head_sha)) {
            Some(report) => {
                session_findings(db, &target.branch_key(), &target.head_sha, &report).await?
            }
            None => Vec::new(),
        };
        Ok(ReviewedChanges {
            target,
            findings,
            checks,
        })
    }
}

/// The state's verification deps, with the draft in place of the PR's details.
struct DraftDeps {
    inner: Arc<dyn VerificationDeps>,
    detail: PrDetail,
}

#[async_trait]
impl VerificationDeps for DraftDeps {
    async fn load_detail(&self, _pr_ref: &PrRef) -> Result<PrDetail, String> {
        Ok(self.detail.clone())
    }

    async fn load_tickets(
        &self,
        pr_ref: &PrRef,
        pr: &TicketedPr,
        named: &[String],
    ) -> Result<LinkedTickets, String> {
        self.inner.load_tickets(pr_ref, pr, named).await
    }

    async fn settings(&self) -> Result<VerificationRunConfig, String> {
        self.inner.settings().await
    }

    async fn harness_run_env(&self, harness: &str) -> Result<HarnessRunEnv, String> {
        self.inner.harness_run_env(harness).await
    }

    async fn repo_settings(
        &self,
        db: &PgPool,
        pr_ref: &PrRef,
    ) -> sqlx::Result<RepoVerificationSettings> {
        self.inner.repo_settings(db, pr_ref).await
    }

    fn run_deps(&self) -> RunDeps {
        self.inner.run_deps()
    }
}
