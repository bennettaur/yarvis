//! The verification checklist: every section of the report as an item the
//! reviewer runs when they choose, grouped by theme, with each one's latest run
//! and newest result. The report shown under it is put together from those
//! results, so a section re-run alone replaces only its own part.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde::Serialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_db::Timestamp;

use super::claim_proof::{ClaimProofRun, attach_claim_proof};
use super::coverage::{Coverage, NotExamined, SkimmedFile, StoredCoverage};
use super::feedback::{ItemAnswers, Rejected, item_answers};
use super::patch_files::PATCH_LIMITS;
use super::service::{
    DiffFacts, PR_READY, ReviewDeps, ReviewResult, ReviewWorkspacePr, get_review_pr,
    review_diff_facts, safe_message,
};
use super::session_review::findings::mark_session_answers;
use super::verification::answer::Severity;
use super::verification::prevention::{
    PREVENTION_RUN_KIND, PreventionSuggestion, cost_at_heads, suggestions_at_heads,
};
use super::verification::report::{
    AGREED_KEY, CHECK_FAILED_TITLE, Likeness, REJECTED_KEY, Rejection, Report, ReportAudit,
    UNREAD_KEY, alike, cross_check, findings_key, likeness, same_item, same_title,
};
use super::verification::reuse::{EarlierRun, GIVEN_KEY, HOLDS_KEY, LOOKED_AT_KEY};
use super::verification::run::VerificationDeps;
use super::verification::second_opinion::{
    FirstPass, JudgedRun, RanOn, attach_opinions, is_judged,
};
use super::verification::{
    CHECK_SECTIONS, PatchSizing, REPLAY_RUN_KIND, REPORT_SECTIONS, ReportSection, SizedFile,
    VERIFICATION_RUN_KIND, VerificationSize, run_sections, verification_size,
};
use crate::AppState;
use crate::features::agent_runs::service::INTERRUPTED_ERROR;
use crate::features::pr::models::VerificationRunConfig;
use crate::features::revert_investigation::service::default_harness_takes_denied_tools;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ChecklistTheme {
    Understand,
    Correctness,
    Risk,
    Maintainability,
    Repo,
}

pub const CHECKLIST_THEMES: [(ChecklistTheme, &str); 5] = [
    (ChecklistTheme::Understand, "Understand the change"),
    (ChecklistTheme::Correctness, "Correctness and tests"),
    (ChecklistTheme::Risk, "Risk and impact"),
    (ChecklistTheme::Maintainability, "Maintainability"),
    (ChecklistTheme::Repo, "This repo's own checks"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ChecklistEntry {
    pub theme: ChecklistTheme,
    pub label: &'static str,
    pub description: &'static str,
}

/// What each section is called on the checklist and what it checks.
pub fn checklist_entry(section: ReportSection) -> ChecklistEntry {
    use ChecklistTheme as T;
    use ReportSection as S;
    let (theme, label, description) = match section {
        S::Summary => (
            T::Understand,
            "Summary and must-read files",
            "What the change does, and which files to read first and why.",
        ),
        S::Flow => (
            T::Understand,
            "Flow diagram",
            "The whole flow the change sits in, from what starts it to where it ends.",
        ),
        S::ChangeMap => (
            T::Understand,
            "Change map",
            "The change grouped into themes, each with its risk and how it fits the PR's goal; outliers come with a question for the author.",
        ),
        S::Claims => (
            T::Correctness,
            "Claim ledger",
            "Replaces Claims. Matches what the PR and its tickets say against what the code does, read by an agent that isn't shown the PR's text or the code's comments. Also lists unfinished work.",
        ),
        S::Tests => (
            T::Correctness,
            "Test quality",
            "Whether the tests cover the change and would catch it breaking.",
        ),
        S::Bugs => (
            T::Correctness,
            "Bugs",
            "Inputs or timing that make the changed code do the wrong thing, traps it sets for the next likely change, and existing bugs it now reaches.",
        ),
        S::Performance => (
            T::Correctness,
            "Performance",
            "Slow paths, repeated queries and wasted work in the changed code.",
        ),
        S::Observability => (
            T::Correctness,
            "Observability",
            "Swallowed errors, wrong log levels, sensitive data in logs, missing metrics.",
        ),
        S::Risk => (
            T::Risk,
            "Risk",
            "How likely the change is to break something, and how far that would spread.",
        ),
        S::Malice => (
            T::Risk,
            "Malicious intent",
            "Backdoors, data sent somewhere new, hidden text, tampered tests, and changes to CI, build or install scripts, judged without the PR's description.",
        ),
        S::Security => (
            T::Risk,
            "Security",
            "Holes the change opens without meaning to: missing access checks, injection, untrusted text reaching a model, and sensitive data in logs or traces.",
        ),
        S::Rollout => (
            T::Risk,
            "Rollout",
            "What breaks while it is deployed, rolled back or switched on: migrations, work already queued, callers on the old version, flags and settings.",
        ),
        S::ExternalServices => (
            T::Correctness,
            "External services",
            "Calls to other services and to models: what happens when one is slow, fails, limits you or answers with something unexpected. For a model, also answers used unchecked, input that can outgrow it, loops with no limit and a cache that never hits.",
        ),
        S::Complexity => (
            T::Maintainability,
            "Complexity",
            "Code more complex than the problem needs, code nothing uses, logic that already exists elsewhere, and a simpler way to the same goal.",
        ),
        S::Quality => (
            T::Maintainability,
            "Code quality",
            "The language's and the codebase's own practice, error handling and naming.",
        ),
        S::Comments => (
            T::Maintainability,
            "Comment quality",
            "Comments that are wrong, out of date or only restate the code.",
        ),
        S::Improvements => (
            T::Maintainability,
            "Improvements",
            "Refactors and design changes the PR points to, such as a root cause it works around, as follow-ups that never block.",
        ),
        S::SecondOpinion => (
            T::Correctness,
            "Second opinion",
            "Challenges the other checks: says which of their findings it agrees or disagrees with, and looks for what they missed. Run it once they have finished.",
        ),
        S::Approach => (
            T::Maintainability,
            "Simpler approach",
            "Rates whether there is a simpler way to do what the PR does. Off by default, since the complexity check looks for one too.",
        ),
        S::RepoVerify => (
            T::Repo,
            "Repo verification",
            "The PR verification the repo's own AGENTS.md and skills describe, read from its default branch. Off until turned on for the repo.",
        ),
        S::PlaybookVerify => (
            T::Repo,
            "Playbook verification",
            "Your Verify a PR playbook for this repo, from Settings → Repositories.",
        ),
    };
    ChecklistEntry {
        theme,
        label,
        description,
    }
}

/// A run on the checklist: enough to show its state, without its answer or events.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChecklistRun {
    pub id: Uuid,
    pub status: String,
    /// Whether this server is running it, so its events can be followed live.
    pub live: bool,
    /// The commit it ran against.
    pub head_sha: Option<String>,
    /// True when that is the PR's head now, or nothing it read has changed since,
    /// and the PR's text is what it read.
    pub current: bool,
    /// Set on a review made before the PR opened, whose section reads the
    /// description, when the PR's differs from the draft it read.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub story_outdated: bool,
    /// The commit it ran against, when the result is shown again for the PR's head now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reused_from: Option<String>,
    pub error: Option<String>,
    pub cost_usd: Option<f64>,
    pub started_at: Timestamp,
    pub finished_at: Option<Timestamp>,
    /// Why its answer covers only part of the change, when it does. Absent on
    /// a run from before a check's own unread files were counted, unless a
    /// reading group failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub incomplete: Option<String>,
    /// The runs a second opinion judged. `None` on any other result, and on one from before
    /// it kept them.
    #[serde(skip)]
    pub judged: Option<BTreeSet<String>>,
    /// The rules answered, not an agent, so a second opinion leaves it out.
    #[serde(skip)]
    pub not_needed: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChecklistItem {
    pub section: ReportSection,
    #[serde(flatten)]
    pub entry: ChecklistEntry,
    /// The newest run that wrote this section, whatever its outcome.
    pub latest: Option<ChecklistRun>,
    /// The newest run that answered for this section, which the report shows.
    pub result: Option<ChecklistRun>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ChecklistThemeInfo {
    pub id: ChecklistTheme,
    pub label: &'static str,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VerificationChecklist {
    /// The PR's head now.
    pub head_sha: Option<String>,
    pub themes: Vec<ChecklistThemeInfo>,
    /// In report order. The second opinion is left out while it is off and has never run.
    pub items: Vec<ChecklistItem>,
    /// `None` until some section has a result.
    pub report: Option<Report>,
    /// The PR's size, for saying what the agents won't read whole. `None`
    /// until the PR is ready to read.
    pub size: Option<VerificationSize>,
    /// The tickets the reviewer named for the newest run that read tickets, to offer again.
    pub named_tickets: Vec<String>,
    /// The sections the PR's repo runs when none are picked.
    pub default_sections: Vec<ReportSection>,
    /// What would stop a finding in the report from recurring, newest first.
    pub prevention: Vec<PreventionSuggestion>,
    /// What looking for those cost at this head. `None` when nothing was spent.
    pub prevention_cost_usd: Option<f64>,
    /// Set when a session on those would run on an agent whose tools Yarvis can't limit.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub prevention_unlimited_tools: bool,
    /// Set while the second opinion waits to start by itself, or runs, on this server.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub second_opinion_pending: bool,
    /// The newest run of the shown claims' tests. Its results are on the claims.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claim_proof: Option<ClaimProofRun>,
}

/// Set on a run whose section read a draft description the PR didn't open with.
pub(super) const STORY_OUTDATED_KEY: &str = "storyOutdated";
/// Set on a run of a coding session's review, with the branch it reviewed.
pub(super) const DRAFT_KEY: &str = "draftKey";

/// More runs than any PR's checklist needs, so a PR re-run for months can't make the read unbounded.
const MAX_RUNS_READ: i64 = 300;

#[derive(Debug, Clone, sqlx::FromRow)]
pub(super) struct RunRow {
    pub(super) id: Uuid,
    pub(super) status: String,
    error: Option<String>,
    cost_usd: Option<f64>,
    started_at: Timestamp,
    finished_at: Option<Timestamp>,
    pub(super) meta: Value,
}

impl RunRow {
    fn head_sha(&self) -> Option<String> {
        self.meta
            .get("headSha")
            .and_then(Value::as_str)
            .map(str::to_string)
    }

    fn story_outdated(&self) -> bool {
        self.meta.get(STORY_OUTDATED_KEY) == Some(&Value::Bool(true))
    }

    pub(super) fn writes(&self, section: ReportSection) -> bool {
        run_sections(&self.meta).contains(&section)
    }

    fn had_finished_by(&self, at: Timestamp) -> bool {
        self.status != "running" && self.finished_at.unwrap_or(self.started_at) <= at
    }

    /// The heads its result was reused at, and when, the latest last.
    fn reused_at(&self) -> impl DoubleEndedIterator<Item = (&str, Timestamp)> {
        let reused = self.meta.get(HOLDS_KEY).and_then(Value::as_array);
        reused.into_iter().flatten().filter_map(|reuse| {
            let at = Timestamp::parse(reuse["at"].as_str()?)?;
            Some((reuse["head"].as_str()?, at))
        })
    }

    /// Every head its result holds for: the one it ran at, and those it was reused at.
    fn heads(&self) -> Vec<String> {
        let reused = self.reused_at().map(|(head, _)| head.to_string());
        self.head_sha().into_iter().chain(reused).collect()
    }

    /// Whether the rules answered instead of an agent.
    fn is_not_needed(&self) -> bool {
        self.meta.get("notNeeded").is_some()
    }

    /// Whether its answer is about the PR as it is at `head`.
    pub(super) fn holds_at(&self, head: &str) -> bool {
        !self.story_outdated() && self.heads().iter().any(|h| h == head)
    }

    fn latest_head(&self) -> Option<String> {
        self.heads().pop()
    }

    /// The head its result was last shown for at `at`.
    fn head_shown_at(&self, at: Timestamp) -> Option<String> {
        let reused = self.reused_at().rfind(|(_, since)| *since <= at);
        reused
            .map(|(head, _)| head.to_string())
            .or_else(|| self.head_sha())
    }

    /// Forgets the heads it was reused at after `at`.
    fn at_time(mut self, at: Timestamp) -> Self {
        let by_then: Vec<Value> = self
            .reused_at()
            .filter(|(_, since)| *since <= at)
            .map(|(head, since)| json!({ "head": head, "at": since.to_js_string() }))
            .collect();
        self.meta[HOLDS_KEY] = by_then.into();
        self
    }
}

/// Every commit the runs whose results hold at `head` were ever shown for, `head` included.
/// What is kept by commit is looked up at all of them.
fn heads_held_with(rows: &[RunRow], head: &str) -> Vec<String> {
    let held = rows.iter().filter(|r| r.holds_at(head));
    let mut heads: BTreeSet<String> = held.flat_map(RunRow::heads).collect();
    heads.insert(head.to_string());
    heads.into_iter().collect()
}

/// [`heads_held_with`] for a PR's runs.
pub async fn heads_sharing_results(
    db: &PgPool,
    ref_key: &str,
    head: &str,
) -> sqlx::Result<Vec<String>> {
    Ok(heads_held_with(
        &verification_run_rows(db, ref_key).await?,
        head,
    ))
}

/// Each section's last run, for those whose answer is whole and can be shown again.
pub async fn earlier_runs(
    db: &PgPool,
    ref_key: &str,
) -> sqlx::Result<HashMap<ReportSection, EarlierRun>> {
    let rows = verification_run_rows(db, ref_key).await?;
    let answers = newest_answers(db, &rows).await?;
    let runs = answers.into_iter().filter_map(|(section, (row, report))| {
        let mut of_section = rows
            .iter()
            .filter(|r| run_sections(&r.meta).contains(&section));
        // One that has failed since shows on the checklist, so it isn't skipped over.
        let is_last = of_section.next().is_some_and(|last| last.id == row.id);
        if !is_last || incomplete(&report, section).is_some() {
            return None;
        }
        let run = EarlierRun {
            id: row.id,
            head_sha: row.head_sha()?,
            given: row.meta.get(GIVEN_KEY)?.as_str()?.to_string(),
        };
        Some((section, run))
    });
    Ok(runs.collect())
}

/// The PR's verification runs, newest first. Without what each looked at, which can be long.
pub(super) async fn verification_run_rows(db: &PgPool, ref_key: &str) -> sqlx::Result<Vec<RunRow>> {
    run_rows(db, VERIFICATION_RUN_KIND, ref_key).await
}

async fn run_rows(db: &PgPool, kind: &str, ref_key: &str) -> sqlx::Result<Vec<RunRow>> {
    sqlx::query_as(
        "SELECT id, status, error, cost_usd, started_at, finished_at, meta - $4::text AS meta \
         FROM agent_runs \
         WHERE kind = $1 AND meta->>'refKey' = $2 ORDER BY started_at DESC LIMIT $3",
    )
    .bind(kind)
    .bind(ref_key)
    .bind(MAX_RUNS_READ)
    .bind(LOOKED_AT_KEY)
    .fetch_all(db)
    .await
}

/// Which runs make up one replay of a PR.
pub struct ReplayRuns<'a> {
    /// The PR's row in the replay set, so a PR added again starts afresh.
    pub entry: Uuid,
    pub label: &'a str,
    pub target_key: &'a str,
    pub head_sha: &'a str,
}

/// One replay's runs, newest first.
async fn replay_run_rows(db: &PgPool, replay: &ReplayRuns<'_>) -> sqlx::Result<Vec<RunRow>> {
    sqlx::query_as(
        "SELECT id, status, error, cost_usd, started_at, finished_at, meta FROM agent_runs \
         WHERE kind = $1 AND target_key = $2 AND meta->>'replayLabel' = $3 \
           AND meta->>'replayEntry' = $4 ORDER BY started_at DESC",
    )
    .bind(REPLAY_RUN_KIND)
    .bind(replay.target_key)
    .bind(replay.label)
    .bind(replay.entry.to_string())
    .fetch_all(db)
    .await
}

/// Whether an agent is writing `section` at `head`, or its answer holds there.
fn has_agent(rows: &[RunRow], section: ReportSection, head: &str) -> bool {
    rows.iter().any(|row| {
        row.writes(section)
            && matches!(row.status.as_str(), "running" | "succeeded")
            && !row.is_not_needed()
            && row.holds_at(head)
    })
}

/// [`has_agent`] for a PR's runs, or a draft's.
pub async fn has_agent_on_pr(
    db: &PgPool,
    ref_key: &str,
    section: ReportSection,
    head: &str,
) -> sqlx::Result<bool> {
    let rows = verification_run_rows(db, ref_key).await?;
    Ok(has_agent(&rows, section, head))
}

/// [`has_agent`] for one replay's runs.
pub async fn has_agent_in_replay(
    db: &PgPool,
    replay: &ReplayRuns<'_>,
    section: ReportSection,
) -> sqlx::Result<bool> {
    let rows = replay_run_rows(db, replay).await?;
    Ok(has_agent(&rows, section, replay.head_sha))
}

/// The runs a coding session's reviews of one branch made at `head_sha`
/// against `base_ref`, newest first.
pub(super) async fn draft_run_rows(
    db: &PgPool,
    draft_key: &str,
    head_sha: &str,
    base_ref: &str,
) -> sqlx::Result<Vec<RunRow>> {
    sqlx::query_as(
        "SELECT id, status, error, cost_usd, started_at, finished_at, meta - $6::text AS meta \
         FROM agent_runs \
         WHERE kind = $1 AND meta->>'draftKey' = $2 AND meta->>'headSha' = $3 \
         AND meta->>'baseRef' = $4 ORDER BY started_at DESC LIMIT $5",
    )
    .bind(VERIFICATION_RUN_KIND)
    .bind(draft_key)
    .bind(head_sha)
    .bind(base_ref)
    .bind(MAX_RUNS_READ)
    .bind(LOOKED_AT_KEY)
    .fetch_all(db)
    .await
}

/// One section's newest answer, with the run that made it.
#[derive(Debug, Clone, PartialEq)]
pub struct SectionAnswer {
    pub section: ReportSection,
    pub head_sha: Option<String>,
    pub run_id: String,
    pub started_at: Timestamp,
    /// The run's stored report, which has an answer for `section`.
    pub report: Report,
}

/// Marks what the reviewer agreed with or rejected in `answers`, at this head or an earlier
/// one, so the second opinion folds nothing they agreed with, and what they rejected folds.
/// A replay skips this: it measures what the checks would have shown.
async fn mark_answered(
    db: &PgPool,
    ref_key: &str,
    answers: &mut [SectionAnswer],
) -> sqlx::Result<()> {
    let mut said = item_answers(db, ref_key).await?;
    if !said.rejected.is_empty() {
        let pages = pages_rejected_on(db, ref_key, &said.rejected).await?;
        set_pages(&mut said.rejected, &pages);
    }
    mark_items(answers, &said);
    Ok(())
}

/// A finding on the page when the reviewer rejected one, with the run it came from.
type OnPage = (String, Value);

/// The runs on the page when a rejection was made, and their findings.
type Page = (HashSet<String>, Vec<OnPage>);

/// Each rejection's page.
async fn pages_rejected_on(
    db: &PgPool,
    ref_key: &str,
    rejected: &[Rejected],
) -> sqlx::Result<Vec<Page>> {
    // Not the caller's rows, which may be those of one head.
    let rows = verification_run_rows(db, ref_key).await?;
    // Rejections made between the same two runs share a page.
    let mut known: HashMap<Vec<Uuid>, Page> = HashMap::new();
    let mut pages = Vec::with_capacity(rejected.len());
    for r in rejected {
        let ended: Vec<RunRow> = rows
            .iter()
            .filter(|row| row.finished_at.is_some_and(|at| at <= r.at))
            .cloned()
            .collect();
        let ids: Vec<Uuid> = ended.iter().map(|row| row.id).collect();
        if !known.contains_key(&ids) {
            let answers = newest_answers(db, &ended).await?;
            let shown = answers.iter().filter_map(|(section, (row, report))| {
                let found = report.get(section.as_str())?.get(findings_key(*section)?)?;
                Some((row.id.to_string(), found.as_array()?))
            });
            let mut page = Page::default();
            for (run, found) in shown {
                page.1
                    .extend(found.iter().map(|f| (run.clone(), f.clone())));
                page.0.insert(run);
            }
            known.insert(ids.clone(), page);
        }
        pages.push(known[&ids].clone());
    }
    Ok(pages)
}

/// How a finding was rated when the reviewer rejected it.
fn rated(r: &Rejected) -> Option<Severity> {
    r.item["rating"].as_str().and_then(Severity::parse)
}

/// Sets each rejection's page, how the findings of its title rejected there were rated, and the
/// copies rejected with it.
fn set_pages(rejected: &mut [Rejected], pages: &[Page]) {
    let covers: Vec<Vec<Option<Severity>>> = rejected
        .iter()
        .zip(pages)
        .map(|(r, (runs, findings))| {
            // Rejected on an answer that had been replaced, so what was beside it isn't known.
            if !runs.contains(&r.run_id) {
                return Vec::new();
            }
            let of_title: Vec<&Rejected> = rejected
                .iter()
                .filter(|q| !q.undated && runs.contains(&q.run_id) && same_title(&q.item, &r.item))
                .collect();
            let found: Vec<&OnPage> = findings
                .iter()
                .filter(|(_, found)| same_title(found, &r.item))
                .collect();
            let left = found.iter().any(|(run, item)| {
                let twins = found
                    .iter()
                    .filter(|(other, twin)| other == run && twin.get("line") == item.get("line"));
                let answered = of_title.iter().filter(|q| {
                    likeness(item, &q.item, q.run_id == *run, true) > Some(Likeness::Similar)
                });
                twins.count() > answered.count()
            });
            if left {
                return Vec::new();
            }
            // Two checks' copies of one finding are one, shown with the higher rating.
            let mut findings: Vec<(&Rejected, Option<Severity>)> = Vec::new();
            for q in of_title {
                let copy = |(f, _): &&mut (&Rejected, _)| {
                    f.run_id != q.run_id && same_item(&f.item, &q.item)
                };
                match findings.iter_mut().find(copy) {
                    // `Severity` orders High first, so the least is the most severe.
                    Some((_, most)) => *most = most.iter().copied().chain(rated(q)).min(),
                    None => findings.push((q, rated(q))),
                }
            }
            findings.into_iter().map(|(_, rated)| rated).collect()
        })
        .collect();
    for ((r, (runs, findings)), covers) in rejected.iter_mut().zip(pages).zip(covers) {
        if runs.contains(&r.run_id) {
            let copies = findings
                .iter()
                .filter(|(run, found)| *run != r.run_id && same_item(found, &r.item));
            r.copies = copies.cloned().collect();
        }
        r.page = runs.clone();
        r.covers = covers;
    }
}

fn mark_items(answers: &mut [SectionAnswer], said: &ItemAnswers) {
    // Every section's, since another check may be the one to report it next time.
    for answer in answers {
        let run = answer.run_id.as_str();
        let items = findings_key(answer.section)
            .and_then(|key| answer.report.get_mut(answer.section.as_str())?.get_mut(key))
            .and_then(Value::as_array_mut);
        for item in items.into_iter().flatten() {
            let agreed: Vec<(Likeness, Option<Timestamp>)> = said
                .agreed
                .iter()
                .filter_map(|a| {
                    let same_run = a.run_id.as_deref() == Some(run);
                    Some((likeness(item, &a.item, same_run, false)?, a.at))
                })
                .collect();
            // Agreeing with something closer outweighs a rejection, and so does agreeing later
            // with something as close.
            let stands = |near: Likeness, at: Timestamp| {
                agreed.iter().all(|(a, agreed_at)| {
                    *a < near || (*a == near && agreed_at.is_some_and(|agreed_at| agreed_at < at))
                })
            };
            let held: Vec<(Likeness, &Rejected)> = said
                .rejected
                .iter()
                .filter_map(|r| {
                    let near = likeness(item, &r.item, r.run_id == run, r.page.contains(run))?;
                    stands(near, r.at).then_some((near, r))
                })
                .collect();
            let of_this = |near: &Likeness| *near == Likeness::SameFinding;
            let this = held.iter().filter(|(near, _)| of_this(near));
            let this: Vec<Option<Severity>> = this.map(|(_, r)| rated(r)).collect();
            let own = held.iter().map(|(near, r)| {
                let covers = if of_this(near) { &this } else { &r.covers };
                json!(Rejection {
                    likeness: *near,
                    covers: if r.undated {
                        Vec::new()
                    } else {
                        covers.clone()
                    },
                    as_copy: false,
                    answer: json!(r),
                })
            });
            let as_copy = said.rejected.iter().filter_map(|r| {
                let near =
                    |(from, copy): &OnPage| likeness(item, copy, from == run, r.page.contains(run));
                let near = r.copies.iter().filter_map(near).max()?;
                stands(near, r.at).then(|| {
                    json!(Rejection {
                        likeness: near,
                        covers: Vec::new(),
                        as_copy: true,
                        answer: json!(r),
                    })
                })
            });
            let rejections: Vec<Value> = own.chain(as_copy).collect();
            if said.agreed.iter().any(|a| alike(item, &a.item)) {
                item[AGREED_KEY] = true.into();
            }
            if !rejections.is_empty() {
                item[REJECTED_KEY] = rejections.into();
            }
        }
    }
}

impl SectionAnswer {
    /// Put under `head` when it holds there, else under the commit it ran against.
    pub(super) fn of(
        section: ReportSection,
        row: &RunRow,
        report: &Report,
        head: Option<&str>,
    ) -> Self {
        let holds = head.filter(|head| row.holds_at(head));
        Self {
            section,
            head_sha: holds.map(str::to_string).or_else(|| row.head_sha()),
            run_id: row.id.to_string(),
            started_at: row.started_at,
            report: report.clone(),
        }
    }
}

/// A PR's newest claim ledger, under `head` when it holds there.
pub async fn newest_claims(
    db: &PgPool,
    ref_key: &str,
    head: &str,
) -> sqlx::Result<Option<SectionAnswer>> {
    let rows = verification_run_rows(db, ref_key).await?;
    let results = newest_answers(db, &rows).await?;
    Ok(results
        .get(&ReportSection::Claims)
        .map(|(row, report)| SectionAnswer::of(ReportSection::Claims, row, report, Some(head))))
}

/// The report a PR's newest results make, read by ref alone: no workspace is
/// needed, so it works for a PR whose review workspace is long gone. `None`
/// when no section ever answered.
pub async fn stored_report_for(db: &PgPool, ref_key: &str) -> sqlx::Result<Option<Report>> {
    let rows = verification_run_rows(db, ref_key).await?;
    let results = newest_answers(db, &rows).await?;
    let newest = results.values().max_by_key(|(row, _)| row.started_at.0);
    let head = newest.and_then(|(row, _)| row.latest_head());
    let mut answers: Vec<SectionAnswer> = REPORT_SECTIONS
        .into_iter()
        .filter_map(|section| {
            let (row, report) = results.get(&section)?;
            Some(SectionAnswer::of(section, row, report, head.as_deref()))
        })
        .collect();
    mark_answered(db, ref_key, &mut answers).await?;
    Ok(assemble_report(&answers, head.as_deref()))
}

/// The answer from the run that started last; the first of them on a tie.
fn newest(answers: &[SectionAnswer]) -> Option<&SectionAnswer> {
    answers
        .iter()
        .reduce(|a, b| if b.started_at > a.started_at { b } else { a })
}

/// The PR's checklist: each section's latest run and newest result, and the
/// report those results make. `is_live` says whether this server is running a run.
pub async fn verification_checklist(
    state: &AppState,
    workspace_id: Uuid,
    pr_id: Uuid,
    review: &dyn ReviewDeps,
    verification: &dyn VerificationDeps,
    is_live: impl Fn(Uuid) -> bool,
) -> ReviewResult<VerificationChecklist> {
    let db = state.db.pool()?;
    let pr = get_review_pr(db, workspace_id, pr_id).await?;
    let default_sections = verification
        .repo_settings(db, &pr.pr_ref)
        .await?
        .default_sections;
    let rows = verification_run_rows(db, &pr.ref_key).await?;

    // Unreadable settings only hide a check that couldn't start anyway.
    let second_opinion_on = verification
        .settings()
        .await
        .is_ok_and(|s| s.second_opinion.enabled);
    let (items, mut answers) = checklist_items(
        db,
        &rows,
        pr.head_sha.as_deref(),
        second_opinion_on,
        is_live,
    )
    .await?;

    mark_answered(db, &pr.ref_key, &mut answers).await?;
    let kickoffs = &state.review_workspaces.kickoffs;
    let second_opinion_pending = second_opinion_on && kickoffs.expects_second_opinion(&pr.ref_key);

    let size = if pr.status == PR_READY {
        // A cached read once the PR has been opened. A failure only costs the notices.
        match pr_size(state, workspace_id, pr_id, review, verification).await {
            Ok(size) => Some(size),
            Err(e) => {
                tracing::error!("[verification] could not size the PR: {e}");
                None
            }
        }
    } else {
        None
    };

    let mut report = assemble_report(&answers, pr.head_sha.as_deref());
    if let Some(report) = &mut report {
        mark_session_answers(db, &pr.pr_ref, report).await?;
    }
    let claim_proof = match answers.iter().find(|a| a.section == ReportSection::Claims) {
        Some(claims) => {
            let shown = report.as_mut().and_then(|report| report.get_mut("claims"));
            let head = pr.head_sha.as_deref();
            attach_claim_proof(db, pr.id, head, &claims.run_id, shown).await?
        }
        None => None,
    };
    let mut prevention = Vec::new();
    let mut prevention_cost_usd = None;
    if let (Some(head_sha), Some(report)) = (&pr.head_sha, &report) {
        let heads = heads_held_with(&rows, head_sha);
        prevention = suggestions_at_heads(db, &pr.ref_key, &heads, report).await?;
        prevention_cost_usd = cost_at_heads(db, &pr.ref_key, &heads).await?;
    }

    Ok(VerificationChecklist {
        report,
        head_sha: pr.head_sha,
        themes: CHECKLIST_THEMES
            .into_iter()
            .map(|(id, label)| ChecklistThemeInfo { id, label })
            .collect(),
        items,
        size,
        named_tickets: last_named_tickets(&rows),
        default_sections,
        prevention_unlimited_tools: !prevention.is_empty()
            && !default_harness_takes_denied_tools(state),
        prevention,
        prevention_cost_usd,
        second_opinion_pending,
        claim_proof,
    })
}

/// Every section with its latest run and newest result among `rows`, and the
/// answers those results make. The second opinion is left out while it is off
/// and has never run.
async fn checklist_items(
    db: &PgPool,
    rows: &[RunRow],
    head_sha: Option<&str>,
    second_opinion_on: bool,
    is_live: impl Fn(Uuid) -> bool,
) -> sqlx::Result<(Vec<ChecklistItem>, Vec<SectionAnswer>)> {
    let to_run = |row: &RunRow| {
        let ran_at = row.head_sha();
        let current = head_sha.is_some_and(|head| row.holds_at(head));
        ChecklistRun {
            id: row.id,
            status: row.status.clone(),
            live: is_live(row.id),
            current,
            reused_from: ran_at
                .clone()
                .filter(|ran_at| current && Some(ran_at.as_str()) != head_sha),
            head_sha: ran_at,
            error: row.error.clone(),
            cost_usd: row.cost_usd,
            started_at: row.started_at,
            finished_at: row.finished_at,
            incomplete: None,
            judged: None,
            not_needed: row.is_not_needed(),
            story_outdated: row.story_outdated(),
        }
    };
    let results = newest_answers(db, rows).await?;
    let mut items = Vec::with_capacity(REPORT_SECTIONS.len());
    let mut answers = Vec::new();
    for section in REPORT_SECTIONS {
        let latest = rows
            .iter()
            .find(|r| run_sections(&r.meta).contains(&section));
        if section == ReportSection::SecondOpinion && latest.is_none() && !second_opinion_on {
            continue;
        }
        let result = results.get(&section).map(|(row, report)| {
            answers.push(SectionAnswer::of(section, row, report, head_sha));
            ChecklistRun {
                incomplete: incomplete(report, section),
                judged: judged_runs(report, section),
                ..to_run(row)
            }
        });
        items.push(ChecklistItem {
            section,
            entry: checklist_entry(section),
            latest: latest.map(to_run),
            result,
        });
    }
    Ok((items, answers))
}

/// The PR's size and cost, from its diff and the run settings.
async fn pr_size(
    state: &AppState,
    workspace_id: Uuid,
    pr_id: Uuid,
    review: &dyn ReviewDeps,
    verification: &dyn VerificationDeps,
) -> Result<VerificationSize, String> {
    let (facts, config) = tokio::join!(
        review_diff_facts(
            state,
            workspace_id,
            pr_id,
            review,
            PATCH_LIMITS.max_patch_bytes
        ),
        verification.settings()
    );
    Ok(size_of(&facts.map_err(|e| safe_message(&e))?, &config?))
}

/// The size and cost of checking a diff with `config`'s models.
pub fn size_of(facts: &DiffFacts, config: &VerificationRunConfig) -> VerificationSize {
    let files: Vec<SizedFile> = facts
        .files
        .iter()
        .map(|f| SizedFile {
            path: f.path.clone(),
            binary: f.binary,
            additions: f.additions,
            deletions: f.deletions,
        })
        .collect();
    let skimmed: HashSet<String> = facts
        .bulk
        .iter()
        .filter(|(_, class)| class.skim.is_some())
        .map(|(path, _)| path.clone())
        .collect();
    verification_size(
        &files,
        facts.truncated.clone(),
        &skimmed,
        config,
        PatchSizing::DEFAULT,
    )
}

/// The report from the sections whose newest answer was made at the PR's
/// current head: what still holds for the code as it is now. `None` when no
/// section has answered at that head.
pub async fn report_at_head(db: &PgPool, pr: &ReviewWorkspacePr) -> sqlx::Result<Option<Report>> {
    let Some(head_sha) = pr.head_sha.as_deref() else {
        return Ok(None);
    };
    let rows = verification_run_rows(db, &pr.ref_key).await?;
    report_from(db, &pr.ref_key, &rows, head_sha).await
}

/// The report a PR's checks made at one head, whatever has run at others since.
pub async fn report_made_at(
    db: &PgPool,
    ref_key: &str,
    head_sha: &str,
) -> sqlx::Result<Option<Report>> {
    let mut rows = verification_run_rows(db, ref_key).await?;
    rows.retain(|r| r.holds_at(head_sha));
    report_from(db, ref_key, &rows, head_sha).await
}

async fn report_from(
    db: &PgPool,
    ref_key: &str,
    rows: &[RunRow],
    head_sha: &str,
) -> sqlx::Result<Option<Report>> {
    let answers = newest_answers(db, rows).await?;
    let mut current: Vec<SectionAnswer> = REPORT_SECTIONS
        .into_iter()
        .filter_map(|section| {
            let (row, report) = answers.get(&section)?;
            row.holds_at(head_sha)
                .then(|| SectionAnswer::of(section, row, report, Some(head_sha)))
        })
        .collect();
    mark_answered(db, ref_key, &mut current).await?;
    Ok(assemble_report(&current, Some(head_sha)))
}

/// A PR's verification runs that had finished by a moment, newest first, for
/// reading its report as it was then rather than as it is now.
pub struct PrRuns {
    ref_key: String,
    runs: Vec<RunRow>,
    /// Its runs that looked for a way to stop a finding recurring. Only their cost is read.
    prevention: Vec<RunRow>,
    until: Timestamp,
}

/// The report a PR's runs made at one commit, results reused there included.
pub struct HeadReport {
    pub report: Report,
    pub answered_by: HashMap<ReportSection, AnsweredBy>,
}

/// The run behind a section of a [`HeadReport`].
pub struct AnsweredBy {
    pub run: Uuid,
    /// Whether its result had been on the report page by then.
    pub viewed: bool,
    /// Every commit its result was for by then.
    pub heads: Vec<String>,
}

pub async fn pr_runs(db: &PgPool, ref_key: &str, until: Timestamp) -> sqlx::Result<PrRuns> {
    let runs = verification_run_rows(db, ref_key).await?.into_iter();
    let runs = runs
        .filter(|r| r.had_finished_by(until))
        .map(|r| r.at_time(until))
        .collect();
    let mut prevention = run_rows(db, PREVENTION_RUN_KIND, ref_key).await?;
    prevention.retain(|r| r.had_finished_by(until));
    Ok(PrRuns {
        ref_key: ref_key.into(),
        runs,
        prevention,
        until,
    })
}

impl PrRuns {
    /// The newest commit that had a report at `at`.
    pub async fn newest_head(&self, db: &PgPool, at: Timestamp) -> sqlx::Result<Option<String>> {
        let succeeded = |r: &&RunRow| r.status == "succeeded" && r.had_finished_by(at);
        let mut heads: Vec<(String, Timestamp)> = Vec::new();
        for run in self.runs.iter().filter(succeeded) {
            heads.extend(run.head_sha().map(|head| (head, run.started_at)));
            let reused = run.reused_at().filter(|(_, since)| *since <= at);
            heads.extend(reused.map(|(head, since)| (head.to_string(), since)));
        }
        heads.sort_by_key(|(_, since)| std::cmp::Reverse(since.0));
        let mut tried = HashSet::new();
        for (head, _) in heads {
            if tried.insert(head.clone()) && self.report_at(db, &head).await?.is_some() {
                return Ok(Some(head));
            }
        }
        Ok(None)
    }

    /// Every commit that had results, reused ones included.
    pub fn heads(&self) -> Vec<String> {
        let heads: BTreeSet<String> = self.runs.iter().flat_map(RunRow::heads).collect();
        heads.into_iter().collect()
    }

    /// The commit `run`'s result was shown for at `at`. `None` when it isn't one of these runs.
    pub fn head_shown_at(&self, run: Uuid, at: Timestamp) -> Option<String> {
        self.runs.iter().find(|r| r.id == run)?.head_shown_at(at)
    }

    /// Every commit the results at `head` were for, `head` included.
    pub fn heads_held_with(&self, head: &str) -> Vec<String> {
        heads_held_with(&self.runs, head)
    }

    /// The runs behind the reports at `heads` by `at`, those reused there included, and those
    /// that looked for a way to stop their findings recurring.
    pub fn runs_behind(&self, heads: &[String], at: Timestamp) -> HashSet<Uuid> {
        let is_behind = |r: &&RunRow| r.had_finished_by(at) && heads.iter().any(|h| r.holds_at(h));
        let runs: Vec<&RunRow> = self.runs.iter().filter(is_behind).collect();
        let mut held: HashSet<String> = runs.iter().flat_map(|r| r.heads()).collect();
        held.extend(heads.iter().cloned());
        let prevention = self
            .prevention
            .iter()
            .filter(|r| r.had_finished_by(at) && r.head_sha().is_some_and(|h| held.contains(&h)));
        runs.into_iter().chain(prevention).map(|r| r.id).collect()
    }

    pub fn cost_of(&self, runs: &HashSet<Uuid>) -> f64 {
        self.runs
            .iter()
            .chain(&self.prevention)
            .filter(|r| runs.contains(&r.id))
            .filter_map(|r| r.cost_usd)
            .sum()
    }

    /// `None` when no section answered at `head`.
    pub async fn report_at(&self, db: &PgPool, head: &str) -> sqlx::Result<Option<HeadReport>> {
        // Only this commit's results, since a section's newest answer may be for a later one.
        let rows: Vec<RunRow> = self
            .runs
            .iter()
            .filter(|r| r.holds_at(head))
            .cloned()
            .collect();
        let results = newest_answers(db, &rows).await?;
        let mut answers: Vec<SectionAnswer> = REPORT_SECTIONS
            .into_iter()
            .filter_map(|section| {
                let (row, report) = results.get(&section)?;
                Some(SectionAnswer::of(section, row, report, Some(head)))
            })
            .collect();
        mark_answered(db, &self.ref_key, &mut answers).await?;
        Ok(
            assemble_report(&answers, Some(head)).map(|report| HeadReport {
                report,
                answered_by: results
                    .iter()
                    .map(|(section, (row, _))| {
                        let viewed_at = row.meta["viewedAt"].as_str().and_then(Timestamp::parse);
                        let answered_by = AnsweredBy {
                            run: row.id,
                            viewed: viewed_at.is_some_and(|at| at <= self.until),
                            heads: row.heads(),
                        };
                        (*section, answered_by)
                    })
                    .collect(),
            }),
        )
    }
}

/// What the second opinion judges: the other checks' newest results made at
/// the PR's current head. `None` when there are none.
pub async fn first_pass_at_head(
    db: &PgPool,
    ref_key: &str,
    head_sha: &str,
) -> sqlx::Result<Option<FirstPass>> {
    let rows = verification_run_rows(db, ref_key).await?;
    first_pass_from(db, &rows, head_sha).await
}

/// [`first_pass_at_head`] for one replay: only its own runs are judged.
pub async fn first_pass_in_replay(
    db: &PgPool,
    replay: &ReplayRuns<'_>,
) -> sqlx::Result<Option<FirstPass>> {
    let rows = replay_run_rows(db, replay).await?;
    first_pass_from(db, &rows, replay.head_sha).await
}

/// [`first_pass_at_head`] among `rows`, newest first.
pub(super) async fn first_pass_from(
    db: &PgPool,
    rows: &[RunRow],
    head_sha: &str,
) -> sqlx::Result<Option<FirstPass>> {
    let results = newest_answers(db, rows).await?;
    let mut answers = Vec::new();
    let mut runs = BTreeMap::new();
    for section in REPORT_SECTIONS.into_iter().filter(|s| is_judged(*s)) {
        let Some((row, report)) = results.get(&section) else {
            continue;
        };
        if !row.holds_at(head_sha) || row.is_not_needed() {
            continue;
        }
        answers.push(SectionAnswer::of(section, row, report, Some(head_sha)));
        runs.insert(
            section,
            JudgedRun {
                run_id: row.id.to_string(),
                ran_on: RanOn::from_meta(&row.meta),
            },
        );
    }
    let answered: Report = answers
        .iter()
        .flat_map(|a| section_of(&a.report, a.section))
        .collect();
    Ok(assemble_report(&answers, Some(head_sha))
        .map(|report| FirstPass::new(&report, &answered, runs)))
}

/// What the PR's own verification runs left behind for one head.
pub struct RecordedHead {
    pub head_sha: String,
    /// When the first run at it started.
    pub first_run_at: Timestamp,
    /// Absent on runs from before it was recorded.
    pub merge_base_sha: Option<String>,
    pub named_tickets: Vec<String>,
    /// How many changed files the checks counted.
    pub changed_files: Option<usize>,
}

/// The one head starting with `head` that this PR was verified at. `None`
/// when there is none, or more than one.
pub async fn recorded_head(
    db: &PgPool,
    ref_key: &str,
    head: &str,
) -> sqlx::Result<Option<RecordedHead>> {
    let mut rows = verification_run_rows(db, ref_key).await?;
    rows.retain(|r| r.head_sha().is_some_and(|h| h.starts_with(head)));
    let heads: HashSet<String> = rows.iter().filter_map(RunRow::head_sha).collect();
    let (Some(first), Some(head_sha), 1) = (rows.last(), heads.iter().next(), heads.len()) else {
        return Ok(None);
    };
    let changed_files = report_from(db, ref_key, &rows, head_sha)
        .await?
        .and_then(|r| serde_json::from_value(r.get("coverage")?.clone()).ok())
        .and_then(|c| match c {
            StoredCoverage::Counted(c) => Some(c.total),
            StoredCoverage::Unknown { .. } => None,
        });
    Ok(Some(RecordedHead {
        head_sha: head_sha.clone(),
        first_run_at: first.started_at,
        merge_base_sha: rows
            .iter()
            .find_map(|r| r.meta.get("mergeBaseSha").and_then(Value::as_str))
            .map(str::to_string),
        named_tickets: last_named_tickets(&rows),
        changed_files,
    }))
}

/// What one replay of a PR found, as the review page reads a report.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayedReport {
    pub report: Option<Report>,
    pub items: Vec<ChecklistItem>,
    /// Over every run, failed ones included.
    pub cost_usd: f64,
    /// How long the runs took, added up, without those whose process went away:
    /// when they stopped isn't known.
    pub run_seconds: i64,
    /// The harness, model and effort each answered section ran on.
    pub models: BTreeMap<ReportSection, String>,
    /// The [`ReplayTag::setup`] of the runs that answered, newest first and
    /// each once: more than one when it changed before a stopped replay went on.
    ///
    /// [`ReplayTag::setup`]: super::verification::run::ReplayTag::setup
    pub setups: Vec<Value>,
}

/// `None` when nothing was replayed under the label.
pub async fn replayed_report(
    db: &PgPool,
    replay: &ReplayRuns<'_>,
) -> sqlx::Result<Option<ReplayedReport>> {
    let head_sha = replay.head_sha;
    let rows = replay_run_rows(db, replay).await?;
    if rows.is_empty() {
        return Ok(None);
    }
    let (mut items, answers) = checklist_items(db, &rows, Some(head_sha), false, |_| false).await?;
    items.retain(|i| i.latest.is_some());
    let mut models = BTreeMap::new();
    let mut setups: Vec<Value> = Vec::new();
    for row in &rows {
        let answered = |i: &&ChecklistItem| i.result.as_ref().is_some_and(|r| r.id == row.id);
        let Some(item) = items.iter().find(answered) else {
            continue;
        };
        if let Some(ran_on) = RanOn::from_meta(&row.meta) {
            let effort = row.meta.get("effort").and_then(Value::as_str);
            let parts = [Some(ran_on.harness.as_str()), Some(&ran_on.model), effort];
            let parts: Vec<&str> = parts.into_iter().flatten().collect();
            models.insert(item.section, parts.join(" "));
        }
        if let Some(setup) = row.meta.get("replaySetup")
            && !setups.contains(setup)
        {
            setups.push(setup.clone());
        }
    }
    Ok(Some(ReplayedReport {
        report: assemble_report(&answers, Some(head_sha)),
        items,
        cost_usd: rows.iter().filter_map(|r| r.cost_usd).sum(),
        run_seconds: rows
            .iter()
            .filter(|r| r.error.as_deref() != Some(INTERRUPTED_ERROR))
            .filter_map(|r| Some((r.finished_at?.0 - r.started_at.0).num_seconds()))
            .sum(),
        models,
        setups,
    }))
}

/// The tickets named for the newest run that recorded any, as the reviewer typed them.
fn last_named_tickets(rows: &[RunRow]) -> Vec<String> {
    rows.iter()
        .find_map(|r| r.meta.get("namedTickets").and_then(Value::as_array))
        .map(|named| {
            named
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Whether a stored report has an answer for `section` in the shape the report
/// view reads. A run that succeeded without one (an older run, or an answer
/// cut short) is passed over, and so is one stored under an older shape.
fn has_answer(report: &Report, section: ReportSection) -> bool {
    let value = report.get(section.as_str());
    if section == ReportSection::Summary {
        return value.is_some_and(Value::is_string);
    }
    let Some(value) = value.filter(|v| v.is_object()) else {
        return false;
    };
    !CHECK_SECTIONS.contains(&section) || value.get("findings").is_some_and(Value::is_array)
}

/// Each section's newest succeeded run with an answer for it. Stored reports
/// are big, so they are loaded a round at a time: each section's next
/// candidate, newest first, until every section has an answer or runs out.
pub(super) async fn newest_answers<'a>(
    db: &PgPool,
    rows: &'a [RunRow],
) -> sqlx::Result<HashMap<ReportSection, (&'a RunRow, Report)>> {
    let mut candidates: Vec<(ReportSection, Vec<&RunRow>, usize)> = REPORT_SECTIONS
        .into_iter()
        .map(|section| {
            let runs = rows
                .iter()
                .filter(|r| r.status == "succeeded" && run_sections(&r.meta).contains(&section))
                .collect();
            (section, runs, 0)
        })
        .collect();
    let mut loaded: HashMap<Uuid, Option<Report>> = HashMap::new();
    let mut found: HashMap<ReportSection, (&RunRow, Report)> = HashMap::new();
    loop {
        let mut wanted: HashSet<Uuid> = HashSet::new();
        for (section, runs, next) in &mut candidates {
            while !found.contains_key(section) && *next < runs.len() {
                let row = runs[*next];
                let Some(report) = loaded.get(&row.id) else {
                    wanted.insert(row.id);
                    break;
                };
                match report {
                    Some(report) if has_answer(report, *section) => {
                        found.insert(*section, (row, report.clone()));
                    }
                    _ => *next += 1,
                }
            }
        }
        if wanted.is_empty() {
            return Ok(found);
        }
        let ids: Vec<Uuid> = wanted.into_iter().collect();
        let fetched: Vec<(Uuid, Option<Value>)> =
            sqlx::query_as("SELECT id, result FROM agent_runs WHERE id = ANY($1)")
                .bind(&ids)
                .fetch_all(db)
                .await?;
        let mut fetched: HashMap<Uuid, Option<Value>> = fetched.into_iter().collect();
        for id in ids {
            let report = match fetched.remove(&id).flatten() {
                Some(Value::Object(map)) => Some(map),
                _ => None,
            };
            loaded.insert(id, report);
        }
    }
}

/// What a check's stored answer leaves out: files it was given and didn't
/// read, or a reading group whose process failed.
pub(super) fn incomplete(report: &Report, section: ReportSection) -> Option<String> {
    let list = |value: Option<&Value>| value.and_then(Value::as_array).cloned().unwrap_or_default();
    let unread = list(report.get(UNREAD_KEY)).len();
    let answer = report.get(section.as_str());
    let failed = ["findings", "concerns"]
        .iter()
        .flat_map(|key| list(answer.and_then(|a| a.get(key))))
        .any(|f| f.get("title").and_then(Value::as_str) == Some(CHECK_FAILED_TITLE));
    let unread = match unread {
        0 => None,
        1 => Some("1 changed file not read".to_string()),
        n => Some(format!("{n} changed files not read")),
    };
    let failed = failed.then(|| "part of it failed".to_string());
    let reasons: Vec<String> = unread.into_iter().chain(failed).collect();
    (!reasons.is_empty()).then(|| reasons.join(", and "))
}

/// The runs a stored second opinion judged.
fn judged_runs(report: &Report, section: ReportSection) -> Option<BTreeSet<String>> {
    let second = report
        .get(section.as_str())
        .filter(|_| section == ReportSection::SecondOpinion)?;
    let runs = second.get("judgedRuns")?.as_object()?.values();
    Some(runs.filter_map(Value::as_str).map(str::to_string).collect())
}

/// A stored report's answer for one section, as the report's fields.
fn section_of(stored: &Report, section: ReportSection) -> Report {
    let mut part = Report::new();
    if section == ReportSection::Summary {
        part.insert(
            "summary".into(),
            stored.get("summary").cloned().unwrap_or(Value::Null),
        );
        part.insert(
            "mustRead".into(),
            stored
                .get("mustRead")
                .filter(|v| !v.is_null())
                .cloned()
                .unwrap_or_else(|| Value::Array(vec![])),
        );
    } else if let Some(value) = stored.get(section.as_str()) {
        part.insert(section.as_str().into(), value.clone());
    }
    part
}

/// The report from each section's newest answer. Answers made at the same
/// commit are checked against each other, so a problem two sections reported
/// shows once; answers from different commits are left alone, since their
/// line numbers may not match. Coverage is counted over the answers at the
/// PR's head, or, when none are, at the newest answer's commit.
pub fn assemble_report(answers: &[SectionAnswer], head_sha: Option<&str>) -> Option<Report> {
    if answers.is_empty() {
        return None;
    }
    let mut by_head: Vec<(Option<&str>, Report)> = Vec::new();
    for answer in answers {
        let at = answer.head_sha.as_deref();
        let part = section_of(&answer.report, answer.section);
        match by_head.iter_mut().find(|(h, _)| *h == at) {
            Some((_, report)) => report.extend(part),
            None => by_head.push((at, part)),
        }
    }
    // Before the parts are cross-checked, so a verdict follows a finding that
    // folds into another check's copy of it.
    if let Some(second) = answers
        .iter()
        .find(|a| a.section == ReportSection::SecondOpinion)
        && let Some((_, part)) = by_head
            .iter_mut()
            .find(|(h, _)| *h == second.head_sha.as_deref())
    {
        attach_opinions(part, |section| {
            answers
                .iter()
                .find(|a| a.section == section)
                .map(|a| a.run_id.as_str())
        });
    }
    let mut report = Report::new();
    for (_, part) in &by_head {
        report.extend(cross_check(part, &mut ReportAudit::default()));
    }

    let counted_at = if answers.iter().any(|a| a.head_sha.as_deref() == head_sha) {
        head_sha
    } else {
        newest(answers).and_then(|a| a.head_sha.as_deref())
    };
    // One coverage per run: an old run can answer for several sections.
    let mut by_run: Vec<(&str, Option<StoredCoverage>)> = Vec::new();
    for a in answers
        .iter()
        .filter(|a| a.head_sha.as_deref() == counted_at)
    {
        let coverage = a
            .report
            .get("coverage")
            .and_then(|c| serde_json::from_value(c.clone()).ok());
        match by_run.iter_mut().find(|(id, _)| *id == a.run_id) {
            Some(entry) => entry.1 = coverage,
            None => by_run.push((&a.run_id, coverage)),
        }
    }
    let coverages: Vec<Option<StoredCoverage>> = by_run.into_iter().map(|(_, c)| c).collect();
    if let Some(coverage) = merge_coverage(&coverages) {
        report.insert(
            "coverage".into(),
            serde_json::to_value(coverage).expect("coverage serializes"),
        );
    }
    Some(report)
}

/// What a set of runs at one commit read between them. A file counts as
/// examined when any run examined it, skimmed when any skimmed it and none
/// examined it, and not examined only when no run did either. A run whose
/// count is unknown is left out, so its reads count for nothing.
pub fn merge_coverage(coverages: &[Option<StoredCoverage>]) -> Option<StoredCoverage> {
    let present: Vec<&StoredCoverage> = coverages.iter().flatten().collect();
    if present.is_empty() {
        return None;
    }
    let known: Vec<&Coverage> = present
        .iter()
        .filter_map(|c| match c {
            StoredCoverage::Counted(c) => Some(c),
            StoredCoverage::Unknown { .. } => None,
        })
        .collect();
    if known.is_empty() {
        return Some(StoredCoverage::Unknown { unknown: true });
    }
    let total = known.iter().map(|c| c.total).max().unwrap_or(0);
    let examined_by = |c: &Coverage, path: &str| {
        !c.not_examined.iter().any(|n| n.path == path) && !c.skimmed.iter().any(|s| s.path == path)
    };
    let mut listed: Vec<&str> = Vec::new();
    for c in &known {
        let paths = c
            .not_examined
            .iter()
            .map(|n| n.path.as_str())
            .chain(c.skimmed.iter().map(|s| s.path.as_str()));
        for path in paths {
            if !listed.contains(&path) {
                listed.push(path);
            }
        }
    }
    let mut skimmed: Vec<SkimmedFile> = Vec::new();
    let mut not_examined: Vec<NotExamined> = Vec::new();
    for path in listed {
        if known.iter().any(|c| examined_by(c, path)) {
            continue;
        }
        let skim = known
            .iter()
            .flat_map(|c| &c.skimmed)
            .find(|s| s.path == path);
        let first = known
            .iter()
            .flat_map(|c| &c.not_examined)
            .find(|n| n.path == path);
        match (skim, first) {
            (Some(skim), _) => skimmed.push(skim.clone()),
            (None, Some(first)) => not_examined.push(first.clone()),
            (None, None) => {}
        }
    }
    Some(StoredCoverage::Counted(Coverage {
        examined: total.saturating_sub(skimmed.len() + not_examined.len()),
        total,
        skimmed,
        not_examined,
        lane_gaps: known
            .iter()
            .flat_map(|c| c.lane_gaps.iter().cloned())
            .collect(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::review_workspaces::verification::REPORT_SECTIONS;
    use crate::features::review_workspaces::verification::report::{JUDGED_KEY, is_folded};

    #[test]
    fn every_section_has_its_own_label() {
        let mut labels: Vec<&str> = REPORT_SECTIONS
            .iter()
            .map(|s| checklist_entry(*s).label)
            .collect();
        labels.sort_unstable();
        labels.dedup();
        assert_eq!(labels.len(), REPORT_SECTIONS.len());
        assert_eq!(
            checklist_entry(ReportSection::Malice).label,
            "Malicious intent"
        );
        assert!(
            REPORT_SECTIONS
                .iter()
                .filter(|s| s.is_repo_section())
                .all(|s| checklist_entry(*s).theme == ChecklistTheme::Repo)
        );
    }

    use crate::features::review_workspaces::coverage::LaneGap;
    use crate::features::review_workspaces::feedback::Agreed;

    #[test]
    fn says_what_a_checks_answer_leaves_out() {
        let of = |unread: Value, findings: Value| {
            let report = json!({ "unread": unread, "tests": { "findings": findings } });
            let Value::Object(report) = report else {
                unreachable!()
            };
            incomplete(&report, ReportSection::Tests)
        };
        let failed = json!([{ "title": CHECK_FAILED_TITLE, "severity": "low" }]);
        assert_eq!(of(json!([]), json!([{ "title": "No test" }])), None);
        assert_eq!(of(Value::Null, json!([])), None);
        assert_eq!(
            of(json!(["a.ts"]), json!([])).as_deref(),
            Some("1 changed file not read")
        );
        assert_eq!(
            of(json!([]), failed.clone()).as_deref(),
            Some("part of it failed")
        );
        assert_eq!(
            of(json!(["a.ts", "b.ts"]), failed).as_deref(),
            Some("2 changed files not read, and part of it failed")
        );
    }

    fn coverage(edit: impl FnOnce(&mut Coverage)) -> Coverage {
        let mut c = Coverage {
            examined: 0,
            total: 3,
            skimmed: vec![],
            not_examined: vec![],
            lane_gaps: vec![],
        };
        edit(&mut c);
        c
    }

    fn gap(path: &str, reason: &str) -> NotExamined {
        NotExamined {
            path: path.into(),
            reason: reason.into(),
        }
    }

    fn lockfile() -> SkimmedFile {
        SkimmedFile {
            path: "bun.lock".into(),
            kind: "lockfile".into(),
        }
    }

    fn counted(c: Coverage) -> Option<StoredCoverage> {
        Some(StoredCoverage::Counted(c))
    }

    #[test]
    fn merging_counts_a_file_examined_when_any_run_examined_it() {
        let merged = merge_coverage(&[
            counted(coverage(|c| {
                c.not_examined = vec![gap("a.ts", "not opened"), gap("b.ts", "not opened")];
                c.skimmed = vec![lockfile()];
            })),
            counted(coverage(|c| {
                c.not_examined = vec![gap("b.ts", "read in part"), gap("bun.lock", "not opened")];
                c.lane_gaps = vec![LaneGap {
                    check: "Test quality".into(),
                    paths: vec!["b.ts".into()],
                }];
            })),
        ]);
        assert_eq!(
            merged,
            counted(Coverage {
                examined: 1,
                total: 3,
                skimmed: vec![lockfile()],
                not_examined: vec![gap("b.ts", "not opened")],
                lane_gaps: vec![LaneGap {
                    check: "Test quality".into(),
                    paths: vec!["b.ts".into()],
                }],
            })
        );
    }

    #[test]
    fn merging_leaves_out_a_run_whose_count_is_unknown_and_is_unknown_only_when_every_runs_is() {
        let unknown = Some(StoredCoverage::Unknown { unknown: true });
        let one = coverage(|c| c.not_examined = vec![gap("a.ts", "not opened")]);
        assert_eq!(
            merge_coverage(&[unknown.clone(), counted(one.clone())]),
            counted(Coverage { examined: 2, ..one })
        );
        assert_eq!(merge_coverage(std::slice::from_ref(&unknown)), unknown);
        assert_eq!(merge_coverage(&[None]), None);
    }

    fn finding() -> Value {
        json!({ "title": "b is never read", "detail": "d", "severity": "medium", "path": "src/a.ts", "line": 2 })
    }

    fn answer(
        section: ReportSection,
        head: &str,
        report: Value,
        minutes_ago: i64,
    ) -> SectionAnswer {
        SectionAnswer {
            section,
            head_sha: Some(head.into()),
            run_id: format!("{}@{head}", section.as_str()),
            started_at: Timestamp(chrono::Utc::now() - chrono::Duration::minutes(minutes_ago)),
            report: report.as_object().unwrap().clone(),
        }
    }

    fn with_coverage(mut report: Value, c: Coverage) -> Value {
        report["coverage"] = serde_json::to_value(c).unwrap();
        report
    }

    fn findings(report: &Report, section: &str) -> usize {
        report[section]["findings"].as_array().unwrap().len()
    }

    #[test]
    fn assembling_shows_a_problem_once_when_both_answers_are_from_the_same_commit() {
        let report = assemble_report(
            &[
                answer(
                    ReportSection::Tests,
                    "h1",
                    with_coverage(
                        json!({ "tests": { "status": "issues", "findings": [finding()] } }),
                        coverage(|_| {}),
                    ),
                    0,
                ),
                answer(
                    ReportSection::Quality,
                    "h1",
                    with_coverage(
                        json!({ "quality": { "status": "issues", "findings": [finding()] } }),
                        coverage(|_| {}),
                    ),
                    0,
                ),
            ],
            Some("h1"),
        )
        .unwrap();
        assert_eq!(findings(&report, "tests"), 1);
        assert_eq!(
            report["quality"],
            json!({ "status": "pass", "findings": [] })
        );
    }

    #[test]
    fn assembling_never_shows_a_check_as_passing_when_a_command_didnt_pass() {
        let repo = |findings: Value, command: &str| {
            json!({ "repoVerify": {
                "status": "incomplete", "findings": findings,
                "commands": [{ "status": "passed" }, { "status": command }],
            } })
        };
        let status = |other: Value, repo: Value| {
            let answers = [
                answer(ReportSection::Tests, "h1", other, 0),
                answer(ReportSection::RepoVerify, "h1", repo, 0),
            ];
            assemble_report(&answers, Some("h1")).unwrap()["repoVerify"]["status"].clone()
        };
        let clean = json!({ "tests": { "status": "pass", "findings": [] } });
        let same = json!({ "tests": { "status": "issues", "findings": [finding()] } });
        for unrun in ["couldnt-run", "not-run"] {
            assert_eq!(status(clean.clone(), repo(json!([]), unrun)), "incomplete");
            // Its only finding shows under the other check instead.
            assert_eq!(
                status(same.clone(), repo(json!([finding()]), unrun)),
                "incomplete"
            );
        }
        assert_eq!(status(clean, repo(json!([]), "passed")), "pass");
    }

    #[test]
    fn assembling_keeps_both_when_the_answers_are_from_different_commits_whose_lines_may_differ() {
        let report = assemble_report(
            &[
                answer(
                    ReportSection::Tests,
                    "h2",
                    with_coverage(
                        json!({ "tests": { "status": "issues", "findings": [finding()] } }),
                        coverage(|_| {}),
                    ),
                    0,
                ),
                answer(
                    ReportSection::Quality,
                    "h1",
                    with_coverage(
                        json!({ "quality": { "status": "issues", "findings": [finding()] } }),
                        coverage(|_| {}),
                    ),
                    0,
                ),
            ],
            Some("h2"),
        )
        .unwrap();
        assert_eq!(findings(&report, "tests"), 1);
        assert_eq!(findings(&report, "quality"), 1);
    }

    #[test]
    fn assembling_keeps_a_verdict_when_its_finding_folds_into_another_checks_copy() {
        let second = json!({ "secondOpinion": {
            "status": "issues",
            // Repeats the finding it judged, so it shows once, on the original.
            "findings": [finding()],
            "verdicts": [{
                "verdict": "agree", "reason": "r",
                "target": { "runId": "quality@h1", "section": "quality", "title": "b is never read", "path": "src/a.ts", "line": 2 },
            }],
        } });
        let one = |key: &str| json!({ key: { "status": "issues", "findings": [finding()] } });
        let report = assemble_report(
            &[
                answer(ReportSection::Tests, "h1", one("tests"), 0),
                answer(ReportSection::Quality, "h1", one("quality"), 0),
                answer(ReportSection::SecondOpinion, "h1", second, 0),
            ],
            Some("h1"),
        )
        .unwrap();
        let kept = &report["tests"]["findings"][0];
        assert_eq!(kept["secondOpinion"]["verdict"], "agree");
        assert_eq!(kept["alsoIn"], json!(["quality", "secondOpinion"]));
        assert_eq!(findings(&report, "secondOpinion"), 0);
    }

    /// What the second opinion says of the quality check's finding, with `over` merged in.
    fn opinion(over: Value) -> Value {
        let mut opinion = json!({ "verdict": "disagree", "reason": "r", "path": "src/a.ts", "line": 9, "quote": "b();" });
        for (key, value) in over.as_object().unwrap() {
            opinion[key] = value.clone();
        }
        opinion
    }

    /// A finding of a run the second opinion judged and disproved.
    fn disproved() -> Value {
        let judged = json!({
            JUDGED_KEY: true, "security": false, "secondOpinion": opinion(json!({})),
        });
        with(finding(), judged)
    }

    /// The report of `section` answering `found`, which already carries its opinion.
    fn judged(answers: &[(ReportSection, Value)]) -> Report {
        let answers: Vec<SectionAnswer> = answers
            .iter()
            .map(|(section, found)| {
                let body = json!({ "status": "issues", "findings": [found] });
                answer(*section, "h1", json!({ section.as_str(): body }), 0)
            })
            .collect();
        assemble_report(&answers, Some("h1")).unwrap()
    }

    fn with(mut item: Value, over: Value) -> Value {
        for (key, value) in over.as_object().unwrap() {
            item[key] = value.clone();
        }
        item
    }

    #[test]
    fn folds_only_a_low_or_medium_finding_disproved_with_a_line() {
        use ReportSection::{Malice, Quality, RepoVerify, Security};
        let folds = |section: ReportSection, over: Value| {
            let report = judged(&[(section, with(disproved(), over))]);
            is_folded(&report[section.as_str()]["findings"][0])
        };
        assert!(folds(Quality, json!({})));
        assert!(folds(Quality, json!({ "severity": "low" })));

        assert!(!folds(Quality, json!({ "severity": "high" })));
        assert!(!folds(Quality, json!({ "severity": null })));
        assert!(!folds(Quality, json!({ "title": CHECK_FAILED_TITLE })));
        for over in [
            json!({ "verdict": "unsure" }),
            json!({ "verdict": "agree" }),
            json!({ "line": null }),
            json!({ "path": null }),
            json!({ "quote": null }),
        ] {
            assert!(
                !folds(Quality, json!({ "secondOpinion": opinion(over.clone()) })),
                "{over}"
            );
        }
        for section in [Security, Malice, RepoVerify] {
            assert!(!folds(section, json!({})), "{section:?}");
        }
        for security in [json!(true), Value::Null] {
            assert!(!folds(Quality, json!({ "security": security })));
        }
        // Not the model's to say.
        let claimed = json!({ "secondOpinion": null, "folded": true });
        assert!(!folds(Quality, claimed));
    }

    #[test]
    fn a_problem_another_check_reported_too_folds_only_when_no_copy_forbids_it() {
        use ReportSection::{Improvements, Quality, RepoVerify, Security, Tests};
        let disproved = disproved();
        let shown = |section: ReportSection, over: Value| {
            let other = with(disproved.clone(), over);
            let report = judged(&[(Quality, disproved.clone()), (section, other)]);
            let lists = [Quality, section].map(|s| report[s.as_str()]["findings"].clone());
            let items: Vec<Value> = lists
                .iter()
                .flat_map(|l| l.as_array().unwrap().clone())
                .collect();
            assert_eq!(items.len(), 1, "{items:?}");
            !is_folded(&items[0])
        };
        assert!(!shown(Tests, json!({})));
        assert!(shown(Security, json!({})));
        // Its copy is the one dropped, unlike those above.
        assert!(shown(RepoVerify, json!({})));
        let agrees = json!({ "secondOpinion": opinion(json!({ "verdict": "agree" })) });
        assert!(shown(Improvements, agrees));
        assert!(shown(Tests, json!({ "severity": "high" })));
        assert!(shown(
            Tests,
            json!({ "secondOpinion": opinion(json!({ "verdict": "agree" })) })
        ));
        assert!(shown(Tests, json!({ "security": true })));
        assert!(shown(Tests, json!({ "security": null })));
    }

    #[test]
    fn a_finding_folds_only_when_every_report_of_it_is_of_a_run_that_was_judged() {
        use ReportSection::{Quality, Tests};
        let mut run_again = disproved();
        run_again.as_object_mut().unwrap().remove(JUDGED_KEY);
        let folds = |quality: &Value, tests: &Value| {
            let report = judged(&[(Quality, quality.clone()), (Tests, tests.clone())]);
            let kept = &report["tests"]["findings"][0];
            assert_eq!(kept["alsoIn"], json!(["quality"]));
            assert!(kept.get(JUDGED_KEY).is_none());
            is_folded(kept)
        };
        assert!(folds(&disproved(), &disproved()));
        assert!(!folds(&run_again, &disproved()));
        assert!(!folds(&disproved(), &run_again));
    }

    #[test]
    fn a_folded_finding_takes_no_must_read_flag_away() {
        let flags = |found: Value| {
            let summary = json!({ "summary": "s", "mustRead": [{
                "path": "src/a.ts", "reason": "r", "flags": [{ "note": "b is never read", "line": 2 }],
            }] });
            let quality = json!({ "quality": { "status": "issues", "findings": [found] } });
            let answers = [
                answer(ReportSection::Summary, "h1", summary, 0),
                answer(ReportSection::Quality, "h1", quality, 0),
            ];
            let report = assemble_report(&answers, Some("h1")).unwrap();
            report["mustRead"][0]["flags"]
                .as_array()
                .map_or(0, Vec::len)
        };
        assert_eq!(flags(finding()), 0);
        assert_eq!(flags(disproved()), 1);
    }

    #[test]
    fn what_the_reviewer_agreed_with_is_never_folded() {
        let disproved = disproved();
        let agreed = with(disproved.clone(), json!({ AGREED_KEY: true }));
        for answers in [
            vec![(ReportSection::Quality, agreed.clone())],
            vec![
                (ReportSection::Quality, disproved.clone()),
                (ReportSection::Tests, agreed.clone()),
            ],
            vec![
                (ReportSection::Quality, agreed),
                (ReportSection::Tests, disproved),
            ],
        ] {
            let report = judged(&answers);
            let shown: Vec<&Value> = ["quality", "tests"]
                .iter()
                .filter_map(|key| report.get(*key)?["findings"].get(0))
                .collect();
            assert_eq!(shown.len(), 1);
            assert!(!is_folded(shown[0]));
            assert!(shown[0].get(AGREED_KEY).is_none());
        }
    }

    /// The reviewer's rejection of `item`, `minutes_ago`, on a run no longer shown.
    fn rejection(item: Value, minutes_ago: i64) -> Rejected {
        Rejected {
            id: Uuid::new_v4(),
            run_id: format!("run {minutes_ago}"),
            section: "quality".into(),
            kind: "finding".into(),
            item_key: item["title"].to_string(),
            item: with(item, json!({ "rating": "medium" })),
            reason: Some(format!("wrong {minutes_ago}")),
            at: minutes(minutes_ago),
            undated: false,
            page: HashSet::new(),
            covers: Vec::new(),
            copies: Vec::new(),
        }
    }

    fn agreed(item: Value, at: Option<Timestamp>) -> Agreed {
        Agreed {
            item,
            run_id: at.map(|_| "agreed".into()),
            at,
        }
    }

    fn minutes(ago: i64) -> Timestamp {
        Timestamp(chrono::Utc::now() - chrono::Duration::minutes(ago))
    }

    /// The run [`shown`] gives a section's findings.
    fn run_of(section: ReportSection) -> String {
        format!("{}@h1", section.as_str())
    }

    /// The findings, gaps and concerns shown for `found`, by section, once the reviewer has `said`
    /// that. What they rejected was all there was of its title then, but for what was `left`.
    fn shown_after(
        said: &ItemAnswers,
        found: &[(ReportSection, Vec<Value>)],
        left: &[OnPage],
    ) -> Vec<Value> {
        let mut answers: Vec<SectionAnswer> = found
            .iter()
            .map(|(section, found)| {
                let key = findings_key(*section).unwrap();
                let body = json!({ "status": "issues", key: found });
                answer(*section, "h1", json!({ section.as_str(): body }), 0)
            })
            .collect();
        let mut said = ItemAnswers {
            agreed: said.agreed.clone(),
            rejected: said.rejected.clone(),
        };
        let page: Vec<OnPage> = said
            .rejected
            .iter()
            .map(|r| (r.run_id.clone(), r.item.clone()))
            .chain(left.iter().cloned())
            .collect();
        let pages: Vec<_> = said
            .rejected
            .iter()
            .map(|r| {
                let on_page = |run: &String| *run == r.run_id || left.iter().any(|(l, _)| l == run);
                let found: Vec<OnPage> = page
                    .iter()
                    .filter(|(run, _)| on_page(run))
                    .cloned()
                    .collect();
                (found.iter().map(|(run, _)| run.clone()).collect(), found)
            })
            .collect();
        set_pages(&mut said.rejected, &pages);
        mark_items(&mut answers, &said);
        let report = assemble_report(&answers, Some("h1")).unwrap();
        found
            .iter()
            .flat_map(|(section, _)| {
                report[section.as_str()][findings_key(*section).unwrap()]
                    .as_array()
                    .unwrap()
            })
            .cloned()
            .collect()
    }

    fn shown(said: &ItemAnswers, found: &[(ReportSection, Vec<Value>)]) -> Vec<Value> {
        shown_after(said, found, &[])
    }

    /// Whether each finding is folded, and whether it carries the reviewer's rejection.
    fn folds(found: &[Value]) -> Vec<(bool, bool)> {
        found
            .iter()
            .map(|f| (is_folded(f), f.get("rejectedBefore").is_some()))
            .collect()
    }

    fn rejected(items: Vec<Rejected>) -> ItemAnswers {
        ItemAnswers {
            agreed: vec![],
            rejected: items,
        }
    }

    fn harmless(over: Value) -> Value {
        with(with(finding(), json!({ "security": false })), over)
    }

    #[test]
    fn a_rejection_folds_the_same_finding_again_unless_it_could_matter_more_now() {
        use ReportSection::{Claims, Malice, Quality, RepoVerify, Risk, Security};
        let said = rejected(vec![rejection(finding(), 5)]);
        let folds = |section: ReportSection, over: Value| {
            let shown = shown(&said, &[(section, vec![harmless(over)])]);
            assert_eq!(shown[0]["rejectedBefore"]["reason"], "wrong 5");
            assert!(shown[0].get(REJECTED_KEY).is_none());
            assert_eq!(
                shown[0]["rejectedBefore"]["folds"] == true,
                is_folded(&shown[0])
            );
            is_folded(&shown[0])
        };
        // Its line moved, and its title was quoted differently.
        assert!(folds(Quality, json!({ "line": 90 })));
        assert!(folds(Quality, json!({ "title": "`B` is never  read." })));
        assert!(folds(Quality, json!({ "severity": "low" })));
        for section in [RepoVerify, Claims, Risk] {
            assert!(folds(section, json!({})), "{section:?}");
        }

        for (section, over) in [
            (Quality, json!({ "severity": "high" })),
            (Quality, json!({ "severity": null })),
            (Quality, json!({ "security": true })),
            (Quality, json!({ "security": null })),
            (Claims, json!({ "security": true })),
            (Risk, json!({ "severity": "high" })),
            (Security, json!({})),
            (Malice, json!({})),
        ] {
            assert!(!folds(section, over.clone()), "{section:?} {over}");
        }
    }

    #[test]
    fn a_finding_like_a_rejected_one_only_says_so() {
        let said = rejected(vec![rejection(
            with(
                finding(),
                json!({ "title": "Missing null check in parseUser" }),
            ),
            5,
        )]);
        let other = json!({ "title": "Missing null check in parseToken" });
        let shown = shown(&said, &[(ReportSection::Quality, vec![harmless(other)])]);
        assert_eq!(folds(&shown), [(false, true)]);
        // Taking that rejection back would bring back the other finding.
        assert_eq!(shown[0]["rejectedBefore"]["answers"], json!([]));

        for over in [
            json!({ "title": "The lock is never released" }),
            json!({ "path": "src/b.ts" }),
        ] {
            let found = vec![harmless(over)];
            assert_eq!(
                folds(&shown_after(&said, &[(ReportSection::Quality, found)], &[])),
                [(false, false)]
            );
        }
    }

    #[test]
    fn the_closest_rejection_decides_and_then_the_newest() {
        let folds = |closest: (&str, i64), other: (&str, &str, i64)| {
            let mut near = rejection(finding(), closest.1);
            near.item["rating"] = closest.0.into();
            let mut far = rejection(with(finding(), json!({ "title": other.0 })), other.2);
            far.item["rating"] = other.1.into();
            let found = vec![harmless(json!({}))];
            let shown = shown(
                &rejected(vec![far, near]),
                &[(ReportSection::Quality, found)],
            );
            is_folded(&shown[0])
        };
        let (same, similar) = ("b is never read", "b is read never");
        // It is rated medium now.
        assert!(folds(("medium", 9), (similar, "low", 5)));
        assert!(!folds(("low", 9), (similar, "medium", 5)));
        assert!(folds(("medium", 5), (same, "low", 9)));
        assert!(!folds(("low", 5), (same, "medium", 9)));
    }

    #[test]
    fn a_finding_rated_higher_than_when_it_was_rejected_stays() {
        let folds = |rating: Value| {
            let mut said = rejection(finding(), 5);
            said.item["rating"] = rating;
            let found = vec![harmless(json!({}))];
            let shown = shown(&rejected(vec![said]), &[(ReportSection::Quality, found)]);
            is_folded(&shown[0])
        };
        assert!(folds(json!("medium")));
        assert!(folds(json!("high")));
        assert!(!folds(json!("low")));
        assert!(!folds(Value::Null));
    }

    #[test]
    fn findings_of_one_title_fold_only_when_all_of_them_were_rejected() {
        let two = || {
            let found = [json!({ "line": 40 }), json!({ "line": 90 })].map(harmless);
            [(ReportSection::Quality, found.to_vec())]
        };
        let one = rejection(finding(), 5);
        let mut other = rejection(with(finding(), json!({ "line": 60 })), 4);
        // Either could be the one that was rejected.
        assert_eq!(
            folds(&shown(&rejected(vec![one.clone()]), &two())),
            [(false, true), (false, true)]
        );
        let lower = [
            json!({ "line": 40 }),
            json!({ "line": 90, "severity": "low" }),
        ]
        .map(harmless);
        assert_eq!(
            folds(&shown(
                &rejected(vec![one.clone()]),
                &[(ReportSection::Quality, lower.to_vec())]
            )),
            [(false, true), (false, true)]
        );
        // Rejecting one finding on two runs is still one finding.
        assert_eq!(
            folds(&shown(&rejected(vec![one.clone(), other.clone()]), &two())),
            [(false, true), (false, true)]
        );
        // So is one that two checks reported.
        let copy = rejection(with(finding(), json!({ "line": 3 })), 4);
        assert_eq!(
            folds(&shown_after(
                &rejected(vec![one.clone(), copy]),
                &two(),
                // Puts both rejections on one page.
                &[(
                    one.run_id.clone(),
                    with(finding(), json!({ "title": "Other" }))
                )]
            )),
            [(false, true), (false, true)]
        );
        // Nor can one of two findings at the same line be told from the other.
        let twin = [(one.run_id.clone(), finding())];
        let again = [(ReportSection::Quality, vec![harmless(json!({}))])];
        assert_eq!(
            folds(&shown_after(&rejected(vec![one.clone()]), &again, &twin)),
            [(false, true)]
        );
        other.run_id = one.run_id.clone();
        assert_eq!(
            folds(&shown(&rejected(vec![one, other]), &two())),
            [(true, true), (true, true)]
        );
    }

    #[test]
    fn a_finding_folds_only_for_as_many_rejected_ones_rated_as_high() {
        let of = |line: u32, rating: &str| json!({ "line": line, "severity": rating });
        // One rated low and one rated medium, rejected in either order.
        for (low_ago, medium_ago) in [(5, 4), (4, 5)] {
            let mut low = rejection(with(finding(), json!({ "line": 40 })), low_ago);
            low.item["rating"] = "low".into();
            let mut medium = rejection(with(finding(), json!({ "line": 90 })), medium_ago);
            (low.run_id, medium.run_id) = ("one".into(), "one".into());
            let said = rejected(vec![low, medium]);
            let folded = |now: &[Value]| {
                let found = now.iter().cloned().map(harmless).collect();
                let shown = shown(&said, &[(ReportSection::Quality, found)]);
                shown.iter().map(is_folded).collect::<Vec<_>>()
            };
            assert_eq!(folded(&[of(40, "low"), of(90, "medium")]), [true, true]);
            assert_eq!(
                folded(&[of(40, "medium"), of(90, "medium")]),
                [false, false]
            );
            assert_eq!(folded(&[of(90, "medium")]), [true]);
            assert_eq!(folded(&[of(40, "low"), of(90, "low")]), [true, true]);

            // Two checks' copies of one finding, each rejected on its own card.
            let mut low = rejection(finding(), low_ago);
            low.item["rating"] = "low".into();
            let medium = rejection(finding(), medium_ago);
            let page = [low.run_id.clone(), medium.run_id.clone()]
                .map(|run| (run, with(finding(), json!({ "title": "Other" }))));
            let again = [(ReportSection::Quality, vec![harmless(json!({}))])];
            let shown = shown_after(&rejected(vec![low, medium]), &again, &page);
            assert_eq!(folds(&shown), [(true, true)]);
        }
    }

    #[test]
    fn a_finding_left_beside_the_rejected_one_never_folds_for_it() {
        let said = rejected(vec![rejection(finding(), 5)]);
        let again = [(
            ReportSection::Quality,
            vec![harmless(json!({ "line": 90 }))],
        )];
        let left = |run: &str, over: Value| {
            let left = [(run.to_string(), with(finding(), over))];
            folds(&shown_after(&said, &again, &left))
        };
        let run = said.rejected[0].run_id.as_str();
        assert_eq!(left(run, json!({ "line": 3 })), [(false, true)]);
        assert_eq!(left("tests", json!({ "line": 40 })), [(false, true)]);
        // Another check's copy of it, or another problem.
        assert_eq!(left("tests", json!({ "line": 3 })), [(true, true)]);
        assert_eq!(
            left(run, json!({ "title": "The lock is never released" })),
            [(true, true)]
        );
    }

    #[test]
    fn on_the_run_it_was_made_on_a_rejection_is_of_that_line_alone() {
        use ReportSection::{Quality, Tests};
        let mut said = rejection(finding(), 5);
        said.run_id = run_of(Quality);
        let said = rejected(vec![said]);
        let found = [json!({}), json!({ "line": 3 })].map(harmless).to_vec();
        let left = [
            (run_of(Quality), found[1].clone()),
            (run_of(Tests), harmless(json!({ "line": 90 }))),
        ];
        let found = [(Quality, found), (Tests, vec![left[1].1.clone()])];
        assert_eq!(
            folds(&shown_after(&said, &found, &left)),
            [(true, true), (false, false), (false, false)]
        );
    }

    #[test]
    fn undoing_a_rejection_names_every_answer_that_would_fold_it_again() {
        let moved = with(finding(), json!({ "line": 40 }));
        let reworded = with(finding(), json!({ "title": "b is read never" }));
        let said = rejected(vec![
            rejection(finding(), 5),
            rejection(moved, 9),
            rejection(reworded, 7),
        ]);
        let shown = shown(
            &said,
            &[(ReportSection::Quality, vec![harmless(json!({}))])],
        );
        let before = &shown[0]["rejectedBefore"];
        assert_eq!(before["reason"], "wrong 5");
        let runs: Vec<&Value> = before["answers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| &a["runId"])
            .collect();
        assert_eq!(runs, ["run 5", "run 9"]);
        assert_eq!(before["answers"][1]["item"]["line"], 40);
    }

    #[test]
    fn only_agreeing_later_with_something_as_close_cancels_a_rejection() {
        let rejected_title = "b is never read";
        let folds = |title: &str, at: Option<Timestamp>| {
            let said = ItemAnswers {
                agreed: vec![agreed(with(finding(), json!({ "title": title })), at)],
                rejected: vec![rejection(finding(), 5)],
            };
            let found = vec![harmless(json!({}))];
            folds(&shown(&said, &[(ReportSection::Quality, found)]))[0]
        };
        assert_eq!(folds(rejected_title, Some(minutes(9))), (true, true));
        assert_eq!(folds(rejected_title, Some(minutes(1))), (false, false));
        assert_eq!(folds("b is read never", Some(minutes(1))), (true, true));
        // An accepted draft doesn't say when.
        assert_eq!(folds(rejected_title, None), (false, false));
        assert_eq!(folds("b is read never", None), (true, true));
    }

    #[test]
    fn an_older_agreement_with_that_very_finding_outweighs_rejecting_a_similar_one() {
        let said = ItemAnswers {
            agreed: vec![agreed(finding(), Some(minutes(9)))],
            rejected: vec![rejection(
                with(finding(), json!({ "title": "b is read never" })),
                5,
            )],
        };
        let found = vec![harmless(json!({}))];
        let shown = shown(&said, &[(ReportSection::Quality, found)]);
        assert!(shown[0].get("rejectedBefore").is_none());
    }

    #[test]
    fn one_the_second_opinion_folds_stays_its_own_when_the_rejection_only_notes_it() {
        let said = rejected(vec![rejection(
            with(finding(), json!({ "title": "b is read never" })),
            5,
        )]);
        let mut answers = [answer(
            ReportSection::Quality,
            "h1",
            json!({ "quality": { "status": "issues", "findings": [
                with(disproved(), json!({ "security": false })),
            ] } }),
            0,
        )];
        mark_items(&mut answers, &said);
        let report = judged(&[(
            ReportSection::Quality,
            answers[0].report["quality"]["findings"][0].clone(),
        )]);
        let shown = &report["quality"]["findings"][0];
        assert!(is_folded(shown), "{shown}");
        assert_eq!(shown["rejectedBefore"]["reason"], "wrong 5");
        assert!(shown["rejectedBefore"].get("folds").is_none());
    }

    #[test]
    fn a_problem_several_checks_report_folds_once_unless_one_of_them_forbids_it() {
        use ReportSection::{Quality, Security, Tests};
        let said = rejected(vec![rejection(finding(), 5)]);
        let folds = |section: ReportSection, over: Value| {
            let found = [
                (Quality, vec![harmless(json!({}))]),
                (section, vec![harmless(over)]),
            ];
            let shown = shown(&said, &found);
            assert_eq!(shown.len(), 1, "{shown:?}");
            assert_eq!(
                shown[0]["rejectedBefore"]["answers"]
                    .as_array()
                    .map(Vec::len),
                Some(1)
            );
            is_folded(&shown[0])
        };
        assert!(folds(Tests, json!({})));
        assert!(!folds(Tests, json!({ "severity": "high" })));
        assert!(!folds(Tests, json!({ "security": true })));
        assert!(!folds(Security, json!({})));
    }

    #[test]
    fn a_problem_several_checks_report_stays_when_only_some_of_the_reports_were_rejected() {
        use ReportSection::{Quality, Tests};
        let reworded = || json!({ "title": "b is read never" });
        let found = [
            (Tests, vec![harmless(reworded())]),
            (Quality, vec![harmless(json!({}))]),
        ];
        // The dropped copy has the rejected title, and the finding kept in view only a similar one.
        let mut said = rejected(vec![rejection(finding(), 5)]);
        assert_eq!(folds(&shown(&said, &found)), [(false, true)]);
        said.rejected
            .push(rejection(with(finding(), reworded()), 4));
        assert_eq!(folds(&shown(&said, &found)), [(true, true)]);
        said.agreed = vec![agreed(with(finding(), reworded()), Some(minutes(1)))];
        assert_eq!(folds(&shown(&said, &found)), [(false, true)]);
    }

    #[test]
    fn rejecting_a_finding_rejects_the_copies_its_card_named() {
        use ReportSection::{Quality, Tests};
        let reworded = || with(finding(), json!({ "title": "b is read never" }));
        let found = |copy: Value| {
            let copy = with(reworded(), copy);
            [
                (Tests, vec![harmless(json!({}))]),
                (Quality, vec![with(copy, json!({ "security": false }))]),
            ]
        };
        let copy = |run: &str| [(run.to_string(), reworded())];
        let mut one = rejection(finding(), 5);
        // On a later run of both checks.
        let mut said = rejected(vec![one.clone()]);
        let again = |said: &ItemAnswers, over: Value, copy: &[OnPage]| {
            folds(&shown_after(said, &found(over), copy))
        };
        assert_eq!(again(&said, json!({}), &copy("quality")), [(true, true)]);
        // The copy wasn't there then, or has become another one.
        assert_eq!(again(&said, json!({}), &[]), [(false, true)]);
        let other = json!({ "title": "b is never read here" });
        assert_eq!(again(&said, other, &copy("quality")), [(false, true)]);
        // It was a finding of its own then, which they left.
        let apart = [("quality".into(), with(reworded(), json!({ "line": 90 })))];
        assert_eq!(again(&said, json!({}), &apart), [(false, true)]);
        said.agreed = vec![agreed(reworded(), Some(minutes(1)))];
        assert_eq!(again(&said, json!({}), &copy("quality")), [(false, true)]);

        // On the runs it was rejected on.
        one.run_id = run_of(Tests);
        let said = rejected(vec![one]);
        let shown = copy(&run_of(Quality));
        assert_eq!(again(&said, json!({}), &shown), [(true, true)]);
        // The other check has since run again and reports it for the first time.
        assert_eq!(again(&said, json!({}), &[]), [(false, true)]);
        let high = json!({ "severity": "high" });
        assert_eq!(again(&said, high, &shown), [(false, true)]);
    }

    #[test]
    fn a_rejection_with_an_action_that_may_have_come_later_only_says_so() {
        let mut said = rejection(finding(), 5);
        said.undated = true;
        let again = [(ReportSection::Quality, vec![harmless(json!({}))])];
        let shown = |said: &Rejected| folds(&shown(&rejected(vec![said.clone()]), &again));
        assert_eq!(shown(&said), [(false, true)]);
        said.run_id = run_of(ReportSection::Quality);
        assert_eq!(shown(&said), [(false, true)]);
        said.undated = false;
        assert_eq!(shown(&said), [(true, true)]);
    }

    #[test]
    fn a_rejected_finding_takes_its_must_read_flag_along() {
        let summary = json!({ "summary": "s", "mustRead": [{
            "path": "src/a.ts", "reason": "r", "flags": [{ "note": "b is never read", "line": 2 }],
        }] });
        let quality =
            json!({ "quality": { "status": "issues", "findings": [harmless(json!({}))] } });
        let mut answers = [
            answer(ReportSection::Summary, "h1", summary, 0),
            answer(ReportSection::Quality, "h1", quality, 0),
        ];
        let mut said = rejection(finding(), 5);
        said.covers = vec![Some(Severity::Medium)];
        mark_items(&mut answers, &rejected(vec![said]));
        let report = assemble_report(&answers, Some("h1")).unwrap();
        assert!(is_folded(&report["quality"]["findings"][0]));
        let flags = report["mustRead"][0]["flags"]
            .as_array()
            .map_or(0, Vec::len);
        assert_eq!(flags, 0);
    }

    #[test]
    fn a_partial_claim_shown_on_a_folded_finding_stands_on_its_own_again() {
        let report = |found: Value| {
            let claims = json!({ "claims": { "items": [{
                "claim": "b is never read", "source": "description", "status": "partial",
                "evidence": "e", "path": "src/a.ts", "line": 2,
            }], "gaps": [] } });
            let quality = json!({ "quality": { "status": "issues", "findings": [found] } });
            let answers = [
                answer(ReportSection::Claims, "h1", claims, 0),
                answer(ReportSection::Quality, "h1", quality, 0),
            ];
            assemble_report(&answers, Some("h1")).unwrap()["claims"]["items"][0].clone()
        };
        assert_eq!(report(finding())["coveredBy"], "quality");
        assert!(report(disproved()).get("coveredBy").is_none());
    }

    #[test]
    fn assembling_counts_coverage_at_the_prs_head_or_at_the_newest_answers_commit_when_none_is() {
        let old = coverage(|c| c.not_examined = vec![gap("a.ts", "not opened")]);
        let answers = [
            answer(
                ReportSection::Summary,
                "h1",
                with_coverage(json!({ "summary": "s", "mustRead": [] }), old),
                30,
            ),
            answer(
                ReportSection::Tests,
                "h2",
                with_coverage(
                    json!({ "tests": { "status": "pass", "findings": [] } }),
                    coverage(|_| {}),
                ),
                5,
            ),
        ];
        let examined = |head: &str| {
            assemble_report(&answers, Some(head)).unwrap()["coverage"]["examined"].clone()
        };
        assert_eq!(examined("h1"), 2);
        assert_eq!(examined("h2"), 3);
        assert_eq!(examined("h3"), 3);
    }

    #[test]
    fn assembling_has_nothing_to_show_before_any_section_has_an_answer() {
        assert_eq!(assemble_report(&[], Some("h1")), None);
    }

    #[test]
    fn reads_which_sections_a_run_wrote_from_its_meta_adding_the_summary_every_older_run_wrote() {
        use ReportSection as S;
        assert_eq!(
            run_sections(&json!({ "sections": ["tests"], "format": 2 })),
            [S::Tests]
        );
        assert_eq!(
            run_sections(&json!({ "sections": ["flow", "tests"] })),
            [S::Summary, S::Tests, S::Flow]
        );
        // Before sections could be picked, a run wrote the summary, risk and the checks.
        let mut legacy = vec![S::Summary, S::Risk];
        legacy.extend(CHECK_SECTIONS.iter().filter(|s| **s != S::SecondOpinion));
        assert_eq!(run_sections(&json!({})), legacy);
        assert_eq!(
            run_sections(&json!({ "sections": ["tests"] })),
            [S::Summary, S::Tests]
        );
    }
}
