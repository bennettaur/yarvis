//! The PRs the review scout chooses from: review requests addressed to the
//! user (the PRs tab's "Needs review" search), and open PRs in repos, by
//! people, or requested of teams the scout was told to watch. Each comes with
//! why it was found and what deciding whether to review it needs: draft,
//! approvals, size, the user's own last review, and whether it is already in
//! a review workspace. Which to pick is the scout's call, by its prompt.
//!
//! Ported from `sidecar/src/reviewPrep/candidates.ts`.

use std::collections::{HashMap, HashSet};

use async_trait::async_trait;
use futures_util::future::join_all;
use serde::Serialize;
use serde_json::Value;

use crate::AppState;
use crate::features::github::config::get_github_pr_config;
use crate::features::github::github_client;
use crate::features::pr::types::PrRef;
use crate::features::review_workspaces::service::{WORKSPACE_ACTIVE, list_review_workspaces};
use yarvis_forge::github::{GithubClient, ReviewCandidate};

#[derive(Debug, Clone, Default)]
pub struct CandidateQuery {
    /// `owner/repo`.
    pub repos: Vec<String>,
    /// GitHub logins.
    pub authors: Vec<String>,
    /// `org/team-slug`.
    pub teams: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CandidateReason {
    ReviewRequested,
    WatchedRepo,
    WatchedAuthor,
    Team,
}

impl CandidateReason {
    fn as_str(self) -> &'static str {
        match self {
            Self::ReviewRequested => "review-requested",
            Self::WatchedRepo => "watched-repo",
            Self::WatchedAuthor => "watched-author",
            Self::Team => "team",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Candidate {
    pub pr: String,
    pub owner: String,
    pub repo: String,
    pub number: i64,
    /// Written by the PR's author.
    pub title: String,
    pub author: String,
    pub url: String,
    pub draft: bool,
    pub reasons: Vec<CandidateReason>,
    pub approvals: i64,
    pub changes_requested: i64,
    pub review_decision: Value,
    pub changed_lines: i64,
    pub changed_files: i64,
    /// The user's own latest verdict on it, if they gave one.
    pub my_last_review: Value,
    pub in_review_workspace: bool,
    /// How review prep last left it, if it prepared it.
    pub prep_state: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[async_trait]
pub trait CandidateSearch: Send + Sync {
    async fn viewer(&self) -> Result<String, String>;
    async fn search_review_candidates(
        &self,
        query: &str,
        viewer: &str,
    ) -> Result<Vec<ReviewCandidate>, String>;
}

/// Most PRs one search returns.
const SEARCH_LIMIT: i64 = 30;

struct GithubSearch(GithubClient);

#[async_trait]
impl CandidateSearch for GithubSearch {
    async fn viewer(&self) -> Result<String, String> {
        self.0
            .viewer()
            .await
            .map(|v| v.login)
            .map_err(|e| e.to_string())
    }

    async fn search_review_candidates(
        &self,
        query: &str,
        viewer: &str,
    ) -> Result<Vec<ReviewCandidate>, String> {
        self.0
            .search_review_candidates(query, viewer, SEARCH_LIMIT)
            .await
            .map_err(|e| e.to_string())
    }
}

/// Most PRs one call returns; the scout picks a handful.
const MAX_CANDIDATES: usize = 50;

pub struct CandidateResult {
    pub candidates: Vec<Candidate>,
    pub unavailable: Vec<String>,
}

pub async fn find_review_candidates(
    state: &AppState,
    query: &CandidateQuery,
    search: Option<&dyn CandidateSearch>,
) -> Result<CandidateResult, String> {
    let github;
    let client: &dyn CandidateSearch = match search {
        Some(search) => search,
        None => match github_client(state).await? {
            Some(gh) => {
                github = GithubSearch(gh);
                &github
            }
            None => {
                return Ok(CandidateResult {
                    candidates: Vec::new(),
                    unavailable: vec!["github (not signed in)".into()],
                });
            }
        },
    };
    let login = client.viewer().await?;
    let review_query = get_github_pr_config(&state.settings)
        .await
        .map_err(|e| e.to_string())?
        .review_query;
    let open = "is:pr is:open archived:false";
    let searches: Vec<(CandidateReason, String)> =
        std::iter::once((CandidateReason::ReviewRequested, review_query))
            .chain(query.repos.iter().map(|r| {
                (
                    CandidateReason::WatchedRepo,
                    format!("{open} repo:{r} -author:@me"),
                )
            }))
            .chain(
                query
                    .authors
                    .iter()
                    .map(|a| (CandidateReason::WatchedAuthor, format!("{open} author:{a}"))),
            )
            .chain(query.teams.iter().map(|t| {
                (
                    CandidateReason::Team,
                    format!("{open} team-review-requested:{t}"),
                )
            }))
            .collect();

    let login = login.as_str();
    let results = join_all(searches.iter().map(|(reason, q)| async move {
        match client.search_review_candidates(q, login).await {
            Ok(prs) => (*reason, Some(prs)),
            Err(e) => {
                tracing::error!("[review-prep] candidate search failed ({q}): {e}");
                (*reason, None)
            }
        }
    }))
    .await;

    let mut unavailable = Vec::new();
    let mut order: Vec<String> = Vec::new();
    let mut by_key: HashMap<String, Candidate> = HashMap::new();
    for (reason, prs) in results {
        let Some(prs) = prs else {
            unavailable.push(format!("the {} search", reason.as_str()));
            continue;
        };
        for found in prs {
            let summary = &found.involvement.summary;
            if summary.author == login || summary.state != "open" {
                continue;
            }
            let key = PrRef::Github {
                owner: summary.owner.clone(),
                repo: summary.repo.clone(),
                number: summary.number,
            }
            .key();
            if let Some(seen) = by_key.get_mut(&key) {
                if !seen.reasons.contains(&reason) {
                    seen.reasons.push(reason);
                }
                continue;
            }
            order.push(key.clone());
            by_key.insert(
                key,
                Candidate {
                    pr: format!("{}/{}#{}", summary.owner, summary.repo, summary.number),
                    owner: summary.owner.clone(),
                    repo: summary.repo.clone(),
                    number: summary.number,
                    title: summary.title.clone(),
                    author: summary.author.clone(),
                    url: summary.url.clone(),
                    draft: summary.draft,
                    reasons: vec![reason],
                    approvals: found.approvals,
                    changes_requested: found.changes_requested,
                    review_decision: serde_json::to_value(found.review_decision)
                        .unwrap_or(Value::Null),
                    changed_lines: found.changed_lines,
                    changed_files: found.changed_files,
                    my_last_review: found
                        .involvement
                        .my_review_states
                        .last()
                        .and_then(|s| serde_json::to_value(s).ok())
                        .unwrap_or(Value::Null),
                    in_review_workspace: false,
                    prep_state: None,
                    created_at: summary.created_at.clone(),
                    updated_at: summary.updated_at.clone(),
                },
            );
        }
    }

    if !order.is_empty() {
        let db = state.db.pool().map_err(|e| e.to_string())?;
        let in_workspace: HashSet<String> = list_review_workspaces(db, false)
            .await
            .map_err(|e| e.to_string())?
            .into_iter()
            .filter(|ws| ws.workspace.status == WORKSPACE_ACTIVE)
            .flat_map(|ws| ws.prs.into_iter().map(|pr| pr.0.ref_key))
            .collect();
        let preps: Vec<(String, String)> =
            sqlx::query_as("SELECT ref_key, state FROM review_preps WHERE ref_key = ANY($1)")
                .bind(&order)
                .fetch_all(db)
                .await
                .map_err(|e| e.to_string())?;
        let prep_state: HashMap<String, String> = preps.into_iter().collect();
        for (key, candidate) in &mut by_key {
            candidate.in_review_workspace = in_workspace.contains(key);
            candidate.prep_state = prep_state.get(key).cloned();
        }
    }

    let mut candidates: Vec<Candidate> =
        order.iter().filter_map(|key| by_key.remove(key)).collect();
    // Stable, so PRs updated at the same time keep the order they were found in.
    candidates.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    candidates.truncate(MAX_CANDIDATES);
    Ok(CandidateResult {
        candidates,
        unavailable,
    })
}
