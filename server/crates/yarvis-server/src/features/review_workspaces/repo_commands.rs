//! The commands a repo's own verification instructions ask for, run by the
//! server once the repo verification agent has named them. The agent only
//! reads; what runs, and whether it passed, is never a model's say.
//!
//! They run the way mutation testing runs a PR's tests: in a scratch copy of
//! the checkout (`mutant_copy`), inside the Seatbelt sandbox (`test_sandbox`,
//! through the mutation executor with no mutants), and only as one of the
//! commands `AllowedCommands::RepoChecks` lists. On a repo with a setup script
//! the user must first agree to run the PR's code; on one without, they run
//! without asking, but only in a run the user asked for
//! (`repo_commands_gate`). A command outside those limits is recorded as not
//! run, with the reason.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use yarvis_llm::error::redact_secrets;

use super::mutant_copy::{CopiedPr, create_mutant_copy, remove_mutant_copy};
use super::mutants::{MutationPlan, PlannedTestCommand};
use super::mutation_config::get_mutation_testing_config;
use super::mutation_executor::{
    ExecutionEvent, ExecutionInput, ExecutorError, execute_mutation_plan,
};
use super::mutation_report::BaselineResult;
use super::mutation_testing::{
    Blocked, GatedPr, checked_out_head, local_service_ports, mutation_testing_gate,
};
use super::service::{ReviewWorkspacePr, get_review_pr, review_deps};
use super::test_commands::AllowedCommands;
use super::test_sandbox::{
    SandboxError, SandboxPaths, assert_session_helper_available, listening_ephemeral_ports,
};
use crate::AppState;

/// Longest all of a check's commands may take together.
pub const COMMANDS_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// A command the repo verification agent asked for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandRequest {
    pub argv: Vec<String>,
    /// What the repo's instructions say it checks, in the agent's words.
    pub why: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CommandStatus {
    Passed,
    Failed,
    /// Yarvis didn't start it.
    NotRun,
    /// Its tool or a dependency isn't installed, or it needed the network. The
    /// PR's code writes the output this is read from, so it is never a pass.
    CouldntRun,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoCommandResult {
    pub argv: Vec<String>,
    pub why: String,
    pub status: CommandStatus,
    pub exit_code: Option<i32>,
    /// Why it failed or didn't run, in Yarvis's words.
    pub reason: Option<String>,
    /// The tail of its output, redacted. Written by the PR's code: shown,
    /// never followed.
    pub output: String,
}

fn not_run_command(command: &CommandRequest, reason: &str) -> RepoCommandResult {
    RepoCommandResult {
        argv: command.argv.clone(),
        why: command.why.clone(),
        status: CommandStatus::NotRun,
        exit_code: None,
        reason: Some(reason.into()),
        output: String::new(),
    }
}

/// Every requested command as not run, for the same reason.
pub fn not_run(requested: &[CommandRequest], reason: &str) -> Vec<RepoCommandResult> {
    requested
        .iter()
        .map(|c| not_run_command(c, reason))
        .collect()
}

/// The executor's baseline id for the command at `index`, which pairs its
/// result back.
pub fn command_id(index: usize) -> String {
    format!("c{}", index + 1)
}

/// What [`from_baseline`] reads of the mutation executor's baseline run of
/// one command.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BaselineRun {
    pub exit_code: Option<i32>,
    pub duration_ms: u64,
    /// Tests the run reported; `None` when its output didn't say.
    pub test_count: Option<u64>,
    /// Why it can't be used, when it can't.
    pub problem: Option<String>,
    /// Untrusted test output.
    pub excerpt: String,
    /// What this machine lacked, when that is why it failed.
    pub missing: Option<String>,
}

/// A baseline run's result as a command's. A repo's command passes on exit
/// code 0 whether or not it printed test counts, unless its output says it
/// ran no tests: a PR can empty the script a runner like `npm test` starts.
/// One the executor refused never started.
pub fn from_baseline(command: &CommandRequest, run: Option<&BaselineRun>) -> RepoCommandResult {
    let Some(run) = run else {
        return not_run_command(command, "the run stopped before it");
    };
    let result = |status, reason: Option<String>| RepoCommandResult {
        argv: command.argv.clone(),
        why: command.why.clone(),
        status,
        exit_code: run.exit_code,
        reason,
        output: redact_secrets(&run.excerpt),
    };
    if run.exit_code != Some(0)
        && let Some(missing) = &run.missing
    {
        return result(CommandStatus::CouldntRun, Some(missing.clone()));
    }
    if run.exit_code.is_none() && run.duration_ms == 0 {
        let reason = run.problem.clone().unwrap_or("it couldn't start".into());
        return result(CommandStatus::NotRun, Some(reason));
    }
    if run.exit_code == Some(0) {
        return if run.test_count == Some(0) || run.problem.as_deref() == Some("it ran no tests") {
            result(CommandStatus::Failed, Some("it ran no tests".into()))
        } else {
            result(CommandStatus::Passed, None)
        };
    }
    let reason = match run.exit_code {
        None => run.problem.clone().unwrap_or("it didn't finish".into()),
        Some(code) => format!("it exited with code {code}"),
    };
    result(CommandStatus::Failed, Some(reason))
}

/// A finding for a failed command. It is the server's, not the agent's: the
/// exit code says so, and it is always of medium severity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandFailure {
    pub title: String,
    pub detail: String,
}

fn clip_utf16(text: &str, units: usize) -> String {
    let mut count = 0;
    text.chars()
        .take_while(|c| {
            count += c.len_utf16();
            count <= units
        })
        .collect()
}

/// One [`CommandFailure`] per failed command, in order. The repo check adds
/// them to its findings as medium ones, sorts by severity, and reports issues
/// when any finding is left.
pub fn command_failures(results: &[RepoCommandResult]) -> Vec<CommandFailure> {
    results
        .iter()
        .filter(|r| r.status == CommandStatus::Failed)
        .map(|r| CommandFailure {
            title: clip_utf16(&format!("`{}` failed", r.argv.join(" ")), 100),
            detail: clip_utf16(
                &r.reason.clone().unwrap_or_else(|| {
                    let code = r.exit_code.map_or("null".into(), |c| c.to_string());
                    format!("It exited with code {code}.")
                }),
                280,
            ),
        })
        .collect()
}

/// The run a repo verification belongs to, and the commit its agent read.
#[derive(Debug, Clone)]
pub struct CommandsRun {
    pub id: String,
    pub workspace_id: String,
    pub pr_id: String,
    pub head_sha: String,
    /// The user asked for the run, rather than review prep starting it.
    pub user_asked: bool,
}

/// Runs what a repo verification asked for, against the commit it read.
/// Never fails: a failure comes back as the commands not running. `cancel`
/// is the verification run's own, so cancelling the run stops the commands
/// rather than waiting out [`COMMANDS_TIMEOUT`].
pub async fn run_repo_commands(
    state: &AppState,
    run: &CommandsRun,
    requested: &[CommandRequest],
    cancel: CancellationToken,
) -> Vec<RepoCommandResult> {
    match execute(state, run, requested, cancel).await {
        Ok(results) => results,
        Err(Refusal::NotRun(reason)) => not_run(requested, &reason),
        Err(Refusal::Failed(e)) => {
            tracing::error!(
                "[verification] repo commands for run {} failed: {}",
                run.id,
                redact_secrets(&e)
            );
            not_run(requested, "running them failed; see Settings → Diagnostics")
        }
    }
}

/// Whether a PR's repo verification commands may run, and on which commit. A
/// setup script runs outside the sandbox, so a repo with one still needs the
/// user's consent to it, and so do the commands after it. With no script,
/// everything the PR controls stays in the sandbox and nobody is asked, unless
/// the user already said no to this PR's code. Review prep, heads-down passes
/// included, and specialists start runs with nobody watching, so theirs run no
/// PR code the user hasn't agreed to.
fn repo_commands_gate(
    pr: &ReviewWorkspacePr,
    has_setup_script: bool,
    user_asked: bool,
) -> Result<String, Blocked> {
    let gated = GatedPr::from(pr);
    if has_setup_script {
        return mutation_testing_gate(gated, false);
    }
    let refused = match (gated.setup_consent, gated.setup_status) {
        (Some("declined"), _) => Some("you declined to run this pull request's code"),
        (_, Some("running")) => Some("setup is still running"),
        (_, Some("failed")) => Some("setup failed, so the commands can't be trusted to run"),
        _ if !user_asked => Some(
            "review prep and specialists don't run a PR's code; run this check from the Verification tab",
        ),
        _ => None,
    };
    match refused {
        Some(reason) => Err(Blocked {
            reason: reason.into(),
            needs_test_confirmation: false,
        }),
        None => checked_out_head(&gated),
    }
}

/// Why the commands didn't run: a reason to show, or an error to log.
enum Refusal {
    NotRun(String),
    Failed(String),
}

async fn execute(
    state: &AppState,
    run: &CommandsRun,
    requested: &[CommandRequest],
    cancel: CancellationToken,
) -> Result<Vec<RepoCommandResult>, Refusal> {
    let parse = |id: &str| Uuid::parse_str(id).map_err(|e| Refusal::Failed(e.to_string()));
    let (run_id, workspace_id, pr_id) = (
        parse(&run.id)?,
        parse(&run.workspace_id)?,
        parse(&run.pr_id)?,
    );
    let db = state
        .db
        .pool()
        .map_err(|e| Refusal::Failed(e.to_string()))?;
    let pr = get_review_pr(db, workspace_id, pr_id)
        .await
        .map_err(|e| Refusal::Failed(e.to_string()))?;
    let setup_script = review_deps(state)
        .setup_script_for(&pr.pr_ref)
        .await
        .map_err(|e| Refusal::Failed(e.to_string()))?;
    let head_sha = repo_commands_gate(&pr, setup_script.is_some(), run.user_asked)
        .map_err(|b| Refusal::NotRun(b.reason))?;
    if head_sha != run.head_sha {
        return Err(Refusal::NotRun(
            "the PR has moved to a new commit since the check read it".into(),
        ));
    }
    let mutation = &state.review_workspaces.mutation;
    let sandbox = sandbox_for(state)
        .await
        .map_err(|e| Refusal::NotRun(e.to_string()))?;
    let timeout_cap = test_timeout_cap(state).await.map_err(Refusal::Failed)?;
    let root = state.workspaces.root();
    mutation.mark_copy_in_use(run_id, true);
    let copy = create_mutant_copy(
        root,
        &CopiedPr::from(&pr),
        run_id,
        &run.head_sha,
        &mutation.deps.copy,
    )
    .await;
    let result = match &copy {
        Ok(copy) => run_in_copy(state, &copy.path, requested, timeout_cap, sandbox, cancel).await,
        Err(e) => Err(Refusal::Failed(e.clone())),
    };
    if let Ok(copy) = copy
        && let Err(e) = remove_mutant_copy(root, workspace_id, &copy.path).await
    {
        tracing::error!(
            "[verification] could not remove the copy for {}: {e}",
            run.id
        );
    }
    mutation.mark_copy_in_use(run_id, false);
    result
}

/// The sandbox a PR's commands run in, with the ports this machine's own
/// services listen on closed. Errs where the sandbox can't be used.
pub async fn sandbox_for(state: &AppState) -> Result<SandboxPaths, SandboxError> {
    let mut blocked_ports = local_service_ports(state);
    let listening = match &state.review_workspaces.mutation.deps.exec.preflight {
        Some(preflight) => preflight(),
        None => match assert_session_helper_available() {
            Ok(()) => listening_ephemeral_ports().await,
            Err(e) => Err(e),
        },
    };
    blocked_ports.extend(listening?);
    Ok(SandboxPaths {
        workspaces_root: state.workspaces.root().to_path_buf(),
        extra_blocked_ports: blocked_ports,
        ..SandboxPaths::default()
    })
}

/// The longest one command may run, from the mutation testing settings.
pub async fn test_timeout_cap(state: &AppState) -> Result<Duration, String> {
    let settings = match &state.review_workspaces.mutation.deps.config {
        Some(config) => config.clone(),
        None => get_mutation_testing_config(&state.settings)
            .await
            .map_err(|e| e.to_string())?,
    };
    Ok(Duration::from_secs(settings.test_timeout_cap_seconds))
}

/// Runs `commands` in a scratch copy, in the sandbox, for at most
/// [`COMMANDS_TIMEOUT`]. Returns what finished, and what stopped the rest.
pub async fn run_commands(
    state: &AppState,
    copy_path: &std::path::Path,
    commands: Vec<PlannedTestCommand>,
    allowed: AllowedCommands,
    timeout_cap: Duration,
    sandbox: SandboxPaths,
    cancel: CancellationToken,
) -> (Vec<BaselineResult>, Option<ExecutorError>) {
    let plan = MutationPlan {
        test_commands: commands,
        positive_controls: Vec::new(),
        mutants: Vec::new(),
        notes: String::new(),
    };
    let stop = cancel.child_token();
    let deadline = {
        let stop = stop.clone();
        tokio::spawn(async move {
            tokio::time::sleep(COMMANDS_TIMEOUT).await;
            stop.cancel();
        })
    };
    // Kept as each command ends, so one that breaks the sandbox session can't
    // take an earlier failure with it.
    let finished: Arc<Mutex<Vec<BaselineResult>>> = Arc::default();
    let executed = execute_mutation_plan(
        ExecutionInput {
            copy_root: copy_path.to_path_buf(),
            plan,
            allowed,
            changed_paths: HashSet::new(),
            changed_ranges: None,
            max_mutants: 0,
            timeout_cap,
            cancel: stop,
            sandbox,
            on_event: {
                let finished = finished.clone();
                Arc::new(move |event| {
                    if let ExecutionEvent::Baseline(baseline) = event {
                        lock(&finished).push(baseline);
                    }
                })
            },
            on_update: Arc::new(|_| Box::pin(async {})),
            on_spawn: None,
        },
        state.review_workspaces.mutation.deps.exec.clone(),
    )
    .await;
    deadline.abort();
    let baselines = std::mem::take(&mut *lock(&finished));
    (baselines, executed.err())
}

async fn run_in_copy(
    state: &AppState,
    copy_path: &std::path::Path,
    requested: &[CommandRequest],
    timeout_cap: Duration,
    sandbox: SandboxPaths,
    cancel: CancellationToken,
) -> Result<Vec<RepoCommandResult>, Refusal> {
    let commands = requested
        .iter()
        .enumerate()
        .map(|(i, c)| PlannedTestCommand {
            id: command_id(i),
            argv: c.argv.clone(),
            test_files: Vec::new(),
        })
        .collect();
    let (baselines, stopped) = run_commands(
        state,
        copy_path,
        commands,
        AllowedCommands::RepoChecks,
        timeout_cap,
        sandbox,
        cancel,
    )
    .await;
    if let Some(e) = stopped {
        if baselines.is_empty() {
            return Err(match e {
                ExecutorError::Sandbox(e @ SandboxError::Unavailable(_)) => {
                    Refusal::NotRun(e.to_string())
                }
                e => Refusal::Failed(e.to_string()),
            });
        }
        tracing::warn!(
            "[verification] repo commands stopped early: {}",
            redact_secrets(&e.to_string())
        );
    }
    Ok(requested
        .iter()
        .enumerate()
        .map(|(i, command)| {
            let id = command_id(i);
            let baseline = baselines.iter().find(|b| b.id == id).map(BaselineRun::from);
            from_baseline(command, baseline.as_ref())
        })
        .collect())
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bun_test() -> CommandRequest {
        CommandRequest {
            argv: vec!["bun".into(), "test".into()],
            why: "tests".into(),
        }
    }

    fn ran(exit_code: Option<i32>, duration_ms: u64) -> BaselineRun {
        BaselineRun {
            exit_code,
            duration_ms,
            test_count: Some(3),
            problem: None,
            excerpt: "3 pass".into(),
            missing: None,
        }
    }

    #[test]
    fn passes_on_exit_code_zero_with_or_without_test_counts() {
        let r = from_baseline(&bun_test(), Some(&ran(Some(0), 10)));
        assert_eq!((r.status, r.reason), (CommandStatus::Passed, None));
        let counts_unknown = BaselineRun {
            test_count: None,
            ..ran(Some(0), 10)
        };
        assert_eq!(
            from_baseline(&bun_test(), Some(&counts_unknown)).status,
            CommandStatus::Passed
        );
    }

    #[test]
    fn fails_a_command_that_exits_zero_having_run_no_tests() {
        let emptied = BaselineRun {
            test_count: Some(0),
            ..ran(Some(0), 10)
        };
        let r = from_baseline(&bun_test(), Some(&emptied));
        assert_eq!(r.status, CommandStatus::Failed);
        assert_eq!(r.reason.as_deref(), Some("it ran no tests"));
        let said_so = BaselineRun {
            test_count: None,
            problem: Some("it ran no tests".into()),
            ..ran(Some(0), 10)
        };
        assert_eq!(
            from_baseline(&bun_test(), Some(&said_so)).status,
            CommandStatus::Failed
        );
    }

    #[test]
    fn says_why_a_command_failed_or_never_started() {
        let r = from_baseline(&bun_test(), Some(&ran(Some(2), 10)));
        assert_eq!(r.reason.as_deref(), Some("it exited with code 2"));
        assert_eq!(r.exit_code, Some(2));
        let timed_out = BaselineRun {
            problem: Some("it timed out".into()),
            ..ran(None, 10)
        };
        let r = from_baseline(&bun_test(), Some(&timed_out));
        assert_eq!(
            (r.status, r.reason.as_deref()),
            (CommandStatus::Failed, Some("it timed out"))
        );
        let refused = BaselineRun {
            problem: Some("`sh` isn't a test runner".into()),
            ..ran(None, 0)
        };
        let r = from_baseline(&bun_test(), Some(&refused));
        assert_eq!(r.status, CommandStatus::NotRun);
        let r = from_baseline(&bun_test(), None);
        assert_eq!(
            (r.status, r.reason.as_deref()),
            (CommandStatus::NotRun, Some("the run stopped before it"))
        );
    }

    #[test]
    fn a_missing_tool_couldnt_run_and_is_never_a_pass() {
        let lacking = |exit_code| BaselineRun {
            missing: Some("`eslint` isn't installed".into()),
            ..ran(exit_code, 10)
        };
        let r = from_baseline(&bun_test(), Some(&lacking(Some(127))));
        assert_eq!(
            (r.status, r.reason.as_deref()),
            (CommandStatus::CouldntRun, Some("`eslint` isn't installed"))
        );
        assert_eq!(r.output, "3 pass");
        assert!(command_failures(&[r]).is_empty());
    }

    #[test]
    fn redacts_the_output() {
        let leaked = BaselineRun {
            excerpt: "token ghp_abcdefghijklmnopqrstuvwxyz0123456789".into(),
            ..ran(Some(1), 10)
        };
        let r = from_baseline(&bun_test(), Some(&leaked));
        assert!(
            !r.output
                .contains("ghp_abcdefghijklmnopqrstuvwxyz0123456789")
        );
    }

    #[test]
    fn turns_each_failed_command_into_a_finding_and_nothing_else() {
        let results = vec![
            from_baseline(&bun_test(), Some(&ran(Some(0), 10))),
            from_baseline(&bun_test(), Some(&ran(Some(1), 10))),
            not_run(&[bun_test()], "no consent").remove(0),
        ];
        assert_eq!(
            command_failures(&results),
            vec![CommandFailure {
                title: "`bun test` failed".into(),
                detail: "it exited with code 1".into(),
            }]
        );
        let long = CommandRequest {
            argv: vec!["x".repeat(200)],
            why: String::new(),
        };
        let failure = &command_failures(&[from_baseline(&long, Some(&ran(Some(1), 1)))])[0];
        assert_eq!(failure.title.chars().count(), 100);
    }

    #[test]
    fn serializes_as_the_sidecar_did() {
        let r = not_run(&[bun_test()], "no consent").remove(0);
        assert_eq!(
            serde_json::to_value(&r).unwrap(),
            serde_json::json!({
                "argv": ["bun", "test"],
                "why": "tests",
                "status": "not-run",
                "exitCode": null,
                "reason": "no consent",
                "output": "",
            })
        );
        assert_eq!(command_id(0), "c1");
    }
}
