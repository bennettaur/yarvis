//! What a prepared PR's attention item says: a verdict from the checks, the
//! files to read first and how long the review should take.
//!
//! The verdict is a short form of the Decision panel's suggestion, read from
//! the checks alone. CI and bot comments are left out, since they are read from
//! the provider when the panel opens, so the item never says "approve".

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::features::review_workspaces::verification::report::{Report, is_folded};
use crate::features::review_workspaces::verification::{CHECK_SECTIONS, ReportSection};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReviewPrepVerdict {
    ChangesNeeded,
    ReviewDeeper,
    NoProblems,
}

impl ReviewPrepVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ChangesNeeded => "changes-needed",
            Self::ReviewDeeper => "review-deeper",
            Self::NoProblems => "no-problems",
        }
    }

    fn text(self) -> &'static str {
        match self {
            Self::ChangesNeeded => "Changes likely needed",
            Self::ReviewDeeper => "Review deeper first",
            Self::NoProblems => "The checks found no problems",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrepSummary {
    pub verdict: ReviewPrepVerdict,
    /// Why, in Yarvis's words; empty for no-problems.
    pub reasons: Vec<String>,
    pub must_read: Vec<String>,
    /// `None` when the PR couldn't be sized.
    pub review_minutes: Option<u64>,
}

/// A checklist section and whether its result is for the PR's current head.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SectionResult {
    pub section: ReportSection,
    pub current: bool,
    /// The result covers only part of the change.
    pub incomplete: bool,
}

/// The lowest impact band the Decision panel also calls high risk.
const HIGH_IMPACT_BAND: u64 = 4;

pub(crate) fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn list(value: Option<&Value>) -> &[Value] {
    value.and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

fn str_at<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// The same blockers and concerns the Decision panel counts, minus CI and the
/// bots: a high finding or a missing claim means changes; an outlier, a partial
/// claim, a medium finding, a high risk concern, a simpler approach or a check
/// not run on this commit, or that covered only part of it, means a closer look.
/// High risk is noted either way. `asked` is the sections the prep asked for; one it didn't
/// ask for isn't missing.
pub fn summarize_prep(
    report: Option<&Report>,
    items: &[SectionResult],
    size: Option<(usize, u64)>,
    asked: &[ReportSection],
) -> PrepSummary {
    let field = |key: &str| report.and_then(|r| r.get(key));
    let mut blockers = Vec::new();
    let mut concerns = Vec::new();
    let findings: Vec<&Value> = CHECK_SECTIONS
        .iter()
        // Improvements are follow-ups, which never hold a PR.
        .filter(|s| **s != ReportSection::Improvements)
        .flat_map(|s| list(field(s.as_str()).and_then(|v| v.get("findings"))))
        .chain(list(field("claims").and_then(|v| v.get("gaps"))))
        .filter(|f| !is_folded(f))
        .collect();
    let severity = |level: &str| {
        findings
            .iter()
            .filter(|f| str_at(f, "severity") == Some(level))
            .count()
    };
    let (high, medium) = (severity("high"), severity("medium"));
    if high > 0 {
        blockers.push(plural(high, "high finding", "high findings"));
    }
    let claims = list(field("claims").and_then(|v| v.get("items")));
    let claims_in = |states: &[&str]| {
        claims
            .iter()
            .filter(|c| str_at(c, "status").is_some_and(|s| states.contains(&s)))
            .count()
    };
    let unmet = claims_in(&["missing", "contradicted"]);
    if unmet > 0 {
        blockers.push(plural(unmet, "claim not met", "claims not met"));
    }

    let outliers = list(field("changeMap").and_then(|v| v.get("themes")))
        .iter()
        .filter(|t| str_at(t, "cohesion") == Some("outlier"))
        .count();
    if outliers > 0 {
        concerns.push(plural(outliers, "outlier", "outliers"));
    }
    let partial = claims_in(&["partial"]);
    if partial > 0 {
        concerns.push(plural(partial, "claim partly met", "claims partly met"));
    }
    if medium > 0 {
        concerns.push(plural(medium, "medium finding", "medium findings"));
    }
    let risky = list(field("risk").and_then(|v| v.get("concerns")))
        .iter()
        .filter(|c| str_at(c, "severity") == Some("high") && !is_folded(c))
        .count();
    if risky > 0 {
        concerns.push(plural(risky, "high risk concern", "high risk concerns"));
    }
    if matches!(
        field("approach").and_then(|a| str_at(a, "rating")),
        Some("simpler" | "much-simpler")
    ) {
        concerns.push("a simpler approach".to_string());
    }
    let commands_not_run = list(field("repoVerify").and_then(|v| v.get("commands")))
        .iter()
        .filter(|c| matches!(str_at(c, "status"), Some("not-run" | "couldnt-run")))
        .count();
    if commands_not_run > 0 {
        concerns.push(plural(
            commands_not_run,
            "repo verification command that didn't run",
            "repo verification commands that didn't run",
        ));
    }
    let waited_on = |s: ReportSection| asked.contains(&s) && s != ReportSection::Improvements;
    let not_run = items
        .iter()
        .filter(|i| waited_on(i.section) && !i.current)
        .count();
    if not_run > 0 {
        concerns.push(plural(
            not_run,
            "check without a result",
            "checks without a result",
        ));
    }
    let incomplete = items
        .iter()
        .filter(|i| waited_on(i.section) && i.current && i.incomplete)
        .count();
    if incomplete > 0 {
        concerns.push(plural(
            incomplete,
            "check covered only part of the change",
            "checks covered only part of the change",
        ));
    }

    let verdict = if !blockers.is_empty() {
        ReviewPrepVerdict::ChangesNeeded
    } else if !concerns.is_empty() {
        ReviewPrepVerdict::ReviewDeeper
    } else {
        ReviewPrepVerdict::NoProblems
    };
    let mut reasons = blockers;
    reasons.extend(concerns);
    // Said whatever the verdict: how risky a change is isn't a problem with it.
    let risk = field("risk");
    let band = risk
        .and_then(|r| r.pointer("/impact/band"))
        .and_then(Value::as_u64);
    if risk.and_then(|r| str_at(r, "level")) == Some("high")
        || band.is_some_and(|b| b >= HIGH_IMPACT_BAND)
    {
        reasons.push("high risk, worth reading yourself".to_string());
    }
    PrepSummary {
        verdict,
        reasons,
        must_read: list(field("mustRead"))
            .iter()
            .filter_map(|m| str_at(m, "path").map(str::to_string))
            .collect(),
        review_minutes: size.map(|(files, lines)| estimate_review_minutes(files, lines)),
    }
}

/// About 300 changed lines an hour, plus a minute per file to find your way
/// around it, rounded up to 5 minutes. Skimmed files (lockfiles, generated
/// code) and binaries add only the per-file time.
pub fn estimate_review_minutes(files: usize, changed_lines: u64) -> u64 {
    let minutes = changed_lines as f64 / 5.0 + files as f64;
    ((minutes / 5.0).ceil() as u64 * 5).max(5)
}

/// "45 min", "1 h 30 min".
pub fn format_minutes(minutes: u64) -> String {
    if minutes < 60 {
        return format!("{minutes} min");
    }
    let (hours, rest) = (minutes / 60, minutes % 60);
    if rest == 0 {
        format!("{hours} h")
    } else {
        format!("{hours} h {rest} min")
    }
}

/// Most must-read paths the item lists; the report has the rest.
const MAX_MUST_READ_LISTED: usize = 5;

/// The item's body. `name` is `repo#12`; `title` is the PR's, written by its
/// author, which is why the whole thing goes in the body and never the title.
pub fn prep_body(name: &str, title: Option<&str>, summary: &PrepSummary) -> String {
    let mut lines = vec![match title {
        Some(title) => format!("{name}: {title}"),
        None => name.to_string(),
    }];
    let reasons = if summary.reasons.is_empty() {
        String::new()
    } else {
        format!(" ({})", summary.reasons.join(", "))
    };
    lines.push(format!("Verdict: {}{reasons}.", summary.verdict.text()));
    if !summary.must_read.is_empty() {
        let listed = &summary.must_read[..summary.must_read.len().min(MAX_MUST_READ_LISTED)];
        let more = summary.must_read.len() - listed.len();
        let more = if more > 0 {
            format!(", and {more} more")
        } else {
            String::new()
        };
        lines.push(format!("Must read: {}{more}.", listed.join(", ")));
    }
    if let Some(minutes) = summary.review_minutes {
        lines.push(format!(
            "Estimated review time: about {}.",
            format_minutes(minutes)
        ));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::review_workspaces::verification::default_sections;
    use serde_json::json;

    fn finding(severity: &str) -> Value {
        json!({ "title": "t", "detail": "d", "severity": severity })
    }

    fn report(value: Value) -> Report {
        value.as_object().unwrap().clone()
    }

    fn all_current() -> Vec<SectionResult> {
        default_sections()
            .into_iter()
            .map(|section| SectionResult {
                section,
                current: true,
                incomplete: false,
            })
            .collect()
    }

    #[test]
    fn finds_no_problems_when_every_check_ran_and_found_nothing() {
        let r = report(json!({ "summary": "s", "mustRead": [] }));
        assert_eq!(
            summarize_prep(Some(&r), &all_current(), None, &default_sections()),
            PrepSummary {
                verdict: ReviewPrepVerdict::NoProblems,
                reasons: vec![],
                must_read: vec![],
                review_minutes: None,
            }
        );
    }

    #[test]
    fn needs_changes_for_a_high_finding_or_an_unmet_claim_and_lists_concerns_after() {
        let r = report(json!({
            "tests": { "status": "issues", "findings": [finding("high"), finding("medium")] },
            "claims": { "items": [{ "status": "missing" }, { "status": "partial" }], "gaps": [] },
            "risk": { "level": "high" },
        }));
        let summary = summarize_prep(Some(&r), &all_current(), None, &default_sections());
        assert_eq!(summary.verdict, ReviewPrepVerdict::ChangesNeeded);
        assert_eq!(
            summary.reasons,
            [
                "1 high finding",
                "1 claim not met",
                "1 claim partly met",
                "1 medium finding",
                "high risk, worth reading yourself",
            ]
        );
    }

    #[test]
    fn finds_no_problems_in_a_risky_change_with_only_follow_ups_and_still_says_it_is_risky() {
        let r = report(json!({
            "improvements": { "status": "issues", "findings": [finding("high")] },
            "risk": { "level": "high" },
        }));
        let summary = summarize_prep(Some(&r), &all_current(), None, &default_sections());
        assert_eq!(summary.verdict, ReviewPrepVerdict::NoProblems);
        assert_eq!(summary.reasons, ["high risk, worth reading yourself"]);
    }

    #[test]
    fn leaves_out_what_the_second_opinion_folded() {
        let mut folded = finding("medium");
        folded["folded"] = true.into();
        let r = report(json!({ "tests": { "status": "issues", "findings": [folded] } }));
        let summary = summarize_prep(Some(&r), &all_current(), None, &default_sections());
        assert_eq!(summary.verdict, ReviewPrepVerdict::NoProblems);
        assert!(summary.reasons.is_empty());
    }

    #[test]
    fn wants_a_closer_look_at_an_outlier_a_simpler_approach_or_a_check_with_no_result() {
        let r = report(json!({
            "changeMap": { "themes": [{ "cohesion": "outlier" }, { "cohesion": "core" }] },
            "approach": { "rating": "much-simpler" },
        }));
        let mut missing = all_current();
        missing[0].current = false;
        let summary = summarize_prep(Some(&r), &missing, None, &default_sections());
        assert_eq!(summary.verdict, ReviewPrepVerdict::ReviewDeeper);
        assert_eq!(
            summary.reasons,
            [
                "1 outlier",
                "a simpler approach",
                "1 check without a result"
            ]
        );
    }

    #[test]
    fn waits_on_every_check_but_improvements() {
        let with = |section, change: fn(&mut SectionResult)| {
            let mut items = all_current();
            change(items.iter_mut().find(|i| i.section == section).unwrap());
            let r = report(json!({ "summary": "s" }));
            summarize_prep(Some(&r), &items, None, &default_sections())
        };
        let missing: fn(&mut SectionResult) = |i| i.current = false;
        let partial: fn(&mut SectionResult) = |i| i.incomplete = true;
        for change in [missing, partial] {
            assert_eq!(
                with(ReportSection::Improvements, change).verdict,
                ReviewPrepVerdict::NoProblems
            );
            assert_eq!(
                with(ReportSection::Bugs, change).verdict,
                ReviewPrepVerdict::ReviewDeeper
            );
        }
        assert_eq!(
            with(ReportSection::Bugs, partial).reasons,
            ["1 check covered only part of the change"]
        );
    }

    #[test]
    fn doesnt_say_no_problems_when_a_repo_command_didnt_run() {
        let r = report(json!({
            "repoVerify": { "status": "incomplete", "findings": [], "commands": [
                { "status": "passed" }, { "status": "couldnt-run" }, { "status": "not-run" },
            ] },
        }));
        let summary = summarize_prep(Some(&r), &all_current(), None, &default_sections());
        assert_eq!(summary.verdict, ReviewPrepVerdict::ReviewDeeper);
        assert_eq!(
            summary.reasons,
            ["2 repo verification commands that didn't run"]
        );
    }

    #[test]
    fn calls_a_high_impact_band_risky_whatever_its_level() {
        let r = report(json!({ "risk": { "level": "medium", "impact": { "band": 4 } } }));
        let summary = summarize_prep(Some(&r), &all_current(), None, &default_sections());
        assert_eq!(summary.verdict, ReviewPrepVerdict::NoProblems);
        assert_eq!(summary.reasons, ["high risk, worth reading yourself"]);
    }

    #[test]
    fn a_high_risk_concern_needs_a_closer_look_unless_folded() {
        for (folded, verdict) in [
            (false, ReviewPrepVerdict::ReviewDeeper),
            (true, ReviewPrepVerdict::NoProblems),
        ] {
            let mut concern = finding("high");
            if folded {
                concern["folded"] = true.into();
            }
            let r = report(json!({ "risk": { "level": "low", "concerns": [concern] } }));
            let summary = summarize_prep(Some(&r), &all_current(), None, &default_sections());
            assert_eq!(summary.verdict, verdict);
        }
    }

    #[test]
    fn rounds_up_to_five_minutes_with_five_at_least() {
        assert_eq!(estimate_review_minutes(1, 3), 5);
        assert_eq!(estimate_review_minutes(10, 300), 70);
        assert_eq!(format_minutes(45), "45 min");
        assert_eq!(format_minutes(120), "2 h");
        assert_eq!(format_minutes(95), "1 h 35 min");
    }

    #[test]
    fn lists_at_most_five_must_reads_and_counts_the_rest() {
        let body = prep_body(
            "r#1",
            Some("Add retries"),
            &PrepSummary {
                verdict: ReviewPrepVerdict::NoProblems,
                reasons: vec![],
                must_read: ["a", "b", "c", "d", "e", "f", "g"]
                    .map(String::from)
                    .to_vec(),
                review_minutes: Some(25),
            },
        );
        assert_eq!(
            body,
            [
                "r#1: Add retries",
                "Verdict: The checks found no problems.",
                "Must read: a, b, c, d, e, and 2 more.",
                "Estimated review time: about 25 min.",
            ]
            .join("\n")
        );
    }
}
