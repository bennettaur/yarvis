//! The kick-off brief: the one file a workspace's first agent session is
//! launched to read, whatever produced the work (a GitHub issue, a JIRA ticket,
//! a Yarvis task, or a brief the chat agent composed). Keeping the path, the
//! document framing and the tool-result shape here lets one fixed launch
//! instruction serve every producer.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::claude_session::{agent_tab_session_key, session_started_message};
use super::service::WorkspaceDetail;
use crate::features::tasks::{Task, TaskOwner, build_task_brief, get_task};

/// Path of the brief, relative to the workspace root.
pub const WORKSPACE_BRIEF_FILE: &str = ".yarvis/brief.md";

/// Writes the brief into the workspace's `.yarvis/` folder (under the workspace
/// root, outside any repo worktree so it never dirties git status) and returns
/// the absolute path. The agent session is launched to read this file.
pub async fn write_workspace_brief(root: &Path, brief: &str) -> std::io::Result<PathBuf> {
    let file = root.join(WORKSPACE_BRIEF_FILE);
    if let Some(parent) = file.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    tokio::fs::write(&file, brief).await?;
    Ok(file)
}

/// Frames free-text work (a brief the chat agent composed, with no ticket or
/// task behind it) as a brief document. Opens with an imperative line like the
/// issue and task briefs do, naming the workspace since there is no ticket
/// title to head the document with.
pub fn build_brief_document(workspace_name: &str, brief: &str) -> String {
    format!(
        "Work on the following in the \"{workspace_name}\" workspace.\n\n{}\n",
        brief.trim()
    )
}

/// Shapes the tool result for a workspace whose session provisioning already
/// launched on a brief. The brief is dropped once the session has been launched
/// on it, so a brief still on the row is a launch that didn't happen.
///
/// The session key is derived rather than taken from the starter: the launch
/// happened inside provisioning, which reports the outcome on the row and not
/// to the caller.
pub fn kick_off_result(detail: &WorkspaceDetail, remote_control: bool) -> Value {
    if detail.pending_brief.is_some() {
        return json!({
            "error": "workspace is ready, but the agent session failed to start",
            "workspaceId": detail.id,
            "name": detail.name,
            "status": detail.status,
            "note": format!("Open the workspace locally and start the agent there; the work is already seeded in {WORKSPACE_BRIEF_FILE}."),
        });
    }
    json!({
        "workspaceId": detail.id,
        "name": detail.name,
        "status": detail.status,
        "repos": detail.repos.iter().map(|r| r.repo.name.as_str()).collect::<Vec<_>>(),
        "sessionName": detail.name,
        "sessionKey": agent_tab_session_key(detail.id),
        "message": session_started_message(&detail.name, remote_control),
        "briefFile": WORKSPACE_BRIEF_FILE,
    })
}

pub struct ResolveBriefInput<'a> {
    /// Heads a brief that has no task or ticket behind it.
    pub workspace_name: &'a str,
    /// Task to work from, if any. Its title and notes become the brief.
    pub task_id: Option<Uuid>,
    /// Free text to work from, on its own or as extra context beside a task.
    pub brief: Option<&'a str>,
    /// Whether a linked task should start the session working. False links the
    /// task and leaves the session at an empty prompt for the user to drive
    /// (the New Workspace form's "create" button, as against "start work"). A
    /// `brief` is worked on either way: text written to be worked on has no
    /// other purpose.
    pub start_work: bool,
}

/// Works out what a new workspace's first session should be told to do, for
/// every caller that creates one, so the document a task produces doesn't
/// depend on who asked. `Ok(None)` means no kick-off: the session opens at a
/// bare prompt.
///
/// A `task_id` that resolves to nothing is an error rather than a
/// fall-through: the task would never be linked (so archiving would never
/// complete it), and reporting work under way that nobody described is worse
/// than refusing. The text is sanitized on the way into the workspace row by
/// `create_workspace`, since it ends up in front of an auto-approved agent.
pub async fn resolve_workspace_brief(
    db: &PgPool,
    input: ResolveBriefInput<'_>,
) -> sqlx::Result<Result<Option<String>, String>> {
    let free = input.brief.filter(|b| !b.trim().is_empty());
    if let Some(task_id) = input.task_id {
        let users = |task: &Task| task.owner == TaskOwner::User;
        let Some(task) = get_task(db, task_id).await?.filter(users) else {
            return Ok(Err(
                "task not found; call list_tasks to get a valid id".to_string()
            ));
        };
        if input.start_work {
            return Ok(Ok(Some(build_task_brief(&task, free))));
        }
    }
    Ok(Ok(free.map(|free| {
        build_brief_document(input.workspace_name, free)
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn writes_the_brief_under_yarvis_and_returns_the_absolute_path() {
        let root = tempfile::tempdir().unwrap();
        let path = write_workspace_brief(root.path(), "the brief body")
            .await
            .unwrap();
        assert_eq!(path, root.path().join(WORKSPACE_BRIEF_FILE));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "the brief body");
    }

    #[tokio::test]
    async fn overwrites_a_brief_left_by_an_earlier_provision_rather_than_appending() {
        let root = tempfile::tempdir().unwrap();
        write_workspace_brief(root.path(), "first").await.unwrap();
        let path = write_workspace_brief(root.path(), "second").await.unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "second");
    }

    #[test]
    fn names_the_workspace_and_keeps_the_brief_body() {
        let doc = build_brief_document("Rename the API", "  Drop the v1 prefix.  ");
        assert_eq!(
            doc,
            "Work on the following in the \"Rename the API\" workspace.\n\nDrop the v1 prefix.\n"
        );
    }
}
