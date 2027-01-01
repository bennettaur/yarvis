//! Runs a mutation plan in the scratch copy: no model is involved from here.
//! Baselines first, one per test command; then each command's positive
//! control, which its tests must kill for anything they say to count; then
//! each mutant, applied, tested and reverted in turn. Each result is handed to
//! `on_update` as soon as it exists, so a run that is cancelled or cut off
//! keeps what it found.

use std::collections::{HashMap, HashSet};
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use tokio_util::sync::CancellationToken;
use yarvis_llm::error::redact_secrets;

use super::missing_tools::what_was_missing;
use super::mutant_copy::remove_locked;
use super::mutants::{
    CONTROL_ID_PREFIX, EditContext, LineRange, MutationPlan, PlannedEdit, PlannedTestCommand,
    RevertError, prepare_edit, with_edit,
};
use super::mutation_report::{BaselineResult, MutantOutcome, MutantResult, MutationExecution};
use super::test_commands::{AllowedCommands, Unresolved, parse_test_counts, resolve_test_command};
use super::test_sandbox::{
    OnSpawn, ProbeDirs, SandboxError, SandboxPaths, SandboxRunner, SandboxSession,
    SandboxedCommand, SandboxedRun, check_sandbox, default_run_temp_dir, kill_strays,
    open_sandbox_session,
};

/// A mutant's tests get three times the baseline, and never less than this.
const MIN_MUTANT_TIMEOUT: Duration = Duration::from_secs(30);
const EXCERPT_CHARS: usize = 1_500;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutionPhase {
    Baseline,
    Control,
    Mutants,
}

impl ExecutionPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Baseline => "baseline",
            Self::Control => "control",
            Self::Mutants => "mutants",
        }
    }
}

#[derive(Debug, Clone)]
pub enum ExecutionEvent {
    Phase(ExecutionPhase),
    Baseline(BaselineResult),
    Mutant {
        result: MutantResult,
        index: usize,
        total: usize,
        control: bool,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum ExecutorError {
    #[error(transparent)]
    Revert(#[from] RevertError),
    #[error(transparent)]
    Sandbox(#[from] SandboxError),
    #[error("{0}")]
    Other(String),
}

/// Kills what a command left running in the copy or temp folder, sparing the
/// given pids; returns the pids it killed.
pub type StrayKiller =
    Arc<dyn Fn(Vec<PathBuf>, HashSet<i32>) -> BoxFuture<'static, Vec<i32>> + Send + Sync>;

/// Checks the sandbox holds before any test runs.
pub type SandboxCheck = Arc<
    dyn for<'a> Fn(
            &'a SandboxRunner,
            ProbeDirs<'a>,
            &'a SandboxPaths,
        ) -> BoxFuture<'a, Result<(), SandboxError>>
        + Send
        + Sync,
>;

/// What the executor runs tests with. The defaults are the real sandbox;
/// tests replace them with fakes.
#[derive(Clone, Default)]
pub struct ExecutorDeps {
    /// Replaces the pass's sandbox session.
    pub runner: Option<SandboxRunner>,
    pub check_sandbox: Option<SandboxCheck>,
    pub kill_strays: Option<StrayKiller>,
    /// Replaces repo verification's check that the sandbox helper can run,
    /// which gives the ports something is listening on.
    pub preflight: Option<Preflight>,
    pub make_temp_dir: Option<Arc<dyn Fn() -> std::io::Result<PathBuf> + Send + Sync>>,
}

pub type Preflight = Arc<dyn Fn() -> Result<Vec<u16>, SandboxError> + Send + Sync>;
pub type OnEvent = Arc<dyn Fn(ExecutionEvent) + Send + Sync>;
pub type OnUpdate = Arc<dyn Fn(MutationExecution) -> BoxFuture<'static, ()> + Send + Sync>;

pub struct ExecutionInput {
    pub copy_root: PathBuf,
    pub plan: MutationPlan,
    /// Which commands the plan may name; any other is refused, not run.
    pub allowed: AllowedCommands,
    pub changed_paths: HashSet<String>,
    pub changed_ranges: Option<HashMap<String, Vec<LineRange>>>,
    pub max_mutants: usize,
    /// The longest any one test command may run.
    pub timeout_cap: Duration,
    pub cancel: CancellationToken,
    /// Where the sandbox keeps the user's other checkouts and which ports it closes.
    pub sandbox: SandboxPaths,
    pub on_event: OnEvent,
    pub on_update: OnUpdate,
    /// Told each test command's process group, so a crash can't orphan it.
    pub on_spawn: Option<OnSpawn>,
}

fn excerpt(output: &str) -> String {
    let redacted = redact_secrets(output.trim());
    let count = redacted.chars().count();
    redacted
        .chars()
        .skip(count.saturating_sub(EXCERPT_CHARS))
        .collect()
}

fn code(exit_code: Option<i32>) -> String {
    exit_code.map_or_else(|| "null".into(), |c| c.to_string())
}

fn mutant_timeout(baseline: &BaselineResult, cap: Duration) -> Duration {
    let tripled = Duration::from_millis(baseline.duration_ms.saturating_mul(3));
    cap.min(MIN_MUTANT_TIMEOUT.max(tripled))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Classified {
    pub outcome: MutantOutcome,
    pub test_count: Option<u64>,
    pub evidence: String,
}

/// How a mutant's test run is scored, from the tests' own counts: killed when
/// they exit non-zero with at least one failure; survived when they exit zero
/// with no failures and as many tests as the baseline ran; anything else
/// proves nothing either way.
pub fn classify(run: &SandboxedRun, argv: &[String], baseline_count: Option<u64>) -> Classified {
    let counts = parse_test_counts(argv, &run.output);
    let test_count = counts.as_ref().map(|c| c.total);
    let tail = excerpt(&run.output);
    let scored = |outcome, evidence| Classified {
        outcome,
        test_count,
        evidence,
    };
    if run.timed_out {
        return scored(
            MutantOutcome::Timeout,
            "The tests ran past their time limit.".into(),
        );
    }
    if let Some(why) = &run.over_limit {
        return scored(MutantOutcome::Error, format!("The test run failed: {why}."));
    }
    if let Some(counts) = &counts {
        if run.exit_code != Some(0) && counts.failed > 0 {
            return scored(MutantOutcome::Killed, tail);
        }
        if run.exit_code == Some(0) && counts.failed == 0 && counts.total > 0 {
            if Some(counts.total) == baseline_count {
                return scored(MutantOutcome::Survived, tail);
            }
            return scored(
                MutantOutcome::Error,
                format!(
                    "The tests passed but ran {} tests, against {} at baseline.\n{tail}",
                    counts.total,
                    baseline_count.map_or_else(|| "null".into(), |c| c.to_string())
                ),
            );
        }
    }
    let why = match &counts {
        None => format!(
            "exited with code {} and didn't say how many tests ran",
            code(run.exit_code)
        ),
        Some(c) => format!(
            "exited with code {} after {} tests with {} failures",
            code(run.exit_code),
            c.total,
            c.failed
        ),
    };
    scored(
        MutantOutcome::Error,
        format!("The tests {why} (the mutant may not compile).\n{tail}"),
    )
}

/// The problem with a baseline run, or `None` when it can be measured against.
fn baseline_problem(run: &SandboxedRun, argv: &[String]) -> Option<String> {
    if run.over_limit.is_some() {
        return run.over_limit.clone();
    }
    if run.timed_out {
        return Some("it timed out".into());
    }
    let Some(counts) = parse_test_counts(argv, &run.output) else {
        return Some(format!(
            "it exited with code {} and didn't say how many tests ran",
            code(run.exit_code)
        ));
    };
    if counts.total == 0 {
        return Some("it ran no tests".into());
    }
    if counts.failed > 0 {
        return Some(format!(
            "{} tests failed before any mutation",
            counts.failed
        ));
    }
    if run.exit_code != Some(0) {
        return Some(format!(
            "it exited with code {} with no failing test",
            code(run.exit_code)
        ));
    }
    None
}

/// A planned mutant or a positive control, ready to apply.
#[derive(Debug, Clone)]
struct RunnableEdit {
    id: String,
    edit: PlannedEdit,
    rationale: String,
    test_files: Vec<String>,
}

impl RunnableEdit {
    fn result(&self, outcome: MutantOutcome, evidence: impl Into<String>) -> MutantResult {
        MutantResult {
            id: self.id.clone(),
            path: self.edit.path.clone(),
            line: self.edit.line,
            old_text: self.edit.old_text.clone(),
            new_text: self.edit.new_text.clone(),
            description: self.edit.description.clone(),
            rationale: self.rationale.clone(),
            test_command_id: self.edit.test_command_id.clone(),
            test_files: self.test_files.clone(),
            outcome,
            duration_ms: None,
            test_count: None,
            evidence: evidence.into(),
        }
    }
}

struct Executor {
    input: ExecutionInput,
    runner: Option<SandboxRunner>,
    session: Option<SandboxSession>,
    /// The session's helper lives in the copy too, and must survive the stray sweep.
    spare: HashSet<i32>,
    strays: StrayKiller,
    temp_dir: PathBuf,
    commands: HashMap<String, PlannedTestCommand>,
    baselines: HashMap<String, BaselineResult>,
    resolved: HashMap<String, Vec<String>>,
    /// Commands whose positive control their tests killed: the only ones that count.
    proven: Vec<String>,
}

impl Executor {
    /// Makes sure nothing a test started is still at work in the copy, before
    /// the server writes there again: kills it, then looks again. Fails when
    /// something won't die, since a revert written under it can't be trusted.
    async fn clean_up(&self) -> Result<(), ExecutorError> {
        for _ in 0..3 {
            let mut killed = (self.strays)(
                vec![self.input.copy_root.clone(), self.temp_dir.clone()],
                self.spare.clone(),
            )
            .await;
            if let Some(session) = &self.session {
                killed.extend(session.sweep().await);
            }
            if killed.is_empty() {
                return Ok(());
            }
            tracing::info!(
                "[mutation-testing] killed {} processes the tests left behind",
                killed.len()
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        Err(ExecutorError::Other(
            "processes the tests started kept running in the copy".into(),
        ))
    }

    async fn run_command(
        &self,
        argv: &[String],
        timeout: Duration,
    ) -> Result<SandboxedRun, ExecutorError> {
        let runner = self
            .runner
            .as_ref()
            .ok_or_else(|| ExecutorError::Other("the sandbox session isn't open".into()))?;
        Ok(runner(SandboxedCommand {
            argv: argv.to_vec(),
            cwd: self.input.copy_root.clone(),
            temp_dir: self.temp_dir.clone(),
            timeout,
            cancel: self.input.cancel.clone(),
            sandbox: self.input.sandbox.clone(),
            on_spawn: self.input.on_spawn.clone(),
        })
        .await?)
    }

    /// Applies an edit, runs one command's tests against it, reverts. `None`
    /// when cancelled.
    async fn try_edit(
        &self,
        edit: &RunnableEdit,
        command_id: &str,
    ) -> Result<Option<MutantResult>, ExecutorError> {
        let (Some(baseline), Some(argv)) = (
            self.baselines.get(command_id),
            self.resolved.get(command_id),
        ) else {
            return Ok(Some(edit.result(
                MutantOutcome::Error,
                format!("Rejected: no usable test command `{command_id}`."),
            )));
        };
        let context = EditContext {
            copy_root: &self.input.copy_root,
            changed_paths: &self.input.changed_paths,
            changed_ranges: self.input.changed_ranges.as_ref(),
        };
        let mut prepared = match prepare_edit(&edit.edit, &context) {
            Ok(prepared) => prepared,
            Err(refused) => {
                return Ok(Some(
                    edit.result(MutantOutcome::Error, format!("Rejected: {refused}.")),
                ));
            }
        };
        let ran = with_edit(
            &mut prepared,
            self.run_command(argv, mutant_timeout(baseline, self.input.timeout_cap)),
            self.clean_up(),
        )
        .await?;
        if ran.aborted {
            return Ok(None);
        }
        let planned_argv = self
            .commands
            .get(command_id)
            .map_or(argv.as_slice(), |c| c.argv.as_slice());
        let scored = classify(&ran, planned_argv, baseline.test_count);
        let mut result = edit.result(scored.outcome, scored.evidence);
        result.duration_ms = Some(ran.duration_ms);
        result.test_count = scored.test_count;
        Ok(Some(result))
    }

    /// A mutant the planner found no test for, run against every command
    /// whose control proved it: if one of them catches it, it was covered
    /// after all. `None` when cancelled.
    async fn check_uncovered(
        &self,
        mutant: &RunnableEdit,
    ) -> Result<Option<MutantResult>, ExecutorError> {
        if self.proven.is_empty() {
            return Ok(Some(mutant.result(
                MutantOutcome::Uncovered,
                "No test exercises this code (no proven test command to check it against).",
            )));
        }
        let mut last: Option<MutantResult> = None;
        for command_id in &self.proven {
            let mut attempt = mutant.clone();
            attempt.edit.test_command_id = Some(command_id.clone());
            let Some(tried) = self.try_edit(&attempt, command_id).await? else {
                return Ok(None);
            };
            if tried.outcome.is_kill() {
                return Ok(Some(MutantResult {
                    test_command_id: None,
                    evidence: format!(
                        "The planner found no test for this, but `{command_id}` caught it.\n{}",
                        tried.evidence
                    ),
                    ..tried
                }));
            }
            if tried.outcome == MutantOutcome::Error && tried.evidence.starts_with("Rejected") {
                return Ok(Some(tried));
            }
            last = Some(tried);
        }
        let last_evidence = last
            .as_ref()
            .map_or("", |l| l.evidence.as_str())
            .to_string();
        let base = last.unwrap_or_else(|| mutant.result(MutantOutcome::Uncovered, ""));
        Ok(Some(MutantResult {
            test_command_id: None,
            outcome: MutantOutcome::Uncovered,
            evidence: format!(
                "No test caught it: every test command passed with the mutant in place.\n{last_evidence}"
            ),
            ..base
        }))
    }

    async fn update(&self, execution: &MutationExecution) {
        (self.input.on_update)(execution.clone()).await;
    }

    async fn run_all(&mut self) -> Result<MutationExecution, ExecutorError> {
        let plan = self.input.plan.clone();
        // Equivalents are reported but don't use up the cap.
        let (equivalents, rest): (Vec<_>, Vec<_>) =
            plan.mutants.iter().partition(|m| m.likely_equivalent);
        let scored: Vec<_> = rest.into_iter().take(self.input.max_mutants).collect();
        let mut execution = MutationExecution {
            planned: equivalents.len() + scored.len(),
            ..MutationExecution::default()
        };
        let cancelled = || self.input.cancel.is_cancelled();
        let emit = |event| (self.input.on_event)(event);

        emit(ExecutionEvent::Phase(ExecutionPhase::Baseline));
        for command in &plan.test_commands {
            if cancelled() {
                return Ok(execution);
            }
            let problem = self.input.allowed.problem(&command.argv);
            let resolution = match &problem {
                Some(problem) => Err(Unresolved::Refused(problem.clone())),
                None => resolve_test_command(&command.argv, &self.input.copy_root),
            };
            let blank = |problem: String| BaselineResult {
                id: command.id.clone(),
                argv: command.argv.clone(),
                test_files: command.test_files.clone(),
                passed: false,
                exit_code: None,
                duration_ms: 0,
                test_count: None,
                problem: Some(problem),
                excerpt: String::new(),
                missing: None,
                output: String::new(),
            };
            let mut cleaned = Ok(());
            let baseline = match resolution {
                Err(Unresolved::NotInstalled(why)) => BaselineResult {
                    missing: Some(why.clone()),
                    ..blank(why)
                },
                Err(Unresolved::Refused(why)) => blank(why),
                Ok(argv) => {
                    let ran = self.run_command(&argv, self.input.timeout_cap).await;
                    // Checked once the result is reported, so a command that
                    // can't be cleaned up after still shows how it went.
                    cleaned = self.clean_up().await;
                    let interrupted = ran.as_ref().map_or(true, |ran| ran.aborted);
                    if interrupted && self.input.allowed == AllowedCommands::RepoChecks {
                        // The command may have ended the run itself, so it
                        // isn't left out as one that never started.
                        emit(ExecutionEvent::Baseline(BaselineResult {
                            duration_ms: 1,
                            ..blank("the run ended while it was running".into())
                        }));
                    }
                    let ran = ran?;
                    if ran.aborted {
                        cleaned?;
                        return Ok(execution);
                    }
                    let why = baseline_problem(&ran, &command.argv);
                    // A command can catch the signal that stops it and exit 0.
                    let stopped = ran.timed_out || ran.over_limit.is_some();
                    let baseline = BaselineResult {
                        passed: why.is_none(),
                        exit_code: ran.exit_code.filter(|_| !stopped),
                        missing: (!stopped)
                            .then(|| what_was_missing(&command.argv, &ran, &self.input.copy_root))
                            .flatten(),
                        duration_ms: ran.duration_ms,
                        test_count: parse_test_counts(&command.argv, &ran.output).map(|c| c.total),
                        problem: why,
                        excerpt: excerpt(&ran.output),
                        output: ran.output,
                        ..blank(String::new())
                    };
                    if baseline.passed {
                        self.resolved.insert(command.id.clone(), argv);
                    }
                    baseline
                }
            };
            self.baselines.insert(command.id.clone(), baseline.clone());
            execution.baselines.push(baseline.clone());
            emit(ExecutionEvent::Baseline(baseline));
            cleaned?;
            self.update(&execution).await;
        }

        emit(ExecutionEvent::Phase(ExecutionPhase::Control));
        let mut controlled: HashSet<String> = HashSet::new();
        let total_controls = plan.positive_controls.len();
        for (index, control) in plan.positive_controls.iter().enumerate() {
            if cancelled() {
                return Ok(execution);
            }
            let edit = RunnableEdit {
                id: format!(
                    "{CONTROL_ID_PREFIX}{}",
                    control
                        .test_command_id
                        .clone()
                        .unwrap_or_else(|| index.to_string())
                ),
                edit: control.clone(),
                rationale: String::new(),
                test_files: Vec::new(),
            };
            let outcome = match control
                .test_command_id
                .as_ref()
                .filter(|id| self.commands.contains_key(*id))
            {
                None => edit.result(
                    MutantOutcome::Error,
                    "Rejected: the control names no test command in the plan.",
                ),
                Some(id) if controlled.contains(id) => edit.result(
                    MutantOutcome::Error,
                    "Rejected: that command already has a positive control.",
                ),
                Some(id) if !self.baselines.get(id).is_some_and(|b| b.passed) => edit.result(
                    MutantOutcome::Error,
                    "Its tests couldn't run cleanly before mutation.",
                ),
                Some(id) => {
                    controlled.insert(id.clone());
                    let Some(outcome) = self.try_edit(&edit, id).await? else {
                        return Ok(execution);
                    };
                    if outcome.outcome.is_kill() && !self.proven.contains(id) {
                        self.proven.push(id.clone());
                    }
                    outcome
                }
            };
            execution.positive_controls.push(outcome.clone());
            emit(ExecutionEvent::Mutant {
                result: outcome,
                index,
                total: total_controls,
                control: true,
            });
            self.update(&execution).await;
        }

        emit(ExecutionEvent::Phase(ExecutionPhase::Mutants));
        let ordered: Vec<_> = scored.into_iter().chain(equivalents).collect();
        let total = ordered.len();
        for (index, mutant) in ordered.into_iter().enumerate() {
            if cancelled() {
                return Ok(execution);
            }
            let edit = RunnableEdit {
                id: mutant.id.clone(),
                edit: mutant.edit.clone(),
                rationale: mutant.rationale.clone(),
                test_files: mutant.test_files.clone(),
            };
            let outcome = if mutant.likely_equivalent {
                edit.result(
                    MutantOutcome::Equivalent,
                    "The planner judged this mutant to behave like the original; it wasn't run.",
                )
            } else {
                match &mutant.edit.test_command_id {
                    None => match self.check_uncovered(&edit).await? {
                        Some(outcome) => outcome,
                        None => return Ok(execution),
                    },
                    Some(id) if !self.commands.contains_key(id) => edit.result(
                        MutantOutcome::Error,
                        format!("Rejected: no test command `{id}` in the plan."),
                    ),
                    Some(id) if !self.baselines.get(id).is_some_and(|b| b.passed) => {
                        let problem = self
                            .baselines
                            .get(id)
                            .and_then(|b| b.problem.clone())
                            .unwrap_or_default();
                        edit.result(
                            MutantOutcome::Error,
                            format!("Its tests couldn't run cleanly before mutation: {problem}."),
                        )
                    }
                    Some(id) if !self.proven.contains(id) => edit.result(
                        MutantOutcome::Error,
                        "Its tests didn't catch their positive control, so they can't be shown to run this code.",
                    ),
                    Some(id) => match self.try_edit(&edit, id).await? {
                        Some(outcome) => outcome,
                        None => return Ok(execution),
                    },
                }
            };
            execution.mutants.push(outcome.clone());
            emit(ExecutionEvent::Mutant {
                result: outcome,
                index,
                total,
                control: false,
            });
            self.update(&execution).await;
        }
        Ok(execution)
    }

    async fn open(&mut self, deps: &ExecutorDeps) -> Result<(), ExecutorError> {
        if self.runner.is_none() {
            let session =
                open_sandbox_session(&self.input.copy_root, &self.temp_dir, &self.input.sandbox)
                    .await?;
            self.runner = Some(session.runner.clone());
            if let Some(pid) = session.helper_pid {
                self.spare.insert(pid);
            }
            self.session = Some(session);
        }
        let runner = self.runner.clone().expect("opened above");
        // The probes run through the same session, so they check the sandbox
        // the tests will actually get.
        let outside = self
            .input
            .copy_root
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        let dirs = ProbeDirs {
            cwd: &self.input.copy_root,
            temp_dir: &self.temp_dir,
            outside: &outside,
            cancel: self.input.cancel.clone(),
        };
        match &deps.check_sandbox {
            Some(check) => check(&runner, dirs, &self.input.sandbox).await?,
            None => check_sandbox(&runner, dirs, &self.input.sandbox).await?,
        }
        Ok(())
    }

    /// Closes the session and makes sure nothing is left running in the copy.
    async fn close(&mut self) -> Result<(), ExecutorError> {
        if let Some(session) = &self.session {
            session.close().await;
        }
        self.spare.clear();
        self.clean_up().await
    }
}

/// `work`, with a panic as an error, so a run always gets to save how it ended.
pub(super) async fn caught<T>(work: impl Future<Output = Result<T, String>>) -> Result<T, String> {
    AssertUnwindSafe(work)
        .catch_unwind()
        .await
        .unwrap_or_else(|panic| {
            let message = panic
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| panic.downcast_ref::<&str>().copied())
                .unwrap_or("no message");
            tracing::error!("[review-workspaces] a run panicked: {message}");
            Err("Yarvis hit an error; see Settings → Diagnostics".into())
        })
}

pub async fn execute_mutation_plan(
    input: ExecutionInput,
    deps: ExecutorDeps,
) -> Result<MutationExecution, ExecutorError> {
    let temp_dir = match &deps.make_temp_dir {
        Some(make) => make(),
        None => default_run_temp_dir(),
    }
    .map_err(|e| ExecutorError::Other(format!("could not make the run's temp folder: {e}")))?;
    let strays = deps.kill_strays.clone().unwrap_or_else(|| {
        Arc::new(|roots: Vec<PathBuf>, spare: HashSet<i32>| {
            Box::pin(async move { kill_strays(&roots, &spare).await })
        })
    });
    let commands = input
        .plan
        .test_commands
        .iter()
        .map(|c| (c.id.clone(), c.clone()))
        .collect();
    let mut executor = Executor {
        runner: deps.runner.clone(),
        input,
        session: None,
        spare: HashSet::new(),
        strays,
        temp_dir: temp_dir.clone(),
        commands,
        baselines: HashMap::new(),
        resolved: HashMap::new(),
        proven: Vec::new(),
    };
    // A panic must not skip the close, or what the tests started keeps running.
    let result = caught(async {
        Ok(match executor.open(&deps).await {
            Ok(()) => executor.run_all().await,
            Err(e) => Err(e),
        })
    })
    .await
    .unwrap_or_else(|panicked| Err(ExecutorError::Other(panicked)));
    let closed = executor.close().await;
    if let Err(e) = remove_locked(&temp_dir).await {
        tracing::warn!("[mutation-testing] could not remove a run's temp folder: {e}");
    }
    let execution = result?;
    closed?;
    Ok(execution)
}

#[cfg(test)]
#[path = "mutation_executor_tests.rs"]
mod tests;
