//! Provisioning: per repo, ensure the primary clone, refresh its default
//! branch, cut a worktree and run the setup script, then write the workspace
//! files and launch the kick-off session a brief is waiting for.

use std::collections::VecDeque;
use std::future::Future;
use std::path::Path;
use std::sync::{Arc, Mutex};

use futures_util::future::{BoxFuture, join_all};
use serde::Serialize;
use serde_json::json;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use uuid::Uuid;
use yarvis_git::exec::run_setup_script;
use yarvis_git::{
    GitRunner, add_existing_branch_worktree, branch_exists, create_worktree, detect_default_branch,
    ensure_primary_clone, existing_worktree, fetch_branch, update_default_branch,
};

use super::remote::assert_safe_branch_name;
use super::session_side::{write_claude_settings, write_mcp_config};
use super::{
    CreateWorkspaceInput, WorkspaceDetail, WorkspaceError, WorkspaceRepoDetail,
    WorkspaceRepoStatus, WorkspaceResult, WorkspaceStatus, check_detail_integrity,
    create_workspace, get_workspace,
};
use crate::AppState;
use crate::features::core::{Core, SpawnAgentSession};
use crate::features::events::{EventType, NewEvent, emit_event};
use crate::features::factory::shaping;
use crate::features::tasks::task_summary_line;
use crate::features::workspaces::brief::write_workspace_brief;
use crate::features::workspaces::claude_assets::sync_claude_assets;
use crate::features::workspaces::harnesses::{harness_still_startable, list_agent_harnesses};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(
    tag = "type",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum ProvisionEvent {
    RepoStart {
        workspace_repo_id: Uuid,
        repo: String,
    },
    Log {
        workspace_repo_id: Uuid,
        text: String,
    },
    RepoDone {
        workspace_repo_id: Uuid,
        status: WorkspaceRepoStatus,
        exit_code: i32,
    },
    RepoError {
        workspace_repo_id: Uuid,
        message: String,
    },
    Done {
        status: WorkspaceStatus,
    },
    Error {
        message: String,
    },
}

impl ProvisionEvent {
    /// Whether the run ends with this event.
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Done { .. } | Self::Error { .. })
    }
}

/// Starts a kick-off session. Injectable so provisioning is testable without
/// the core's PTY manager.
pub type SessionStarter =
    Arc<dyn Fn(SpawnAgentSession) -> BoxFuture<'static, Result<(), String>> + Send + Sync>;

#[derive(Debug, Clone, Copy, Default)]
pub struct ProvisionOptions {
    /// Launch the kick-off session with Remote Control. Off by default: a
    /// kick-off started at the machine opens in a tab the user is on their way
    /// to. The chat agent turns it on when the request came from somewhere the
    /// user isn't.
    pub remote_control: bool,
}

/// How many progress events a run keeps for replay. Setup-script output can be
/// long, so a late subscriber gets the tail rather than the whole log.
const PROVISION_HISTORY_CAP: usize = 500;

/// A provisioning run in flight, with what it takes for a second caller to
/// follow along rather than be turned away.
pub struct ProvisionRun {
    inner: Mutex<RunInner>,
}

#[derive(Default)]
struct RunInner {
    /// Recent events, replayed to a subscriber that joined mid-run.
    history: VecDeque<ProvisionEvent>,
    subscribers: Vec<UnboundedSender<ProvisionEvent>>,
}

impl ProvisionRun {
    fn new() -> Self {
        Self {
            inner: Mutex::new(RunInner::default()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, RunInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Records the event for replay and hands it to every subscriber in one
    /// step under the lock, so a subscriber joining meanwhile neither misses it
    /// nor gets it twice. A subscriber whose stream went away is dropped.
    fn emit(&self, event: ProvisionEvent) {
        let mut inner = self.lock();
        inner.history.push_back(event.clone());
        if inner.history.len() > PROVISION_HISTORY_CAP {
            inner.history.pop_front();
        }
        inner
            .subscribers
            .retain(|subscriber| subscriber.send(event.clone()).is_ok());
    }

    /// Replays the recent events and streams the rest until the run ends. This
    /// is what makes a kicked-off workspace resumable: reopening its view while
    /// provisioning runs re-drives the same endpoint and follows the same run.
    /// Dropping the receiver detaches the follower and never cancels the run.
    fn follow(&self) -> UnboundedReceiver<ProvisionEvent> {
        let (tx, rx) = unbounded_channel();
        let mut inner = self.lock();
        for event in &inner.history {
            let _ = tx.send(event.clone());
        }
        inner.subscribers.push(tx);
        rx
    }

    /// Ends every subscriber's stream once the terminal event is out.
    fn close(&self) {
        self.lock().subscribers.clear();
    }
}

/// Follows a provisioning run already in flight, if there is one.
pub fn follow_provision(
    state: &AppState,
    workspace_id: Uuid,
) -> Option<UnboundedReceiver<ProvisionEvent>> {
    state
        .workspaces
        .provisioning()
        .get(&workspace_id)
        .map(|run| run.follow())
}

/// Starts provisioning a workspace, or follows the run already in flight, and
/// returns its progress. The run itself goes on in the background whether or
/// not anyone reads the stream: finishing without an audience is the point.
///
/// Idempotent enough to retry: a repo already `ready` or `removed` is skipped,
/// and one that stopped part-way adopts the worktree its attempt did cut
/// rather than failing on it again (see `ensure_worktree`).
pub fn provision_workspace(
    state: &AppState,
    workspace_id: Uuid,
    opts: ProvisionOptions,
) -> UnboundedReceiver<ProvisionEvent> {
    let (run, receiver) = {
        let mut runs = state.workspaces.provisioning();
        if let Some(run) = runs.get(&workspace_id) {
            return run.follow();
        }
        let run = Arc::new(ProvisionRun::new());
        let receiver = run.follow();
        runs.insert(workspace_id, run.clone());
        (run, receiver)
    };
    let state = state.clone();
    tokio::spawn(async move {
        let terminal = match run_provision(&state, workspace_id, opts, &run).await {
            Ok(status) => ProvisionEvent::Done { status },
            Err(e) => {
                // Reported rather than rethrown, so every subscriber gets the
                // same terminal event. Emitted before recording: a failed
                // database write is the likeliest way here, and writing first
                // would cost every subscriber the event this exists to deliver.
                let message = e.to_string();
                run.emit(ProvisionEvent::Error {
                    message: message.clone(),
                });
                // The status turns the workspace's button into a retry; the
                // event above is what callers wait on.
                if let Ok(db) = state.db.pool() {
                    let _ = sqlx::query(
                        "UPDATE workspaces SET status = 'error', error = $2, updated_at = now()
                         WHERE id = $1",
                    )
                    .bind(workspace_id)
                    .bind(&message)
                    .execute(db)
                    .await;
                }
                state.workspaces.provisioning().remove(&workspace_id);
                run.close();
                return;
            }
        };
        run.emit(terminal);
        state.workspaces.provisioning().remove(&workspace_id);
        run.close();
    });
    receiver
}

/// Opens a workspace for rows the user's click has claimed. Its session starts
/// on the brief once it is provisioned. `release` gives the rows back when the
/// workspace can't be made, and `link` points them at it. The outer error is a
/// database failure; the inner one is what the user is told.
pub async fn open_claimed_workspace<L: Future<Output = sqlx::Result<()>>>(
    state: &AppState,
    input: impl Future<Output = Result<CreateWorkspaceInput, String>>,
    release: impl Future<Output = sqlx::Result<()>>,
    link: impl Fn(Uuid) -> L,
) -> Result<Result<Uuid, String>, String> {
    let made = async {
        create_workspace(state, input.await?)
            .await
            .map_err(|e| e.to_string())
    };
    let workspace_id = match made.await {
        Ok(workspace) => workspace.id,
        Err(e) => {
            release.await.map_err(|e| e.to_string())?;
            return Ok(Err(e));
        }
    };
    // It runs on by itself, and the workspace shows how it goes and retries it.
    let _ = provision_workspace(state, workspace_id, ProvisionOptions::default());
    // The session is under way whether or not the page can point at it.
    if link(workspace_id).await.is_err()
        && let Err(e) = link(workspace_id).await
    {
        tracing::warn!("[workspaces] couldn't link suggestions to workspace {workspace_id}: {e}");
    }
    Ok(Ok(workspace_id))
}

/// Provisions a workspace and waits for the run to end. Returns its terminal event.
pub async fn provision_and_wait(
    state: &AppState,
    workspace_id: Uuid,
    opts: ProvisionOptions,
) -> ProvisionEvent {
    let mut events = provision_workspace(state, workspace_id, opts);
    let mut last = None;
    while let Some(event) = events.recv().await {
        if event.is_terminal() {
            last = Some(event);
        }
    }
    last.unwrap_or_else(|| ProvisionEvent::Error {
        message: "provisioning ended without a result".into(),
    })
}

/// The run's body. Returns the workspace's final status, or an error that
/// stopped the run outright.
async fn run_provision(
    state: &AppState,
    id: Uuid,
    opts: ProvisionOptions,
    run: &ProvisionRun,
) -> WorkspaceResult<WorkspaceStatus> {
    let db = state.db.pool()?;
    let Some(detail) = get_workspace(db, id).await? else {
        return Err(WorkspaceError::not_found("workspace not found"));
    };

    if detail.code_in_container {
        return provision_in_container(db, &detail).await;
    }

    // A scratch workspace (no repos) has no worktree to create its root
    // folder as a side effect.
    if detail.repos.is_empty() {
        tokio::fs::create_dir_all(&detail.root_path)
            .await
            .map_err(|e| WorkspaceError::invalid(e.to_string()))?;
    }

    // Distinct repos provision concurrently; the repo lock still serializes
    // work on a primary clone shared with another workspace.
    join_all(detail.repos.iter().map(|wr| provision_repo(state, wr, run))).await;

    let after = get_workspace(db, id).await?;
    if let Some(after) = &after {
        write_workspace_files(state, after).await;
        check_detail_integrity(state, after).await;
    }
    let all_ready = after.as_ref().is_some_and(|a| {
        a.repos.iter().all(|r| {
            matches!(
                r.status,
                WorkspaceRepoStatus::Ready | WorkspaceRepoStatus::Removed
            )
        })
    });
    let mut status = if all_ready {
        WorkspaceStatus::Active
    } else {
        WorkspaceStatus::Error
    };
    let mut error = (!all_ready).then(|| "one or more repos failed".to_string());

    // Finish the "Start work" kick-off before reporting the workspace active,
    // so by the time anything can see it there is already a session to attach
    // to. Seeding the brief and launching the agent are the last two steps of
    // provisioning, not a UI's follow-up.
    if let Some(after) = after.as_ref().filter(|_| status == WorkspaceStatus::Active)
        && let Some(brief) = &after.pending_brief
    {
        match write_workspace_brief(Path::new(&after.root_path), brief).await {
            Ok(_) => launch_kick_off_session(state, after, opts.remote_control).await,
            Err(e) => {
                status = WorkspaceStatus::Error;
                error = Some(format!("could not write the brief file: {e}"));
            }
        }
    }

    sqlx::query("UPDATE workspaces SET status = $2, error = $3, updated_at = now() WHERE id = $1")
        .bind(id)
        .bind(status)
        .bind(error)
        .execute(db)
        .await?;
    Ok(status)
}

async fn set_repo_row(state: &AppState, id: Uuid, query: &'static str, value: Option<String>) {
    let Ok(db) = state.db.pool() else { return };
    if let Err(e) = sqlx::query(query).bind(id).bind(value).execute(db).await {
        tracing::error!("[workspaces] could not update workspace repo {id}: {e}");
    }
}

async fn provision_repo(state: &AppState, wr: &WorkspaceRepoDetail, run: &ProvisionRun) {
    if matches!(
        wr.status,
        WorkspaceRepoStatus::Ready | WorkspaceRepoStatus::Removed
    ) {
        return;
    }
    run.emit(ProvisionEvent::RepoStart {
        workspace_repo_id: wr.id,
        repo: wr.repo.name.clone(),
    });
    set_repo_row(
        state,
        wr.id,
        "UPDATE workspace_repos SET status = 'provisioning', error = $2 WHERE id = $1",
        None,
    )
    .await;

    let outcome = match prepare_worktree(state, wr).await {
        Ok(()) => run_setup(state, wr, run).await,
        Err(e) => Err(e),
    };
    match outcome {
        Ok(0) => {
            set_repo_row(
                state,
                wr.id,
                "UPDATE workspace_repos SET status = 'ready', error = $2 WHERE id = $1",
                None,
            )
            .await;
            run.emit(ProvisionEvent::RepoDone {
                workspace_repo_id: wr.id,
                status: WorkspaceRepoStatus::Ready,
                exit_code: 0,
            });
        }
        outcome => {
            let message = match outcome {
                Ok(code) => format!("setup script exited {code}"),
                Err(e) => e,
            };
            set_repo_row(
                state,
                wr.id,
                "UPDATE workspace_repos SET status = 'error', error = $2 WHERE id = $1",
                Some(message.clone()),
            )
            .await;
            run.emit(ProvisionEvent::RepoError {
                workspace_repo_id: wr.id,
                message,
            });
        }
    }
}

/// Clone, refresh the default branch and put the worktree in place, under the
/// repo lock.
async fn prepare_worktree(state: &AppState, wr: &WorkspaceRepoDetail) -> Result<(), String> {
    let ws = &state.workspaces;
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let _lock = ws.repo_locks().lock(&wr.repo_id.to_string()).await;
    let repo = &wr.repo;
    let clone = Path::new(&repo.primary_clone_path);
    let git = ws.git();
    ensure_primary_clone(git, &repo.clone_url, clone)
        .await
        .map_err(|e| e.to_string())?;

    let detected = detect_default_branch(git, clone)
        .await
        .map_err(|e| e.to_string())?;
    let base = detected
        .clone()
        .or_else(|| repo.default_branch.clone())
        .unwrap_or_else(|| "main".to_string());
    if detected.is_some() && detected != repo.default_branch {
        sqlx::query("UPDATE repos SET default_branch = $2, updated_at = now() WHERE id = $1")
            .bind(repo.id)
            .bind(&detected)
            .execute(db)
            .await
            .map_err(|e| e.to_string())?;
    }
    update_default_branch(git, clone, &base)
        .await
        .map_err(|e| e.to_string())?;

    let branch = ensure_worktree(git, wr, &base).await?;
    sqlx::query("UPDATE workspace_repos SET branch = $2, base_branch = $3 WHERE id = $1")
        .bind(wr.id)
        .bind(branch)
        .bind(base)
        .execute(db)
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Runs the repo's setup script, if it has one, and records its log tail.
/// Returns its exit code.
async fn run_setup(
    state: &AppState,
    wr: &WorkspaceRepoDetail,
    run: &ProvisionRun,
) -> Result<i32, String> {
    let Some(script) = wr
        .repo
        .setup_script
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    else {
        return Ok(0);
    };
    let workspace_repo_id = wr.id;
    let mut on_chunk = |_, text: &str| {
        run.emit(ProvisionEvent::Log {
            workspace_repo_id,
            text: text.to_string(),
        })
    };
    let setup = run_setup_script(
        wr.worktree_path.clone().into(),
        script,
        &mut on_chunk,
        Vec::new(),
    )
    .await
    .map_err(|e| e.to_string())?;
    let db = state.db.pool().map_err(|e| e.to_string())?;
    sqlx::query("UPDATE workspace_repos SET setup_log = $2, setup_exit_code = $3 WHERE id = $1")
        .bind(wr.id)
        .bind(&setup.log_tail)
        .bind(setup.exit_code)
        .execute(db)
        .await
        .map_err(|e| e.to_string())?;
    Ok(setup.exit_code)
}

/// Puts a worktree at the row's path and answers with the branch it ends up on.
/// Everything after this can fail (the setup script most often), so a retry
/// expects the worktree to be there already and adopts it. Cutting it again
/// would make a failed provision unrecoverable: `worktree add` refuses the path.
///
/// A branch that already exists is still never reused: an archived workspace
/// frees its slug while leaving its branch behind, so a new workspace cuts a
/// distinct branch beside it rather than landing on the old one's commits.
async fn ensure_worktree(
    git: &dyn GitRunner,
    wr: &WorkspaceRepoDetail,
    base: &str,
) -> Result<String, String> {
    let clone = Path::new(&wr.repo.primary_clone_path);
    let worktree = Path::new(&wr.worktree_path);

    if let Some(existing) = existing_worktree(git, clone, worktree)
        .await
        .map_err(|e| e.to_string())?
    {
        // A detached worktree has no branch to record, and every later merge,
        // push and diff reads the column.
        let Some(branch) = existing.branch else {
            return Err(format!(
                "{} is on a detached HEAD — check a branch out there, or remove it, to provision again",
                wr.worktree_path
            ));
        };
        // What is checked out wins over the row, and it is the one branch name
        // that reaches the row from outside our own naming.
        assert_safe_branch_name(&branch)?;
        return Ok(branch);
    }

    if wr.existing_branch {
        // The user's branch as-is; `base` still stands as the diff base.
        fetch_branch(git, clone, &wr.branch)
            .await
            .map_err(|e| e.to_string())?;
        add_existing_branch_worktree(git, clone, worktree, &wr.branch)
            .await
            .map_err(|e| e.to_string())?;
        return Ok(wr.branch.clone());
    }

    let branch = if branch_exists(git, clone, &wr.branch)
        .await
        .map_err(|e| e.to_string())?
    {
        format!("{}-{}", wr.branch, &wr.workspace_id.to_string()[..8])
    } else {
        wr.branch.clone()
    };
    create_worktree(git, clone, worktree, &branch, base)
        .await
        .map_err(|e| e.to_string())?;
    Ok(branch)
}

/// The workspace root's AGENTS.md. Claude starts in the workspace root rather
/// than one repo, so it can work across every repo there, and without this it
/// can take the root itself for the project.
fn agents_md(detail: &WorkspaceDetail, copied_any: bool) -> String {
    let root = Path::new(&detail.root_path);
    let mut lines: Vec<String> = vec![
        format!("# Workspace: {}", detail.name),
        String::new(),
        "This is a Yarvis workspace. Claude is started here, in the workspace root,".into(),
        "rather than inside a single repo, so it can work across every repo listed".into(),
        "below in one session. Each repo is already cloned and checked out on its".into(),
        "own branch — there's no need to clone or switch branches.".into(),
        String::new(),
        "## Repos".into(),
        String::new(),
    ];
    for wr in &detail.repos {
        let path = Path::new(&wr.worktree_path)
            .strip_prefix(root)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| wr.worktree_path.clone());
        let path = if path.is_empty() { ".".into() } else { path };
        lines.push(format!(
            "- **{}** ({}/{}): `{path}`, checked out on branch `{}` (base `{}`)",
            wr.repo.name, wr.repo.owner, wr.repo.repo, wr.branch, wr.base_branch
        ));
    }

    if copied_any {
        lines.extend(
            [
                "",
                "## Skills and agents",
                "",
                "Each repo's `.claude/skills` and `.claude/agents` have been copied into",
                "this workspace root's `.claude` directory, because Claude Code only",
                "discovers them under the directory it starts in. They are available from",
                "here — no need to change into a repo to reach one. A name two repos share,",
                "or one already taken by something you put in this root yourself, arrives",
                "prefixed with the repo's directory name.",
                "The copies are a snapshot taken when the workspace was provisioned; edit",
                "the original under the repo, not the copy.",
            ]
            .map(String::from),
        );
    }

    if !detail.repos.is_empty() {
        lines.extend(
            [
                "",
                "## Running a repo's tools",
                "",
                "Tooling belongs to a repo, not to this root: change into the repo's",
                "directory before running its commands. Check what pins its runtime",
                "versions first — a `mise.toml`, `.tool-versions`, `.nvmrc`, `.python-version`",
                "or `Gemfile` — and go through that manager rather than whatever happens to",
                "be on `PATH` here. With mise that is `mise install` once, then",
                "`mise exec -- <command>`.",
                "",
                "The same goes for committing and pushing. A repo's git hooks (lefthook,",
                "husky, pre-commit) call its tools, so run `git commit` and `git push` from",
                "inside the repo's directory. With mise that is `mise exec -- git commit`.",
                "From this root the hooks fail, or run against the wrong tool versions.",
                "",
                "## Extra worktrees",
                "",
                "If you need another worktree of a repo (one per branch of a stack, say),",
                "create it with the Yarvis MCP tool `add_worktree`, giving the repo's folder",
                "and the branch. It puts the worktree in this workspace folder, beside the",
                "repo's own, and lets this session's sandbox commit, rebase and push there.",
                "Don't run `git worktree add` yourself, inside or outside the sandbox.",
                "",
                "The branch must not be in the local clone yet. A branch already on the",
                "remote is checked out from there; a new one is cut from the workspace's",
                "base branch, or from `base` if you give one. If the tool refuses a name,",
                "pick another, or ask the user.",
                "",
                "Yarvis shows worktrees in this folder and removes them when the workspace",
                "is archived. Don't create worktrees or clones anywhere else, such as a",
                "temp folder: nothing tracks those, and they stay on disk after the work",
                "is done.",
                "",
                "## Pull requests",
                "",
                "After you open a pull request, record it with the Yarvis MCP tool",
                "`link_pull_request`, giving the repo's folder and the PR's number, so the",
                "user sees its state and checks in Yarvis right away. Link every PR you open,",
                "one per layer of a stack included.",
            ]
            .map(String::from),
        );
    }

    lines.extend(
        [
            "",
            "## Shared task list",
            "",
            "Yarvis keeps a task list you share with the user and other coding sessions, in",
            "any workspace. Use it, if you have the Yarvis MCP tool `create_task`, when work",
            "outlives this session, such as a change split over several PRs. Add each piece",
            "as a task, with what the next session needs to know in its details.",
            "`list_tasks` finds what earlier sessions left. Mark a task `in_progress` with",
            "`update_task` before you start it, so two sessions don't both take it, and",
            "finish it with `complete_task`. The user sees these tasks, so keep steps that",
            "only matter to this session in your own todo list.",
        ]
        .map(String::from),
    );

    if !detail.tasks.is_empty() {
        lines.extend(["", "## Associated tasks", ""].map(String::from));
        for task in &detail.tasks {
            lines.push(task_summary_line(task));
        }
    }

    lines.push(String::new());
    lines.join("\n")
}

/// (Re)writes the files a workspace root needs before an agent runs there: the
/// AGENTS.md/CLAUDE.md pair, the Claude settings, the copies of each repo's
/// skills and agents, and the MCP config. Best-effort throughout: a write
/// failure is logged but doesn't fail provisioning.
pub async fn write_workspace_files(state: &AppState, detail: &WorkspaceDetail) {
    let root = Path::new(&detail.root_path);
    // Copied first so AGENTS.md can say whether there is anything to mention.
    let worktrees: Vec<_> = detail
        .repos
        .iter()
        .map(|wr| wr.worktree_path.clone().into())
        .collect();
    let copied = sync_claude_assets(root, &worktrees);
    let agents = agents_md(
        detail,
        !copied.skills.is_empty() || !copied.agents.is_empty(),
    );
    let written = async {
        tokio::fs::write(root.join("AGENTS.md"), agents).await?;
        tokio::fs::write(root.join("CLAUDE.md"), "@AGENTS.md").await
    }
    .await;
    if let Err(e) = written {
        tracing::error!("[workspaces] failed to write AGENTS.md/CLAUDE.md: {e}");
    }
    write_claude_settings(detail);
    let channel = state.settings.snapshot().channel_messaging == Some(true);
    write_mcp_config(detail, channel);
}

/// What a kick-off session is told to do. The work itself is written to a known
/// file under the workspace root, so one fixed instruction covers every
/// producer and a body of any size stays off the command line.
pub const AGENT_KICKOFF_INSTRUCTION: &str = "Read the work described in .yarvis/brief.md and make a first pass at it, following the conventions of whichever repository you are working in.";

/// A container build's workspace: its code lives in the run's container, so
/// there is no worktree, setup script, settings or session to make on the
/// host. Only the root folder, which holds the brief and the run's
/// transcripts, is made, and the repo rows are marked ready so the factory
/// can track the branch and its PRs.
async fn provision_in_container(
    db: &sqlx::PgPool,
    detail: &WorkspaceDetail,
) -> WorkspaceResult<WorkspaceStatus> {
    tokio::fs::create_dir_all(&detail.root_path)
        .await
        .map_err(|e| WorkspaceError::invalid(e.to_string()))?;
    sqlx::query(
        "UPDATE workspace_repos SET status = 'ready', error = NULL
         WHERE workspace_id = $1 AND status <> 'removed'",
    )
    .bind(detail.id)
    .execute(db)
    .await?;
    sqlx::query(
        "UPDATE workspaces SET status = 'active', error = NULL, updated_at = now() WHERE id = $1",
    )
    .bind(detail.id)
    .execute(db)
    .await?;
    Ok(WorkspaceStatus::Active)
}

async fn start_session(state: &AppState, request: SpawnAgentSession) -> Result<(), String> {
    match state.workspaces.starter() {
        Some(starter) => starter(request).await,
        None => Core::new(state)
            .spawn_agent_session(request)
            .await
            .map_err(|e| e.to_string()),
    }
}

/// Launches the session a kick-off has been waiting for and drops the brief
/// that recorded it was owed. Best-effort: the workspace is usable either way,
/// so a launch failure (commonly: the agent isn't logged in) leaves the brief
/// for `resume_kick_offs` to retry. Retrying is safe because the core keys
/// sessions by workspace and discards a spawn for an id that already has one.
///
/// A stored harness the user has since removed or stopped letting the
/// assistant start falls back to the default; otherwise the core would refuse
/// it on every retry and the kick-off would never run.
async fn launch_kick_off_session(state: &AppState, detail: &WorkspaceDetail, remote_control: bool) {
    let stored = detail.pending_harness.clone();
    let fell_back = stored
        .as_deref()
        .is_some_and(|h| !harness_still_startable(state, h));
    if fell_back {
        tracing::warn!(
            "[workspaces] the kick-off's harness {stored:?} can no longer be started; using the default"
        );
    }
    let harness = if detail.shaping {
        let Some(harness) = shaping::shaping_harness(&list_agent_harnesses(state)) else {
            tracing::error!(
                "[workspaces] no Claude Code harness left to start the shaping run with"
            );
            return;
        };
        harness
    } else if fell_back {
        None
    } else {
        stored.clone()
    };
    let request = SpawnAgentSession {
        workspace_id: detail.id.to_string(),
        cwd: detail.root_path.clone(),
        name: detail.name.clone(),
        remote_control,
        instruction: Some(
            if detail.shaping {
                shaping::SHAPING_KICKOFF_INSTRUCTION
            } else {
                AGENT_KICKOFF_INSTRUCTION
            }
            .to_string(),
        ),
        harness: harness.clone(),
    };
    if let Err(e) = start_session(state, request).await {
        tracing::error!("[workspaces] could not start the kick-off session: {e}");
        return;
    }
    let Ok(db) = state.db.pool() else { return };
    emit_event(
        db,
        NewEvent {
            source: Some("workspaces"),
            payload: Some(json!({
                "workspaceId": detail.id,
                "name": detail.name,
                "kickOff": true,
                "remoteControl": remote_control,
                "harness": harness,
                // The harness the assistant picked, when it could no longer be
                // started and the default ran instead.
                "harnessFallbackFrom": if fell_back { stored } else { None },
            })),
            ..NewEvent::new(EventType::WorkspaceSessionStarted)
        },
    )
    .await;
    let _ = clear_pending_brief(db, detail.id).await;
}

/// Drops a workspace's pending brief once its session has been launched on it.
/// Until then the brief stays, which is what lets an interrupted kick-off resume.
pub async fn clear_pending_brief(db: &sqlx::PgPool, id: Uuid) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE workspaces SET pending_issue_prompt = NULL, pending_harness = NULL, updated_at = now()
         WHERE id = $1",
    )
    .bind(id)
    .execute(db)
    .await
    .map(drop)
}

/// Starts a workspace's kick-off in the background and returns at once. "Start
/// work" answers as soon as the workspace and its issue link exist, because
/// cloning and a setup script take minutes: provisioning, seeding the brief and
/// launching the session all finish here whether or not anyone is still
/// looking. Progress is watchable meanwhile through the provision stream.
pub fn start_kick_off(state: &AppState, id: Uuid) {
    let _ = provision_workspace(state, id, ProvisionOptions::default());
}

/// Resumes kick-offs stranded by a restart: any workspace still holding a brief
/// is one whose session was never launched. Provisioning is idempotent, so this
/// re-drives it whatever state the workspace stopped in. Returns how many.
pub async fn resume_kick_offs(state: AppState) -> Result<usize, String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let stranded: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM workspaces
         WHERE pending_issue_prompt IS NOT NULL AND status <> 'archived'",
    )
    .fetch_all(db)
    .await
    .map_err(|e| e.to_string())?;
    if stranded.is_empty() {
        return Ok(0);
    }
    tracing::warn!(
        "[workspaces] resuming {} interrupted kick-off(s)",
        stranded.len()
    );
    for id in &stranded {
        if let ProvisionEvent::Error { message } =
            provision_and_wait(&state, *id, ProvisionOptions::default()).await
        {
            tracing::error!("[workspaces] could not resume kick-off for {id}: {message}");
        }
    }
    Ok(stranded.len())
}

/// Accepts a workspace's failed provisioning and puts it back in service. The
/// worktrees a failed run did cut are real, and a setup script that exited
/// non-zero usually leaves a workable space, so this flips it `active` and
/// leaves the per-repo failures on the rows, where a retry is still offered.
///
/// A kick-off the failed run still owed is discharged here whichever way it
/// goes: the brief is written, the session launched if it can be, and the
/// pending brief dropped. Leaving it set would undo the ignore, since
/// `resume_kick_offs` would re-drive provisioning on the next start and park
/// the workspace back in `error`. The brief itself isn't lost:
/// `.yarvis/brief.md` is where the agent reads it from.
pub async fn ignore_workspace_error(
    state: &AppState,
    id: Uuid,
) -> WorkspaceResult<Option<WorkspaceDetail>> {
    let still_running =
        || WorkspaceError::Busy("provisioning is still running for this workspace".into());
    // A run in flight ends by writing the status itself, so an ignore landing
    // mid-retry would be overwritten.
    if state.workspaces.is_provisioning(id) {
        return Err(still_running());
    }
    let db = state.db.pool()?;
    let Some(detail) = get_workspace(db, id).await? else {
        return Ok(None);
    };
    if detail.status != WorkspaceStatus::Error {
        return Err(WorkspaceError::invalid(
            "only a workspace whose provisioning failed can be ignored",
        ));
    }

    // A run that failed outright may never have created the root, and an agent
    // session is about to start in it.
    tokio::fs::create_dir_all(&detail.root_path)
        .await
        .map_err(|e| WorkspaceError::invalid(e.to_string()))?;
    write_workspace_files(state, &detail).await;

    if let Some(brief) = &detail.pending_brief {
        // Fatal for the same reason as in provisioning: the agent is launched
        // to read this file.
        write_workspace_brief(Path::new(&detail.root_path), brief)
            .await
            .map_err(|e| WorkspaceError::invalid(e.to_string()))?;
        // Not remotely controllable: the ignore is a click at the machine.
        launch_kick_off_session(state, &detail, false).await;
        clear_pending_brief(db, id).await?;
    }

    // Checked again: a run that started meanwhile writes the status itself,
    // and it is better to leave the workspace to that run's verdict.
    if state.workspaces.is_provisioning(id) {
        return Err(still_running());
    }
    sqlx::query(
        "UPDATE workspaces SET status = 'active', error = NULL, updated_at = now() WHERE id = $1",
    )
    .bind(id)
    .execute(db)
    .await?;
    Ok(get_workspace(db, id).await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_serialize_as_the_sidecar_sent_them() {
        let id = Uuid::nil();
        let json = |e: ProvisionEvent| serde_json::to_value(e).unwrap();
        assert_eq!(
            json(ProvisionEvent::RepoStart {
                workspace_repo_id: id,
                repo: "widget".into()
            }),
            json!({"type": "repo-start", "workspaceRepoId": id, "repo": "widget"})
        );
        assert_eq!(
            json(ProvisionEvent::RepoDone {
                workspace_repo_id: id,
                status: WorkspaceRepoStatus::Ready,
                exit_code: 0
            }),
            json!({"type": "repo-done", "workspaceRepoId": id, "status": "ready", "exitCode": 0})
        );
        assert_eq!(
            json(ProvisionEvent::Done {
                status: WorkspaceStatus::Active
            }),
            json!({"type": "done", "status": "active"})
        );
    }

    #[test]
    fn a_follower_gets_the_replay_then_the_live_events_and_the_history_is_capped() {
        let run = ProvisionRun::new();
        for i in 0..PROVISION_HISTORY_CAP + 5 {
            run.emit(ProvisionEvent::Error {
                message: i.to_string(),
            });
        }
        let mut rx = run.follow();
        run.emit(ProvisionEvent::Done {
            status: WorkspaceStatus::Active,
        });
        run.close();
        let mut seen = Vec::new();
        while let Ok(event) = rx.try_recv() {
            seen.push(event);
        }
        assert_eq!(seen.len(), PROVISION_HISTORY_CAP + 1);
        assert_eq!(
            seen[0],
            ProvisionEvent::Error {
                message: "5".into()
            }
        );
        assert!(seen.last().unwrap().is_terminal());
    }

    #[test]
    fn a_follower_that_went_away_is_dropped_without_failing_the_run() {
        let run = ProvisionRun::new();
        drop(run.follow());
        run.emit(ProvisionEvent::Done {
            status: WorkspaceStatus::Active,
        });
        assert!(run.lock().subscribers.is_empty());
    }

    #[test]
    fn the_kick_off_instruction_names_the_brief_file() {
        use crate::features::workspaces::brief::WORKSPACE_BRIEF_FILE;
        assert!(AGENT_KICKOFF_INSTRUCTION.contains(WORKSPACE_BRIEF_FILE));
    }
}
