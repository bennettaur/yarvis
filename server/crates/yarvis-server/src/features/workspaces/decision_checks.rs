//! A repo's decision checks: yes/no questions the user writes about changes to
//! the repo, which `review_workspaces/decision_checks.rs` asks the decision
//! model about a PR.
//!
//! They are stored in the repo's settings and nowhere else. The model reads
//! them as the user's own instructions, so a PR must not be able to write one.

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DecisionCheck {
    pub name: String,
    /// "Yes" means the change breaks the rule.
    pub question: String,
    /// Globs from the repo's root. Empty covers every changed file.
    #[serde(default)]
    pub paths: Vec<String>,
}

impl DecisionCheck {
    /// Matches the files this check covers; `None` when it covers them all.
    pub fn matcher(&self) -> Result<Option<GlobSet>, String> {
        if self.paths.is_empty() {
            return Ok(None);
        }
        let mut set = GlobSetBuilder::new();
        for path in &self.paths {
            let glob = GlobBuilder::new(path)
                .literal_separator(true)
                .build()
                .map_err(|e| format!("\"{path}\" isn't a valid path pattern: {}", e.kind()))?;
            set.add(glob);
        }
        set.build().map(Some).map_err(|e| e.to_string())
    }
}

/// Trims the checks and drops blank paths, or says what is wrong with them.
pub fn normalize_decision_checks(checks: Vec<DecisionCheck>) -> Result<Vec<DecisionCheck>, String> {
    let mut kept: Vec<DecisionCheck> = Vec::new();
    for check in checks {
        let check = DecisionCheck {
            name: check.name.trim().to_string(),
            question: check.question.trim().to_string(),
            paths: check
                .paths
                .iter()
                .map(|p| p.trim())
                .map(|p| p.strip_prefix("./").unwrap_or(p).trim_start_matches('/'))
                .filter(|p| !p.is_empty())
                .map(str::to_string)
                .collect(),
        };
        if check.name.is_empty() {
            return Err("decisionChecks: every check needs a name".into());
        }
        if check.question.is_empty() {
            return Err(format!(
                "decisionChecks: \"{}\" needs a question",
                check.name
            ));
        }
        if kept.iter().any(|k| k.name == check.name) {
            return Err(format!(
                "decisionChecks: two checks are named \"{}\"",
                check.name
            ));
        }
        check
            .matcher()
            .map_err(|e| format!("decisionChecks: {e}"))?;
        kept.push(check);
    }
    Ok(kept)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(name: &str, question: &str, paths: &[&str]) -> DecisionCheck {
        DecisionCheck {
            name: name.into(),
            question: question.into(),
            paths: paths.iter().map(|p| p.to_string()).collect(),
        }
    }

    #[test]
    fn trims_a_check_and_drops_blank_paths() {
        let saved =
            normalize_decision_checks(vec![check(" Logs ", " Any? ", &[" ./src/** ", " ", "/a"])])
                .unwrap();
        assert_eq!(saved, vec![check("Logs", "Any?", &["src/**", "a"])]);
    }

    // Instances share a database, and one that can't read a repo's row can't list any repo.
    #[test]
    fn reads_a_check_a_newer_version_added_a_field_to() {
        let stored = r#"{"name":"Logs","question":"Any?","paths":[],"later":1}"#;
        let read: DecisionCheck = serde_json::from_str(stored).unwrap();
        assert_eq!(read, check("Logs", "Any?", &[]));
    }

    #[test]
    fn refuses_a_check_that_couldnt_be_asked() {
        for (checks, says) in [
            (vec![check(" ", "Any?", &[])], "needs a name"),
            (vec![check("Logs", " ", &[])], "needs a question"),
            (vec![check("Logs", "Any?", &["src/["])], "\"src/[\""),
            (
                vec![check("Logs", "Any?", &[]), check("Logs ", "Other?", &[])],
                "two checks",
            ),
        ] {
            let error = normalize_decision_checks(checks).unwrap_err();
            assert!(error.contains(says), "{error}");
        }
    }

    #[test]
    fn a_single_star_stays_in_its_folder_and_two_cross_folders() {
        let matcher = |paths| check("Logs", "Any?", paths).matcher().unwrap();
        let one = matcher(&["src/*.ts"]).unwrap();
        assert!(one.is_match("src/a.ts") && !one.is_match("src/lib/a.ts"));
        let two = matcher(&["src/**/*.ts"]).unwrap();
        assert!(two.is_match("src/a.ts") && two.is_match("src/lib/a.ts"));
        assert!(matcher(&[]).is_none());
    }
}
