//! JIRA shapes beyond the provider-neutral issue types: what the issue view
//! edits, and the project and type lists for the create dialog.

use serde::{Deserialize, Serialize};

use crate::types::issues::IssueDetail;

/// JIRA's three status categories ("new", "indeterminate", "done").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JiraStatusCategory {
    Todo,
    InProgress,
    Done,
}

impl JiraStatusCategory {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Todo => "todo",
            Self::InProgress => "in_progress",
            Self::Done => "done",
        }
    }
}

/// The signed-in user. `login` matches `IssueViewer`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JiraViewer {
    pub login: String,
    pub account_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JiraUser {
    pub account_id: String,
    pub display_name: String,
    pub email: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JiraLinkedIssue {
    pub key: String,
    pub summary: String,
    pub status_name: String,
    pub status_category: JiraStatusCategory,
    /// The relationship from this issue's side, such as "is blocked by".
    pub link_type: String,
    pub issue_type: String,
    pub url: String,
}

/// A workflow transition available from the issue's current status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JiraTransition {
    pub id: String,
    pub name: String,
    pub to_status_name: String,
    pub to_status_category: JiraStatusCategory,
}

/// `detail.summary` has `status_name`, `status_category` and `issue_type` set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JiraIssueDetail {
    #[serde(flatten)]
    pub detail: IssueDetail,
    pub reporter: String,
    pub assignee: Option<String>,
    /// Needed to re-assign.
    pub assignee_account_id: Option<String>,
    pub priority: Option<String>,
    pub linked_issues: Vec<JiraLinkedIssue>,
    pub transitions: Vec<JiraTransition>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JiraProject {
    pub id: String,
    pub key: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JiraIssueType {
    pub id: String,
    pub name: String,
    pub subtask: bool,
}
