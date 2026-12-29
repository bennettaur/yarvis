//! The facts a weekly reflection works from, gathered in code so the
//! routine's model only has to judge them. Every string a person wrote is
//! plain here; the tools that hand this to a model fence it.

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Duration, SecondsFormat, Utc};
use serde::Serialize;
use serde_json::Value;
use yarvis_db::Timestamp;
use yarvis_forge::github::{ClientError, GithubClient};
use yarvis_forge::types::pr::{PrDetail, PrRef, PrSummary, ReviewComment};
use yarvis_llm::error::redact_secrets;

use crate::AppState;
use crate::features::github::github_client;
use crate::features::revert_investigation::service::finished_write_ups;
use crate::features::review_workspaces::checklist::stored_report_for;
use crate::features::review_workspaces::verification::CHECK_SECTIONS;
use crate::features::review_workspaces::verification::report::{Report, is_folded, is_rejected};

/// How far apart two lines in one file can be and still count as the same spot.
const LINE_WINDOW: i64 = 5;

const MAX_PRS: usize = 15;
pub(crate) const MAX_COMMENTS_PER_PR: usize = 30;
const MAX_FLAGS_PER_PR: usize = 30;
pub(crate) const COMMENT_CHARS: usize = 600;
/// Titles are only context, so they are kept short.
const TITLE_CHARS: usize = 300;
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
    /// The user's rejection is what folded it.
    #[serde(skip)]
    pub rejected: bool,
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

/// Stand-ins a test gives for what a reflection reads. Anything left `None`
/// is read for real.
#[derive(Clone, Default)]
pub struct ReflectionDeps {
    pub github: Option<Arc<dyn ReflectionGithub>>,
    pub report: Option<ReportLoader>,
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

pub(crate) fn clip(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_string(),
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
                title: clip(&write_up.original_title, TITLE_CHARS),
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
                rejected: is_rejected(item),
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

/// The user's PRs merged in the window, with the review comments other people
/// left and what verification flagged. A comment and a flag match when they
/// sit on the same file within [`LINE_WINDOW`] lines; the routine's model
/// judges the rest by meaning. Bot comments are left out.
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
