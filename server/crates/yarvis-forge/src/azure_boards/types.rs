//! Azure Boards shapes beyond the provider-neutral issue types. A work item is
//! keyed by project name and its numeric id as a string.

use serde::{Deserialize, Serialize};

use crate::types::issues::IssueDetail;

/// Azure's state categories folded onto the three JIRA uses: "Proposed" is
/// to-do, and "Resolved", "Completed" and "Removed" are all done.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoardsStateCategory {
    Todo,
    InProgress,
    Done,
}

impl BoardsStateCategory {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Todo => "todo",
            Self::InProgress => "in_progress",
            Self::Done => "done",
        }
    }
}

/// One state a work item's type allows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardsState {
    pub name: String,
    pub category: BoardsStateCategory,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoardsViewer {
    pub login: String,
    /// What `System.AssignedTo` accepts for this user: their sign-in email
    /// when Azure reports one, else their display name.
    pub unique_name: String,
}

/// Which field holds a work item's main text: Repro Steps for bugs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BoardsBodyField {
    Description,
    ReproSteps,
}

impl BoardsBodyField {
    pub(super) fn reference_name(self) -> &'static str {
        match self {
            Self::Description => "System.Description",
            Self::ReproSteps => "Microsoft.VSTS.TCM.ReproSteps",
        }
    }
}

/// A link to another work item. `relation` is Azure's name for it from this
/// item's side ("Parent", "Predecessor", which blocks this one, and so on).
/// The other fields are empty when that item couldn't be loaded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardsRelation {
    pub id: i64,
    pub relation: String,
    pub title: String,
    pub state: String,
    #[serde(rename = "type")]
    pub item_type: String,
    pub url: String,
}

/// `detail.summary` has `status_name`, `status_category` and `issue_type` set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoardsWorkItemDetail {
    #[serde(flatten)]
    pub detail: IssueDetail,
    pub assignee: Option<String>,
    pub priority: Option<String>,
    /// Where `detail.body` came from, and so which field an edit writes.
    pub body_field: BoardsBodyField,
    /// In the order the type's workflow lists them.
    pub states: Vec<BoardsState>,
    /// Links to other work items only.
    pub relations: Vec<BoardsRelation>,
}
