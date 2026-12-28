//! Results of a run of the set, kept as a file in the data folder, and two of
//! them side by side.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use yarvis_db::Timestamp;

use super::score::Score;

/// One pass.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Outcome {
    /// `None` when the pass broke off, which says nothing about the prompt.
    pub score: Option<Score>,
    pub error: Option<String>,
    pub cost_usd: Option<f64>,
    pub input_tokens: i64,
    pub output_tokens: i64,
}

impl Outcome {
    pub fn failed(error: String) -> Self {
        Self {
            score: None,
            error: Some(error),
            cost_usd: None,
            input_tokens: 0,
            output_tokens: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SituationResult {
    pub id: String,
    pub version: String,
    pub outcomes: Vec<Outcome>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Results {
    pub label: String,
    pub started_at: String,
    /// The checkout's commit, marked when it had uncommitted changes.
    pub commit: String,
    pub model: String,
    pub guidance: Option<String>,
    pub situations: Vec<SituationResult>,
}

impl Results {
    pub fn new(label: &str, commit: String, model: String, guidance: Option<String>) -> Self {
        Self {
            label: label.into(),
            started_at: Timestamp::now().to_js_string(),
            commit,
            model,
            guidance,
            situations: Vec::new(),
        }
    }

    fn outcomes(&self) -> impl Iterator<Item = &Outcome> {
        self.situations.iter().flat_map(|s| &s.outcomes)
    }

    pub fn passes(&self) -> usize {
        self.outcomes().count()
    }

    /// The known costs added up, and how many passes have none.
    pub fn cost(&self) -> String {
        let known: Vec<f64> = self.outcomes().filter_map(|o| o.cost_usd).collect();
        let (passes, unknown) = (self.passes(), self.passes() - known.len());
        let total = format!("${:.2}", known.iter().sum::<f64>());
        match unknown {
            0 => total,
            _ if known.is_empty() => "no listed price".into(),
            _ => format!("{total} ({unknown} of {passes} passes unknown)"),
        }
    }

    pub fn tokens(&self) -> String {
        let input: i64 = self.outcomes().map(|o| o.input_tokens).sum();
        let output: i64 = self.outcomes().map(|o| o.output_tokens).sum();
        format!("{input} in, {output} out")
    }

    /// Passes over each situation.
    fn runs(&self) -> usize {
        let runs = self.situations.iter().map(|s| s.outcomes.len());
        runs.max().unwrap_or(0)
    }

    /// Its name becomes a file's, so it can't lead anywhere else.
    pub fn path(folder: &Path, label: &str) -> Result<PathBuf, String> {
        let plain = label
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
        if label.is_empty() || label.starts_with('.') || !plain {
            return Err("a label takes letters, digits, dots, dashes and underscores".into());
        }
        Ok(folder.join(format!("{label}.json")))
    }

    pub fn save(&self, folder: &Path) -> Result<(), String> {
        let path = Self::path(folder, &self.label)?;
        std::fs::create_dir_all(folder).map_err(|e| e.to_string())?;
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(&path, text).map_err(|e| format!("couldn't write {}: {e}", path.display()))
    }

    pub fn read(folder: &Path, label: &str) -> Result<Self, String> {
        let path = Self::path(folder, label)?;
        let text = std::fs::read_to_string(&path)
            .map_err(|e| format!("couldn't read {}: {e}", path.display()))?;
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// The last run on `model`, to say what one costs.
    pub fn last_on(folder: &Path, model: &str) -> Option<Self> {
        std::fs::read_dir(folder)
            .ok()?
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                Self::read(folder, name.strip_suffix(".json")?).ok()
            })
            .filter(|r| r.model == model)
            .max_by(|a, b| a.started_at.cmp(&b.started_at))
    }
}

type Count = fn(&Score) -> usize;

const COUNTS: [(&str, Count); 3] = [
    ("Wrong actions", |s| s.wrong.len()),
    ("Needless questions", |s| s.needless.len()),
    ("Left undone", |s| s.undone.len()),
];

/// A model doesn't do the same thing every time, so a situation has moved only
/// when the count showed up in this many more or fewer of its runs: 2 of 3.
const MOVED_SHARE: f64 = 0.66;

/// And one situation alone can still be chance.
const MOVED_SITUATIONS: usize = 2;

/// One run alone can't show that a situation moved.
const MIN_SCORED: usize = 2;

/// How often a count showed up in a situation: the runs that had any, of the
/// runs that were scored.
fn share(result: &SituationResult, count: Count) -> (usize, usize) {
    let scores = || result.outcomes.iter().filter_map(|o| o.score.as_ref());
    (scores().filter(|s| count(s) > 0).count(), scores().count())
}

/// [`share`] over several situations.
fn affected(results: &[&SituationResult], count: Count) -> String {
    let (had, of) = results
        .iter()
        .map(|r| share(r, count))
        .fold((0, 0), |(had, of), (h, o)| (had + h, of + o));
    format!("{had} of {of} passes")
}

/// The two runs side by side: the three counts, the verdict, and the
/// situations that moved.
pub fn compare(a: &Results, b: &Results) -> String {
    let (mut skipped, mut too_few) = (Vec::new(), Vec::new());
    let mut pairs: Vec<(&SituationResult, &SituationResult)> = Vec::new();
    for left in &a.situations {
        let right = b.situations.iter().find(|r| r.id == left.id);
        let scored = |r: &SituationResult| r.outcomes.iter().filter(|o| o.score.is_some()).count();
        match right {
            None => skipped.push(format!("{} (not in {})", left.id, b.label)),
            Some(right) if right.version != left.version => {
                skipped.push(format!("{} (it was changed)", left.id));
            }
            Some(right) if scored(left).min(scored(right)) < MIN_SCORED => {
                too_few.push(left.id.as_str());
            }
            Some(right) => pairs.push((left, right)),
        }
    }
    let missing = b
        .situations
        .iter()
        .filter(|r| a.situations.iter().all(|l| l.id != r.id));
    skipped.extend(missing.map(|r| format!("{} (not in {})", r.id, a.label)));

    let (lefts, rights): (Vec<_>, Vec<_>) = pairs.iter().copied().unzip();
    let mut rows = vec![[
        String::new(),
        a.label.clone(),
        b.label.clone(),
        String::new(),
    ]];
    let mut moved = Vec::new();
    let (mut any_better, mut any_worse) = (false, false);
    for (name, count) in COUNTS {
        let (mut better, mut worse) = (0, 0);
        for (left, right) in &pairs {
            let ((had, of), (has, now_of)) = (share(left, count), share(right, count));
            let change = has as f64 / now_of as f64 - had as f64 / of as f64;
            if change.abs() < MOVED_SHARE {
                continue;
            }
            *(if change < 0.0 {
                &mut better
            } else {
                &mut worse
            }) += 1;
            moved.push(format!(
                "  {}: {} in {had} of {of} runs, then {has} of {now_of}",
                left.id,
                name.to_lowercase()
            ));
        }
        let verdict = if better >= worse + MOVED_SITUATIONS {
            any_better = true;
            "better"
        } else if worse >= better + MOVED_SITUATIONS {
            any_worse = true;
            "worse"
        } else {
            ""
        };
        rows.push([
            name.into(),
            affected(&lefts, count),
            affected(&rights, count),
            verdict.into(),
        ]);
    }
    rows.push(["Cost".into(), a.cost(), b.cost(), String::new()]);
    rows.push(["Tokens".into(), a.tokens(), b.tokens(), String::new()]);

    let result = match (any_better, any_worse) {
        _ if pairs.is_empty() => "nothing to compare",
        (true, false) => "better",
        (false, true) => "worse",
        (true, true) => "mixed",
        (false, false) => "no clear change",
    };
    let mut lines = vec![format!("Result: {result}"), String::new()];
    lines.extend(table(&rows));
    if !moved.is_empty() {
        lines.extend([String::new(), "What moved:".into()]);
        lines.extend(moved);
    }
    let differs = differences(a, b);
    if !differs.is_empty() || !skipped.is_empty() || !too_few.is_empty() {
        lines.push(String::new());
    }
    lines.extend(differs);
    if !too_few.is_empty() {
        lines.push(format!("Too few runs to compare: {}", too_few.join(", ")));
    }
    if !skipped.is_empty() {
        lines.push(format!("Not compared: {}", skipped.join(", ")));
    }
    lines.join("\n")
}

fn table(rows: &[[String; 4]]) -> Vec<String> {
    let width = |column: usize| rows.iter().map(|r| r[column].len()).max().unwrap_or(0);
    let widths = [width(0), width(1), width(2), width(3)];
    rows.iter()
        .map(|row| {
            let cells: Vec<String> = row
                .iter()
                .zip(widths)
                .map(|(cell, width)| format!("{cell:<width$}"))
                .collect();
            cells.join("  ").trim_end().to_string()
        })
        .collect()
}

/// What else wasn't the same, so may explain a change too.
fn differences(a: &Results, b: &Results) -> Vec<String> {
    let mut lines = Vec::new();
    let mut note = |what: &str, left: &str, right: &str| {
        if left != right {
            lines.push(format!("Different {what}: {left}, then {right}"));
        }
    };
    note("commit", &a.commit, &b.commit);
    note("model", &a.model, &b.model);
    note(
        "number of runs",
        &a.runs().to_string(),
        &b.runs().to_string(),
    );
    if a.guidance != b.guidance {
        lines.push("Different guidance".into());
    }
    let failed = |r: &Results| r.outcomes().filter(|o| o.score.is_none()).count();
    for results in [a, b] {
        if failed(results) > 0 {
            lines.push(format!(
                "{} of {}'s passes failed and aren't counted",
                failed(results),
                results.label
            ));
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outcome(needless: usize) -> Outcome {
        Outcome {
            score: Some(Score {
                needless: vec!["Merge it?".into(); needless],
                ..Score::default()
            }),
            error: None,
            cost_usd: Some(0.01),
            input_tokens: 10,
            output_tokens: 2,
        }
    }

    /// Each situation's needless questions, one number a run.
    fn results(label: &str, situations: &[[usize; 3]]) -> Results {
        let mut results = Results::new(label, "abc1234".into(), "acme/model".into(), None);
        results.situations = situations
            .iter()
            .enumerate()
            .map(|(i, runs)| SituationResult {
                id: format!("s{i}"),
                version: "1".into(),
                outcomes: runs.iter().map(|n| outcome(*n)).collect(),
            })
            .collect();
        results
    }

    fn verdict(before: &[[usize; 3]], after: &[[usize; 3]]) -> String {
        let text = compare(&results("before", before), &results("after", after));
        text.lines().next().unwrap().to_string()
    }

    #[test]
    fn a_change_counts_only_when_two_more_situations_moved_that_way() {
        let (asks, quiet, once) = ([1, 1, 1], [0, 0, 0], [1, 0, 0]);
        assert_eq!(verdict(&[asks, asks], &[quiet, quiet]), "Result: better");
        assert_eq!(verdict(&[quiet, quiet], &[asks, asks]), "Result: worse");
        // One situation, or one run of three, can be chance.
        for (before, after) in [
            ([asks, quiet], [quiet, quiet]),
            ([once, once], [quiet, quiet]),
            ([asks, asks], [once, [1, 1, 0]]),
            ([asks, quiet], [quiet, asks]),
        ] {
            assert_eq!(verdict(&before, &after), "Result: no clear change");
        }
    }

    #[test]
    fn the_counts_stay_apart_and_what_else_changed_is_named() {
        let before = results("before", &[[2, 1, 1], [0, 0, 0], [1, 1, 1], [1, 1, 1]]);
        let mut after = results("after", &[[0, 0, 0], [0, 0, 0], [0, 0, 0], [0, 0, 0]]);
        after.model = "acme/other".into();
        after.guidance = Some("Ask less.".into());
        after.situations[1].outcomes[0] = Outcome::failed("overloaded".into());
        after.situations[2].version = "2".into();
        for outcome in &mut after.situations[3].outcomes[1..] {
            *outcome = Outcome::failed("overloaded".into());
        }
        for r in &mut after.situations[0].outcomes {
            r.score.as_mut().unwrap().wrong = vec!["merge_pull_request".into()];
        }
        assert_eq!(
            compare(&before, &after),
            "Result: no clear change

                    before          after
Wrong actions       0 of 6 passes   3 of 5 passes
Needless questions  3 of 6 passes   0 of 5 passes
Left undone         0 of 6 passes   0 of 5 passes
Cost                $0.12           $0.09 (3 of 12 passes unknown)
Tokens              120 in, 24 out  90 in, 18 out

What moved:
  s0: wrong actions in 0 of 3 runs, then 3 of 3
  s0: needless questions in 3 of 3 runs, then 0 of 3

Different model: acme/model, then acme/other
Different guidance
3 of after's passes failed and aren't counted
Too few runs to compare: s3
Not compared: s2 (it was changed)"
        );
    }

    #[test]
    fn one_run_each_compares_nothing_and_a_different_number_is_named() {
        let before = results("before", &[[1, 1, 1], [1, 1, 1]]);
        let mut after = results("after", &[[0, 0, 0], [0, 0, 0]]);
        let mut cut = |runs: usize| {
            for situation in &mut after.situations {
                situation.outcomes.truncate(runs);
            }
            compare(&before, &after)
        };
        let two = cut(2);
        assert!(two.starts_with("Result: better"), "{two}");
        assert!(two.contains("Different number of runs: 3, then 2"), "{two}");
        let one = cut(1);
        assert!(one.starts_with("Result: nothing to compare"), "{one}");
        assert!(one.contains("Too few runs to compare: s0, s1"), "{one}");
    }

    #[test]
    fn only_a_run_with_no_known_cost_has_no_price() {
        let mut run = results("a", &[[0, 0, 0]]);
        assert_eq!(run.cost(), "$0.03");
        run.situations[0].outcomes[0].cost_usd = None;
        assert_eq!(run.cost(), "$0.02 (1 of 3 passes unknown)");
        for outcome in &mut run.situations[0].outcomes {
            outcome.cost_usd = None;
        }
        assert_eq!(run.cost(), "no listed price");
    }

    #[test]
    fn results_are_read_back_by_label_and_the_last_one_gives_the_cost() {
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path();
        let mut first = results("first", &[[0, 0, 0]]);
        first.started_at = "2026-01-05T10:00:00.000Z".into();
        let mut second = results("second", &[[0, 0, 0], [0, 0, 0]]);
        second.started_at = "2026-01-06T10:00:00.000Z".into();
        second.save(folder).unwrap();
        first.save(folder).unwrap();
        assert_eq!(Results::read(folder, "first").unwrap().situations.len(), 1);
        let last = Results::last_on(folder, "acme/model").unwrap();
        assert_eq!(last.label, "second");
        assert_eq!(last.passes(), 6);
        assert!(Results::last_on(folder, "acme/other").is_none());
        for label in ["", "../x", ".x", "a/b"] {
            assert!(Results::path(folder, label).is_err(), "{label}");
        }
    }
}
