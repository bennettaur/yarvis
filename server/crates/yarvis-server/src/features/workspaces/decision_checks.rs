//! A repo's decision checks: yes/no questions about changes to the repo, which
//! `review_workspaces/decision_checks.rs` asks the decision model about a PR.
//! The user writes their own, and can turn on the ones in `builtin_checks.rs`.
//!
//! They are stored in the repo's settings and nowhere else. The model reads
//! them as the user's own instructions, so a PR must not be able to write one.

use globset::{Glob, GlobBuilder, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};

use super::builtin_checks::{BuiltInCheck, built_in_check};

/// Instances of several versions share the database, so the fields from
/// `builtin` on are optional, and a built-in is stored with a copy of its name,
/// question and paths. A version that knows nothing of built-ins asks the copy.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DecisionCheck {
    pub name: String,
    /// "Yes" means the change breaks the rule.
    pub question: String,
    /// Globs from the repo's root. Empty covers every changed file except lockfiles.
    #[serde(default)]
    pub paths: Vec<String>,
    /// The id of the built-in check this is. One this version doesn't know
    /// came from a newer one, and is asked by its copy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub builtin: Option<String>,
    /// The user's own definition, for a built-in that has one to replace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition: Option<String>,
    /// Whether a built-in's `paths` are the user's rather than a copy.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub own_paths: bool,
}

impl DecisionCheck {
    fn shipped(&self) -> Option<&'static BuiltInCheck> {
        self.builtin.as_deref().and_then(built_in_check)
    }

    /// The name, question and paths a run uses. For a built-in these are the
    /// ones this version ships, except where the user wrote their own. The
    /// built-in fields are left out, so two checks are equal when they ask the
    /// same thing.
    pub fn as_asked(&self) -> DecisionCheck {
        let (name, question, paths) = match self.shipped() {
            Some(shipped) => (
                shipped.name.to_string(),
                shipped.question(self.definition.as_deref()),
                if self.own_paths {
                    self.paths.clone()
                } else {
                    shipped.paths.iter().map(|p| p.to_string()).collect()
                },
            ),
            None => (self.name.clone(), self.question.clone(), self.paths.clone()),
        };
        DecisionCheck {
            name,
            question,
            paths,
            ..Default::default()
        }
    }

    /// Makes the built-in fields ready to store. A definition or paths that
    /// match the shipped ones don't count as the user's own, a built-in's name,
    /// question and paths become the ones a run uses now, and an ordinary
    /// check has none of these fields.
    fn with_normalized_built_in_fields(mut self) -> Self {
        let Some(shipped) = self.shipped() else {
            if self.builtin.is_none() {
                self.definition = None;
                self.own_paths = false;
            }
            return self;
        };
        self.definition = self
            .definition
            .map(|own| own.trim().to_string())
            .filter(|own| {
                !own.is_empty() && shipped.definition.as_ref().is_some_and(|d| d.text != own)
            });
        self.own_paths = self.own_paths && self.paths != shipped.paths;
        let copy = self.as_asked();
        DecisionCheck {
            builtin: self.builtin,
            definition: self.definition,
            own_paths: self.own_paths,
            ..copy
        }
    }

    /// Matches the files this check covers; `None` when it covers them all.
    pub fn matcher(&self) -> Result<Option<GlobSet>, String> {
        if self.paths.is_empty() {
            return Ok(None);
        }
        let mut set = GlobSetBuilder::new();
        for path in &self.paths {
            set.add(path_glob(path, false)?);
        }
        set.build().map(Some).map_err(|e| e.to_string())
    }

    /// Whether a pattern covers `path` and spells out its file name, like
    /// `**/Cargo.lock` or `{Cargo.toml,Cargo.lock}`. A wildcard in the name
    /// doesn't count. Case is ignored, as it is in telling what a lockfile is.
    pub fn names_file(&self, path: &str) -> bool {
        let file_name = path.rsplit('/').next().unwrap_or_default();
        self.paths.iter().any(|pattern| {
            let last_part = pattern.rsplit('/').next().unwrap_or_default();
            last_part
                .split(['{', ',', '}'])
                .any(|name| name.eq_ignore_ascii_case(file_name))
                && path_glob(pattern, true).is_ok_and(|glob| glob.compile_matcher().is_match(path))
        })
    }

    /// Whether a pattern matches the submodule at `path`, or names its folder
    /// on the way to the files it covers, like `vendor/*/**`. A pattern for a
    /// kind of file, like `**/*.ts`, names no folder.
    pub fn covers_submodule(&self, path: &str) -> bool {
        self.paths.is_empty()
            || self.paths.iter().any(|pattern| {
                let mut folders = pattern
                    .match_indices('/')
                    .map(|(end, _)| &pattern[..end])
                    .filter(|folder| !folder.ends_with("**"));
                matches(pattern, path) || folders.any(|folder| matches(folder, path))
            })
    }
}

fn matches(pattern: &str, path: &str) -> bool {
    path_glob(pattern, false).is_ok_and(|glob| glob.compile_matcher().is_match(path))
}

fn path_glob(pattern: &str, ignore_case: bool) -> Result<Glob, String> {
    GlobBuilder::new(pattern)
        .case_insensitive(ignore_case)
        .literal_separator(true)
        .build()
        .map_err(|e| format!("\"{pattern}\" isn't a valid path pattern: {}", e.kind()))
}

/// Refuses a built-in this version doesn't know, unless the repo already has
/// it: a newer version stored it, and this one's form sends it back on a save.
pub fn refuse_unknown_built_ins(
    checks: &[DecisionCheck],
    saved: &[DecisionCheck],
) -> Result<(), String> {
    for check in checks {
        if let Some(id) = &check.builtin
            && check.shipped().is_none()
            && !saved.iter().any(|s| s.builtin == check.builtin)
        {
            return Err(format!(
                "decisionChecks: there is no built-in check \"{id}\""
            ));
        }
    }
    Ok(())
}

/// Trims the checks, drops blank paths and brings the built-ins' copies up to
/// date, or says what is wrong with them.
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
            ..check
        }
        .with_normalized_built_in_fields();
        if check.name.is_empty() {
            return Err("decisionChecks: every check needs a name".into());
        }
        if check.question.is_empty() {
            return Err(format!(
                "decisionChecks: \"{}\" needs a question",
                check.name
            ));
        }
        if check.builtin.is_some() && kept.iter().any(|k| k.builtin == check.builtin) {
            return Err(format!(
                "decisionChecks: the built-in check \"{}\" is there twice",
                check.name
            ));
        }
        if let Some(other) = kept.iter().find(|k| k.name == check.name) {
            return Err(if other.builtin.is_some() || check.builtin.is_some() {
                format!(
                    "decisionChecks: \"{}\" is a built-in check's name, so rename your own check",
                    check.name
                )
            } else {
                format!("decisionChecks: two checks are named \"{}\"", check.name)
            });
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
            ..Default::default()
        }
    }

    fn built_in(id: &str) -> DecisionCheck {
        DecisionCheck {
            builtin: Some(id.into()),
            ..Default::default()
        }
    }

    fn normalized(check: DecisionCheck) -> DecisionCheck {
        normalize_decision_checks(vec![check]).unwrap().remove(0)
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

    #[test]
    fn a_pattern_names_a_file_only_by_its_whole_name() {
        let names =
            |pattern| check("Locks", "Any?", &[pattern]).names_file("web/package-lock.json");
        for pattern in [
            "web/package-lock.json",
            "**/package-lock.json",
            "**/{package.json,package-lock.json}",
            "Web/Package-Lock.JSON",
        ] {
            assert!(names(pattern), "{pattern}");
        }
        for pattern in ["**", "web/*.json", "web/package-*", "package-lock.json"] {
            assert!(!names(pattern), "{pattern}");
        }
        assert!(!check("Locks", "Any?", &[]).names_file("web/package-lock.json"));
    }

    #[test]
    fn covers_a_submodule_by_its_path_or_by_files_inside_it() {
        let covers = |paths| check("Lib", "Any?", paths).covers_submodule("vendor/lib");
        for paths in [
            &[][..],
            &["vendor/**"],
            &["vendor/lib"],
            &["vendor/lib/src/*.ts"],
            &["vendor/*/**"],
            &["**/lib/**"],
            &["{vendor/lib,src}/**"],
        ] {
            assert!(covers(paths), "{paths:?}");
        }
        for paths in [
            &["src/**"][..],
            &["vendor/library/**"],
            &["**/*.ts"],
            &["vendor/**/*.ts"],
        ] {
            assert!(!covers(paths), "{paths:?}");
        }
    }

    /// A check as versions without built-ins read it.
    #[derive(Debug, Deserialize)]
    struct OldCheck {
        name: String,
        question: String,
        paths: Vec<String>,
    }

    #[test]
    fn a_version_without_built_ins_reads_a_question_it_can_ask() {
        let own = DecisionCheck {
            definition: Some("Any test that sleeps.".into()),
            ..built_in("low-value-tests")
        };
        for check in [built_in("malicious-intent"), own] {
            let check = normalized(check);
            let old: OldCheck =
                serde_json::from_value(serde_json::to_value(&check).unwrap()).unwrap();
            let asked = check.as_asked();
            assert!(!old.question.is_empty());
            assert_eq!(
                (old.name, old.question, old.paths),
                (asked.name, asked.question, asked.paths)
            );
        }
    }

    #[test]
    fn a_users_own_check_is_stored_without_the_built_ins_fields() {
        let stored = normalized(DecisionCheck {
            definition: Some("Stray".into()),
            own_paths: true,
            ..check("Logs", "Any?", &["src/**"])
        });
        assert_eq!(
            serde_json::to_value(stored).unwrap(),
            serde_json::json!({ "name": "Logs", "question": "Any?", "paths": ["src/**"] })
        );
    }

    #[test]
    fn an_unedited_built_in_is_asked_as_shipped_whatever_its_copy_says() {
        let stored = DecisionCheck {
            builtin: Some("low-value-tests".into()),
            ..check("An older name", "An older question?", &["older/**"])
        };
        let shipped = built_in_check("low-value-tests").unwrap();
        let asked = stored.as_asked();
        assert_eq!(
            asked,
            check(shipped.name, &shipped.question(None), shipped.paths)
        );
        // Saving it again refreshes the copy.
        let saved = normalized(stored);
        assert_eq!(saved.question, asked.question);
        assert_eq!((saved.definition, saved.own_paths), (None, false));
    }

    #[test]
    fn a_built_in_keeps_only_what_the_user_changed() {
        let shipped = built_in_check("low-value-tests").unwrap();
        let edited = normalized(DecisionCheck {
            definition: Some(" Any test that sleeps. ".into()),
            own_paths: true,
            paths: vec![" ./e2e/** ".into()],
            ..built_in("low-value-tests")
        });
        assert_eq!(edited.definition.as_deref(), Some("Any test that sleeps."));
        assert_eq!(edited.as_asked().paths, ["e2e/**"]);
        assert!(
            edited
                .as_asked()
                .question
                .ends_with("Any test that sleeps.")
        );

        for definition in [" ", shipped.definition.as_ref().unwrap().text] {
            let same = normalized(DecisionCheck {
                definition: Some(definition.into()),
                own_paths: true,
                paths: shipped.paths.iter().map(|p| p.to_string()).collect(),
                ..built_in("low-value-tests")
            });
            assert_eq!((same.definition, same.own_paths), (None, false));
        }
        // It has no definition to replace.
        let intent = normalized(DecisionCheck {
            definition: Some("Nothing is harmful.".into()),
            ..built_in("malicious-intent")
        });
        assert_eq!(intent.definition, None);
    }

    #[test]
    fn the_users_own_blank_paths_cover_every_file() {
        let every = normalized(DecisionCheck {
            own_paths: true,
            ..built_in("low-value-tests")
        });
        assert!(every.own_paths && every.as_asked().paths.is_empty());
    }

    #[test]
    fn a_built_in_from_a_newer_version_is_kept_and_asked_by_its_copy() {
        let stored = r#"{"name":"Claims","question":"Any?","builtin":"from-later","definition":"d","ownPaths":true}"#;
        let read: DecisionCheck = serde_json::from_str(stored).unwrap();
        assert_eq!(read.as_asked(), check("Claims", "Any?", &[]));
        assert_eq!(normalized(read.clone()), read);

        let checks = [
            read,
            built_in("malicious-intent"),
            check("Logs", "Any?", &[]),
        ];
        assert_eq!(refuse_unknown_built_ins(&checks, &checks[..1]), Ok(()));
        let error = refuse_unknown_built_ins(&checks, &checks[1..]).unwrap_err();
        assert!(error.contains("\"from-later\""), "{error}");
    }

    #[test]
    fn refuses_a_built_in_twice_or_under_the_name_of_the_users_own_check() {
        let own = || check("Malicious intent", "Any?", &[]);
        let intent = || built_in("malicious-intent");
        for (checks, says) in [
            (vec![intent(), intent()], "there twice"),
            (vec![own(), intent()], "rename your own"),
            (vec![intent(), own()], "rename your own"),
        ] {
            let error = normalize_decision_checks(checks).unwrap_err();
            assert!(error.contains(says), "{error}");
        }
    }
}
