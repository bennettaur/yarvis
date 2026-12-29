//! A repo's decision checks: yes/no questions about changes to the repo, which
//! `review_workspaces/decision_checks.rs` asks the decision model about a PR.
//! The user writes their own, and can turn on the ones in `builtin_checks.rs`.
//!
//! They are stored in the repo's settings and nowhere else. The model reads
//! them as the user's own instructions, so a PR must not be able to write one.

use serde::{Deserialize, Serialize};

use super::builtin_checks::{AsksAbout, BuiltInCheck, built_in_check};

/// Instances of several versions share the database, so the fields from
/// `builtin` on are optional, and a built-in is stored with a copy of its name
/// and question. A version that knows nothing of built-ins asks the copy.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DecisionCheck {
    pub name: String,
    /// "Yes" means the change breaks the rule.
    pub question: String,
    /// Always empty. An older Mac app can't read the repo list without it.
    #[serde(skip_deserializing)]
    pub paths: [String; 0],
    /// The id of the built-in check this is. One this version doesn't know
    /// came from a newer one, and is asked by its copy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub builtin: Option<String>,
    /// The user's own definition, for a built-in that has one to replace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition: Option<String>,
}

impl DecisionCheck {
    fn shipped(&self) -> Option<&'static BuiltInCheck> {
        self.builtin.as_deref().and_then(built_in_check)
    }

    pub fn asks_about(&self) -> AsksAbout {
        self.shipped().map(|s| s.asks_about).unwrap_or_default()
    }

    /// The name and question a run uses. For a built-in these are the ones this
    /// version ships, with the user's own definition if there is one. Two of
    /// these are equal when they ask the same thing about the same files, so a
    /// built-in this version knows keeps its id, which decides what it is asked about.
    pub fn as_asked(&self) -> DecisionCheck {
        match self.shipped() {
            Some(shipped) => DecisionCheck {
                name: shipped.name.into(),
                question: shipped.question(self.definition.as_deref()),
                builtin: self.builtin.clone(),
                ..Default::default()
            },
            None => DecisionCheck {
                name: self.name.clone(),
                question: self.question.clone(),
                ..Default::default()
            },
        }
    }

    pub fn judges_lockfiles(&self) -> bool {
        self.shipped().is_some_and(|s| s.judges_lockfiles)
    }

    /// Makes the built-in fields ready to store. A definition that matches the
    /// shipped one doesn't count as the user's own, a built-in's name and
    /// question become the ones a run uses now, and an ordinary check has none
    /// of these fields.
    fn with_normalized_built_in_fields(mut self) -> Self {
        let Some(shipped) = self.shipped() else {
            if self.builtin.is_none() {
                self.definition = None;
            }
            return self;
        };
        self.definition = self
            .definition
            .map(|own| own.trim().to_string())
            .filter(|own| {
                !own.is_empty() && shipped.definition.as_ref().is_some_and(|d| d.text != own)
            });
        DecisionCheck {
            definition: self.definition.clone(),
            ..self.as_asked()
        }
    }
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

/// Trims the checks and brings the built-ins' copies up to date, or says what
/// is wrong with them.
pub fn normalize_decision_checks(checks: Vec<DecisionCheck>) -> Result<Vec<DecisionCheck>, String> {
    let mut kept: Vec<DecisionCheck> = Vec::new();
    for check in checks {
        let check = DecisionCheck {
            name: check.name.trim().to_string(),
            question: check.question.trim().to_string(),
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
        kept.push(check);
    }
    Ok(kept)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(name: &str, question: &str) -> DecisionCheck {
        DecisionCheck {
            name: name.into(),
            question: question.into(),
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
    fn trims_a_check() {
        let saved = normalize_decision_checks(vec![check(" Logs ", " Any? ")]).unwrap();
        assert_eq!(saved, vec![check("Logs", "Any?")]);
    }

    #[test]
    fn a_check_stored_with_path_patterns_loads_without_them() {
        for stored in [
            r#"{"name":"Logs","question":"Any?","paths":["src/**"]}"#,
            r#"{"name":"Logs","question":"Any?"}"#,
        ] {
            let read: DecisionCheck = serde_json::from_str(stored).unwrap();
            assert_eq!(
                serde_json::to_value(normalized(read)).unwrap(),
                serde_json::json!({ "name": "Logs", "question": "Any?", "paths": [] })
            );
        }
    }

    // Instances share a database, and one that can't read a repo's row can't list any repo.
    #[test]
    fn reads_a_check_a_newer_version_added_a_field_to() {
        let stored = r#"{"name":"Logs","question":"Any?","paths":[],"later":1}"#;
        let read: DecisionCheck = serde_json::from_str(stored).unwrap();
        assert_eq!(read, check("Logs", "Any?"));
    }

    #[test]
    fn refuses_a_check_that_couldnt_be_asked() {
        for (checks, says) in [
            (vec![check(" ", "Any?")], "needs a name"),
            (vec![check("Logs", " ")], "needs a question"),
            (
                vec![check("Logs", "Any?"), check("Logs ", "Other?")],
                "two checks",
            ),
        ] {
            let error = normalize_decision_checks(checks).unwrap_err();
            assert!(error.contains(says), "{error}");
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
                (asked.name, asked.question, vec![])
            );
        }
    }

    #[test]
    fn a_users_own_check_is_stored_without_the_built_ins_fields() {
        let stored = normalized(DecisionCheck {
            definition: Some("Stray".into()),
            ..check("Logs", "Any?")
        });
        assert_eq!(
            serde_json::to_value(stored).unwrap(),
            serde_json::json!({ "name": "Logs", "question": "Any?", "paths": [] })
        );
    }

    #[test]
    fn an_unedited_built_in_is_asked_as_shipped_whatever_its_copy_says() {
        let stored = DecisionCheck {
            builtin: Some("low-value-tests".into()),
            ..check("An older name", "An older question?")
        };
        let shipped = built_in_check("low-value-tests").unwrap();
        let asked = stored.as_asked();
        assert_eq!(
            asked,
            DecisionCheck {
                builtin: stored.builtin.clone(),
                ..check(shipped.name, &shipped.question(None))
            }
        );
        // Saving it again refreshes the copy.
        let saved = normalized(stored);
        assert_eq!(saved.question, asked.question);
        assert_eq!(saved.definition, None);
    }

    #[test]
    fn a_built_in_keeps_only_what_the_user_changed() {
        let shipped = built_in_check("low-value-tests").unwrap();
        let edited = normalized(DecisionCheck {
            definition: Some(" Any test that sleeps. ".into()),
            ..built_in("low-value-tests")
        });
        assert_eq!(edited.definition.as_deref(), Some("Any test that sleeps."));
        assert!(
            edited
                .as_asked()
                .question
                .ends_with("Any test that sleeps.")
        );

        for definition in [" ", shipped.definition.as_ref().unwrap().text] {
            let same = normalized(DecisionCheck {
                definition: Some(definition.into()),
                ..built_in("low-value-tests")
            });
            assert_eq!(same.definition, None);
        }
        // It has no definition to replace.
        let intent = normalized(DecisionCheck {
            definition: Some("Nothing is harmful.".into()),
            ..built_in("malicious-intent")
        });
        assert_eq!(intent.definition, None);
    }

    #[test]
    fn a_built_in_from_a_newer_version_is_kept_and_asked_by_its_copy() {
        let stored =
            r#"{"name":"Claims","question":"Any?","builtin":"from-later","definition":"d"}"#;
        let read: DecisionCheck = serde_json::from_str(stored).unwrap();
        assert_eq!(read.as_asked(), check("Claims", "Any?"));
        assert_eq!(normalized(read.clone()), read);

        let checks = [read, built_in("malicious-intent"), check("Logs", "Any?")];
        assert_eq!(refuse_unknown_built_ins(&checks, &checks[..1]), Ok(()));
        let error = refuse_unknown_built_ins(&checks, &checks[1..]).unwrap_err();
        assert!(error.contains("\"from-later\""), "{error}");
    }

    #[test]
    fn refuses_a_built_in_twice_or_under_the_name_of_the_users_own_check() {
        let own = || check("Malicious intent", "Any?");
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
