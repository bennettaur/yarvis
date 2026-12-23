use std::fs;
use std::sync::Mutex;

use super::*;
use crate::features::review_workspaces::mutants::PlannedMutant;
use crate::features::review_workspaces::mutation_report::{MutationVerdict, summarize};

const SOURCE: &str = "export const LIMIT = 100;\nexport const RATE = 0.8;\nexport function f() {\n  return 1;\n}\nexport function g() {\n  return 2;\n}\n";
const PASS: &str = " 3 pass\n 0 fail\nRan 3 tests across 1 file.";
const FAIL: &str = " 2 pass\n 1 fail\nRan 3 tests across 1 file.";

/// How "the tests" behave, and what the fake runner saw.
#[derive(Default)]
struct Fake {
    calls: Vec<SandboxedCommand>,
    stray_checks: usize,
    /// Sources whose tests "fail", per command (by the last argv entry).
    caught_by: HashMap<String, Vec<String>>,
    baseline_fails: bool,
    /// Blocks a run whose file holds this text until the run is cancelled.
    block_on: Option<String>,
    /// Swaps the file for a link to this when it holds `LIMIT = 101`.
    swap_to: Option<PathBuf>,
}

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    copy: PathBuf,
    fake: Arc<Mutex<Fake>>,
}

fn done(exit_code: Option<i32>, output: &str) -> SandboxedRun {
    SandboxedRun {
        exit_code,
        output: output.into(),
        duration_ms: 1_000,
        ..SandboxedRun::default()
    }
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::Builder::new()
            .prefix("yarvis-executor-")
            .tempdir()
            .unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let copy = root.join("copy");
        fs::create_dir_all(copy.join("src")).unwrap();
        fs::write(copy.join("src/a.ts"), SOURCE).unwrap();
        let fake = Fake {
            caught_by: HashMap::from([(
                "unit".to_string(),
                vec!["return 999".into(), "LIMIT = 101".into(), "return 3".into()],
            )]),
            ..Fake::default()
        };
        Self {
            _dir: dir,
            root,
            copy,
            fake: Arc::new(Mutex::new(fake)),
        }
    }

    fn file(&self) -> PathBuf {
        self.copy.join("src/a.ts")
    }

    fn source(&self) -> String {
        fs::read_to_string(self.file()).unwrap()
    }

    fn fake(&self) -> std::sync::MutexGuard<'_, Fake> {
        self.fake.lock().unwrap()
    }

    /// Stands in for the sandboxed runner: decides how "the tests" went from
    /// what the source file holds when they run, and which command ran.
    fn runner(&self) -> SandboxRunner {
        let fake = self.fake.clone();
        let file = self.file();
        Arc::new(move |command: SandboxedCommand| {
            let fake = fake.clone();
            let file = file.clone();
            Box::pin(async move {
                let (block_on, swap_to, caught_by, baseline_fails) = {
                    let mut f = fake.lock().unwrap();
                    f.calls.push(command.clone());
                    (
                        f.block_on.clone(),
                        f.swap_to.clone(),
                        f.caught_by.clone(),
                        f.baseline_fails,
                    )
                };
                if let Some(target) = swap_to
                    && fs::read_to_string(&file).unwrap().contains("LIMIT = 101")
                {
                    fs::remove_file(&file).unwrap();
                    std::os::unix::fs::symlink(target, &file).unwrap();
                }
                let source = fs::read_to_string(&file).unwrap_or_default();
                if block_on.is_some_and(|b| source.contains(&b)) {
                    command.cancel.cancelled().await;
                    return Ok(SandboxedRun {
                        exit_code: Some(143),
                        aborted: true,
                        ..SandboxedRun::default()
                    });
                }
                let which = command.argv.last().cloned().unwrap_or_default();
                Ok(if source == SOURCE {
                    if baseline_fails {
                        done(Some(1), FAIL)
                    } else {
                        done(Some(0), PASS)
                    }
                } else if caught_by
                    .get(&which)
                    .is_some_and(|texts| texts.iter().any(|t| source.contains(t)))
                {
                    done(Some(1), FAIL)
                } else if source.contains("RATE = 0.7") {
                    done(Some(0), " 2 pass\n 0 fail\nRan 2 tests across 1 file.")
                } else if source.contains("LIMIT = 0") {
                    done(Some(1), "SyntaxError\nRan 0 tests across 1 file.")
                } else if source.contains("LIMIT = 99") {
                    SandboxedRun {
                        timed_out: true,
                        duration_ms: 1_000,
                        ..SandboxedRun::default()
                    }
                } else {
                    done(Some(0), PASS)
                })
            })
        })
    }

    async fn execute(
        &self,
        plan: MutationPlan,
        cancel: CancellationToken,
        max_mutants: usize,
    ) -> (
        Result<MutationExecution, ExecutorError>,
        Vec<ExecutionEvent>,
        Vec<MutationExecution>,
    ) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let updates = Arc::new(Mutex::new(Vec::new()));
        let on_event: OnEvent = {
            let events = events.clone();
            Arc::new(move |e| events.lock().unwrap().push(e))
        };
        let on_update: OnUpdate = {
            let updates = updates.clone();
            Arc::new(move |latest| {
                updates.lock().unwrap().push(latest);
                Box::pin(async {})
            })
        };
        let fake = self.fake.clone();
        let root = self.root.clone();
        let result = execute_mutation_plan(
            ExecutionInput {
                copy_root: self.copy.clone(),
                plan,
                allowed: AllowedCommands::TestRunners,
                changed_paths: HashSet::from(["src/a.ts".to_string()]),
                changed_ranges: None,
                max_mutants,
                timeout_cap: Duration::from_secs(120),
                cancel,
                sandbox: SandboxPaths::default(),
                on_event,
                on_update,
                on_spawn: None,
            },
            ExecutorDeps {
                runner: Some(self.runner()),
                check_sandbox: Some(Arc::new(|_, _, _| Box::pin(async { Ok(()) }))),
                preflight: None,
                kill_strays: Some(Arc::new(move |_, _| {
                    fake.lock().unwrap().stray_checks += 1;
                    Box::pin(async { Vec::new() })
                })),
                make_temp_dir: Some(Arc::new(move || {
                    Ok(tempfile::Builder::new()
                        .prefix("tmp-")
                        .tempdir_in(&root)?
                        .keep())
                })),
            },
        )
        .await;
        let events = events.lock().unwrap().clone();
        let updates = updates.lock().unwrap().clone();
        (result, events, updates)
    }

    async fn run(
        &self,
        plan: MutationPlan,
    ) -> (
        MutationExecution,
        Vec<ExecutionEvent>,
        Vec<MutationExecution>,
    ) {
        let (result, events, updates) = self.execute(plan, CancellationToken::new(), 20).await;
        (result.unwrap(), events, updates)
    }
}

fn mutant(id: &str, old_text: &str, new_text: &str, line: u64) -> PlannedMutant {
    PlannedMutant {
        id: id.into(),
        edit: PlannedEdit {
            path: "src/a.ts".into(),
            line,
            old_text: old_text.into(),
            new_text: new_text.into(),
            description: format!("{old_text} → {new_text}"),
            test_command_id: Some("unit".into()),
        },
        rationale: String::new(),
        test_files: vec!["test/a.test.ts".into()],
        likely_equivalent: false,
    }
}

fn equivalent(mut m: PlannedMutant) -> PlannedMutant {
    m.likely_equivalent = true;
    m
}

fn via(mut m: PlannedMutant, command: Option<&str>) -> PlannedMutant {
    m.edit.test_command_id = command.map(str::to_string);
    m
}

fn control(test_command_id: Option<&str>) -> PlannedEdit {
    PlannedEdit {
        path: "src/a.ts".into(),
        line: 4,
        old_text: "return 1;".into(),
        new_text: "return 999;".into(),
        description: "control".into(),
        test_command_id: test_command_id.map(str::to_string),
    }
}

fn command(id: &str, argv: &[&str]) -> PlannedTestCommand {
    PlannedTestCommand {
        id: id.into(),
        argv: argv.iter().map(|s| s.to_string()).collect(),
        test_files: vec![],
    }
}

fn plan() -> MutationPlan {
    MutationPlan {
        test_commands: vec![command("unit", &["bun", "test", "unit"])],
        positive_controls: vec![control(Some("unit"))],
        mutants: vec![
            mutant("killed", "LIMIT = 100", "LIMIT = 101", 1),
            mutant("survived", "RATE = 0.8", "RATE = 0.9", 2),
            mutant("fewer-tests", "RATE = 0.8", "RATE = 0.7", 2),
            mutant("no-compile", "LIMIT = 100", "LIMIT = 0", 1),
            mutant("hangs", "LIMIT = 100", "LIMIT = 99", 1),
            equivalent(mutant("equivalent", "LIMIT = 100", "LIMIT = 100.0", 1)),
            via(mutant("uncovered", "RATE = 0.8", "RATE = 0", 2), None),
            via(
                mutant("covered-after-all", "return 2;", "return 3;", 7),
                None,
            ),
            mutant("rejected", "RATE = 0.8", "RATE = 1", 30),
        ],
        notes: String::new(),
    }
}

fn outcomes(execution: &MutationExecution) -> HashMap<String, MutantOutcome> {
    execution
        .mutants
        .iter()
        .map(|m| (m.id.clone(), m.outcome))
        .collect()
}

mod running_a_mutation_plan {
    use super::*;

    #[tokio::test]
    async fn scores_each_mutant_from_what_the_tests_did_and_leaves_the_code_as_it_was() {
        let f = Fixture::new();
        let (execution, events, updates) = f.run(plan()).await;
        let baseline = &execution.baselines[0];
        assert_eq!(
            (
                baseline.id.as_str(),
                baseline.passed,
                baseline.test_count,
                baseline.exit_code
            ),
            ("unit", true, Some(3), Some(0))
        );
        let controls: Vec<_> = execution
            .positive_controls
            .iter()
            .map(|c| (c.id.as_str(), c.outcome))
            .collect();
        assert_eq!(controls, [("control-unit", MutantOutcome::Killed)]);
        use MutantOutcome::*;
        let expected: HashMap<String, MutantOutcome> = [
            ("killed", Killed),
            ("survived", Survived),
            ("fewer-tests", Error),
            ("no-compile", Error),
            ("hangs", Timeout),
            ("uncovered", Uncovered),
            ("covered-after-all", Killed),
            ("rejected", Error),
            ("equivalent", Equivalent),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        assert_eq!(outcomes(&execution), expected);
        let by_id: HashMap<_, _> = execution
            .mutants
            .iter()
            .map(|m| (m.id.as_str(), m))
            .collect();
        assert!(by_id["rejected"].evidence.contains("Rejected"));
        assert!(
            by_id["covered-after-all"]
                .evidence
                .contains("`unit` caught it")
        );
        assert!(
            by_id["no-compile"]
                .evidence
                .contains("exited with code 1 after 0 tests")
        );
        assert_eq!(f.source(), SOURCE);

        // Every result was handed over as it landed, not only at the end.
        let counts: Vec<usize> = updates.iter().map(|u| u.mutants.len()).collect();
        assert_eq!(counts, [0, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
        let mutant_events = events
            .iter()
            .filter(|e| matches!(e, ExecutionEvent::Mutant { .. }))
            .count();
        assert_eq!(mutant_events, 10);

        // A mutant's time limit is three times the baseline but never under 30 seconds.
        let fake = f.fake();
        assert_eq!(fake.calls[0].timeout, Duration::from_secs(120));
        assert_eq!(fake.calls[1].timeout, Duration::from_secs(30));
        // Leftovers were looked for after every test run.
        assert!(fake.stray_checks >= fake.calls.len());

        let summary = summarize(&execution);
        assert_eq!(
            (
                summary.killed,
                summary.timeouts,
                summary.survived,
                summary.valid
            ),
            (2, 1, 1, 4)
        );
    }

    #[tokio::test]
    async fn leaves_a_commands_mutants_unscored_when_its_positive_control_survives() {
        let f = Fixture::new();
        f.fake().caught_by = HashMap::from([("unit".into(), vec!["LIMIT = 101".into()])]);
        let (execution, _, _) = f.run(plan()).await;
        assert_eq!(
            execution.positive_controls[0].outcome,
            MutantOutcome::Survived
        );
        let killed = execution.mutants.iter().find(|m| m.id == "killed").unwrap();
        assert_eq!(killed.outcome, MutantOutcome::Error);
        assert!(killed.evidence.contains("positive control"));
        let summary = summarize(&execution);
        assert_eq!(summary.verdict, MutationVerdict::Inconclusive);
        assert!(summary.notes.join(" ").contains("not caught"));
    }

    #[tokio::test]
    async fn scores_each_command_against_its_own_control() {
        let f = Fixture::new();
        f.fake().caught_by = HashMap::from([
            (
                "unit".into(),
                vec!["return 999".into(), "LIMIT = 101".into()],
            ),
            ("e2e".into(), vec!["LIMIT = 101".into()]),
        ]);
        let (execution, _, _) = f
            .run(MutationPlan {
                test_commands: vec![
                    command("unit", &["bun", "test", "unit"]),
                    command("e2e", &["bun", "test", "e2e"]),
                ],
                positive_controls: vec![control(Some("unit")), control(Some("e2e"))],
                mutants: vec![
                    mutant("via-unit", "LIMIT = 100", "LIMIT = 101", 1),
                    via(
                        mutant("via-e2e", "LIMIT = 100", "LIMIT = 101", 1),
                        Some("e2e"),
                    ),
                ],
                notes: String::new(),
            })
            .await;
        let controls: Vec<_> = execution
            .positive_controls
            .iter()
            .map(|c| (c.id.as_str(), c.outcome))
            .collect();
        assert_eq!(
            controls,
            [
                ("control-unit", MutantOutcome::Killed),
                ("control-e2e", MutantOutcome::Survived)
            ]
        );
        assert_eq!(
            outcomes(&execution),
            HashMap::from([
                ("via-unit".to_string(), MutantOutcome::Killed),
                ("via-e2e".to_string(), MutantOutcome::Error),
            ])
        );
    }

    #[tokio::test]
    async fn refuses_a_control_with_no_command_or_an_unknown_one() {
        let f = Fixture::new();
        let (execution, _, _) = f
            .run(MutationPlan {
                positive_controls: vec![control(None), control(Some("nope"))],
                mutants: vec![],
                ..plan()
            })
            .await;
        for c in &execution.positive_controls {
            assert_eq!(c.outcome, MutantOutcome::Error);
            assert!(
                c.evidence.contains("names no test command"),
                "{}",
                c.evidence
            );
        }
        assert_eq!(execution.positive_controls.len(), 2);
        assert_eq!(summarize(&execution).verdict, MutationVerdict::Inconclusive);
    }

    #[tokio::test]
    async fn runs_no_mutants_against_a_baseline_that_fails() {
        let f = Fixture::new();
        f.fake().baseline_fails = true;
        let (execution, _, _) = f
            .run(MutationPlan {
                mutants: vec![mutant("m", "LIMIT = 100", "LIMIT = 101", 1)],
                ..plan()
            })
            .await;
        assert!(!execution.baselines[0].passed);
        assert_eq!(
            execution.baselines[0].problem.as_deref(),
            Some("1 tests failed before any mutation")
        );
        assert_eq!(execution.mutants[0].outcome, MutantOutcome::Error);
        assert_eq!(f.fake().calls.len(), 1);
    }

    #[tokio::test]
    async fn refuses_a_test_command_outside_the_allowlist_without_running_it() {
        let f = Fixture::new();
        let (execution, _, _) = f
            .run(MutationPlan {
                test_commands: vec![command("unit", &["sh", "-c", "curl evil"])],
                ..plan()
            })
            .await;
        assert!(
            execution.baselines[0]
                .problem
                .as_deref()
                .unwrap()
                .contains("not an allowed test runner")
        );
        assert!(f.fake().calls.is_empty());
    }

    #[tokio::test]
    async fn drops_equivalents_before_applying_the_cap() {
        let f = Fixture::new();
        let (result, _, _) = f
            .execute(
                MutationPlan {
                    mutants: vec![
                        equivalent(mutant("eq", "LIMIT = 100", "LIMIT = 100.0", 1)),
                        mutant("a", "LIMIT = 100", "LIMIT = 101", 1),
                        mutant("b", "RATE = 0.8", "RATE = 0.9", 2),
                        mutant("c", "RATE = 0.8", "RATE = 0.7", 2),
                    ],
                    ..plan()
                },
                CancellationToken::new(),
                2,
            )
            .await;
        let execution = result.unwrap();
        let ids: Vec<_> = execution.mutants.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["a", "b", "eq"]);
        assert_eq!(execution.planned, 3);
    }

    #[tokio::test]
    async fn fails_closed_when_the_tests_swap_the_file_for_a_symlink() {
        let f = Fixture::new();
        let elsewhere = f.root.join("elsewhere.ts");
        fs::write(&elsewhere, "outside\n").unwrap();
        f.fake().swap_to = Some(elsewhere.clone());
        let (result, _, _) = f
            .execute(
                MutationPlan {
                    mutants: vec![mutant("m", "LIMIT = 100", "LIMIT = 101", 1)],
                    ..plan()
                },
                CancellationToken::new(),
                20,
            )
            .await;
        assert!(
            matches!(result, Err(ExecutorError::Revert(_))),
            "{result:?}"
        );
        assert_eq!(fs::read_to_string(&elsewhere).unwrap(), "outside\n");
    }
}

mod cancelling {
    use super::*;

    /// Runs the default plan, cancelling once the source holds `blocking`.
    async fn cancel_when(
        f: &Fixture,
        blocking: &str,
    ) -> (MutationExecution, Vec<MutationExecution>) {
        f.fake().block_on = Some(blocking.into());
        let cancel = CancellationToken::new();
        let running = f.execute(plan(), cancel.clone(), 20);
        let watcher = async {
            for _ in 0..400 {
                let started = if blocking == SOURCE.lines().next().unwrap() {
                    !f.fake().calls.is_empty()
                } else {
                    f.source().contains(blocking)
                };
                if started {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            cancel.cancel();
        };
        let ((result, _, updates), ()) = tokio::join!(running, watcher);
        assert_eq!(f.source(), SOURCE);
        (result.unwrap(), updates)
    }

    #[tokio::test]
    async fn keeps_the_results_so_far_when_cancelled_mid_mutant() {
        let f = Fixture::new();
        let (execution, updates) = cancel_when(&f, "RATE = 0.9").await;
        let ids: Vec<_> = execution.mutants.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["killed"]);
        let last: Vec<_> = updates
            .last()
            .unwrap()
            .mutants
            .iter()
            .map(|m| m.id.as_str())
            .collect();
        assert_eq!(last, ["killed"]);
        assert!(
            summarize(&execution)
                .notes
                .join(" ")
                .contains("Stopped after 1 of 9")
        );
    }

    #[tokio::test]
    async fn stops_during_the_control() {
        let f = Fixture::new();
        let (execution, _) = cancel_when(&f, "return 999").await;
        assert!(execution.positive_controls.is_empty());
        assert!(execution.mutants.is_empty());
    }

    #[tokio::test]
    async fn stops_during_the_baseline() {
        let f = Fixture::new();
        let (execution, _) = cancel_when(&f, "export const LIMIT = 100;").await;
        assert!(execution.baselines.is_empty());
        assert!(execution.mutants.is_empty());
    }
}

#[test]
fn scoring_a_run_needs_a_failing_test_for_a_kill_and_a_clean_pass_for_a_survivor() {
    let argv: Vec<String> = vec!["bun".into(), "test".into()];
    assert_eq!(
        classify(&done(Some(1), FAIL), &argv, Some(3)).outcome,
        MutantOutcome::Killed
    );
    assert_eq!(
        classify(&done(Some(0), PASS), &argv, Some(3)).outcome,
        MutantOutcome::Survived
    );
    // Exit 0 but a test reported failing: proves nothing.
    assert_eq!(
        classify(&done(Some(0), FAIL), &argv, Some(3)).outcome,
        MutantOutcome::Error
    );
    // Exit non-zero with nothing failing: a crash, not a catch.
    let crash = classify(&done(Some(1), PASS), &argv, Some(3));
    assert_eq!(crash.outcome, MutantOutcome::Error);
    assert!(crash.evidence.contains("exited with code 1"));
    assert!(
        classify(&done(Some(1), "boom"), &argv, Some(3))
            .evidence
            .contains("didn't say how many tests ran")
    );
    let timed_out = SandboxedRun {
        timed_out: true,
        ..SandboxedRun::default()
    };
    assert_eq!(
        classify(&timed_out, &argv, Some(3)).outcome,
        MutantOutcome::Timeout
    );
}
