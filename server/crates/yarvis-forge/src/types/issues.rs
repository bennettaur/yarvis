//! Provider-neutral issue shapes shared by ticket-system providers (GitHub
//! Issues, JIRA, Azure Boards). An issue is identified by the triple
//! `provider` / `source_key` / `external_id`.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IssueProvider {
    Github,
    Jira,
    Azure,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueLabel {
    pub name: String,
    /// Hex color without the leading '#', or null when the provider has none.
    pub color: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueSummary {
    pub provider: IssueProvider,
    /// Grouping key (GitHub "owner/repo"; JIRA project key; Azure project name).
    pub source_key: String,
    /// Group header text.
    pub source_label: String,
    /// Canonical id (GitHub issue number as a string; JIRA key; Azure work item id as a string).
    pub external_id: String,
    /// Human label ("#123" / "PROJ-45").
    pub display_id: String,
    pub title: String,
    pub url: String,
    /// "open" | "closed".
    pub state: String,
    pub author: String,
    pub assignees: Vec<String>,
    pub labels: Vec<IssueLabel>,
    pub created_at: String,
    pub updated_at: String,
    pub comment_count: i64,
    /// JIRA status name ("In Progress"); unset for GitHub.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_name: Option<String>,
    /// JIRA status category ("todo" | "in_progress" | "done"); open string in TS, unset for GitHub.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_category: Option<String>,
    /// JIRA type ("Bug", "Story"...); unset for GitHub.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue_type: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueComment {
    pub author: String,
    pub body: String,
    pub created_at: String,
}

/// Rich detail for the issue detail view (body + comments on top of the summary).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueDetail {
    #[serde(flatten)]
    pub summary: IssueSummary,
    pub body: String,
    pub comments: Vec<IssueComment>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueViewer {
    pub login: String,
}

/// Whether each set filled its page, tracked separately per set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueRepoMetaTruncated {
    pub labels: bool,
    pub assignees: bool,
}

/// The sets a repo offers when editing an issue's labels and assignees.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueRepoMeta {
    pub labels: Vec<IssueLabel>,
    pub assignees: Vec<String>,
    /// Whether each set filled its page, meaning the repo has more than is listed.
    pub truncated: IssueRepoMetaTruncated,
}

/// An open issue as a factory feeder sees it: who opened it and who has
/// changed its text or labels. A `None` id is an account GitHub no longer
/// names, such as a deleted user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedCandidate {
    pub number: i64,
    pub title: String,
    pub body: String,
    pub url: String,
    /// RFC 3339, as GitHub sends it.
    pub created_at: String,
    /// When the body was last edited, if ever.
    pub last_edited_at: Option<String>,
    pub labels: Vec<String>,
    /// False when the issue has more labels than were read.
    pub labels_complete: bool,
    pub author_id: Option<u64>,
    pub author_login: String,
    /// Who edited the body, one entry per edit.
    pub editor_ids: Vec<Option<u64>>,
    /// False when the body has more edits than were read.
    pub edits_complete: bool,
    /// Who renamed the issue, one entry per rename.
    pub renamer_ids: Vec<Option<u64>>,
    /// Each label added to the issue, and who added it.
    pub label_events: Vec<(String, Option<u64>)>,
    /// Moved from another repo.
    pub transferred: bool,
    /// Made from a project draft or note, whose text someone else may have
    /// written.
    pub converted: bool,
    /// False when the timeline has more of those events than were read.
    pub timeline_complete: bool,
}

/// One page of [`FeedCandidate`]s, oldest first, and the cursor for the next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedPage {
    pub candidates: Vec<FeedCandidate>,
    pub next: Option<String>,
    /// GitHub's id for the repo, which a rename doesn't change.
    pub repo_database_id: Option<i64>,
}

/// An issue as [`crate::github::GithubClient::recent_issues_by`] lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecentIssue {
    pub number: i64,
    pub title: String,
    pub created_at: String,
}
