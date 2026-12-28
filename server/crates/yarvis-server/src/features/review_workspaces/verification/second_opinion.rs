//! The second opinion: a check that judges the other checks' findings and
//! looks for what they missed, on a model or harness of its own. The server
//! gives each finding an id, keeps the verdicts by run, and puts each one back
//! on its finding when the report is shown. A disagreement that quotes a line of the
//! checkout folds a low or medium finding away, still listed with the reason (`mark_disproved` in
//! `report.rs`). It never folds, softens or removes a high, security or
//! malicious-intent one, since the code that argued the model out of it is the
//! PR author's.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::answer::{FindingVerdict, MAX_JUDGED_FINDINGS, Opinion, Place};
use super::report::{CHECK_FAILED_TITLE, JUDGED_KEY, Report, findings_key, same_item};
use super::{CHECK_SECTIONS, ReportSection, model_id, section_run_choice};
use crate::features::agent_runs::service::spotlight;
use crate::features::pr::models::{RunChoice, VerificationModel, VerificationRunConfig};
use crate::features::review_workspaces::checklist::checklist_entry;
use crate::features::workspaces::files::resolve_in_worktree;
use crate::harness::BUILTIN_HARNESS_ID;

/// Where the findings to judge are written, in the run's context folder.
pub const FINDINGS_FILE: &str = "findings.md";

/// Whether the second opinion judges `section`'s findings. The repo's own
/// checks rest on instructions it isn't given, and the checkout's copy of
/// those is the PR author's.
pub fn is_judged(section: ReportSection) -> bool {
    matches!(section, ReportSection::Claims | ReportSection::Risk)
        || (CHECK_SECTIONS.contains(&section)
            && section != ReportSection::SecondOpinion
            && !section.is_repo_section())
}

/// Largest cited file read to check that a line exists.
const MAX_CITED_FILE_BYTES: u64 = 5 * 1024 * 1024;

/// What the checkout has at `path`, when that is a file small enough to read.
pub(crate) fn cited_file(worktree: &Path, path: &str) -> Option<Vec<u8>> {
    let file = resolve_in_worktree(worktree, path).ok()?;
    let readable =
        std::fs::metadata(&file).is_ok_and(|m| m.is_file() && m.len() <= MAX_CITED_FILE_BYTES);
    readable.then(|| std::fs::read(&file).ok()).flatten()
}

/// The harness and model a run used.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RanOn {
    pub harness: String,
    /// A Claude Code alias, or an OpenCode or Pi `provider/model`.
    pub model: String,
}

/// Pi's `:thinking` levels, which set how a model runs and not which one it is.
const THINKING_LEVELS: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];

impl RanOn {
    /// What a run recorded, or `None` for a run from before runs kept their model.
    pub fn from_meta(meta: &Value) -> Option<Self> {
        let field = |key: &str| meta.get(key).and_then(Value::as_str);
        Some(Self {
            harness: field("harness").unwrap_or(BUILTIN_HARNESS_ID).into(),
            model: field("model")?.into(),
        })
    }

    /// A name two runs share when they used the same model, whatever the effort
    /// and whichever harness ran it. Another Claude Code harness may point its
    /// aliases at any model, so its alias only matches its own.
    fn identity(&self) -> String {
        let model = self.model.split('#').next().unwrap_or_default();
        let model = match model.rsplit_once(':') {
            Some((base, level)) if THINKING_LEVELS.contains(&level) => base,
            _ => model,
        };
        if let Some((_, name)) = model.rsplit_once('/') {
            return if name.starts_with("claude-") {
                // Some gateways write a version with dots.
                name.replace('.', "-")
            } else {
                model.to_string()
            };
        }
        match VerificationModel::parse(model) {
            Some(alias) if self.harness == BUILTIN_HARNESS_ID => model_id(alias).into(),
            _ => format!("{} {model}", self.harness),
        }
    }

    pub fn same_model(&self, other: &Self) -> bool {
        self.identity() == other.identity()
    }
}

/// The harness the second opinion runs with: its own, or else the checks'.
pub fn harness_id(settings: &VerificationRunConfig) -> Option<&str> {
    settings
        .second_opinion
        .harness
        .as_deref()
        .or(settings.harness.as_deref())
}

/// The checks that, with these settings, run on the second opinion's model.
pub fn checks_on_the_same_model(settings: &VerificationRunConfig) -> Vec<ReportSection> {
    let ran_on = |section: ReportSection, harness: Option<&str>| {
        let harness = harness.unwrap_or(BUILTIN_HARNESS_ID);
        let tier = section_run_choice(section, settings, RunChoice::default()).model;
        let mapped = settings
            .harness_models
            .get(harness)
            .and_then(|tiers| tiers.get(&tier));
        RanOn {
            harness: harness.into(),
            model: mapped.map_or_else(|| tier.as_str().into(), String::clone),
        }
    };
    let second = ran_on(ReportSection::SecondOpinion, harness_id(settings));
    super::REPORT_SECTIONS
        .into_iter()
        .filter(|s| is_judged(*s))
        .filter(|s| ran_on(*s, settings.harness.as_deref()).same_model(&second))
        .collect()
}

/// The run behind one judged section.
#[derive(Debug, Clone, PartialEq)]
pub struct JudgedRun {
    pub run_id: String,
    pub ran_on: Option<RanOn>,
}

/// A finding from the first pass, under the id the agent answers with.
#[derive(Debug, Clone, PartialEq)]
struct JudgedFinding {
    id: String,
    section: ReportSection,
    item: Value,
    /// The other checks' reports of the same problem.
    copies: Vec<(ReportSection, Value)>,
}

/// The first pass's results at one commit.
#[derive(Debug, Clone, PartialEq)]
pub struct FirstPass {
    runs: BTreeMap<ReportSection, JudgedRun>,
    findings: Vec<JudgedFinding>,
}

fn items(report: &Report, section: ReportSection) -> &[Value] {
    report
        .get(section.as_str())
        .and_then(|s| s.get(findings_key(section)?))
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

impl FirstPass {
    /// `report` is the judged sections' report with duplicates already merged, and
    /// `answers` the same sections as each check answered.
    pub fn new(
        report: &Report,
        answers: &Report,
        runs: BTreeMap<ReportSection, JudgedRun>,
    ) -> Self {
        let copies = |section: ReportSection, item: &Value| {
            let others = runs.keys().filter(|other| **other != section);
            others
                .flat_map(|other| items(answers, *other).iter().map(|copy| (*other, copy)))
                .filter(|(_, copy)| same_item(item, copy))
                .map(|(other, copy)| (other, copy.clone()))
                .collect()
        };
        let findings = runs
            .keys()
            .flat_map(|section| items(report, *section).iter().map(|item| (*section, item)))
            // Yarvis's own note that a check failed isn't a claim about the code.
            .filter(|(_, item)| item["title"] != CHECK_FAILED_TITLE)
            .take(MAX_JUDGED_FINDINGS)
            .enumerate()
            .map(|(i, (section, item))| JudgedFinding {
                id: format!("F{}", i + 1),
                section,
                copies: copies(section, item),
                item: item.clone(),
            })
            .collect();
        Self { runs, findings }
    }

    /// The runs whose findings it judges.
    pub fn run_ids(&self) -> Vec<&str> {
        self.runs.values().map(|run| run.run_id.as_str()).collect()
    }

    /// `findings.md`: each finding as one JSON object a line, so a finding's
    /// text can't pass for another finding. Fenced, since a check's words come
    /// from code the PR's author wrote.
    pub fn findings_file(&self) -> String {
        let checks: Vec<&str> = self
            .runs
            .keys()
            .map(|s| checklist_entry(*s).label)
            .collect();
        let intro = format!(
            "# Findings to judge\n\nFirst-pass checks that answered: {}.\nFindings: {}.",
            checks.join(", "),
            self.findings.len()
        );
        if self.findings.is_empty() {
            return format!("{intro}\n");
        }
        let lines: Vec<String> = self
            .findings
            .iter()
            .map(|f| {
                let mut line = json!({
                    "id": f.id,
                    "check": checklist_entry(f.section).label,
                });
                for key in ["severity", "path", "line", "title", "detail"] {
                    if let Some(value) = f.item.get(key).filter(|v| !v.is_null()) {
                        line[key] = value.clone();
                    }
                }
                if !f.copies.is_empty() {
                    let copy = |(section, copy): &(ReportSection, Value)| {
                        json!({
                            "check": checklist_entry(*section).label,
                            "title": copy["title"],
                            "detail": copy["detail"],
                        })
                    };
                    line["alsoReported"] = f.copies.iter().map(copy).collect();
                }
                line.to_string()
            })
            .collect();
        format!("{intro}\n\n{}\n", spotlight("findings", &lines.join("\n")))
    }

    /// Replaces the answer's ids with the findings they stand for, and records
    /// what it ran on. A verdict on an id the run wasn't given, or a second one
    /// on the same id, is dropped. `proof` finds the line a verdict quotes. A
    /// disagreement it finds none for is only the agent's word, so it counts as unsure.
    pub fn resolve(
        &self,
        check: &mut Map<String, Value>,
        ran_on: &RanOn,
        proof: impl Fn(&Value) -> Option<(Place, String)>,
    ) {
        let answered: Vec<FindingVerdict> = check
            .remove("verdicts")
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        let verdicts: Vec<Value> = self
            .findings
            .iter()
            .filter_map(|finding| {
                let verdict = answered.iter().find(|v| v.id == finding.id)?;
                let run = self.runs.get(&finding.section)?;
                let place = |key: &str| finding.item.get(key).cloned().unwrap_or_default();
                let mut shown = json!({
                    "verdict": verdict.verdict,
                    "reason": verdict.reason,
                    "path": verdict.path,
                    "line": verdict.line,
                });
                if verdict.verdict == Opinion::Disagree {
                    let cited = json!({
                        "path": verdict.path, "line": verdict.line, "quote": verdict.quote,
                    });
                    match proof(&cited) {
                        Some((place, quote)) => {
                            shown["path"] = place.path.into();
                            shown["line"] = place.line.into();
                            shown["quote"] = quote.into();
                        }
                        None => shown["verdict"] = json!(Opinion::Unsure),
                    }
                }
                shown["target"] = json!({
                    "runId": run.run_id,
                    "section": finding.section,
                    "title": place("title"),
                    "path": place("path"),
                    "line": place("line"),
                });
                Some(shown)
            })
            .collect();
        let same_model: Vec<ReportSection> = self
            .runs
            .iter()
            .filter(|(_, run)| run.ran_on.as_ref().is_some_and(|r| r.same_model(ran_on)))
            .map(|(section, _)| *section)
            .collect();
        check.insert(
            "unjudged".into(),
            json!(self.findings.len() - verdicts.len()),
        );
        check.insert("verdicts".into(), Value::Array(verdicts));
        let judged: Map<String, Value> = self
            .runs
            .iter()
            .map(|(section, run)| (section.as_str().into(), json!(run.run_id)))
            .collect();
        check.insert("judgedRuns".into(), Value::Object(judged));
        check.insert("ranOn".into(), json!(ran_on));
        check.insert("sameModelSections".into(), json!(same_model));
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Target {
    run_id: String,
    section: ReportSection,
    title: Value,
    path: Value,
    line: Value,
}

/// How many findings on show have each verdict. `outdated` counts verdicts
/// about a check that has run again since, which are shown nowhere.
#[derive(Default, Serialize)]
struct Tally {
    agree: usize,
    disagree: usize,
    unsure: usize,
    outdated: usize,
}

/// Puts each of the second opinion's verdicts on the finding it judged, when
/// that finding is still the one shown: `run_of` names the run behind a
/// section's answer. The verdict list itself gives way to a tally.
pub fn attach_opinions<'a>(report: &mut Report, run_of: impl Fn(ReportSection) -> Option<&'a str>) {
    let second_key = ReportSection::SecondOpinion.as_str();
    let Some(second) = report.get_mut(second_key).and_then(Value::as_object_mut) else {
        return;
    };
    let Some(Value::Array(verdicts)) = second.remove("verdicts") else {
        return;
    };
    // Its results from before it kept them name none, so nothing it judged then folds.
    let judged_runs = second.remove("judgedRuns").unwrap_or_default();
    let same_model = second
        .get("sameModelSections")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for section in CHECK_SECTIONS
        .into_iter()
        .chain([ReportSection::Claims, ReportSection::Risk])
        .filter(|s| run_of(*s).is_some_and(|run| judged_runs[s.as_str()] == run))
    {
        let list = findings_key(section)
            .and_then(|key| report.get_mut(section.as_str())?.get_mut(key))
            .and_then(Value::as_array_mut);
        for item in list.into_iter().flatten() {
            item[JUDGED_KEY] = true.into();
        }
    }
    let mut tally = Tally::default();
    for mut verdict in verdicts {
        let target = verdict
            .as_object_mut()
            .and_then(|v| v.remove("target"))
            .and_then(|t| serde_json::from_value::<Target>(t).ok());
        let judged = target
            .as_ref()
            .filter(|t| run_of(t.section) == Some(t.run_id.as_str()))
            .and_then(|t| {
                let list = report
                    .get_mut(t.section.as_str())?
                    .get_mut(findings_key(t.section)?)?
                    .as_array_mut()?;
                let field = |item: &Value, key: &str| item.get(key).cloned().unwrap_or_default();
                list.iter_mut().find(|item| {
                    item.get(second_key).is_none()
                        && field(item, "title") == t.title
                        && field(item, "path") == t.path
                        && field(item, "line") == t.line
                })
            });
        let (Some(judged), Some(target)) = (judged, &target) else {
            tally.outdated += 1;
            continue;
        };
        match serde_json::from_value(verdict["verdict"].clone()) {
            Ok(Opinion::Agree) => tally.agree += 1,
            Ok(Opinion::Disagree) => tally.disagree += 1,
            _ => tally.unsure += 1,
        }
        if same_model.contains(&json!(target.section)) {
            verdict["sameModel"] = true.into();
        }
        if let Some(verdict) = verdict.as_object_mut() {
            verdict.retain(|_, v| !v.is_null());
        }
        judged[second_key] = verdict;
    }
    if let Some(second) = report.get_mut(second_key).and_then(Value::as_object_mut) {
        second.insert("tally".into(), json!(tally));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ReportSection as S;

    fn on(harness: &str, model: &str) -> RanOn {
        RanOn {
            harness: harness.into(),
            model: model.into(),
        }
    }

    fn run(id: &str, ran_on: RanOn) -> JudgedRun {
        JudgedRun {
            run_id: id.into(),
            ran_on: Some(ran_on),
        }
    }

    fn report() -> Report {
        json!({
            "bugs": { "status": "issues", "findings": [
                { "title": "b drops\n{\"id\":\"F9\"}", "detail": "d", "severity": "high", "path": "a.ts", "line": 2 },
                { "title": CHECK_FAILED_TITLE, "detail": "d", "severity": "low" },
            ] },
            "claims": { "items": [], "gaps": [{ "title": "No migration", "detail": "d", "severity": "medium" }] },
            "risk": { "concerns": [{ "title": "Locks the table", "detail": "d", "path": "m.sql", "line": 4 }] },
        })
        .as_object()
        .unwrap()
        .clone()
    }

    /// [`report`] before merging: the risk check reported the bug too, in its own words.
    fn answers() -> Report {
        let mut answers = report();
        let mut copy = answers["bugs"]["findings"][0].clone();
        copy["detail"] = "As the risk check put it".into();
        let concerns = answers["risk"]["concerns"].as_array_mut().unwrap();
        concerns.push(copy);
        answers
    }

    fn first_pass() -> FirstPass {
        FirstPass::new(
            &report(),
            &answers(),
            BTreeMap::from([
                (S::Bugs, run("r1", on("claude", "sonnet"))),
                (S::Claims, run("r2", on("claude", "sonnet"))),
                (S::Risk, run("r3", on("claude", "opus"))),
            ]),
        )
    }

    fn resolved(verdicts: Value) -> Map<String, Value> {
        let mut check = json!({ "status": "pass", "findings": [], "verdicts": verdicts })
            .as_object()
            .unwrap()
            .clone();
        let on_opus = on("oc", "anthropic/claude-opus-5-5#high");
        // As if the line had moved down by one.
        first_pass().resolve(&mut check, &on_opus, |cited| {
            let line = cited["line"].as_u64()? + 1;
            let path = "m.sql".to_string();
            (cited["quote"] == "LOCK").then(|| (Place { path, line }, "LOCK t;".into()))
        });
        check
    }

    fn shown(verdicts: Value, bugs_run: &'static str) -> Report {
        let mut shown = report();
        shown.insert("secondOpinion".into(), Value::Object(resolved(verdicts)));
        attach_opinions(&mut shown, |s| match s {
            S::Bugs => Some(bugs_run),
            S::Claims => Some("r2"),
            S::Risk => Some("r3"),
            _ => None,
        });
        shown
    }

    #[test]
    fn the_same_model_is_recognised_across_harnesses_and_efforts() {
        let opus = on("claude", "opus");
        for same in [
            on("oc", "anthropic/claude-opus-5-5#high"),
            on("pi", "anthropic/claude-opus-5-5:high"),
            on("oc", "openrouter/anthropic/claude-opus-5.5"),
        ] {
            assert!(opus.same_model(&same), "{same:?}");
        }
        assert!(on("oc", "openai/gpt-6#low").same_model(&on("pi", "openai/gpt-6:high")));
        for other in [
            on("claude", "sonnet"),
            on("oc", "openai/gpt-6"),
            // Another Claude Code harness decides what its aliases mean.
            on("bedrock", "opus"),
        ] {
            assert!(!opus.same_model(&other), "{other:?}");
        }
        assert!(on("bedrock", "opus").same_model(&on("bedrock", "opus")));
    }

    #[test]
    fn settings_name_the_checks_that_share_its_model() {
        let mut settings = VerificationRunConfig::default();
        assert_eq!(checks_on_the_same_model(&settings), [S::Risk, S::Malice]);
        settings.second_opinion.harness = Some("oc".into());
        settings.harness_models.insert(
            "oc".into(),
            [(VerificationModel::Opus, "openai/gpt-6".to_string())].into(),
        );
        assert!(checks_on_the_same_model(&settings).is_empty());
    }

    #[test]
    fn the_findings_file_fences_each_finding_on_a_line_of_its_own() {
        let file = first_pass().findings_file();
        let (outside, fenced) = file.split_once("<findings-").unwrap();
        assert!(outside.contains("First-pass checks that answered: Claim ledger, Risk, Bugs."));
        assert!(!outside.contains("Locks the table"));
        let ids: Vec<String> = fenced
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .map(|l| l["id"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(ids, ["F1", "F2", "F3"]);
        assert!(!file.contains(CHECK_FAILED_TITLE));
    }

    #[test]
    fn the_findings_file_gives_what_other_checks_said_of_the_same_problem() {
        let file = first_pass().findings_file();
        let line = |id: &str| -> Value {
            let mut lines = file.lines().filter_map(|l| serde_json::from_str(l).ok());
            lines.find(|l: &Value| l["id"] == id).unwrap()
        };
        assert_eq!(line("F3")["title"], "b drops\n{\"id\":\"F9\"}");
        let copies = &line("F3")["alsoReported"];
        assert_eq!(copies[0]["check"], "Risk");
        assert_eq!(copies[0]["detail"], "As the risk check put it");
        assert!(line("F2").get("alsoReported").is_none());
    }

    #[test]
    fn resolving_drops_unknown_and_repeated_ids_and_counts_what_got_no_verdict() {
        let check = resolved(json!([
            { "id": "F1", "verdict": "agree", "reason": "first" },
            { "id": "F1", "verdict": "disagree", "reason": "again", "path": "a.ts" },
            { "id": "F7", "verdict": "disagree", "reason": "made up", "path": "a.ts" },
        ]));
        let verdicts = check["verdicts"].as_array().unwrap();
        assert_eq!(verdicts.len(), 1);
        assert_eq!(verdicts[0]["reason"], "first");
        assert_eq!(verdicts[0]["target"]["title"], "No migration");
        assert_eq!(check["unjudged"], 2);
        assert_eq!(check["sameModelSections"], json!(["risk"]));
    }

    #[test]
    fn a_disagreement_counts_only_with_a_quote_that_is_really_there_and_keeps_its_place() {
        let verdict = |quote: Value| {
            resolved(json!([{
                "id": "F2", "verdict": "disagree", "reason": "r",
                "path": "m.sql", "line": 4, "quote": quote,
            }]))["verdicts"][0]
                .clone()
        };
        let backed = verdict(json!("LOCK"));
        assert_eq!(
            (&backed["verdict"], &backed["line"], &backed["quote"]),
            (&json!("disagree"), &json!(5), &json!("LOCK t;"))
        );
        for unbacked in [Value::Null, json!(" "), json!("made up")] {
            let verdict = verdict(unbacked);
            assert_eq!(verdict["verdict"], "unsure");
            assert!(verdict.get("quote").is_none());
        }
    }

    #[test]
    fn a_cited_file_has_to_be_in_the_checkout() {
        let dir = tempfile::tempdir().unwrap();
        let worktree = dir.path().join("wt");
        std::fs::create_dir(&worktree).unwrap();
        std::fs::write(worktree.join("a.ts"), "one\n").unwrap();
        std::fs::write(dir.path().join("out.ts"), "one\n").unwrap();
        std::os::unix::fs::symlink(dir.path().join("out.ts"), worktree.join("link.ts")).unwrap();
        assert!(cited_file(&worktree, "a.ts").is_some());
        for path in ["gone.ts", "../out.ts", "link.ts"] {
            assert!(cited_file(&worktree, path).is_none(), "{path}");
        }
    }

    #[test]
    fn a_verdict_shows_on_its_finding_and_changes_nothing_else_about_it() {
        let verdicts = json!([
            { "id": "F2", "verdict": "disagree", "reason": "the lock is brief", "path": "m.sql", "line": 1, "quote": "LOCK" },
            { "id": "F3", "verdict": "agree", "reason": "yes" },
        ]);
        let report = shown(verdicts, "r1");
        assert_eq!(
            report["risk"]["concerns"][0]["secondOpinion"],
            json!({ "verdict": "disagree", "reason": "the lock is brief", "path": "m.sql", "line": 2, "quote": "LOCK t;", "sameModel": true })
        );
        let bug = &report["bugs"]["findings"][0];
        assert_eq!(bug["severity"], "high");
        assert_eq!(
            bug["secondOpinion"],
            json!({ "verdict": "agree", "reason": "yes" })
        );
        assert!(report["claims"]["gaps"][0].get("secondOpinion").is_none());
        let second = &report["secondOpinion"];
        assert_eq!(
            second["tally"],
            json!({ "agree": 1, "disagree": 1, "unsure": 0, "outdated": 0 })
        );
        assert!(second.get("verdicts").is_none());
        assert!(second.get("judgedRuns").is_none());
    }

    #[test]
    fn marks_only_the_items_of_the_runs_it_judged() {
        let report = shown(json!([]), "r9");
        assert!(report["bugs"]["findings"][0].get(JUDGED_KEY).is_none());
        assert_eq!(report["risk"]["concerns"][0][JUDGED_KEY], true);
        assert_eq!(report["claims"]["gaps"][0][JUDGED_KEY], true);
    }

    #[test]
    fn a_verdict_on_a_check_that_has_run_again_is_counted_and_not_shown() {
        let verdicts = json!([{ "id": "F3", "verdict": "agree", "reason": "yes" }]);
        let report = shown(verdicts, "r9");
        assert!(report["bugs"]["findings"][0].get("secondOpinion").is_none());
        assert_eq!(report["secondOpinion"]["tally"]["outdated"], 1);
        assert_eq!(report["secondOpinion"]["tally"]["agree"], 0);
    }
}
