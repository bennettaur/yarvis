//! The in-flight sources beside GitHub's own PRs and reviews: Azure DevOps
//! PRs, tickets, stars and guided reviews.

use futures_util::future::join_all;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use tokio::time::timeout;
use yarvis_forge::azure::{AzurePrSummary, ClientError};
use yarvis_forge::github::{
    ClientError as GithubClientError, FailureReason, GithubClient, RepoIssuesFilter,
};
use yarvis_forge::types::issues::{IssueProvider, IssueSummary};
use yarvis_forge::types::pr::PrRef;
use yarvis_llm::error::redact_secrets;

use super::service::{DanglingItem, DanglingKind, my_pr_reason};
use crate::AppState;
use crate::features::attention::nav_target::{AttentionNavTarget, pr_nav_target};
use crate::features::azure::{AzureGate, azure_client_for, azure_credentials};
use crate::features::github::reviewing::ReviewingError;
use crate::features::issues::clients::{BoardsUnavailable, JiraUnavailable, TrackerCredentials};
use crate::features::issues::service::{IssueLink, IssueStar, list_issue_repos};
use crate::features::pr::guides::list_guides;
use crate::features::review_workspaces::kickoff::short_pr_name;

type Items = Result<Vec<DanglingItem>, String>;

/// How many of the most recently touched guides are checked for being unfinished.
const GUIDE_LIMIT: i64 = 50;

pub(super) fn issue_key(provider: &str, source_key: &str, external_id: &str) -> String {
    format!("issue:{provider}:{source_key}:{external_id}")
}

pub(super) fn pr_item(
    pr: &PrRef,
    kind: DanglingKind,
    title: Option<String>,
    reason: &str,
) -> DanglingItem {
    let place = match pr {
        PrRef::Github {
            owner,
            repo,
            number,
        } => format!("{owner}/{repo} #{number}"),
        PrRef::Azure {
            project,
            repo,
            pr_id,
            ..
        } => format!("{project}/{repo} #{pr_id}"),
    };
    let name = title.unwrap_or_else(|| place.clone());
    DanglingItem {
        nav_target: Some(pr_nav_target(pr)),
        subtitle: Some(place),
        name: Some(name.clone()),
        ..DanglingItem::new(
            pr.key(),
            kind,
            format!("{} {name}", short_pr_name(pr)),
            reason,
        )
    }
}

fn issue_item(
    kind: DanglingKind,
    (provider, source_key, external_id): (String, String, String),
    title: Option<String>,
    url: Option<String>,
    reason: &str,
) -> DanglingItem {
    // A JIRA key already starts with its project.
    let place = if provider == "jira" {
        external_id.clone()
    } else {
        format!("{source_key} #{external_id}")
    };
    let key = issue_key(&provider, &source_key, &external_id);
    DanglingItem {
        subtitle: Some(place.clone()),
        url: url.filter(|u| !u.is_empty()),
        nav_target: Some(AttentionNavTarget::Issue {
            provider,
            source_key,
            external_id,
        }),
        ..DanglingItem::new(key, kind, title.unwrap_or(place), reason)
    }
}

fn summary_item(issue: IssueSummary, reason: &str) -> DanglingItem {
    let provider = match issue.provider {
        IssueProvider::Github => "github",
        IssueProvider::Jira => "jira",
        IssueProvider::Azure => "azure",
    };
    let updated_at = issue.updated_at;
    let item = issue_item(
        DanglingKind::Issue,
        (provider.into(), issue.source_key, issue.external_id),
        Some(issue.title),
        Some(issue.url),
        reason,
    );
    DanglingItem {
        updated_at: Some(updated_at),
        ..item
    }
}

/// Issues the user marked as started in Yarvis, on any tracker.
pub(super) async fn started_issues(db: &PgPool) -> sqlx::Result<Vec<DanglingItem>> {
    let links: Vec<IssueLink> = sqlx::query_as(
        "SELECT * FROM issue_links WHERE local_status = 'in_progress' ORDER BY updated_at DESC",
    )
    .fetch_all(db)
    .await?;
    Ok(links
        .into_iter()
        .map(|l| {
            let reason = "issue you started work on";
            let id = (l.provider, l.source_key, l.external_id);
            DanglingItem {
                updated_at: Some(l.updated_at.to_js_string()),
                ..issue_item(DanglingKind::Issue, id, l.title, l.url, reason)
            }
        })
        .collect())
}

pub(super) async fn starred_issues(db: &PgPool) -> sqlx::Result<Vec<DanglingItem>> {
    let stars: Vec<IssueStar> =
        sqlx::query_as("SELECT * FROM issue_stars ORDER BY created_at DESC")
            .fetch_all(db)
            .await?;
    Ok(stars
        .into_iter()
        .map(|s| {
            let id = (s.provider, s.source_key, s.external_id);
            issue_item(
                DanglingKind::StarredIssue,
                id,
                s.title,
                s.url,
                "issue you starred",
            )
        })
        .collect())
}

pub(super) async fn starred_prs(db: &PgPool) -> sqlx::Result<Vec<DanglingItem>> {
    let (github, azure) = tokio::try_join!(
        crate::features::github::service::list_stars(db),
        crate::features::azure::service::list_stars(db),
    )?;
    let github = github.into_iter().map(|s| {
        let pr = PrRef::Github {
            owner: s.owner,
            repo: s.repo,
            number: s.number.into(),
        };
        (pr, s.title)
    });
    let azure = azure.into_iter().map(|s| {
        let pr = PrRef::Azure {
            org: s.org,
            project: s.project,
            repo: s.repo,
            pr_id: s.pr_id.into(),
        };
        (pr, s.title)
    });
    Ok(github
        .chain(azure)
        .map(|(pr, title)| pr_item(&pr, DanglingKind::StarredPr, title, "PR you starred"))
        .collect())
}

/// Guided reviews the user hasn't read to the end.
pub(super) async fn guided_reviews(db: &PgPool) -> sqlx::Result<Vec<DanglingItem>> {
    let guides = list_guides(db, GUIDE_LIMIT).await?;
    Ok(guides
        .into_iter()
        .filter(|g| !g.is_finished())
        .filter_map(|g| {
            let pr = PrRef::parse_key(&g.ref_key)?;
            let step = format!("Step {} of {}", g.current_step + 1, g.steps.len());
            Some(DanglingItem {
                subtitle: Some(step),
                updated_at: Some(g.updated_at.to_js_string()),
                ..pr_item(
                    &pr,
                    DanglingKind::GuidedReview,
                    g.title,
                    "a guided review you haven't read to the end",
                )
            })
        })
        .collect())
}

/// The viewer's open issues carrying any of `labels`, across the repos
/// flagged for issue tracking, one result per query. GitHub's `labels` filter
/// is AND, so each label is queried on its own.
pub(super) async fn labeled_issues(
    state: &AppState,
    db: &PgPool,
    gh: &GithubClient,
    labels: &[String],
    refresh: bool,
) -> Vec<Items> {
    if labels.is_empty() {
        return Vec::new();
    }
    let viewer = ask_github(state, "login", async {
        gh.viewer().await.map_err(ReviewingError::Github)
    });
    let (viewer, repos) = tokio::join!(viewer, list_issue_repos(db));
    let (login, repos) = match (viewer, repos) {
        (Ok(viewer), Ok(repos)) => (viewer.login, repos),
        (Err(e), _) => return vec![Err(e)],
        (_, Err(e)) => return vec![Err(read_failed(&e))],
    };
    let queries = repos.iter().flat_map(|repo| {
        let login = &login;
        labels.iter().map(move |label| async move {
            let (owner, name) = (&repo.owner, &repo.repo);
            let question = format!("{owner}/{name} issues labeled {label:?}");
            let filter = RepoIssuesFilter {
                assignee: Some(login.clone()),
                state: Some("open".into()),
                labels: Some(vec![label.clone()]),
            };
            let reason = "issue assigned to you with a label you use for work in progress";
            let account = [Some(login.as_str())];
            ask_provider(state, &question, &account, refresh, async {
                let issues = gh.list_repo_issues(owner, name, &filter).await?;
                Ok::<_, GithubClientError>(
                    issues
                        .into_iter()
                        .map(|i| summary_item(i, reason))
                        .collect(),
                )
            })
            .await
        })
    });
    join_all(queries).await
}

fn azure_item(pr: AzurePrSummary, kind: DanglingKind, reason: &str) -> DanglingItem {
    let identity = PrRef::Azure {
        org: pr.org,
        project: pr.project,
        repo: pr.repo,
        pr_id: pr.pr_id,
    };
    DanglingItem {
        url: Some(pr.url),
        ..pr_item(&identity, kind, Some(pr.title), reason)
    }
}

/// What the list says about a read whose error is only for the log, since it can
/// carry the secret store's or the database's own text.
pub(super) fn read_failed(e: &dyn std::fmt::Display) -> String {
    tracing::warn!("[in-flight] a read failed: {e}");
    "read failed, see the server log".into()
}

/// A GitHub read whose answer isn't kept, held to the same limit as
/// [`ask_provider`]. GitHub's own words can quote text other people wrote, so
/// they are only logged.
pub(super) async fn ask_github<T>(
    state: &AppState,
    question: &str,
    read: impl Future<Output = Result<T, ReviewingError>>,
) -> Result<T, String> {
    let (reason, detail) = match timeout(state.digest.provider_timeout, read).await {
        Ok(Ok(answer)) => return Ok(answer),
        Ok(Err(ReviewingError::Db(e))) => return Err(read_failed(&e)),
        Ok(Err(ReviewingError::Github(e))) => {
            let reason = match e.reason() {
                Some(FailureReason::Unauthorized) => "token rejected",
                Some(FailureReason::RateLimited) => "rate limit reached",
                Some(FailureReason::SsoRequired) => "token not authorized for SSO",
                Some(FailureReason::MissingPermission) => "token is missing a permission",
                _ => "request failed",
            };
            (reason, e.to_string())
        }
        Err(_) => (NO_ANSWER, NO_ANSWER.into()),
    };
    let detail = redact_secrets(&detail);
    tracing::warn!("[in-flight] couldn't read your github {question}: {detail}");
    Err(reason.into())
}

const NO_ANSWER: &str = "no answer in time";

/// One question to a provider, held to `State::provider_timeout` and
/// answered from the last time it was asked while that stands. `account` names
/// whose answer it is, so new credentials never show the old account's work.
/// The error can carry the provider's own text, so it is only logged.
async fn ask_provider<E: std::fmt::Display>(
    state: &AppState,
    question: &str,
    account: &[Option<&str>],
    refresh: bool,
    call: impl Future<Output = Result<Vec<DanglingItem>, E>>,
) -> Items {
    let answers = &state.digest.answers;
    // Hashed, since an account is named by its token.
    let key = crate::features::hex(&Sha256::digest(format!("{question} {account:?}")));
    if refresh {
        answers.forget(&key);
    }
    let fetch = || async {
        match timeout(state.digest.provider_timeout, call).await {
            Ok(answer) => answer.map_err(|e| e.to_string()),
            Err(_) => Err(NO_ANSWER.into()),
        }
    };
    let context = format!("[in-flight] couldn't read your {question}");
    let answer = answers.get(&key, fetch, &context).await;
    answer.ok_or_else(|| "request failed".into())
}

/// The user's active Azure DevOps PRs, and ones waiting on their review.
/// Empty when Azure DevOps isn't set up.
pub(super) async fn azure_prs(
    state: &AppState,
    mine: bool,
    reviews: bool,
    refresh: bool,
) -> Vec<Items> {
    if !mine && !reviews {
        return Vec::new();
    }
    let credentials = match azure_credentials(state).await {
        Ok(credentials) => credentials,
        Err(e) => return vec![Err(read_failed(&e))],
    };
    let az = match azure_client_for(state, &credentials) {
        Ok(az) => az,
        Err(AzureGate::MissingToken | AzureGate::MissingOrgUrl) => return Vec::new(),
        Err(AzureGate::InvalidOrgUrl) => return vec![Err("invalid organization URL".into())],
    };
    let account = [credentials.0.as_deref(), credentials.1.as_deref()];
    let my_prs = async {
        if !mine {
            return Ok(Vec::new());
        }
        ask_provider(state, "azure devops PRs", &account, refresh, async {
            let prs = az.search("mine", None).await?;
            Ok::<_, ClientError>(
                prs.into_iter()
                    .map(|pr| {
                        let reason = my_pr_reason(pr.draft);
                        azure_item(pr, DanglingKind::MyPr, reason)
                    })
                    .collect(),
            )
        })
        .await
    };
    let requested = async {
        if !reviews {
            return Ok(Vec::new());
        }
        // The author's name is free text, so unlike a GitHub login it stays out
        // of the reason, which models read unfenced.
        let reason = "review requested from you";
        ask_provider(state, "azure devops reviews", &account, refresh, async {
            let prs = az.review_requests().await?;
            Ok::<_, ClientError>(
                prs.into_iter()
                    .map(|pr| azure_item(pr, DanglingKind::ReviewRequested, reason))
                    .collect(),
            )
        })
        .await
    };
    let (my_prs, requested) = tokio::join!(my_prs, requested);
    vec![my_prs, requested]
}

const ASSIGNED: &str = "ticket assigned to you and in progress";

/// JIRA tickets assigned to the user and in progress. None when JIRA
/// isn't set up.
pub(super) async fn jira_issues(state: &AppState, wanted: bool, refresh: bool) -> Items {
    if !wanted {
        return Ok(Vec::new());
    }
    let creds = TrackerCredentials::read(state)
        .await
        .map_err(|e| read_failed(&e.error))?;
    let client = match creds.jira(state) {
        Ok(client) => client,
        Err(JiraUnavailable::InvalidBaseUrl) => return Err("invalid base URL".into()),
        Err(_) => return Ok(Vec::new()),
    };
    let account = [
        creds.jira_base_url.as_deref(),
        creds.jira_email.as_deref(),
        creds.jira_api_token.as_deref(),
    ];
    let issues = ask_provider(state, "jira tickets", &account, refresh, async {
        let issues = client.in_progress_assigned_to_me().await?;
        Ok::<_, ClientError>(
            issues
                .into_iter()
                .map(|i| summary_item(i, ASSIGNED))
                .collect(),
        )
    });
    issues.await
}

/// Azure Boards work items assigned to the user and in progress. None
/// when Azure DevOps isn't set up.
pub(super) async fn boards_issues(state: &AppState, wanted: bool, refresh: bool) -> Items {
    if !wanted {
        return Ok(Vec::new());
    }
    let creds = TrackerCredentials::read(state)
        .await
        .map_err(|e| read_failed(&e.error))?;
    let client = match creds.boards(state) {
        Ok(client) => client,
        Err(BoardsUnavailable::InvalidOrgUrl) => return Err("invalid organization URL".into()),
        Err(_) => return Ok(Vec::new()),
    };
    let account = [
        creds.azure_devops_org_url.as_deref(),
        creds.azure_devops_token.as_deref(),
    ];
    let issues = ask_provider(state, "azure boards tickets", &account, refresh, async {
        // Which states count as in progress differs by project, so the query
        // can't ask for them.
        let issues = client.assigned_to_me().await?;
        Ok::<_, ClientError>(
            issues
                .into_iter()
                .filter(|i| i.status_category.as_deref() == Some("in_progress"))
                .map(|i| summary_item(i, ASSIGNED))
                .collect(),
        )
    });
    issues.await
}
