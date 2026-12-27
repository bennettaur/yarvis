//! Per-repo prompts: how to build, test and use tools in the repo, one per step
//! of shipping a PR from CI to production, and the Playbook verification check
//! (verify).
//!
//! They are stored in the repo's settings and nowhere else. An agent reads them
//! as the user's own instructions with nobody watching, so text from the repo
//! (a README, a CONTRIBUTING file) must never stand in for them.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::{Map, Value};

/// How to work in the repo first, then in ship-stage order: the order Settings
/// shows them (`PLAYBOOK_FIELDS` in src/lib/repos.ts).
pub const PLAYBOOK_KEYS: [&str; 16] = [
    "buildAndTest",
    "tooling",
    "testEnvironment",
    "containerSetup",
    "ci",
    "pickReviewer",
    "feedback",
    "reviewBeforeMerge",
    "testStaging",
    "merge",
    "deploy",
    "monitorDeploy",
    "monitorProduction",
    "testProduction",
    "revert",
    "verify",
];

/// Matches the cap on a routine's body. Mirrored by `PLAYBOOK_MAX_CHARS` in src/lib/repos.ts.
pub const MAX_PLAYBOOK_CHARS: usize = 4000;

/// What a create or update may carry: each prompt a string, `null` or absent.
/// Keys other than [`PLAYBOOK_KEYS`] are ignored, as zod's object did.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(transparent)]
pub struct PlaybookInput(BTreeMap<String, Value>);

impl PlaybookInput {
    /// Checks every known key is a string under the cap, or null.
    pub fn validate(&self) -> Result<(), String> {
        for key in PLAYBOOK_KEYS {
            match self.0.get(key) {
                None | Some(Value::Null) => {}
                Some(Value::String(text)) if text.chars().count() <= MAX_PLAYBOOK_CHARS => {}
                Some(Value::String(_)) => {
                    return Err(format!(
                        "playbooks.{key}: must be at most {MAX_PLAYBOOK_CHARS} characters"
                    ));
                }
                Some(_) => return Err(format!("playbooks.{key}: expected a string")),
            }
        }
        Ok(())
    }
}

/// Trims each prompt and drops the empty ones, so a cleared text area stores
/// nothing. The result is what `repos.playbooks` holds.
pub fn normalize_playbooks(input: &PlaybookInput) -> Value {
    let mut out = Map::new();
    for key in PLAYBOOK_KEYS {
        if let Some(Value::String(text)) = input.0.get(key) {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                out.insert(key.to_string(), Value::String(trimmed.to_string()));
            }
        }
    }
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn trims_drops_empty_and_keeps_ship_order() {
        let input: PlaybookInput = serde_json::from_value(
            json!({"merge": "  squash  ", "ci": "", "deploy": null, "other": "x"}),
        )
        .unwrap();
        input.validate().unwrap();
        assert_eq!(normalize_playbooks(&input), json!({"merge": "squash"}));
    }

    #[test]
    fn refuses_an_overlong_or_non_string_prompt() {
        let long: PlaybookInput =
            serde_json::from_value(json!({"ci": "x".repeat(MAX_PLAYBOOK_CHARS + 1)})).unwrap();
        assert!(long.validate().is_err());
        let wrong: PlaybookInput = serde_json::from_value(json!({"ci": 3})).unwrap();
        assert!(wrong.validate().is_err());
    }
}
