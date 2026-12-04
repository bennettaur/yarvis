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
