//! Review comments Yarvis proposes, as rows in `review_drafts` keyed by PR.
//! A source adds drafts only through [`sync_review_drafts`], and only
//! [`post_accepted_drafts`], from the reviewer's click, sends anything.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, LazyLock};

use async_trait::async_trait;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_db::Timestamp;
use yarvis_forge::azure::{
    AzureDevOpsClient, AzureRef, ClientError, is_allowed_azure_org_url, org_from_org_url,
};
use yarvis_forge::github::{CommentReview, GithubClient, ReviewLineComment, review_external_id};

use super::checklist::{checklist_entry, report_at_head};
use super::review_marks::mark_reviewed;
use super::service::{
    ReviewDeps, ReviewResult, ReviewWorkspaceError, ReviewWorkspacePr, get_review_pr, review_diff,
};
use super::verification::report::{is_folded, is_unmet_claim};
use super::verification::{CHECK_SECTIONS, ReportSection};
use crate::AppState;
use crate::features::azure::azure_credentials;
use crate::features::events::{EventType, NewEvent, emit_event};
use crate::features::github::github_client;
use crate::features::pr::review_marks::{
    ReviewMarkSource, SeenCommits, azure_ref, seen_mark_input,
};
use crate::features::pr::types::{NewComment, PrRef};

/// The source of drafts made from the verification report's findings.
pub const VERIFICATION_DRAFT_SOURCE: &str = "verification";

/// GitHub's own cap on a comment body, and on a review's.
pub const MAX_DRAFT_BODY_CHARS: usize = 65_536;

/// One comment a source proposes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftInput {
    /// The same problem's key on every run of the source, so a run on another
    /// head updates its draft instead of adding a second. Leave the line out
    /// of it: lines move when commits are pushed.
    pub source_key: String,
    /// Where in the source it came from, shown beside the draft.
    pub label: String,
    pub path: String,
    pub line: i32,
    pub title: String,
    /// The comment as it would post. Model-written text must already be made
    /// safe to post.
    pub body: String,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct ReviewDraft {
    pub id: Uuid,
    pub ref_key: String,
    pub source: String,
    pub source_key: String,
    pub label: String,
    pub path: String,
    pub line: i32,
    pub head_sha: String,
    pub title: String,
    pub body: String,
    pub edited_body: Option<String>,
    /// `open`, `accepted`, `dropped` or `posted`.
    pub status: String,
    /// `accepted`, `edited` or `dropped`.
    pub outcome: Option<String>,
    /// Whether the reviewer ever accepted it, which stays when new code reopens it.
    #[serde(skip)]
    pub agreed: bool,
    pub stale: bool,
    pub posted_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

const OPEN: &str = "open";
const ACCEPTED: &str = "accepted";

/// Replaces one source's drafts on a PR with what it reports at `head_sha`,
/// and is how any source adds drafts. A draft still reported moves to its new
/// line and text, and an accepted one whose text or line changed goes back to
/// undecided, since the reviewer never saw it that way. One the reviewer
/// dropped or posted is left alone, so it isn't offered again. A draft no
/// longer reported is deleted while untouched, and marked stale once the
/// reviewer edited or accepted it, so their work isn't lost, nor what they agreed with.
pub async fn sync_review_drafts(
    state: &AppState,
    ref_key: &str,
    source: &str,
    head_sha: &str,
    drafts: Vec<DraftInput>,
) -> ReviewResult<()> {
    let db = state.db.pool()?;
    let _guard = state.review_workspaces.draft_lock.lock(ref_key).await;
    sync_locked(db, ref_key, source, head_sha, drafts).await
}

async fn sync_locked(
    db: &PgPool,
    ref_key: &str,
    source: &str,
    head_sha: &str,
    drafts: Vec<DraftInput>,
) -> ReviewResult<()> {
    let mut wanted: HashMap<String, DraftInput> = HashMap::new();
    let mut order = Vec::new();
    for draft in drafts {
        if !wanted.contains_key(&draft.source_key) {
            order.push(draft.source_key.clone());
        }
        wanted.insert(draft.source_key.clone(), draft);
    }
    let mut tx = db.begin().await?;
    let existing: Vec<ReviewDraft> =
        sqlx::query_as("SELECT * FROM review_drafts WHERE ref_key = $1 AND source = $2")
            .bind(ref_key)
            .bind(source)
            .fetch_all(&mut *tx)
            .await?;
    for row in existing {
        let draft = wanted.remove(&row.source_key);
        if row.status != OPEN && row.status != ACCEPTED {
            continue;
        }
        match draft {
            Some(draft) => {
                let moved = row.path != draft.path
                    || row.line != draft.line
                    || row.head_sha != head_sha
                    || row.body != draft.body;
                if !moved && !row.stale && row.label == draft.label && row.title == draft.title {
                    continue;
                }
                let reopen = moved && row.status == ACCEPTED;
                sqlx::query(
                    "UPDATE review_drafts SET label = $2, path = $3, line = $4, title = $5, \
                       body = $6, head_sha = $7, stale = false, \
                       status = CASE WHEN $8 THEN 'open' ELSE status END, \
                       outcome = CASE WHEN $8 THEN NULL ELSE outcome END, \
                       updated_at = now() \
                     WHERE id = $1 AND status IN ('open', 'accepted')",
                )
                .bind(row.id)
                .bind(&draft.label)
                .bind(&draft.path)
                .bind(draft.line)
                .bind(&draft.title)
                .bind(&draft.body)
                .bind(head_sha)
                .bind(reopen)
                .execute(&mut *tx)
                .await?;
            }
            None if row.status == OPEN && row.edited_body.is_none() && !row.agreed => {
                sqlx::query(
                    "DELETE FROM review_drafts \
                     WHERE id = $1 AND status = 'open' AND edited_body IS NULL AND NOT agreed",
                )
                .bind(row.id)
                .execute(&mut *tx)
                .await?;
            }
            None if !row.stale => {
                sqlx::query(
                    "UPDATE review_drafts SET stale = true, updated_at = now() \
                     WHERE id = $1 AND status IN ('open', 'accepted')",
                )
                .bind(row.id)
                .execute(&mut *tx)
                .await?;
            }
            None => {}
        }
    }
    for key in order {
        let Some(d) = wanted.remove(&key) else {
            continue;
        };
        // DO NOTHING: a second app instance's sync inserted it first.
        sqlx::query(
            "INSERT INTO review_drafts \
               (ref_key, source, source_key, label, path, line, head_sha, title, body) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) ON CONFLICT DO NOTHING",
        )
        .bind(ref_key)
        .bind(source)
        .bind(&d.source_key)
        .bind(&d.label)
        .bind(&d.path)
        .bind(d.line)
        .bind(head_sha)
        .bind(&d.title)
        .bind(&d.body)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// What the reviewer accepted from a PR's verification drafts, posted or not.
pub async fn agreed_drafts(db: &PgPool, ref_key: &str) -> sqlx::Result<Vec<Value>> {
    let rows: Vec<(String, String, String, i32)> = sqlx::query_as(
        "SELECT source_key, title, path, line FROM review_drafts \
         WHERE ref_key = $1 AND source = $2 AND agreed",
    )
    .bind(ref_key)
    .bind(VERIFICATION_DRAFT_SOURCE)
    .fetch_all(db)
    .await?;
    let agreed = rows
        .into_iter()
        .filter(|(key, ..)| drafted_from(key).is_some())
        .map(|(_, title, path, line)| json!({ "title": title, "path": path, "line": line }));
    Ok(agreed.collect())
}

/// The section whose problem a draft was made from. `None` for a must-read
/// flag or a claim, which aren't findings.
pub fn drafted_from(source_key: &str) -> Option<String> {
    match source_key.split(':').next()? {
        "flag" | "claim" => None,
        "gap" => Some("claims".into()),
        section => Some(section.into()),
    }
}

/// Mentions as plain text: a zero-width space after the `@` keeps GitHub from
/// notifying anyone, or a bot from reading a command addressed to it.
pub(super) fn unmention(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        out.push(c);
        if c == '@'
            && chars
                .peek()
                .is_some_and(|n| n.is_ascii_alphanumeric() || *n == '_' || *n == '-')
        {
            out.push('\u{200b}');
        }
    }
    out
}

/// Every line break as `\n`, so quoting each line leaves none that starts
/// unquoted.
fn one_kind_of_break(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace(['\r', '\u{2028}', '\u{2029}', '\u{0085}'], "\n")
}

pub(super) fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Text as a Markdown quote that can't mention anyone, for a comment posted
/// under the user's account.
pub(crate) fn quote_unmentioned(text: &str) -> String {
    one_kind_of_break(&unmention(text))
        .split('\n')
        .map(|line| format!("> {line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// What marks a comment as a finding of the report.
pub const REPORT_COMMENT_MARK: &str = "(verification report: ";

/// A finding as a comment: its title, then what the report said, quoted, and
/// marked as coming from the report. The same format as the frontend's
/// `findingCommentBody`. The text is model-written from the PR's code, so
/// mentions are broken and the title is kept to one line: posted under the
/// reviewer's account, a `/approve` line or an `@bot` would carry their
/// authority.
pub fn draft_comment_body(
    title: &str,
    detail: Option<&str>,
    severity: Option<&str>,
    label: &str,
) -> String {
    let tag = match severity.filter(|s| !s.is_empty()) {
        Some(severity) => format!("{label}, {severity}"),
        None => label.to_string(),
    };
    let head = format!(
        "**{}** {REPORT_COMMENT_MARK}{tag})",
        collapse_whitespace(&unmention(title))
    );
    let Some(detail) = detail.filter(|d| !d.trim().is_empty()) else {
        return head;
    };
    format!("{head}\n\n{}", quote_unmentioned(detail))
}

const FLAG_LABEL: &str = "Looks off";
const GAP_LABEL: &str = "Unfinished work";

/// What the report calls a list named in a finding's `alsoIn`.
fn finding_list_label(key: &str) -> Option<&'static str> {
    match key {
        "gaps" => Some(GAP_LABEL),
        "concerns" => Some(checklist_entry(ReportSection::Risk).label),
        _ => ReportSection::parse(key).map(|s| checklist_entry(s).label),
    }
}

fn title_key(title: &str) -> String {
    collapse_whitespace(&title.to_lowercase())
}

/// One item of the report that may cite a line.
struct Cited<'a> {
    path: Option<&'a str>,
    line: Option<i64>,
    title: &'a str,
    detail: Option<&'a str>,
    /// What would fix it, for a finding or gap that keeps it apart from `detail`.
    fix: Option<&'a str>,
    severity: Option<&'a str>,
    /// The other sections that reported the same problem.
    also_in: Vec<&'static str>,
}

impl<'a> Cited<'a> {
    /// A finding, concern or gap: `{path, line, title, detail, severity, alsoIn}`.
    fn finding(item: &'a Value) -> Self {
        Self {
            path: item["path"].as_str(),
            line: item["line"].as_i64(),
            title: item["title"].as_str().unwrap_or_default(),
            detail: item["detail"].as_str(),
            fix: item["fix"].as_str().filter(|f| !f.is_empty()),
            severity: item["severity"].as_str(),
            also_in: items(item, "alsoIn")
                .iter()
                .filter_map(|k| k.as_str().and_then(finding_list_label))
                .collect(),
        }
    }
}

fn items<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// The items neither the second opinion's disproof nor the reviewer's rejection folded.
fn in_view<'a>(value: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    items(value, key).iter().filter(|item| !is_folded(item))
}

/// A draft for each must-read flag, risk concern, unmet claim, unfinished
/// piece of work and check finding in `report` that cites a line. The same
/// set the diff's report strip lists. A claim a finding already covers
/// (`coveredBy`) gets none, and a finding other sections also reported names
/// them in its label, so one problem is one draft. A folded one gets none.
pub fn verification_drafts(report: &Map<String, Value>) -> Vec<DraftInput> {
    let mut drafts = Vec::new();
    let mut add = |kind: &str, item: Cited, label: &str| {
        let (Some(path), Some(line)) = (item.path.filter(|p| !p.is_empty()), item.line) else {
            return;
        };
        let Ok(line) = i32::try_from(line) else {
            return;
        };
        if line == 0 {
            return;
        }
        // Only the label shown to the reviewer lists the other sections; the
        // comment that posts names just the one it is kept under.
        let shown = if item.also_in.is_empty() {
            label.to_string()
        } else {
            format!("{label} (also {})", item.also_in.join(", "))
        };
        let detail = match (item.detail, item.fix) {
            (detail, None) => detail.map(str::to_string),
            (detail, Some(fix)) => Some(
                format!("{}\n\nSuggested fix: {fix}", detail.unwrap_or_default())
                    .trim_start()
                    .to_string(),
            ),
        };
        drafts.push(DraftInput {
            source_key: format!("{kind}:{path}:{}", title_key(item.title)),
            label: shown,
            path: path.to_string(),
            line,
            title: item.title.to_string(),
            body: draft_comment_body(item.title, detail.as_deref(), item.severity, label),
        });
    };
    let report = Value::Object(report.clone());
    for must_read in items(&report, "mustRead") {
        for flag in items(must_read, "flags") {
            add(
                "flag",
                Cited {
                    path: must_read["path"].as_str(),
                    line: flag["line"].as_i64(),
                    title: flag["note"].as_str().unwrap_or_default(),
                    detail: None,
                    fix: None,
                    severity: None,
                    also_in: Vec::new(),
                },
                FLAG_LABEL,
            );
        }
    }
    let risk_label = checklist_entry(ReportSection::Risk).label;
    for concern in in_view(&report["risk"], "concerns") {
        // Older reports have a concern's fix and drafts made without it, which
        // putting it in the comment would reopen. No older finding has one.
        let concern = Cited {
            fix: None,
            ..Cited::finding(concern)
        };
        add("risk", concern, risk_label);
    }
    for claim in items(&report["claims"], "items") {
        let status = claim["status"].as_str().unwrap_or_default();
        let covered = claim.get("coveredBy").is_some_and(|c| !c.is_null());
        if is_unmet_claim(status) && !covered {
            add(
                "claim",
                Cited {
                    path: claim["path"].as_str(),
                    line: claim["line"].as_i64(),
                    title: claim["claim"].as_str().unwrap_or_default(),
                    detail: claim["evidence"].as_str(),
                    fix: None,
                    severity: None,
                    also_in: Vec::new(),
                },
                &format!("Claim {status}"),
            );
        }
    }
    for gap in in_view(&report["claims"], "gaps") {
        add("gap", Cited::finding(gap), GAP_LABEL);
    }
    for section in CHECK_SECTIONS {
        let key = section.as_str();
        let label = checklist_entry(section).label;
        for finding in in_view(&report[key], "findings") {
            add(key, Cited::finding(finding), label);
        }
    }
    // Two items can share a title on one file; the first keeps the key.
    let mut seen = HashSet::new();
    drafts.retain(|d| seen.insert(d.source_key.clone()));
    drafts
}

/// Brings the verification drafts in line with the report at the PR's head.
/// Until a section answers at a new head, its drafts count as no longer
/// reported: their lines were for other code.
pub async fn sync_verification_drafts(
    state: &AppState,
    pr: &ReviewWorkspacePr,
) -> ReviewResult<()> {
    let Some(head_sha) = &pr.head_sha else {
        return Ok(());
    };
    let report = report_at_head(state.db.pool()?, pr).await?;
    sync_review_drafts(
        state,
        &pr.ref_key,
        VERIFICATION_DRAFT_SOURCE,
        head_sha,
        report.as_ref().map(verification_drafts).unwrap_or_default(),
    )
    .await
}

/// A PR's drafts, by file and line.
pub async fn list_review_drafts(db: &PgPool, ref_key: &str) -> sqlx::Result<Vec<ReviewDraft>> {
    sqlx::query_as("SELECT * FROM review_drafts WHERE ref_key = $1 ORDER BY path, line, created_at")
        .bind(ref_key)
        .fetch_all(db)
        .await
}

/// A draft as the page showed it. A push or a verification that finished
/// meanwhile can have moved the draft or reworded it, and its id stays the same.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShownDraft {
    pub id: Uuid,
    pub path: String,
    pub line: i32,
    pub head_sha: String,
    /// The text it would post with.
    pub text: String,
}

impl ShownDraft {
    fn of(row: &ReviewDraft) -> Self {
        Self {
            id: row.id,
            path: row.path.clone(),
            line: row.line,
            head_sha: row.head_sha.clone(),
            text: row.edited_body.clone().unwrap_or_else(|| row.body.clone()),
        }
    }
}

/// Whether the drafts about to post are the ones shown, in any order.
fn posts_as_shown(shown: &[ShownDraft], accepted: &[ReviewDraft]) -> bool {
    let current: BTreeSet<ShownDraft> = accepted.iter().map(ShownDraft::of).collect();
    shown.iter().cloned().collect::<BTreeSet<_>>() == current
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "action", rename_all = "lowercase")]
pub enum DraftAction {
    Accept {
        #[serde(default)]
        body: Option<String>,
        /// `None` from a client that doesn't say what it showed, which accepts
        /// the draft as it is now.
        #[serde(default)]
        shown: Option<ShownDraft>,
    },
    Drop,
    Reopen,
}

/// Records the reviewer's answer to a draft. Accepting with text that differs
/// from the proposal counts as an edit. A posted draft can't change, a stale
/// one can only be dropped (its line may point at other code now), only an
/// accepted one can be reopened, and an accept is refused when the draft
/// changed since it was shown.
pub async fn answer_review_draft(
    state: &AppState,
    ref_key: &str,
    draft_id: Uuid,
    answer: DraftAction,
) -> ReviewResult<ReviewDraft> {
    let db = state.db.pool()?;
    let _guard = state.review_workspaces.draft_lock.lock(ref_key).await;
    let row: ReviewDraft =
        sqlx::query_as("SELECT * FROM review_drafts WHERE id = $1 AND ref_key = $2")
            .bind(draft_id)
            .bind(ref_key)
            .fetch_optional(db)
            .await?
            .ok_or_else(|| ReviewWorkspaceError::not_found("draft not found"))?;
    if row.status == "posted" {
        return Err(ReviewWorkspaceError::conflict(
            "This draft was already posted.",
        ));
    }
    if row.stale && !matches!(answer, DraftAction::Drop) {
        return Err(ReviewWorkspaceError::conflict(
            "The latest verification no longer reports this finding, so its draft can only be dropped.",
        ));
    }
    let (status, outcome, edited_body) = match answer {
        DraftAction::Accept { body, shown } => {
            // Even with the reviewer's own text: a rewording they haven't seen may
            // change what they want to say.
            if shown.is_some_and(|shown| shown != ShownDraft::of(&row)) {
                return Err(ReviewWorkspaceError::conflict(
                    "This draft changed since it was shown, so it wasn't accepted. Read it again.",
                ));
            }
            let text = body
                .filter(|b| !b.trim().is_empty())
                .or_else(|| row.edited_body.clone())
                .unwrap_or_else(|| row.body.clone());
            let edited = text.trim() != row.body.trim();
            (
                ACCEPTED,
                Some(if edited { "edited" } else { "accepted" }),
                Some(edited.then_some(text)),
            )
        }
        DraftAction::Drop => ("dropped", Some("dropped"), None),
        DraftAction::Reopen => {
            if row.status != ACCEPTED {
                return Err(ReviewWorkspaceError::conflict(
                    "Only an accepted draft can be reopened.",
                ));
            }
            (OPEN, None, None)
        }
    };
    // `edited_body` is only written by an accept; `$5` says whether to.
    sqlx::query_as(
        "UPDATE review_drafts SET status = $2, outcome = $3, agreed = $2 = 'accepted', \
           edited_body = CASE WHEN $5 THEN $4 ELSE edited_body END, updated_at = now() \
         WHERE id = $1 AND status IN ('open', 'accepted') RETURNING *",
    )
    .bind(row.id)
    .bind(status)
    .bind(outcome)
    .bind(edited_body.clone().flatten())
    .bind(edited_body.is_some())
    .fetch_optional(db)
    .await?
    .ok_or_else(|| ReviewWorkspaceError::not_found("draft not found"))
}

/// One accepted draft, as it goes to the provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutgoingDraft {
    pub id: Uuid,
    pub path: String,
    pub line: i32,
    pub body: String,
    /// False when the line is outside the diff, where GitHub takes no line
    /// comment.
    pub in_diff: bool,
}

#[derive(Debug, Clone, Default)]
pub struct DraftPostResult {
    /// Drafts that reached the provider, even when a later one failed.
    pub posted: Vec<Uuid>,
    pub error: Option<String>,
    /// GitHub's review id, to match against the review sync.
    pub review_node_id: Option<String>,
}

/// What [`DraftPoster::post`] sends.
#[derive(Debug, Clone)]
pub struct OutgoingReview {
    pub head_sha: String,
    pub summary: String,
    pub drafts: Vec<OutgoingDraft>,
}

/// Sends accepted drafts, or a comment on the PR as a whole, to the PR's
/// provider. Replaced in tests.
#[async_trait]
pub trait DraftPoster: Send + Sync {
    async fn post(&self, pr_ref: &PrRef, review: OutgoingReview) -> DraftPostResult;
    async fn comment(&self, pr_ref: &PrRef, body: &str) -> Result<(), CommentError>;
}

/// Why a comment failed. When the provider's answer was lost or a failure of
/// its own, the comment may be up all the same, and a retry would double it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommentError {
    NotPosted(String),
    MayBePosted(String),
}

impl From<yarvis_forge::github::ClientError> for CommentError {
    fn from(e: yarvis_forge::github::ClientError) -> Self {
        use yarvis_forge::github::ClientError::{Github, InvalidInput, Other};
        let message = e.to_string();
        match e {
            InvalidInput(_) => Self::NotPosted(message),
            Github(e) if e.status < 500 => Self::NotPosted(message),
            Github(_) | Other(_) => Self::MayBePosted(message),
        }
    }
}

impl From<ClientError> for CommentError {
    fn from(e: ClientError) -> Self {
        let message = e.to_string();
        match e {
            ClientError::BaseUrl(_) | ClientError::Refused(_) => Self::NotPosted(message),
            ClientError::Status { status, .. } if status < 500 => Self::NotPosted(message),
            _ => Self::MayBePosted(message),
        }
    }
}

/// A test's poster, else the providers.
pub fn draft_poster(state: &AppState) -> Arc<dyn DraftPoster> {
    match &state.review_workspaces.draft_poster {
        Some(poster) => poster.clone(),
        None => Arc::new(DefaultDraftPoster {
            state: state.clone(),
        }),
    }
}

static HUNK_HEADER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^@@ -\d+(?:,\d+)? \+(\d+)(?:,\d+)? @@").expect("hunk header pattern")
});

/// The lines of the new file a patch shows, added or unchanged: the lines
/// GitHub takes a comment on.
pub fn right_lines_in_patch(patch: &str) -> BTreeSet<i32> {
    let mut lines = BTreeSet::new();
    let mut next = 0;
    let mut in_hunk = false;
    for text in patch.split('\n') {
        if let Some(hunk) = HUNK_HEADER.captures(text) {
            next = hunk[1].parse().unwrap_or(0);
            in_hunk = true;
            continue;
        }
        if !in_hunk {
            continue;
        }
        if text.starts_with('+') || text.starts_with(' ') {
            lines.insert(next);
            next += 1;
        } else if !text.starts_with('-') && !text.starts_with('\\') {
            in_hunk = false;
        }
    }
    lines
}

/// Accepted drafts as they go out. `lines_by_path` is each file's diff lines
/// on GitHub, or `None` on a provider that takes a comment on any line.
pub fn outgoing_drafts(
    accepted: &[ReviewDraft],
    lines_by_path: Option<&HashMap<String, BTreeSet<i32>>>,
) -> Vec<OutgoingDraft> {
    accepted
        .iter()
        .map(|d| OutgoingDraft {
            id: d.id,
            path: d.path.clone(),
            line: d.line,
            body: d.edited_body.clone().unwrap_or_else(|| d.body.clone()),
            in_diff: lines_by_path
                .is_none_or(|lines| lines.get(&d.path).is_some_and(|set| set.contains(&d.line))),
        })
        .collect()
}

/// A path as text in markdown: on one line, without the backticks that would
/// end its code span, and with mentions broken. A PR's author names its
/// files.
fn path_text(path: &str) -> String {
    let plain: String = path
        .chars()
        .map(|c| if c == '`' || c.is_control() { '?' } else { c })
        .collect();
    unmention(&plain)
}

/// The review's body on GitHub: the reviewer's summary, then each draft whose
/// line is outside the diff, under the file and line it is about.
pub fn github_review_body(summary: &str, drafts: &[OutgoingDraft]) -> String {
    std::iter::once(summary.trim().to_string())
        .chain(drafts.iter().filter(|d| !d.in_diff).map(|d| {
            format!(
                "**`{}`, line {}**\n\n{}",
                path_text(&d.path),
                d.line,
                d.body
            )
        }))
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n---\n\n")
}

/// GitHub: one review, all or nothing. Azure: one thread per draft, stopping
/// at the first failure, since Azure has no review that groups comments.
struct DefaultDraftPoster {
    state: AppState,
}

impl DefaultDraftPoster {
    async fn github(&self) -> Result<GithubClient, String> {
        github_client(&self.state)
            .await?
            .ok_or_else(|| "GitHub isn't signed in.".into())
    }

    /// The configured client, when it is for the PR's own organization.
    async fn azure(&self, org: &str) -> Result<AzureDevOpsClient, String> {
        let not_configured = || "Azure DevOps isn't configured.".to_string();
        let Ok((Some(_), Some(org_url))) = azure_credentials(&self.state).await else {
            return Err(not_configured());
        };
        if !is_allowed_azure_org_url(&org_url) {
            return Err(not_configured());
        }
        if org_from_org_url(&org_url) != org {
            return Err("The pull request belongs to a different Azure organization.".into());
        }
        match crate::features::azure::azure_client(&self.state).await {
            Ok(Ok(client)) => Ok(client),
            _ => Err(not_configured()),
        }
    }
}

#[async_trait]
impl DraftPoster for DefaultDraftPoster {
    async fn comment(&self, pr_ref: &PrRef, body: &str) -> Result<(), CommentError> {
        match pr_ref {
            PrRef::Github {
                owner,
                repo,
                number,
            } => {
                let client = self.github().await.map_err(CommentError::NotPosted)?;
                client.add_issue_comment(owner, repo, *number, body).await?;
            }
            PrRef::Azure { org, .. } => {
                let target = azure_ref(pr_ref).map_err(CommentError::NotPosted)?;
                let client = self.azure(org).await.map_err(CommentError::NotPosted)?;
                client.post_pr_comment(&target, body).await?;
            }
        }
        Ok(())
    }

    async fn post(&self, pr_ref: &PrRef, review: OutgoingReview) -> DraftPostResult {
        let failed = |error: &str| DraftPostResult {
            error: Some(error.to_string()),
            ..DraftPostResult::default()
        };
        match pr_ref {
            PrRef::Github {
                owner,
                repo,
                number,
            } => {
                let client = match self.github().await {
                    Ok(client) => client,
                    Err(e) => return failed(&e),
                };
                let body = github_review_body(&review.summary, &review.drafts);
                if body.chars().count() > MAX_DRAFT_BODY_CHARS {
                    return failed(
                        "The summary and the comments outside the diff are too long for one review.",
                    );
                }
                let input = CommentReview {
                    commit_id: review.head_sha,
                    body,
                    comments: review
                        .drafts
                        .iter()
                        .filter(|d| d.in_diff)
                        .map(|d| ReviewLineComment {
                            path: d.path.clone(),
                            line: i64::from(d.line),
                            body: d.body.clone(),
                        })
                        .collect(),
                };
                match client
                    .submit_comment_review(owner, repo, *number, &input)
                    .await
                {
                    Ok(node_id) => DraftPostResult {
                        posted: review.drafts.iter().map(|d| d.id).collect(),
                        error: None,
                        review_node_id: node_id,
                    },
                    Err(e) => failed(&e.to_string()),
                }
            }
            PrRef::Azure {
                org,
                project,
                repo,
                pr_id,
            } => {
                let client = match self.azure(org).await {
                    Ok(client) => client,
                    Err(e) => return failed(&e),
                };
                let azure_ref = AzureRef {
                    project: project.clone(),
                    repo: repo.clone(),
                    pr_id: *pr_id,
                };
                let mut posted = Vec::new();
                let mut refused = None;
                for d in &review.drafts {
                    let comment = NewComment {
                        path: d.path.clone(),
                        line: i64::from(d.line),
                        body: d.body.clone(),
                        side: None,
                        start_line: None,
                        start_side: None,
                    };
                    match client
                        .post_comment(&azure_ref, &comment, Some(&review.head_sha))
                        .await
                    {
                        Ok(()) => posted.push(d.id),
                        // A retry would refuse it again, so it mustn't hold up the rest.
                        Err(e @ ClientError::Refused(_)) => {
                            refused.get_or_insert(e.to_string());
                        }
                        Err(e) => {
                            return DraftPostResult {
                                posted,
                                error: Some(e.to_string()),
                                review_node_id: None,
                            };
                        }
                    }
                }
                DraftPostResult {
                    posted,
                    error: refused,
                    review_node_id: None,
                }
            }
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PostDraftsRequest {
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub seen: SeenCommits,
    /// The accepted drafts the page showed. `None` from a client that doesn't
    /// say, which posts whatever is accepted.
    #[serde(default)]
    pub shown: Option<Vec<ShownDraft>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PostDraftsResult {
    pub posted: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Posts every accepted draft at the PR's current head as one review, then
/// marks them posted. Only the reviewer's click gets here: nothing a source
/// writes is ever posted on its own. The drafts are synced first, so a draft
/// whose finding moved since the reviewer accepted it isn't sent, and nothing
/// is when the accepted drafts aren't the ones the page showed.
pub async fn post_accepted_drafts(
    state: &AppState,
    workspace_id: Uuid,
    pr_id: Uuid,
    review_deps: &dyn ReviewDeps,
    poster: &dyn DraftPoster,
    request: PostDraftsRequest,
) -> ReviewResult<PostDraftsResult> {
    let db = state.db.pool()?;
    let pr = get_review_pr(db, workspace_id, pr_id).await?;
    let Some(head_sha) = pr.head_sha.clone() else {
        return Err(ReviewWorkspaceError::conflict(
            "The pull request is still being fetched.",
        ));
    };
    let is_github = matches!(pr.pr_ref, PrRef::Github { .. });
    if !is_github && !request.summary.trim().is_empty() {
        return Err(ReviewWorkspaceError::bad_request(
            "Azure DevOps has no review summary to post it in",
        ));
    }
    sync_verification_drafts(state, &pr).await?;
    let _guard = state.review_workspaces.draft_lock.lock(&pr.ref_key).await;
    let accepted: Vec<ReviewDraft> = list_review_drafts(db, &pr.ref_key)
        .await?
        .into_iter()
        .filter(|d| d.status == ACCEPTED && !d.stale && d.head_sha == head_sha)
        .collect();
    if let Some(shown) = &request.shown
        && !posts_as_shown(shown, &accepted)
    {
        return Err(ReviewWorkspaceError::conflict(
            "The accepted drafts changed since they were shown, so nothing was posted. \
             Check them, then post again.",
        ));
    }
    if accepted.is_empty() {
        return Err(ReviewWorkspaceError::bad_request(
            "no accepted drafts to post",
        ));
    }

    let lines_by_path = if is_github {
        let mut lines = HashMap::new();
        let paths: BTreeSet<&str> = accepted.iter().map(|d| d.path.as_str()).collect();
        for path in paths {
            // Without the diff no line is known to be in it, so the draft goes
            // in the review's body rather than failing the whole review.
            let diff = review_diff(state, workspace_id, pr_id, path, review_deps)
                .await
                .ok()
                .filter(|diff| !diff.too_large);
            lines.insert(
                path.to_string(),
                diff.map(|d| right_lines_in_patch(&d.patch))
                    .unwrap_or_default(),
            );
        }
        Some(lines)
    } else {
        None
    };

    let result = poster
        .post(
            &pr.pr_ref,
            OutgoingReview {
                head_sha: head_sha.clone(),
                summary: request.summary,
                drafts: outgoing_drafts(&accepted, lines_by_path.as_ref()),
            },
        )
        .await;
    if !result.posted.is_empty() {
        sqlx::query(
            "UPDATE review_drafts SET status = 'posted', posted_at = now(), updated_at = now() \
             WHERE id = ANY($1)",
        )
        .bind(&result.posted)
        .execute(db)
        .await?;
        if let Some(mark) = seen_mark_input(
            &pr.pr_ref,
            &request.seen,
            Some(&head_sha),
            ReviewMarkSource::Review,
        ) {
            mark_reviewed(state, mark).await;
        }
        let (kind, source) = if is_github {
            (EventType::PrReviewCommented, "github")
        } else {
            (EventType::PrCommented, "azure")
        };
        let external_id = result.review_node_id.as_deref().map(review_external_id);
        emit_event(
            db,
            NewEvent {
                source: Some(source),
                payload: Some(json!({ "ref": pr.pr_ref.key(), "drafts": result.posted.len() })),
                external_id: external_id.as_deref(),
                ..NewEvent::new(kind)
            },
        )
        .await;
    }
    Ok(PostDraftsResult {
        posted: result.posted.len(),
        error: result.error,
    })
}

#[cfg(test)]
mod tests;
