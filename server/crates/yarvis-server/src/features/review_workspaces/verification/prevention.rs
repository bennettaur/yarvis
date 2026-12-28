//! A suggestion under a report's finding: a lint rule, hook, test or custom
//! tool that would stop the same kind of problem, when the user agreed with
//! problems like it on other PRs of the repo. An agent proposes and cites; the
//! server checks what it cites and drops anything that doesn't hold up.

mod definitions;
pub mod session;

use std::cmp::Reverse;
use std::collections::hash_map::Entry;
use std::collections::{BTreeSet, HashMap};
use std::iter::once;
use std::path::Path;

use axum::extract::{Path as UrlPath, State as AxumState};
use axum::routing::post;
use axum::{Json, Router};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_agent_cli::AgentRunFinalStatus;
use yarvis_agent_cli::args::RunPolicy;
use yarvis_agent_cli::claude_cli::ClaudeEffort as CliEffort;
use yarvis_agent_cli::plugins::PluginName;
use yarvis_db::Timestamp;

use self::definitions::{is_command_file, is_defined};
use super::answer::{DETAIL_CHARS, Place, TITLE_CHARS, bounded_list, bounded_text, optional_line};
use super::citations::Citations;
use super::report::{
    CHECK_FAILED_TITLE, Report, findings_key, is_folded, list, severity_rank, similar_titles,
};
use super::run::{
    ALLOWED_TOOLS, DISALLOWED_TOOLS, MAX_TURNS, PR_LOCK, RunHarness, backend_of, harness_model,
    require_checkout, running_sections, target_key_for,
};
use super::second_opinion::cited_file;
use super::{REPORT_SECTIONS, ReportSection, section_run_choice};
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::agent_runs::service::{
    FanOutRunOptions, OutputSpec, RunPart, spotlight, start_claude_fan_out_run,
};
use crate::features::factory::forge::repo_privacy;
use crate::features::improvements::service::same_idea;
use crate::features::parse_uuid;
use crate::features::pr::models::{RunChoice, VerificationRunConfig};
use crate::features::pr::types::PrRef;
use crate::features::review_workspaces::agent_context::{
    VERIFICATION_CONTEXT_DIR_PREFIX, VERIFICATION_RUN_TIMEOUT, repo_path,
};
use crate::features::review_workspaces::checklist::{
    heads_sharing_results, report_at_head, report_made_at,
};
use crate::features::review_workspaces::outcomes::{Known, known_answers};
use crate::features::review_workspaces::routes_support::fail;
use crate::features::review_workspaces::service::{
    ReviewResult, ReviewWorkspaceError, ReviewWorkspacePr, cached_file_at, get_review_pr,
    locator_for, ready_from, review_deps,
};
use crate::features::workspaces::service::find_repo_for_pr;

pub const PREVENTION_RUN_KIND: &str = "prevention-suggestions";

const AGENT: &str = "yarvis-review:prevention-suggester";
const CASES_FILE: &str = "cases.md";

/// Fewest other PRs the user agreed with such a problem on that make it worth
/// a check of its own. A judgment call, not measured.
const MIN_PAST_PRS: usize = 2;

// A model wrote the answer after reading code anyone may have written, so its
// lists are bounded. One more than the limit is read, so a proposal over it is
// refused rather than cut to one that looks better than it is.
const MAX_SUGGESTIONS: usize = 5;
const MAX_IDS: usize = 100;
const IDS_READ: usize = MAX_IDS + 1;
const MAX_FALSE_ALARMS: usize = 20;
const FALSE_ALARMS_READ: usize = MAX_FALSE_ALARMS + 1;

/// A finding in the report, as a suggestion names it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Finding {
    section: String,
    /// The other sections that reported it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    also_in: Vec<String>,
    title: String,
    path: Option<String>,
    line: Option<i64>,
}

impl Finding {
    fn sections(&self) -> impl Iterator<Item = &str> {
        once(self.section.as_str()).chain(self.also_in.iter().map(String::as_str))
    }

    /// Whether both are one problem, though it was reworded or another check
    /// that reported it now holds it.
    fn is(&self, other: &Self) -> bool {
        self.path == other.path
            && alike(&self.title, &other.title)
            && self.sections().any(|s| other.sections().any(|o| o == s))
    }
}

/// [`similar_titles`] needs two shared words, which a one-word title hasn't got.
fn alike(a: &str, b: &str) -> bool {
    a == b || similar_titles(a, b)
}

/// A problem on another PR that the user agreed with.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PastCase {
    pr: PrRef,
    title: String,
    path: Option<String>,
    line: Option<i64>,
}

/// The command a suggestion joins, and the line that defines it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JoinedCheck {
    name: String,
    #[serde(flatten)]
    place: Place,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
enum Kind {
    LintRule,
    Hook,
    Test,
    CustomTool,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Self::LintRule => "lint-rule",
            Self::Hook => "hook",
            Self::Test => "test",
            Self::CustomTool => "custom-tool",
        }
    }
}

/// A line of the checkout, with its text so the server can find it.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
struct Cited {
    #[serde(deserialize_with = "bounded_text::<_, 500>")]
    path: String,
    #[serde(default, deserialize_with = "optional_line")]
    line: Option<u64>,
    /// The line's text, copied exactly.
    // Not clipped: the ellipsis would keep a long line from being found.
    quote: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
struct CitedCheck {
    /// The command it would run in, as the repo runs it, such as `npm run lint`,
    /// cited at the line that defines it.
    #[serde(deserialize_with = "bounded_text::<_, TITLE_CHARS>")]
    name: String,
    #[serde(flatten)]
    at: Cited,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct Proposal {
    kind: Kind,
    /// What to add, in at most 15 words.
    #[serde(deserialize_with = "bounded_text::<_, DETAIL_CHARS>")]
    change: String,
    /// Ids of the findings it would have caught.
    #[serde(deserialize_with = "bounded_list::<_, _, IDS_READ>")]
    findings: Vec<String>,
    /// Ids of the past cases it would have caught.
    #[serde(deserialize_with = "bounded_list::<_, _, IDS_READ>")]
    past_cases: Vec<String>,
    check: CitedCheck,
    /// Correct code already in the checkout that it would also flag.
    #[serde(deserialize_with = "bounded_list::<_, _, FALSE_ALARMS_READ>")]
    false_alarms: Vec<Cited>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
struct Answer {
    #[serde(deserialize_with = "bounded_list::<_, _, MAX_SUGGESTIONS>")]
    suggestions: Vec<Proposal>,
}

/// A proposal whose every citation held up.
#[derive(Debug, PartialEq)]
struct Kept {
    kind: Kind,
    change: String,
    findings: Vec<Finding>,
    check: JoinedCheck,
    past_cases: Vec<PastCase>,
    false_alarms: Vec<Place>,
    security_evidence: bool,
}

/// What one run is asked about.
struct Cases {
    /// Most severe first, each with whether it may describe a hole.
    findings: Vec<(Finding, bool)>,
    /// The same, newest first.
    past: Vec<(PastCase, bool)>,
}

impl Cases {
    /// A model wrote the titles, about code anyone may have written, so both
    /// lists are fenced.
    fn file(&self) -> String {
        let lines = |prefix: &str, items: Vec<Value>| {
            let numbered = items.into_iter().zip(1..).map(|(mut item, n)| {
                item["id"] = format!("{prefix}{n}").into();
                item.to_string()
            });
            numbered.collect::<Vec<_>>().join("\n")
        };
        let findings = lines("F", self.findings.iter().map(|(f, _)| json!(f)).collect());
        let past = lines("P", self.past.iter().map(|(c, _)| json!(c)).collect());
        format!(
            "# This PR's findings\n\n{}\n\n# Past cases\n\n{}\n",
            spotlight("findings", &findings),
            spotlight("past cases", &past)
        )
    }

    /// `proposal` with its ids and citations resolved, or why it is dropped.
    /// `find` gives the place of a cited line, and `defines` says whether the
    /// line at a place defines a command.
    fn check(
        &self,
        proposal: &Proposal,
        find: &impl Fn(&Cited) -> Option<Place>,
        defines: &impl Fn(&Place, &str) -> bool,
    ) -> Result<Kept, &'static str> {
        if proposal.findings.len() > MAX_IDS
            || proposal.past_cases.len() > MAX_IDS
            || proposal.false_alarms.len() > MAX_FALSE_ALARMS
        {
            return Err("it lists more than it may");
        }
        let findings = by_id("F", &proposal.findings, &self.findings)
            .ok_or("it names a finding it wasn't given")?;
        let past_cases = by_id("P", &proposal.past_cases, &self.past)
            .ok_or("it names a past case it wasn't given")?;
        if proposal.change.is_empty() {
            return Err("it doesn't say what to add");
        }
        if findings.is_empty() {
            return Err("it would catch none of the findings");
        }
        let past_prs = distinct_prs(past_cases.iter().map(|(c, _)| &c.pr));
        if past_prs < MIN_PAST_PRS {
            return Err("it would have caught past cases on too few PRs");
        }
        let place = find(&proposal.check.at).ok_or("the check it joins isn't where it says")?;
        if !defines(&place, &proposal.check.name) {
            return Err("the line it cites doesn't define a command the base has");
        }
        let mut false_alarms = Vec::new();
        for cited in &proposal.false_alarms {
            let place = find(cited).ok_or("a false alarm isn't where it says")?;
            if !false_alarms.contains(&place) {
                false_alarms.push(place);
            }
        }
        if false_alarms.len() >= past_prs {
            return Err("it would raise as many false alarms as PRs it helps");
        }
        let security_evidence =
            findings.iter().any(|(_, s)| *s) || past_cases.iter().any(|(_, s)| *s);
        Ok(Kept {
            kind: proposal.kind,
            change: proposal.change.clone(),
            findings: findings.into_iter().map(|(f, _)| f).collect(),
            check: JoinedCheck {
                name: proposal.check.name.clone(),
                place,
            },
            past_cases: past_cases.into_iter().map(|(c, _)| c).collect(),
            false_alarms,
            security_evidence,
        })
    }

    /// The proposals that hold up and aren't like one of `seen` or each other.
    fn settle(
        &self,
        answer: &Answer,
        mut seen: Vec<String>,
        find: impl Fn(&Cited) -> Option<Place>,
        defines: impl Fn(&Place, &str) -> bool,
    ) -> Vec<Kept> {
        let mut kept = Vec::new();
        for proposal in &answer.suggestions {
            let checked = self.check(proposal, &find, &defines).and_then(|k| {
                let repeats = seen.iter().any(|s| same_idea(s, &k.change));
                (!repeats)
                    .then_some(k)
                    .ok_or("it is like one already suggested or dismissed")
            });
            match checked {
                Ok(k) => {
                    seen.push(k.change.clone());
                    kept.push(k);
                }
                Err(why) => tracing::info!("[prevention] dropped a suggestion: {why}"),
            }
        }
        kept
    }
}

/// How many different PRs there are. One PR's key can be stored in more than one case.
fn distinct_prs<'a>(prs: impl Iterator<Item = &'a PrRef>) -> usize {
    prs.map(|pr| pr.key().to_lowercase())
        .collect::<BTreeSet<_>>()
        .len()
}

/// The items `ids` name, each once and in `items`' order. `None` when one names nothing.
fn by_id<T: Clone>(prefix: &str, ids: &[String], items: &[T]) -> Option<Vec<T>> {
    let at: Option<BTreeSet<usize>> = ids
        .iter()
        .map(|id| {
            let n: usize = id.trim().strip_prefix(prefix)?.parse().ok()?;
            n.checked_sub(1).filter(|i| *i < items.len())
        })
        .collect();
    Some(at?.into_iter().map(|i| items[i].clone()).collect())
}

/// Every PR of a repo shares this key: the PR's own without its number.
fn repo_key(ref_key: &str) -> String {
    let repo = ref_key.rsplit_once('/').map_or(ref_key, |(repo, _)| repo);
    repo.to_lowercase()
}

/// Checks whose findings may describe a hole.
fn is_safety(section: &str) -> bool {
    [ReportSection::Security, ReportSection::Malice]
        .iter()
        .any(|s| s.as_str() == section)
}

/// The section behind a list named in `alsoIn`.
fn section_of_list(key: &str) -> &str {
    match key {
        "gaps" => ReportSection::Claims.as_str(),
        "concerns" => ReportSection::Risk.as_str(),
        section => section,
    }
}

/// A finding as a report holds it.
struct Reported {
    finding: Finding,
    /// Whether it may describe a hole: any that a check didn't say is no
    /// security problem.
    security: bool,
    folded: bool,
}

/// The report's findings, most severe first.
fn reported_in(report: &Report) -> Vec<Reported> {
    let mut found = Vec::new();
    for section in REPORT_SECTIONS {
        let (Some(key), Some(answer)) = (findings_key(section), report.get(section.as_str()))
        else {
            continue;
        };
        for item in list(answer, key) {
            let title = item["title"].as_str().unwrap_or_default();
            if title.is_empty() || title == CHECK_FAILED_TITLE {
                continue;
            }
            let finding = Finding {
                section: section.as_str().into(),
                also_in: list(item, "alsoIn")
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|key| section_of_list(key).to_string())
                    .collect(),
                title: title.into(),
                path: item["path"].as_str().map(str::to_string),
                line: item["line"].as_i64(),
            };
            let reported = Reported {
                security: item["security"] != false || finding.sections().any(is_safety),
                folded: is_folded(item),
                finding,
            };
            found.push((severity_rank(item), reported));
        }
    }
    found.sort_by_key(|(severity, _)| *severity);
    found.into_iter().map(|(_, r)| r).collect()
}

/// The findings a suggestion can be about.
fn preventable_in(report: &Report) -> Vec<Reported> {
    let mut found = reported_in(report);
    found.retain(|r| !r.folded);
    found
}

/// A problem the user judged on another PR, by their newest answer to it.
struct Judged {
    pr: PrRef,
    /// With the sections of every answer.
    known: Known,
    /// The ref key and head of each answer, newest first.
    heads: Vec<(String, String)>,
}

impl Judged {
    fn is_pr(&self, ref_key: &str) -> bool {
        self.pr.key().to_lowercase() == ref_key.to_lowercase()
    }

    /// Whether a check that reported this also found something here. Only
    /// then can it be a past case like one of `findings`.
    fn is_like_one_of(&self, findings: &[Reported]) -> bool {
        let sections = &self.known.sections;
        findings.iter().any(|r| {
            r.finding
                .sections()
                .any(|s| sections.iter().any(|k| k == s))
        })
    }
}

/// Each problem once for its PR. A push moves lines, so across heads a
/// problem is known by its file and title alone.
fn merge_heads(mut answers: Vec<Judged>) -> Vec<Judged> {
    answers.sort_by_key(|a| Reverse(a.known.updated_at));
    let mut merged: Vec<Judged> = Vec::new();
    for answer in answers {
        let newer = merged.iter_mut().find(|m| {
            m.is_pr(&answer.pr.key())
                && m.heads[0].1 != answer.heads[0].1
                && m.known.path == answer.known.path
                && alike(&m.known.title, &answer.known.title)
        });
        match newer {
            Some(newer) => {
                newer.known.sections.extend(answer.known.sections);
                newer.heads.extend(answer.heads);
            }
            None => merged.push(answer),
        }
    }
    merged
}

/// The problems the user agreed with on the repo's other PRs, newest first.
async fn past_cases(db: &PgPool, ref_key: &str) -> sqlx::Result<Vec<Judged>> {
    let heads: Vec<(String, String)> = sqlx::query_as(
        "SELECT ref_key, head_sha FROM verification_feedback \
         WHERE starts_with(lower(ref_key), $1) AND lower(ref_key) <> lower($2) \
           AND head_sha IS NOT NULL \
         UNION \
         SELECT ref_key, head_sha FROM review_drafts \
         WHERE starts_with(lower(ref_key), $1) AND lower(ref_key) <> lower($2) \
           AND head_sha IS NOT NULL AND outcome IS NOT NULL",
    )
    .bind(format!("{}/", repo_key(ref_key)))
    .bind(ref_key)
    .fetch_all(db)
    .await?;
    let mut answers = Vec::new();
    for (key, head_sha) in heads {
        let Some(pr) = PrRef::parse_key(&key) else {
            continue;
        };
        for known in known_answers(db, &key, &head_sha).await? {
            answers.push(Judged {
                pr: pr.clone(),
                known,
                heads: vec![(key.clone(), head_sha.clone())],
            });
        }
    }
    let mut merged = merge_heads(answers);
    merged.retain(|j| j.known.agreed);
    Ok(merged)
}

/// Whether `judged` may describe a hole. An answer names one section, so the
/// others that reported the problem are read from the report it was given on.
/// Without that report nothing rules a hole out.
async fn may_be_a_hole(
    db: &PgPool,
    judged: &Judged,
    reports: &mut HashMap<(String, String), Vec<Reported>>,
) -> sqlx::Result<bool> {
    let known = &judged.known;
    let Some((section, also_in)) = known.sections.split_first() else {
        return Ok(true);
    };
    let finding = Finding {
        section: section.clone(),
        also_in: also_in.to_vec(),
        title: known.title.clone(),
        path: known.path.clone(),
        line: known.line,
    };
    if finding.sections().any(is_safety) {
        return Ok(true);
    }
    for head in &judged.heads {
        let found = match reports.entry(head.clone()) {
            Entry::Occupied(found) => found.into_mut(),
            Entry::Vacant(slot) => {
                let report = report_made_at(db, &head.0, &head.1).await?;
                slot.insert(report.as_ref().map(reported_in).unwrap_or_default())
            }
        };
        let mut same = found.iter().filter(|r| finding.is(&r.finding)).peekable();
        if same.peek().is_none() || same.any(|r| r.security) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether the PR's repo is known to be private. A failed read or a repo that
/// isn't registered counts as public.
async fn is_private(state: &AppState, db: &PgPool, pr: &ReviewWorkspacePr) -> sqlx::Result<bool> {
    let Some(repo) = find_repo_for_pr(db, &locator_for(&pr.pr_ref)).await? else {
        return Ok(false);
    };
    Ok(matches!(repo_privacy(state, &repo).await, Ok(Some(true))))
}

/// The findings a run at any of these heads has already been asked about, so a
/// check run again doesn't pay for the same question twice.
async fn already_asked(db: &PgPool, ref_key: &str, heads: &[String]) -> sqlx::Result<Vec<Finding>> {
    let asked: Vec<(Value,)> = sqlx::query_as(
        "SELECT meta->'findings' FROM agent_runs \
         WHERE kind = $1 AND target_key = ANY($2) AND status IN ('running', 'succeeded') \
           AND meta ? 'findings'",
    )
    .bind(PREVENTION_RUN_KIND)
    .bind(target_keys(ref_key, heads))
    .fetch_all(db)
    .await?;
    Ok(asked
        .into_iter()
        .filter_map(|(findings,)| serde_json::from_value::<Vec<Finding>>(findings).ok())
        .flatten()
        .collect())
}

fn target_keys(ref_key: &str, heads: &[String]) -> Vec<String> {
    let key = |head: &String| target_key_for(ref_key, head);
    heads.iter().map(key).collect()
}

/// The new findings at a head and the past cases like them.
struct Gathered {
    findings: Vec<Reported>,
    /// Each with whether it may describe a hole.
    past: Vec<(Judged, bool)>,
}

impl Gathered {
    fn may_describe_a_hole(&self) -> bool {
        self.findings.iter().any(|r| r.security) || self.past.iter().any(|(_, s)| *s)
    }

    fn has_enough_past_prs(&self) -> bool {
        distinct_prs(self.past.iter().map(|(j, _)| &j.pr)) >= MIN_PAST_PRS
    }

    /// Whether what to ask about depends on the repo being private. Without
    /// enough past cases there is nothing to ask either way.
    fn depends_on_privacy(&self) -> bool {
        self.may_describe_a_hole() && self.has_enough_past_prs()
    }

    /// What to ask about, or `None` when past cases on too few PRs could back a suggestion.
    fn cases(self, private: bool) -> Option<Cases> {
        let Self {
            mut findings,
            mut past,
        } = self;
        // A suggestion becomes a branch and a PR, which on a public repo would point at the hole.
        if !private {
            findings.retain(|r| !r.security);
            past.retain(|(judged, security)| !security && judged.is_like_one_of(&findings));
        }
        if distinct_prs(past.iter().map(|(j, _)| &j.pr)) < MIN_PAST_PRS {
            return None;
        }
        let past_case = |Judged { pr, known, .. }| PastCase {
            pr,
            title: known.title,
            path: known.path,
            line: known.line,
        };
        Some(Cases {
            findings: findings
                .into_iter()
                .map(|r| (r.finding, r.security))
                .collect(),
            past: past
                .into_iter()
                .map(|(judged, security)| (past_case(judged), security))
                .collect(),
        })
    }
}

async fn gather(db: &PgPool, pr: &ReviewWorkspacePr, head_sha: &str) -> sqlx::Result<Gathered> {
    let report = report_at_head(db, pr).await?;
    let mut findings = report.as_ref().map(preventable_in).unwrap_or_default();
    let heads = heads_sharing_results(db, &pr.ref_key, head_sha).await?;
    let asked = already_asked(db, &pr.ref_key, &heads).await?;
    findings.retain(|r| !asked.iter().any(|a| a.is(&r.finding)));
    let mut past = Vec::new();
    if findings.is_empty() {
        return Ok(Gathered { findings, past });
    }
    let mut reports = HashMap::new();
    for judged in past_cases(db, &pr.ref_key).await? {
        if judged.is_like_one_of(&findings) {
            let security = may_be_a_hole(db, &judged, &mut reports).await?;
            past.push((judged, security));
        }
    }
    Ok(Gathered { findings, past })
}

/// What a suggestions run is started with, kept from the section run that ended.
pub(super) struct PreventionRun {
    pub state: AppState,
    pub workspace_id: Uuid,
    pub pr_id: Uuid,
    pub ref_key: String,
    pub head_sha: String,
    pub harness: RunHarness,
    pub settings: VerificationRunConfig,
    pub choice: RunChoice,
    /// The section run.
    pub run_id: Uuid,
}

impl PreventionRun {
    /// Looks for suggestions once no check of the PR is running.
    pub(super) async fn after_section(self) {
        // The second opinion may fold what would be asked about.
        let kickoffs = &self.state.review_workspaces.kickoffs;
        if !kickoffs
            .second_opinion_settled(&self.ref_key, self.run_id)
            .await
        {
            return;
        }
        if let Err(e) = self.suggest().await {
            tracing::warn!("[prevention] no suggestions for {}: {e}", self.ref_key);
        }
    }

    async fn suggest(&self) -> ReviewResult<()> {
        let db = self.state.db.pool()?;
        let Some((pr, found)) = self.gather_when_idle(db).await? else {
            return Ok(());
        };
        // Asked before the lock, so starting a check never waits on the provider.
        let exposing = self.exposing(db, &pr).await?;
        let private = (found.depends_on_privacy() || !exposing.is_empty())
            && is_private(&self.state, db, &pr).await?;
        if private {
            sqlx::query(
                "UPDATE prevention_suggestions SET security_evidence = true WHERE id = ANY($1)",
            )
            .bind(exposing)
            .execute(db)
            .await?;
        }
        if found.cases(private).is_none() {
            return Ok(());
        }
        // The lock checks are started under, so none is seen half started, and
        // two ending together start one run. What was read before it may have changed.
        let locked = PR_LOCK.lock(&self.ref_key).await;
        let Some((pr, found)) = self.gather_when_idle(db).await? else {
            return Ok(());
        };
        let Some(cases) = found.cases(private) else {
            return Ok(());
        };

        // The same kind of work as the Improvements check, so it runs on that check's model.
        let run = section_run_choice(ReportSection::Improvements, &self.settings, self.choice);
        let model = harness_model(&self.harness, &self.settings, run.model)?;
        let root = self.state.review_workspaces.context_root();
        let context = tempfile::Builder::new()
            .prefix(VERIFICATION_CONTEXT_DIR_PREFIX)
            .tempdir_in(root)
            .map_err(ReviewWorkspaceError::internal)?;
        std::fs::write(context.path().join(CASES_FILE), cases.file())
            .map_err(ReviewWorkspaceError::internal)?;
        let context_dir = context.path().to_string_lossy().into_owned();
        let asked: Vec<&Finding> = cases.findings.iter().map(|(f, _)| f).collect();
        let options = FanOutRunOptions {
            kind: PREVENTION_RUN_KIND.into(),
            target_key: target_key_for(&self.ref_key, &self.head_sha),
            cwd: pr.worktree_path.clone(),
            policy: RunPolicy {
                add_dirs: vec![context_dir.clone()],
                allowed_tools: ALLOWED_TOOLS.map(String::from).into(),
                disallowed_tools: DISALLOWED_TOOLS.map(String::from).into(),
                model: Some(model.clone()),
                effort: CliEffort::parse(run.effort.as_str()),
                max_turns: Some(MAX_TURNS),
                ..RunPolicy::default()
            },
            parts: vec![RunPart {
                description: "suggestions".into(),
                agent: Some(AGENT.into()),
                prompt: format!("REVIEW_CONTEXT={context_dir}"),
                fallback: None,
                own: None,
            }],
            part_schema: OutputSpec::of::<Answer>(),
            recheck: None,
            follow_up: None,
            last_part: None,
            combine: Box::new(|mut answers, _| answers.pop().ok_or("no answer".into())),
            output: OutputSpec::of::<Answer>(),
            finish_output: None,
            backend: backend_of(self.harness.kind)?,
            after_answer: None,
            plugins: vec![PluginName::YarvisReview],
            timeout: VERIFICATION_RUN_TIMEOUT,
            meta: json!({
                "workspaceId": self.workspace_id,
                "prId": self.pr_id,
                "refKey": self.ref_key,
                "headSha": self.head_sha,
                "model": model,
                "harness": self.harness.id,
                "findings": asked,
            }),
        };
        let handle = start_claude_fan_out_run(&self.state, options, self.harness.deps.clone())
            .await
            .map_err(ReviewWorkspaceError::internal)?;
        drop(locked);

        let outcome = handle.done.await.map_err(ReviewWorkspaceError::internal)?;
        let Some(output) = outcome
            .output
            .filter(|_| outcome.status == AgentRunFinalStatus::Succeeded)
        else {
            return Ok(());
        };
        let answer: Answer =
            serde_json::from_value(output).map_err(ReviewWorkspaceError::internal)?;
        let seen = already_suggested(db, &pr, &self.head_sha).await?;
        let base = self.base_files(&pr, &answer).await?;
        let worktree = pr.worktree_path.clone();
        let context_path = context.path().to_path_buf();
        let kept = tokio::task::spawn_blocking(move || {
            let worktree = Path::new(&worktree);
            // With no patches given, a line the PR removes doesn't count as found.
            let citations = Citations::new(worktree, &context_path, &[]);
            let defines = |place: &Place, name: &str| {
                let head = cited_file(worktree, &place.path);
                head.zip(base.get(&place.path)).is_some_and(|(head, base)| {
                    is_defined(place, name, &String::from_utf8_lossy(&head), base)
                })
            };
            cases.settle(
                &answer,
                seen,
                |cited| citations.found(&json!(cited)),
                defines,
            )
        })
        .await
        .map_err(ReviewWorkspaceError::internal)?;
        // The citations were looked up in this checkout, which an update may have moved.
        if self.pr_at_head(db).await?.is_none() {
            return Ok(());
        }
        save(db, &self.ref_key, &self.head_sha, handle.id, &kept).await?;
        Ok(())
    }

    /// The suggestions hidden because a finding of theirs may describe a hole.
    async fn exposing(&self, db: &PgPool, pr: &ReviewWorkspacePr) -> sqlx::Result<Vec<Uuid>> {
        let Some(report) = report_at_head(db, pr).await? else {
            return Ok(Vec::new());
        };
        let heads = heads_sharing_results(db, &self.ref_key, &self.head_sha).await?;
        let kept = kept_at_heads(db, &self.ref_key, &heads, &report).await?;
        let hidden = kept.into_iter().filter(|(_, exposes)| *exposes);
        Ok(hidden.map(|(suggestion, _)| suggestion.id).collect())
    }

    /// What there is to ask about, unless a check is running or due, or the PR moved on.
    async fn gather_when_idle(
        &self,
        db: &PgPool,
    ) -> ReviewResult<Option<(ReviewWorkspacePr, Gathered)>> {
        let kickoffs = &self.state.review_workspaces.kickoffs;
        if kickoffs.expects_second_opinion(&self.ref_key)
            || !running_sections(db, &self.ref_key).await?.is_empty()
        {
            return Ok(None);
        }
        let Some(pr) = self.pr_at_head(db).await? else {
            return Ok(None);
        };
        let found = gather(db, &pr, &self.head_sha).await?;
        Ok(Some((pr, found)))
    }

    /// The base's text of each file `answer` says a command is defined in, so a
    /// PR can't add the command its own suggestion joins.
    async fn base_files(
        &self,
        pr: &ReviewWorkspacePr,
        answer: &Answer,
    ) -> ReviewResult<HashMap<String, String>> {
        let deps = review_deps(&self.state);
        let ready = ready_from(&self.state, pr.clone(), deps.as_ref()).await?;
        let paths: BTreeSet<String> = answer
            .suggestions
            .iter()
            .map(|p| repo_path(&p.check.at.path, Some(&pr.worktree_path)))
            .filter(|path| is_command_file(path))
            .collect();
        let mut files = HashMap::new();
        for path in paths {
            match cached_file_at(&self.state, &ready, &ready.merge_base_sha, &path, true).await {
                Ok(Some(file)) => {
                    files.insert(path, file.content.clone());
                }
                Ok(None) => {}
                Err(e) => tracing::warn!("[prevention] couldn't read {path} at the base: {e}"),
            }
        }
        Ok(files)
    }

    /// The PR, unless it moved past the head the checks ran at.
    async fn pr_at_head(&self, db: &PgPool) -> ReviewResult<Option<ReviewWorkspacePr>> {
        let pr = get_review_pr(db, self.workspace_id, self.pr_id).await?;
        let head = require_checkout(self.state.workspaces.root(), &pr);
        Ok(head.is_ok_and(|h| h == self.head_sha).then_some(pr))
    }
}

/// The ideas the user dismissed or sent to a session, on any PR of the repo.
async fn answered_in_repo(db: &PgPool, ref_key: &str) -> sqlx::Result<Vec<String>> {
    sqlx::query_scalar(
        "SELECT change FROM prevention_suggestions WHERE repo_key = $1 AND status <> 'pending'",
    )
    .bind(repo_key(ref_key))
    .fetch_all(db)
    .await
}

/// What a new suggestion mustn't repeat: those answered in the repo, and those
/// the report shows.
async fn already_suggested(
    db: &PgPool,
    pr: &ReviewWorkspacePr,
    head_sha: &str,
) -> sqlx::Result<Vec<String>> {
    let mut seen = answered_in_repo(db, &pr.ref_key).await?;
    if let Some(report) = report_at_head(db, pr).await? {
        let heads = heads_sharing_results(db, &pr.ref_key, head_sha).await?;
        let shown = suggestions_at_heads(db, &pr.ref_key, &heads, &report).await?;
        seen.extend(shown.into_iter().map(|s| s.change));
    }
    Ok(seen)
}

async fn save(
    db: &PgPool,
    ref_key: &str,
    head_sha: &str,
    run_id: Uuid,
    kept: &[Kept],
) -> sqlx::Result<()> {
    for k in kept {
        sqlx::query(
            "INSERT INTO prevention_suggestions (repo_key, ref_key, head_sha, run_id, kind, \
             change, findings, joined_check, past_cases, false_alarms, security_evidence) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
        )
        .bind(repo_key(ref_key))
        .bind(ref_key)
        .bind(head_sha)
        .bind(run_id)
        .bind(k.kind.as_str())
        .bind(&k.change)
        .bind(json!(k.findings))
        .bind(json!(k.check))
        .bind(json!(k.past_cases))
        .bind(json!(k.false_alarms))
        .bind(k.security_evidence)
        .execute(db)
        .await?;
    }
    Ok(())
}

/// A suggestion the user hasn't dismissed, as the report shows it.
#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct PreventionSuggestion {
    id: Uuid,
    kind: String,
    change: String,
    #[sqlx(json)]
    findings: Vec<Finding>,
    #[sqlx(json, rename = "joined_check")]
    check: JoinedCheck,
    #[sqlx(json)]
    past_cases: Vec<PastCase>,
    #[sqlx(json)]
    false_alarms: Vec<Place>,
    created_at: Timestamp,
    /// The user sent it to a session.
    started: bool,
    /// The session's workspace, until it is deleted.
    workspace_id: Option<Uuid>,
    /// Its evidence may describe a hole, and the repo was known to be private.
    #[serde(skip)]
    security_evidence: bool,
}

/// The findings of `current` that `saved` names, as they are reported now.
fn as_reported_now<'a>(saved: &[Finding], current: &'a [Reported]) -> Vec<&'a Reported> {
    let at: BTreeSet<usize> = saved
        .iter()
        .filter_map(|s| {
            // Two findings in a file can both be alike, so the same title wins, then the nearest.
            let distance =
                |f: &Finding| s.line.zip(f.line).map_or(u64::MAX, |(a, b)| a.abs_diff(b));
            (0..current.len())
                .filter(|i| s.is(&current[*i].finding))
                .min_by_key(|i| {
                    let f = &current[*i].finding;
                    (f.title != s.title, distance(f))
                })
        })
        .collect();
    at.into_iter().map(|i| &current[i]).collect()
}

/// The suggestions made at `heads`, but the dismissed ones, for findings
/// `report` still has. Each with whether one of those may now describe a hole,
/// though the repo wasn't known to be private.
async fn kept_at_heads(
    db: &PgPool,
    ref_key: &str,
    heads: &[String],
    report: &Report,
) -> sqlx::Result<Vec<(PreventionSuggestion, bool)>> {
    let kept: Vec<PreventionSuggestion> = sqlx::query_as(
        "SELECT id, kind, change, findings, joined_check, past_cases, false_alarms, created_at, \
                status = 'started' AS started, workspace_id, security_evidence \
         FROM prevention_suggestions \
         WHERE ref_key = $1 AND head_sha = ANY($2) AND status <> 'dismissed' \
         ORDER BY created_at DESC, id",
    )
    .bind(ref_key)
    .bind(heads)
    .fetch_all(db)
    .await?;
    let current = preventable_in(report);
    let mut matched = Vec::new();
    for mut suggestion in kept {
        let now = as_reported_now(&suggestion.findings, &current);
        if now.is_empty() {
            continue;
        }
        let exposes = !suggestion.security_evidence && now.iter().any(|r| r.security);
        suggestion.findings = now.into_iter().map(|r| r.finding.clone()).collect();
        matched.push((suggestion, exposes));
    }
    Ok(matched)
}

/// The suggestions made at `heads` to show: each idea once, and none like one
/// answered in the repo.
pub async fn suggestions_at_heads(
    db: &PgPool,
    ref_key: &str,
    heads: &[String],
    report: &Report,
) -> sqlx::Result<Vec<PreventionSuggestion>> {
    let mut shown: Vec<PreventionSuggestion> = kept_at_heads(db, ref_key, heads, report)
        .await?
        .into_iter()
        .filter_map(|(suggestion, exposes)| (!exposes).then_some(suggestion))
        .collect();
    if shown.is_empty() {
        return Ok(shown);
    }
    let mut seen = answered_in_repo(db, ref_key).await?;
    shown.retain(|s| {
        // One already started stays, to link to its workspace.
        let shows = s.started || !seen.iter().any(|d| same_idea(d, &s.change));
        seen.push(s.change.clone());
        shows
    });
    Ok(shown)
}

/// What looking for suggestions at `heads` cost, over every run, those that
/// suggested nothing included.
pub async fn cost_at_heads(
    db: &PgPool,
    ref_key: &str,
    heads: &[String],
) -> sqlx::Result<Option<f64>> {
    sqlx::query_scalar(
        "SELECT sum(cost_usd) FROM agent_runs WHERE kind = $1 AND target_key = ANY($2)",
    )
    .bind(PREVENTION_RUN_KIND)
    .bind(target_keys(ref_key, heads))
    .fetch_one(db)
    .await
}

/// `/api/sidecar/api/prevention-suggestions`.
pub fn router() -> Router<AppState> {
    Router::new().route("/{id}/dismiss", post(dismiss_route))
}

/// Dismisses a suggestion for the whole repo: one like it isn't made again.
async fn dismiss_route(
    AxumState(state): AxumState<AppState>,
    UrlPath(id): UrlPath<String>,
) -> ApiResult<Json<Value>> {
    let id = parse_uuid(&id).ok_or_else(|| ApiError::bad_request("invalid suggestion id"))?;
    let db = state.db.pool()?;
    // A start takes seconds, so an old one with no workspace was cut short.
    let dismissed = sqlx::query(
        "UPDATE prevention_suggestions SET status = 'dismissed', \
         decided_at = COALESCE(decided_at, now()) WHERE id = $1 AND (status <> 'started' \
           OR (workspace_id IS NULL AND decided_at < now() - interval '10 minutes'))",
    )
    .bind(id)
    .execute(db)
    .await
    .map_err(|e| fail(e.into()))?;
    if dismissed.rows_affected() == 0 {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM prevention_suggestions WHERE id = $1)",
        )
        .bind(id)
        .fetch_one(db)
        .await
        .map_err(|e| fail(e.into()))?;
        return Err(if exists {
            ApiError::conflict("a session was already started for this")
        } else {
            ApiError::not_found()
        });
    }
    Ok(Json(json!({ "ok": true })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finding(title: &str) -> Finding {
        Finding {
            section: "bugs".into(),
            also_in: Vec::new(),
            title: title.into(),
            path: Some("src/a.ts".into()),
            line: Some(1),
        }
    }

    fn pr(number: i64) -> PrRef {
        PrRef::Github {
            owner: "acme".into(),
            repo: "web".into(),
            number,
        }
    }

    fn gathered(security: bool, past_prs: &[i64]) -> Gathered {
        let judged = |number| Judged {
            pr: pr(number),
            known: Known {
                title: "Reads the clock directly".into(),
                path: Some("src/b.ts".into()),
                line: Some(3),
                agreed: true,
                sections: Vec::new(),
                updated_at: Timestamp(chrono::Utc::now()),
                run_id: None,
                head_sha: String::new(),
            },
            heads: Vec::new(),
        };
        Gathered {
            findings: vec![Reported {
                finding: finding("Reads the clock"),
                security,
                folded: false,
            }],
            past: past_prs.iter().map(|n| (judged(*n), false)).collect(),
        }
    }

    #[test]
    fn asks_whether_the_repo_is_private_only_when_the_answer_matters() {
        assert!(gathered(true, &[1, 2, 3]).depends_on_privacy());
        assert!(!gathered(true, &[]).depends_on_privacy());
        assert!(!gathered(true, &[1, 1, 1]).depends_on_privacy());
        assert!(!gathered(false, &[1, 2, 3]).depends_on_privacy());
    }

    /// Two past cases on PR 1, one on PR 2 and one that may be a hole on PR 3.
    fn cases() -> Cases {
        let past = |number, security| {
            let case = PastCase {
                pr: pr(number),
                title: "Reads the clock directly".into(),
                path: Some("src/b.ts".into()),
                line: Some(3),
            };
            (case, security)
        };
        Cases {
            findings: vec![
                (finding("Reads the clock"), false),
                (finding("Drops the error"), true),
            ],
            past: vec![
                past(1, false),
                past(1, false),
                past(2, false),
                past(3, true),
            ],
        }
    }

    fn cited(path: &str) -> Value {
        json!({ "path": path, "line": 4, "quote": "a line of the file" })
    }

    fn proposal() -> Value {
        json!({
            "kind": "lint-rule",
            "change": "Ban reading the clock outside src/clock.ts",
            "findings": ["F1"],
            "pastCases": ["P1", "P3"],
            "check": {
                "name": "npm run lint", "path": "package.json", "line": 4,
                "quote": "a line of the file",
            },
            "falseAlarms": [cited("src/clock.ts")],
        })
    }

    fn settle(proposals: &[Value], seen: &[&str]) -> Vec<Kept> {
        let answer = serde_json::from_value(json!({ "suggestions": proposals })).unwrap();
        let seen = seen.iter().map(|s| s.to_string()).collect();
        let find = |c: &Cited| {
            (c.path != "gone.ts").then(|| Place {
                path: c.path.clone(),
                line: c.line.unwrap_or(1),
            })
        };
        cases().settle(&answer, seen, find, |place, name| {
            place.path == "package.json" && name == "npm run lint"
        })
    }

    fn with(key: &str, value: Value) -> Value {
        let mut changed = proposal();
        changed[key] = value;
        changed
    }

    #[test]
    fn keeps_a_proposal_whose_citations_hold_up() {
        let kept = settle(&[proposal()], &[]);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].findings, [finding("Reads the clock")]);
        let numbers = kept[0].past_cases.iter().map(|c| c.pr.key());
        assert_eq!(
            numbers.collect::<Vec<_>>(),
            ["gh:acme/web/1", "gh:acme/web/2"]
        );
        assert_eq!(kept[0].check.name, "npm run lint");
        assert_eq!(kept[0].check.place.path, "package.json");
        assert_eq!(kept[0].false_alarms.len(), 1);
        assert!(!kept[0].security_evidence);
    }

    #[test]
    fn records_that_evidence_may_describe_a_hole() {
        for case in [
            with("findings", json!(["F1", "F2"])),
            with("pastCases", json!(["P1", "P4"])),
        ] {
            assert!(settle(&[case], &[])[0].security_evidence);
        }
    }

    #[test]
    fn drops_a_proposal_that_cites_what_isnt_there() {
        let mut no_check = proposal();
        no_check["check"]["path"] = "gone.ts".into();
        let mut no_command = proposal();
        no_command["check"]["name"] = "npm run nothing".into();
        for bad in [
            with("findings", json!([])),
            with("findings", json!(["F3"])),
            with("findings", json!(["F0"])),
            with("pastCases", json!(["P1", "P3", "P5"])),
            with("falseAlarms", json!([cited("gone.ts")])),
            no_check,
            no_command,
        ] {
            assert_eq!(settle(std::slice::from_ref(&bad), &[]), [], "{bad}");
        }
    }

    #[test]
    fn a_list_over_its_limit_is_refused_rather_than_cut() {
        let over = vec!["F1"; MAX_IDS + 5];
        assert_eq!(settle(&[with("findings", json!(over))], &[]), []);
        let over = ["P1", "P3"].repeat(MAX_IDS);
        assert_eq!(settle(&[with("pastCases", json!(over))], &[]), []);
        // Places are counted once, so these would otherwise be one false alarm.
        let over = vec![cited("a.ts"); MAX_FALSE_ALARMS + 5];
        assert_eq!(settle(&[with("falseAlarms", json!(over))], &[]), []);
    }

    #[test]
    fn a_long_quote_is_kept_whole() {
        let quote = "x".repeat(900);
        let cited: Cited =
            serde_json::from_value(json!({ "path": "a.ts", "line": 1, "quote": quote })).unwrap();
        assert_eq!(cited.quote, quote);
    }

    #[test]
    fn needs_past_cases_on_two_different_prs() {
        assert_eq!(settle(&[with("pastCases", json!(["P1", "P2"]))], &[]), []);
        assert_eq!(settle(&[with("pastCases", json!(["P1", "P1"]))], &[]), []);
    }

    #[test]
    fn needs_fewer_false_alarms_than_past_prs() {
        // Three past cases, but on two PRs.
        let mut two = with("falseAlarms", json!([cited("a.ts"), cited("b.ts")]));
        two["pastCases"] = json!(["P1", "P2", "P3"]);
        assert_eq!(settle(&[two], &[]), []);
        let same_twice = with("falseAlarms", json!([cited("a.ts"), cited("a.ts")]));
        assert_eq!(settle(&[same_twice], &[]).len(), 1);
    }

    #[test]
    fn drops_one_like_another_or_like_one_already_answered() {
        let alike = with(
            "change",
            json!("Ban reading the clock outside `src/clock.ts`"),
        );
        assert_eq!(settle(&[proposal(), alike.clone()], &[]).len(), 1);
        assert_eq!(
            settle(&[alike], &["ban reading the clock outside src/clock.ts"]),
            []
        );
    }

    #[test]
    fn says_which_findings_may_describe_a_hole() {
        let report = json!({
            "bugs": { "findings": [
                { "title": "Low one", "severity": "low", "security": false },
                { "title": "Seen twice", "alsoIn": ["secondOpinion"], "security": false },
                { "title": "Leaks a token", "security": true },
                { "title": "Can't tell", "security": null },
                { "title": CHECK_FAILED_TITLE, "severity": "low" },
            ] },
            "claims": { "gaps": [
                { "title": "Unfinished", "severity": "high", "security": false },
                { "title": "Doesn't say" },
            ] },
            "risk": { "concerns": [
                { "title": "Spreads", "alsoIn": ["security"], "security": false },
            ] },
            "security": { "findings": [
                { "title": "Hole", "severity": "high", "security": false },
            ] },
            "secondOpinion": { "findings": [{ "title": "Missed", "security": false }] },
        });
        let mut found: Vec<(String, bool)> = preventable_in(report.as_object().unwrap())
            .into_iter()
            .map(|r| (r.finding.title, r.security))
            .collect();
        assert_eq!(found.last().unwrap().0, "Low one");
        found.sort();
        let expected = [
            ("Can't tell", true),
            ("Doesn't say", true),
            ("Hole", true),
            ("Leaks a token", true),
            ("Low one", false),
            ("Missed", false),
            ("Seen twice", false),
            ("Spreads", true),
            ("Unfinished", false),
        ];
        assert_eq!(found, expected.map(|(t, s)| (t.to_string(), s)));
    }

    #[test]
    fn a_folded_finding_gets_no_suggestion() {
        let disagrees = json!({ "verdict": "disagree" });
        let report = json!({
            "bugs": { "findings": [
                { "title": "Folded", "secondOpinion": disagrees, "folded": true },
                { "title": "Still shown", "secondOpinion": disagrees },
            ] },
        });
        let found = preventable_in(report.as_object().unwrap());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].finding.title, "Still shown");
    }

    #[test]
    fn a_saved_finding_is_found_reworded_or_under_another_check() {
        let report = json!({
            "bugs": { "findings": [
                { "title": "Clock is read directly", "path": "src/a.ts", "line": 9,
                  "alsoIn": ["concerns", "gaps"] },
                { "title": "Drops the error", "path": "src/a.ts", "line": 40 },
                { "title": "Drops the error twice", "path": "src/a.ts", "line": 1 },
            ] },
        });
        let current = preventable_in(report.as_object().unwrap());
        let now = |section: &str, title: &str, path: &str| {
            let saved = Finding {
                section: section.into(),
                path: Some(path.into()),
                ..finding(title)
            };
            as_reported_now(&[saved], &current)
                .into_iter()
                .map(|r| (r.finding.section.clone(), r.finding.title.clone()))
                .collect::<Vec<_>>()
        };
        let clock = [("bugs".to_string(), "Clock is read directly".to_string())];
        assert_eq!(now("bugs", "Reads the clock directly", "src/a.ts"), clock);
        assert_eq!(now("risk", "Reads the clock directly", "src/a.ts"), clock);
        assert_eq!(now("claims", "Reads the clock directly", "src/a.ts"), clock);
        assert!(now("quality", "Reads the clock directly", "src/a.ts").is_empty());
        assert!(now("bugs", "Reads the clock directly", "src/b.ts").is_empty());
        // The same title wins over a nearer one.
        let error = [("bugs".to_string(), "Drops the error".to_string())];
        assert_eq!(now("bugs", "Drops the error", "src/a.ts"), error);
    }

    /// An answer on PR `number`, given `minute` minutes in.
    fn judged(number: i64, head: &str, minute: i64, title: &str, agreed: bool) -> Judged {
        let at = chrono::DateTime::from_timestamp(minute * 60, 0).unwrap();
        Judged {
            pr: pr(number),
            known: Known {
                title: title.into(),
                path: Some("src/a.ts".into()),
                line: Some(minute),
                agreed,
                sections: vec!["bugs".into()],
                updated_at: Timestamp(at),
                run_id: None,
                head_sha: head.into(),
            },
            heads: vec![(pr(number).key(), head.into())],
        }
    }

    #[test]
    fn a_problem_seen_at_two_heads_counts_once_by_its_newest_answer() {
        let mut first = judged(1, "h1", 10, "Reads the clock directly", true);
        first.known.sections = vec!["security".into()];
        // Answered later, though about an older head, and on lines far apart.
        let changed_their_mind = judged(1, "h0", 90, "The clock is read directly", false);
        let merged = merge_heads(vec![first, changed_their_mind]);
        assert_eq!(merged.len(), 1);
        assert!(!merged[0].known.agreed);
        assert_eq!(merged[0].known.sections, ["bugs", "security"]);
        assert_eq!(merged[0].heads.len(), 2);

        let title = "Reads the clock directly";
        let mut moved = judged(1, "h2", 2, title, true);
        moved.known.path = Some("src/b.ts".into());
        let apart = vec![
            judged(1, "h1", 1, title, true),
            moved,
            judged(2, "h1", 3, title, true),
            judged(1, "h3", 4, "Drops an error", true),
            // Two at one head are two problems.
            judged(1, "h3", 5, "Drops an error again", true),
        ];
        assert_eq!(merge_heads(apart).len(), 5);
    }

    #[test]
    fn every_pr_of_a_repo_shares_its_key_whatever_the_case() {
        assert_eq!(repo_key("gh:Acme/Web/12"), repo_key("gh:acme/web/7"));
        assert_ne!(repo_key("gh:acme/web/12"), repo_key("gh:acme/web2/12"));
    }
}
