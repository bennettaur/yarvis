//! The parts of a PR's verification report the user picked, as one comment on
//! the PR. The client shows the exact text first and sends it back, and only
//! the user's click posts it: no agent tool reaches this.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use uuid::Uuid;
use yarvis_llm::error::redact_secrets;

use super::checklist::{ChecklistItem, VerificationChecklist, verification_checklist};
use super::drafts::{
    CommentError, DraftPoster, MAX_DRAFT_BODY_CHARS, collapse_whitespace, quote_unmentioned,
    unmention,
};
use super::kickoff::KickoffDeps;
use super::repo_commands::{CommandStatus, RepoCommandResult};
use super::service::{ReviewResult, ReviewWorkspaceError, get_review_pr};
use super::verification::report::{Report, is_folded, list};
use super::verification::{CHECK_SECTIONS, ReportSection};
use crate::AppState;
use crate::features::events::{EventType, NewEvent, emit_event};
use crate::features::pr::types::PrRef;
use crate::features::web::extract::strip_invisible;

/// A part of the report the user can tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CommentPart {
    Summary,
    Runs,
    Claims,
}

/// In the order the comment has them.
const PARTS: [CommentPart; 3] = [CommentPart::Summary, CommentPart::Runs, CommentPart::Claims];

impl CommentPart {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "summary" => Some(Self::Summary),
            "runs" => Some(Self::Runs),
            "claims" => Some(Self::Claims),
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Summary => "Summary",
            Self::Runs => "Verification runs",
            Self::Claims => "Claim ledger",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AvailablePart {
    pub part: CommentPart,
    pub label: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReportCommentPreview {
    /// The parts this report has.
    pub available: Vec<AvailablePart>,
    /// The comment exactly as it would post; empty until a part is picked.
    pub body: String,
    /// What to know before posting: the PR's newer commits, and tickets the
    /// comment may quote.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
    /// Why the comment can't be posted as it is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<&'static str>,
}

fn short(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}

/// A title on one line. Its backticks go, since an unmatched one would pair
/// with the next code span's and let a file name out of it.
fn title(text: &str) -> String {
    collapse_whitespace(text).replace('`', "'")
}

/// Inline code wrapped in more backticks than any run inside it, so a backtick
/// in a path or command can't close it.
fn code(text: &str) -> String {
    let value = collapse_whitespace(text);
    let longest = value.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let ticks = "`".repeat(longest + 1);
    let pad = if value.starts_with('`') || value.ends_with('`') {
        " "
    } else {
        ""
    };
    format!("{ticks}{pad}{value}{pad}{ticks}")
}

fn text<'a>(item: &'a Value, key: &str) -> &'a str {
    item.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// Every string in the report without invisible characters or secrets. Done
/// before any of it is quoted or cut up, which could hide a secret's shape.
fn cleaned(value: &Value) -> Value {
    match value {
        Value::String(s) => Value::String(redact_secrets(&strip_invisible(s).text)),
        Value::Array(items) => items.iter().map(cleaned).collect(),
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(key, value)| (key.clone(), cleaned(value)))
                .collect::<Map<_, _>>(),
        ),
        other => other.clone(),
    }
}

/// Breaks what the model's text could do to the rest of the comment or to
/// other people: mentions (Azure writes one as `@<id>`, and `&#64;` renders as
/// an `@`), HTML, which still works inside a quote and could hide or forge the
/// parts after it, link definitions, which apply to the whole comment, images
/// and links, which can load or disguise an address the PR's author chose, and
/// `#12`, which adds a note to that issue under the user's name.
fn defused(body: &str) -> String {
    let body = unmention(body)
        .replace("@<", "@\u{200b}<")
        .replace("](", "]\u{200b}(")
        .replace("]:", "]\u{200b}:");
    let mut out = String::with_capacity(body.len());
    let mut chars = body.chars().peekable();
    while let Some(c) = chars.next() {
        out.push(c);
        let opens = chars.peek().is_some_and(|next| match c {
            '<' => next.is_ascii_alphabetic() || matches!(next, '/' | '!' | '?'),
            '&' => next.is_ascii_alphabetic() || *next == '#',
            '#' => next.is_ascii_digit(),
            _ => false,
        });
        if opens {
            out.push('\u{200b}');
        }
    }
    out
}

/// The commit an item's result speaks for: the workspace's head when nothing it
/// read has changed since it ran.
fn commit_of(item: &ChecklistItem, head: &str) -> Option<String> {
    let run = item.result.as_ref()?;
    if run.current {
        Some(head.to_string())
    } else {
        run.head_sha.clone()
    }
}

fn place(item: &Value) -> String {
    let path = text(item, "path");
    if path.is_empty() {
        return String::new();
    }
    match item.get("line").and_then(Value::as_i64) {
        Some(line) => format!(" ({})", code(&format!("{path}:{line}"))),
        None => format!(" ({})", code(path)),
    }
}

/// A bullet with a bold title and, quoted under it, what the report says.
fn entry(heading: &str, suffix: &str, details: &[&str]) -> String {
    let mut out = format!("- **{}**{suffix}", title(heading));
    for detail in details.iter().filter(|d| !d.trim().is_empty()) {
        for line in quote_unmentioned(detail.trim()).lines() {
            out.push_str("\n  ");
            out.push_str(line);
        }
    }
    out
}

fn summary_section(report: &Value) -> Option<String> {
    let mut parts = Vec::new();
    let summary = text(report, "summary").trim();
    if !summary.is_empty() {
        parts.push(quote_unmentioned(summary));
    }
    let must_read: Vec<String> = list(report, "mustRead")
        .iter()
        .map(|m| {
            let lines = match (
                m.pointer("/lines/start").and_then(Value::as_i64),
                m.pointer("/lines/end").and_then(Value::as_i64),
            ) {
                (Some(start), Some(end)) if start != end => format!(":{start}-{end}"),
                (Some(start), _) => format!(":{start}"),
                _ => String::new(),
            };
            format!(
                "- {}: {}",
                code(&format!("{}{lines}", text(m, "path"))),
                title(text(m, "reason"))
            )
        })
        .collect();
    if !must_read.is_empty() {
        parts.push(format!("Must read:\n\n{}", must_read.join("\n")));
    }
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

/// How many of the PR's claims got no check, which the ledger counts even at 0.
fn claims_not_checked(claims: &Value) -> u64 {
    claims
        .get("claimsNotMatched")
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

/// The linked tickets the claims check read. Any of its text may quote one,
/// whatever source it names.
fn tickets_read(claims: &Value) -> Vec<&str> {
    list(claims, "tickets")
        .iter()
        .map(|t| text(t, "key"))
        .collect()
}

fn claims_section(report: &Value) -> Option<String> {
    let claims = report.get("claims")?;
    let mut parts = Vec::new();
    let items: Vec<String> = list(claims, "items")
        .iter()
        .map(|c| {
            let tag = match text(c, "support") {
                "" => text(c, "status").to_string(),
                support => format!("{}, {support}", text(c, "status")),
            };
            let proof = match c.get("proof") {
                Some(p) if p.get("current").and_then(Value::as_bool) == Some(true) => format!(
                    "Its test's run: {}. {}",
                    text(p, "outcome").replace('-', " "),
                    text(p, "reason")
                ),
                _ => String::new(),
            };
            entry(
                &format!("[{tag}] {}", text(c, "claim")),
                &format!(" (from {}){}", title(text(c, "source")), place(c)),
                &[text(c, "evidence"), &proof],
            )
        })
        .collect();
    if !items.is_empty() {
        parts.push(items.join("\n"));
    }
    let gaps: Vec<String> = list(claims, "gaps")
        .iter()
        .filter(|g| !is_folded(g))
        .map(|g| {
            let heading = format!("[{}] {}", text(g, "severity"), text(g, "title"));
            entry(&heading, &place(g), &[text(g, "detail")])
        })
        .collect();
    if !gaps.is_empty() {
        parts.push(format!("Unfinished work:\n\n{}", gaps.join("\n")));
    }
    let unclaimed: Vec<String> = list(claims, "unclaimed")
        .iter()
        .map(|u| {
            let minor = if u["minor"] == true { "[minor] " } else { "" };
            entry(&format!("{minor}{}", text(u, "behaviour")), &place(u), &[])
        })
        .collect();
    if !unclaimed.is_empty() {
        // With claims left unmatched, one of them may cover it.
        let heading = if claims_not_checked(claims) > 0 {
            "No listed claim covers this"
        } else {
            "Not in the description"
        };
        parts.push(format!("{heading}:\n\n{}", unclaimed.join("\n")));
    }
    let mut notes: Vec<String> = list(claims, "blindNotes")
        .iter()
        .filter_map(Value::as_str)
        .map(|note| format!("- {}", title(note)))
        .collect();
    // Its notes can name private tickets and repos.
    if !list(claims, "ticketNotes").is_empty() {
        notes.push("- Some linked tickets weren't read.".into());
    }
    if !notes.is_empty() {
        parts.push(format!("Not covered:\n\n{}", notes.join("\n")));
    }
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

/// A section's result in a few words.
fn outcome(report: &Value, item: &ChecklistItem) -> String {
    let answer = report.get(item.section.as_str()).unwrap_or(&Value::Null);
    let mut out = match item.section {
        ReportSection::Claims => {
            let claims = list(answer, "items");
            let verified = claims.iter().filter(|c| text(c, "status") == "verified");
            let mut out = match claims.len() {
                0 => "No claims".to_string(),
                total => format!("{} of {total} claims verified", verified.count()),
            };
            let unchecked = claims_not_checked(answer);
            if unchecked > 0 {
                out.push_str(&format!(", {unchecked} not checked"));
            }
            out
        }
        ReportSection::Risk => format!("Risk: {}", text(answer, "level")),
        section if CHECK_SECTIONS.contains(&section) => check_outcome(answer),
        _ => "Done".to_string(),
    };
    if item.result.as_ref().is_some_and(|r| r.incomplete.is_some()) {
        out.push_str(", covering only part of the change");
    }
    if item.result.as_ref().is_some_and(|r| r.story_outdated) {
        out.push_str(", for an older description");
    }
    out
}

fn check_outcome(check: &Value) -> String {
    if !text(check, "notNeeded").is_empty() {
        return "Not needed".into();
    }
    if text(check, "status") == "incomplete" {
        return "Incomplete".into();
    }
    let findings = list(check, "findings");
    let open: Vec<&Value> = findings.iter().filter(|f| !is_folded(f)).collect();
    let high = open
        .iter()
        .filter(|f| text(f, "severity") == "high")
        .count();
    let mut out = match open.len() {
        0 => "No open findings".to_string(),
        1 => "1 finding".to_string(),
        n => format!("{n} findings"),
    };
    if high > 0 {
        out.push_str(&format!(" ({high} high)"));
    }
    let set_aside = findings.len() - open.len();
    if set_aside > 0 {
        out.push_str(&format!(", {set_aside} set aside"));
    }
    out
}

/// Each check's newest result, then the commands Yarvis ran. Their output stays
/// out: the PR's code writes it.
fn runs_section(report: &Value, items: &[ChecklistItem], head: &str) -> Option<String> {
    let rows: Vec<String> = items
        .iter()
        .filter(|i| i.result.is_some())
        .map(|i| {
            let commit = commit_of(i, head).map_or("unknown".into(), |sha| code(short(&sha)));
            format!("| {} | {} | {commit} |", i.entry.label, outcome(report, i))
        })
        .collect();
    if rows.is_empty() {
        return None;
    }
    let mut out = format!(
        "| Check | Result | Commit |\n| --- | --- | --- |\n{}",
        rows.join("\n")
    );
    let commands: Vec<String> = report
        .pointer("/repoVerify/commands")
        .and_then(|c| Vec::<RepoCommandResult>::deserialize(c).ok())
        .unwrap_or_default()
        .iter()
        .map(command_line)
        .collect();
    if !commands.is_empty() {
        out.push_str("\n\nCommands run for Repo verification:\n\n");
        out.push_str(&commands.join("\n"));
    }
    Some(out)
}

fn command_line(command: &RepoCommandResult) -> String {
    let status = match command.status {
        CommandStatus::Passed => "passed",
        CommandStatus::Failed => "failed",
        CommandStatus::NotRun => "not run",
        CommandStatus::CouldntRun => "couldn't run",
    };
    let argv = code(&shown_argv(&command.argv));
    match command.reason.as_deref().filter(|r| !r.trim().is_empty()) {
        Some(reason) => format!("- {argv}: {status}. {}", title(reason)),
        None => format!("- {argv}: {status}"),
    }
}

/// A command without secrets. Redaction reads `--password=x`, but not a flag
/// and its value as separate arguments, so each pair is also tried joined.
fn shown_argv(argv: &[String]) -> String {
    let mut shown: Vec<&str> = Vec::with_capacity(argv.len());
    for (i, arg) in argv.iter().enumerate() {
        let flag = i.checked_sub(1).map(|i| &argv[i]);
        let is_secret = flag.filter(|f| f.starts_with('-')).is_some_and(|flag| {
            let joined = format!("{flag}={arg}");
            redact_secrets(&joined) != joined
        });
        shown.push(if is_secret {
            "[redacted]"
        } else {
            arg.as_str()
        });
    }
    redact_secrets(&shown.join(" "))
}

/// A part's text, with the commits its results speak for.
struct Section {
    part: CommentPart,
    text: String,
    commits: BTreeSet<String>,
    /// What its result doesn't cover, beyond the commit.
    caveats: Vec<&'static str>,
}

fn caveats(section: ReportSection, items: &[ChecklistItem]) -> Vec<&'static str> {
    let run = items
        .iter()
        .find(|i| i.section == section)
        .and_then(|i| i.result.as_ref());
    let Some(run) = run else {
        return Vec::new();
    };
    [
        (
            run.story_outdated,
            "This was checked against an older description of the pull request.",
        ),
        (
            run.incomplete.is_some(),
            "This covers only part of the change.",
        ),
    ]
    .into_iter()
    .filter_map(|(applies, caveat)| applies.then_some(caveat))
    .collect()
}

fn sections(report: &Report, items: &[ChecklistItem], head: &str) -> Vec<Section> {
    let report = cleaned(&Value::Object(report.clone()));
    // `None` is every section.
    let commits = |of: Option<ReportSection>| {
        items
            .iter()
            .filter(|i| of.is_none_or(|section| i.section == section))
            .filter_map(|i| commit_of(i, head))
            .collect()
    };
    PARTS
        .into_iter()
        .filter_map(|part| {
            let (text, of) = match part {
                CommentPart::Summary => (summary_section(&report)?, Some(ReportSection::Summary)),
                CommentPart::Runs => (runs_section(&report, items, head)?, None),
                CommentPart::Claims => (claims_section(&report)?, Some(ReportSection::Claims)),
            };
            Some(Section {
                part,
                text,
                commits: commits(of),
                // The runs say theirs on each row.
                caveats: of.map_or_else(Vec::new, |section| caveats(section, items)),
            })
        })
        .collect()
}

/// The comment with the picked sections. It opens with where it came from and
/// which commit it covers, so nothing in the model's text comes before that.
fn comment_body(picked: &[&Section], pr_head: Option<&str>, workspace_head: &str) -> String {
    let newest = pr_head.unwrap_or(workspace_head);
    let labels: Vec<String> = picked
        .iter()
        .map(|s| s.part.label().to_lowercase())
        .collect();
    let commits: BTreeSet<&String> = picked.iter().flat_map(|s| &s.commits).collect();
    let several = commits.len() > 1;
    let mut intro = match commits.first() {
        None => "The commit it covers wasn't recorded.".to_string(),
        Some(_) if several => "Its parts cover different commits, named with each.".to_string(),
        Some(sha) => format!("It covers commit {}.", code(short(sha))),
    };
    if commits.iter().any(|sha| *sha != newest) {
        let shown_head = code(short(newest));
        intro.push_str(&if several {
            format!(" The pull request's head is now {shown_head}, and results from other commits don't cover what changed since.")
        } else {
            format!(" The pull request has changed since: its head is now {shown_head}, which this doesn't cover.")
        });
    }
    // In the text, so a head that can't be read on posting isn't what was shown.
    if pr_head.is_none() {
        intro.push_str(" It couldn't be checked against newer commits.");
    }
    let mut out = vec![format!(
        "**Checked with Yarvis** (verification report: {})\n\n{intro} AI wrote it from the pull request's code, so check it before relying on it.",
        labels.join(", ")
    )];
    for section in picked {
        let at = match section.commits.first() {
            // The runs name a commit on each row.
            Some(sha) if several && section.part != CommentPart::Runs => {
                format!(" (commit {})", code(short(sha)))
            }
            _ => String::new(),
        };
        out.push(format!("### {}{at}", section.part.label()));
        out.extend(section.caveats.iter().map(|c| c.to_string()));
        out.push(section.text.clone());
    }
    defused(&out.join("\n\n"))
}

fn preview(
    checklist: &VerificationChecklist,
    parts: &[CommentPart],
    pr_head: Option<&str>,
) -> ReviewResult<ReportCommentPreview> {
    let Some(head) = checklist.head_sha.as_deref() else {
        return Err(ReviewWorkspaceError::conflict(
            "The pull request is still being fetched.",
        ));
    };
    let sections = match &checklist.report {
        Some(report) => sections(report, &checklist.items, head),
        None => Vec::new(),
    };
    let picked: Vec<&Section> = sections
        .iter()
        .filter(|s| parts.contains(&s.part))
        .collect();
    let body = if picked.is_empty() {
        String::new()
    } else {
        comment_body(&picked, pr_head, head)
    };
    let moved_on = match pr_head {
        None => Some("Couldn't check whether the PR has newer commits.".to_string()),
        Some(pr_head) if pr_head != head => Some(format!(
            "The PR has changed since this workspace fetched it: its head is now {}. \
             Refresh it and run the checks again to cover that, or post this as it is.",
            short(pr_head)
        )),
        Some(_) => None,
    };
    let claims = checklist.report.as_ref().and_then(|r| r.get("claims"));
    let tickets = claims
        .filter(|_| picked.iter().any(|s| s.part == CommentPart::Claims))
        .map(tickets_read)
        .filter(|tickets| !tickets.is_empty())
        .map(|tickets| {
            format!(
                "The claim ledger may quote tickets that the PR's readers can't see: {}.",
                tickets.join(", ")
            )
        });
    let notice: Vec<String> = [moved_on, tickets].into_iter().flatten().collect();
    Ok(ReportCommentPreview {
        available: sections
            .iter()
            .map(|s| AvailablePart {
                part: s.part,
                label: s.part.label(),
            })
            .collect(),
        problem: (body.chars().count() > MAX_DRAFT_BODY_CHARS)
            .then_some("This is too long for one comment. Leave a part out."),
        body,
        notice: (!notice.is_empty()).then(|| notice.join(" ")),
    })
}

/// The comment the picked parts make, and the PR it is for.
async fn build_preview(
    state: &AppState,
    workspace_id: Uuid,
    pr_id: Uuid,
    deps: &KickoffDeps,
    parts: &[CommentPart],
) -> ReviewResult<(PrRef, ReportCommentPreview)> {
    let pr = get_review_pr(state.db.pool()?, workspace_id, pr_id).await?;
    let checklist = verification_checklist(
        state,
        workspace_id,
        pr_id,
        deps.review.as_ref(),
        deps.verification.as_ref(),
        |_| false,
    )
    .await?;
    let pr_head = match deps.review.mark_provider(&pr.pr_ref).await {
        Some(provider) => provider.head_sha(&pr.pr_ref).await.unwrap_or_else(|e| {
            tracing::warn!(
                "[verification] could not read the PR's head: {}",
                redact_secrets(&e)
            );
            None
        }),
        None => None,
    };
    let preview = preview(&checklist, parts, pr_head.as_deref())?;
    Ok((pr.pr_ref, preview))
}

pub async fn preview_report_comment(
    state: &AppState,
    workspace_id: Uuid,
    pr_id: Uuid,
    deps: &KickoffDeps,
    parts: &[CommentPart],
) -> ReviewResult<ReportCommentPreview> {
    Ok(build_preview(state, workspace_id, pr_id, deps, parts)
        .await?
        .1)
}

#[derive(Debug, Clone, Deserialize)]
pub struct PostReportComment {
    pub parts: Vec<CommentPart>,
    /// The preview's `body`, as the user saw it.
    pub shown: String,
}

/// Posts the comment, if it is still the one `shown`: a check that finished or
/// a push meanwhile changes it. The inner error is the provider's.
pub async fn post_report_comment(
    state: &AppState,
    workspace_id: Uuid,
    pr_id: Uuid,
    deps: &KickoffDeps,
    poster: &dyn DraftPoster,
    request: &PostReportComment,
) -> ReviewResult<Result<(), CommentError>> {
    let (pr_ref, preview) = build_preview(state, workspace_id, pr_id, deps, &request.parts).await?;
    if preview.body.is_empty() {
        return Err(ReviewWorkspaceError::bad_request(
            "Pick a part of the report to post.",
        ));
    }
    if preview.body != request.shown {
        return Err(ReviewWorkspaceError::conflict(
            "The report or the PR changed since this was shown, so nothing was posted. \
             Check the new text, then post again.",
        ));
    }
    if let Some(problem) = preview.problem {
        return Err(ReviewWorkspaceError::bad_request(problem));
    }
    if let Err(e) = poster.comment(&pr_ref, &preview.body).await {
        return Ok(Err(match e {
            CommentError::NotPosted(e) => CommentError::NotPosted(redact_secrets(&e)),
            CommentError::MayBePosted(e) => CommentError::MayBePosted(redact_secrets(&e)),
        }));
    }
    let source = match pr_ref {
        PrRef::Github { .. } => "github",
        PrRef::Azure { .. } => "azure",
    };
    emit_event(
        state.db.pool()?,
        NewEvent {
            source: Some(source),
            payload: Some(json!({ "ref": pr_ref.key() })),
            ..NewEvent::new(EventType::PrCommented)
        },
    )
    .await;
    Ok(Ok(()))
}
