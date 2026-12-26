//! What a mutation-testing pass found, and the verdict on it. The numbers and
//! the verdict are computed here from what the tests did, never taken from a
//! model.
//!
//! Every string in these types that came from the PR, its tests or a model
//! (paths, code, test output, evidence, findings) is untrusted text. It is
//! stored as given (redacted for credential shapes) and must be shown as plain
//! text: never rendered as HTML or markdown, never fed to a prompt unfenced.

use serde::{Deserialize, Serialize};

/// - `Killed`: the tests exited non-zero with at least one failing test.
/// - `Survived`: they exited zero with no failures, running as many tests as
///   the baseline did.
/// - `Timeout`: they ran past their limit. Scored as killed, as Stryker does:
///   a mutant that hangs the suite has been noticed.
/// - `Error`: the run proved nothing either way (it didn't compile, ran a
///   different number of tests, the mutant was refused, or its tests didn't
///   catch their positive control).
/// - `Uncovered`: no test caught it, run against every proven test command,
///   and the planner found no test that reaches it. Not scored, but reported.
/// - `Equivalent`: the planner judged it to behave like the original. Skipped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MutantOutcome {
    Killed,
    Survived,
    Timeout,
    Error,
    Uncovered,
    Equivalent,
}

impl MutantOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Killed => "killed",
            Self::Survived => "survived",
            Self::Timeout => "timeout",
            Self::Error => "error",
            Self::Uncovered => "uncovered",
            Self::Equivalent => "equivalent",
        }
    }

    pub fn is_kill(self) -> bool {
        matches!(self, Self::Killed | Self::Timeout)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BaselineResult {
    pub id: String,
    pub argv: Vec<String>,
    pub test_files: Vec<String>,
    pub passed: bool,
    pub exit_code: Option<i32>,
    pub duration_ms: u64,
    /// Tests the run reported; `None` when its output didn't say.
    pub test_count: Option<u64>,
    /// Why it can't be used, when it can't.
    pub problem: Option<String>,
    /// Untrusted test output.
    pub excerpt: String,
    /// What this machine lacked, when the command failed for want of a tool,
    /// a dependency or the network.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub missing: Option<String>,
    /// All of the output kept, for a claim's proof to read. Never stored or sent.
    #[serde(skip)]
    pub output: String,
}

/// What a repo verification's command reads of the baseline that ran it.
impl From<&BaselineResult> for super::repo_commands::BaselineRun {
    fn from(baseline: &BaselineResult) -> Self {
        Self {
            exit_code: baseline.exit_code,
            duration_ms: baseline.duration_ms,
            test_count: baseline.test_count,
            problem: baseline.problem.clone(),
            excerpt: baseline.excerpt.clone(),
            missing: baseline.missing.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MutantResult {
    pub id: String,
    pub path: String,
    pub line: u64,
    pub old_text: String,
    pub new_text: String,
    pub description: String,
    pub rationale: String,
    pub test_command_id: Option<String>,
    pub test_files: Vec<String>,
    pub outcome: MutantOutcome,
    pub duration_ms: Option<u64>,
    pub test_count: Option<u64>,
    /// Untrusted: the failing output for a kill, the passing summary for a
    /// survivor, or why it proved nothing.
    pub evidence: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MutationExecution {
    pub baselines: Vec<BaselineResult>,
    /// One per test command: a blatant mutant its tests must kill for its
    /// results to count.
    pub positive_controls: Vec<MutantResult>,
    pub mutants: Vec<MutantResult>,
    /// How many mutants the plan held after the cap, equivalents included.
    pub planned: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MutationVerdict {
    Strong,
    Mixed,
    Weak,
    Inconclusive,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MutationSummary {
    pub killed: usize,
    pub survived: usize,
    pub timeouts: usize,
    pub errors: usize,
    pub uncovered: usize,
    pub equivalent: usize,
    /// Killed, timed out and survived: the mutants that count.
    pub valid: usize,
    /// Of the valid mutants, the share the tests caught; `None` with none.
    pub kill_rate: Option<f64>,
    pub verdict: MutationVerdict,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum FindingSeverity {
    High,
    Medium,
    Low,
}

/// A model's explanation of a survivor. Every text field is untrusted; show
/// it as plain text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MutationFinding {
    pub mutant_id: String,
    pub path: String,
    pub line: u64,
    pub title: String,
    pub detail: String,
    pub severity: FindingSeverity,
    pub suggestion: String,
}

const STRONG_RATE: f64 = 0.9;
const STRONG_MIN_VALID: usize = 5;
const WEAK_RATE: f64 = 0.6;
const MIN_VALID: usize = 3;
/// Past this share of the scored mutants being uncovered, the verdict can be
/// no better than mixed: the tests that exist may be good, but a quarter of
/// the change has none.
const UNCOVERED_CAP_SHARE: f64 = 0.25;

pub fn summarize(execution: &MutationExecution) -> MutationSummary {
    let count = |outcome: MutantOutcome| {
        execution
            .mutants
            .iter()
            .filter(|m| m.outcome == outcome)
            .count()
    };
    let killed = count(MutantOutcome::Killed);
    let timeouts = count(MutantOutcome::Timeout);
    let survived = count(MutantOutcome::Survived);
    let uncovered = count(MutantOutcome::Uncovered);
    let equivalent = count(MutantOutcome::Equivalent);
    let valid = killed + timeouts + survived;
    let kill_rate = (valid > 0).then(|| (killed + timeouts) as f64 / valid as f64);
    let mut notes = Vec::new();

    let controls = &execution.positive_controls;
    let proven = controls.iter().filter(|c| c.outcome.is_kill()).count();
    if controls.is_empty() {
        notes.push(
            "No positive control ran, so it isn't known that the tests exercise this code.".into(),
        );
    }
    for control in controls {
        if !control.outcome.is_kill() {
            notes.push(format!(
                "The positive control for `{}` was not caught ({}): those tests may not be running the copy's code — an editable install or a build output pointing elsewhere, say — so their mutants weren't scored.",
                control.test_command_id.as_deref().unwrap_or("?"),
                control.outcome.as_str(),
            ));
        }
    }
    for baseline in &execution.baselines {
        if !baseline.passed {
            notes.push(format!(
                "`{}` couldn't be used: {}.",
                baseline.argv.join(" "),
                baseline.problem.as_deref().unwrap_or("it failed"),
            ));
        }
    }
    if timeouts > 0 {
        notes.push("Timeouts count as kills, as Stryker scores them.".into());
    }
    if execution.mutants.len() < execution.planned {
        notes.push(format!(
            "Stopped after {} of {} mutants; these are partial results.",
            execution.mutants.len(),
            execution.planned
        ));
    }

    let mut verdict = match kill_rate {
        Some(rate) if proven > 0 && valid >= MIN_VALID => {
            if rate >= STRONG_RATE && valid >= STRONG_MIN_VALID {
                MutationVerdict::Strong
            } else if rate < WEAK_RATE {
                MutationVerdict::Weak
            } else {
                MutationVerdict::Mixed
            }
        }
        _ => {
            if proven > 0 && valid < MIN_VALID {
                notes.push(format!(
                    "Only {valid} mutants gave a result; at least {MIN_VALID} are needed for a verdict."
                ));
            }
            MutationVerdict::Inconclusive
        }
    };
    let scored_planned = execution.planned.saturating_sub(equivalent);
    if verdict == MutationVerdict::Strong
        && scored_planned > 0
        && uncovered as f64 / scored_planned as f64 > UNCOVERED_CAP_SHARE
    {
        verdict = MutationVerdict::Mixed;
        notes.push(format!(
            "{uncovered} of {scored_planned} mutants hit code no test reaches, so the verdict is held at mixed."
        ));
    }

    MutationSummary {
        killed,
        survived,
        timeouts,
        errors: count(MutantOutcome::Error),
        uncovered,
        equivalent,
        valid,
        kill_rate,
        verdict,
        notes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use MutantOutcome::*;

    fn mutant(outcome: MutantOutcome, id: &str) -> MutantResult {
        MutantResult {
            id: id.into(),
            path: "src/a.ts".into(),
            line: 1,
            old_text: "a".into(),
            new_text: "b".into(),
            description: String::new(),
            rationale: String::new(),
            test_command_id: Some("unit".into()),
            test_files: vec![],
            outcome,
            duration_ms: Some(1),
            test_count: Some(3),
            evidence: String::new(),
        }
    }

    fn execution(outcomes: &[MutantOutcome], control: Option<MutantOutcome>) -> MutationExecution {
        MutationExecution {
            baselines: vec![BaselineResult {
                id: "unit".into(),
                argv: vec!["bun".into(), "test".into()],
                test_files: vec![],
                passed: true,
                exit_code: Some(0),
                duration_ms: 10,
                test_count: Some(3),
                problem: None,
                excerpt: String::new(),
                missing: None,
                output: String::new(),
            }],
            positive_controls: control
                .map(|c| vec![mutant(c, "control-unit")])
                .unwrap_or_default(),
            mutants: outcomes
                .iter()
                .enumerate()
                .map(|(i, &o)| mutant(o, &format!("m{i}")))
                .collect(),
            planned: outcomes.len(),
        }
    }

    fn of(outcomes: &[MutantOutcome]) -> MutationSummary {
        summarize(&execution(outcomes, Some(Killed)))
    }

    fn many(n: usize, outcome: MutantOutcome) -> Vec<MutantOutcome> {
        vec![outcome; n]
    }

    fn joined(parts: &[Vec<MutantOutcome>]) -> Vec<MutantOutcome> {
        parts.concat()
    }

    #[test]
    fn is_strong_at_a_90_percent_kill_rate_over_at_least_five_mutants() {
        let s = of(&joined(&[many(9, Killed), vec![Survived]]));
        assert_eq!(
            (s.killed, s.survived, s.valid, s.kill_rate, s.verdict),
            (9, 1, 10, Some(0.9), MutationVerdict::Strong)
        );
    }

    #[test]
    fn is_only_mixed_at_a_perfect_rate_over_fewer_than_five() {
        assert_eq!(of(&many(4, Killed)).verdict, MutationVerdict::Mixed);
    }

    #[test]
    fn is_weak_below_60_percent() {
        let s = of(&joined(&[many(2, Killed), many(2, Survived)]));
        assert_eq!(s.kill_rate, Some(0.5));
        assert_eq!(s.verdict, MutationVerdict::Weak);
    }

    #[test]
    fn is_mixed_in_between() {
        let s = of(&joined(&[many(7, Killed), many(3, Survived)]));
        assert_eq!(s.verdict, MutationVerdict::Mixed);
    }

    #[test]
    fn counts_timeouts_as_kills_and_says_so() {
        let s = of(&joined(&[many(4, Timeout), many(5, Killed)]));
        assert_eq!(
            (s.timeouts, s.killed, s.kill_rate, s.verdict),
            (4, 5, Some(1.0), MutationVerdict::Strong)
        );
        assert!(s.notes.join(" ").contains("Stryker"));
    }

    #[test]
    fn leaves_errors_uncovered_and_equivalent_mutants_out_of_the_score() {
        let s = of(&joined(&[
            many(5, Killed),
            vec![Error, Error, Uncovered, Equivalent, Equivalent],
        ]));
        assert_eq!(
            (
                s.valid,
                s.errors,
                s.uncovered,
                s.equivalent,
                s.kill_rate,
                s.verdict
            ),
            (5, 2, 1, 2, Some(1.0), MutationVerdict::Strong)
        );
    }

    #[test]
    fn is_inconclusive_with_fewer_than_three_valid_mutants() {
        let s = of(&[Killed, Killed, Error, Uncovered]);
        assert_eq!(s.verdict, MutationVerdict::Inconclusive);
        assert!(s.notes.join(" ").contains("at least 3"));
    }

    #[test]
    fn is_inconclusive_when_the_positive_control_survives_or_never_ran() {
        for control in [Some(Survived), Some(Error), None] {
            let s = summarize(&execution(&many(10, Killed), control));
            assert_eq!(s.verdict, MutationVerdict::Inconclusive);
            assert!(s.notes.join(" ").contains("positive control"));
        }
    }

    #[test]
    fn holds_a_strong_result_at_mixed_when_much_of_the_change_has_no_test() {
        let s = of(&joined(&[many(6, Killed), many(3, Uncovered)]));
        assert_eq!(
            (s.kill_rate, s.uncovered, s.verdict),
            (Some(1.0), 3, MutationVerdict::Mixed)
        );
        assert!(
            s.notes
                .join(" ")
                .contains("3 of 9 mutants hit code no test reaches")
        );
        // Below the 25% line it stands.
        let s = of(&joined(&[many(9, Killed), vec![Uncovered]]));
        assert_eq!(s.verdict, MutationVerdict::Strong);
    }

    #[test]
    fn counts_only_a_control_that_was_caught_and_says_which_wasnt() {
        let mut ex = execution(&many(6, Killed), Some(Killed));
        let mut e2e = mutant(Survived, "control-e2e");
        e2e.test_command_id = Some("e2e".into());
        ex.positive_controls.push(e2e);
        let s = summarize(&ex);
        assert_eq!(s.verdict, MutationVerdict::Strong);
        assert!(
            s.notes
                .join(" ")
                .contains("positive control for `e2e` was not caught")
        );
    }

    #[test]
    fn names_a_baseline_that_couldnt_be_used_and_marks_partial_results() {
        let mut ex = execution(&[Killed], Some(Killed));
        ex.planned = 5;
        let mut e2e = ex.baselines[0].clone();
        e2e.id = "e2e".into();
        e2e.argv = vec!["npm".into(), "test".into()];
        e2e.passed = false;
        e2e.problem = Some("it ran no tests".into());
        ex.baselines.push(e2e);
        let notes = summarize(&ex).notes.join(" ");
        assert!(notes.contains("`npm test` couldn't be used: it ran no tests"));
        assert!(notes.contains("Stopped after 1 of 5 mutants"));
    }
}
