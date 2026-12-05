//! Workspace tools for the chat agent. Read-only lookups (repos, a repo's
//! open issues, workspaces, their PR and check state, what their sessions are
//! doing) plus fixed-purpose actions: create a workspace (from repos, from an
//! issue like the issue view's "Start work", or scratch) and start a Claude
//! Code session in it, merge each workspace's base branch in and push, hand
//! an instruction or an allowed slash command to a running session, and
//! archive a workspace, closing its linked issues. No general shell access:
//! every git action here is a fixed sequence the model only picks the targets
//! of. Ported from `sidecar/src/workspaces/tools.ts`.

mod lifecycle;
mod messaging;
mod repos;
mod sessions;
mod status;

use std::sync::Arc;

use futures_util::future::BoxFuture;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use yarvis_db::Timestamp;
use yarvis_llm::generate::ToolError;

use super::service::{WorkspaceDetail, WorkspaceError, WorkspaceRepoStatus, get_workspace};
use crate::AppState;
use crate::features::cc::RecentActivity;
use crate::features::chat::destructive_tools::not_bare_compact;
use crate::features::chat::tool_family::{
    Confirm, FamilyTool, ToolDeps, ToolFamily, ToolPolicy, UntrustedReads,
};
use crate::features::events::{EventType, NewEvent, emit_event};
use crate::features::pr::source::PrCodeSource;
use crate::features::pr::types::PrRef;

use crate::features::issues::tools::UuidArg;

/// What `send_workspace_instruction` hands the core.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstructionSend {
    pub workspace_id: Uuid,
    pub instruction: String,
    pub agent_pids: Vec<u32>,
}

/// What `send_workspace_slash_command` hands the core. `command` has no `/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlashCommandSend {
    pub workspace_id: Uuid,
    pub command: String,
    pub arguments: Option<String>,
    pub agent_pids: Vec<u32>,
}

pub type InstructionSender =
    Arc<dyn Fn(InstructionSend) -> BoxFuture<'static, Result<(), String>> + Send + Sync>;
pub type SlashCommandSender =
    Arc<dyn Fn(SlashCommandSend) -> BoxFuture<'static, Result<(), String>> + Send + Sync>;
pub type Recapper =
    Arc<dyn Fn(RecentActivity) -> BoxFuture<'static, Result<String, String>> + Send + Sync>;
pub type PrSourceFor =
    Arc<dyn Fn(PrRef) -> BoxFuture<'static, Result<Arc<dyn PrCodeSource>, String>> + Send + Sync>;
/// Re-reads the named workspaces' PRs into the cache, skipping repos read
/// since the timestamp.
pub type PrRefresher = Arc<dyn Fn(Vec<Uuid>, Timestamp) -> BoxFuture<'static, ()> + Send + Sync>;

/// The pieces a test swaps out. Git, the kick-off starter and the issue closer
/// are swapped on `AppState::workspaces` instead, since provisioning and
/// archiving read them there; GitHub through `AppState::forge`.
#[derive(Clone, Default)]
pub struct WorkspaceToolSeams {
    /// How an instruction is typed at a session's prompt; the core otherwise.
    pub send_instruction: Option<InstructionSender>,
    /// How a slash command is typed at a session's prompt; the core otherwise.
    pub send_slash_command: Option<SlashCommandSender>,
    /// The model call that recaps a session's recent activity.
    pub recap: Option<Recapper>,
    /// How a workspace PR's provider is reached; the configured credentials otherwise.
    pub pr_source: Option<PrSourceFor>,
    /// How `get_workspace_status` refreshes the PR cache; the poller otherwise.
    pub refresh_prs: Option<PrRefresher>,
}

/// What every tool of the family closes over.
#[derive(Clone)]
struct Ctx {
    state: AppState,
    /// Whether sessions these tools start get Remote Control. True only for
    /// turns the user drove from away (Telegram), where the session has to be
    /// reachable from claude.ai/code or the mobile app to be usable at all.
    remote_control: bool,
    reads: Arc<UntrustedReads>,
    seams: Arc<WorkspaceToolSeams>,
}

pub fn tools(deps: &ToolDeps) -> ToolFamily {
    tools_with(deps, WorkspaceToolSeams::default())
}

/// [`tools`] with some collaborators replaced. For tests.
pub fn tools_with(deps: &ToolDeps, seams: WorkspaceToolSeams) -> ToolFamily {
    let ctx = Ctx {
        state: deps.state.clone(),
        remote_control: deps.remote_control,
        reads: deps.untrusted_reads.clone(),
        seams: Arc::new(seams),
    };
    let plain = FamilyTool::plain;
    let read_only = |tool| FamilyTool {
        scheduled_task_ok: true,
        ..FamilyTool::plain(tool)
    };
    let destructive = |tool| FamilyTool {
        confirm: Confirm::Destructive,
        ..FamilyTool::plain(tool)
    };
    ToolFamily {
        tools: vec![
            read_only(repos::list_repos(ctx.clone())),
            plain(repos::get_repo_playbook(ctx.clone())),
            // It reaches out to a remote the model named, so it always asks.
            FamilyTool {
                confirm: Confirm::Always,
                ..FamilyTool::plain(repos::register_repo(ctx.clone()))
            },
            read_only(repos::list_repo_issues(ctx.clone())),
            destructive(repos::start_work_on_issue(ctx.clone())),
            destructive(sessions::create_workspace_session(ctx.clone())),
            destructive(sessions::create_scratch_workspace_session(ctx.clone())),
            plain(lifecycle::list_revert_investigations(ctx.clone())),
            destructive(lifecycle::start_revert_investigation(ctx.clone())),
            plain(lifecycle::dismiss_revert_investigation(ctx.clone())),
            read_only(status::list_workspaces(ctx.clone())),
            read_only(status::get_workspace_activity(ctx.clone())),
            destructive(sessions::start_workspace_session(ctx.clone())),
            plain(sessions::list_agent_harnesses(ctx.clone())),
            destructive(sessions::add_repo_to_workspace(ctx.clone())),
            read_only(status::get_workspace_status(ctx.clone())),
            plain(status::get_workspace_pr_detail(ctx.clone())),
            plain(status::list_workspace_attention(ctx.clone())),
            destructive(lifecycle::sync_workspaces_with_base(ctx.clone())),
            destructive(messaging::send_workspace_instruction(ctx.clone())),
            // A bare /compact only summarizes the session's own context.
            FamilyTool {
                confirm: Confirm::DestructiveOr(Arc::new(|input| not_bare_compact(input.args))),
                ..FamilyTool::plain(messaging::send_workspace_slash_command(ctx.clone()))
            },
            read_only(messaging::read_workspace_replies(ctx.clone())),
            read_only(status::list_workspace_issues(ctx.clone())),
            destructive(lifecycle::archive_workspace(ctx)),
        ],
        ..ToolFamily::empty("workspaces", ToolPolicy::Search)
    }
}

// An empty input object, as zod's `z.object({})` emitted it.
#[derive(Deserialize, JsonSchema)]
#[schemars(extend("properties" = {}, "additionalProperties" = false))]
struct NoInput {}

fn error(message: impl Into<String>) -> Value {
    json!({ "error": message.into() })
}

fn failed(e: impl std::fmt::Display) -> ToolError {
    ToolError::Failed(e.to_string())
}

/// The id a uuid argument holds. The schema has already checked its shape.
fn uuid_of(arg: &UuidArg) -> Result<Uuid, ToolError> {
    Uuid::parse_str(&arg.0).map_err(|_| ToolError::InvalidInput("not a uuid".into()))
}

fn db(state: &AppState) -> Result<&sqlx::PgPool, ToolError> {
    state.db.pool().map_err(failed)
}

async fn workspace(state: &AppState, id: Uuid) -> Result<Option<WorkspaceDetail>, ToolError> {
    get_workspace(db(state)?, id).await.map_err(failed)
}

/// A workspace error as the model reads it. A database failure is the tool
/// failing, not an answer.
fn workspace_error(e: WorkspaceError) -> Result<String, ToolError> {
    match e {
        WorkspaceError::Db(_) | WorkspaceError::Unavailable(_) => Err(failed(e)),
        other => Ok(other.to_string()),
    }
}

/// The repos that failed to provision, as a tool result lists them.
fn provision_failures(detail: &WorkspaceDetail) -> Vec<Value> {
    detail
        .repos
        .iter()
        .filter(|r| r.status == WorkspaceRepoStatus::Error)
        .map(|r| {
            json!({
                "repo": r.repo.name,
                "message": r.error.as_deref().unwrap_or("unknown error"),
            })
        })
        .collect()
}

async fn chat_event(state: &AppState, kind: EventType, payload: Value) {
    if let Ok(db) = state.db.pool() {
        emit_event(
            db,
            NewEvent {
                source: Some("chat"),
                payload: Some(payload),
                ..NewEvent::new(kind)
            },
        )
        .await;
    }
}
