//! Tests for heads-down policy, auto-approval and merge feedback. The pure
//! cases are unit tests in `src/features/heads_down/policy/tests.rs`.

mod auto_approve;
mod decide;
mod hooks;
mod merge_feedback;
mod replies;
mod safe_to_ship;
mod tools;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use yarvis_llm::complexity::ModelSelection;
use yarvis_llm::decision::{DecisionMode, DecisionModelConfig};
use yarvis_llm::types::Message;
use yarvis_server::features::agent_tools::risk::ToolRisk;
use yarvis_server::features::heads_down::auto_approve::{
    PassReviewContext, ReviewDeps, approval_question, approval_situation,
};
use yarvis_server::features::heads_down::policy::{PassHookOptions, pass_approval_hooks};
use yarvis_server::features::heads_down::service::{
    AnswerInput, HeadsDownRun, QuestionInput, QuestionKind, StopAtChange, answer_question,
    ask_question, start_run,
};
use yarvis_server::features::mcp::chat_tools::{
    ApprovalRequest, ApprovalRequested, ReviewCall, ReviewDecision, ToolReviewOutcome,
};
use yarvis_server::features::work_streams::service::{
    CreateStreamInput, LinkToStreamInput, create_stream, link_to_stream,
};
use yarvis_server::features::work_streams::types::{WorkStreamLinkRef, WorkStreamLinkSource};

use crate::common::features::Api;

const WORKSPACE_ID: &str = "11111111-1111-4111-8111-111111111111";

fn workspace_id() -> Uuid {
    WORKSPACE_ID.parse().unwrap()
}

async fn run(db: &PgPool, focus: Option<&str>) -> HeadsDownRun {
    start_run(db, focus, StopAtChange::Keep).await.unwrap()
}

/// The user answering an approval for `tool` with `args` on the page.
pub async fn user_answers(db: &PgPool, choice: &str, tool: &str, args: Value) {
    let question = ask_question(
        db,
        &QuestionInput {
            kind: QuestionKind::Approval,
            situation: Some(approval_situation(tool, &args)),
            action: Some(tool.into()),
            tool_args: Some(args),
            tool_hash: Some("h".into()),
            ..QuestionInput::question(approval_question(tool))
        },
    )
    .await
    .unwrap();
    answer(db, question.id, choice).await;
}

async fn answer(db: &PgPool, id: Uuid, choice: &str) {
    answer_question(
        db,
        id,
        &AnswerInput {
            choice: Some(choice.into()),
            answer: None,
        },
    )
    .await
    .unwrap();
}

/// Allows the tool in heads-down mode. It counts there because the user also
/// rated the tool no riskier than a write.
async fn allow_unattended(db: &PgPool, tool: &str) {
    list_tool(db, tool, true, Some(ToolRisk::Write)).await;
}

/// A listed MCP tool with the user's settings for it, replacing any it had.
async fn list_tool(db: &PgPool, tool: &str, unattended: bool, confirmed: Option<ToolRisk>) {
    let mut parts = tool.splitn(3, ':').skip(1);
    let server = parts.next().and_then(|id| Uuid::parse_str(id).ok());
    sqlx::query(
        "INSERT INTO agent_tools
             (id, source, server_id, name, content_hash, unattended, risk_confirmed)
         VALUES ($1, 'mcp', $2, $3, 'h', $4, $5)
         ON CONFLICT (id) DO UPDATE
         SET unattended = EXCLUDED.unattended, risk_confirmed = EXCLUDED.risk_confirmed",
    )
    .bind(tool)
    .bind(server)
    .bind(parts.next().unwrap())
    .bind(unattended)
    .bind(confirmed)
    .execute(db)
    .await
    .unwrap();
}

async fn seed_workspace(db: &PgPool, created_minutes_ago: i64) {
    sqlx::query(
        "INSERT INTO workspaces (id, name, slug, status, root_path, created_at)
         VALUES ($1, 'billing', 'billing', 'active', '/tmp/ws', now() - make_interval(mins => $2::int))",
    )
    .bind(workspace_id())
    .bind(created_minutes_ago as i32)
    .execute(db)
    .await
    .unwrap();
}

const PR_URL: &str = "https://github.com/acme/billing/pull/12";

/// The workspace, with acme/billing#12 opened from its own branch.
async fn workspace_with_own_pr(db: &PgPool, dismissed: bool) {
    seed_workspace(db, 60).await;
    sqlx::query(
        "WITH repo AS (
             INSERT INTO repos (name, owner, repo, clone_url, primary_clone_path)
             VALUES ('billing', 'acme', 'billing', 'git@github.com:acme/billing.git', '/tmp/billing')
             RETURNING id),
         wr AS (
             INSERT INTO workspace_repos (workspace_id, repo_id, branch, base_branch, worktree_path)
             SELECT $1, id, 'yarvis/billing', 'main', '/tmp/ws/billing' FROM repo
             RETURNING id)
         INSERT INTO workspace_repo_pr (workspace_repo_id, pr_number, pr_url, head_branch, dismissed)
         SELECT id, 12, $2, 'yarvis/billing', $3 FROM wr",
    )
    .bind(workspace_id())
    .bind(PR_URL)
    .bind(dismissed)
    .execute(db)
    .await
    .unwrap();
}

/// Gives the workspace's branch a second PR, acme/billing#13, which hasn't been
/// polled yet and so has no URL.
async fn add_second_own_pr(db: &PgPool) {
    sqlx::query(
        "INSERT INTO workspace_repo_pr (workspace_repo_id, pr_number, head_branch)
         SELECT id, 13, branch FROM workspace_repos",
    )
    .execute(db)
    .await
    .unwrap();
}

fn workspace_ref() -> WorkStreamLinkRef {
    WorkStreamLinkRef::Workspace {
        workspace_id: WORKSPACE_ID.into(),
    }
}

/// A stream the user made in chat, linking `link`.
async fn stream_linking(db: &PgPool, link: WorkStreamLinkRef, by: WorkStreamLinkSource) -> Uuid {
    let stream = create_stream(db, CreateStreamInput::new("ship billing"))
        .await
        .unwrap();
    link_to_stream(
        db,
        stream.id,
        LinkToStreamInput {
            created_by: by,
            ..LinkToStreamInput::new(link)
        },
    )
    .await
    .unwrap();
    stream.id
}

/// Decision model calls that never touch a network; `approves` is its verdict.
#[derive(Clone)]
pub struct FakeDeps {
    pub approves: bool,
    pub mode: DecisionMode,
    pub usable: bool,
    /// The pass is stopped while the review runs.
    pub stops_the_pass: bool,
    /// The verdict on a call shown without the conversation.
    pub approves_request_alone: bool,
    /// The comment check's answer.
    pub comments_object: bool,
    pub calls: Arc<Mutex<Vec<String>>>,
    /// The messages each review was shown.
    pub messages: Arc<Mutex<Vec<Vec<Message>>>>,
    pub user_requests: Arc<Mutex<Vec<String>>>,
    /// The comments each comment check was given.
    pub comments: Arc<Mutex<Vec<Vec<String>>>>,
}

impl FakeDeps {
    pub fn new(approves: bool) -> Self {
        Self {
            approves,
            mode: DecisionMode::On,
            usable: true,
            stops_the_pass: false,
            approves_request_alone: approves,
            comments_object: false,
            calls: Arc::default(),
            messages: Arc::default(),
            user_requests: Arc::default(),
            comments: Arc::default(),
        }
    }

    fn checked_comments(&self) -> Vec<Vec<String>> {
        self.comments.lock().unwrap().clone()
    }

    pub fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl ReviewDeps for FakeDeps {
    async fn settings(&self) -> DecisionModelConfig {
        DecisionModelConfig {
            auto_approve_heads_down: self.mode,
            ..DecisionModelConfig::default()
        }
    }

    async fn resolve_model(&self, _saved: Option<&ModelSelection>) -> Option<ModelSelection> {
        self.usable.then(|| ModelSelection {
            provider: "custom:local".into(),
            model: "jev".into(),
            effort: None,
        })
    }

    async fn review(
        &self,
        _selection: &ModelSelection,
        call: &ReviewCall,
        user_request: &str,
        cancel: CancellationToken,
    ) -> ToolReviewOutcome {
        if self.stops_the_pass {
            cancel.cancel();
        }
        self.calls.lock().unwrap().push(call.id.clone());
        self.messages.lock().unwrap().push(call.messages.to_vec());
        self.user_requests.lock().unwrap().push(user_request.into());
        let approved = if call.messages.is_empty() {
            self.approves_request_alone
        } else {
            self.approves
        };
        ToolReviewOutcome {
            decision: if approved {
                ReviewDecision::Approve
            } else {
                ReviewDecision::Ask
            },
            reason: if approved {
                "posts the review request asked for".into()
            } else {
                "no".into()
            },
        }
    }

    async fn comments_object(
        &self,
        _selection: &ModelSelection,
        _call: &ReviewCall,
        comments: &[String],
        _cancel: CancellationToken,
    ) -> bool {
        self.comments.lock().unwrap().push(comments.to_vec());
        self.comments_object
    }
}

fn review_context(db: &PgPool, deps: FakeDeps) -> PassReviewContext {
    PassReviewContext {
        db: db.clone(),
        user_request: "Ship the billing PR".into(),
        any_pass_had_comments: false,
        cancel: CancellationToken::new(),
        deps: Arc::new(deps),
    }
}

/// A pass's hooks, counting how often they say the questions changed.
struct Hooks {
    hooks: yarvis_server::features::mcp::chat_tools::ApprovalHooks,
    changed: Arc<Mutex<usize>>,
    approvals: yarvis_server::features::mcp::approvals::ToolApprovals,
}

impl Hooks {
    fn new(api: &Api, run: &HeadsDownRun, opts: PassHookOptions) -> Self {
        let changed = Arc::new(Mutex::new(0));
        let counter = changed.clone();
        let hooks = pass_approval_hooks(
            &api.state,
            api.db().clone(),
            run.clone(),
            Arc::new(move || *counter.lock().unwrap() += 1),
            opts,
        );
        Self {
            hooks,
            changed,
            approvals: api.state.tool_approvals.clone(),
        }
    }

    async fn request(&self, call_id: &str, tool: &str, args: Value) -> ApprovalRequested {
        self.request_because(call_id, tool, args, None).await
    }

    /// A call carrying the pass's own reason for it, as the model's `callReason`.
    async fn request_because(
        &self,
        call_id: &str,
        tool: &str,
        args: Value,
        reason: Option<&str>,
    ) -> ApprovalRequested {
        self.approvals.expect(call_id);
        (self.hooks.on_request)(ApprovalRequest {
            approval_id: call_id.into(),
            id: tool.into(),
            args,
            reason: reason.map(String::from),
            description: None,
            content_hash: Some("h".into()),
            messages: Arc::default(),
            decision_review: None,
        })
        .await
    }

    fn changed(&self) -> usize {
        *self.changed.lock().unwrap()
    }
}

/// The answer the approval wrapper would get for this call.
async fn approved(api: &Api, call_id: &str) -> bool {
    api.state
        .tool_approvals
        .wait(call_id, &CancellationToken::new(), Duration::from_secs(1))
        .await
}

async fn count(db: &PgPool, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(db).await.unwrap()
}

fn pr_args(number: i64) -> Value {
    json!({ "owner": "acme", "repo": "billing", "pullNumber": number })
}
