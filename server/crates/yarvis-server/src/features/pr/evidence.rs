//! What other tools already said about a pull request: its CI checks and
//! their line annotations, open code-scanning alerts, and comments bots left
//! on it. The verification checklist shows these beside the checks Yarvis
//! runs, so a reviewer sees a failing build or a scanner's finding before
//! paying for an agent to look.
//!
//! Every string here was written by a check, a scanner or a bot, so it is
//! shown as plain text and never put into a prompt.
//!
//! Ported from `sidecar/src/pr/evidence.ts`.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use futures_util::future::join_all;
use regex::Regex;
use serde::Serialize;
use yarvis_llm::error::redact_secrets;

use super::source::{PrCodeSource, PrSourceError};
use super::types::{
    AnnotationLevel, CheckAnnotation, CheckItem, CheckRunOutput, ReviewComment, ScanAlert,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EvidenceSeverity {
    High,
    Medium,
    Low,
    Info,
}

/// One thing a tool reported, in the shape the checklist lists them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EvidenceEntry {
    /// Who said it: a check's name, a scanner, or a bot's login.
    pub source: String,
    pub title: String,
    pub detail: String,
    pub severity: EvidenceSeverity,
    pub path: Option<String>,
    pub line: Option<i64>,
    pub url: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum EvidenceId {
    CiChecks,
    CodeScanning,
    SecurityBots,
    CoverageBots,
    OtherBots,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EvidenceTheme {
    Correctness,
    Risk,
    Maintainability,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EvidenceTone {
    Good,
    Warn,
    Bad,
    Muted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceItem {
    pub id: EvidenceId,
    pub theme: EvidenceTheme,
    pub label: &'static str,
    pub description: &'static str,
    /// A short tally, such as "1 of 12 failing".
    pub summary: String,
    pub tone: EvidenceTone,
    pub entries: Vec<EvidenceEntry>,
    /// Entries the provider has that aren't in `entries`, past a cap.
    pub hidden_entries: usize,
    /// Why this couldn't be read in full, when it couldn't.
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrEvidence {
    /// The commit the provider reports as the PR's head, which the checks ran on.
    pub head_sha: String,
    pub items: Vec<EvidenceItem>,
}

/// Enough to show what is wrong; a long scanner report is read on the provider.
const MAX_TEXT_CHARS: usize = 400;
/// A title is one line; the detail under it carries the rest.
const MAX_TITLE_CHARS: usize = 120;
/// Checks whose annotations are read, failing ones first. Each is one request.
const MAX_ANNOTATED_CHECKS: usize = 10;
/// Entries shown per item.
const MAX_ENTRIES: usize = 50;

fn item_info(id: EvidenceId) -> (EvidenceTheme, &'static str, &'static str) {
    match id {
        EvidenceId::CiChecks => (
            EvidenceTheme::Correctness,
            "CI checks",
            "The PR's CI checks, with the lines their failures and warnings point at.",
        ),
        EvidenceId::CodeScanning => (
            EvidenceTheme::Risk,
            "Code scanning alerts",
            "Open alerts from code scanners such as CodeQL and Semgrep on this PR.",
        ),
        EvidenceId::SecurityBots => (
            EvidenceTheme::Risk,
            "Security bot comments",
            "What security and dependency scanners commented on the PR.",
        ),
        EvidenceId::CoverageBots => (
            EvidenceTheme::Correctness,
            "Coverage bot comments",
            "What coverage reporters commented on the PR.",
        ),
        EvidenceId::OtherBots => (
            EvidenceTheme::Maintainability,
            "Other bot comments",
            "What other bots, such as linters and review bots, commented on the PR.",
        ),
    }
}

/// Logins of bots whose comments are about security or dependencies, matched as substrings.
const SECURITY_BOTS: &[&str] = &[
    "semgrep",
    "snyk",
    "socket",
    "gitguardian",
    "aikido",
    "codeql",
    "advanced-security",
    "dependabot",
    "sonar",
    "mend",
    "checkmarx",
    "trivy",
    "endorlabs",
];
const COVERAGE_BOTS: &[&str] = &["codecov", "coveralls"];

pub fn bot_kind(login: &str) -> EvidenceId {
    let name = login.to_lowercase();
    if SECURITY_BOTS.iter().any(|b| name.contains(b)) {
        EvidenceId::SecurityBots
    } else if COVERAGE_BOTS.iter().any(|b| name.contains(b)) {
        EvidenceId::CoverageBots
    } else {
        EvidenceId::OtherBots
    }
}

static HTML_COMMENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"<!--[\s\S]{0,500}?-->").unwrap());
static IMAGE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"!\[[^\]]{0,500}\]\([^)]{0,500}\)").unwrap());
static LINK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[([^\]]{0,500})\]\([^)]{0,500}\)").unwrap());
static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"</?[a-zA-Z][^>]{0,500}>").unwrap());
// Headings and quotes at a line's start.
static LINE_MARK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^[ \t]{0,3}(?:#{1,6}|>+)[ \t]*").unwrap());
static WHITESPACE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());

/// Unicode's format characters (general category Cf): zero-width, bidi
/// controls, tags and the like. The regex crate is built without the general
/// category tables, so the ranges are listed here.
fn is_format_char(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{0600}'..='\u{0605}'
            | '\u{061C}'
            | '\u{06DD}'
            | '\u{070F}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08E2}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{110BD}'
            | '\u{110CD}'
            | '\u{13430}'..='\u{1343F}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0001}'
            | '\u{E0020}'..='\u{E007F}'
    )
}

/// Text a tool wrote, as one plain line. Bot comments are markdown with HTML
/// folded in (badges, `<details>`), none of which reads as plain text.
pub fn plain_text(text: &str, max: usize) -> String {
    // Anyone who opens a PR can write annotations, so only a few times what
    // is kept is read. The regex crate matches in linear time, so no input
    // can make the cleanup backtrack.
    let head: String = text.chars().take(max * 4).collect();
    let flat = HTML_COMMENT.replace_all(&head, " ");
    let flat = IMAGE.replace_all(&flat, " ");
    let flat = LINK.replace_all(&flat, "$1");
    let flat = TAG.replace_all(&flat, " ");
    let flat = LINE_MARK.replace_all(&flat, "");
    let flat = flat.replace("**", "").replace('`', "");
    // Control, zero-width and bidi characters can make text read as something else.
    let flat: String = flat
        .chars()
        .map(|c| {
            if c.is_control() || is_format_char(c) {
                ' '
            } else {
                c
            }
        })
        .collect();
    let flat = WHITESPACE.replace_all(&flat, " ");
    let flat = flat.trim();
    if flat.chars().count() <= max {
        return flat.to_string();
    }
    let mut cut: String = flat.chars().take(max - 1).collect();
    cut.push('…');
    cut
}

/// Only an https link is offered, since anyone who posts a check picks its URL.
fn https_url(url: Option<&str>) -> Option<String> {
    url.filter(|u| u.starts_with("https://") && u.len() > 8 && !u.chars().any(char::is_whitespace))
        .map(str::to_string)
}

/// A check's outcome in a fixed vocabulary.
// Mirrors `checkOutcome` in reviewWorkspaces/verification.ts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckOutcome {
    Passed,
    Failed,
    Pending,
    Cancelled,
    Skipped,
    Unknown,
}

impl CheckOutcome {
    fn as_str(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Pending => "pending",
            Self::Cancelled => "cancelled",
            Self::Skipped => "skipped",
            Self::Unknown => "unknown",
        }
    }
}

pub fn check_outcome(check: &CheckItem) -> CheckOutcome {
    let conclusion = check.conclusion.as_deref().map(str::to_uppercase);
    match conclusion.as_deref() {
        None | Some("PENDING" | "EXPECTED") => {
            if check.status.eq_ignore_ascii_case("COMPLETED") && conclusion.is_none() {
                CheckOutcome::Unknown
            } else {
                CheckOutcome::Pending
            }
        }
        Some("SUCCESS") => CheckOutcome::Passed,
        Some("FAILURE" | "ERROR" | "TIMED_OUT" | "STARTUP_FAILURE" | "ACTION_REQUIRED") => {
            CheckOutcome::Failed
        }
        Some("CANCELLED") => CheckOutcome::Cancelled,
        Some("SKIPPED" | "NEUTRAL" | "STALE") => CheckOutcome::Skipped,
        Some(_) => CheckOutcome::Unknown,
    }
}

fn outcome_severity(outcome: CheckOutcome) -> Option<EvidenceSeverity> {
    match outcome {
        CheckOutcome::Failed => Some(EvidenceSeverity::High),
        CheckOutcome::Cancelled | CheckOutcome::Unknown => Some(EvidenceSeverity::Low),
        CheckOutcome::Pending => Some(EvidenceSeverity::Info),
        CheckOutcome::Passed | CheckOutcome::Skipped => None,
    }
}

fn annotation_severity(level: AnnotationLevel) -> EvidenceSeverity {
    match level {
        AnnotationLevel::Failure => EvidenceSeverity::High,
        AnnotationLevel::Warning => EvidenceSeverity::Medium,
        AnnotationLevel::Notice => EvidenceSeverity::Info,
    }
}

fn annotation_level_name(level: AnnotationLevel) -> &'static str {
    match level {
        AnnotationLevel::Failure => "failure",
        AnnotationLevel::Warning => "warning",
        AnnotationLevel::Notice => "notice",
    }
}

fn alert_severity(severity: &str) -> EvidenceSeverity {
    match severity {
        "critical" | "high" | "error" => EvidenceSeverity::High,
        "medium" | "warning" => EvidenceSeverity::Medium,
        "low" | "note" => EvidenceSeverity::Low,
        _ => EvidenceSeverity::Info,
    }
}

fn tone_of(entries: &[EvidenceEntry]) -> EvidenceTone {
    if entries.iter().any(|e| e.severity == EvidenceSeverity::High) {
        EvidenceTone::Bad
    } else if entries
        .iter()
        .any(|e| e.severity == EvidenceSeverity::Medium)
    {
        EvidenceTone::Warn
    } else if entries.is_empty() {
        EvidenceTone::Good
    } else {
        EvidenceTone::Muted
    }
}

struct ItemOptions {
    summary: String,
    note: Option<String>,
    tone: Option<EvidenceTone>,
    /// Entries the provider has that were never read, such as annotations past a cap.
    unread: usize,
}

impl ItemOptions {
    fn summary(summary: String) -> Self {
        Self {
            summary,
            note: None,
            tone: None,
            unread: 0,
        }
    }
}

fn evidence_item(
    id: EvidenceId,
    mut entries: Vec<EvidenceEntry>,
    options: ItemOptions,
) -> EvidenceItem {
    let tone = options.tone.unwrap_or_else(|| tone_of(&entries));
    // Stable, so entries of one severity keep the order they were read in.
    entries.sort_by_key(|e| e.severity);
    let hidden = entries.len().saturating_sub(MAX_ENTRIES) + options.unread;
    entries.truncate(MAX_ENTRIES);
    let (theme, label, description) = item_info(id);
    EvidenceItem {
        id,
        theme,
        label,
        description,
        summary: options.summary,
        tone,
        entries,
        hidden_entries: hidden,
        note: options.note,
    }
}

fn plural(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

/// Why a read failed, for the item's note.
fn unavailable_note(what: &str, e: &PrSourceError) -> String {
    match e {
        PrSourceError::Unavailable(reason) => reason.to_string(),
        PrSourceError::Failed(message) => {
            tracing::error!(
                "[evidence] could not read {what}: {}",
                redact_secrets(message)
            );
            format!("Couldn't read {what}: {}", redact_secrets(message))
        }
    }
}

/// The output a check posted. Matched on GitHub's run id, since two workflows
/// can each have a job called "build"; by name only when one run has it.
fn output_for<'a>(check: &CheckItem, outputs: &'a [CheckRunOutput]) -> Option<&'a CheckRunOutput> {
    if let Some(id) = check.check_run_id {
        return outputs.iter().find(|o| o.id == id);
    }
    let mut named = outputs.iter().filter(|o| o.name == check.name);
    match (named.next(), named.next()) {
        (Some(only), None) => Some(only),
        _ => None,
    }
}

/// The CI checks item: each check that didn't pass, and the lines its run
/// pointed at. A passing check's warnings are listed too, since a linter that
/// only warns still passes.
fn ci_checks_item(
    checks: &[CheckItem],
    outputs: &[CheckRunOutput],
    annotations: &HashMap<i64, Vec<CheckAnnotation>>,
    notes: &[String],
) -> EvidenceItem {
    let mut entries = Vec::new();
    let mut unread = 0usize;
    let outcomes: Vec<CheckOutcome> = checks.iter().map(check_outcome).collect();
    for (check, &outcome) in checks.iter().zip(&outcomes) {
        let name = plain_text(&check.name, MAX_TITLE_CHARS);
        let output = output_for(check, outputs);
        let url = https_url(check.url.as_deref());
        if let Some(severity) = outcome_severity(outcome) {
            let detail = output
                .and_then(|o| o.title.as_deref().or(o.summary.as_deref()))
                .unwrap_or("");
            entries.push(EvidenceEntry {
                source: name.clone(),
                title: format!("{name}: {}", outcome.as_str()),
                detail: plain_text(detail, MAX_TEXT_CHARS),
                severity,
                path: None,
                line: None,
                url: url.clone(),
            });
        }
        let Some(output) = output else { continue };
        let read = annotations.get(&output.id).map_or(&[][..], Vec::as_slice);
        unread += usize::try_from(output.annotations_count)
            .unwrap_or(0)
            .saturating_sub(read.len());
        for a in read {
            let title = a
                .title
                .clone()
                .unwrap_or_else(|| format!("{name} {}", annotation_level_name(a.level)));
            entries.push(EvidenceEntry {
                source: name.clone(),
                title: plain_text(&title, MAX_TITLE_CHARS),
                detail: plain_text(&a.message, MAX_TEXT_CHARS),
                severity: annotation_severity(a.level),
                path: Some(a.path.clone()),
                line: a.line,
                url: url.clone(),
            });
        }
    }
    let failed = outcomes
        .iter()
        .filter(|&&o| o == CheckOutcome::Failed)
        .count();
    let pending = outcomes
        .iter()
        .filter(|&&o| o == CheckOutcome::Pending)
        .count();
    let total = checks.len();
    let summary = if total == 0 {
        "No checks reported".to_string()
    } else if failed > 0 {
        format!("{failed} of {total} failing")
    } else if pending > 0 {
        format!("{pending} of {total} still running")
    } else {
        format!("All {total} passed")
    };
    evidence_item(
        EvidenceId::CiChecks,
        entries,
        ItemOptions {
            summary,
            note: (!notes.is_empty()).then(|| notes.join(" ")),
            // No checks at all isn't good news, though nothing failed.
            tone: (total == 0).then_some(EvidenceTone::Muted),
            unread,
        },
    )
}

fn code_scanning_item(alerts: Option<&[ScanAlert]>, note: Option<String>) -> EvidenceItem {
    let Some(alerts) = alerts else {
        return evidence_item(
            EvidenceId::CodeScanning,
            Vec::new(),
            ItemOptions {
                note,
                tone: Some(EvidenceTone::Muted),
                ..ItemOptions::summary("Not available".into())
            },
        );
    };
    let entries = alerts
        .iter()
        .map(|a| EvidenceEntry {
            source: plain_text(&a.tool, MAX_TITLE_CHARS),
            title: plain_text(
                if a.description.is_empty() {
                    &a.rule
                } else {
                    &a.description
                },
                MAX_TITLE_CHARS,
            ),
            detail: plain_text(&a.message, MAX_TEXT_CHARS),
            severity: alert_severity(&a.severity),
            path: a.path.clone(),
            line: a.line,
            url: https_url(a.url.as_deref()),
        })
        .collect();
    let summary = if alerts.is_empty() {
        "No open alerts".to_string()
    } else {
        plural(alerts.len(), "open alert")
    };
    evidence_item(
        EvidenceId::CodeScanning,
        entries,
        ItemOptions {
            note,
            ..ItemOptions::summary(summary)
        },
    )
}

/// A comment with where it was left: a file and line for a review thread,
/// none for the conversation.
struct PlacedComment<'a> {
    comment: &'a ReviewComment,
    path: Option<&'a str>,
    line: Option<i64>,
    resolved: bool,
}

/// One item per kind of bot that commented. A resolved thread is left out,
/// since someone already dealt with it. Severity is unknown from a comment
/// alone, so a security bot's comment reads as medium and the rest as low.
fn bot_items(placed: &[PlacedComment<'_>]) -> Vec<EvidenceItem> {
    let mut by_kind: HashMap<EvidenceId, Vec<EvidenceEntry>> = HashMap::new();
    for p in placed {
        if p.resolved || p.comment.is_bot != Some(true) {
            continue;
        }
        let kind = bot_kind(&p.comment.author);
        let text = plain_text(&p.comment.body, MAX_TEXT_CHARS);
        if text.is_empty() {
            continue;
        }
        by_kind.entry(kind).or_default().push(EvidenceEntry {
            source: p.comment.author.clone(),
            title: p.comment.author.clone(),
            detail: text,
            severity: if kind == EvidenceId::SecurityBots {
                EvidenceSeverity::Medium
            } else {
                EvidenceSeverity::Low
            },
            path: p.path.map(str::to_string),
            line: p.line,
            url: https_url(p.comment.url.as_deref()),
        });
    }
    [
        EvidenceId::SecurityBots,
        EvidenceId::CoverageBots,
        EvidenceId::OtherBots,
    ]
    .into_iter()
    .filter_map(|kind| {
        let entries = by_kind.remove(&kind)?;
        let summary = plural(entries.len(), "comment");
        Some(evidence_item(kind, entries, ItemOptions::summary(summary)))
    })
    .collect()
}

/// Everything other tools said about the PR, read from its provider. Each
/// part is read on its own, so a token that can't see code scanning still
/// gets the CI checks. Only the PR itself failing to load fails the whole
/// read.
pub async fn pr_evidence(source: &dyn PrCodeSource) -> Result<PrEvidence, PrSourceError> {
    // Alerts don't need the head commit, so they are read alongside the PR.
    let alerts_read = async {
        match source.code_scanning_alerts().await {
            Ok(None) => (
                None,
                Some("This provider has no code scanning alerts.".to_string()),
            ),
            Ok(Some(list)) => (Some(list), None),
            Err(e) => (None, Some(unavailable_note("code scanning alerts", &e))),
        }
    };
    let main_read = async {
        let (detail, checks) = futures_util::try_join!(source.detail(), source.ci_checks())?;
        let runs = source.check_run_outputs(&detail.head_sha).await;
        Ok::<_, PrSourceError>((detail, checks, runs))
    };
    let ((alerts, alerts_note), main) = futures_util::join!(alerts_read, main_read);
    let (detail, checks, runs) = main?;

    let mut notes = Vec::new();
    if detail.checks_unavailable == Some(true) {
        notes.push(
            "Some checks are hidden from the configured token, so this list is incomplete."
                .to_string(),
        );
    }
    let outputs = match runs {
        Ok(list) => list.unwrap_or_default(),
        Err(e) => {
            notes.push(unavailable_note("the checks' output", &e));
            Vec::new()
        }
    };

    // Failing checks first, so the cap leaves out passing checks' notices
    // rather than failures.
    let failing_runs: HashSet<i64> = checks
        .iter()
        .filter(|c| check_outcome(c) == CheckOutcome::Failed)
        .filter_map(|c| output_for(c, &outputs).map(|o| o.id))
        .collect();
    let mut to_annotate: Vec<&CheckRunOutput> =
        outputs.iter().filter(|o| o.annotations_count > 0).collect();
    to_annotate.sort_by_key(|o| !failing_runs.contains(&o.id));
    to_annotate.truncate(MAX_ANNOTATED_CHECKS);
    let reads = join_all(
        to_annotate
            .iter()
            .map(|o| async move { (o, source.check_run_annotations(o.id).await) }),
    )
    .await;
    let mut annotations = HashMap::new();
    let mut unreadable = Vec::new();
    for (output, read) in reads {
        match read {
            Ok(list) => {
                annotations.insert(output.id, list);
            }
            Err(e) => {
                tracing::error!(
                    "[evidence] could not read annotations of {}: {e}",
                    plain_text(&output.name, MAX_TITLE_CHARS)
                );
                unreadable.push(plain_text(&output.name, MAX_TITLE_CHARS));
            }
        }
    }
    if !unreadable.is_empty() {
        notes.push(format!(
            "Couldn't read the annotations of {}.",
            unreadable.join(", ")
        ));
    }

    let placed: Vec<PlacedComment<'_>> = detail
        .review_threads
        .iter()
        .flat_map(|t| {
            t.comments.iter().map(move |comment| PlacedComment {
                comment,
                path: t.path.as_deref(),
                line: t.line,
                resolved: t.is_resolved,
            })
        })
        .chain(
            detail
                .conversation
                .iter()
                .flatten()
                .map(|comment| PlacedComment {
                    comment,
                    path: None,
                    line: None,
                    resolved: false,
                }),
        )
        .collect();

    let mut items = vec![
        ci_checks_item(&checks, &outputs, &annotations, &notes),
        code_scanning_item(alerts.as_deref(), alerts_note),
    ];
    items.extend(bot_items(&placed));
    Ok(PrEvidence {
        head_sha: detail.head_sha.clone(),
        items,
    })
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use serde_json::json;

    use super::*;
    use crate::features::pr::testing::{FakeSource, detail};
    use crate::features::pr::types::{EvidenceUnavailable, PrDetail, ReviewThread};

    const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn check(name: &str, conclusion: Option<&str>, status: &str) -> CheckItem {
        CheckItem {
            name: name.into(),
            status: status.into(),
            conclusion: conclusion.map(Into::into),
            url: Some(format!("https://github.com/o/r/actions/runs/{name}")),
            check_run_id: None,
        }
    }

    fn done(name: &str, conclusion: &str) -> CheckItem {
        check(name, Some(conclusion), "COMPLETED")
    }

    fn with_run(mut check: CheckItem, id: i64) -> CheckItem {
        check.check_run_id = Some(id);
        check
    }

    fn comment(author: &str, body: &str, is_bot: bool) -> ReviewComment {
        ReviewComment {
            id: format!("{author}-{}", body.len()),
            author: author.into(),
            author_id: None,
            trusted: None,
            is_bot: is_bot.then_some(true),
            body: body.into(),
            created_at: "2026-11-16T00:00:00Z".into(),
            url: None,
        }
    }

    fn thread(comments: Vec<ReviewComment>, resolved: bool) -> ReviewThread {
        serde_json::from_value(json!({
            "id": "t", "path": "src/a.ts", "line": 4, "side": "RIGHT",
            "isResolved": resolved, "isOutdated": false, "canReply": true,
            "canResolve": true, "canUnresolve": false, "comments": comments,
        }))
        .unwrap()
    }

    fn pr(checks: Vec<CheckItem>) -> PrDetail {
        PrDetail {
            checks,
            ..detail(HEAD, "")
        }
    }

    fn output(id: i64, name: &str, annotations_count: i64) -> CheckRunOutput {
        CheckRunOutput {
            id,
            name: name.into(),
            title: None,
            summary: None,
            annotations_count,
        }
    }

    fn annotation(message: &str) -> CheckAnnotation {
        CheckAnnotation {
            path: "src/a.ts".into(),
            line: Some(1),
            level: AnnotationLevel::Failure,
            title: None,
            message: message.into(),
        }
    }

    async fn items(source: &FakeSource) -> Vec<EvidenceItem> {
        pr_evidence(source).await.unwrap().items
    }

    fn by_id(items: &[EvidenceItem], id: EvidenceId) -> Option<&EvidenceItem> {
        items.iter().find(|i| i.id == id)
    }

    fn ci(items: &[EvidenceItem]) -> &EvidenceItem {
        by_id(items, EvidenceId::CiChecks).unwrap()
    }

    #[tokio::test]
    async fn lists_a_failing_check_with_the_lines_its_run_pointed_at_and_a_passing_ones_warnings() {
        let mut source = FakeSource::new(pr(vec![
            done("tests", "FAILURE"),
            done("lint", "SUCCESS"),
            done("build", "SUCCESS"),
        ]));
        source.outputs = Box::new(|| {
            Ok(Some(vec![
                CheckRunOutput {
                    title: Some("2 tests failed".into()),
                    ..output(1, "tests", 1)
                },
                output(2, "lint", 1),
                output(3, "build", 0),
            ]))
        });
        source.annotations = Box::new(|id| {
            Ok(vec![if id == 1 {
                CheckAnnotation {
                    path: "src/a.test.ts".into(),
                    line: Some(12),
                    level: AnnotationLevel::Failure,
                    title: Some("orders > sorts".into()),
                    message: "expected 2, got 3".into(),
                }
            } else {
                CheckAnnotation {
                    path: "src/b.ts".into(),
                    line: Some(3),
                    level: AnnotationLevel::Warning,
                    title: None,
                    message: "unused import".into(),
                }
            }])
        });
        let items = items(&source).await;
        let ci = ci(&items);
        assert_eq!(ci.summary, "1 of 3 failing");
        assert_eq!(ci.tone, EvidenceTone::Bad);
        let rows: Vec<_> = ci
            .entries
            .iter()
            .map(|e| (e.severity, e.title.as_str(), e.path.as_deref(), e.line))
            .collect();
        assert_eq!(
            rows,
            [
                (EvidenceSeverity::High, "tests: failed", None, None),
                (
                    EvidenceSeverity::High,
                    "orders > sorts",
                    Some("src/a.test.ts"),
                    Some(12)
                ),
                (
                    EvidenceSeverity::Medium,
                    "lint warning",
                    Some("src/b.ts"),
                    Some(3)
                ),
            ]
        );
        assert_eq!(ci.entries[0].detail, "2 tests failed");
    }

    #[tokio::test]
    async fn reads_no_annotations_for_a_check_that_posted_none() {
        let mut source = FakeSource::new(pr(vec![done("build", "SUCCESS")]));
        source.outputs = Box::new(|| Ok(Some(vec![output(3, "build", 0)])));
        items(&source).await;
        assert!(source.annotation_reads.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn says_when_every_check_passed_and_when_some_are_still_running() {
        let passed = FakeSource::new(pr(vec![done("a", "SUCCESS"), done("b", "SKIPPED")]));
        let items_passed = items(&passed).await;
        let ci_passed = ci(&items_passed);
        assert_eq!(ci_passed.summary, "All 2 passed");
        assert_eq!(ci_passed.tone, EvidenceTone::Good);
        assert!(ci_passed.entries.is_empty());

        let running = FakeSource::new(pr(vec![
            done("a", "SUCCESS"),
            check("b", None, "IN_PROGRESS"),
        ]));
        let items_running = items(&running).await;
        let ci_running = ci(&items_running);
        assert_eq!(ci_running.summary, "1 of 2 still running");
        assert_eq!(ci_running.tone, EvidenceTone::Muted);
    }

    #[tokio::test]
    async fn still_lists_the_checks_when_their_output_cant_be_read_and_says_why() {
        let mut source = FakeSource::new(PrDetail {
            checks_unavailable: Some(true),
            ..pr(vec![done("tests", "FAILURE")])
        });
        source.outputs =
            Box::new(|| Err(EvidenceUnavailable("The token can't read check runs.".into()).into()));
        let items = items(&source).await;
        let ci = ci(&items);
        let titles: Vec<&str> = ci.entries.iter().map(|e| e.title.as_str()).collect();
        assert_eq!(titles, ["tests: failed"]);
        assert_eq!(
            ci.note.as_deref(),
            Some(
                "Some checks are hidden from the configured token, so this list is incomplete. The token can't read check runs."
            )
        );
    }

    #[tokio::test]
    async fn keeps_a_checks_link_only_when_it_is_https() {
        let mut a = done("a", "FAILURE");
        a.url = Some("javascript:alert(1)".into());
        let mut b = done("b", "FAILURE");
        b.url = Some("https://ci.example.com/b".into());
        let items = items(&FakeSource::new(pr(vec![a, b]))).await;
        let urls: Vec<Option<&str>> = ci(&items)
            .entries
            .iter()
            .map(|e| e.url.as_deref())
            .collect();
        assert_eq!(urls, [None, Some("https://ci.example.com/b")]);
    }

    #[tokio::test]
    async fn gives_each_of_two_same_named_checks_its_own_runs_annotations() {
        let mut source = FakeSource::new(pr(vec![
            with_run(done("build", "FAILURE"), 1),
            with_run(done("build", "FAILURE"), 2),
        ]));
        source.outputs = Box::new(|| Ok(Some(vec![output(1, "build", 1), output(2, "build", 1)])));
        source.annotations = Box::new(|id| Ok(vec![annotation(&format!("from run {id}"))]));
        let items = items(&source).await;
        let mut details: Vec<&str> = ci(&items)
            .entries
            .iter()
            .filter(|e| e.path.is_some())
            .map(|e| e.detail.as_str())
            .collect();
        details.sort();
        assert_eq!(details, ["from run 1", "from run 2"]);
    }

    #[tokio::test]
    async fn reads_a_failing_checks_annotations_before_passing_ones() {
        let passing: Vec<CheckRunOutput> = (1..=12)
            .map(|i| output(i, &format!("lint-{}", i - 1), 1))
            .collect();
        let mut checks: Vec<CheckItem> = passing
            .iter()
            .map(|o| with_run(done(&o.name, "SUCCESS"), o.id))
            .collect();
        checks.push(with_run(done("tests", "FAILURE"), 99));
        let mut all = passing.clone();
        all.push(output(99, "tests", 1));
        let mut source = FakeSource::new(pr(checks));
        source.outputs = Box::new(move || Ok(Some(all.clone())));
        source.annotations = Box::new(|id| Ok(vec![annotation(&format!("run {id}"))]));
        let items = items(&source).await;
        let asked = source.annotation_reads.lock().unwrap().clone();
        assert_eq!(asked.len(), 10);
        assert!(asked.contains(&99));
        // The three runs left unread are counted as not shown.
        assert_eq!(ci(&items).hidden_entries, 3);
    }

    #[tokio::test]
    async fn says_which_checks_annotations_couldnt_be_read_and_still_lists_the_rest() {
        let mut source =
            FakeSource::new(pr(vec![done("tests", "FAILURE"), done("lint", "SUCCESS")]));
        source.outputs = Box::new(|| Ok(Some(vec![output(1, "tests", 1), output(2, "lint", 1)])));
        source.annotations = Box::new(|id| {
            if id == 1 {
                Err(PrSourceError::Failed("socket hang up".into()))
            } else {
                Ok(vec![annotation("unused import")])
            }
        });
        let items = items(&source).await;
        let ci = ci(&items);
        assert_eq!(
            ci.note.as_deref(),
            Some("Couldn't read the annotations of tests.")
        );
        assert!(ci.entries.iter().any(|e| e.detail == "unused import"));
    }

    #[tokio::test]
    async fn counts_a_runs_annotations_past_the_one_page_read_as_not_shown() {
        let mut source = FakeSource::new(pr(vec![done("lint", "SUCCESS")]));
        source.outputs = Box::new(|| Ok(Some(vec![output(1, "lint", 75)])));
        source.annotations =
            Box::new(|_| Ok((0..50).map(|i| annotation(&format!("w{i}"))).collect()));
        let items = items(&source).await;
        assert_eq!(ci(&items).hidden_entries, 25);
    }

    #[tokio::test]
    async fn lists_only_the_ci_checks_not_every_check_the_pr_detail_carries() {
        // An Azure minimum-reviewers policy reads as rejected until someone approves.
        let mut source = FakeSource::new(pr(vec![
            done("Minimum reviewers", "FAILURE"),
            done("CI build", "SUCCESS"),
        ]));
        source.ci_checks = Some(vec![done("CI build", "SUCCESS")]);
        let items = items(&source).await;
        assert_eq!(ci(&items).summary, "All 1 passed");
    }

    #[tokio::test]
    async fn calls_a_pr_with_no_checks_muted_not_good() {
        let items = items(&FakeSource::new(pr(Vec::new()))).await;
        assert_eq!(ci(&items).summary, "No checks reported");
        assert_eq!(ci(&items).tone, EvidenceTone::Muted);
    }

    fn alert(severity: &str, rule: &str) -> ScanAlert {
        ScanAlert {
            tool: "CodeQL".into(),
            rule: rule.into(),
            severity: severity.into(),
            description: "Database query built from user-controlled sources".into(),
            path: Some("src/db.ts".into()),
            line: Some(10),
            message: "This query depends on a user-provided value.".into(),
            url: Some("https://github.com/o/r/security/code-scanning/1".into()),
        }
    }

    #[tokio::test]
    async fn lists_open_alerts_worst_first() {
        let mut source = FakeSource::new(pr(Vec::new()));
        source.alerts = Box::new(|| {
            Ok(Some(vec![
                alert("note", "js/unused"),
                alert("critical", "js/sql-injection"),
            ]))
        });
        let items = items(&source).await;
        let scanning = by_id(&items, EvidenceId::CodeScanning).unwrap();
        assert_eq!(scanning.summary, "2 open alerts");
        assert_eq!(scanning.tone, EvidenceTone::Bad);
        let severities: Vec<_> = scanning.entries.iter().map(|e| e.severity).collect();
        assert_eq!(severities, [EvidenceSeverity::High, EvidenceSeverity::Low]);
        let first = &scanning.entries[0];
        assert_eq!(first.source, "CodeQL");
        assert_eq!(first.path.as_deref(), Some("src/db.ts"));
        assert_eq!(first.line, Some(10));
    }

    #[tokio::test]
    async fn shows_the_worst_50_and_counts_the_rest() {
        let mut source = FakeSource::new(pr(Vec::new()));
        source.alerts = Box::new(|| {
            let mut all = vec![alert("high", "r")];
            all.extend((0..53).map(|_| alert("low", "r")));
            Ok(Some(all))
        });
        let items = items(&source).await;
        let scanning = by_id(&items, EvidenceId::CodeScanning).unwrap();
        assert_eq!(scanning.entries.len(), 50);
        assert_eq!(scanning.entries[0].severity, EvidenceSeverity::High);
        assert_eq!(scanning.hidden_entries, 4);
    }

    #[tokio::test]
    async fn tells_a_provider_without_alerts_apart_from_a_token_that_cant_read_them() {
        let mut none = FakeSource::new(pr(Vec::new()));
        none.alerts = Box::new(|| Ok(None));
        let items_none = items(&none).await;
        let scanning = by_id(&items_none, EvidenceId::CodeScanning).unwrap();
        assert_eq!(scanning.summary, "Not available");
        assert_eq!(
            scanning.note.as_deref(),
            Some("This provider has no code scanning alerts.")
        );

        let mut refused = FakeSource::new(pr(Vec::new()));
        refused.alerts = Box::new(|| {
            Err(
                EvidenceUnavailable("Code scanning isn't set up for this repository.".into())
                    .into(),
            )
        });
        let items_refused = items(&refused).await;
        assert_eq!(
            by_id(&items_refused, EvidenceId::CodeScanning)
                .unwrap()
                .note
                .as_deref(),
            Some("Code scanning isn't set up for this repository.")
        );

        let mut broken = FakeSource::new(pr(Vec::new()));
        broken.alerts = Box::new(|| Err(PrSourceError::Failed("socket hang up".into())));
        let items_broken = items(&broken).await;
        assert!(
            by_id(&items_broken, EvidenceId::CodeScanning)
                .unwrap()
                .note
                .as_deref()
                .unwrap()
                .contains("Couldn't read code scanning alerts")
        );
    }

    #[tokio::test]
    async fn groups_open_bot_comments_by_the_kind_of_bot_and_leaves_out_people_and_resolved_threads()
     {
        let source = FakeSource::new(PrDetail {
            review_threads: vec![
                thread(
                    vec![comment(
                        "semgrep-app",
                        "**Possible SQL injection** in `query`",
                        true,
                    )],
                    false,
                ),
                thread(
                    vec![comment("coderabbitai", "Consider a guard clause", true)],
                    true,
                ),
                thread(vec![comment("alice", "Why this?", false)], false),
            ],
            conversation: Some(vec![
                comment("codecov", "## Coverage: 81% (-2%) <!-- hidden -->", true),
                comment("copilot-pull-request-reviewer", "Reviewed 3 files", true),
            ]),
            ..pr(Vec::new())
        });
        let items = items(&source).await;
        let ids: Vec<EvidenceId> = items.iter().map(|i| i.id).collect();
        assert_eq!(
            ids,
            [
                EvidenceId::CiChecks,
                EvidenceId::CodeScanning,
                EvidenceId::SecurityBots,
                EvidenceId::CoverageBots,
                EvidenceId::OtherBots,
            ]
        );
        assert_eq!(
            by_id(&items, EvidenceId::SecurityBots).unwrap().entries,
            [EvidenceEntry {
                source: "semgrep-app".into(),
                title: "semgrep-app".into(),
                detail: "Possible SQL injection in query".into(),
                severity: EvidenceSeverity::Medium,
                path: Some("src/a.ts".into()),
                line: Some(4),
                url: None,
            }]
        );
        assert_eq!(
            by_id(&items, EvidenceId::CoverageBots).unwrap().entries[0].detail,
            "Coverage: 81% (-2%)"
        );
        let others: Vec<&str> = by_id(&items, EvidenceId::OtherBots)
            .unwrap()
            .entries
            .iter()
            .map(|e| e.source.as_str())
            .collect();
        assert_eq!(others, ["copilot-pull-request-reviewer"]);
    }

    #[tokio::test]
    async fn skips_a_comment_that_is_only_markup_and_keeps_a_link_only_when_it_is_https() {
        let mut renovate = comment("renovate", "Update deps", true);
        renovate.url = Some("javascript:alert(1)".into());
        let mut copilot = comment("copilot", "Looks fine", true);
        copilot.url = Some("https://github.com/o/r/pull/1#c".into());
        let source = FakeSource::new(PrDetail {
            conversation: Some(vec![
                comment("codecov", "<!-- report --> ![badge](https://x/b.svg)", true),
                renovate,
                copilot,
            ]),
            ..pr(Vec::new())
        });
        let items = items(&source).await;
        assert!(by_id(&items, EvidenceId::CoverageBots).is_none());
        let urls: Vec<Option<&str>> = by_id(&items, EvidenceId::OtherBots)
            .unwrap()
            .entries
            .iter()
            .map(|e| e.url.as_deref())
            .collect();
        assert_eq!(urls, [None, Some("https://github.com/o/r/pull/1#c")]);
    }

    #[test]
    fn knows_the_common_security_and_coverage_bots_by_name() {
        assert_eq!(
            bot_kind("github-advanced-security"),
            EvidenceId::SecurityBots
        );
        assert_eq!(bot_kind("Snyk-bot"), EvidenceId::SecurityBots);
        assert_eq!(bot_kind("coveralls"), EvidenceId::CoverageBots);
        assert_eq!(bot_kind("renovate"), EvidenceId::OtherBots);
    }

    #[test]
    fn plain_text_drops_markup_images_and_links_targets_and_caps_the_length() {
        assert_eq!(
            plain_text(
                "<details><summary>Report</summary>\n\n![badge](https://x/y.svg) See [the docs](https://d) for `fix`</details>",
                MAX_TEXT_CHARS
            ),
            "Report See the docs for fix"
        );
        assert_eq!(
            plain_text(&"x".repeat(500), 10),
            format!("{}…", "x".repeat(9))
        );
    }

    #[test]
    fn plain_text_stays_fast_on_text_built_to_make_the_cleanup_backtrack() {
        let hostile = [
            "[".repeat(60_000),
            "![".repeat(30_000),
            "[a](".repeat(15_000),
            "<!--".repeat(15_000),
        ];
        let started = Instant::now();
        for _ in 0..100 {
            for text in &hostile {
                plain_text(text, MAX_TEXT_CHARS);
            }
        }
        // Debug builds are slower than the sidecar's JIT, so the bound is
        // looser than its 500ms; a backtracking regex would take minutes.
        assert!(started.elapsed().as_millis() < 5_000);
    }

    #[test]
    fn plain_text_drops_control_zero_width_and_bidi_characters() {
        assert_eq!(
            plain_text("src/\u{202E}evil\u{200B}.ts\u{0007} ok", MAX_TEXT_CHARS),
            "src/ evil .ts ok"
        );
    }
}
