//! A read-only, prioritized roll-up of everything the user has in flight,
//! read from the PR, issue, task and workspace services. It owns no table.

use std::collections::HashSet;
use std::fmt::Display;

use chrono::{Local, Utc};
use futures_util::future::join_all;
use serde::Serialize;
use sqlx::PgPool;
use yarvis_forge::github::{GithubClient, RepoIssuesFilter};

use super::config::get_wip_config;
use crate::AppState;
use crate::error::ApiError;
use crate::features::attention::nav_target::{AttentionNavTarget, pr_nav_target};
use crate::features::github::github_client;
use crate::features::github::service::{GithubStar, list_stars as list_pr_stars};
use crate::features::issues::service::{
    IssueLink, IssueLocalStatus, IssueStar, list_issue_repos, list_links,
    list_stars as list_issue_stars,
};
use crate::features::issues::types::IssueSummary;
use crate::features::pr::guides::{PrGuide, list_guides};
use crate::features::tasks::{Task, TaskFilter, TaskStatus, list_tasks, local_day};
use crate::features::workspaces::service::{WorkspaceStatus, WorkspaceSummary, list_workspaces};
use yarvis_forge::types::issues::IssueProvider;
use yarvis_forge::types::pr::{PrRef, PrSummary};

/// How many of the most recently touched guides are checked for being unfinished.
const GUIDE_LIMIT: i64 = 50;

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
}

/// What each source returned, before ordering.
#[derive(Default)]
struct WipInputs {
    starred_prs: Vec<GithubStar>,
    my_prs: Vec<PrSummary>,
    /// Guided reviews the user has not read to the end.
    reviews_in_progress: Vec<PrGuide>,
    in_progress_issues: Vec<IssueLink>,
    /// Open issues assigned to the user carrying a configured label.
    labeled_issues: Vec<IssueSummary>,
    starred_issues: Vec<IssueStar>,
    today_tasks: Vec<Task>,
    active_workspaces: Vec<WorkspaceSummary>,
}

fn provider_name(provider: IssueProvider) -> &'static str {
    match provider {
        IssueProvider::Github => "github",
        IssueProvider::Jira => "jira",
        IssueProvider::Azure => "azure",
    }
}

fn issue_key(provider: &str, source_key: &str, external_id: &str) -> String {
    format!("{provider}:{source_key}:{external_id}")
}

fn pr_target(owner: &str, repo: &str, number: i64) -> Option<AttentionNavTarget> {
    Some(pr_nav_target(&PrRef::Github {
        owner: owner.into(),
        repo: repo.into(),
        number,
    }))
}

/// One flat list, highest priority first: starred PRs, my open PRs, guided
/// reviews in progress, in-progress issues, labeled issues, starred issues,
/// today's open tasks, active workspaces. Each source keeps its own order. A
/// PR that is both mine and starred, or an issue in more than one issue
/// source, is listed once.
fn build_wip_items(inputs: WipInputs) -> Vec<WipItem> {
    let mut items = Vec::new();

    let mut starred_prs = HashSet::new();
    for s in inputs.starred_prs {
        let key = format!("{}/{}#{}", s.owner, s.repo, s.number);
        items.push(WipItem {
            id: format!("starred-pr:{key}"),
            source: WipSource::StarredPr,
            title: s.title.unwrap_or_else(|| key.clone()),
            subtitle: Some(format!("{}/{}", s.owner, s.repo)),
            nav_target: pr_target(&s.owner, &s.repo, s.number.into()),
        });
        starred_prs.insert(key);
    }

    for pr in inputs.my_prs {
        let key = format!("{}/{}#{}", pr.owner, pr.repo, pr.number);
        if starred_prs.contains(&key) {
            continue;
        }
        items.push(WipItem {
            id: format!("pr:{key}"),
            source: WipSource::Pr,
            subtitle: Some(format!("{}/{} #{}", pr.owner, pr.repo, pr.number)),
            nav_target: pr_target(&pr.owner, &pr.repo, pr.number),
            title: pr.title,
        });
    }

    for guide in inputs.reviews_in_progress {
        let Some(pr) = PrRef::parse_key(&guide.ref_key) else {
            continue;
        };
        items.push(WipItem {
            id: format!("review:{}", guide.ref_key),
            source: WipSource::Review,
            subtitle: Some(format!(
                "Step {} of {}",
                guide.current_step + 1,
                guide.steps.len()
            )),
            nav_target: Some(pr_nav_target(&pr)),
            title: guide.title.unwrap_or(guide.ref_key),
        });
    }

    let mut seen_issues = HashSet::new();
    let mut push_issue = |items: &mut Vec<WipItem>,
                          prefix: &str,
                          provider: &str,
                          source_key: String,
                          external_id: String,
                          title: Option<String>| {
        let key = issue_key(provider, &source_key, &external_id);
        if !seen_issues.insert(key.clone()) {
            return;
        }
        items.push(WipItem {
            id: format!("{prefix}:{key}"),
            source: WipSource::Issue,
            title: title.unwrap_or_else(|| format!("{source_key}#{external_id}")),
            subtitle: Some(source_key.clone()),
            nav_target: Some(AttentionNavTarget::Issue {
                provider: provider.into(),
                source_key,
                external_id,
            }),
        });
    };
    for l in inputs.in_progress_issues {
        push_issue(
            &mut items,
            "issue",
            &l.provider,
            l.source_key,
            l.external_id,
            l.title,
        );
    }
    for i in inputs.labeled_issues {
        push_issue(
            &mut items,
            "labeled-issue",
            provider_name(i.provider),
            i.source_key,
            i.external_id,
            Some(i.title),
        );
    }
    for s in inputs.starred_issues {
        push_issue(
            &mut items,
            "starred-issue",
            &s.provider,
            s.source_key,
            s.external_id,
            s.title,
        );
    }

    for t in inputs.today_tasks {
        if t.status != TaskStatus::Open {
            continue;
        }
        items.push(WipItem {
            id: format!("task:{}", t.id),
            source: WipSource::Task,
            title: t.title,
            subtitle: Some(t.scope.as_str().to_string()),
            nav_target: Some(AttentionNavTarget::Task {
                task_id: t.id.to_string(),
            }),
        });
    }

    for ws in inputs.active_workspaces {
        items.push(WipItem {
            id: format!("workspace:{}", ws.id),
            source: WipSource::Workspace,
            title: ws.name,
            subtitle: (!ws.repo_names.is_empty()).then(|| ws.repo_names.join(", ")),
            nav_target: Some(AttentionNavTarget::Workspace {
                workspace_id: ws.id.to_string(),
            }),
        });
    }

    items
}

/// One source's result, or nothing: one outage can't blank the list.
async fn safe<T, E: Display>(
    enabled: bool,
    label: &str,
    run: impl Future<Output = Result<Vec<T>, E>>,
) -> Vec<T> {
    if !enabled {
        return Vec::new();
    }
    run.await.unwrap_or_else(|e| {
        tracing::error!("[wip] {label} failed: {e}");
        Vec::new()
    })
}

/// The viewer's open issues carrying any of `labels`, across the repos
/// flagged for issue tracking. GitHub's `labels` filter is AND, so each label
/// is queried on its own.
async fn fetch_labeled_issues(
    db: &PgPool,
    gh: &GithubClient,
    labels: &[String],
) -> Result<Vec<IssueSummary>, String> {
    let (viewer, repos) = tokio::join!(gh.viewer(), list_issue_repos(db));
    let login = viewer.map_err(|e| e.to_string())?.login;
    let repos = repos.map_err(|e| e.to_string())?;
    let queries = repos.iter().flat_map(|repo| {
        let login = &login;
        labels.iter().map(move |label| async move {
            let filter = RepoIssuesFilter {
                assignee: Some(login.clone()),
                state: Some("open".into()),
                labels: Some(vec![label.clone()]),
            };
            gh.list_repo_issues(&repo.owner, &repo.repo, &filter)
                .await
                .unwrap_or_else(|e| {
                    tracing::error!(
                        "[wip] labeled issues ({}/{}) failed: {e}",
                        repo.owner,
                        repo.repo
                    );
                    Vec::new()
                })
        })
    });
    let mut seen = HashSet::new();
    Ok(join_all(queries)
        .await
        .into_iter()
        .flatten()
        .filter(|i| {
            seen.insert(issue_key(
                provider_name(i.provider),
                &i.source_key,
                &i.external_id,
            ))
        })
        .collect())
}

/// The enabled sources, ordered. A disabled or failing source contributes
/// nothing.
pub async fn get_wip_list(state: &AppState) -> Result<Vec<WipItem>, ApiError> {
    let db = state.db.pool()?;
    let today = local_day(Utc::now(), &Local);
    let (config, client) = tokio::join!(get_wip_config(&state.settings), github_client(state));
    let config = config.map_err(ApiError::internal)?;
    let sources = config.sources;
    let client = client.unwrap_or_else(|e| {
        tracing::error!("[wip] couldn't read the GitHub token: {e}");
        None
    });
    let gh = client.as_ref();
    let labels = &config.issue_labels;

    let (
        starred_prs,
        my_prs,
        reviews_in_progress,
        in_progress_issues,
        labeled_issues,
        starred_issues,
        today_tasks,
        active_workspaces,
    ) = tokio::join!(
        safe(sources.starred_prs, "starred PRs", list_pr_stars(db)),
        safe(sources.my_prs, "my open PRs", async {
            match gh {
                Some(gh) => gh.search("is:pr is:open author:@me").await,
                None => Ok(Vec::new()),
            }
        }),
        safe(sources.reviews, "guided reviews", async {
            list_guides(db, GUIDE_LIMIT)
                .await
                .map(|guides| guides.into_iter().filter(|g| !g.is_finished()).collect())
        }),
        safe(sources.issues, "in-progress issues", async {
            list_links(db, "github").await.map(|links| {
                links
                    .into_iter()
                    .filter(|l| l.local_status == IssueLocalStatus::InProgress)
                    .collect()
            })
        }),
        safe(!labels.is_empty(), "labeled issues", async {
            match gh {
                Some(gh) => fetch_labeled_issues(db, gh, labels).await,
                None => Ok(Vec::new()),
            }
        }),
        safe(
            sources.issues,
            "starred issues",
            list_issue_stars(db, "github")
        ),
        safe(sources.tasks, "today's tasks", async {
            let filter = TaskFilter {
                status: Some(TaskStatus::Open),
                target_date: Some(today),
                ..TaskFilter::default()
            };
            list_tasks(db, &filter).await
        }),
        safe(sources.workspaces, "active workspaces", async {
            list_workspaces(state, false).await.map(|all| {
                all.into_iter()
                    .filter(|w| w.status == WorkspaceStatus::Active)
                    .collect()
            })
        }),
    );

    Ok(build_wip_items(WipInputs {
        starred_prs,
        my_prs,
        reviews_in_progress,
        in_progress_issues,
        labeled_issues,
        starred_issues,
        today_tasks,
        active_workspaces,
    }))
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use sqlx::types::Json;
    use uuid::Uuid;
    use yarvis_db::Timestamp;

    use super::*;
    use crate::features::tasks::{TaskOwner, TaskReporter, TaskScope};

    fn labeled_issue(external_id: &str) -> IssueSummary {
        serde_json::from_value(json!({
            "provider": "github",
            "sourceKey": "me/app",
            "sourceLabel": "me/app",
            "externalId": external_id,
            "displayId": format!("#{external_id}"),
            "title": format!("Labeled {external_id}"),
            "url": format!("https://github.com/me/app/issues/{external_id}"),
            "state": "open",
            "author": "me",
            "assignees": ["me"],
            "labels": [{ "name": "in-progress", "color": null }],
            "createdAt": "2026-07-12T00:00:00Z",
            "updatedAt": "2026-07-12T00:00:00Z",
            "commentCount": 0
        }))
        .unwrap()
    }

    fn pr(number: i64) -> PrSummary {
        serde_json::from_value(json!({
            "number": number,
            "title": format!("PR {number}"),
            "url": format!("https://x/{number}"),
            "owner": "me",
            "repo": "app",
            "author": "me",
            "draft": false,
            "state": "open",
            "createdAt": "2026-07-12T00:00:00Z",
            "updatedAt": "2026-07-12T00:00:00Z"
        }))
        .unwrap()
    }

    fn star(number: i32) -> GithubStar {
        GithubStar {
            id: Uuid::new_v4(),
            owner: "me".into(),
            repo: "app".into(),
            number,
            title: Some(format!("Star {number}")),
            url: None,
            created_at: Timestamp::now(),
        }
    }

    fn link(external_id: &str) -> IssueLink {
        IssueLink {
            id: Uuid::new_v4(),
            provider: "github".into(),
            source_key: "me/app".into(),
            external_id: external_id.into(),
            title: Some(format!("Issue {external_id}")),
            url: None,
            local_status: IssueLocalStatus::InProgress,
            workspace_id: None,
            created_at: Timestamp::now(),
            updated_at: Timestamp::now(),
        }
    }

    fn issue_star(external_id: &str) -> IssueStar {
        IssueStar {
            id: Uuid::new_v4(),
            provider: "github".into(),
            source_key: "me/app".into(),
            external_id: external_id.into(),
            title: Some(format!("Issue {external_id}")),
            url: None,
            created_at: Timestamp::now(),
        }
    }

    fn task(status: TaskStatus) -> Task {
        Task {
            id: Uuid::new_v4(),
            title: "Task".into(),
            scope: TaskScope::Daily,
            status,
            target_date: None,
            notes: None,
            source_session_id: None,
            workspace_id: None,
            project_id: None,
            created_at: Timestamp::now(),
            completed_at: None,
            owner: TaskOwner::User,
            reporter: TaskReporter::User,
            reporter_name: None,
            reporter_workspace_id: None,
            stage: None,
            priority: None,
            due_at: None,
            progress: Json(Vec::new()),
            updated_at: Timestamp::now(),
        }
    }

    fn workspace() -> WorkspaceSummary {
        WorkspaceSummary {
            id: Uuid::new_v4(),
            name: "WS".into(),
            slug: "ws".into(),
            status: WorkspaceStatus::Active,
            root_path: "/tmp/ws".into(),
            summary: None,
            merged_pr_url: None,
            error: None,
            created_at: Timestamp::now(),
            updated_at: Timestamp::now(),
            archived_at: None,
            repo_names: vec!["app".into()],
            prs: Vec::new(),
            main_pr_number: None,
            last_active_at: None,
            code_in_container: false,
            factory_run: None,
        }
    }

    fn sources(items: &[WipItem]) -> Vec<WipSource> {
        items.iter().map(|i| i.source).collect()
    }

    fn ids(items: &[WipItem]) -> Vec<&str> {
        items.iter().map(|i| i.id.as_str()).collect()
    }

    #[test]
    fn orders_sources_by_priority_starred_prs_my_prs_issues_tasks_workspaces() {
        let items = build_wip_items(WipInputs {
            starred_prs: vec![star(1)],
            my_prs: vec![pr(2)],
            in_progress_issues: vec![link("10")],
            starred_issues: vec![issue_star("11")],
            today_tasks: vec![task(TaskStatus::Open)],
            active_workspaces: vec![workspace()],
            ..WipInputs::default()
        });
        use WipSource::*;
        assert_eq!(
            sources(&items),
            [StarredPr, Pr, Issue, Issue, Task, Workspace]
        );
    }

    #[test]
    fn lists_guided_reviews_in_progress_after_my_prs_opening_the_pr() {
        let step =
            json!({ "path": "a.ts", "startLine": null, "endLine": null, "explanation": "x" });
        let guide = PrGuide {
            id: Uuid::new_v4(),
            ref_key: "gh:o/r/3".into(),
            provider: "github".into(),
            title: Some("Add ordering".into()),
            url: None,
            head_sha: "a".into(),
            steps: Json(serde_json::from_value(json!([step, step, step])).unwrap()),
            graph: None,
            current_step: 1,
            created_at: Timestamp::now(),
            updated_at: Timestamp::now(),
        };
        let items = build_wip_items(WipInputs {
            my_prs: vec![pr(2)],
            reviews_in_progress: vec![guide],
            ..WipInputs::default()
        });
        assert_eq!(sources(&items), [WipSource::Pr, WipSource::Review]);
        assert_eq!(items[1].title, "Add ordering");
        assert_eq!(items[1].subtitle.as_deref(), Some("Step 2 of 3"));
        assert_eq!(
            serde_json::to_value(&items[1].nav_target).unwrap(),
            json!({ "type": "pr", "owner": "o", "repo": "r", "number": 3 })
        );
    }

    #[test]
    fn does_not_list_a_pr_that_is_both_mine_and_starred_twice() {
        let items = build_wip_items(WipInputs {
            starred_prs: vec![star(5)],
            my_prs: vec![pr(5)],
            ..WipInputs::default()
        });
        assert_eq!(sources(&items), [WipSource::StarredPr]);
    }

    #[test]
    fn does_not_list_an_issue_that_is_both_in_progress_and_starred_twice() {
        let items = build_wip_items(WipInputs {
            in_progress_issues: vec![link("7")],
            starred_issues: vec![issue_star("7")],
            ..WipInputs::default()
        });
        assert_eq!(items.len(), 1);
        assert_eq!(
            serde_json::to_value(&items[0].nav_target).unwrap(),
            json!({ "type": "issue", "provider": "github", "sourceKey": "me/app", "externalId": "7" })
        );
    }

    #[test]
    fn excludes_tasks_that_are_already_done() {
        let items = build_wip_items(WipInputs {
            today_tasks: vec![task(TaskStatus::Done)],
            ..WipInputs::default()
        });
        assert!(items.is_empty());
    }

    #[test]
    fn lists_labeled_issues_after_in_progress_ones() {
        let items = build_wip_items(WipInputs {
            in_progress_issues: vec![link("1")],
            labeled_issues: vec![labeled_issue("2")],
            ..WipInputs::default()
        });
        assert_eq!(
            ids(&items),
            ["issue:github:me/app:1", "labeled-issue:github:me/app:2"]
        );
    }

    #[test]
    fn does_not_list_an_issue_that_is_both_in_progress_and_labeled_twice() {
        let items = build_wip_items(WipInputs {
            in_progress_issues: vec![link("3")],
            labeled_issues: vec![labeled_issue("3")],
            ..WipInputs::default()
        });
        assert_eq!(ids(&items), ["issue:github:me/app:3"]);
    }
}
