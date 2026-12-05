//! Finding PRs for the user to review, and getting one ready. Neither posts
//! anything to a PR: no comment, approval or review request.
//!
//! Ported from `sidecar/src/reviewPrep/tools.ts`.

use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Value, json};
use yarvis_llm::error::redact_secrets;
use yarvis_llm::generate::{Tool, ToolContext, ToolError, parse_input, tool};
use yarvis_llm::schema::{DRAFT_07, InputValidator};

use super::candidates::{CandidateQuery, CandidateSearch, find_review_candidates};
use super::deps::ReviewPrepDeps;
use super::service::prep_review;
use crate::AppState;
use crate::features::chat::tool_family::{Confirm, FamilyTool, ToolDeps, ToolFamily, ToolPolicy};
use crate::features::fencing::{fence, new_nonce, untrusted_warning};
use crate::features::pr::types::PrRef;
use crate::features::review_workspaces::service::ReviewWorkspaceError;

const OWNER_REPO: &str = r"^[A-Za-z0-9._-]{1,100}\/[A-Za-z0-9._-]{1,100}$";
const LOGIN: &str = "^[A-Za-z0-9](?:[A-Za-z0-9-]{0,38})$";

pub fn tools(deps: &ToolDeps) -> ToolFamily {
    let tools = build_review_prep_tools(deps.state.clone(), None);
    ToolFamily {
        tools: tools
            .into_iter()
            .map(|tool| {
                // Opens a review workspace, which clones the PR's code, and
                // spends a verification report on it. A heads-down pass runs
                // it without asking, since it only reaches registered repos
                // within budget.
                let confirm = if tool.spec().name == "prep_pr_review" {
                    Confirm::Destructive
                } else {
                    Confirm::Never
                };
                FamilyTool {
                    confirm,
                    ..FamilyTool::plain(tool)
                }
            })
            .collect(),
        ..ToolFamily::empty("prReview", ToolPolicy::Search)
    }
}

/// The tools; `search` replaces GitHub's search in tests.
pub fn build_review_prep_tools(
    state: AppState,
    search: Option<Arc<dyn CandidateSearch>>,
) -> Vec<Arc<dyn Tool>> {
    vec![
        find_review_candidates_tool(state.clone(), search),
        prep_pr_review_tool(state),
    ]
}

/// A tool whose input is checked against `schema`, then parsed as `T`.
fn checked_tool<T, F>(name: &str, description: &str, schema: Value, run: F) -> Arc<dyn Tool>
where
    T: serde::de::DeserializeOwned + Send + 'static,
    F: Fn(T, ToolContext) -> futures_util::future::BoxFuture<'static, Result<Value, ToolError>>
        + Send
        + Sync
        + 'static,
{
    let validator = InputValidator::new(&schema)
        .unwrap_or_else(|e| panic!("tool {name}: its input schema can't be checked: {e}"));
    tool(name, description, schema, move |input, context| {
        let parsed = validator
            .validate(&input)
            .map_err(ToolError::InvalidInput)
            .and_then(|()| parse_input::<T>(input));
        match parsed {
            Ok(parsed) => run(parsed, context),
            Err(error) => Box::pin(async move { Err(error) }),
        }
    })
}

fn string_list(description: &str, max: usize, pattern: &str) -> Value {
    json!({
        "description": description,
        "maxItems": max,
        "type": "array",
        "items": { "type": "string", "pattern": pattern },
    })
}

#[derive(Deserialize)]
struct FindInput {
    #[serde(default)]
    repos: Vec<String>,
    #[serde(default)]
    authors: Vec<String>,
    #[serde(default)]
    teams: Vec<String>,
}

fn find_review_candidates_tool(
    state: AppState,
    search: Option<Arc<dyn CandidateSearch>>,
) -> Arc<dyn Tool> {
    let schema = json!({
        "$schema": DRAFT_07,
        "type": "object",
        "properties": {
            "repos": string_list("Repos to watch, as owner/repo", 10, OWNER_REPO),
            "authors": string_list("GitHub logins whose PRs to include", 10, LOGIN),
            "teams": string_list("Teams whose review requests count, as org/team-slug", 5, OWNER_REPO),
        },
        "additionalProperties": false,
    });
    checked_tool(
        "find_review_candidates",
        "Open GitHub pull requests the user might review: review requests addressed to them, plus open PRs in the repos, by the authors, or requested of the teams given. Each comes with why it was found, whether it is a draft, its approvals and change requests, its size, the user's own last review, whether it is already in a review workspace, and how review prep last left it. The user's own PRs are left out. Reads only.",
        schema,
        move |input: FindInput, _ctx| {
            let state = state.clone();
            let search = search.clone();
            Box::pin(async move {
                let query = CandidateQuery {
                    repos: input.repos,
                    authors: input.authors,
                    teams: input.teams,
                };
                match find_review_candidates(&state, &query, search.as_deref()).await {
                    Ok(result) => {
                        // Titles are the PRs' authors' text, and the scout's picks
                        // become reviews a heads-down pass prepares without asking.
                        let nonce = new_nonce();
                        let candidates: Vec<Value> = result
                            .candidates
                            .into_iter()
                            .map(|mut c| {
                                c.title = fence(&c.title, &nonce, "pr-title");
                                serde_json::to_value(c).unwrap_or(Value::Null)
                            })
                            .collect();
                        Ok(json!({
                            "note": untrusted_warning(&nonce, "pr-title"),
                            "unavailable": result.unavailable,
                            "candidates": candidates,
                        }))
                    }
                    Err(e) => {
                        tracing::error!("[review-prep] could not find candidates: {e}");
                        Ok(json!({ "error": redact_secrets(&e) }))
                    }
                }
            })
        },
    )
}

#[derive(Deserialize)]
struct PrepInput {
    owner: String,
    repo: String,
    number: i64,
}

fn github_name_schema(description: &str) -> Value {
    json!({
        "allOf": [
            { "type": "string", "minLength": 1, "maxLength": 200 },
            { "type": "string", "pattern": "^[A-Za-z0-9._-]+$" },
        ],
        "description": description,
    })
}

fn prep_pr_review_tool(state: AppState) -> Arc<dyn Tool> {
    let schema = json!({
        "$schema": DRAFT_07,
        "type": "object",
        "properties": {
            "owner": github_name_schema("Repository owner"),
            "repo": github_name_schema("Repository name"),
            "number": {
                "type": "integer",
                "exclusiveMinimum": 0,
                "maximum": 9_007_199_254_740_991_i64,
                "description": "Pull request number",
            },
        },
        "required": ["owner", "repo", "number"],
        "additionalProperties": false,
    });
    checked_tool(
        "prep_pr_review",
        "Get a GitHub pull request ready for the user to review: open a review workspace for it (or use the one it is already in; a layer of a stack joins the workspace review prep opened for the stack), run the verification report, and once that ends raise an attention item with the verdict, the must-read files and an estimated review time. A run that fails still raises one. Answers at once with queued; the report runs in the background, spends money, and only a few run at a time. The other open layers of its stack are prepared with it, and listed as stack. When the user's limit of prepared PRs is reached, it answers backlogged with the PR's place in the backlog; a backlogged PR starts on its own once earlier ones are reviewed or dismissed, so don't call again for it. Answers already-preparing or already-prepared for a PR it has in hand, and needs-go-ahead for a repo the user hasn't registered, which it doesn't start. A large or over-budget PR is checked out but not verified until the user agrees in the workspace. Never runs the repo's setup script. Posts nothing to the PR.",
        schema,
        move |input: PrepInput, _ctx| {
            let state = state.clone();
            Box::pin(async move {
                let pr = PrRef::Github {
                    owner: input.owner,
                    repo: input.repo,
                    number: input.number,
                };
                let deps = ReviewPrepDeps::for_state(&state);
                match prep_review(&state, &pr, &deps).await {
                    Ok(result) => Ok(serde_json::to_value(result).unwrap_or(Value::Null)),
                    Err(e @ ReviewWorkspaceError::Refused { .. }) => {
                        Ok(json!({ "status": "error", "error": e.to_string() }))
                    }
                    Err(e) => {
                        tracing::error!("[review-prep] could not prepare a review: {e}");
                        Ok(json!({ "status": "error", "error": redact_secrets(&e.to_string()) }))
                    }
                }
            })
        },
    )
}
