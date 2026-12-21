//! The coding harness assistant: a headless Claude Code or OpenCode run, from
//! the harness picked in Settings, in a worktree of the calling workspace's
//! repo on a branch of the task's own. The worktree keeps it from editing the
//! files the session that sent the task is working on. Otherwise it runs
//! like the user's own sessions: their config, signing and git credentials,
//! with every tool allowed, since a session handing work to it already has
//! that access itself.

use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use yarvis_agent_cli::AgentRunEvent;
use yarvis_agent_cli::opencode::OpenCodeEventParser;
use yarvis_agent_cli::process::{StreamingLaunch, launch_streaming};
use yarvis_agent_cli::stream_json::{ProcessParser, StreamJsonParser};
use yarvis_git::GitRunOptions;

use super::config::{MAX_TIMEOUT_MINUTES, get_offload_config};
use super::runner::Executor;
use super::store::{Finished, OffloadTask};
use crate::AppState;
use crate::features::agent_runs::service::configured_claude_program;
use crate::features::core::Core;
use crate::features::fencing::{fence, new_nonce, untrusted_warning};
use crate::features::workspaces::extra_worktree::AddExtraWorktreeInput;
use crate::features::workspaces::harnesses::{VerificationHarness, list_verification_harnesses};
use crate::features::workspaces::service::{
    add_extra_worktree, find_ready_repo, get_workspace, ready_repo_folders,
};
use crate::harness::{BUILTIN_HARNESS_ID, HarnessKind};

/// Most commits listed in a result. A task that made more was not small.
const MAX_COMMITS: usize = 50;

/// The tag the task's context is fenced in.
const CONTEXT_TAG: &str = "offload-context";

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
    ) -> Result<Finished, String> {
        let workspace_id = task
            .workspace_id
            .ok_or("a harness task needs the workspace of the session that sent it")?;
        let config = get_offload_config(state).await?;
        let mut launch = harness_launch(state, config.harness.as_deref()).await?;
        if let Some(program) = &self.program {
            launch.program = program.clone();
        }
        // Signing goes through the agent the user's sessions use, unless the
        // harness sets its own.
        if let Some(socket) = signing_socket(state)
            && !launch.env.iter().any(|(k, _)| k == "SSH_AUTH_SOCK")
        {
            launch.env.insert(0, ("SSH_AUTH_SOCK".into(), socket));
        }
        let worktree = prepare_worktree(state, workspace_id, task).await?;
        let start = git(state, &worktree.path, &["rev-parse", "HEAD"]).await?;
        let prompt = harness_prompt(task, &worktree);
        let text = run_harness(launch, &worktree.path, prompt, cancel).await?;
        let commits = commits_since(state, &worktree.path, &start).await;
        let pushed = remote_has_head(state, &worktree).await;
        Ok(Finished {
            text,
            work: Some(json!({
                "worktree": worktree.path,
                "branch": worktree.branch,
                "commits": commits,
                "pushed": pushed,
            })),
        })
    }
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

/// The worktree the task names: one the workspace already added for its
/// branch, or a new one, on a fresh `offload/<id>` branch when it names none.
async fn prepare_worktree(
    state: &AppState,
    workspace_id: Uuid,
    task: &OffloadTask,
) -> Result<Worktree, String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let detail = get_workspace(db, workspace_id)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("the workspace that sent this task no longer exists")?;
    let repo = match task.repo.as_deref() {
        Some(name) => find_ready_repo(&detail, name),
        None => {
            let mut ready = detail
                .repos
                .iter()
                .filter(|r| find_ready_repo(&detail, r.folder()).is_some());
            match (ready.next(), ready.next()) {
                (Some(only), None) => Some(only),
                _ => None,
            }
        }
    }
    .ok_or_else(|| {
        format!(
            "name the repo to work in (ready repos: {})",
            ready_repo_folders(&detail)
        )
    })?;
    let branch = match task.branch.as_deref() {
        Some(branch) => branch.to_string(),
        None => format!("offload/{}", &task.id.simple().to_string()[..8]),
    };
    if branch.eq_ignore_ascii_case(&repo.branch) {
        return Err(format!(
            "{branch} is the branch the session works on; a harness task needs another one"
        ));
    }
    if let Some(existing) = repo
        .extra_worktrees
        .iter()
        .find(|w| w.branch.eq_ignore_ascii_case(&branch))
    {
        let path = PathBuf::from(&existing.worktree_path);
        if !path.is_dir() {
            return Err(format!(
                "the worktree for {branch} is gone from {}",
                existing.worktree_path
            ));
        }
        return Ok(Worktree {
            path,
            branch: existing.branch.clone(),
        });
    }
    let added = add_extra_worktree(
        state,
        workspace_id,
        AddExtraWorktreeInput {
            repo: repo.folder().to_string(),
            branch,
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

/// The task as the harness reads it: where to work, how to hand back, then
/// the task and its context, fenced.
fn harness_prompt(task: &OffloadTask, worktree: &Worktree) -> String {
    let path = worktree.path.display();
    let branch = &worktree.branch;
    let mut parts = vec![
        "A Claude Code session handed you this task through Yarvis, so the work stays out of its context.".to_string(),
        format!(
            "Work only in the git worktree at {path}, on branch {branch}. The session works in another checkout of this repo, so leave other worktrees and branches alone."
        ),
        format!(
            "Commit what you change on {branch}. Unless the task says otherwise, push your commits when you're done with `git push --force-with-lease origin HEAD:{branch}`, and push no other branch."
        ),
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
/// `opencode run` takes it as an argument.
fn harness_args(kind: HarnessKind, prompt: &str) -> (Vec<String>, String) {
    match kind {
        HarnessKind::Opencode => (
            ["run", "--format", "json", "--", prompt]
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
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            prompt.to_string(),
        ),
    }
}

/// Runs the harness to its end and answers with its final message.
async fn run_harness(
    launch: Launch,
    worktree: &Path,
    prompt: String,
    cancel: CancellationToken,
) -> Result<String, String> {
    let (args, stdin) = harness_args(launch.kind, &prompt);
    let mut parser: Box<dyn ProcessParser> = match launch.kind {
        HarnessKind::Opencode => Box::new(OpenCodeEventParser::any_tool(worktree)),
        _ => Box::new(StreamJsonParser::new(worktree)),
    };
    let env = launch.env;
    let streaming = StreamingLaunch {
        program: launch.program,
        args,
        stdin,
        cwd: worktree.to_path_buf(),
        env,
        cancel,
        // The queue's own time limit stops it first; this is a backstop.
        timeout: Duration::from_secs(u64::from(MAX_TIMEOUT_MINUTES + 5) * 60),
    };
    // Spawned, so the process group is still killed on a cancel after the
    // queue has stopped waiting for this future.
    let run = tokio::spawn(async move {
        let mut answer = None;
        let mut last_text = None;
        let exit = launch_streaming(
            streaming,
            |_| {},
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
        (exit, answer, last_text)
    });
    let (exit, answer, last_text) = run.await.map_err(|e| format!("the harness crashed: {e}"))?;
    let exit = exit.map_err(|e| format!("couldn't start the harness: {e}"))?;
    if exit.aborted {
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

/// The commits on the worktree's branch since `start`, newest first.
async fn commits_since(state: &AppState, worktree: &Path, start: &str) -> Vec<Value> {
    let range = format!("{start}..HEAD");
    let max = format!("--max-count={MAX_COMMITS}");
    let log = git(state, worktree, &["log", &max, "--format=%H%x09%s", &range])
        .await
        .unwrap_or_default();
    log.lines()
        .filter_map(|line| line.split_once('\t'))
        .map(|(sha, subject)| json!({ "sha": sha, "subject": subject }))
        .collect()
}

/// Whether the remote's copy of the branch, as of the harness's last push,
/// is the worktree's head.
async fn remote_has_head(state: &AppState, worktree: &Worktree) -> bool {
    let remote = format!("refs/remotes/origin/{}", worktree.branch);
    let verify = ["rev-parse", "--verify", "--quiet", remote.as_str()];
    let (head, pushed) = tokio::join!(
        git(state, &worktree.path, &["rev-parse", "HEAD"]),
        git(state, &worktree.path, &verify),
    );
    matches!((head, pushed), (Ok(h), Ok(p)) if h == p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opencode_takes_the_prompt_after_a_separator_so_it_is_never_a_flag() {
        let (args, stdin) = harness_args(HarnessKind::Opencode, "--model x");
        assert_eq!(args, ["run", "--format", "json", "--", "--model x"]);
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
}
