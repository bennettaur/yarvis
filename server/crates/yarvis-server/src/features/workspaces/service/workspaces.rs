//! Creating, reading and linking workspaces.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use futures_util::future::join_all;
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_db::Timestamp;
use yarvis_forge::types::pr::PrRef;

use super::remote::{
    RepoRemote, assert_safe_branch_name, parse_repo_remote, slugify, workspace_repo_folder,
};
use super::{
    Repo, Workspace, WorkspaceDetail, WorkspaceEnvFile, WorkspaceError, WorkspaceExtraWorktree,
    WorkspaceFactoryRun, WorkspaceForPr, WorkspaceRepo, WorkspaceRepoDetail, WorkspaceRepoPr,
    WorkspaceRepoStatus, WorkspaceResult, WorkspaceStatus, WorkspaceSummary, WorkspaceSummaryPr,
    is_unique_violation,
};
use crate::AppState;
use crate::features::cc::{cc_project_dir_for, latest_session_file};
use crate::features::events::{EventType, NewEvent, emit_event, last_workspace_views};
use crate::features::issues::service::{
    IssueLink, IssueLocalStatus, UpsertLinkInput, delete_link_for_workspace,
    list_links_for_workspace, sanitize_issue_text, upsert_link,
};
use crate::features::tasks::{Task, get_task};
use crate::features::web::extract::single_line;
use crate::features::workspaces::prs::{order_prs, title_pr_number};

#[derive(Debug, Clone, Default)]
pub struct CreateWorkspaceInput {
    pub name: String,
    /// Repos to build worktrees for. Empty means a scratch workspace: just a
    /// folder to run an agent in, with no repo, clone or worktree.
    pub repo_ids: Vec<Uuid>,
    /// Per repo, an existing branch to check out instead of cutting a fresh
    /// one. A repo absent from this map, or mapped to a blank string, gets the
    /// default new-branch flow.
    pub existing_branches: HashMap<Uuid, String>,
    pub task_id: Option<Uuid>,
    /// What the workspace's first agent session should work on: an issue, a
    /// ticket, a task, or a brief the chat agent composed. Stored on the row so
    /// provisioning can write it to `.yarvis/brief.md` itself and the agent
    /// launch survives the UI navigating away.
    pub brief: Option<String>,
    /// The agent harness the brief's session runs; `None` is the default.
    /// Ignored without a brief.
    pub harness: Option<String>,
    /// Claude Code tools the workspace's sessions start without (see
    /// [`Workspace::denied_tools`]).
    pub denied_tools: Vec<String>,
    /// A factory build on a repo that uses the GitHub App: every agent
    /// session in the workspace gets the builder's narrowed credentials.
    pub factory_app_builder: bool,
    /// The isolation a factory build workspace's sessions launch with, set
    /// before any can start; `None` for every other workspace.
    pub factory_builder_isolation: Option<crate::factory_lines::BuilderIsolation>,
    /// A shaping run: see [`Workspace::shaping`].
    pub shaping: bool,
    /// A container-built factory run: see [`Workspace::code_in_container`].
    /// Only the factory engine sets it.
    pub code_in_container: bool,
}

/// Finds a slug not used by any non-archived workspace, suffixing if needed.
async fn resolve_unique_slug(db: &PgPool, base: &str) -> WorkspaceResult<String> {
    let taken: HashSet<String> =
        // Only an archived workspace frees its slug.
        sqlx::query_scalar(
            "SELECT slug FROM workspaces
             WHERE status IN ('creating', 'active', 'archiving', 'error')",
        )
            .fetch_all(db)
            .await?
            .into_iter()
            .collect();
    if !taken.contains(base) {
        return Ok(base.to_string());
    }
    // A thousand same-named active workspaces means something is wrong.
    (2..1000)
        .map(|i| format!("{base}-{i}"))
        .find(|candidate| !taken.contains(candidate))
        .ok_or_else(|| WorkspaceError::invalid("could not allocate a unique workspace slug"))
}

/// Creates a workspace and its repo rows. Touches no files: provisioning
/// (clone, fetch, worktree, setup) runs separately so its output can be
/// streamed to the UI.
pub async fn create_workspace(
    state: &AppState,
    input: CreateWorkspaceInput,
) -> WorkspaceResult<Workspace> {
    let db = state.db.pool()?;
    let selected: Vec<Repo> = if input.repo_ids.is_empty() {
        Vec::new()
    } else {
        sqlx::query_as("SELECT * FROM repos WHERE id = ANY($1)")
            .bind(&input.repo_ids)
            .fetch_all(db)
            .await?
    };
    if selected.len() != input.repo_ids.len() {
        return Err(WorkspaceError::invalid("one or more repos not found"));
    }

    let name = workspace_name(db, &input).await?;
    let slug = resolve_unique_slug(db, &slugify(&name)).await?;
    let root_path = state.workspaces.root().join(&slug);
    let branch = format!("yarvis/{slug}");

    // A distinct subfolder per repo. Each repo treats its siblings' names, and
    // the folders already handed out, as taken.
    let mut folders: HashMap<Uuid, String> = HashMap::new();
    for repo in &selected {
        let mut in_use: HashSet<String> = folders.values().cloned().collect();
        in_use.extend(
            selected
                .iter()
                .filter(|other| other.id != repo.id)
                .map(|other| other.name.to_lowercase()),
        );
        let folder = workspace_repo_folder(&repo.name, &repo.owner, &in_use)
            .map_err(WorkspaceError::Invalid)?;
        folders.insert(repo.id, folder);
    }

    let mut rows = Vec::with_capacity(selected.len());
    for repo in &selected {
        let existing = input
            .existing_branches
            .get(&repo.id)
            .map(|b| b.trim().to_string())
            .filter(|b| !b.is_empty());
        if let Some(existing) = &existing {
            assert_safe_branch_name(existing).map_err(WorkspaceError::Invalid)?;
        }
        rows.push((repo, existing));
    }

    // Sanitized here rather than at each caller so every producer (issues,
    // tickets, tasks) gets the same defense against hidden instructions
    // reaching the auto-approved agent session. Sanitizing twice is a no-op.
    let pending_brief = input
        .brief
        .as_deref()
        .filter(|b| !b.trim().is_empty())
        .map(sanitize_issue_text);
    let pending_harness = pending_brief.as_ref().and(input.harness.clone());

    // One transaction so a failure part-way never leaves a half-built workspace.
    let mut tx = db.begin().await?;
    let workspace: Workspace = sqlx::query_as(
        "INSERT INTO workspaces
            (name, slug, root_path, status, pending_issue_prompt, pending_harness, denied_tools,
             factory_app_builder, factory_builder_isolation, code_in_container, shaping)
         VALUES ($1, $2, $3, 'creating', $4, $5, $6, $7, $8, $9, $10) RETURNING *",
    )
    .bind(&name)
    .bind(&slug)
    .bind(root_path.to_string_lossy().as_ref())
    .bind(&pending_brief)
    .bind(&pending_harness)
    .bind(&input.denied_tools)
    .bind(input.factory_app_builder)
    .bind(input.factory_builder_isolation.map(|mode| mode.as_str()))
    .bind(input.code_in_container)
    .bind(input.shaping)
    .fetch_one(&mut *tx)
    .await?;
    for (repo, existing) in &rows {
        let worktree = root_path.join(&folders[&repo.id]);
        sqlx::query(
            "INSERT INTO workspace_repos
               (workspace_id, repo_id, branch, existing_branch, base_branch, worktree_path)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(workspace.id)
        .bind(repo.id)
        .bind(existing.as_deref().unwrap_or(&branch))
        .bind(existing.is_some())
        .bind(repo.default_branch.as_deref().unwrap_or("main"))
        .bind(worktree.to_string_lossy().as_ref())
        .execute(&mut *tx)
        .await?;
    }
    if let Some(task_id) = input.task_id {
        sqlx::query("UPDATE tasks SET workspace_id = $1 WHERE id = $2 AND owner = 'user'")
            .bind(workspace.id)
            .bind(task_id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;

    // After the commit, so a rolled-back create leaves no event claiming a
    // workspace that doesn't exist.
    emit_event(
        db,
        NewEvent {
            source: Some("workspaces"),
            payload: Some(json!({
                "workspaceId": workspace.id,
                "name": workspace.name,
                "repos": selected.iter().map(|r| format!("{}/{}", r.owner, r.name)).collect::<Vec<_>>(),
                "fromTicket": input.brief.is_some(),
            })),
            ..NewEvent::new(EventType::WorkspaceCreated)
        },
    )
    .await;
    Ok(workspace)
}

/// Adds a registered repo to an existing workspace as a `pending` row. Does
/// not provision: the caller runs provisioning, which skips the repos already
/// ready and rewrites the workspace files. Refused mid-provision, because a
/// run in flight works from a snapshot taken before this row existed.
pub async fn add_repo_to_workspace(
    state: &AppState,
    workspace_id: Uuid,
    repo_id: Uuid,
) -> WorkspaceResult<WorkspaceRepo> {
    let db = state.db.pool()?;
    let detail = get_workspace(db, workspace_id)
        .await?
        .ok_or_else(|| WorkspaceError::not_found("workspace not found"))?;
    if !matches!(
        detail.status,
        WorkspaceStatus::Active | WorkspaceStatus::Error
    ) {
        return Err(WorkspaceError::invalid(format!(
            "cannot add a repo to a workspace that is {}",
            detail.status.as_str()
        )));
    }
    if state.workspaces.is_provisioning(workspace_id) {
        return Err(WorkspaceError::Busy(
            "provisioning is still running for this workspace".into(),
        ));
    }
    let repo = super::get_repo(db, repo_id)
        .await?
        .ok_or_else(|| WorkspaceError::not_found("repo not found"))?;
    let already_in = format!("{} is already in this workspace", repo.name);
    if detail.repos.iter().any(|wr| wr.repo_id == repo_id) {
        return Err(WorkspaceError::Invalid(already_in));
    }

    let in_use: HashSet<String> = detail
        .repos
        .iter()
        .map(|wr| wr.folder().to_string())
        .collect();
    let folder =
        workspace_repo_folder(&repo.name, &repo.owner, &in_use).map_err(WorkspaceError::Invalid)?;

    let row: WorkspaceRepo = sqlx::query_as(
        "INSERT INTO workspace_repos (workspace_id, repo_id, branch, base_branch, worktree_path)
         VALUES ($1, $2, $3, $4, $5) RETURNING *",
    )
    .bind(workspace_id)
    .bind(repo_id)
    .bind(format!("yarvis/{}", detail.slug))
    .bind(repo.default_branch.as_deref().unwrap_or("main"))
    .bind(
        Path::new(&detail.root_path)
            .join(&folder)
            .to_string_lossy()
            .as_ref(),
    )
    .fetch_one(db)
    .await
    .map_err(|e| {
        // Two adds can both pass the read above; the unique index picks the loser.
        if is_unique_violation(&e) {
            WorkspaceError::Invalid(already_in.clone())
        } else {
            e.into()
        }
    })?;

    emit_event(
        db,
        NewEvent {
            source: Some("workspaces"),
            payload: Some(json!({
                "workspaceId": workspace_id,
                "name": detail.name,
                "repo": format!("{}/{}", repo.owner, repo.name),
            })),
            ..NewEvent::new(EventType::WorkspaceRepoAdded)
        },
    )
    .await;
    Ok(row)
}

/// A workspace's ready repo named by its folder in the workspace or by its
/// name. Either is accepted: AGENTS.md names the folder, the user names the repo.
pub fn find_ready_repo<'a>(
    detail: &'a WorkspaceDetail,
    name: &str,
) -> Option<&'a WorkspaceRepoDetail> {
    let wanted = name.trim().to_lowercase();
    detail.repos.iter().find(|r| {
        r.status == WorkspaceRepoStatus::Ready
            && (r.folder().to_lowercase() == wanted || r.repo.name.to_lowercase() == wanted)
    })
}

/// The folders of a workspace's ready repos, for naming them in a refusal.
pub fn ready_repo_folders(detail: &WorkspaceDetail) -> String {
    let ready: Vec<&str> = detail
        .repos
        .iter()
        .filter(|r| r.status == WorkspaceRepoStatus::Ready)
        .map(|r| r.folder())
        .collect();
    if ready.is_empty() {
        "none".to_string()
    } else {
        ready.join(", ")
    }
}

#[derive(sqlx::FromRow)]
struct Membership {
    id: Uuid,
    workspace_id: Uuid,
    repo_status: WorkspaceRepoStatus,
    branch: String,
    name: String,
}

#[derive(sqlx::FromRow)]
struct ListedWorkspace {
    #[sqlx(flatten)]
    workspace: Workspace,
    factory_run_id: Option<Uuid>,
    factory_run_title: Option<String>,
    factory_run_number: Option<i32>,
}

/// Every workspace, oldest first. `with_activity` fills `last_active_at`, which
/// reads each agent transcript folder, so only the list the user sees asks for it.
pub async fn list_workspaces(
    state: &AppState,
    with_activity: bool,
) -> WorkspaceResult<Vec<WorkspaceSummary>> {
    let db = state.db.pool()?;
    // DISTINCT ON because no constraint stops two runs naming one workspace,
    // and the join would then list it twice.
    let listed: Vec<ListedWorkspace> = sqlx::query_as(
        "SELECT w.*, f.id AS factory_run_id, f.source_title AS factory_run_title,
                f.source_number AS factory_run_number
         FROM workspaces w
         LEFT JOIN (
            SELECT DISTINCT ON (made.workspace_id)
                   made.workspace_id, r.id, r.source_title, r.source_number
            FROM (
                SELECT planning_workspace_id AS workspace_id, id AS run_id FROM factory_runs
                UNION ALL
                SELECT workspace_id, run_id FROM factory_tickets
            ) made
            JOIN factory_runs r ON r.id = made.run_id
            WHERE made.workspace_id IS NOT NULL
            ORDER BY made.workspace_id, r.created_at DESC
         ) f ON f.workspace_id = w.id
         ORDER BY w.created_at",
    )
    .fetch_all(db)
    .await?;
    if listed.is_empty() {
        return Ok(Vec::new());
    }
    let mut factory_runs: HashMap<Uuid, WorkspaceFactoryRun> = HashMap::new();
    let mut rows: Vec<Workspace> = Vec::with_capacity(listed.len());
    for row in listed {
        if let (Some(id), Some(title)) = (row.factory_run_id, row.factory_run_title) {
            let run = WorkspaceFactoryRun {
                id,
                title,
                source_number: row.factory_run_number,
            };
            factory_runs.insert(row.workspace.id, run);
        }
        rows.push(row.workspace);
    }

    // Ordered so a multi-repo workspace's names and PR badges keep the same
    // order between refreshes.
    let memberships: Vec<Membership> = sqlx::query_as(
        "SELECT wr.id, wr.workspace_id, wr.status AS repo_status, wr.branch, r.name
         FROM workspace_repos wr JOIN repos r ON r.id = wr.repo_id
         ORDER BY r.name",
    )
    .fetch_all(db)
    .await?;
    let pr_rows: Vec<WorkspaceRepoPr> = if memberships.is_empty() {
        Vec::new()
    } else {
        sqlx::query_as(
            "SELECT * FROM workspace_repo_pr WHERE workspace_repo_id = ANY($1) AND NOT dismissed",
        )
        .bind(memberships.iter().map(|m| m.id).collect::<Vec<_>>())
        .fetch_all(db)
        .await?
    };
    let mut prs_by_repo: HashMap<Uuid, Vec<WorkspaceRepoPr>> = HashMap::new();
    for pr in pr_rows {
        prs_by_repo
            .entry(pr.workspace_repo_id)
            .or_default()
            .push(pr);
    }

    let mut names: HashMap<Uuid, Vec<String>> = HashMap::new();
    let mut prs: HashMap<Uuid, Vec<WorkspaceSummaryPr>> = HashMap::new();
    // Each repo's main PR with the repo's branch and name, for the title's number.
    let mut mains: HashMap<Uuid, Vec<(WorkspaceRepoPr, &str, &str)>> = HashMap::new();
    for m in &memberships {
        names
            .entry(m.workspace_id)
            .or_default()
            .push(m.name.clone());
        let repo_prs = order_prs(prs_by_repo.remove(&m.id).unwrap_or_default(), &m.branch);
        if let Some(main) = repo_prs.first() {
            mains.entry(m.workspace_id).or_default().push((
                main.clone(),
                m.branch.as_str(),
                m.name.as_str(),
            ));
        }
        // A torn-down worktree stops being polled, so its cache is frozen: an
        // archived workspace must not keep showing a live PR badge.
        if m.repo_status == WorkspaceRepoStatus::Removed {
            continue;
        }
        let list = prs.entry(m.workspace_id).or_default();
        for p in repo_prs {
            list.push(WorkspaceSummaryPr {
                repo_name: m.name.clone(),
                pr_number: p.pr_number,
                pr_state: p.pr_state,
                is_draft: p.is_draft,
                mergeable: p.mergeable,
                check_rollup: p.check_rollup,
                review_decision: p.review_decision,
            });
        }
    }

    let last_active = if with_activity {
        let live: Vec<&Workspace> = rows
            .iter()
            .filter(|w| w.status != WorkspaceStatus::Archived)
            .collect();
        last_activity(state, db, &live).await?
    } else {
        HashMap::new()
    };

    Ok(rows
        .into_iter()
        .map(|w| WorkspaceSummary {
            repo_names: names.remove(&w.id).unwrap_or_default(),
            prs: prs.remove(&w.id).unwrap_or_default(),
            main_pr_number: mains.remove(&w.id).and_then(title_pr_number),
            last_active_at: last_active.get(&w.id).copied(),
            code_in_container: w.code_in_container,
            factory_run: factory_runs.remove(&w.id),
            id: w.id,
            name: w.name,
            slug: w.slug,
            status: w.status,
            root_path: w.root_path,
            summary: w.summary,
            merged_pr_url: w.merged_pr_url,
            error: w.error,
            created_at: w.created_at,
            updated_at: w.updated_at,
            archived_at: w.archived_at,
        })
        .collect())
}

/// The latest of each workspace's creation, last view and last agent transcript write.
async fn last_activity(
    state: &AppState,
    db: &PgPool,
    rows: &[&Workspace],
) -> WorkspaceResult<HashMap<Uuid, Timestamp>> {
    if rows.is_empty() {
        return Ok(HashMap::new());
    }
    let views = last_workspace_views(db).await?;
    let home = &state.claude_home;
    let transcripts = join_all(rows.iter().map(|w| async move {
        // The agent tab is launched at the workspace root, so that is the
        // project its transcripts are filed under.
        latest_session_file(home, &cc_project_dir_for(&w.root_path))
            .await
            .ok()
            .flatten()
            .map(|file| file.mtime_ms)
    }))
    .await;
    Ok(rows
        .iter()
        .zip(transcripts)
        .map(|(w, transcript_ms)| {
            let mut latest = w.created_at;
            if let Some(view) = views.get(&w.id.to_string()) {
                latest = latest.max(*view);
            }
            if let Some(at) =
                transcript_ms.and_then(|ms| chrono::DateTime::from_timestamp_millis(ms as i64))
            {
                latest = latest.max(Timestamp(at));
            }
            (w.id, latest)
        })
        .collect())
}

/// Whether workspace `id` is a container build's; `false` when there is no
/// such workspace. Callers that guard the host decide for themselves what
/// an error means.
pub async fn code_in_container(db: &PgPool, id: Uuid) -> sqlx::Result<bool> {
    sqlx::query_scalar::<_, bool>("SELECT code_in_container FROM workspaces WHERE id = $1")
        .bind(id)
        .fetch_optional(db)
        .await
        .map(|found| found.unwrap_or(false))
}

pub async fn get_workspace(db: &PgPool, id: Uuid) -> sqlx::Result<Option<WorkspaceDetail>> {
    let Some(workspace) = sqlx::query_as::<_, Workspace>("SELECT * FROM workspaces WHERE id = $1")
        .bind(id)
        .fetch_optional(db)
        .await?
    else {
        return Ok(None);
    };

    let wr_rows: Vec<WorkspaceRepo> =
        sqlx::query_as("SELECT * FROM workspace_repos WHERE workspace_id = $1 ORDER BY created_at")
            .bind(id)
            .fetch_all(db)
            .await?;
    let wr_ids: Vec<Uuid> = wr_rows.iter().map(|r| r.id).collect();
    let repo_ids: Vec<Uuid> = wr_rows.iter().map(|r| r.repo_id).collect();

    let (repos, prs, extras, env_files, tasks, issues) = if wr_rows.is_empty() {
        (
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            tasks_for_workspace(db, id).await?,
            list_links_for_workspace(db, id).await?,
        )
    } else {
        tokio::try_join!(
            sqlx::query_as::<_, Repo>("SELECT * FROM repos WHERE id = ANY($1)")
                .bind(&repo_ids)
                .fetch_all(db),
            sqlx::query_as::<_, WorkspaceRepoPr>(
                "SELECT * FROM workspace_repo_pr WHERE workspace_repo_id = ANY($1)",
            )
            .bind(&wr_ids)
            .fetch_all(db),
            sqlx::query_as::<_, WorkspaceExtraWorktree>(
                "SELECT * FROM workspace_extra_worktrees WHERE workspace_repo_id = ANY($1)
                 ORDER BY created_at",
            )
            .bind(&wr_ids)
            .fetch_all(db),
            sqlx::query_as::<_, WorkspaceEnvFile>(
                "SELECT * FROM workspace_env_files WHERE workspace_repo_id = ANY($1)",
            )
            .bind(&wr_ids)
            .fetch_all(db),
            tasks_for_workspace(db, id),
            list_links_for_workspace(db, id),
        )?
    };
    let repo_by_id: HashMap<Uuid, Repo> = repos.into_iter().map(|r| (r.id, r)).collect();

    let mut details = Vec::with_capacity(wr_rows.len());
    for wr in wr_rows {
        let Some(repo) = repo_by_id.get(&wr.repo_id).cloned() else {
            continue;
        };
        let ordered = order_prs(
            prs.iter().filter(|p| p.workspace_repo_id == wr.id).cloned(),
            &wr.branch,
        );
        details.push(WorkspaceRepoDetail {
            pr: ordered.first().cloned(),
            prs: ordered,
            extra_worktrees: extras
                .iter()
                .filter(|e| e.workspace_repo_id == wr.id)
                .cloned()
                .collect(),
            env_file: env_files
                .iter()
                .find(|f| f.workspace_repo_id == wr.id)
                .cloned(),
            repo,
            row: wr,
        });
    }

    let main_pr_number = title_pr_number(
        details
            .iter()
            .filter_map(|d| Some((d.pr.as_ref()?, d.branch.as_str(), d.repo.name.as_str()))),
    );

    Ok(Some(WorkspaceDetail {
        workspace,
        main_pr_number,
        repos: details,
        tasks,
        issues,
    }))
}

/// The name a new workspace gets. It heads the instructions its sessions load
/// and goes in the event log, both unfenced, so it is one line, and never a
/// title a coding agent wrote.
async fn workspace_name(db: &PgPool, input: &CreateWorkspaceInput) -> sqlx::Result<String> {
    let name = single_line(&input.name);
    if let Some(task_id) = input.task_id
        && let Some(task) = get_task(db, task_id).await?
        && task.agent_written()
        && single_line(&task.title) == name
    {
        return Ok(task.neutral_name());
    }
    Ok(name)
}

async fn tasks_for_workspace(db: &PgPool, workspace_id: Uuid) -> sqlx::Result<Vec<Task>> {
    sqlx::query_as("SELECT * FROM tasks WHERE workspace_id = $1 ORDER BY created_at")
        .bind(workspace_id)
        .fetch_all(db)
        .await
}

pub async fn get_workspace_repo(db: &PgPool, id: Uuid) -> WorkspaceResult<WorkspaceRepo> {
    sqlx::query_as("SELECT * FROM workspace_repos WHERE id = $1")
        .bind(id)
        .fetch_optional(db)
        .await?
        .ok_or_else(|| WorkspaceError::not_found("workspace repo not found"))
}

/// Changes a workspace's display name. The slug, folder and branch keep the
/// name the workspace was created with: a live agent session runs in that
/// folder and the branch may already be pushed.
pub async fn rename_workspace(
    db: &PgPool,
    id: Uuid,
    name: &str,
) -> sqlx::Result<Option<Workspace>> {
    sqlx::query_as("UPDATE workspaces SET name = $2, updated_at = now() WHERE id = $1 RETURNING *")
        .bind(id)
        .bind(single_line(name))
        .fetch_optional(db)
        .await
}

/// Links one of the user's tasks to a workspace; archiving the workspace will
/// complete it. False when there is no such task.
pub async fn link_task(db: &PgPool, workspace_id: Uuid, task_id: Uuid) -> sqlx::Result<bool> {
    let updated =
        sqlx::query("UPDATE tasks SET workspace_id = $1 WHERE id = $2 AND owner = 'user'")
            .bind(workspace_id)
            .bind(task_id)
            .execute(db)
            .await?;
    Ok(updated.rows_affected() > 0)
}

/// Detaches a task from a workspace, only when it is this workspace's task.
pub async fn unlink_task(db: &PgPool, workspace_id: Uuid, task_id: Uuid) -> sqlx::Result<bool> {
    let updated =
        sqlx::query("UPDATE tasks SET workspace_id = NULL WHERE id = $1 AND workspace_id = $2")
            .bind(task_id)
            .bind(workspace_id)
            .execute(db)
            .await?;
    Ok(updated.rows_affected() > 0)
}

#[derive(Debug, Clone)]
pub struct LinkIssueInput {
    pub provider: String,
    pub source_key: String,
    pub external_id: String,
    pub title: Option<String>,
    pub url: Option<String>,
}

/// Links an issue to a workspace through the shared issue-link table.
/// Idempotent per issue: re-linking points the issue at this workspace. `None`
/// when the workspace doesn't exist, rather than a raw foreign-key error.
pub async fn link_issue(
    db: &PgPool,
    workspace_id: Uuid,
    input: LinkIssueInput,
) -> sqlx::Result<Option<IssueLink>> {
    let exists: Option<Uuid> = sqlx::query_scalar("SELECT id FROM workspaces WHERE id = $1")
        .bind(workspace_id)
        .fetch_optional(db)
        .await?;
    if exists.is_none() {
        return Ok(None);
    }
    upsert_link(
        db,
        &UpsertLinkInput {
            provider: input.provider,
            source_key: input.source_key,
            external_id: input.external_id,
            title: input.title,
            url: input.url,
            workspace_id,
            local_status: Some(IssueLocalStatus::InProgress),
        },
    )
    .await
    .map(Some)
}

/// Detaches an issue from a workspace, only this workspace's link.
pub async fn unlink_issue(
    db: &PgPool,
    workspace_id: Uuid,
    provider: &str,
    source_key: &str,
    external_id: &str,
) -> sqlx::Result<bool> {
    delete_link_for_workspace(db, workspace_id, provider, source_key, external_id).await
}

/// A PR identity the backlink matches against, tagged by provider so GitHub
/// (owner/repo) and Azure DevOps (org/project/repo) are compared on the right
/// fields. `number` is the PR number on GitHub and the pull-request id on
/// Azure; both are stored in the cache's `pr_number` column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrLocator {
    Github {
        owner: String,
        repo: String,
        number: i64,
    },
    Azure {
        org: String,
        project: String,
        repo: String,
        number: i64,
    },
}

impl PrLocator {
    fn number(&self) -> i64 {
        match self {
            Self::Github { number, .. } | Self::Azure { number, .. } => *number,
        }
    }
}

/// True when a repo's parsed clone URL is the same repo the locator names,
/// compared without case as both providers do.
fn remote_matches_locator(remote: Option<RepoRemote>, locator: &PrLocator) -> bool {
    match (remote, locator) {
        (
            Some(RepoRemote::Github { owner, repo }),
            PrLocator::Github {
                owner: lo,
                repo: lr,
                ..
            },
        ) => owner.eq_ignore_ascii_case(lo) && repo.eq_ignore_ascii_case(lr),
        (
            Some(RepoRemote::Azure { org, project, repo }),
            PrLocator::Azure {
                org: lo,
                project: lp,
                repo: lr,
                ..
            },
        ) => {
            org.eq_ignore_ascii_case(lo)
                && project.eq_ignore_ascii_case(lp)
                && repo.eq_ignore_ascii_case(lr)
        }
        _ => false,
    }
}

#[derive(sqlx::FromRow)]
struct PrCandidate {
    #[sqlx(flatten)]
    workspace: WorkspaceForPr,
    clone_url: String,
}

/// Finds a non-archived workspace whose repo raised the given PR, matched
/// through the poller's PR cache. The cache row carries only the PR number, so
/// candidates are narrowed by number in SQL and then confirmed by parsing each
/// repo's clone URL, which keeps the match provider-aware without a provider
/// column on `repos`.
pub async fn find_workspace_for_pr(
    db: &PgPool,
    locator: &PrLocator,
) -> sqlx::Result<Option<WorkspaceForPr>> {
    let Ok(number) = i32::try_from(locator.number()) else {
        return Ok(None);
    };
    // A PR can be linked to several workspaces, one of them by number from
    // elsewhere. The workspace whose own branch it merges from is the one it
    // belongs to; then the one that has held the repo longest, so a tie is stable.
    let candidates: Vec<PrCandidate> = sqlx::query_as(
        "SELECT w.id, w.name, w.slug, w.status, workspace_repos.id AS workspace_repo_id, r.clone_url
         FROM workspace_repo_pr
         JOIN workspace_repos ON workspace_repos.id = workspace_repo_pr.workspace_repo_id
         JOIN repos r ON r.id = workspace_repos.repo_id
         JOIN workspaces w ON w.id = workspace_repos.workspace_id
         WHERE workspace_repo_pr.pr_number = $1
           AND NOT workspace_repo_pr.dismissed
           AND w.status <> 'archived'
           -- A container build's code isn't on this Mac to open.
           AND NOT w.code_in_container
         ORDER BY coalesce(workspace_repo_pr.head_branch = workspace_repos.branch, false) DESC,
                  workspace_repos.created_at ASC",
    )
    .bind(number)
    .fetch_all(db)
    .await?;
    Ok(candidates
        .into_iter()
        .find(|c| remote_matches_locator(parse_repo_remote(&c.clone_url), locator))
        .map(|c| c.workspace))
}

/// A non-archived workspace already holding a worktree on a repo's branch.
///
/// [`find_workspace_for_pr`] answers from the poller's PR cache, which is
/// written only for workspaces already provisioned, so it cannot see one
/// created moments ago, which is exactly the window a second click lands in.
/// This reads what the create path itself writes, so it holds from the moment
/// the workspace row exists. Branch names are compared as git compares them,
/// case included.
pub async fn find_workspace_on_branch(
    db: &PgPool,
    repo_id: Uuid,
    branch: &str,
) -> sqlx::Result<Option<WorkspaceForPr>> {
    sqlx::query_as(
        "SELECT w.id, w.name, w.slug, w.status, wr.id AS workspace_repo_id
         FROM workspace_repos wr JOIN workspaces w ON w.id = wr.workspace_id
         WHERE wr.repo_id = $1 AND wr.branch = $2 AND w.status <> 'archived'
           AND NOT w.code_in_container
         LIMIT 1",
    )
    .bind(repo_id)
    .bind(branch)
    .fetch_optional(db)
    .await
}

/// The registered repo a PR belongs to, matched the way
/// [`find_workspace_for_pr`] matches. `None` when the repo isn't registered.
pub async fn find_repo_for_pr(db: &PgPool, locator: &PrLocator) -> sqlx::Result<Option<Repo>> {
    // Every row, because the clone URL is the only field that carries the
    // provider identity: `repos.owner`/`repo` are filled by the GitHub-shaped
    // parser even for Azure rows, so there is nothing to narrow on in SQL.
    Ok(super::list_repos(db)
        .await?
        .into_iter()
        .find(|repo| remote_matches_locator(parse_repo_remote(&repo.clone_url), locator)))
}

/// The provider identity of a workspace repo's PR, from its clone URL, the
/// same derivation the poller uses to find the PR. `None` when the clone URL
/// names no provider PRs can be read from.
pub fn workspace_pr_ref(repo: &Repo, pr_number: i64) -> Option<PrRef> {
    match parse_repo_remote(&repo.clone_url) {
        Some(RepoRemote::Azure { org, project, repo }) => Some(PrRef::Azure {
            org,
            project,
            repo,
            pr_id: pr_number,
        }),
        remote => {
            // GitHub owner/repo are stored on the row at registration; the
            // poller falls back to them when the clone URL doesn't parse.
            let (owner, name) = match remote {
                Some(RepoRemote::Github { owner, repo }) => (owner, repo),
                _ => (repo.owner.clone(), repo.repo.clone()),
            };
            if owner.is_empty() || name.is_empty() {
                return None;
            }
            Some(PrRef::Github {
                owner,
                repo: name,
                number: pr_number,
            })
        }
    }
}
