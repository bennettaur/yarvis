//! The facts a weekly reflection works from, gathered in code so the
//! routine's model only has to judge them. Every string a person wrote is
//! plain here; the tools that hand this to a model fence it.

use std::collections::HashSet;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Duration, SecondsFormat, Utc};
use serde::Serialize;
use serde_json::Value;
use yarvis_db::Timestamp;
use yarvis_forge::github::{ClientError, GithubClient, ReviewContributions};
use yarvis_forge::types::pr::{PrDetail, PrRef, PrSummary, ReviewComment};
use yarvis_llm::error::redact_secrets;

use crate::AppState;
use crate::features::github::github_client;
use crate::features::revert_investigation::service::finished_write_ups;
use crate::features::review_workspaces::checklist::stored_report_for;
use crate::features::review_workspaces::drafts::{ReviewDraft, decided_drafts_since};
use crate::features::review_workspaces::feedback::{FeedbackSince, ReportFeedback, feedback_since};
use crate::features::review_workspaces::verification::CHECK_SECTIONS;
use crate::features::review_workspaces::verification::report::{Report, is_folded};

/// How far apart two lines in one file can be and still count as the same spot.
const LINE_WINDOW: i64 = 5;

const MAX_PRS: usize = 15;
const MAX_COMMENTS_PER_PR: usize = 30;
const MAX_FLAGS_PER_PR: usize = 30;
const COMMENT_CHARS: usize = 600;
/// Most feedback rows a reflection reads, newest first. Lower than the
/// feedback list's own default because this prompt also carries every PR's
/// comments and flags.
const MAX_FEEDBACK: i64 = 120;
/// The report's own text is only context for the user's verdict, so it is
/// kept short.
const FEEDBACK_ITEM_CHARS: usize = 300;
const MAX_DRAFTS: i64 = 60;
const MAX_ROOT_CAUSES: i64 = 5;
/// Room for a whole write-up, since its last section says what has to change.
const ROOT_CAUSE_CHARS: usize = 12_000;

#[derive(Debug, Clone, Serialize)]
pub struct Flag {
    /// The report section that raised it, e.g. `tests` or `claims`.
    pub section: String,
    pub severity: String,
    pub title: String,
    pub path: Option<String>,
    pub line: Option<i64>,
    /// Whether a comment landed on the same file near the same line.
    pub matched: bool,
    /// The second opinion disproved it or the user rejected it, so the report folded it away.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub folded: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Comment {
    pub author: String,
    pub path: Option<String>,
    pub line: Option<i64>,
    pub body: String,
    /// Whether a flag sits on the same file near the same line.
    pub matched: bool,
}

/// The user's judgement of one report item, as they gave it in the review
/// workspace.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemFeedback {
    pub pr: String,
    /// The report section that raised it, or `verdict` or `mutation` for those.
    pub section: String,
    /// What the item was: a finding, a claim gap, a risk concern, a
    /// must-read, and so on.
    pub kind: String,
    pub title: String,
    pub detail: String,
    pub path: Option<String>,
    pub line: Option<i64>,
    /// The severity, risk level, score or verdict the report gave it.
    pub report_rating: Option<String>,
    /// `accepted`, `rejected` or `rerated`.
    pub verdict: Option<String>,
    /// For `rerated`: the level the user would give it.
    pub rating: Option<String>,
    /// The user's own reason, when they gave one.
    pub reason: Option<String>,
    /// What they did with it: posted it on the PR, added it to the
    /// workspace, asked about it.
    pub actions: Vec<String>,
}

/// One section's verdicts and actions, counted over the feedback returned.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct FeedbackTally {
    pub section: String,
    pub accepted: u32,
    pub rejected: u32,
    pub rerated: u32,
    pub posted: u32,
    pub asked: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Verification {
    Report,
    /// Verification never ran on it, so nothing can be said about what it
    /// missed.
    None,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReflectedPr {
    #[serde(rename = "ref")]
    pub pr: String,
    pub url: String,
    pub title: String,
    pub verification: Verification,
    pub comments: Vec<Comment>,
    pub flags: Vec<Flag>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReflectionWindow {
    pub from: String,
    pub to: String,
}

/// What the user did with a verification finding drafted as a review comment.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftOutcome {
    pub pr: String,
    /// Which part of the report the draft came from.
    pub label: String,
    pub path: String,
    pub line: i32,
    pub title: String,
    /// The comment as drafted.
    pub body: String,
    /// The user's wording, when they changed it.
    pub edited_body: Option<String>,
    /// `accepted`, `edited` or `dropped`.
    pub outcome: String,
}

/// A root-cause write-up from a revert investigation.
#[derive(Debug, Clone, Serialize)]
pub struct RootCauseNote {
    /// The PR that was reverted.
    pub pr: String,
    pub title: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewReflection {
    pub window: ReflectionWindow,
    pub prs: Vec<ReflectedPr>,
    /// Verified PRs only: comments on spots no flag covers.
    pub unmatched_comments: usize,
    /// Verified PRs only: flags with no comment of the user's near them, without the folded ones.
    pub flags_without_comment: usize,
    /// What the user did with drafted comments in the window, on any PR.
    pub draft_outcomes: Vec<DraftOutcome>,
    /// The user's item-by-item feedback on reports in the window, on any PR.
    pub report_feedback: Vec<ItemFeedback>,
    pub feedback_by_section: Vec<FeedbackTally>,
    pub unavailable: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GenerationReflection {
    pub window: ReflectionWindow,
    pub prs: Vec<ReflectedPr>,
    pub unmatched_comments: usize,
    pub flags_without_comment: usize,
    /// The write-ups of revert investigations that finished in the window.
    pub root_causes: Vec<RootCauseNote>,
    pub unavailable: Vec<String>,
}

/// The GitHub calls a reflection makes, so a test can stand in.
#[async_trait]
pub trait ReflectionGithub: Send + Sync {
    async fn viewer_login(&self) -> Result<String, ClientError>;
    async fn review_contributions(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<ReviewContributions, ClientError>;
    async fn search(&self, query: &str) -> Result<Vec<PrSummary>, ClientError>;
    async fn pr_detail(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
    ) -> Result<PrDetail, ClientError>;
}

#[async_trait]
impl ReflectionGithub for GithubClient {
    async fn viewer_login(&self) -> Result<String, ClientError> {
        Ok(self.viewer().await?.login)
    }

    async fn review_contributions(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<ReviewContributions, ClientError> {
        GithubClient::review_contributions(self, from, to).await
    }

    async fn search(&self, query: &str) -> Result<Vec<PrSummary>, ClientError> {
        GithubClient::search(self, query).await
    }

    async fn pr_detail(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
    ) -> Result<PrDetail, ClientError> {
        GithubClient::pr_detail(self, owner, repo, number).await
    }
}

/// The newest verification report for a PR, by its ref key.
pub type ReportLoader = Arc<dyn Fn(&str) -> Option<Report> + Send + Sync>;
/// The feedback given since a date, newest first.
pub type FeedbackLoader = Arc<dyn Fn() -> Result<FeedbackSince, String> + Send + Sync>;

/// Stand-ins a test gives for what a reflection reads. Anything left `None`
/// is read for real.
#[derive(Clone, Default)]
pub struct ReflectionDeps {
    pub github: Option<Arc<dyn ReflectionGithub>>,
    pub report: Option<ReportLoader>,
    pub feedback: Option<FeedbackLoader>,
    pub now: Option<DateTime<Utc>>,
}

impl ReflectionDeps {
    pub fn now(&self) -> DateTime<Utc> {
        self.now.unwrap_or_else(Utc::now)
    }

    async fn client(&self, state: &AppState) -> Result<Option<Arc<dyn ReflectionGithub>>, String> {
        if let Some(github) = &self.github {
            return Ok(Some(github.clone()));
        }
        Ok(github_client(state)
            .await?
            .map(|client| Arc::new(client) as Arc<dyn ReflectionGithub>))
    }

    async fn load_report(&self, state: &AppState, key: &str) -> Result<Option<Report>, String> {
        if let Some(report) = &self.report {
            return Ok(report(key));
        }
        let db = state.db.pool().map_err(|e| e.to_string())?;
        stored_report_for(db, key).await.map_err(|e| e.to_string())
    }
}

fn pr_label(owner: &str, repo: &str, number: i64) -> String {
    format!("{owner}/{repo}#{number}")
}

fn window_of(now: DateTime<Utc>, days: i64) -> (DateTime<Utc>, ReflectionWindow) {
    let from = now - Duration::days(days);
    let iso = |t: DateTime<Utc>| t.to_rfc3339_opts(SecondsFormat::Millis, true);
    (
        from,
        ReflectionWindow {
            from: iso(from),
            to: iso(now),
        },
    )
}

fn clip(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_string(),
    }
}

/// `owner/repo#n` for a GitHub PR; any other key is passed through as it is.
fn pr_label_of_ref_key(key: &str) -> String {
    match PrRef::parse_key(key) {
        Some(PrRef::Github {
            owner,
            repo,
            number,
        }) => pr_label(&owner, &repo, number),
        _ => key.to_string(),
    }
}

fn item_feedback_of(row: ReportFeedback) -> ItemFeedback {
    let text = |key: &str| row.item.get(key).and_then(Value::as_str);
    ItemFeedback {
        pr: pr_label_of_ref_key(&row.ref_key),
        title: clip(text("title").unwrap_or_default(), FEEDBACK_ITEM_CHARS),
        detail: clip(text("detail").unwrap_or_default(), FEEDBACK_ITEM_CHARS),
        path: text("path")
            .filter(|p| !p.is_empty())
            .map(|p| clip(p, FEEDBACK_ITEM_CHARS)),
        line: row.item.get("line").and_then(Value::as_i64),
        report_rating: text("rating").map(str::to_string),
        // No one check answers for these, so they mustn't count against the
        // section they are filed under.
        section: match row.kind.as_str() {
            "verdict" | "mutation" => row.kind.clone(),
            _ => row.section,
        },
        kind: row.kind,
        verdict: row.verdict,
        rating: row.rating,
        reason: row
            .reason
            .filter(|r| !r.is_empty())
            .map(|r| clip(&r, COMMENT_CHARS)),
        actions: row.actions,
    }
}

/// Counts per section, in the order sections first appear.
fn tally_feedback(items: &[ItemFeedback]) -> Vec<FeedbackTally> {
    let mut tallies: Vec<FeedbackTally> = Vec::new();
    for item in items {
        let at = tallies
            .iter()
            .position(|t| t.section == item.section)
            .unwrap_or_else(|| {
                tallies.push(FeedbackTally {
                    section: item.section.clone(),
                    ..FeedbackTally::default()
                });
                tallies.len() - 1
            });
        let tally = &mut tallies[at];
        match item.verdict.as_deref() {
            Some("accepted") => tally.accepted += 1,
            Some("rejected") => tally.rejected += 1,
            Some("rerated") => tally.rerated += 1,
            _ => {}
        }
        let did = |action: &str| u32::from(item.actions.iter().any(|a| a == action));
        tally.posted += did("posted-pr");
        tally.asked += did("asked");
    }
    tallies
}

/// Read from the database, so it is there even when GitHub isn't.
async fn load_feedback(
    state: &AppState,
    from: DateTime<Utc>,
    deps: &ReflectionDeps,
    unavailable: &mut Vec<String>,
) -> Vec<ItemFeedback> {
    let loaded = match &deps.feedback {
        Some(load) => load(),
        None => match state.db.pool() {
            Ok(db) => feedback_since(db, Timestamp(from), MAX_FEEDBACK)
                .await
                .map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        },
    };
    match loaded {
        Ok(since) => {
            if since.truncated {
                unavailable.push("older report feedback (only the newest is read)".into());
            }
            since.feedback.into_iter().map(item_feedback_of).collect()
        }
        Err(e) => {
            note_failed_read("report feedback", &e, unavailable);
            Vec::new()
        }
    }
}

/// Logs a database read that failed and names what is missing from the result.
fn note_failed_read(what: &str, error: &str, unavailable: &mut Vec<String>) {
    tracing::error!(
        "[reflection] could not read {what}: {}",
        redact_secrets(error)
    );
    unavailable.push(what.into());
}

/// The drafted comments the user accepted, edited or dropped since `from`,
/// newest first.
async fn load_draft_outcomes(
    state: &AppState,
    from: DateTime<Utc>,
    unavailable: &mut Vec<String>,
) -> Vec<DraftOutcome> {
    let loaded = match state.db.pool() {
        Ok(db) => decided_drafts_since(db, Timestamp(from), MAX_DRAFTS + 1)
            .await
            .map_err(|e| e.to_string()),
        Err(e) => Err(e.to_string()),
    };
    let mut drafts = match loaded {
        Ok(drafts) => drafts,
        Err(e) => {
            note_failed_read("draft comments", &e, unavailable);
            return Vec::new();
        }
    };
    if drafts.len() as i64 > MAX_DRAFTS {
        drafts.truncate(MAX_DRAFTS as usize);
        unavailable.push("older draft comments (only the newest are read)".into());
    }
    drafts.into_iter().filter_map(draft_outcome_of).collect()
}

fn draft_outcome_of(draft: ReviewDraft) -> Option<DraftOutcome> {
    let outcome = draft.outcome?;
    Some(DraftOutcome {
        pr: pr_label_of_ref_key(&draft.ref_key),
        label: clip(&draft.label, FEEDBACK_ITEM_CHARS),
        path: clip(&draft.path, FEEDBACK_ITEM_CHARS),
        line: draft.line,
        title: clip(&draft.title, FEEDBACK_ITEM_CHARS),
        body: clip(&draft.body, COMMENT_CHARS),
        // A draft that was edited and then dropped still holds the edit.
        edited_body: draft
            .edited_body
            .filter(|_| outcome == "edited")
            .map(|body| clip(&body, COMMENT_CHARS)),
        outcome,
    })
}

/// The write-ups of revert investigations that finished since `from`, newest
/// first.
async fn load_root_causes(
    state: &AppState,
    from: DateTime<Utc>,
    unavailable: &mut Vec<String>,
) -> Vec<RootCauseNote> {
    let loaded = match state.db.pool() {
        Ok(db) => finished_write_ups(db, Timestamp(from), MAX_ROOT_CAUSES + 1)
            .await
            .map_err(|e| e.to_string()),
        Err(e) => Err(e.to_string()),
    };
    let mut write_ups = match loaded {
        Ok(write_ups) => write_ups,
        Err(e) => {
            note_failed_read("root causes", &e, unavailable);
            return Vec::new();
        }
    };
    if write_ups.len() as i64 > MAX_ROOT_CAUSES {
        write_ups.truncate(MAX_ROOT_CAUSES as usize);
        unavailable.push("older root causes (only the newest are read)".into());
    }
    let mut notes = Vec::new();
    for write_up in write_ups {
        let pr = pr_label(
            &write_up.owner,
            &write_up.repo,
            write_up.original_number.into(),
        );
        match write_up.text {
            Some(text) => notes.push(RootCauseNote {
                pr,
                title: clip(&write_up.original_title, FEEDBACK_ITEM_CHARS),
                text: clip(&text, ROOT_CAUSE_CHARS),
            }),
            None => unavailable.push(format!(
                "the root cause of {pr} (its file is gone or unreadable)"
            )),
        }
    }
    notes
}

/// The report's findings, claim gaps and risk concerns as flat flags.
pub fn flags_of(report: Option<&Report>) -> Vec<Flag> {
    let Some(report) = report else {
        return Vec::new();
    };
    let mut flags = Vec::new();
    let mut add = |section: &str, list: &str, severity: Option<&str>| {
        let items = report
            .get(section)
            .and_then(|s| s.get(list))
            .and_then(Value::as_array);
        for item in items.into_iter().flatten() {
            let text = |key: &str| item.get(key).and_then(Value::as_str);
            flags.push(Flag {
                section: section.to_string(),
                severity: severity
                    .or_else(|| text("severity"))
                    .unwrap_or_default()
                    .to_string(),
                title: text("title").unwrap_or_default().to_string(),
                path: text("path").map(str::to_string),
                line: item.get("line").and_then(Value::as_i64),
                matched: false,
                folded: is_folded(item),
            });
        }
    };
    for section in CHECK_SECTIONS {
        add(section.as_str(), "findings", None);
    }
    add("claims", "gaps", None);
    // A concern has no severity of its own, so it takes the report's risk level.
    let level = report
        .get("risk")
        .and_then(|r| r.get("level"))
        .and_then(Value::as_str);
    add("risk", "concerns", level);
    flags
}

/// Whether two spots are the same file with lines within the window; with no
/// line on either side the file alone decides.
pub fn same_spot(a: (Option<&str>, Option<i64>), b: (Option<&str>, Option<i64>)) -> bool {
    match (a.0, b.0) {
        (Some(x), Some(y)) if !x.is_empty() && x == y => {}
        _ => return false,
    }
    match (a.1, b.1) {
        (Some(x), Some(y)) => x.abs_diff(y) <= LINE_WINDOW.unsigned_abs(),
        _ => true,
    }
}

fn comments_of(detail: &PrDetail, keep: &(dyn Fn(&ReviewComment) -> bool + Sync)) -> Vec<Comment> {
    let comment = |c: &ReviewComment, path: Option<String>, line: Option<i64>| Comment {
        author: c.author.clone(),
        path,
        line,
        body: clip(&c.body, COMMENT_CHARS),
        matched: false,
    };
    let in_threads = detail.review_threads.iter().flat_map(|thread| {
        thread
            .comments
            .iter()
            .filter(|c| keep(c))
            .map(move |c| comment(c, thread.path.clone(), thread.line))
    });
    let in_conversation = detail
        .conversation
        .iter()
        .flatten()
        .filter(|c| keep(c))
        .map(|c| comment(c, None, None));
    in_threads.chain(in_conversation).collect()
}

struct Target<'a> {
    owner: &'a str,
    repo: &'a str,
    number: i64,
    url: String,
}

async fn reflect_on(
    state: &AppState,
    deps: &ReflectionDeps,
    target: Target<'_>,
    detail: &PrDetail,
    keep: &(dyn Fn(&ReviewComment) -> bool + Sync),
) -> Result<ReflectedPr, String> {
    let key = PrRef::Github {
        owner: target.owner.into(),
        repo: target.repo.into(),
        number: target.number,
    }
    .key();
    let report = deps.load_report(state, &key).await?;
    let mut comments = comments_of(detail, keep);
    let mut flags = flags_of(report.as_ref());
    for comment in &mut comments {
        for flag in &mut flags {
            if same_spot(
                (comment.path.as_deref(), comment.line),
                (flag.path.as_deref(), flag.line),
            ) {
                comment.matched = true;
                flag.matched = true;
            }
        }
    }
    let truncated = detail.review_threads_truncated == Some(true)
        || comments.len() > MAX_COMMENTS_PER_PR
        || flags.len() > MAX_FLAGS_PER_PR;
    comments.truncate(MAX_COMMENTS_PER_PR);
    flags.truncate(MAX_FLAGS_PER_PR);
    Ok(ReflectedPr {
        pr: pr_label(target.owner, target.repo, target.number),
        url: target.url,
        title: detail.title.clone(),
        verification: if report.is_some() {
            Verification::Report
        } else {
            Verification::None
        },
        comments,
        flags,
        truncated,
    })
}

/// Unmatched comments and unanswered flags, counted over what is returned, so
/// a PR marked `truncated` is undercounted.
fn totals(prs: &[ReflectedPr]) -> (usize, usize) {
    let verified = || {
        prs.iter()
            .filter(|p| p.verification == Verification::Report)
    };
    (
        verified()
            .flat_map(|p| &p.comments)
            .filter(|c| !c.matched)
            .count(),
        verified()
            .flat_map(|p| &p.flags)
            .filter(|f| !f.matched && !f.folded)
            .count(),
    )
}

/// The PRs the user reviewed in the window, with the comments they left and
/// what verification flagged on each. A comment and a flag match when they sit
/// on the same file within [`LINE_WINDOW`] lines; the routine's model judges
/// the rest by meaning.
pub async fn gather_review_reflection(
    state: &AppState,
    days: i64,
    deps: &ReflectionDeps,
) -> Result<ReviewReflection, String> {
    let now = deps.now();
    let (from, window) = window_of(now, days);
    let mut unavailable = Vec::new();
    let report_feedback = load_feedback(state, from, deps, &mut unavailable).await;
    let feedback_by_section = tally_feedback(&report_feedback);
    let draft_outcomes = load_draft_outcomes(state, from, &mut unavailable).await;
    let mut reflection = ReviewReflection {
        window,
        prs: Vec::new(),
        unmatched_comments: 0,
        flags_without_comment: 0,
        draft_outcomes,
        report_feedback,
        feedback_by_section,
        unavailable,
    };
    let Some(github) = deps.client(state).await? else {
        reflection.unavailable.push("github (not signed in)".into());
        return Ok(reflection);
    };
    let login = github.viewer_login().await.map_err(|e| e.to_string())?;
    let reviewed = github
        .review_contributions(from, now)
        .await
        .map_err(|e| e.to_string())?;
    if reviewed.truncated {
        reflection
            .unavailable
            .push("some reviews (GitHub's contribution window was cut short)".into());
    }

    let mut seen = HashSet::new();
    let targets: Vec<_> = reviewed
        .contributions
        .iter()
        .filter(|c| seen.insert(pr_label(&c.owner, &c.repo, c.number)))
        .collect();
    if targets.len() > MAX_PRS {
        let older = targets.len() - MAX_PRS;
        reflection
            .unavailable
            .push(format!("{older} older reviewed PRs"));
    }

    for c in targets.into_iter().take(MAX_PRS) {
        let read = async {
            let detail = github
                .pr_detail(&c.owner, &c.repo, c.number)
                .await
                .map_err(|e| e.to_string())?;
            if detail.author == login {
                return Ok(None);
            }
            let target = Target {
                owner: &c.owner,
                repo: &c.repo,
                number: c.number,
                url: format!(
                    "https://github.com/{}/{}/pull/{}",
                    c.owner, c.repo, c.number
                ),
            };
            let by_user = |comment: &ReviewComment| comment.author == login;
            reflect_on(state, deps, target, &detail, &by_user)
                .await
                .map(Some)
        };
        let read: Result<Option<ReflectedPr>, String> = read.await;
        match read {
            Ok(pr) => reflection.prs.extend(pr),
            Err(e) => {
                tracing::error!(
                    "[reflection] could not read a reviewed PR: {}",
                    redact_secrets(&e)
                );
                reflection
                    .unavailable
                    .push(pr_label(&c.owner, &c.repo, c.number));
            }
        }
    }
    (
        reflection.unmatched_comments,
        reflection.flags_without_comment,
    ) = totals(&reflection.prs);
    Ok(reflection)
}

/// The user's PRs merged in the window, with the review comments other people
/// left and what verification flagged. Bot comments are left out.
pub async fn gather_generation_reflection(
    state: &AppState,
    days: i64,
    deps: &ReflectionDeps,
) -> Result<GenerationReflection, String> {
    let (from, window) = window_of(deps.now(), days);
    let mut unavailable = Vec::new();
    let root_causes = load_root_causes(state, from, &mut unavailable).await;
    let mut reflection = GenerationReflection {
        window,
        prs: Vec::new(),
        unmatched_comments: 0,
        flags_without_comment: 0,
        root_causes,
        unavailable,
    };
    let Some(github) = deps.client(state).await? else {
        reflection.unavailable.push("github (not signed in)".into());
        return Ok(reflection);
    };
    let login = github.viewer_login().await.map_err(|e| e.to_string())?;
    let since = from.format("%Y-%m-%d");
    let found = github
        .search(&format!(
            "is:pr is:merged author:{login} merged:>={since} archived:false"
        ))
        .await
        .map_err(|e| e.to_string())?;
    if found.len() > MAX_PRS {
        let more = found.len() - MAX_PRS;
        reflection
            .unavailable
            .push(format!("{more} more merged PRs"));
    }

    for summary in found.iter().take(MAX_PRS) {
        let read = async {
            let detail = github
                .pr_detail(&summary.owner, &summary.repo, summary.number)
                .await
                .map_err(|e| e.to_string())?;
            let target = Target {
                owner: &summary.owner,
                repo: &summary.repo,
                number: summary.number,
                url: summary.url.clone(),
            };
            let by_others = |c: &ReviewComment| c.author != login && c.is_bot != Some(true);
            reflect_on(state, deps, target, &detail, &by_others).await
        };
        let read: Result<ReflectedPr, String> = read.await;
        match read {
            Ok(pr) => reflection.prs.push(pr),
            Err(e) => {
                tracing::error!(
                    "[reflection] could not read a merged PR: {}",
                    redact_secrets(&e)
                );
                reflection.unavailable.push(pr_label(
                    &summary.owner,
                    &summary.repo,
                    summary.number,
                ));
            }
        }
    }
    (
        reflection.unmatched_comments,
        reflection.flags_without_comment,
    ) = totals(&reflection.prs);
    Ok(reflection)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn report() -> Report {
        serde_json::from_value(json!({
            "tests": {
                "status": "issues",
                "findings": [
                    { "title": "No test for the retry", "detail": "d", "severity": "high", "path": "a.ts", "line": 10 },
                    { "title": "Flaky wait", "detail": "d", "severity": "low", "path": "b.ts", "line": 3 }
                ]
            },
            "claims": { "items": [], "gaps": [{ "title": "gap", "detail": "d", "severity": "medium" }] }
        }))
        .unwrap()
    }

    #[test]
    fn flattens_findings_and_claim_gaps() {
        let flags = flags_of(Some(&report()));
        let named: Vec<_> = flags
            .iter()
            .map(|f| (f.section.as_str(), f.title.as_str()))
            .collect();
        assert_eq!(
            named,
            [
                ("tests", "No test for the retry"),
                ("tests", "Flaky wait"),
                ("claims", "gap")
            ]
        );
        assert!(flags_of(None).is_empty());
    }

    #[test]
    fn flags_risk_concerns_at_the_reports_risk_level() {
        let with_risk: Report = serde_json::from_value(json!({
            "risk": {
                "level": "medium",
                "concerns": [{ "title": "Retries double-charge", "detail": "d", "path": "pay.ts", "line": 4 }]
            }
        }))
        .unwrap();
        assert_eq!(
            serde_json::to_value(flags_of(Some(&with_risk))).unwrap(),
            json!([{
                "section": "risk", "severity": "medium", "title": "Retries double-charge",
                "path": "pay.ts", "line": 4, "matched": false
            }])
        );
    }

    #[test]
    fn matches_the_same_file_within_five_lines_or_the_file_alone_without_a_line() {
        let at = |path: Option<&'static str>, line| (path, line);
        let a = at(Some("a.ts"), Some(10));
        assert!(same_spot(a, at(Some("a.ts"), Some(15))));
        assert!(!same_spot(a, at(Some("a.ts"), Some(16))));
        assert!(!same_spot(a, at(Some("b.ts"), Some(10))));
        assert!(same_spot(a, at(Some("a.ts"), None)));
        assert!(!same_spot(at(None, None), at(None, None)));
    }
}
