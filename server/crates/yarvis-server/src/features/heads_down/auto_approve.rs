//! When the decision model may approve an MCP call a heads-down pass would
//! otherwise queue for the user.
//!
//! Two things have to agree:
//!
//! - The user's own answers to approvals of this tool on the Heads down page:
//!   they approved this exact call before, or their last few answers for the
//!   tool were all approvals. Read from the approval rows themselves, which
//!   only the page writes, rather than from decision memory, which a chat turn
//!   or a pass's own `ask_user` question can add to. An approval made here is
//!   recorded as the decision model's, so it never counts as the user's.
//! - The decision model: judged against the user's own words for this run,
//!   the call fits and is neither risky nor destructive.
//!
//! The user's comments on work streams count towards neither. They can only
//! take an approval back (`comment_veto`).
//!
//! A tool with a call already waiting for the user is left to them.
//!
//! Only MCP tools, as with chat auto mode: a built-in that asks is one whose
//! answer must come from the user.

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{Duration, Utc};
use serde_json::Value;
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;
use yarvis_llm::complexity::ModelSelection;
use yarvis_llm::decision::{DecisionModelConfig, resolve_decision_model};
use yarvis_llm::types::Message;

use super::comment_veto::{CommentsForCall, comments_for_call, comments_object};
use super::service::hash_args;
use crate::AppState;
use crate::features::chat::tool_review::{ToolReviewOutcome, review_tool_call};
use crate::features::llm::{get_decision_model_config, provider_context};
use crate::features::mcp::chat_tools::ReviewCall;

/// The question an approval asks.
pub fn approval_question(tool: &str) -> String {
    format!("Heads-down mode wants to run {tool}.")
}

/// At most this much of an approval's arguments goes into its question, and so into memory.
const MAX_ARGS_IN_SITUATION: usize = 500;

pub fn approval_situation(tool: &str, args: &Value) -> String {
    let json = serde_json::to_string(args).unwrap_or_else(|_| "null".into());
    // Cut as JavaScript's `slice` cut it, in UTF-16 units.
    let units: Vec<u16> = json.encode_utf16().take(MAX_ARGS_IN_SITUATION).collect();
    format!(
        "A heads-down pass called {tool} with {}",
        String::from_utf16_lossy(&units)
    )
}

/// How many of the user's latest answers for a tool must all be approvals.
/// One yes says little about the next call; several in a row with no no say
/// the user makes this call as a matter of course.
pub const CONSISTENT_APPROVALS: i64 = 3;

/// Answers older than this no longer speak for the user.
const PRECEDENT_WINDOW_DAYS: i64 = 90;

// The user's own answers to approvals of one tool, newest first. Answers by
// the decision model, and questions that aren't approvals, never count. Nor
// does an approval of another definition of the tool, though a denial does.
macro_rules! user_answers {
    ($extra:literal) => {
        concat!(
            "SELECT choice FROM heads_down_questions
             WHERE kind = 'approval' AND status = 'answered' AND action = $1
               AND answered_by IS DISTINCT FROM 'decision-model' AND answered_at >= $2
               AND (choice IS DISTINCT FROM 'approve' OR tool_hash IS NOT DISTINCT FROM $4)",
            $extra,
            " ORDER BY answered_at DESC LIMIT $3"
        )
    };
}

/// Whether the user's own approval answers say they make this call: their
/// newest answer for these exact arguments was an approval, or, with none,
/// their last few answers for the tool were all approvals. Any denial among
/// those answers is a no.
pub async fn user_approved_before(
    db: &PgPool,
    tool: &str,
    tool_hash: Option<&str>,
    args: &Value,
) -> sqlx::Result<bool> {
    let since = Utc::now() - Duration::days(PRECEDENT_WINDOW_DAYS);
    let same_call: Option<Option<String>> =
        sqlx::query_scalar(user_answers!(" AND args_hash = $5"))
            .bind(tool)
            .bind(since)
            .bind(1_i64)
            .bind(tool_hash)
            .bind(hash_args(args))
            .fetch_optional(db)
            .await?;
    if let Some(choice) = same_call {
        return Ok(choice.as_deref() == Some("approve"));
    }
    let latest: Vec<Option<String>> = sqlx::query_scalar(user_answers!(""))
        .bind(tool)
        .bind(since)
        .bind(CONSISTENT_APPROVALS)
        .bind(tool_hash)
        .fetch_all(db)
        .await?;
    Ok(latest.len() as i64 == CONSISTENT_APPROVALS
        && latest.iter().all(|c| c.as_deref() == Some("approve")))
}

/// Any call to the tool counts, since a retry can word its arguments differently.
async fn has_open_approval(db: &PgPool, tool: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM heads_down_questions
         WHERE kind = 'approval' AND status = 'open' AND action = $1)",
    )
    .bind(tool)
    .fetch_one(db)
    .await
}

/// The decision model calls, replaceable so a test needs no model.
#[async_trait]
pub trait ReviewDeps: Send + Sync {
    async fn settings(&self) -> DecisionModelConfig;
    /// The saved decision model when it is still usable.
    async fn resolve_model(&self, saved: Option<&ModelSelection>) -> Option<ModelSelection>;
    async fn review(
        &self,
        selection: &ModelSelection,
        call: &ReviewCall,
        user_request: &str,
        cancel: CancellationToken,
    ) -> ToolReviewOutcome;
    /// Whether the user's comments object to a call the review approved. True
    /// as well when that can't be checked.
    async fn comments_object(
        &self,
        selection: &ModelSelection,
        call: &ReviewCall,
        comments: &[String],
        cancel: CancellationToken,
    ) -> bool;
}

/// The real decision model, through the user's settings and providers.
pub struct LlmReviewDeps(pub AppState);

#[async_trait]
impl ReviewDeps for LlmReviewDeps {
    async fn settings(&self) -> DecisionModelConfig {
        // A settings file that can't be read leaves auto approval off.
        get_decision_model_config(&self.0.settings)
            .await
            .unwrap_or_default()
    }

    async fn resolve_model(&self, saved: Option<&ModelSelection>) -> Option<ModelSelection> {
        let ctx = provider_context(&self.0.secrets, &self.0.settings)
            .await
            .ok()?;
        resolve_decision_model(&ctx, saved)
    }

    async fn review(
        &self,
        selection: &ModelSelection,
        call: &ReviewCall,
        user_request: &str,
        cancel: CancellationToken,
    ) -> ToolReviewOutcome {
        match provider_context(&self.0.secrets, &self.0.settings).await {
            Ok(ctx) => review_tool_call(&ctx, selection, call, user_request, cancel).await,
            Err(_) => ToolReviewOutcome {
                approved: false,
                reason: "the review failed".into(),
            },
        }
    }

    async fn comments_object(
        &self,
        selection: &ModelSelection,
        call: &ReviewCall,
        comments: &[String],
        cancel: CancellationToken,
    ) -> bool {
        match provider_context(&self.0.secrets, &self.0.settings).await {
            Ok(ctx) => comments_object(&ctx, selection, call, comments, cancel).await,
            Err(_) => true,
        }
    }
}

/// What a pass gives the reviewer: the user's own words for this run.
#[derive(Clone)]
pub struct PassReviewContext {
    pub db: PgPool,
    /// The run's focus and the user's messages, which is what the user asked for.
    pub user_request: String,
    /// A pass was once shown a stream comment, which mustn't help approve a
    /// call, so what this one read or wrote may repeat it.
    pub any_pass_had_comments: bool,
    pub cancel: CancellationToken,
    pub deps: Arc<dyn ReviewDeps>,
}

#[derive(Debug, Clone)]
pub struct AutoApproveCall {
    pub tool: String,
    /// Of the definition the call is for.
    pub content_hash: Option<String>,
    pub args: Value,
    pub description: Option<String>,
    pub messages: Arc<Vec<Message>>,
}

impl AutoApproveCall {
    pub fn new(tool: impl Into<String>, args: Value) -> Self {
        Self {
            tool: tool.into(),
            content_hash: None,
            args,
            description: None,
            messages: Arc::default(),
        }
    }
}

/// The decision model's reason when it may approve this call, or `None` when
/// the user must be asked: auto approval off, no usable decision model, no
/// precedent, a call to the same tool already waiting for the user, anything
/// short of a clear yes, or a comment that may object.
pub async fn auto_approve_reason(
    ctx: &PassReviewContext,
    call: &AutoApproveCall,
) -> sqlx::Result<Option<String>> {
    if !call.tool.starts_with("mcp:") {
        return Ok(None);
    }
    let settings = ctx.deps.settings().await;
    if !settings.auto_approve_heads_down {
        return Ok(None);
    }
    let Some(selection) = ctx.deps.resolve_model(settings.model.as_ref()).await else {
        return Ok(None);
    };
    // Precedent first: it is a local query, and without it there is nothing to ask the model.
    if !user_approved_before(
        &ctx.db,
        &call.tool,
        call.content_hash.as_deref(),
        &call.args,
    )
    .await?
    {
        return Ok(None);
    }
    // The user's messages are part of what the review judges, so a "yes" sent
    // while a call to this tool waits for them would act as their approval.
    if has_open_approval(&ctx.db, &call.tool).await? {
        return Ok(None);
    }
    let review = ReviewCall {
        id: call.tool.clone(),
        description: call.description.clone(),
        args: call.args.clone(),
        reason: None,
        messages: call.messages.clone(),
    };
    if ctx.any_pass_had_comments {
        // The conversation can repeat a comment anywhere in it, so the call
        // must also be approved from the user's request alone.
        let request_only = ReviewCall {
            messages: Arc::default(),
            ..review.clone()
        };
        let outcome = ctx
            .deps
            .review(
                &selection,
                &request_only,
                &ctx.user_request,
                ctx.cancel.clone(),
            )
            .await;
        if !outcome.approved {
            return Ok(None);
        }
    }
    let outcome = ctx
        .deps
        .review(&selection, &review, &ctx.user_request, ctx.cancel.clone())
        .await;
    if !outcome.approved {
        return Ok(None);
    }
    let found = comments_for_call(&ctx.db, &call.tool, &call.args).await?;
    let allowed = match &found {
        CommentsForCall::None => true,
        CommentsForCall::UnknownStream => false,
        CommentsForCall::OnItsStream(comments) => {
            !ctx.deps
                .comments_object(&selection, &review, comments, ctx.cancel.clone())
                .await
                // One left while the check ran hasn't been checked.
                && comments_for_call(&ctx.db, &call.tool, &call.args).await? == found
        }
    };
    Ok(allowed.then_some(outcome.reason))
}
