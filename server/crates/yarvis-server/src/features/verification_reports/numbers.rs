//! What a report says, counted in code from the reports, the user's answers
//! and the event log. No model has a part in it.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use chrono::Duration;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{AssertSqlSafe, PgPool};
use uuid::Uuid;
use yarvis_db::Timestamp;
use yarvis_forge::types::pr::PrRef;

use super::missed::{CheckedPr, MissedComment, ReviewerComment};
use super::period::Period;
use crate::features::attention::nav_target::{AttentionNavTarget, pr_nav_target};
use crate::features::reflections::gather::{Flag, flags_of, same_spot};
use crate::features::review_workspaces::checklist::{HeadReport, PrRuns, checklist_entry, pr_runs};
use crate::features::review_workspaces::outcomes::{
    Known, answers_at, is_same_problem, newest_by_problem,
};
use crate::features::review_workspaces::verification::report::{
    CHECK_FAILED_TITLE, Report, is_unmet_claim, similar_titles,
};
use crate::features::review_workspaces::verification::{
    CHECK_SECTIONS, ReportSection, VERIFICATION_RUN_KIND,
};

/// Fewer answers than this say too little for a percentage.
pub const MIN_ANSWERS: usize = 10;

/// How far a review's recorded commit and its event can be apart.
pub(super) const MARK_SLACK: Duration = Duration::minutes(5);

const DECISION_EVENTS: [&str; 3] = ["pr.approved", "pr.changes_requested", "pr.merged"];

/// Leaves out an Azure vote of 0, which takes a vote back rather than deciding.
const IS_DECISION: &str = "type = ANY($1) AND payload->>'vote' IS DISTINCT FROM '0'";

/// What came of a problem a check raised.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Outcome {
    /// The user agreed, posted it, or took it to a workspace to fix.
    Real,
    Rejected,
    /// The user saw it and decided the PR without doing anything about it.
    Ignored,
    /// The user decided the PR without opening the report.
    NotOpened,
    /// From before Yarvis recorded which reports were opened.
    Unknown,
}

impl Outcome {
    /// How much it says about the problem, to choose between two commits' outcomes.
    fn weight(self) -> u8 {
        match self {
            Self::Real | Self::Rejected => 3,
            Self::Ignored => 2,
            Self::NotOpened => 1,
            Self::Unknown => 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportPr {
    pub label: String,
    pub target: AttentionNavTarget,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportItem {
    pub section: String,
    pub title: String,
    pub path: Option<String>,
    pub line: Option<i64>,
    /// The PR's label.
    pub pr: String,
    pub outcome: Outcome,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckTally {
    pub section: String,
    pub label: String,
    pub real: usize,
    pub rejected: usize,
    pub ignored: usize,
    pub not_opened: usize,
    pub unknown: usize,
}

impl CheckTally {
    pub fn total(&self) -> usize {
        self.real + self.rejected + self.ignored + self.not_opened + self.unknown
    }
}

/// How often the user agreed with one kind of judgement.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Agreement {
    pub label: String,
    pub answered: usize,
    pub agreed: usize,
    /// `None` under [`MIN_ANSWERS`].
    pub percent: Option<usize>,
    /// Disagreed because the report was harsher than the user.
    pub too_high: usize,
    pub too_low: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WrittenReason {
    pub check: String,
    pub pr: String,
    pub title: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportNumbers {
    /// The decided PRs that had a verification report.
    pub prs: Vec<ReportPr>,
    pub cost_usd: f64,
    /// The checks that raised something, most real problems first.
    pub checks: Vec<CheckTally>,
    /// The checks that ran and raised nothing.
    pub silent_checks: Vec<String>,
    /// The checks that didn't finish on some commit.
    pub failed_checks: Vec<String>,
    pub items: Vec<ReportItem>,
    pub agreement: Vec<Agreement>,
    pub reasons: Vec<WrittenReason>,
    /// The user's comments where the report showed nothing.
    #[serde(default)]
    pub missed: Vec<MissedComment>,
    /// The user's own PRs that the checks ran on in the period, or that have a
    /// comment in `reviewers_found`.
    #[serde(default)]
    pub own_prs: Vec<ReportPr>,
    /// What others wrote on them where the report showed nothing.
    #[serde(default)]
    pub reviewers_found: Vec<ReviewerComment>,
    /// The PRs whose comments couldn't all be read.
    #[serde(default)]
    pub comments_unread: Vec<String>,
    /// The providers that couldn't say who the user is, so none of their PRs were read.
    #[serde(default)]
    pub accounts_unread: Vec<String>,
}

fn count(n: usize, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

impl ReportNumbers {
    /// The decided PRs, then the user's own. One they merged can be in both.
    pub fn all_prs(&self) -> impl Iterator<Item = &ReportPr> {
        self.prs.iter().chain(&self.own_prs)
    }

    /// A check's name; its own key when it raised nothing.
    pub fn check_label<'a>(&'a self, section: &'a str) -> &'a str {
        self.checks
            .iter()
            .find(|c| c.section == section)
            .map_or(section, |c| c.label.as_str())
    }

    /// How many answers the user gave.
    pub fn answers(&self) -> usize {
        let to_problems: usize = self.checks.iter().map(|c| c.real + c.rejected).sum();
        let to_judgements: usize = self.agreement.iter().map(|a| a.answered).sum();
        to_problems + to_judgements
    }

    /// Whether there is nothing to tell the user. Their own PRs count only when
    /// reviewers found something.
    pub fn is_empty(&self) -> bool {
        self.prs.is_empty() && self.reviewers_found.is_empty()
    }

    /// Whether a model has enough to see a pattern in.
    pub fn is_enough_for_suggestions(&self) -> bool {
        self.answers() + self.reviewers_found.len() >= MIN_ANSWERS
    }

    /// The report in one line.
    pub fn summary(&self) -> String {
        let decided = (!self.prs.is_empty() || self.own_prs.is_empty()).then(|| self.decided());
        let own = (!self.own_prs.is_empty()).then(|| {
            format!(
                "On {} of your own, reviewers left {} where the report showed nothing.",
                count(self.own_prs.len(), "PR"),
                count(self.reviewers_found.len(), "comment"),
            )
        });
        let parts: Vec<String> = decided.into_iter().chain(own).collect();
        parts.join(" ")
    }

    fn decided(&self) -> String {
        let of = |pick: fn(&CheckTally) -> usize| self.checks.iter().map(pick).sum::<usize>();
        let outcomes: Vec<String> = [
            (of(|c| c.real), "real"),
            (of(|c| c.rejected), "rejected"),
            (of(|c| c.ignored), "ignored"),
            (of(|c| c.not_opened), "not opened"),
            (of(|c| c.unknown), "unknown"),
        ]
        .into_iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, name)| format!("{n} {name}"))
        .collect();
        let raised = if self.items.is_empty() {
            "The checks raised nothing.".to_string()
        } else {
            format!(
                "The checks raised {}: {}.",
                count(self.items.len(), "item"),
                outcomes.join(", ")
            )
        };
        format!(
            "{} decided. {raised} ${:.2}.",
            count(self.prs.len(), "PR"),
            self.cost_usd
        )
    }
}

/// Counts the PRs the user approved, requested changes on or merged in the
/// period, each by the report at every commit they reviewed since their
/// decision before it. The PRs come back too, for what their comments say.
pub async fn gather_numbers(
    db: &PgPool,
    period: Period,
) -> sqlx::Result<(ReportNumbers, Vec<CheckedPr>)> {
    let decided: Vec<(String, Timestamp)> = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT payload->>'ref', max(occurred_at) FROM events \
         WHERE {IS_DECISION} AND occurred_at >= $2 AND occurred_at < $3 \
           AND payload->>'ref' IS NOT NULL \
         GROUP BY 1 ORDER BY 2 DESC"
    )))
    .bind(DECISION_EVENTS)
    .bind(period.start)
    .bind(period.end)
    .fetch_all(db)
    .await?;
    let first_view = first_view(db).await?;

    let mut numbers = Tallies::default();
    let mut checked = Vec::new();
    for (ref_key, decided_at) in &decided {
        let Some(pr) = PrRef::parse_key(ref_key) else {
            continue;
        };
        let runs = pr_runs(db, ref_key, *decided_at).await?;
        let since = decision_before(db, ref_key, period).await?;
        let Reviewed { heads, counted } =
            reviewed_heads(db, ref_key, &runs, since, *decided_at).await?;
        let label = label_of(&pr);
        let could_record_views = first_view.is_some_and(|first| first <= *decided_at);
        let answered_runs = answered_runs(db, ref_key, *decided_at).await?;
        let mut items: Vec<ReportItem> = Vec::new();
        let mut had_report = false;
        for head in &heads {
            let Some(found) = runs.report_at(db, head).await? else {
                continue;
            };
            had_report = true;
            // A check the rules answered for ran no agent, so it says nothing about the check.
            let by_an_agent = |section: &&ReportSection| {
                let answer = found.report.get(section.as_str());
                answer.is_none_or(|a| a.get("notNeeded").is_none())
            };
            let ran = found.answered_by.keys().filter(by_an_agent);
            numbers.ran.extend(ran.copied());
            let flags = flags_of(Some(&found.report));
            numbers.read_state(&found.report, &flags);
            let known = answers_known_at(db, ref_key, &runs, head, &found).await?;
            let unanswered = |section: &str| {
                let seen = was_seen(&found, section, &answered_runs);
                match (seen, could_record_views) {
                    (true, _) => Outcome::Ignored,
                    (false, true) => Outcome::NotOpened,
                    (false, false) => Outcome::Unknown,
                }
            };
            let at_head = items_at(&flags, &known, &label, unanswered);
            merge_older(&mut items, at_head);
        }
        if !had_report {
            continue;
        }
        let behind = runs.runs_behind(&heads, *decided_at);
        numbers.cost_usd += runs.cost_of(&(&behind - &counted));
        numbers.items.extend(items);
        numbers
            .read_answers(db, ref_key, &runs, &heads, &label)
            .await?;
        numbers.prs.push(ReportPr {
            label: label.clone(),
            target: pr_nav_target(&pr),
        });
        checked.push(CheckedPr {
            spots: shown_spots(db, ref_key, &runs).await?,
            pr,
            label,
            since,
            until: *decided_at,
        });
    }
    Ok((numbers.finish(), checked))
}

/// Where the PR's reports showed a problem, at every commit that had one, since
/// the user may have read any of them.
pub(super) async fn shown_spots(
    db: &PgPool,
    ref_key: &str,
    runs: &PrRuns,
) -> sqlx::Result<Vec<(Option<String>, Option<i64>)>> {
    let mut spots = Vec::new();
    for head in runs.heads() {
        let Some(found) = runs.report_at(db, &head).await? else {
            continue;
        };
        let flags = flags_of(Some(&found.report));
        let known = answers_known_at(db, ref_key, runs, &head, &found).await?;
        let items = items_at(&flags, &known, "", |_| Outcome::Unknown);
        spots.extend(items.into_iter().map(|i| (i.path, i.line)));
        // The user saw a finding they rejected, so the checks didn't miss that
        // place. One the second opinion folded was kept from them.
        let rejected = flags.into_iter().filter(|f| f.rejected);
        spots.extend(rejected.map(|f| (f.path, f.line)));
    }
    Ok(spots)
}

/// When Yarvis first recorded a report as opened. Whether an older one was
/// opened can't be known.
async fn first_view(db: &PgPool) -> sqlx::Result<Option<Timestamp>> {
    let first: Option<String> =
        sqlx::query_scalar("SELECT min(meta->>'viewedAt') FROM agent_runs WHERE kind = $1")
            .bind(VERIFICATION_RUN_KIND)
            .fetch_one(db)
            .await?;
    Ok(first.as_deref().and_then(Timestamp::parse))
}

/// A commit the user did something with, and when.
#[derive(Debug, Clone, sqlx::FromRow)]
struct Touched {
    head_sha: String,
    at: Timestamp,
    /// Whether a review they sent recorded it, rather than an answer they gave.
    is_mark: bool,
    /// The run they answered something of.
    run_id: Option<Uuid>,
}

/// What a decision is about.
struct Reviewed {
    /// The commits, newest first.
    heads: Vec<String>,
    /// The runs whose cost the decision before it counted.
    counted: HashSet<Uuid>,
}

/// The user's last decision on the PR before the period.
async fn decision_before(
    db: &PgPool,
    ref_key: &str,
    period: Period,
) -> sqlx::Result<Option<Timestamp>> {
    sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT max(occurred_at) FROM events \
         WHERE {IS_DECISION} AND payload->>'ref' = $2 AND occurred_at < $3"
    )))
    .bind(DECISION_EVENTS)
    .bind(ref_key)
    .bind(period.start)
    .fetch_one(db)
    .await
}

/// The commits this decision is about, newest first: those the user reviewed
/// or answered something on since their decision before it, since a problem
/// they posted on one is gone from the report on the next, once fixed. A
/// commit that decision already counted isn't counted again.
async fn reviewed_heads(
    db: &PgPool,
    ref_key: &str,
    runs: &PrRuns,
    earlier: Option<Timestamp>,
    decided_at: Timestamp,
) -> sqlx::Result<Reviewed> {
    let mut touched: Vec<Touched> = sqlx::query_as(
        "SELECT head_sha, created_at AS at, true AS is_mark, NULL::uuid AS run_id FROM pr_review_marks \
           WHERE ref_key = $1 \
         UNION ALL SELECT head_sha, unnest(ARRAY[created_at, updated_at]), false, run_id \
           FROM verification_feedback WHERE ref_key = $1 AND head_sha IS NOT NULL \
         UNION ALL SELECT head_sha, coalesce(posted_at, updated_at), false, NULL \
           FROM review_drafts WHERE ref_key = $1 AND outcome IS NOT NULL \
         ORDER BY at DESC",
    )
    .bind(ref_key)
    .fetch_all(db)
    .await?;

    for t in &mut touched {
        let shown = t.run_id.and_then(|run| runs.head_shown_at(run, t.at));
        t.head_sha = shown.unwrap_or_else(|| t.head_sha.clone());
    }

    let mut covered: HashSet<String> = HashSet::new();
    let mut counted = HashSet::new();
    if let Some(earlier) = earlier {
        let before = touched.iter().filter(|r| r.at.0 <= earlier.0 + MARK_SLACK);
        covered.extend(before.map(|r| r.head_sha.clone()));
        covered.extend(decision_head(db, runs, &touched, earlier).await?);
        let covered: Vec<String> = covered.iter().cloned().collect();
        counted = runs.runs_behind(&covered, earlier);
    }
    let decided_on = decision_head(db, runs, &touched, decided_at).await?;
    let since = touched
        .into_iter()
        .filter(|r| r.at.0 <= decided_at.0 + MARK_SLACK)
        .map(|r| r.head_sha);
    let mut heads: Vec<String> = Vec::new();
    for head in decided_on.into_iter().chain(since) {
        if !covered.contains(&head) && !heads.contains(&head) {
            heads.push(head);
        }
    }
    Ok(Reviewed { heads, counted })
}

/// The commit whose report a decision was made on: the one its review
/// recorded, or when that has no report, or a merge recorded none, the newest
/// commit that had one.
async fn decision_head(
    db: &PgPool,
    runs: &PrRuns,
    touched: &[Touched],
    at: Timestamp,
) -> sqlx::Result<Option<String>> {
    let its_own = |r: &&Touched| r.is_mark && (r.at.0 - at.0).abs() <= MARK_SLACK;
    if let Some(mark) = touched.iter().find(its_own)
        && runs.report_at(db, &mark.head_sha).await?.is_some()
    {
        return Ok(Some(mark.head_sha.clone()));
    }
    runs.newest_head(db, at).await
}

/// What the user said about the problems in the report at `head`. An answer is stored under the
/// commit its run ran at, so one about a reused result is under another commit.
async fn answers_known_at(
    db: &PgPool,
    ref_key: &str,
    runs: &PrRuns,
    head: &str,
    found: &HeadReport,
) -> sqlx::Result<Vec<Known>> {
    let mut answers = answers_at(db, ref_key, &runs.heads_held_with(head)).await?;
    answers.retain(|answer| {
        let shown = answer
            .run_id
            .and_then(|run| runs.head_shown_at(run, answer.updated_at));
        let given_here = shown.as_ref().unwrap_or(&answer.head_sha) == head;
        given_here
            || answer.sections.iter().any(|section| {
                section_named(section)
                    .and_then(|section| found.answered_by.get(&section))
                    .is_some_and(|by| by.heads.contains(&answer.head_sha))
            })
    });
    Ok(newest_by_problem(answers))
}

/// The PR's runs the user had given feedback on by a decision.
async fn answered_runs(
    db: &PgPool,
    ref_key: &str,
    decided_at: Timestamp,
) -> sqlx::Result<HashSet<Uuid>> {
    let runs: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT run_id FROM verification_feedback \
         WHERE ref_key = $1 AND created_at <= $2",
    )
    .bind(ref_key)
    .bind(decided_at)
    .fetch_all(db)
    .await?;
    Ok(runs.into_iter().collect())
}

/// Whether the user had `section`'s result on screen: the page recorded it,
/// or they answered something the same run said.
fn was_seen(report: &HeadReport, section: &str, answered: &HashSet<Uuid>) -> bool {
    section_named(section)
        .and_then(|section| report.answered_by.get(&section))
        .is_some_and(|by| by.viewed || answered.contains(&by.run))
}

/// The problems at one commit: those its report raised, and those the user
/// judged there that a later run no longer reports.
fn items_at(
    flags: &[Flag],
    known: &[Known],
    pr: &str,
    unanswered: impl Fn(&str) -> Outcome,
) -> Vec<ReportItem> {
    let judged = |k: &Known| match k.agreed {
        true => Outcome::Real,
        false => Outcome::Rejected,
    };
    let mut items = Vec::new();
    // Says a check couldn't run, not that the PR has a problem.
    let problems = flags.iter().filter(|f| f.title != CHECK_FAILED_TITLE);
    for flag in problems {
        let outcome = match known.iter().find(|k| is_same_problem(k, flag)) {
            Some(answer) => judged(answer),
            // Folded away, so it was never shown as a problem to answer.
            None if flag.folded => continue,
            None => unanswered(&flag.section),
        };
        items.push(ReportItem {
            section: flag.section.clone(),
            title: flag.title.clone(),
            path: flag.path.clone(),
            line: flag.line,
            pr: pr.into(),
            outcome,
        });
    }
    for answer in known {
        let Some(section) = answer.sections.first() else {
            continue;
        };
        if flags.iter().any(|f| is_same_problem(answer, f)) {
            continue;
        }
        items.push(ReportItem {
            section: section.clone(),
            title: answer.title.clone(),
            path: answer.path.clone(),
            line: answer.line,
            pr: pr.into(),
            outcome: judged(answer),
        });
    }
    items
}

/// Adds an older commit's problems to the newer ones', each once. The newest
/// answer to a problem stands, and one the user only answered on the older
/// commit keeps that answer.
fn merge_older(newer: &mut Vec<ReportItem>, older: Vec<ReportItem>) {
    let seen = newer.len();
    for item in older {
        let same = newer[..seen].iter_mut().find(|n| {
            // The commits' lines differ, so the file alone says where.
            similar_titles(&n.title, &item.title)
                && (n.path.is_none()
                    || item.path.is_none()
                    || same_spot((n.path.as_deref(), None), (item.path.as_deref(), None)))
        });
        match same {
            Some(known) if item.outcome.weight() > known.outcome.weight() => {
                known.outcome = item.outcome;
            }
            Some(_) => {}
            None => newer.push(item),
        }
    }
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct Answer {
    section: String,
    kind: String,
    run_id: Uuid,
    head_sha: Option<String>,
    updated_at: Timestamp,
    item_key: String,
    item: Value,
    verdict: Option<String>,
    rating: Option<String>,
    reason: Option<String>,
}

/// The judgements the user can agree with, in the order the report lists them.
const JUDGEMENTS: [(&str, &str); 4] = [
    ("verdict", "Suggested verdict"),
    ("riskLevel", "Risk level"),
    ("impact", "Impact"),
    ("claim", "Claims"),
];

/// Where a judgement sits between lenient and harsh, on the scale the user
/// rerates by. `None` when it says neither.
fn level(kind: &str, rating: &str) -> Option<u8> {
    match (kind, rating) {
        ("verdict", "ready") => Some(0),
        ("verdict", "changes_needed") => Some(1),
        ("impact", "1/5" | "2/5") => Some(1),
        ("impact", "3/5") => Some(2),
        ("impact", "4/5" | "5/5") => Some(3),
        ("riskLevel" | "impact", "none") => Some(0),
        ("riskLevel" | "impact", "low") => Some(1),
        ("riskLevel" | "impact", "medium") => Some(2),
        ("riskLevel" | "impact", "high") => Some(3),
        _ => None,
    }
}

impl Answer {
    fn rated(&self) -> Option<u8> {
        level(&self.kind, self.item.get("rating")?.as_str()?)
    }

    /// Whether the report was harsher than the user, when their answer says.
    fn too_high(&self) -> Option<bool> {
        let said = self.rated()?;
        let wanted = match &self.rating {
            Some(rating) => level(&self.kind, rating)?,
            // A rejected verdict means the only other one.
            None if self.kind == "verdict" => 1 - said,
            None => return None,
        };
        (said != wanted).then_some(said > wanted)
    }
}

fn agreement(answers: &[Answer]) -> Vec<Agreement> {
    JUDGEMENTS
        .into_iter()
        .map(|(kind, label)| {
            let of_kind: Vec<&Answer> = answers.iter().filter(|a| a.kind == kind).collect();
            let answered = of_kind.len();
            let is_agreed = |a: &&&Answer| a.verdict.as_deref() == Some("accepted");
            let agreed = of_kind.iter().filter(is_agreed).count();
            let off = |high: bool| {
                let disagreed = of_kind.iter().filter(|a| !is_agreed(a));
                disagreed.filter(|a| a.too_high() == Some(high)).count()
            };
            Agreement {
                label: label.into(),
                answered,
                agreed,
                percent: (answered >= MIN_ANSWERS)
                    .then(|| (agreed * 100 + answered / 2) / answered),
                too_high: off(true),
                too_low: off(false),
            }
        })
        .collect()
}

fn section_named(name: &str) -> Option<ReportSection> {
    serde_json::from_value(name.into()).ok()
}

fn check_label(section: &str) -> String {
    section_named(section)
        .map_or(section, |s| checklist_entry(s).label)
        .into()
}

pub(super) fn label_of(pr: &PrRef) -> String {
    match pr {
        PrRef::Github {
            owner,
            repo,
            number,
        } => format!("{owner}/{repo}#{number}"),
        PrRef::Azure {
            project,
            repo,
            pr_id,
            ..
        } => format!("{project}/{repo}#{pr_id}"),
    }
}

#[derive(Default)]
struct Tallies {
    prs: Vec<ReportPr>,
    cost_usd: f64,
    ran: BTreeSet<ReportSection>,
    items: Vec<ReportItem>,
    answers: Vec<Answer>,
    reasons: Vec<WrittenReason>,
    /// The sections that raised something, shown as their own or not.
    raised: BTreeSet<ReportSection>,
    failed: BTreeSet<ReportSection>,
}

impl Tallies {
    /// Notes which sections of a report raised something, were folded into
    /// another's finding included, and which didn't finish.
    fn read_state(&mut self, report: &Report, flags: &[Flag]) {
        for flag in flags {
            let Some(section) = section_named(&flag.section) else {
                continue;
            };
            match flag.title == CHECK_FAILED_TITLE {
                true => self.failed.insert(section),
                false => self.raised.insert(section),
            };
        }
        let lists = report.values().flat_map(|section| {
            ["findings", "gaps", "concerns"].map(|list| section[list].as_array())
        });
        let also_in = lists
            .flatten()
            .flatten()
            .filter_map(|item| item["alsoIn"].as_array())
            .flatten()
            .filter_map(Value::as_str);
        self.raised.extend(also_in.filter_map(|list| match list {
            "gaps" => Some(ReportSection::Claims),
            "concerns" => Some(ReportSection::Risk),
            section => section_named(section),
        }));
        // An unmet claim is a problem raised even when no gap was listed for it.
        let claims = report.get("claims").and_then(|c| c["items"].as_array());
        let mut statuses = claims
            .into_iter()
            .flatten()
            .filter_map(|c| c["status"].as_str());
        if statuses.any(is_unmet_claim) {
            self.raised.insert(ReportSection::Claims);
        }
    }

    /// The user's answers on one PR, each item once per commit by its newest.
    async fn read_answers(
        &mut self,
        db: &PgPool,
        ref_key: &str,
        runs: &PrRuns,
        heads: &[String],
        pr: &str,
    ) -> sqlx::Result<()> {
        let answers: Vec<Answer> = sqlx::query_as(
            "SELECT section, kind, run_id, head_sha, updated_at, item_key, item, verdict, rating, reason \
             FROM verification_feedback \
             WHERE ref_key = $1 AND head_sha IS NOT NULL AND verdict IS NOT NULL \
             ORDER BY updated_at DESC",
        )
        .bind(ref_key)
        .fetch_all(db)
        .await?;
        let mut seen = HashSet::new();
        for mut answer in answers {
            let shown = runs.head_shown_at(answer.run_id, answer.updated_at);
            answer.head_sha = shown.or(answer.head_sha);
            if !answer.head_sha.as_ref().is_some_and(|h| heads.contains(h)) {
                continue;
            }
            let judgement = JUDGEMENTS[..3]
                .iter()
                .find(|(kind, _)| *kind == answer.kind);
            // A report has one of each of these, which the page shows in more than one place.
            let item = judgement
                .is_none()
                .then(|| (answer.section.clone(), answer.item_key.clone()));
            let key = (answer.head_sha.clone(), answer.kind.clone(), item);
            if !seen.insert(key) {
                continue;
            }
            if let Some(reason) = answer.reason.as_ref().filter(|r| !r.is_empty()) {
                self.reasons.push(WrittenReason {
                    check: match judgement {
                        Some((_, label)) => (*label).into(),
                        None if answer.kind == "mutation" => "Mutation testing".into(),
                        None => check_label(&answer.section),
                    },
                    pr: pr.into(),
                    title: answer.item["title"].as_str().unwrap_or_default().into(),
                    reason: reason.clone(),
                });
            }
            self.answers.push(answer);
        }
        Ok(())
    }

    fn finish(self) -> ReportNumbers {
        let mut checks: BTreeMap<&str, CheckTally> = BTreeMap::new();
        for item in &self.items {
            let tally = checks.entry(&item.section).or_insert_with(|| CheckTally {
                section: item.section.clone(),
                label: check_label(&item.section),
                ..Default::default()
            });
            *match item.outcome {
                Outcome::Real => &mut tally.real,
                Outcome::Rejected => &mut tally.rejected,
                Outcome::Ignored => &mut tally.ignored,
                Outcome::NotOpened => &mut tally.not_opened,
                Outcome::Unknown => &mut tally.unknown,
            } += 1;
        }
        // The sections that only describe the change have nothing to raise.
        let raises = |s: &ReportSection| {
            CHECK_SECTIONS.contains(s) || matches!(s, ReportSection::Claims | ReportSection::Risk)
        };
        let silent_checks = self
            .ran
            .iter()
            .filter(|s| raises(s) && !self.raised.contains(s) && !self.failed.contains(s))
            // One the user judged that a later run no longer reports.
            .filter(|s| !checks.contains_key(s.as_str()))
            .map(|s| checklist_entry(*s).label.to_string())
            .collect();
        let failed_checks = self
            .failed
            .iter()
            .map(|s| checklist_entry(*s).label.to_string())
            .collect();
        let mut checks: Vec<CheckTally> = checks.into_values().collect();
        checks.sort_by_key(|c| std::cmp::Reverse((c.real, c.total())));
        ReportNumbers {
            cost_usd: self.cost_usd,
            checks,
            silent_checks,
            failed_checks,
            agreement: agreement(&self.answers),
            prs: self.prs,
            items: self.items,
            reasons: self.reasons,
            missed: Vec::new(),
            own_prs: Vec::new(),
            reviewers_found: Vec::new(),
            comments_unread: Vec::new(),
            accounts_unread: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn flag(title: &str, folded: bool) -> Flag {
        Flag {
            section: "bugs".into(),
            severity: "low".into(),
            title: title.into(),
            path: Some("src/a.ts".into()),
            line: Some(10),
            matched: false,
            folded,
            rejected: false,
        }
    }

    fn known(title: &str, agreed: bool) -> Known {
        Known {
            title: title.into(),
            path: Some("src/a.ts".into()),
            line: Some(10),
            agreed,
            sections: vec!["bugs".into()],
            updated_at: Timestamp::now(),
            run_id: None,
            head_sha: "aaa".into(),
        }
    }

    fn at_head(flags: &[Flag], known: &[Known]) -> Vec<ReportItem> {
        items_at(flags, known, "acme/web#1", |_| Outcome::Ignored)
    }

    fn outcomes(items: &[ReportItem]) -> Vec<(&str, Outcome)> {
        items
            .iter()
            .map(|i| (i.title.as_str(), i.outcome))
            .collect()
    }

    #[test]
    fn a_problem_counts_by_the_users_answer_and_one_a_later_run_dropped_still_counts() {
        let items = at_head(
            &[
                flag("Retry drops the last item", false),
                flag("Token is written to the log", false),
                flag(CHECK_FAILED_TITLE, false),
            ],
            &[
                known("Retry drops the last item", true),
                known("Loop reads past the end", false),
            ],
        );
        assert_eq!(
            outcomes(&items),
            [
                ("Retry drops the last item", Outcome::Real),
                ("Token is written to the log", Outcome::Ignored),
                ("Loop reads past the end", Outcome::Rejected),
            ]
        );
    }

    #[test]
    fn a_report_says_which_of_its_problems_it_folded() {
        let report = json!({ "bugs": { "findings": [
            { "title": "Retry drops the last item", "folded": true },
            { "title": "Token is written to the log" },
        ] } });
        let items = at_head(&flags_of(report.as_object()), &[]);
        assert_eq!(
            outcomes(&items),
            [("Token is written to the log", Outcome::Ignored)]
        );
    }

    #[test]
    fn a_folded_problem_isnt_ignored_but_an_answer_to_it_counts() {
        let folded = [
            flag("Retry drops the last item", true),
            flag("Token is written to the log", true),
        ];
        let items = at_head(&folded, &[known("Retry drops the last item", false)]);
        assert_eq!(
            outcomes(&items),
            [("Retry drops the last item", Outcome::Rejected)]
        );
    }

    #[test]
    fn a_problem_on_two_commits_counts_once_with_its_newest_answer() {
        let newer = [
            flag("Retry drops the last item", false),
            flag("Token is written to the log", false),
        ];
        let mut items = at_head(&newer, &[known("Token is written to the log", false)]);
        let mut moved = known("Retry drops the last item", true);
        moved.line = Some(80);
        let older = at_head(&[], &[moved, known("Token is written to the log", true)]);
        merge_older(&mut items, older);
        assert_eq!(
            outcomes(&items),
            [
                ("Retry drops the last item", Outcome::Real),
                ("Token is written to the log", Outcome::Rejected),
            ]
        );
    }

    #[test]
    fn a_check_raised_nothing_only_when_it_finished_with_nothing_of_its_own() {
        use ReportSection::{Bugs, Performance, Quality, Security, Tests};
        let problem = |title: &str, over: Value| {
            let mut item = json!({ "title": title });
            item.as_object_mut()
                .unwrap()
                .extend(over.as_object().unwrap().clone());
            json!({ "findings": [item] })
        };
        let report = json!({
            "bugs": problem("Retry drops the last item", json!({ "alsoIn": ["quality"] })),
            "quality": { "findings": [] },
            "tests": problem("Token has no test", json!({ "folded": true })),
            "security": problem(CHECK_FAILED_TITLE, json!({})),
            "performance": { "findings": [] },
        });
        let report = report.as_object().unwrap();
        let flags = flags_of(Some(report));
        let mut tallies = Tallies::default();
        tallies
            .ran
            .extend([Bugs, Performance, Quality, Security, Tests]);
        tallies.items = at_head(&flags, &[]);
        tallies.read_state(report, &flags);
        let numbers = tallies.finish();
        assert_eq!(numbers.silent_checks, [check_label("performance")]);
        assert_eq!(numbers.failed_checks, [check_label("security")]);
        assert_eq!(numbers.checks.len(), 1);
    }

    #[test]
    fn an_unmet_claim_with_no_gap_means_the_claims_check_raised_something() {
        let silent = |status: &str| {
            let report = json!({ "claims": { "items": [{ "status": status }], "gaps": [] } });
            let mut tallies = Tallies::default();
            tallies.ran.insert(ReportSection::Claims);
            tallies.read_state(report.as_object().unwrap(), &[]);
            tallies.finish().silent_checks
        };
        assert!(silent("missing").is_empty());
        assert_eq!(silent("verified"), [check_label("claims")]);
    }

    fn answer(kind: &str, said: &str, verdict: &str, rating: Option<&str>) -> Answer {
        Answer {
            section: "risk".into(),
            kind: kind.into(),
            run_id: Uuid::nil(),
            head_sha: None,
            updated_at: Timestamp::now(),
            item_key: String::new(),
            item: json!({ "title": "", "rating": said }),
            verdict: Some(verdict.into()),
            rating: rating.map(str::to_string),
            reason: None,
        }
    }

    #[test]
    fn a_disagreement_says_which_way_the_report_was_off() {
        let rows = agreement(&[
            answer("verdict", "changes_needed", "rejected", None),
            answer("verdict", "unknown", "rejected", None),
            answer("riskLevel", "low", "rerated", Some("high")),
            answer("impact", "4/5", "rerated", Some("low")),
            answer("impact", "3/5", "accepted", None),
        ]);
        let off = |label: &str| {
            let row = rows.iter().find(|r| r.label == label).unwrap();
            (row.answered, row.agreed, row.too_high, row.too_low)
        };
        assert_eq!(off("Suggested verdict"), (2, 0, 1, 0));
        assert_eq!(off("Risk level"), (1, 0, 0, 1));
        assert_eq!(off("Impact"), (2, 1, 1, 0));
        assert_eq!(off("Claims"), (0, 0, 0, 0));
    }

    #[test]
    fn a_percentage_needs_enough_answers() {
        let mut answers = vec![answer("riskLevel", "low", "accepted", None); MIN_ANSWERS - 1];
        assert_eq!(agreement(&answers)[1].percent, None);
        answers.push(answer("riskLevel", "low", "rejected", None));
        assert_eq!(agreement(&answers)[1].percent, Some(90));
    }
}
