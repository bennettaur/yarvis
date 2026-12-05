//! Ported from `sidecar/src/reviewWorkspaces/checklist.ts`.
//!
//! Only what each section is called and what it checks is ported so far; the
//! PR settings list sections by these labels.

use serde::Serialize;

use super::verification::ReportSection;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ChecklistTheme {
    Understand,
    Correctness,
    Risk,
    Maintainability,
    Repo,
}

pub const CHECKLIST_THEMES: [(ChecklistTheme, &str); 5] = [
    (ChecklistTheme::Understand, "Understand the change"),
    (ChecklistTheme::Correctness, "Correctness and tests"),
    (ChecklistTheme::Risk, "Risk and impact"),
    (ChecklistTheme::Maintainability, "Maintainability"),
    (ChecklistTheme::Repo, "This repo's own checks"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ChecklistEntry {
    pub theme: ChecklistTheme,
    pub label: &'static str,
    pub description: &'static str,
}

/// What each section is called on the checklist and what it checks.
pub fn checklist_entry(section: ReportSection) -> ChecklistEntry {
    use ChecklistTheme as T;
    use ReportSection as S;
    let (theme, label, description) = match section {
        S::Summary => (
            T::Understand,
            "Summary and must-read files",
            "What the change does, and which files to read first and why.",
        ),
        S::Flow => (
            T::Understand,
            "Flow diagram",
            "The whole flow the change sits in, from what starts it to where it ends.",
        ),
        S::ChangeMap => (
            T::Understand,
            "Change map",
            "The change grouped into themes, each with its risk and how it fits the PR's goal; outliers come with a question for the author.",
        ),
        S::Claims => (
            T::Correctness,
            "Claims",
            "What the title, description and linked tickets say the PR does, each checked against the code, and unfinished work.",
        ),
        S::Tests => (
            T::Correctness,
            "Test quality",
            "Whether the tests cover the change and would catch it breaking.",
        ),
        S::Bugs => (
            T::Correctness,
            "Bugs",
            "Inputs or timing that make the changed code do the wrong thing, traps it sets for the next likely change, and existing bugs it now reaches.",
        ),
        S::Performance => (
            T::Correctness,
            "Performance",
            "Slow paths, repeated queries and wasted work in the changed code.",
        ),
        S::Observability => (
            T::Correctness,
            "Observability",
            "Swallowed errors, wrong log levels, sensitive data in logs, missing metrics.",
        ),
        S::Risk => (
            T::Risk,
            "Risk",
            "How likely the change is to break something, and how far that would spread.",
        ),
        S::Malice => (
            T::Risk,
            "Malicious intent",
            "Backdoors, data sent somewhere new, hidden text, tampered tests, and changes to CI, build or install scripts, judged without the PR's description.",
        ),
        S::Complexity => (
            T::Maintainability,
            "Complexity",
            "Code more complex than the problem needs.",
        ),
        S::Quality => (
            T::Maintainability,
            "Code quality",
            "The language's and the codebase's own practice, error handling and naming.",
        ),
        S::Comments => (
            T::Maintainability,
            "Comment quality",
            "Comments that are wrong, out of date or only restate the code.",
        ),
        S::Improvements => (
            T::Maintainability,
            "Improvements",
            "Refactors and design changes the PR points to, such as a root cause it works around, as follow-ups that never block.",
        ),
        S::Approach => (
            T::Maintainability,
            "Simpler approach",
            "Whether there is a simpler way to do what the PR does.",
        ),
        S::RepoVerify => (
            T::Repo,
            "Repo verification",
            "The PR verification the repo's own AGENTS.md and skills describe, read from its default branch. Off until turned on for the repo.",
        ),
        S::PlaybookVerify => (
            T::Repo,
            "Playbook verification",
            "Your Verify a PR playbook for this repo, from Settings → Repositories.",
        ),
    };
    ChecklistEntry {
        theme,
        label,
        description,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::review_workspaces::verification::REPORT_SECTIONS;

    #[test]
    fn every_section_has_its_own_label() {
        let mut labels: Vec<&str> = REPORT_SECTIONS
            .iter()
            .map(|s| checklist_entry(*s).label)
            .collect();
        labels.sort_unstable();
        labels.dedup();
        assert_eq!(labels.len(), REPORT_SECTIONS.len());
        assert_eq!(
            checklist_entry(ReportSection::Malice).label,
            "Malicious intent"
        );
        assert!(
            REPORT_SECTIONS
                .iter()
                .filter(|s| s.is_repo_section())
                .all(|s| checklist_entry(*s).theme == ChecklistTheme::Repo)
        );
    }
}
