//! The attention bell's In progress list: the work in flight
//! (`digest::service::in_flight`) from the sources the user left on.

use serde::Serialize;

use super::config::{WipConfig, get_wip_config};
use crate::AppState;
use crate::error::ApiError;
use crate::features::attention::nav_target::AttentionNavTarget;
use crate::features::digest::service::{
    DanglingItem, DanglingKind, FindDanglingOptions, InFlightSources, NO_GITHUB_TOKEN, in_flight,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum WipSource {
    StarredPr,
    Pr,
    Review,
    Issue,
    Task,
    Workspace,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WipItem {
    pub id: String,
    pub source: WipSource,
    pub title: String,
    pub subtitle: Option<String>,
    pub nav_target: Option<AttentionNavTarget>,
    /// The same work's ticket, task or workspace, which have no row of their
    /// own.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub related: Vec<WipItem>,
}

#[derive(Debug, Serialize)]
pub struct WipOverview {
    pub items: Vec<WipItem>,
    /// Sources that couldn't be read, so the list isn't complete.
    pub unavailable: Vec<String>,
}

fn sources(config: WipConfig) -> InFlightSources {
    let on = config.sources;
    InFlightSources {
        my_prs: on.my_prs,
        starred_prs: on.starred_prs,
        guided_reviews: on.reviews,
        issues: on.issues,
        starred_issues: on.issues,
        issue_labels: config.issue_labels,
        tasks: on.tasks,
        tasks_due_today: on.tasks,
        workspaces: on.workspaces,
        ..InFlightSources::default()
    }
}

/// A list row, or `None` for a kind [`sources`] never asks for.
fn wip_item(item: DanglingItem) -> Option<WipItem> {
    let source = match item.kind {
        DanglingKind::StarredPr => WipSource::StarredPr,
        DanglingKind::MyPr => WipSource::Pr,
        DanglingKind::GuidedReview => WipSource::Review,
        DanglingKind::Issue | DanglingKind::StarredIssue => WipSource::Issue,
        DanglingKind::Task => WipSource::Task,
        DanglingKind::Workspace => WipSource::Workspace,
        DanglingKind::ReviewReady
        | DanglingKind::ReviewRequested
        | DanglingKind::ReviewInProgress
        | DanglingKind::Question
        | DanglingKind::Todo => return None,
    };
    Some(WipItem {
        id: item.key,
        source,
        title: item.name.unwrap_or(item.title),
        subtitle: item.subtitle,
        nav_target: item.nav_target,
        related: item.related.into_iter().filter_map(wip_item).collect(),
    })
}

pub async fn get_wip_overview(state: &AppState, refresh: bool) -> Result<WipOverview, ApiError> {
    // Answers 503 without a database, which `in_flight` can't.
    state.db.pool()?;
    let config = get_wip_config(&state.settings)
        .await
        .map_err(ApiError::internal)?;
    let options = FindDanglingOptions {
        refresh,
        // Turning down a suggestion doesn't make the work any less open.
        include_dismissed: true,
        ..FindDanglingOptions::default()
    };
    let mut work = in_flight(state, &sources(config), &options)
        .await
        .map_err(ApiError::internal)?;
    // A user who doesn't use GitHub shouldn't see a warning on every page load.
    let not_set_up = format!("github ({NO_GITHUB_TOKEN})");
    work.unavailable.retain(|u| *u != not_set_up);
    Ok(WipOverview {
        items: work.items.into_iter().filter_map(wip_item).collect(),
        unavailable: work.unavailable,
    })
}
