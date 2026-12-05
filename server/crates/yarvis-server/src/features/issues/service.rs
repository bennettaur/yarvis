//! Local persistence for the Issues integration (which repos to pull issues
//! from, saved searches, stars, workspace links and their local status), and
//! the text handling every tracker shares. Issue content itself is fetched live
//! from the provider, not stored here. A ticket is keyed by
//! (provider, source_key, external_id) whatever its tracker.
//!
//! Ported from `sidecar/src/issues/service.ts`.

use std::fmt::Display;

use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_db::Timestamp;

use super::types::IssueSummary;
use crate::features::fencing::{fence, new_nonce, untrusted_warning};

/// The tag ticket text is fenced in, shared by every tracker's tools.
pub const TICKET_TEXT_TAG: &str = "ticket-text";

/// Label applied to an issue when work starts (creatable in-repo). Shared by
/// the issue view's "Start work" route and the chat agent's
/// `start_work_on_issue` tool, so both label issues the same way.
pub const IN_PROGRESS_LABEL: &str = "in progress";

/// Sanitizes and fences one piece of ticket text under a nonce shared by every
/// piece in one tool result. A ticket body or comment is written by whoever can
/// file on the tracker, so it reaches the model as data: sanitizing alone
/// strips what a reader can't see, but not text plainly addressed to the model.
pub struct TicketTextFence {
    nonce: String,
}

impl TicketTextFence {
    pub fn new() -> Self {
        Self { nonce: new_nonce() }
    }

    /// The warning naming this fence's nonce, to put beside the fenced text.
    pub fn warning(&self) -> String {
        untrusted_warning(&self.nonce, TICKET_TEXT_TAG)
    }

    pub fn fence_text(&self, text: &str) -> String {
        fence(&sanitize_issue_text(text), &self.nonce, TICKET_TEXT_TAG)
    }
}

impl Default for TicketTextFence {
    fn default() -> Self {
        Self::new()
    }
}

/// The two spellings HTML accepts for the end of a comment. A comment closed
/// the second way is just as invisible on the rendered issue.
const COMMENT_ENDS: [&str; 2] = ["-->", "--!>"];
const COMMENT_START: &str = "<!--";

/// Removes HTML comments and any stray comment marker, repeating until a pass
/// finds nothing left to remove.
///
/// Deleting a comment closes the text up around it, and the join can spell a
/// marker that wasn't in the input: `--->->` loses its inner `-->` and the
/// remains close back into a live `-->`. Each pass only deletes, so this ends,
/// and the pass that changes nothing proves no marker is left.
///
/// A marker with no partner is dropped too. A title and a body are sanitized
/// separately and then joined, so a lone `<!--` left in the title would
/// otherwise pair with a `-->` from the body and swallow the text between.
fn strip_html_comments(text: &str) -> String {
    let mut current = text.to_string();
    loop {
        let next = strip_comments_once(&current);
        if next == current {
            return current;
        }
        current = next;
    }
}

/// One left-to-right pass: drops each comment, and each marker without a partner.
fn strip_comments_once(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        if rest.starts_with(COMMENT_START) {
            // An unterminated comment keeps the text after it; only the marker
            // goes, which is what a reader of the raw issue still saw.
            let after = i + COMMENT_START.len();
            i = comment_end(text, after).unwrap_or(after);
            continue;
        }
        if let Some(stray) = COMMENT_ENDS.iter().find(|m| rest.starts_with(**m)) {
            i += stray.len();
            continue;
        }
        let ch = rest.chars().next().expect("i is on a char boundary");
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Byte index just past the first comment end at or after `from`.
fn comment_end(text: &str, from: usize) -> Option<usize> {
    (from..text.len())
        .filter(|&i| text.is_char_boundary(i))
        .find_map(|i| {
            COMMENT_ENDS
                .iter()
                .find(|m| text[i..].starts_with(**m))
                .map(|m| i + m.len())
        })
}

/// Strips characters an issue could use to hide instructions in a prompt.
/// "Start work" launches an agent on this content with auto-approved tools, so
/// a malicious issue must not be able to hide directives a human wouldn't see
/// on the rendered issue: C0/C1 control codes (tab and newline kept),
/// zero-width and bidi format characters, HTML comments, and whitespace padding.
pub fn sanitize_issue_text(text: &str) -> String {
    let cleaned: String = text.chars().filter(|c| !is_hidden_char(*c)).collect();
    let stripped = strip_html_comments(&cleaned);

    // Trailing whitespace (not newlines) on each line, then runs of blank lines.
    let trimmed_lines: Vec<&str> = stripped
        .split('\n')
        .map(|line| line.trim_end_matches(|c: char| c.is_whitespace() && c != '\n'))
        .collect();
    let joined = trimmed_lines.join("\n");
    let mut collapsed = String::with_capacity(joined.len());
    let mut newlines = 0;
    for ch in joined.chars() {
        if ch == '\n' {
            newlines += 1;
            if newlines > 2 {
                continue;
            }
        } else {
            newlines = 0;
        }
        collapsed.push(ch);
    }
    collapsed.trim().to_string()
}

/// Characters that render invisibly or reorder text, by code point: C0/C1
/// controls (tab and newline excepted), soft hyphen and Arabic letter mark,
/// zero-width and bidi format characters, the word joiner and invisible math
/// operators, and the BOM.
fn is_hidden_char(c: char) -> bool {
    let code = c as u32;
    (code < 0x20 && code != 0x09 && code != 0x0a)
        || (0x7f..=0x9f).contains(&code)
        || code == 0x00ad
        || code == 0x061c
        || (0x200b..=0x200f).contains(&code)
        || (0x202a..=0x202e).contains(&code)
        || (0x2060..=0x2064).contains(&code)
        || (0x2066..=0x206f).contains(&code)
        || code == 0xfeff
}

pub struct IssuePromptInput<'a> {
    pub display_id: &'a str,
    pub title: &'a str,
    pub url: Option<&'a str>,
    pub body: &'a str,
    pub source_key: &'a str,
}

/// The initial agent prompt seeded from an issue's title and body.
pub fn build_issue_prompt(issue: &IssuePromptInput<'_>) -> String {
    let body = sanitize_issue_text(issue.body);
    let mut lines = vec![
        format!(
            "Implement the following {} issue {}.",
            issue.source_key, issue.display_id
        ),
        String::new(),
        format!("# {}", sanitize_issue_text(issue.title)),
        String::new(),
        if body.is_empty() {
            "_(no description provided)_".to_string()
        } else {
            body
        },
    ];
    if let Some(url) = issue.url {
        lines.extend([String::new(), "---".into(), format!("Issue: {url}")]);
    }
    format!("{}\n", lines.join("\n"))
}

/// One registered repo, as `owner/repo` addressing needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoRef {
    pub owner: String,
    pub repo: String,
}

/// Merges per-repo issue lists newest-first, logging each repo that failed.
/// When every repo failed, the first failure is returned instead: an empty
/// list would read as "no issues" when the token can't see any of them.
pub fn merge_repo_issues<E: Display>(
    repos: &[RepoRef],
    results: Vec<Result<Vec<IssueSummary>, E>>,
) -> Result<Vec<IssueSummary>, E> {
    let total = results.len();
    let mut issues = Vec::new();
    let mut first_failure = None;
    let mut failures = 0;
    for (i, result) in results.into_iter().enumerate() {
        match result {
            Ok(list) => issues.extend(list),
            Err(e) => {
                let name = repos
                    .get(i)
                    .map(|r| format!("{}/{}", r.owner, r.repo))
                    .unwrap_or_default();
                tracing::warn!("[issues] skipped {name}: {e}");
                failures += 1;
                first_failure.get_or_insert(e);
            }
        }
    }
    // Only a failure when nothing loaded: one inaccessible repo mustn't blank the rest.
    if let Some(e) = first_failure
        && failures == total
    {
        return Err(e);
    }
    issues.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    Ok(issues)
}

/// The slice of the GitHub client the start-work side effects need, so the
/// logic is testable with a fake and no network.
pub trait StartWorkSideEffectClient {
    type Error: Display;
    fn viewer_login(&self) -> impl Future<Output = Result<String, Self::Error>> + Send;
    fn assign_issue(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
        assignees: &[String],
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;
    fn ensure_label(
        &self,
        owner: &str,
        repo: &str,
        name: &str,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;
    fn add_labels(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
        labels: &[String],
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;
}

impl StartWorkSideEffectClient for yarvis_forge::github::GithubClient {
    type Error = yarvis_forge::github::ClientError;

    async fn viewer_login(&self) -> Result<String, Self::Error> {
        Ok(self.viewer().await?.login)
    }

    async fn assign_issue(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
        assignees: &[String],
    ) -> Result<(), Self::Error> {
        yarvis_forge::github::GithubClient::assign_issue(self, owner, repo, number, assignees).await
    }

    async fn ensure_label(&self, owner: &str, repo: &str, name: &str) -> Result<(), Self::Error> {
        yarvis_forge::github::GithubClient::ensure_label(self, owner, repo, name, None).await
    }

    async fn add_labels(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
        labels: &[String],
    ) -> Result<(), Self::Error> {
        yarvis_forge::github::GithubClient::add_labels(self, owner, repo, number, labels).await
    }
}

#[derive(Debug, Clone)]
pub struct StartWorkSideEffectOptions {
    pub assign_self: bool,
    pub apply_label: bool,
    pub label: String,
}

/// The best-effort GitHub side effects of starting work: assign the issue to
/// the viewer and label it in progress. The workspace and link are the source
/// of truth, so a failed write (a read-only token, say) becomes a warning
/// instead of aborting. Empty on full success.
pub async fn apply_start_work_side_effects<C: StartWorkSideEffectClient>(
    gh: &C,
    owner: &str,
    repo: &str,
    number: i64,
    opts: &StartWorkSideEffectOptions,
) -> Vec<String> {
    let mut warnings = Vec::new();
    if opts.assign_self {
        let assigned = async {
            let login = gh.viewer_login().await?;
            gh.assign_issue(owner, repo, number, &[login]).await
        };
        if let Err(e) = assigned.await {
            warnings.push(format!("could not assign issue: {e}"));
        }
    }
    if opts.apply_label {
        let labelled = async {
            gh.ensure_label(owner, repo, &opts.label).await?;
            gh.add_labels(owner, repo, number, std::slice::from_ref(&opts.label))
                .await
        };
        if let Err(e) = labelled.await {
            warnings.push(format!("could not label issue: {e}"));
        }
    }
    warnings
}

// ---- Registered repos ----

/// The columns of a registered repo these routes and tools read.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct IssueRepo {
    pub id: Uuid,
    pub name: String,
    pub owner: String,
    pub repo: String,
    pub clone_url: String,
    /// Where the repo's tickets go: `{ provider, ... }`, or null for its own host.
    pub tracker: Option<serde_json::Value>,
}

impl IssueRepo {
    pub fn tracker_provider(&self) -> Option<&str> {
        self.tracker.as_ref()?.get("provider")?.as_str()
    }
}

macro_rules! select_repo {
    ($rest:literal) => {
        concat!(
            "SELECT id, name, owner, repo, clone_url, tracker FROM repos ",
            $rest
        )
    };
}

/// Repos flagged to appear in the Issues dashboard.
pub async fn list_issue_repos(db: &PgPool) -> sqlx::Result<Vec<IssueRepo>> {
    sqlx::query_as(select_repo!("WHERE pull_issues ORDER BY name"))
        .fetch_all(db)
        .await
}

pub async fn get_issue_repo(db: &PgPool, id: Uuid) -> sqlx::Result<Option<IssueRepo>> {
    sqlx::query_as(select_repo!("WHERE id = $1"))
        .bind(id)
        .fetch_optional(db)
        .await
}

/// The registered repo an issue belongs to, by its `owner/repo` source key.
/// "Start work" needs it to know which repo to cut a worktree from.
pub async fn find_repo_by_source_key(
    db: &PgPool,
    source_key: &str,
) -> sqlx::Result<Option<IssueRepo>> {
    let Some((owner, repo)) = source_key.split_once('/') else {
        return Ok(None);
    };
    sqlx::query_as(select_repo!("WHERE owner = $1 AND repo = $2 LIMIT 1"))
        .bind(owner)
        .bind(repo)
        .fetch_optional(db)
        .await
}

/// A registered repo by id, for the agent tools, which take a repo id rather
/// than a free owner/repo so they only touch repos the user put in Yarvis.
pub async fn find_repo_by_id(db: &PgPool, id: Uuid) -> sqlx::Result<Option<IssueRepo>> {
    sqlx::query_as(select_repo!("WHERE id = $1"))
        .bind(id)
        .fetch_optional(db)
        .await
}

// ---- Saved filters ----

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct IssueFilter {
    pub id: Uuid,
    pub provider: String,
    pub name: String,
    pub query: String,
    pub created_at: Timestamp,
}

pub async fn list_filters(db: &PgPool, provider: &str) -> sqlx::Result<Vec<IssueFilter>> {
    sqlx::query_as("SELECT * FROM issue_filters WHERE provider = $1 ORDER BY created_at DESC")
        .bind(provider)
        .fetch_all(db)
        .await
}

pub async fn create_filter(
    db: &PgPool,
    provider: &str,
    name: &str,
    query: &str,
) -> sqlx::Result<IssueFilter> {
    sqlx::query_as(
        "INSERT INTO issue_filters (provider, name, query) VALUES ($1, $2, $3) RETURNING *",
    )
    .bind(provider)
    .bind(name)
    .bind(query)
    .fetch_one(db)
    .await
}

pub async fn delete_filter(db: &PgPool, id: Uuid) -> sqlx::Result<bool> {
    let deleted = sqlx::query("DELETE FROM issue_filters WHERE id = $1")
        .bind(id)
        .execute(db)
        .await?;
    Ok(deleted.rows_affected() > 0)
}

// ---- Stars ----

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct IssueStar {
    pub id: Uuid,
    pub provider: String,
    pub source_key: String,
    pub external_id: String,
    pub title: Option<String>,
    pub url: Option<String>,
    pub created_at: Timestamp,
}

pub async fn list_stars(db: &PgPool, provider: &str) -> sqlx::Result<Vec<IssueStar>> {
    sqlx::query_as("SELECT * FROM issue_stars WHERE provider = $1 ORDER BY created_at DESC")
        .bind(provider)
        .fetch_all(db)
        .await
}

#[derive(Debug, Clone)]
pub struct StarInput {
    pub provider: String,
    pub source_key: String,
    pub external_id: String,
    pub title: Option<String>,
    pub url: Option<String>,
}

pub async fn add_star(db: &PgPool, input: &StarInput) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO issue_stars (provider, source_key, external_id, title, url)
         VALUES ($1, $2, $3, $4, $5) ON CONFLICT DO NOTHING",
    )
    .bind(&input.provider)
    .bind(&input.source_key)
    .bind(&input.external_id)
    .bind(&input.title)
    .bind(&input.url)
    .execute(db)
    .await?;
    Ok(())
}

pub async fn remove_star(
    db: &PgPool,
    provider: &str,
    source_key: &str,
    external_id: &str,
) -> sqlx::Result<bool> {
    let deleted = sqlx::query(
        "DELETE FROM issue_stars WHERE provider = $1 AND source_key = $2 AND external_id = $3",
    )
    .bind(provider)
    .bind(source_key)
    .bind(external_id)
    .execute(db)
    .await?;
    Ok(deleted.rows_affected() > 0)
}

// ---- Workspace links and local status ----

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "issue_local_status", rename_all = "snake_case")]
pub enum IssueLocalStatus {
    Todo,
    InProgress,
    Done,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct IssueLink {
    pub id: Uuid,
    pub provider: String,
    pub source_key: String,
    pub external_id: String,
    pub title: Option<String>,
    pub url: Option<String>,
    pub local_status: IssueLocalStatus,
    pub workspace_id: Option<Uuid>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

pub async fn list_links(db: &PgPool, provider: &str) -> sqlx::Result<Vec<IssueLink>> {
    sqlx::query_as("SELECT * FROM issue_links WHERE provider = $1")
        .bind(provider)
        .fetch_all(db)
        .await
}

/// Issue links attached to a workspace, for its detail view.
pub async fn list_links_for_workspace(
    db: &PgPool,
    workspace_id: Uuid,
) -> sqlx::Result<Vec<IssueLink>> {
    sqlx::query_as("SELECT * FROM issue_links WHERE workspace_id = $1")
        .bind(workspace_id)
        .fetch_all(db)
        .await
}

/// Detaches an issue from a workspace, removing only this workspace's link.
/// Deletes the row: an explicit unlink drops the tracked issue rather than
/// orphaning its local status. False when no such link exists.
pub async fn delete_link_for_workspace(
    db: &PgPool,
    workspace_id: Uuid,
    provider: &str,
    source_key: &str,
    external_id: &str,
) -> sqlx::Result<bool> {
    let deleted = sqlx::query(
        "DELETE FROM issue_links
         WHERE workspace_id = $1 AND provider = $2 AND source_key = $3 AND external_id = $4",
    )
    .bind(workspace_id)
    .bind(provider)
    .bind(source_key)
    .bind(external_id)
    .execute(db)
    .await?;
    Ok(deleted.rows_affected() > 0)
}

#[derive(Debug, Clone)]
pub struct UpsertLinkInput {
    pub provider: String,
    pub source_key: String,
    pub external_id: String,
    pub title: Option<String>,
    pub url: Option<String>,
    pub workspace_id: Uuid,
    /// In progress when `None`.
    pub local_status: Option<IssueLocalStatus>,
}

/// Records or updates the link between an issue and the workspace opened for
/// it. Idempotent per issue: starting work on an already-linked issue points
/// it at the new workspace.
pub async fn upsert_link(db: &PgPool, input: &UpsertLinkInput) -> sqlx::Result<IssueLink> {
    sqlx::query_as(
        "INSERT INTO issue_links
           (provider, source_key, external_id, title, url, workspace_id, local_status)
         VALUES ($1, $2, $3, $4, $5, $6, $7)
         ON CONFLICT (provider, source_key, external_id) DO UPDATE SET
           title = EXCLUDED.title,
           url = EXCLUDED.url,
           workspace_id = EXCLUDED.workspace_id,
           local_status = EXCLUDED.local_status,
           updated_at = now()
         RETURNING *",
    )
    .bind(&input.provider)
    .bind(&input.source_key)
    .bind(&input.external_id)
    .bind(&input.title)
    .bind(&input.url)
    .bind(input.workspace_id)
    .bind(input.local_status.unwrap_or(IssueLocalStatus::InProgress))
    .fetch_one(db)
    .await
}

/// Marks linked issues `done` locally, such as once they closed on their tracker.
pub async fn mark_links_done(db: &PgPool, ids: &[Uuid]) -> sqlx::Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    sqlx::query(
        "UPDATE issue_links SET local_status = 'done', updated_at = now() WHERE id = ANY($1)",
    )
    .bind(ids)
    .execute(db)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests;
