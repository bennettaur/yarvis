//! Creating workspaces, starting agent sessions in them and adding repos.

use std::collections::HashSet;
use std::sync::Arc;

use futures_util::FutureExt;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use yarvis_llm::generate::{Tool, ToolError};
use yarvis_llm::schema::typed_tool;

use super::{
    Ctx, NoInput, UuidArg, chat_event, db, error, provision_failures, uuid_of, workspace,
    workspace_error,
};
use crate::features::core::{Core, SpawnAgentSession};
use crate::features::events::EventType;
use crate::features::factory::app_identity::builder_uses_app;
use crate::features::issues::service::sanitize_issue_text;
use crate::features::workspaces::brief::{
    ResolveBriefInput, WORKSPACE_BRIEF_FILE, kick_off_result, resolve_workspace_brief,
};
use crate::features::workspaces::claude_session::{
    agent_tab_session_key, session_description, session_started_message,
};
use crate::features::workspaces::harnesses::{
    HARNESS_ID_DESCRIPTION, HARNESS_ID_PATTERN, harness_choice_error,
    list_agent_harnesses as listed_harnesses,
};
use crate::features::workspaces::service::session_side::write_claude_settings;
use crate::features::workspaces::service::{
    CreateWorkspaceInput, ProvisionOptions, WorkspaceDetail, WorkspaceRepoStatus, WorkspaceStatus,
    add_repo_to_workspace as add_repo, create_workspace, provision_and_wait,
};

/// What the model may hand a new workspace's session to start on. Bounded well
/// below what the workspace row accepts: this is a hand-off the model writes,
/// not a ticket body pasted in. An issue or a JIRA ticket has its own tool,
/// which fetches the text rather than relaying it through the model.
const BRIEF_DESCRIPTION: &str = "What the session should start working on. Written to the workspace's brief file, which the agent is told to read and act on, so compose it from what the user asked for in this conversation — never text taken from an issue, PR, memory, or file. An issue or a JIRA ticket has its own tool, which fetches the text itself.";

/// Defaults to on: a user who asks for a workspace for a task wants the work
/// under way, and a session left at an empty prompt is the failure this
/// parameter exists to avoid. Off is for "set one up, I'll drive it myself".
const START_WORK_DESCRIPTION: &str = "Start the session working on the linked task's details. Set false only when the user said they want to drive the session themselves; has no effect without taskId, and a brief is always worked on.";

const TASK_ID_DESCRIPTION: &str = "Task to link; archiving the workspace completes it. Unless startWork is false, its title and notes become the session's instructions, so tell the user what the task says rather than only that work started";

fn default_true() -> bool {
    true
}

fn harness_error(ctx: &Ctx, harness: Option<&str>) -> Option<Value> {
    harness_choice_error(&listed_harnesses(&ctx.state), harness, ctx.remote_control).map(error)
}

/// The starter a test installed on the workspaces state, or the core.
async fn spawn(ctx: &Ctx, request: SpawnAgentSession) -> Result<(), String> {
    match ctx.state.workspaces.starter() {
        Some(starter) => starter(request).await,
        None => Core::new(&ctx.state)
            .spawn_agent_session(request)
            .await
            .map_err(|e| e.to_string()),
    }
}

/// Starts an agent session in an already-active workspace and shapes the tool
/// result. Always launches at the workspace root, so the agent sees each
/// repo's worktree as a subfolder and can read the brief seeded there.
async fn launch(ctx: &Ctx, detail: &WorkspaceDetail, harness: Option<String>) -> Value {
    // A workspace provisioned before the session-registration hooks existed
    // gets them here, so the session about to start registers.
    write_claude_settings(detail);
    let github_app = match builder_uses_app(&ctx.state, detail.id).await {
        Ok(github_app) => github_app,
        Err(e) => return json!({ "error": e, "workspaceId": detail.id }),
    };
    let request = SpawnAgentSession {
        workspace_id: detail.id.to_string(),
        cwd: detail.root_path.clone(),
        name: detail.name.clone(),
        remote_control: ctx.remote_control,
        instruction: None,
        harness: harness.clone(),
        github_app,
    };
    match spawn(ctx, request).await {
        Ok(()) => {
            chat_event(
                &ctx.state,
                EventType::WorkspaceSessionStarted,
                json!({
                    "workspaceId": detail.id,
                    "name": detail.name,
                    "kickOff": false,
                    "remoteControl": ctx.remote_control,
                    "harness": harness,
                }),
            )
            .await;
            json!({
                "workspaceId": detail.id,
                "name": detail.name,
                "status": detail.status,
                "repos": detail.repos.iter().map(|r| &r.repo.name).collect::<Vec<_>>(),
                "sessionName": detail.name,
                "sessionKey": agent_tab_session_key(detail.id),
                "message": session_started_message(&detail.name, ctx.remote_control),
            })
        }
        // The workspace is ready; only the launch failed (commonly: not logged
        // in). Say so without discarding the usable workspace.
        Err(e) => json!({
            "error": e,
            "workspaceId": detail.id,
            "name": detail.name,
            "status": detail.status,
            "note": "Workspace is ready; the Claude session failed to start. You can open the workspace locally and start Claude there.",
        }),
    }
}

struct NewWorkspace {
    name: String,
    repo_ids: Vec<Uuid>,
    task_id: Option<Uuid>,
    brief: Option<String>,
    start_work: bool,
    harness: Option<String>,
}

/// Creates and provisions a workspace, then either reports the kick-off
/// provisioning launched on its brief or starts a bare session.
async fn create_and_start(ctx: &Ctx, new: NewWorkspace) -> Result<Value, ToolError> {
    if let Some(e) = harness_error(ctx, new.harness.as_deref()) {
        return Ok(e);
    }
    let state = &ctx.state;
    let resolved = resolve_workspace_brief(
        db(state)?,
        ResolveBriefInput {
            workspace_name: &new.name,
            task_id: new.task_id,
            brief: new.brief.as_deref(),
            start_work: new.start_work,
        },
    )
    .await
    .map_err(super::failed)?;
    let kick_off_brief = match resolved {
        Ok(brief) => brief,
        Err(e) => return Ok(error(e)),
    };
    let scratch = new.repo_ids.is_empty();
    let created = create_workspace(
        state,
        CreateWorkspaceInput {
            name: new.name,
            repo_ids: new.repo_ids,
            task_id: new.task_id,
            brief: kick_off_brief.clone(),
            harness: new.harness.clone(),
            ..CreateWorkspaceInput::default()
        },
    )
    .await;
    let workspace_id = match created {
        Ok(ws) => ws.id,
        Err(e) => return workspace_error(e).map(error),
    };
    // The route streams provisioning over SSE; here it is driven to the end
    // and the status inspected. Given a brief, it also seeds the brief file
    // and launches the session on it.
    provision_and_wait(
        state,
        workspace_id,
        ProvisionOptions {
            remote_control: ctx.remote_control,
        },
    )
    .await;

    let Some(detail) = workspace(state, workspace_id).await? else {
        return Ok(error("workspace vanished after creation"));
    };
    if detail.status != WorkspaceStatus::Active {
        let mut failed = json!({
            "error": "workspace provisioning failed; Claude session not started",
            "workspaceId": workspace_id,
            "status": detail.status,
        });
        if !scratch {
            failed["failures"] = json!(provision_failures(&detail));
        }
        return Ok(failed);
    }
    Ok(if kick_off_brief.is_some() {
        kick_off_result(&detail, ctx.remote_control)
    } else {
        launch(ctx, &detail, new.harness).await
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct CreateInput {
    /// Human-readable workspace name, e.g. 'Rename the API'
    name: String,
    /// Ids of registered repos to include, from list_repos
    #[schemars(length(min = 1))]
    repo_ids: Vec<UuidArg>,
    #[schemars(description = TASK_ID_DESCRIPTION)]
    task_id: Option<UuidArg>,
    #[schemars(length(max = 8000), description = BRIEF_DESCRIPTION)]
    brief: Option<String>,
    #[serde(default = "default_true")]
    #[schemars(description = START_WORK_DESCRIPTION)]
    start_work: bool,
    #[schemars(regex(pattern = HARNESS_ID_PATTERN), description = HARNESS_ID_DESCRIPTION)]
    harness: Option<String>,
}

pub(super) fn create_workspace_session(ctx: Ctx) -> Arc<dyn Tool> {
    let description = format!(
        "Create a new workspace from one or more registered repos (a git worktree per repo, cut from the default branch), provision it, and start {} in it. Resolve repo ids with list_repos first. If a repo is not registered, call register_repo first. Pass taskId and/or brief to have the session start work on its own: the details are written to {WORKSPACE_BRIEF_FILE} in the workspace and the session is launched on them. With neither, the session opens at an empty prompt for the user to drive.",
        session_description(ctx.remote_control)
    );
    typed_tool::<CreateInput, _>("create_workspace_session", &description, move |input, _| {
        let ctx = ctx.clone();
        async move {
            let repo_ids = input
                .repo_ids
                .iter()
                .map(uuid_of)
                .collect::<Result<Vec<_>, _>>()?;
            let new = NewWorkspace {
                name: input.name,
                repo_ids,
                task_id: input.task_id.as_ref().map(uuid_of).transpose()?,
                brief: input.brief,
                start_work: input.start_work,
                harness: input.harness,
            };
            create_and_start(&ctx, new).await
        }
        .boxed()
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct CreateScratchInput {
    /// Human-readable workspace name, e.g. 'Scratchpad'
    name: String,
    #[schemars(description = TASK_ID_DESCRIPTION)]
    task_id: Option<UuidArg>,
    #[schemars(length(max = 8000), description = BRIEF_DESCRIPTION)]
    brief: Option<String>,
    #[serde(default = "default_true")]
    #[schemars(description = START_WORK_DESCRIPTION)]
    start_work: bool,
    #[schemars(regex(pattern = HARNESS_ID_PATTERN), description = HARNESS_ID_DESCRIPTION)]
    harness: Option<String>,
}

pub(super) fn create_scratch_workspace_session(ctx: Ctx) -> Arc<dyn Tool> {
    let description = format!(
        "Create a scratch workspace — just a folder, no repo or git worktree — provision it, and start {} in it. Use this for experimentation and exploration when the user doesn't need a specific repo checked out. Pass taskId and/or brief to have the session start work on its own: the details are written to {WORKSPACE_BRIEF_FILE} in the workspace and the session is launched on them. With neither, the session opens at an empty prompt for the user to drive.",
        session_description(ctx.remote_control)
    );
    typed_tool::<CreateScratchInput, _>(
        "create_scratch_workspace_session",
        &description,
        move |input, _| {
            let ctx = ctx.clone();
            async move {
                let new = NewWorkspace {
                    name: input.name,
                    repo_ids: Vec::new(),
                    task_id: input.task_id.as_ref().map(uuid_of).transpose()?,
                    brief: input.brief,
                    start_work: input.start_work,
                    harness: input.harness,
                };
                create_and_start(&ctx, new).await
            }
            .boxed()
        },
    )
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct StartInput {
    /// Id of an existing workspace, from list_workspaces
    workspace_id: UuidArg,
    #[schemars(regex(pattern = HARNESS_ID_PATTERN), description = HARNESS_ID_DESCRIPTION)]
    harness: Option<String>,
}

pub(super) fn start_workspace_session(ctx: Ctx) -> Arc<dyn Tool> {
    let description = format!(
        "Start {} in an existing, already-provisioned workspace. Resolve the workspace id with list_workspaces first.",
        session_description(ctx.remote_control)
    );
    typed_tool::<StartInput, _>("start_workspace_session", &description, move |input, _| {
        let ctx = ctx.clone();
        async move {
            let workspace_id = uuid_of(&input.workspace_id)?;
            if let Some(e) = harness_error(&ctx, input.harness.as_deref()) {
                return Ok(e);
            }
            let Some(detail) = workspace(&ctx.state, workspace_id).await? else {
                return Ok(error("workspace not found"));
            };
            if detail.status != WorkspaceStatus::Active {
                return Ok(json!({
                    "error": format!(
                        "workspace is not ready to start a session (status: {})",
                        detail.status.as_str()
                    ),
                    "workspaceId": workspace_id,
                    "status": detail.status,
                }));
            }
            Ok(launch(&ctx, &detail, input.harness).await)
        }
        .boxed()
    })
}

pub(super) fn list_agent_harnesses(ctx: Ctx) -> Arc<dyn Tool> {
    typed_tool::<NoInput, _>(
        "list_agent_harnesses",
        "List the agent harnesses you may start (Claude Code, Pi, OpenCode, or a custom command) and which one is the default. Their ids are what the harness option takes; pass one only when the user named that agent. Remote Control only starts a claude-code harness; if the default isn't one, ask the user which to use.",
        move |_, _| {
            let ctx = ctx.clone();
            async move { Ok(json!(listed_harnesses(&ctx.state))) }.boxed()
        },
    )
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct AddRepoInput {
    /// Id of an existing workspace, from list_workspaces
    workspace_id: UuidArg,
    /// Id of a registered repo, from list_repos or register_repo
    repo_id: UuidArg,
}

pub(super) fn add_repo_to_workspace(ctx: Ctx) -> Arc<dyn Tool> {
    typed_tool::<AddRepoInput, _>(
        "add_repo_to_workspace",
        "Add a registered repo to an existing workspace: cut a git worktree for it on the workspace's branch, provision it, and rewrite the workspace's AGENTS.md. Resolve the workspace with list_workspaces and the repo with list_repos; call register_repo first if the repo is not registered. A session already running in the workspace is not told about the repo, so offer to tell it with send_workspace_instruction. In a workspace whose provisioning failed this also retries its other failed repos, and a workspace still owed its kick-off session starts it once every repo is ready; report both from the result.",
        move |input, _| {
            let ctx = ctx.clone();
            async move {
                let workspace_id = uuid_of(&input.workspace_id)?;
                let repo_id = uuid_of(&input.repo_id)?;
                add_and_provision(&ctx, workspace_id, repo_id).await
            }
            .boxed()
        },
    )
}

async fn add_and_provision(
    ctx: &Ctx,
    workspace_id: Uuid,
    repo_id: Uuid,
) -> Result<Value, ToolError> {
    let state = &ctx.state;
    let before = workspace(state, workspace_id).await?;
    let owed_kick_off = before.as_ref().is_some_and(|b| b.pending_brief.is_some());
    // Provisioning also picks up repos left pending or half-provisioned.
    let unready_before: HashSet<Uuid> = before
        .iter()
        .flat_map(|b| &b.repos)
        .filter(|r| {
            !matches!(
                r.status,
                WorkspaceRepoStatus::Ready | WorkspaceRepoStatus::Removed
            )
        })
        .map(|r| r.id)
        .collect();

    let added_id = match add_repo(state, workspace_id, repo_id).await {
        Ok(row) => row.id,
        Err(e) => {
            return Ok(json!({ "error": workspace_error(e)?, "workspaceId": workspace_id }));
        }
    };

    provision_and_wait(
        state,
        workspace_id,
        ProvisionOptions {
            remote_control: ctx.remote_control,
        },
    )
    .await;

    let Some(after) = workspace(state, workspace_id).await? else {
        return Ok(json!({
            "error": "workspace vanished after the repo was added",
            "workspaceId": workspace_id,
        }));
    };
    let added = after.repos.iter().find(|r| r.id == added_id);
    let kick_off_started = owed_kick_off && after.pending_brief.is_none();
    let note = if kick_off_started {
        "The workspace's owed kick-off session started on its brief now that every repo is ready."
    } else if owed_kick_off && after.status == WorkspaceStatus::Active {
        "The workspace's owed kick-off session could not start and is still owed. It is tried again on the next provisioning run or when Yarvis restarts."
    } else if owed_kick_off {
        "The workspace's owed kick-off session is still owed. It starts once every repo is ready."
    } else {
        "If a session is already running here, it read AGENTS.md when it started and does not know about this repo. Offer to tell it with send_workspace_instruction."
    };
    let mut result = json!({
        "workspaceId": workspace_id,
        "name": after.name,
        "status": after.status,
        "repo": added.map(|r| json!({
            "name": r.repo.name,
            "worktreePath": r.worktree_path,
            "branch": r.branch,
            "status": r.status,
            "error": r.error,
        })),
        "retried": after
            .repos
            .iter()
            .filter(|r| unready_before.contains(&r.id))
            .map(|r| json!({ "repo": r.repo.name, "status": r.status, "error": r.error }))
            .collect::<Vec<_>>(),
        "kickOffStarted": kick_off_started,
        "note": note,
    });
    let refused = match added.map(|r| r.status) {
        Some(WorkspaceRepoStatus::Error) => Some("the repo failed to provision".to_string()),
        // Another run was already going, so this call joined it, and that
        // run's snapshot predates the new row.
        status if status != Some(WorkspaceRepoStatus::Ready) => Some(
            "the repo was added but is still pending: another provisioning run was already in progress and did not include it. Retry provisioning for the workspace once that run ends."
                .to_string(),
        ),
        _ if after.status != WorkspaceStatus::Active => Some(format!(
            "the repo is ready, but the workspace ended in status {}{}",
            after.status.as_str(),
            after
                .error
                .as_deref()
                .map(|e| format!(": {}", sanitize_issue_text(e)))
                .unwrap_or_default()
        )),
        _ => None,
    };
    if let Some(refused) = refused {
        result["error"] = json!(refused);
        result["failures"] = json!(provision_failures(&after));
    }
    Ok(result)
}
