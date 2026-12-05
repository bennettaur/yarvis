//! Closes a linked issue on its tracker, for archiving a workspace and the
//! chat's close tool. Ported from `sidecar/src/issues/close.ts`.

use std::time::Duration;

use yarvis_forge::azure_boards::types::BoardsStateCategory;
use yarvis_forge::github::IssueUpdate;

use super::clients::{BoardsUnavailable, JiraUnavailable, TrackerCredentials};
use super::validation::{is_owner_name, is_repo_name};
use crate::AppState;
use crate::features::azure_boards::service::pick_close_state;
use crate::features::azure_boards::validation::parse_work_item_id;
use crate::features::jira::service::pick_close_transition;
use crate::features::jira::validation::is_issue_key;

/// How long one close may take, across all its requests, before it fails. A
/// hung tracker would otherwise hold the archive and the chat turn waiting on it.
pub const ISSUE_CLOSE_TIMEOUT: Duration = Duration::from_secs(30);

/// The fields of an issue link that say which issue to close.
pub struct LinkedIssue<'a> {
    pub provider: &'a str,
    pub source_key: &'a str,
    pub external_id: &'a str,
}

/// Closes `link` on its tracker, or fails with a reason the user can act on.
/// Each tracker's credentials are checked at call time, so an unconfigured
/// tracker fails only the issues that belong to it.
pub async fn close_issue(state: &AppState, link: &LinkedIssue<'_>) -> Result<(), String> {
    close_issue_within(state, link, ISSUE_CLOSE_TIMEOUT).await
}

pub async fn close_issue_within(
    state: &AppState,
    link: &LinkedIssue<'_>,
    timeout: Duration,
) -> Result<(), String> {
    match tokio::time::timeout(timeout, close_one(state, link)).await {
        Ok(result) => result,
        Err(_) => Err(format!(
            "the tracker didn't answer within {}s",
            timeout.as_secs_f64()
        )),
    }
}

async fn close_one(state: &AppState, link: &LinkedIssue<'_>) -> Result<(), String> {
    let creds = TrackerCredentials::read(state).await.map_err(|e| e.error)?;
    match link.provider {
        "github" => {
            // Both parts go into the API path with the token attached.
            let mut parts = link.source_key.split('/');
            let (owner, repo) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
            let number = link.external_id.parse::<i64>().ok().filter(|n| *n >= 1);
            let Some(number) = number
                .filter(|_| parts.next().is_none() && is_owner_name(owner) && is_repo_name(repo))
            else {
                return Err(format!(
                    "not a GitHub issue: {}#{}",
                    link.source_key, link.external_id
                ));
            };
            let github = creds.github(state).ok_or("GitHub is not configured")?;
            let close = IssueUpdate {
                state: Some("closed".into()),
                ..IssueUpdate::default()
            };
            github
                .update_issue(owner, repo, number, &close)
                .await
                .map_err(|e| e.to_string())
        }
        "jira" => {
            let jira = creds.jira(state).map_err(|e| match e {
                // The API token is sent to this host, so it must be Atlassian's.
                JiraUnavailable::InvalidBaseUrl => "JIRA base URL is not allowed",
                _ => "JIRA is not configured",
            })?;
            let key = link.external_id;
            if !is_issue_key(key) {
                return Err(format!("not a JIRA issue key: {key}"));
            }
            // Already done: a done-to-done transition would only change its resolution.
            let summary = jira
                .issue_summary_by_key(key)
                .await
                .map_err(|e| e.to_string())?;
            if summary.status_category.as_deref() == Some("done") {
                return Ok(());
            }
            let transitions = jira.transitions(key).await.map_err(|e| e.to_string())?;
            let target = pick_close_transition(&transitions)
                .ok_or("no transition to a done status from the current status")?;
            jira.transition_issue(key, &target.id)
                .await
                .map_err(|e| e.to_string())
        }
        "azure" => {
            let boards = creds.boards(state).map_err(|e| match e {
                // The PAT is sent to this host, so it must be Azure's.
                BoardsUnavailable::InvalidOrgUrl => "Azure DevOps org URL is not allowed",
                _ => "Azure Boards is not configured",
            })?;
            let id = parse_work_item_id(link.external_id)
                .ok_or_else(|| format!("not a work item id: {}", link.external_id))?;
            let info = boards.state_info(id).await.map_err(|e| e.to_string())?;
            // Already closed on the board: moving it would only swap one done
            // state for another.
            let current = info.states.iter().find(|s| s.name == info.state);
            if current.is_some_and(|s| s.category == BoardsStateCategory::Done) {
                return Ok(());
            }
            let target = pick_close_state(&info.states)
                .ok_or("no done state available for this work item type")?;
            boards
                .set_state(id, &target.name)
                .await
                .map_err(|e| e.to_string())
        }
        other => Err(format!("unknown issue provider: {other}")),
    }
}
