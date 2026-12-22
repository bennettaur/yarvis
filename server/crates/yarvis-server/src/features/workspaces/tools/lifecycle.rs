//! Moving workspaces along: merging their base branch in, archiving them, and
//! the investigations Yarvis opens for a reverted PR.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use futures_util::FutureExt;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use yarvis_llm::generate::{Tool, ToolError};
use yarvis_llm::schema::typed_tool;

use super::{Ctx, NoInput, UuidArg, db, error, failed, uuid_of, workspace};
use crate::features::fencing::{fence, new_nonce, untrusted_warning};
use crate::features::issues::service::IssueLocalStatus;
use crate::features::workspaces::service::{
    ArchiveWorkspaceInput, SyncWorkspaceOptions, WorkspaceStatus, archive_workspace as archive,
    list_workspaces, sync_workspace_with_base,
};

fn default_true() -> bool {
    true
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct SyncInput {
    /// Workspaces to sync, from list_workspaces; omit for all active ones
    workspace_ids: Option<Vec<UuidArg>>,
    /// Push each branch that merged cleanly and has unpushed commits
    #[serde(default = "default_true")]
    push: bool,
}

pub(super) fn sync_workspaces_with_base(ctx: Ctx) -> Arc<dyn Tool> {
    typed_tool::<SyncInput, _>(
        "sync_workspaces_with_base",
        "Bulk-update workspaces with what has landed upstream: for each workspace repo, fetch, merge its base branch (main/master) into the workspace's branch, and push the result. Use this when the user says something like 'merge main into all my open PRs'. Omit workspaceIds to sync every active workspace, or pass ids from list_workspaces to sync specific ones. A repo is skipped rather than merged when its worktree has uncommitted changes, is part-way through a merge or rebase, is not on the workspace's own branch, or uses Git LFS; each skip says which. No git hooks run on the merge or push, so CI is what checks a synced branch. A merge that conflicts is LEFT IN PLACE in the worktree and not pushed — report which workspaces conflicted and offer to have their agent session resolve them with send_workspace_instruction. Report each repo's own outcome rather than a single verdict for the run, and note that a branch never pushed before is published by this.",
        move |input, _| {
            let ctx = ctx.clone();
            async move {
                let state = &ctx.state;
                let rows = list_workspaces(state, false).await.map_err(failed)?;
                let names: HashMap<Uuid, &str> =
                    rows.iter().map(|w| (w.id, w.name.as_str())).collect();
                let ids: Vec<Uuid> = match &input.workspace_ids {
                    Some(ids) => ids.iter().map(uuid_of).collect::<Result<_, _>>()?,
                    None => rows
                        .iter()
                        .filter(|w| w.status == WorkspaceStatus::Active)
                        .map(|w| w.id)
                        .collect(),
                };
                if ids.is_empty() {
                    return Ok(json!({ "workspaces": [], "note": "no workspaces to sync" }));
                }
                // One shape whether a workspace synced or failed, so a failure
                // can't come back as a bare id, or be dropped for lacking the
                // usual fields.
                let mut results = Vec::with_capacity(ids.len());
                for id in ids {
                    let opts = SyncWorkspaceOptions { push: input.push };
                    results.push(match sync_workspace_with_base(state, id, opts).await {
                        Ok(result) => {
                            let mut result = json!(result);
                            result["error"] = Value::Null;
                            result
                        }
                        Err(e) => json!({
                            "workspaceId": id,
                            "name": names.get(&id).copied().unwrap_or("unknown workspace"),
                            "repos": [],
                            "error": e.to_string(),
                        }),
                    });
                }
                Ok(json!({ "workspaces": results }))
            }
            .boxed()
        },
    )
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct ArchiveInput {
    /// Id of the workspace to archive, from list_workspaces
    workspace_id: UuidArg,
    /// Optional note recorded on the archived workspace
    summary: Option<String>,
    /// Deletes the kinds of work a refused archive lists, including any added since: uncommitted changes, leftover files, unpushed commits on landed branches, and the user's files in the workspace folder. Only after a refused attempt and the user's OK
    #[serde(default)]
    force: bool,
    /// Ids from list_workspace_issues of linked issues to leave open. Every other linked issue that isn't done is closed.
    #[schemars(length(max = 100))]
    keep_open_issue_ids: Option<Vec<UuidArg>>,
}

pub(super) fn archive_workspace(ctx: Ctx) -> Arc<dyn Tool> {
    typed_tool::<ArchiveInput, _>(
        "archive_workspace",
        "Archive a workspace: stop its Claude session, tear down its git worktrees, mark it archived (completing any linked task), and close its linked issues that aren't done yet on their tracker. Resolve the workspace id with list_workspaces first. It also deletes the workspace folder and each local branch whose work has landed. To leave some linked issues open, look them up with list_workspace_issues and pass their ids in keepOpenIssueIds. Issues are only closed once the archive finishes, so a retry with force=true must pass the same keepOpenIssueIds again. The archive is refused and stays in 'archiving' when a worktree has uncommitted changes, a folder git no longer tracks still has files, a landed branch has commits no remote has, or the workspace folder holds files Yarvis didn't write. Try without force first, even when the user asks for force. Pass force=true only after a refused attempt, once the user agrees to lose what the errors list. Report back the returned status, the issues closed, and any errors.",
        move |input, _| {
            let ctx = ctx.clone();
            async move { archive_one(&ctx, input).await }.boxed()
        },
    )
}

async fn archive_one(ctx: &Ctx, input: ArchiveInput) -> Result<Value, ToolError> {
    let workspace_id = uuid_of(&input.workspace_id)?;
    let Some(detail) = workspace(&ctx.state, workspace_id).await? else {
        return Ok(error("workspace not found"));
    };
    let keep_open: Vec<Uuid> = input
        .keep_open_issue_ids
        .iter()
        .flatten()
        .map(uuid_of)
        .collect::<Result<_, _>>()?;
    // A mistyped id would otherwise close the issue the user asked to keep.
    let linked: HashSet<Uuid> = detail.issues.iter().map(|i| i.id).collect();
    let mut unknown: Vec<String> = Vec::new();
    for id in keep_open.iter().filter(|id| !linked.contains(id)) {
        let id = id.to_string();
        if !unknown.contains(&id) {
            unknown.push(id);
        }
    }
    if !unknown.is_empty() {
        return Ok(error(format!(
            "keepOpenIssueIds not linked to this workspace: {}. Use ids from list_workspace_issues.",
            unknown.join(", ")
        )));
    }
    let close_issue_ids = detail
        .issues
        .iter()
        .filter(|i| i.local_status != IssueLocalStatus::Done && !keep_open.contains(&i.id))
        .map(|i| i.id)
        .collect();
    let result = archive(
        &ctx.state,
        workspace_id,
        ArchiveWorkspaceInput {
            summary: input.summary,
            force: input.force,
            close_issue_ids,
            ..ArchiveWorkspaceInput::default()
        },
    )
    .await;
    let result = match result {
        Ok(result) => result,
        Err(e) => return Ok(error(e.to_string())),
    };
    // A tracker's error text can quote the issue, so it enters the prompt fenced.
    let nonce = new_nonce();
    let fenced_errors: Vec<Value> = result
        .issue_close_errors
        .iter()
        .map(|e| {
            json!({
                "issue": e.issue,
                "message": fence(&e.message, &nonce, "tracker-error"),
            })
        })
        .collect();
    let archived = result.status == WorkspaceStatus::Archived;
    let mut out = json!({
        "workspaceId": workspace_id,
        "status": result.status,
        "errors": result.errors,
        "completedTasks": result.completed_tasks,
        "closedIssues": result.closed_issues,
        "issueCloseErrors": fenced_errors,
        "note": if archived {
            "Workspace archived."
        } else {
            "Archive refused; the errors say what is in the way, and no issues were closed. Tell the user. Retry with force=true only if they agree to lose what the errors list, passing the same keepOpenIssueIds."
        },
    });
    if !result.issue_close_errors.is_empty() {
        out["issueCloseErrorsWarning"] = json!(untrusted_warning(&nonce, "tracker-error"));
    }
    Ok(out)
}

#[derive(Deserialize, JsonSchema)]
struct InvestigationInput {
    id: UuidArg,
}

pub(super) fn list_revert_investigations(ctx: Ctx) -> Arc<dyn Tool> {
    typed_tool::<NoInput, _>(
        "list_revert_investigations",
        "List reverts of the user's PRs that Yarvis detected, each with an id, the repo and original PR, and a status: detected (waiting for the user to say whether to investigate), started, ready (the root-cause write-up exists in the workspace) or dismissed.",
        move |_, _| {
            let ctx = ctx.clone();
            async move { revert::list(&ctx).await }.boxed()
        },
    )
}

pub(super) fn start_revert_investigation(ctx: Ctx) -> Arc<dyn Tool> {
    typed_tool::<InvestigationInput, _>(
        "start_revert_investigation",
        "Begin the root-cause write-up for a detected revert. Opens a workspace on the repo's default branch with a session that investigates and posts nothing anywhere. Only for one the user asked to begin; get ids from list_revert_investigations.",
        move |input, _| {
            let ctx = ctx.clone();
            async move { revert::start(&ctx, uuid_of(&input.id)?).await }.boxed()
        },
    )
}

pub(super) fn dismiss_revert_investigation(ctx: Ctx) -> Arc<dyn Tool> {
    typed_tool::<InvestigationInput, _>(
        "dismiss_revert_investigation",
        "Turn down a detected revert investigation the user doesn't want. Only for one still in the detected status.",
        move |input, _| {
            let ctx = ctx.clone();
            async move { revert::dismiss(&ctx, uuid_of(&input.id)?).await }.boxed()
        },
    )
}

/// The revert-investigation service the three tools call.
mod revert {
    use super::*;
    use crate::features::revert_investigation::service::{
        StartDeps, dismiss_investigation, list_investigations, start_investigation,
    };

    pub(super) async fn list(ctx: &Ctx) -> Result<Value, ToolError> {
        let rows = list_investigations(db(&ctx.state)?).await.map_err(failed)?;
        let investigations: Vec<Value> = rows
            .into_iter()
            .map(|row| {
                json!({
                    "id": row.id,
                    "originalPr": row.original_number,
                    "originalUrl": row.original_url,
                    "revertUrl": row.revert_url,
                    "status": row.status,
                    "workspaceId": row.workspace_id,
                })
            })
            .collect();
        Ok(json!({ "investigations": investigations }))
    }

    pub(super) async fn start(ctx: &Ctx, id: Uuid) -> Result<Value, ToolError> {
        let deps = StartDeps {
            remote_control: ctx.remote_control,
            ..StartDeps::default()
        };
        match start_investigation(&ctx.state, id, &deps)
            .await
            .map_err(failed)?
        {
            Ok(workspace_id) => Ok(json!({ "workspaceId": workspace_id })),
            Err(e) => Ok(error(e)),
        }
    }

    pub(super) async fn dismiss(ctx: &Ctx, id: Uuid) -> Result<Value, ToolError> {
        if dismiss_investigation(db(&ctx.state)?, id)
            .await
            .map_err(failed)?
        {
            Ok(json!({ "ok": true }))
        } else {
            Ok(error("not found or already acted on"))
        }
    }
}
