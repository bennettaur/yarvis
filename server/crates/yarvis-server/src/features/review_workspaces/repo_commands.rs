//! The commands a repo's own verification instructions ask for, run by the
//! server once the repo verification agent has named them. The agent only
//! reads; what runs, and whether it passed, is never a model's say.
//!
//! They run the way mutation testing runs a PR's tests, and under the same
//! rules: only on code the user agreed to run (the mutation testing gate), in
//! a scratch copy of the checkout (`mutant_copy`), inside the Seatbelt sandbox
//! (`test_sandbox`, through the mutation executor with no mutants), and only
//! as one of the test runners `test_command_problem` allows. A command outside
//! those limits is recorded as not run, with the reason.
//! Ported from `sidecar/src/reviewWorkspaces/repoCommands.ts`.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use yarvis_llm::error::redact_secrets;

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
    NotRun,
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
}

/// Runs what a repo verification asked for, against the commit it read.
/// Never fails: a failure comes back as the commands not running. `cancel`
/// is the verification run's own, so cancelling the run stops the commands
/// rather than waiting out [`COMMANDS_TIMEOUT`].
///
/// Needs the mutation testing gate, the scratch copy, the sandbox check and
/// the mutation executor, none of which are ported yet.
pub async fn run_repo_commands(
    _state: &AppState,
    _run: &CommandsRun,
    _requested: &[CommandRequest],
    _cancel: CancellationToken,
) -> Vec<RepoCommandResult> {
    unimplemented!("repo_commands: run_repo_commands")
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
