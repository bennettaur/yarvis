//! The coding harness assistant: a headless Claude Code or OpenCode run, from
//! the harness picked in Settings, in a worktree of the calling workspace's
//! repo on a branch of the task's own. The worktree keeps it from editing the
//! files the session that sent the task is working on. Otherwise it runs
//! like the user's own sessions: their config, signing and git credentials,
//! with every tool allowed, since a session handing work to it already has
//! that access itself. The exception is merging a PR past its branch rules,
//! which is the user's call ([`REFUSED_COMMANDS`]).

use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use yarvis_agent_cli::AgentRunEvent;
use yarvis_agent_cli::opencode::OpenCodeEventParser;
use yarvis_agent_cli::process::{
    StreamingLaunch, launch_streaming, process_start_time, try_kill_leftover_group,
};
use yarvis_agent_cli::stream_json::{ProcessParser, StreamJsonParser};
use yarvis_git::GitRunOptions;
use yarvis_llm::error::redact_secrets;

use super::config::{MAX_TIMEOUT_MINUTES, get_offload_config};
use super::runner::{Executor, STOP_GRACE};
use super::store::{self, HarnessProcess, OffloadTask, TaskStatus};
use crate::AppState;
use crate::features::agent_runs::service::configured_claude_program;
use crate::features::core::Core;
use crate::features::fencing::{fence, new_nonce, untrusted_warning};
use crate::features::workspaces::extra_worktree::AddExtraWorktreeInput;
use crate::features::workspaces::harnesses::{VerificationHarness, list_verification_harnesses};
use crate::features::workspaces::service::{
    WorkspaceDetail, WorkspaceRepoDetail, WorkspaceStatus, add_extra_worktree, find_ready_repo,
    get_workspace, ready_repo_folders,
};
use crate::harness::{BUILTIN_HARNESS_ID, HarnessKind};

/// Most commits listed in a result. A task that made more was not small.
const MAX_COMMITS: usize = 50;

/// Longest commit subject kept in a result.
const MAX_SUBJECT_CHARS: usize = 200;

/// The tag the task's context is fenced in.
const CONTEXT_TAG: &str = "offload-context";

/// Shell commands a task is refused, in the wildcards Claude Code and OpenCode
/// share: a merge with admin rights, and a merge through GitHub's API, which
/// skips the branch rules without saying so for a user who may. `gh pr merge`
/// stops at those rules by itself, so it stays allowed. Both CLIs check each
/// part of a compound command by itself.
///
/// This keeps a task from doing it on its own initiative. It is no boundary:
/// the harness has the user's GitHub login and can run any program.
const REFUSED_COMMANDS: [&str; 7] = [
    "*gh *pr merge *--admin*",
    // A flag between the words, as in `gh pr -R o/r merge`.
    "*gh *pr -* merge *--admin*",
    // `/merge` has to end the word, or a comment naming a file such as
    // `src/merge.rs` would match.
    "*gh *api *pulls/*/merge",
    "*gh *api *pulls/*/merge *",
    "*gh *api *pulls/*/merge\"*",
    "*gh *api *pulls/*/merge'*",
    "*gh *api *mergePullRequest*",
];

/// Runs harness tasks. `program` stands in for the harness's own, for tests.
#[derive(Default)]
pub struct HarnessExecutor {
    program: Option<String>,
}

impl HarnessExecutor {
    /// For tests: runs `program` in place of the harness's CLI.
    pub fn with_program(program: impl Into<String>) -> Self {
        Self {
            program: Some(program.into()),
        }
    }
}

/// What starts the harness: its kind, program and environment.
struct Launch {
    kind: HarnessKind,
    program: String,
    env: Vec<(String, String)>,
}

/// The worktree a task works in.
struct Worktree {
    path: PathBuf,
    branch: String,
}

#[async_trait]
impl Executor for HarnessExecutor {
    async fn run(
        &self,
        state: &AppState,
        task: &OffloadTask,
        cancel: CancellationToken,
    ) -> Result<String, String> {
        // Spawned, so the queue dropping this future on a cancel or timeout
        // can't cut off a half-made worktree's cleanup, or the kill of the
        // harness's process group.
        tokio::spawn(run_task(
            state.clone(),
            task.clone(),
            self.program.clone(),
            cancel,
        ))
        .await
        .map_err(|e| format!("the harness task crashed: {e}"))?
    }
}

async fn run_task(
    state: AppState,
    task: OffloadTask,
    program: Option<String>,
    cancel: CancellationToken,
) -> Result<String, String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let config = get_offload_config(&state).await?;
    let mut launch = harness_launch(&state, config.harness.as_deref()).await?;
    if let Some(program) = program {
        launch.program = program;
    }
    // Signing goes through the agent the user's sessions use, unless the
    // harness sets its own.
    if let Some(socket) = signing_socket(&state)
        && !launch.env.iter().any(|(k, _)| k == "SSH_AUTH_SOCK")
    {
        launch.env.push(("SSH_AUTH_SOCK".into(), socket));
    }
    end_earlier_harness(&state, db, &task).await?;
    let worktree = prepare_worktree(&state, &task).await?;
    let start = git(&state, &worktree.path, &["rev-parse", "HEAD"]).await?;
    // No commits or push state yet: a session reading a task that was just
    // cancelled mustn't take "none so far" for the final list.
    set_work(db, &task, &worktree_json(&worktree)).await;
    // The row is read too: a cancel sent through another instance reaches the
    // token only at the next heartbeat.
    let status = store::task_status(db, task.id, task.workspace_id)
        .await
        .map_err(|e| e.to_string())?;
    if cancel.is_cancelled() || status != Some(TaskStatus::Running) {
        return Err("cancelled".into());
    }

    let prompt = harness_prompt(&task, &worktree);
    let secrets = secret_values(&launch.env);
    let outcome = run_harness(db, &task, launch, &worktree.path, prompt, cancel).await;
    save_work(&state, db, &task, &worktree, &start).await;
    outcome
        .map(|text| hide(&text, &secrets))
        .map_err(|e| hide(&e, &secrets))
}

fn worktree_json(worktree: &Worktree) -> Value {
    json!({ "worktree": worktree.path, "branch": worktree.branch })
}

/// Best effort: the task's own outcome matters more than its report.
async fn set_work(db: &PgPool, task: &OffloadTask, work: &Value) {
    if let Err(e) = store::set_work(db, task.id, work).await {
        tracing::warn!("[offload] couldn't record task {}'s work: {e}", task.id);
    }
}

/// Stores where the task worked and what it committed, once its harness is
/// gone.
async fn save_work(
    state: &AppState,
    db: &PgPool,
    task: &OffloadTask,
    worktree: &Worktree,
    start: &str,
) {
    let (commits, pushed) = tokio::join!(
        commits_since(state, worktree, start),
        remote_has_head(state, worktree)
    );
    let mut work = worktree_json(worktree);
    work["pushed"] = json!(pushed);
    match commits {
        Ok(commits) => work["commits"] = json!(commits),
        Err(e) => tracing::warn!("[offload] couldn't list task {}'s commits: {e}", task.id),
    }
    set_work(db, task, &work).await;
}

/// Waits for an earlier task's harness on the same branch to stop, then kills
/// it if it hasn't. A cancelled or timed-out task is over in the queue before
/// its process is gone, and two harnesses must never share a worktree.
async fn end_earlier_harness(
    state: &AppState,
    db: &PgPool,
    task: &OffloadTask,
) -> Result<(), String> {
    end_harnesses(state, db, || store::harness_processes_on_branch(db, task))
        .await
        .map_err(|e| format!("couldn't check for an earlier run on this branch: {e}"))
}

/// Cancels a workspace's offloaded tasks and waits for their harnesses to
/// stop, so its worktrees can be removed.
pub async fn stop_workspace_tasks(state: &AppState, workspace_id: Uuid) -> Result<(), String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    for id in store::cancel_workspace_tasks(db, workspace_id)
        .await
        .map_err(|e| e.to_string())?
    {
        state.offload.cancel_local(id);
    }
    end_harnesses(state, db, || {
        store::harness_processes_in_workspace(db, workspace_id)
    })
    .await
}

/// Gives the processes `list` answers time to end by themselves, then kills
/// what is left. The time covers another instance noticing the cancel at its
/// next heartbeat, then stopping the harness.
async fn end_harnesses<F, Fut>(state: &AppState, db: &PgPool, list: F) -> Result<(), String>
where
    F: Fn() -> Fut,
    Fut: Future<Output = sqlx::Result<Vec<HarnessProcess>>>,
{
    let deadline = tokio::time::Instant::now() + state.offload.heartbeat + STOP_GRACE;
    loop {
        let left = list().await.map_err(|e| e.to_string())?;
        if left.is_empty() {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            for process in &left {
                kill_process(db, process).await?;
            }
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Kills what this instance's harnesses left running when it last crashed.
pub async fn kill_abandoned(state: &AppState, db: &PgPool) {
    let abandoned = match store::abandoned_harness_processes(db, &state.instance.name).await {
        Ok(abandoned) => abandoned,
        Err(e) => {
            tracing::warn!("[offload] couldn't look for harnesses left running: {e}");
            return;
        }
    };
    for process in &abandoned {
        if let Err(e) = kill_process(db, process).await {
            tracing::warn!("[offload] couldn't clean up after an earlier run: {e}");
        }
    }
}

/// Kills a recorded harness and forgets it. One that couldn't be checked
/// stays recorded, so nothing starts in its worktree while it may be alive.
async fn kill_process(db: &PgPool, process: &HarnessProcess) -> Result<(), String> {
    let killed = try_kill_leftover_group(process.pid, process.started_at.as_deref())
        .await
        .map_err(|e| format!("couldn't check process {}: {e}", process.pid))?;
    if killed {
        tracing::warn!(
            "[offload] killed what task {} left running",
            process.task_id
        );
    }
    store::set_harness_process(db, process.task_id, None)
        .await
        .map_err(|e| e.to_string())
}

/// The harnesses a coding task can run on: the built-in agent, and saved
/// Claude Code and OpenCode harnesses that can run headless.
pub fn offload_harnesses(state: &AppState) -> Vec<VerificationHarness> {
    list_verification_harnesses(state)
        .into_iter()
        .filter(|h| matches!(h.kind, HarnessKind::ClaudeCode | HarnessKind::Opencode))
        .collect()
}

/// The configured harness's program and environment, secrets included. The
/// built-in agent runs the configured Claude Code build.
async fn harness_launch(state: &AppState, harness: Option<&str>) -> Result<Launch, String> {
    let id = harness.unwrap_or(BUILTIN_HARNESS_ID);
    if id == BUILTIN_HARNESS_ID {
        return Ok(Launch {
            kind: HarnessKind::ClaudeCode,
            program: configured_claude_program(state).await,
            env: Vec::new(),
        });
    }
    let run = Core::new(state)
        .harness_run_env(id)
        .await
        .map_err(|e| format!("can't start the \"{id}\" harness: {e}"))?;
    match run.kind {
        HarnessKind::ClaudeCode | HarnessKind::Opencode => Ok(Launch {
            kind: run.kind,
            program: run.program,
            env: run.env.into_iter().collect(),
        }),
        HarnessKind::Pi | HarnessKind::Custom => Err(format!(
            "offloaded coding tasks run on a Claude Code or OpenCode harness, and \"{id}\" is neither; pick another in Settings"
        )),
    }
}

/// The repo folder and branch a harness task works in, from what the session
/// asked for: the only repo when it names none, and a fresh `offload/<id>`
/// branch when it names none. Settled before a task is queued, so two tasks
/// that mean the same worktree look the same to the queue.
pub async fn resolve_target(
    state: &AppState,
    workspace_id: Uuid,
    repo: Option<&str>,
    branch: Option<&str>,
) -> Result<(String, String), String> {
    let detail = active_workspace(state, workspace_id).await?;
    let repo = pick_repo(&detail, repo)?;
    let branch = match branch {
        Some(branch) => branch.to_string(),
        None => format!("offload/{}", &Uuid::new_v4().simple().to_string()[..8]),
    };
    refuse_session_branch(repo, &branch)?;
    Ok((repo.folder().to_string(), branch))
}

async fn active_workspace(state: &AppState, workspace_id: Uuid) -> Result<WorkspaceDetail, String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let detail = get_workspace(db, workspace_id)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("the workspace that sent this task no longer exists")?;
    if detail.status != WorkspaceStatus::Active {
        return Err(format!(
            "the workspace is {}, not active",
            detail.status.as_str()
        ));
    }
    Ok(detail)
}

fn pick_repo<'a>(
    detail: &'a WorkspaceDetail,
    name: Option<&str>,
) -> Result<&'a WorkspaceRepoDetail, String> {
    let picked = match name {
        Some(name) => find_ready_repo(detail, name),
        None => match detail.repos.as_slice() {
            [only] => find_ready_repo(detail, only.folder()),
            _ => None,
        },
    };
    picked.ok_or_else(|| {
        format!(
            "name the repo to work in (ready repos: {})",
            ready_repo_folders(detail)
        )
    })
}

fn refuse_session_branch(repo: &WorkspaceRepoDetail, branch: &str) -> Result<(), String> {
    if branch.eq_ignore_ascii_case(&repo.branch) {
        return Err(format!(
            "{branch} is the branch the session works on; a harness task needs another one"
        ));
    }
    Ok(())
}

/// The worktree for the task's branch: one the workspace already added, or a
/// new one.
async fn prepare_worktree(state: &AppState, task: &OffloadTask) -> Result<Worktree, String> {
    let (Some(workspace_id), Some(branch)) = (task.workspace_id, task.branch.as_deref()) else {
        return Err("a harness task needs a workspace and a branch".into());
    };
    let detail = active_workspace(state, workspace_id).await?;
    let repo = pick_repo(&detail, task.repo.as_deref())?;
    refuse_session_branch(repo, branch)?;
    if let Some(existing) = repo
        .extra_worktrees
        .iter()
        .find(|w| w.branch.eq_ignore_ascii_case(branch))
    {
        let worktree = Worktree {
            path: PathBuf::from(&existing.worktree_path),
            branch: existing.branch.clone(),
        };
        check_reusable(state, &worktree).await?;
        return Ok(worktree);
    }
    let added = add_extra_worktree(
        state,
        workspace_id,
        AddExtraWorktreeInput {
            repo: repo.folder().to_string(),
            branch: branch.to_string(),
            base: task.base.clone(),
        },
    )
    .await
    .map_err(|e| format!("couldn't add a worktree for the task: {e}"))?;
    Ok(Worktree {
        path: PathBuf::from(added.path),
        branch: added.branch,
    })
}

/// Refuses a worktree the session left work in, or on another branch: the
/// harness would commit the session's edits, or push the wrong branch's
/// commits over this one.
async fn check_reusable(state: &AppState, worktree: &Worktree) -> Result<(), String> {
    let Worktree { path, branch } = worktree;
    if !path.is_dir() {
        return Err(format!(
            "the worktree for {branch} is gone from {}",
            path.display()
        ));
    }
    let head = git(state, path, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .await
        .unwrap_or_else(|_| "no branch".into());
    if head != *branch {
        return Err(format!(
            "the worktree at {} is on {head}, not {branch}; switch it back, or finish the rebase it is in",
            path.display()
        ));
    }
    let changes = git(
        state,
        path,
        &["status", "--porcelain", "--ignore-submodules=all"],
    )
    .await?;
    if !changes.is_empty() {
        return Err(format!(
            "the worktree at {} has uncommitted changes; commit or discard them first",
            path.display()
        ));
    }
    Ok(())
}

/// Opens every harness prompt. The transcript digest skips sessions that start
/// with it, so changing it makes older ones look like the user's.
pub(crate) const HANDOFF_LEAD: &str = "A Claude Code session handed you this task through Yarvis, so the work stays out of its context.";

/// The task as the harness reads it: where to work, how to hand back, then
/// the task and its context, fenced.
fn harness_prompt(task: &OffloadTask, worktree: &Worktree) -> String {
    let path = worktree.path.display();
    let branch = &worktree.branch;
    let mut parts = vec![
        HANDOFF_LEAD.to_string(),
        format!(
            "Work only in the git worktree at {path}, on branch {branch}. The session works in another checkout of this repo, so leave other worktrees and branches alone."
        ),
        format!(
            "Commit what you change on {branch}. Unless the task says otherwise, push your commits when you're done with `git push --force-with-lease --force-if-includes origin HEAD:{branch}`, and push no other branch."
        ),
        "Never merge a pull request past its branch rules. If the task asks for a merge, use plain `gh pr merge`, never `--admin`, GitHub's API or another tool. If the merge is refused, don't look for another way; say so in your summary.".into(),
        "End with a short summary of what you did and anything you couldn't do. It goes back to the session that sent the task.".into(),
        format!("## Task\n\n{}", task.task),
    ];
    if let Some(context) = task.context.as_deref().filter(|c| !c.trim().is_empty()) {
        let nonce = new_nonce();
        parts.push(format!(
            "## Context\n\n{}\n{}",
            untrusted_warning(&nonce, CONTEXT_TAG),
            fence(context, &nonce, CONTEXT_TAG)
        ));
    }
    parts.join("\n\n")
}

/// The argv after the program. Claude Code reads the prompt on stdin;
/// `opencode run` takes it as an argument. OpenCode needs `--standalone`:
/// without it the work moves to a background service that a cancel can't
/// reach and that doesn't get the harness's environment.
fn harness_args(kind: HarnessKind, prompt: &str) -> (Vec<String>, String) {
    match kind {
        HarnessKind::Opencode => (
            [
                "run",
                "--standalone",
                "--auto",
                "--format",
                "json",
                "--",
                prompt,
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            String::new(),
        ),
        _ => (
            [
                "-p",
                "--output-format",
                "stream-json",
                "--verbose",
                "--permission-mode",
                "bypassPermissions",
                "--settings",
                &claude_code_settings().to_string(),
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            prompt.to_string(),
        ),
    }
}

/// Added to the user's own settings. Deny rules hold in every permission
/// mode, `bypassPermissions` included (checked against 2.1.358).
fn claude_code_settings() -> Value {
    json!({
        "permissions": { "deny": REFUSED_COMMANDS.map(|c| format!("Bash({c})")) },
    })
}

/// The variable whose config OpenCode adds to the user's (checked against
/// 2.4.4, since its docs don't list it). The commands are refused by policy,
/// because an agent in the user's config that allows every command would
/// override a permission rule.
fn opencode_config_env() -> (String, String) {
    let policies = REFUSED_COMMANDS.map(
        |c| json!({ "action": "tool.use", "resource": format!("shell:{c}"), "effect": "deny" }),
    );
    (
        "OPENCODE_CONFIG_CONTENT".into(),
        json!({ "policies": policies }).to_string(),
    )
}

/// Runs the harness to its end and answers with its final message.
async fn run_harness(
    db: &PgPool,
    task: &OffloadTask,
    mut launch: Launch,
    worktree: &Path,
    prompt: String,
    cancel: CancellationToken,
) -> Result<String, String> {
    let (args, stdin) = harness_args(launch.kind, &prompt);
    if launch.kind == HarnessKind::Opencode {
        launch.env.push(opencode_config_env());
    }
    let mut parser: Box<dyn ProcessParser> = match launch.kind {
        HarnessKind::Opencode => Box::new(OpenCodeEventParser::any_tool(worktree)),
        _ => Box::new(StreamJsonParser::new(worktree)),
    };
    // Its own token, so stopping a harness that couldn't be recorded isn't
    // reported as a cancel.
    let stop = cancel.child_token();
    let streaming = StreamingLaunch {
        program: launch.program,
        args,
        stdin,
        cwd: worktree.to_path_buf(),
        env: launch.env,
        cancel: stop.clone(),
        // The queue's own time limit stops it first; this is a backstop.
        timeout: Duration::from_secs(u64::from(MAX_TIMEOUT_MINUTES + 5) * 60),
    };
    let (mut answer, mut last_text, mut process) = (None, None, None);
    let exit = launch_streaming(
        streaming,
        |pid| {
            process = Some((
                pid,
                tokio::spawn(record_process(db.clone(), task.clone(), pid, stop)),
            ))
        },
        |line| {
            let parsed = parser.parse_line(&line);
            for event in parsed.events {
                if let AgentRunEvent::Text {
                    text,
                    subagent_id: None,
                } = event
                {
                    last_text = Some(text);
                }
            }
            if parsed.result.is_some() {
                answer = parsed.result;
            }
        },
    )
    .await;
    let mut unrecorded = None;
    if let Some((pid, recorded)) = process {
        unrecorded = recorded.await.map_err(|e| e.to_string()).flatten().err();
        // The harness has exited; anything it started and left behind could
        // still write to the worktree.
        let left = HarnessProcess {
            task_id: task.id,
            pid,
            started_at: None,
        };
        if let Err(e) = kill_process(db, &left).await {
            tracing::warn!("[offload] couldn't clean up after task {}: {e}", task.id);
        }
    }
    let exit = exit.map_err(|e| format!("couldn't start the harness: {e}"))?;
    if exit.aborted {
        if let Some(e) = unrecorded {
            return Err(format!(
                "stopped the harness, since its process couldn't be recorded: {e}"
            ));
        }
        return Err("cancelled".into());
    }
    match answer {
        Some(result) if !result.is_error => Ok(if result.text.trim().is_empty() {
            last_text.unwrap_or_default()
        } else {
            result.text
        }),
        Some(result) => Err(format!(
            "the harness stopped with an error ({}): {}",
            result.subtype.unwrap_or_else(|| "error".into()),
            result.text
        )),
        None => Err(format!(
            "the harness exited ({}) without an answer: {}",
            exit.code.map_or("killed".into(), |c| c.to_string()),
            exit.stderr.trim()
        )),
    }
}

/// Records the harness's process, so a later task on its branch, an archive or
/// the sweep after a crash can find it. Stops one that couldn't be recorded,
/// and one whose task was cancelled before the record was there to be seen.
async fn record_process(
    db: PgPool,
    task: OffloadTask,
    pid: i32,
    stop: CancellationToken,
) -> Result<(), String> {
    let recorded = async {
        let started = process_start_time(pid).await.map_err(|e| e.to_string())?;
        store::set_harness_process(&db, task.id, Some((pid, started.as_deref())))
            .await
            .map_err(|e| e.to_string())?;
        store::task_status(&db, task.id, task.workspace_id)
            .await
            .map_err(|e| e.to_string())
    }
    .await;
    if !matches!(recorded, Ok(Some(TaskStatus::Running))) {
        stop.cancel();
    }
    recorded.map(|_| ())
}

/// The values of the harness's variables that look like credentials by name.
/// `redact_secrets` knows common key shapes, and a gateway's key may have none.
fn secret_values(env: &[(String, String)]) -> Vec<String> {
    env.iter()
        .filter(|(name, value)| {
            let name = name.to_uppercase();
            value.len() >= 8
                && ["KEY", "TOKEN", "SECRET", "PASSWORD", "HEADERS"]
                    .iter()
                    .any(|word| name.contains(word))
        })
        .map(|(_, value)| value.clone())
        .collect()
}

fn hide(text: &str, secrets: &[String]) -> String {
    secrets.iter().fold(text.to_string(), |text, secret| {
        text.replace(secret, "[redacted]")
    })
}

/// Yarvis's own ssh-agent when it is on, as workspace shells get, or else
/// the server's.
fn signing_socket(state: &AppState) -> Option<String> {
    crate::ssh_agent::socket_path(state)
        .map(|p| p.to_string_lossy().into_owned())
        .or_else(|| std::env::var("SSH_AUTH_SOCK").ok())
}

async fn git(state: &AppState, cwd: &Path, args: &[&str]) -> Result<String, String> {
    let out = state
        .workspaces
        .git()
        .run(
            args.iter().map(|a| a.to_string()).collect(),
            GitRunOptions::in_dir(cwd),
        )
        .await
        .map_err(|e| format!("git {}: {e}", args.join(" ")))?;
    if out.exit_code != 0 {
        return Err(format!("git {}: {}", args.join(" "), out.stderr.trim()));
    }
    Ok(out.stdout.trim().to_string())
}

/// The commits on the worktree's branch since `start`, newest first, leaving
/// out what a rebase or merge brought in from other remote branches.
async fn commits_since(
    state: &AppState,
    worktree: &Worktree,
    start: &str,
) -> Result<Vec<Value>, String> {
    let max = format!("--max-count={MAX_COMMITS}");
    let own_remote = format!("--exclude=origin/{}", worktree.branch);
    let log = git(
        state,
        &worktree.path,
        &[
            "log",
            &max,
            "--format=%H%x09%s",
            "HEAD",
            "--not",
            start,
            &own_remote,
            "--remotes=origin",
        ],
    )
    .await?;
    Ok(log
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .map(|(sha, subject)| {
            let subject: String = redact_secrets(subject)
                .chars()
                .take(MAX_SUBJECT_CHARS)
                .collect();
            json!({ "sha": sha, "subject": subject })
        })
        .collect())
}

/// Whether the remote's copy of the branch, as of the harness's last push,
/// is the worktree's head.
async fn remote_has_head(state: &AppState, worktree: &Worktree) -> bool {
    let remote = format!("refs/remotes/origin/{}", worktree.branch);
    let verify = ["rev-parse", "--verify", "--quiet", remote.as_str()];
    let (head, remote_head) = tokio::join!(
        git(state, &worktree.path, &["rev-parse", "HEAD"]),
        git(state, &worktree.path, &verify),
    );
    matches!((head, remote_head), (Ok(h), Ok(r)) if h == r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opencode_takes_the_prompt_after_a_separator_so_it_is_never_a_flag() {
        let (args, stdin) = harness_args(HarnessKind::Opencode, "--model x");
        assert_eq!(
            args,
            [
                "run",
                "--standalone",
                "--auto",
                "--format",
                "json",
                "--",
                "--model x"
            ]
        );
        assert!(stdin.is_empty());
    }

    #[test]
    fn claude_code_reads_the_prompt_on_stdin_with_every_tool_allowed() {
        let (args, stdin) = harness_args(HarnessKind::ClaudeCode, "do it");
        assert!(
            args.join(" ")
                .contains("--permission-mode bypassPermissions")
        );
        assert_eq!(stdin, "do it");
    }

    /// `*` as both CLIs read it: any text, spaces and newlines included.
    fn matches(pattern: &str, command: &str) -> bool {
        match pattern.split_once('*') {
            None => pattern == command,
            Some((start, rest)) => command.strip_prefix(start).is_some_and(|left| {
                left.char_indices()
                    .map(|(at, _)| at)
                    .chain([left.len()])
                    .any(|at| matches(rest, &left[at..]))
            }),
        }
    }

    fn refused(command: &str) -> bool {
        REFUSED_COMMANDS.iter().any(|p| matches(p, command))
    }

    #[test]
    fn refuses_a_merge_past_branch_rules_however_it_is_written() {
        for command in [
            "gh pr merge --admin 5",
            "gh pr merge 5 --squash --admin",
            "gh pr merge 5 --admin=true --squash",
            "gh -R o/r pr merge 5 --admin",
            "gh pr -R o/r merge 5 --admin",
            "/opt/homebrew/bin/gh pr merge 5 --admin",
            "bash -c 'gh pr merge 5 --admin'",
            "git push && gh pr merge 5 --admin",
            "gh pr merge 5 \\\n  --admin",
            "gh api -X PUT repos/o/r/pulls/5/merge",
            "gh api repos/o/r/pulls/5/merge -X PUT -f merge_method=squash",
            "gh api \"repos/o/r/pulls/5/merge\" --method PUT",
            "bash -c 'gh api -X PUT repos/o/r/pulls/5/merge'",
            "gh api graphql -f query='mutation {\n  mergePullRequest(input: {}) { clientMutationId }\n}'",
        ] {
            assert!(refused(command), "{command}");
        }
    }

    #[test]
    fn leaves_ordinary_commands_alone() {
        for command in [
            "gh pr merge 5 --squash",
            "gh pr merge 5 --squash --auto",
            "gh pr create --draft --title 'Refuse to merge with --admin'",
            "gh pr view 5 --json mergeStateStatus",
            "gh api repos/o/r/pulls/5",
            "gh api repos/o/r/pulls/5/comments -f body='see src/merge.rs'",
            "git commit -m 'Refuse --admin merges'",
            "git push --force-with-lease origin HEAD:topic",
            "git merge origin/main",
        ] {
            assert!(!refused(command), "{command}");
        }
    }

    #[test]
    fn hides_a_harnesss_own_key_whatever_its_shape() {
        let env = [
            ("ANTHROPIC_AUTH_TOKEN".to_string(), "splash-local-1".into()),
            ("ANTHROPIC_MODEL".to_string(), "qwen3-coder".into()),
        ];
        assert_eq!(
            hide(
                "splash-local-1 was refused for qwen3-coder",
                &secret_values(&env)
            ),
            "[redacted] was refused for qwen3-coder"
        );
    }
}
