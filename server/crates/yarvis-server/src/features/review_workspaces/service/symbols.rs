//! Go to definition and find references at a PR's head.

use std::sync::Arc;

use serde::Serialize;
use uuid::Uuid;

use super::reads::{cached_file_at, require_ready_pr};
use super::{ReviewDeps, ReviewResult, ReviewWorkspaceError, WORKTREE_READY};
use crate::AppState;
use crate::features::review_workspaces::cache::strings_size;
use crate::features::review_workspaces::definitions::{
    GrepResult, SymbolQuery, SymbolSearchError, SymbolSearchResult, grep_symbol,
    language_family_for_path, pick_definitions, pick_references,
};
use crate::features::review_workspaces::git::assert_safe_repo_path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SymbolSearchKind {
    Definitions,
    References,
}

/// What a definitions or references request asks.
#[derive(Debug, Clone)]
pub struct SymbolRequest {
    /// The file asking.
    pub path: String,
    pub symbol: String,
    pub line: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SymbolSearchRead {
    pub head_sha: String,
    #[serde(flatten)]
    pub result: SymbolSearchResult,
}

/// A search that ran out of time, kept out of the cache so the next try runs
/// it again.
enum SearchError {
    TimedOut(GrepResult),
    Failed(SymbolSearchError),
}

impl From<SymbolSearchError> for ReviewWorkspaceError {
    fn from(e: SymbolSearchError) -> Self {
        match e {
            SymbolSearchError::InvalidSymbol => Self::bad_request("invalid symbol"),
            SymbolSearchError::Failed => Self::internal("the search failed"),
        }
    }
}

/// Where a symbol is declared, or used, at the PR's head, found by `git grep`
/// over the commit. Waits for the checkout, since that is what puts every
/// head blob in the clone: the search and the read of the asking file then
/// never fetch. Definitions and references share one cached search per
/// symbol and language.
pub async fn review_symbol_search(
    state: &AppState,
    workspace_id: Uuid,
    pr_id: Uuid,
    kind: SymbolSearchKind,
    request: SymbolRequest,
    deps: &dyn ReviewDeps,
) -> ReviewResult<SymbolSearchRead> {
    assert_safe_repo_path(&request.path)?;
    let ready = require_ready_pr(state, workspace_id, pr_id, deps).await?;
    if ready.pr.worktree_status != WORKTREE_READY {
        return Err(ReviewWorkspaceError::conflict(format!(
            "the checkout is {}, not ready",
            ready.pr.worktree_status
        )));
    }
    let asking = cached_file_at(state, &ready, &ready.head_sha, &request.path, false).await?;
    let family = language_family_for_path(&request.path);
    let key = format!(
        "grep:{}:{}:{}:{}",
        ready.clone_path.display(),
        ready.head_sha,
        family.map_or_else(|| "*".to_string(), |f| format!("{f:?}")),
        request.symbol
    );
    let searched = state
        .review_workspaces
        .cache
        .get(
            &key,
            || async {
                let result = grep_symbol(
                    ready.runners.search.as_ref(),
                    &ready.clone_path,
                    &ready.head_sha,
                    &request.symbol,
                    family,
                )
                .await
                .map_err(SearchError::Failed)?;
                if result.timed_out {
                    return Err(SearchError::TimedOut(result));
                }
                Ok(result)
            },
            |result: &GrepResult| {
                strings_size(
                    result
                        .lines
                        .iter()
                        .flat_map(|line| [line.text.as_str(), line.path.as_str()]),
                )
            },
        )
        .await;
    let found = match searched {
        Ok(found) => found,
        Err(SearchError::TimedOut(result)) => Arc::new(result),
        Err(SearchError::Failed(e)) => return Err(e.into()),
    };
    let query = SymbolQuery {
        symbol: &request.symbol,
        path: &request.path,
        line: request.line,
        content: asking.as_ref().map(|f| f.content.as_str()),
    };
    let result = match kind {
        SymbolSearchKind::Definitions => pick_definitions(&found, &query),
        SymbolSearchKind::References => pick_references(&found, &query),
    };
    Ok(SymbolSearchRead {
        head_sha: ready.head_sha,
        result,
    })
}
