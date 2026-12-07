//! Read-only tools letting the assistant answer questions about reviews in
//! progress ("where did I leave off", "what did I work out about that file")
//! from the guides and insights the review view has been building up.
//!
//! Nothing here writes. Progress through a guide belongs to the reviewer
//! moving through it in the UI, and an insight is a record of a question they
//! actually asked; the assistant reporting on either is useful, inventing
//! either is not.

use std::sync::Arc;

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use yarvis_llm::generate::{Tool, ToolError};
use yarvis_llm::schema::typed_tool;

use super::guides::{PrGuide, PrGuideStepKind, list_guides};
use super::insights::{PrInsight, search_insights};
use super::types::PrRef;
use crate::AppState;
use crate::features::chat::tool_family::{FamilyTool, ToolDeps, ToolFamily, ToolPolicy};
use crate::features::fencing::{fence, new_nonce, untrusted_warning};

/// A PR's title and its file paths come from the PR's author, and a guide
/// step's explanation and an insight's answer are model text written from
/// reading the PR, so all of them are fenced. An insight's question is the
/// user's own.
const PR_TEXT_TAG: &str = "pr-text";

/// `list_pr_reviews` and `search_pr_insights`, the read-only part of the
/// `prReview` family. Both may run on a scheduled task's turn.
pub fn tools(deps: &ToolDeps) -> ToolFamily {
    ToolFamily {
        tools: build_pr_review_tools(&deps.state)
            .into_iter()
            .map(|tool| FamilyTool {
                scheduled_task_ok: true,
                ..FamilyTool::plain(tool)
            })
            .collect(),
        ..ToolFamily::empty("prReview", ToolPolicy::Search)
    }
}

pub fn build_pr_review_tools(state: &AppState) -> Vec<Arc<dyn Tool>> {
    vec![
        list_pr_reviews(state.clone()),
        search_pr_insights(state.clone()),
    ]
}

// zod: limit int 1..50, includeFinished optional.
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct ListReviewsInput {
    #[schemars(range(min = 1, max = 50))]
    limit: Option<i64>,
    /// Include reviews already read to the end; defaults to false
    include_finished: Option<bool>,
}

fn list_pr_reviews(state: AppState) -> Arc<dyn Tool> {
    typed_tool(
        "list_pr_reviews",
        "List the pull request reviews the user has a guided reading order for, most recently read first, with how far through each they got. Use this to answer where they left off, or what they are in the middle of reviewing.",
        move |input: ListReviewsInput, _| {
            let state = state.clone();
            Box::pin(async move {
                let limit = in_range(input.limit, 1, 50, "limit")?.unwrap_or(20);
                let db = state.db.pool().map_err(failed)?;
                let guides = list_guides(db, limit).await.map_err(failed)?;
                let nonce = new_nonce();
                let reviews: Vec<Value> = guides
                    .iter()
                    .filter(|g| input.include_finished == Some(true) || !g.is_finished())
                    .map(|g| summarize_guide(g, &nonce))
                    .collect();
                Ok(json!({ "warning": untrusted_warning(&nonce, PR_TEXT_TAG), "reviews": reviews }))
            })
        },
    )
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct SearchInsightsInput {
    /// Matched against the question, the answer, and the file path
    #[schemars(length(min = 1, max = 200))]
    query: String,
    #[schemars(range(min = 1, max = 30))]
    limit: Option<i64>,
}

fn search_pr_insights(state: AppState) -> Arc<dyn Tool> {
    typed_tool(
        "search_pr_insights",
        "Search the notes the user recorded while reviewing code — the questions they asked about specific lines and the answers they got. Use this when they ask what they previously worked out about a piece of code, a file, or a pull request.",
        move |input: SearchInsightsInput, _| {
            let state = state.clone();
            Box::pin(async move {
                let len = input.query.chars().count();
                if !(1..=200).contains(&len) {
                    return Err(ToolError::InvalidInput(
                        "query must be 1 to 200 characters".into(),
                    ));
                }
                let limit = in_range(input.limit, 1, 30, "limit")?.unwrap_or(10);
                let db = state.db.pool().map_err(failed)?;
                let found = search_insights(db, &input.query, limit)
                    .await
                    .map_err(failed)?;
                let nonce = new_nonce();
                let insights: Vec<Value> =
                    found.iter().map(|i| summarize_insight(i, &nonce)).collect();
                Ok(
                    json!({ "warning": untrusted_warning(&nonce, PR_TEXT_TAG), "insights": insights }),
                )
            })
        },
    )
}

fn in_range(value: Option<i64>, min: i64, max: i64, name: &str) -> Result<Option<i64>, ToolError> {
    match value {
        Some(v) if !(min..=max).contains(&v) => Err(ToolError::InvalidInput(format!(
            "{name} must be between {min} and {max}"
        ))),
        other => Ok(other),
    }
}

fn failed(e: impl std::fmt::Display) -> ToolError {
    ToolError::Failed(e.to_string())
}

/// Where a guide points, plus how far through it the reviewer got.
fn summarize_guide(guide: &PrGuide, nonce: &str) -> Value {
    let parsed = PrRef::parse_key(&guide.ref_key);
    // Reported so the assistant can name the PR concretely rather than
    // paraphrasing a title that may not be unique.
    let (repo, number) = match &parsed {
        Some(PrRef::Github {
            owner,
            repo,
            number,
        }) => (json!(format!("{owner}/{repo}")), json!(number)),
        Some(PrRef::Azure {
            project,
            repo,
            pr_id,
            ..
        }) => (json!(format!("{project}/{repo}")), json!(pr_id)),
        None => (Value::Null, Value::Null),
    };
    let steps = &guide.steps.0;
    let current = usize::try_from(guide.current_step)
        .ok()
        .and_then(|i| steps.get(i));
    let current_step = current.map_or(Value::Null, |step| {
        json!({
            "path": fence(&step.path, nonce, PR_TEXT_TAG),
            "startLine": step.start_line,
            "explanation": fence(&step.explanation, nonce, PR_TEXT_TAG),
            // What sort of stop it is, so "where did I leave off" can say the
            // reader is parked on a sanity check rather than on code to read.
            "kind": step.kind.unwrap_or(PrGuideStepKind::Walkthrough),
            "covers": step.covers.as_ref().map_or(0, Vec::len),
        })
    });
    let flagged: usize = steps
        .iter()
        .map(|s| s.findings.as_ref().map_or(0, Vec::len))
        .sum();
    json!({
        "pullRequest": guide
            .title
            .as_deref()
            .map_or_else(|| guide.ref_key.clone(), |t| fence(t, nonce, PR_TEXT_TAG)),
        "url": guide.url,
        "provider": guide.provider,
        "repo": repo,
        "number": number,
        "progress": format!("step {} of {}", guide.current_step + 1, steps.len()),
        "finished": guide.is_finished(),
        "currentStep": current_step,
        // Problems the guide flagged across the whole tour, read or not.
        "flagged": flagged,
        "startedAt": guide.created_at,
        "lastReadAt": guide.updated_at,
    })
}

fn summarize_insight(insight: &PrInsight, nonce: &str) -> Value {
    let pull_request = match PrRef::parse_key(&insight.ref_key) {
        Some(PrRef::Github {
            owner,
            repo,
            number,
        }) => format!("{owner}/{repo}#{number}"),
        Some(PrRef::Azure {
            project,
            repo,
            pr_id,
            ..
        }) => format!("{project}/{repo}!{pr_id}"),
        None => insight.ref_key.clone(),
    };
    json!({
        "id": insight.id,
        "pullRequest": pull_request,
        "location": fence(
            &format!("{}:{}-{}", insight.path, insight.start_line, insight.end_line),
            nonce,
            PR_TEXT_TAG,
        ),
        "question": insight.question,
        "answer": fence(&insight.answer, nonce, PR_TEXT_TAG),
        "posted": insight.posted_at.is_some(),
        "recordedAt": insight.created_at,
    })
}
