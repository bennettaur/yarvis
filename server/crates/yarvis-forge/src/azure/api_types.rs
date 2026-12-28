//! The parts of Azure DevOps REST responses the client reads. Azure omits
//! fields depending on state, so nearly all of them are optional.

use std::collections::HashMap;

use serde::Deserialize;
use serde_json::Value;

/// The `{ value: [...] }` envelope of Azure's list endpoints.
#[derive(Debug, Deserialize)]
pub struct AzureList<T> {
    pub value: Option<Vec<T>>,
}

impl<T> AzureList<T> {
    pub fn into_vec(self) -> Vec<T> {
        self.value.unwrap_or_default()
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AzureIdentity {
    /// The identity GUID that PR creator and reviewer search filters expect.
    pub id: Option<String>,
    pub provider_display_name: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AzureConnectionData {
    pub authenticated_user: Option<AzureIdentity>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AzureUser {
    pub id: Option<String>,
    pub display_name: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct AzureProject {
    pub id: Option<String>,
    pub name: Option<String>,
    /// `private`, `public` or `organization`.
    pub visibility: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AzureGitRef {
    pub name: String,
    pub object_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AzureRepository {
    pub name: Option<String>,
    pub web_url: Option<String>,
    pub project: Option<AzureProject>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AzureCommitRef {
    pub commit_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AzureForkSource {
    pub repository: Option<AzureRepository>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AzurePullRequest {
    pub pull_request_id: i64,
    pub title: Option<String>,
    pub description: Option<String>,
    pub status: Option<String>,
    pub is_draft: Option<bool>,
    pub creation_date: Option<String>,
    pub closed_date: Option<String>,
    pub created_by: Option<AzureUser>,
    pub repository: Option<AzureRepository>,
    pub source_ref_name: Option<String>,
    pub target_ref_name: Option<String>,
    /// Present only when the source branch lives in a fork of the target repo.
    pub fork_source: Option<AzureForkSource>,
    pub merge_status: Option<String>,
    pub last_merge_source_commit: Option<AzureCommitRef>,
    pub last_merge_target_commit: Option<AzureCommitRef>,
    pub reviewers: Option<Vec<AzureReviewer>>,
}

/// A policy evaluation, which is what Yarvis shows as a check.
#[derive(Debug, Deserialize)]
pub struct AzurePolicyEvaluation {
    pub status: Option<String>,
    pub configuration: Option<AzurePolicyConfiguration>,
}

#[derive(Debug, Deserialize)]
pub struct AzurePolicyConfiguration {
    #[serde(rename = "type")]
    pub policy_type: Option<AzurePolicyType>,
    pub settings: Option<AzurePolicySettings>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AzurePolicyType {
    pub display_name: Option<String>,
    pub id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AzurePolicySettings {
    /// Set on a status policy: the status it waits on.
    pub status_name: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct AzureFilePosition {
    pub line: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AzureThreadContext {
    pub file_path: Option<String>,
    pub right_file_start: Option<AzureFilePosition>,
    pub right_file_end: Option<AzureFilePosition>,
    pub left_file_start: Option<AzureFilePosition>,
    pub left_file_end: Option<AzureFilePosition>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AzureComment {
    /// Numbered from 1 within its thread.
    pub id: Option<i64>,
    pub comment_type: Option<String>,
    pub author: Option<AzureUser>,
    pub content: Option<String>,
    pub published_date: Option<String>,
    pub is_deleted: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AzureThread {
    pub id: Option<i64>,
    /// "active", "pending", "fixed", "wontFix", "closed", "byDesign" or "unknown".
    pub status: Option<String>,
    pub is_deleted: Option<bool>,
    pub thread_context: Option<AzureThreadContext>,
    pub comments: Option<Vec<AzureComment>>,
    /// What a system thread records, as `{ "$value": ... }` by name.
    pub properties: Option<HashMap<String, Value>>,
    /// Identities a system thread's properties refer to by index.
    pub identities: Option<HashMap<String, Value>>,
}

/// One push to a pull request.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AzureIteration {
    pub id: i64,
    pub created_date: Option<String>,
    pub source_ref_commit: Option<AzureCommitRef>,
    /// The merge-base Azure computed for the push.
    pub common_ref_commit: Option<AzureCommitRef>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AzureReviewer {
    pub id: Option<String>,
    pub display_name: Option<String>,
    /// 10 approved, 5 approved with suggestions, 0 none, -5 waiting for author, -10 rejected.
    pub vote: Option<i64>,
    /// True for a group or team rather than a person.
    pub is_container: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AzureChangeEntry {
    /// Follows a file through the PR's iterations; a comment thread needs it.
    pub change_tracking_id: Option<i64>,
    pub change_type: Option<String>,
    pub item: Option<AzureChangeItem>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AzureChangeItem {
    pub path: Option<String>,
    pub is_folder: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AzureChanges {
    pub change_entries: Option<Vec<AzureChangeEntry>>,
    pub next_skip: Option<u64>,
}

#[derive(Debug, Deserialize)]
pub struct AzureItemContent {
    pub content: Option<String>,
}
