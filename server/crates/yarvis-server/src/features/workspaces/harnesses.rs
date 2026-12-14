//! The agent harnesses a workspace session can be started with, as the chat
//! agent sees them. Commands and environment are left out: the model picks a
//! harness by id and never needs to see how it is launched. Resolution is
//! `crate::harness`'s, so this listing and the launch can't disagree.

use serde::Serialize;

use crate::AppState;
use crate::agent_policy::{agent_command_env, resolve_agent_command, resolve_agent_name};
use crate::harness::{
    self, AgentHarness, BUILTIN_HARNESS_ID, HarnessKind, ResolvedHarness, headless_run_env,
};

/// A harness id, as the core accepts one (`harness::is_valid_id`).
pub type HarnessId = String;

pub use crate::harness::is_valid_id as is_valid_harness_id;

/// [`is_valid_harness_id`] as a tool schema pattern, so a malformed id fails
/// with a clear error before the tool runs.
pub const HARNESS_ID_PATTERN: &str = "^[a-z0-9][a-z0-9-]{0,39}$";
pub const HARNESS_ID_DESCRIPTION: &str = "Id of the agent harness to run, from list_agent_harnesses. Omit for the user's default. Only pass one the user asked for.";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessListing {
    pub id: String,
    pub name: String,
    pub kind: HarnessKind,
    pub is_default: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VerificationHarness {
    pub id: String,
    pub name: String,
    pub kind: HarnessKind,
}

struct KnownHarness {
    harness: ResolvedHarness,
    is_default: bool,
}

/// The harness settings as one value, so a listing is computed from one read.
pub struct HarnessSettings {
    pub builtin: ResolvedHarness,
    pub stored: Vec<AgentHarness>,
    pub configured_default: Option<String>,
}

impl HarnessSettings {
    pub fn from_state(state: &AppState) -> Self {
        let settings = state.settings.snapshot();
        Self::new(
            agent_command_env(),
            settings.agent_name,
            settings.agent_command,
            settings.agent_harnesses.unwrap_or_default(),
            settings.default_agent_harness,
        )
    }

    /// `command_env` is the `YARVIS_CLAUDE_COMMAND` override, which outranks
    /// the `agentCommand` setting as it does in the core.
    fn new(
        command_env: Option<String>,
        agent_name: Option<String>,
        agent_command: Option<String>,
        stored: Vec<AgentHarness>,
        configured_default: Option<String>,
    ) -> Self {
        Self {
            builtin: harness::builtin(
                resolve_agent_name(agent_name),
                resolve_agent_command(command_env, agent_command),
            ),
            stored,
            configured_default,
        }
    }

    fn all(&self) -> Vec<KnownHarness> {
        let default = harness::default_id(&self.stored, self.configured_default.as_deref());
        harness::all(self.builtin.clone(), &self.stored)
            .into_iter()
            .map(|h| KnownHarness {
                is_default: h.id == default,
                harness: h,
            })
            .collect()
    }

    /// The harnesses the assistant may start: the built-in one, the default,
    /// and any the user marked "assistant may use". The core refuses the rest
    /// (`harness::check_assistant_may_launch`), so listing them would only
    /// invite a call that fails.
    pub fn agent_harnesses(&self) -> Vec<HarnessListing> {
        self.all()
            .into_iter()
            .filter(|k| k.is_default || k.harness.assistant_may_use)
            .map(|k| HarnessListing {
                id: k.harness.id,
                name: k.harness.name,
                kind: k.harness.kind,
                is_default: k.is_default,
            })
            .collect()
    }

    /// The harnesses a verification run can use: the built-in agent, then saved
    /// Claude Code, OpenCode and Pi harnesses that run their CLI directly and set
    /// no variable a run refuses (`harness::headless_run_env`).
    pub fn verification_harnesses(&self) -> Vec<VerificationHarness> {
        self.all()
            .into_iter()
            .filter(|k| k.harness.id == BUILTIN_HARNESS_ID || runs_headless(&k.harness))
            .map(|k| VerificationHarness {
                // The built-in agent's checks always run its Claude Code build.
                kind: if k.harness.id == BUILTIN_HARNESS_ID {
                    HarnessKind::ClaudeCode
                } else {
                    k.harness.kind
                },
                id: k.harness.id,
                name: k.harness.name,
            })
            .collect()
    }
}

/// Whether `headless_run_env` would accept the harness, without reading its
/// secrets: the secret names are checked as plain ones.
fn runs_headless(harness: &ResolvedHarness) -> bool {
    let mut probe = harness.clone();
    let secret_names = std::mem::take(&mut probe.secret_env);
    probe
        .env
        .extend(secret_names.into_iter().map(|name| (name, String::new())));
    headless_run_env(&probe, || Err("secrets are not read for a listing".into())).is_ok()
}

pub fn list_agent_harnesses(state: &AppState) -> Vec<HarnessListing> {
    HarnessSettings::from_state(state).agent_harnesses()
}

pub fn list_verification_harnesses(state: &AppState) -> Vec<VerificationHarness> {
    HarnessSettings::from_state(state).verification_harnesses()
}

/// Why a session tool can't launch with `harness` (or the default, when it is
/// omitted), or `None` when it can. Checked before a workspace is built, since
/// the core would refuse the same launch only after provisioning. No message
/// tells the model to pick another harness on its own: only the user or the
/// default may choose one.
pub fn harness_choice_error(
    listed: &[HarnessListing],
    harness: Option<&str>,
    remote_control: bool,
) -> Option<String> {
    if harness.is_none() && !remote_control {
        return None;
    }
    let pick = match harness {
        Some(id) => listed.iter().find(|h| h.id == id),
        None => listed.iter().find(|h| h.is_default),
    };
    let Some(pick) = pick else {
        return Some(format!(
            "\"{}\" is not a harness you may start; leave harness out for the default, or ask the user which agent they meant",
            harness.unwrap_or_default()
        ));
    };
    if remote_control && pick.kind != HarnessKind::ClaudeCode {
        // `pick` isn't Claude Code, so a Claude Code default is never `pick` itself.
        let next = match listed
            .iter()
            .find(|h| h.is_default && h.kind == HarnessKind::ClaudeCode)
        {
            Some(fallback) => format!(
                "leave harness out to use the default, \"{}\", and tell the user \"{}\" can't take Remote Control",
                fallback.name, pick.name
            ),
            None => "ask the user which Claude Code harness to use".to_string(),
        };
        return Some(format!(
            "Remote Control needs a Claude Code harness, and \"{}\" isn't one; {next}",
            pick.name
        ));
    }
    None
}

/// Whether `harness` is still one the assistant may start, for a kick-off that
/// stored it earlier. Settings that can't be read count as yes: the core still
/// decides at launch, and reading them as empty would drop the user's choice
/// for good.
pub fn harness_still_startable(state: &AppState, harness: &str) -> bool {
    if !state.settings.settings_are_readable() {
        return true;
    }
    list_agent_harnesses(state).iter().any(|h| h.id == harness)
}

/// Whether `harness` is one the user may start: the built-in one or any they
/// saved, whether or not the assistant may start it too. A creation the user
/// made is checked against this wider list, not [`list_agent_harnesses`]'s:
/// the user's own launches go through the client, which has no assistant
/// restriction. Settings that can't be read count as yes, the same
/// fail-open as [`harness_still_startable`].
pub fn harness_user_launchable(state: &AppState, harness: &str) -> bool {
    if !state.settings.settings_are_readable() {
        return true;
    }
    HarnessSettings::from_state(state)
        .all()
        .iter()
        .any(|k| k.harness.id == harness)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    #[test]
    fn the_schema_pattern_accepts_exactly_the_ids_the_core_does() {
        let pattern = regex::Regex::new(HARNESS_ID_PATTERN).unwrap();
        let forty = "a".repeat(40);
        let forty_one = "a".repeat(41);
        for id in [
            "claude",
            "0pi",
            "my-harness",
            "-x",
            "Bad",
            "a_b",
            "",
            &forty,
            &forty_one,
        ] {
            assert_eq!(pattern.is_match(id), is_valid_harness_id(id), "{id:?}");
        }
    }

    fn stored(id: &str, kind: &str, command: &str, assistant_may_use: bool) -> AgentHarness {
        parse(serde_json::json!({
            "id": id,
            "name": id.to_uppercase(),
            "kind": kind,
            "command": command,
            "assistantMayUse": assistant_may_use,
        }))
    }

    fn parse(value: serde_json::Value) -> AgentHarness {
        serde_json::from_value(value).unwrap()
    }

    fn settings(stored: Vec<AgentHarness>, default: Option<&str>) -> HarnessSettings {
        HarnessSettings::new(None, None, None, stored, default.map(str::to_string))
    }

    fn listing(id: &str, name: &str, kind: HarnessKind, is_default: bool) -> HarnessListing {
        HarnessListing {
            id: id.into(),
            name: name.into(),
            kind,
            is_default,
        }
    }

    #[test]
    fn lists_only_the_builtin_agent_when_nothing_is_configured() {
        assert_eq!(
            settings(vec![], None).agent_harnesses(),
            vec![listing("claude", "Claude", HarnessKind::ClaudeCode, true)]
        );
    }

    #[test]
    fn lists_the_default_and_opted_in_harnesses_without_their_commands_or_env() {
        let s = HarnessSettings::new(
            None,
            Some("  ".into()),
            None,
            vec![
                parse(
                    serde_json::json!({"id": "pi", "name": "Pi", "kind": "pi", "command": "pi", "env": {"PI_KEY": "x"}}),
                ),
                parse(
                    serde_json::json!({"id": "box", "name": " ", "kind": "sandboxy", "command": "cloudbox run", "assistantMayUse": true}),
                ),
                parse(
                    serde_json::json!({"id": "yolo", "name": "Yolo", "kind": "claude-code", "command": "claude --yolo"}),
                ),
            ],
            Some("pi".into()),
        );
        assert_eq!(
            s.agent_harnesses(),
            vec![
                listing("claude", "Claude", HarnessKind::ClaudeCode, false),
                listing("pi", "Pi", HarnessKind::Pi, true),
                listing("box", "box", HarnessKind::Custom, false),
            ]
        );
    }

    #[test]
    fn gives_the_builtin_agent_the_kind_its_command_makes_it() {
        let kind = |env: Option<&str>, command: &str| {
            HarnessSettings::new(
                env.map(str::to_string),
                None,
                Some(command.into()),
                vec![],
                None,
            )
            .agent_harnesses()[0]
                .kind
        };
        assert_eq!(kind(None, "codex --yolo"), HarnessKind::Custom);
        assert_eq!(kind(None, "FOO=1 /opt/bin/claude"), HarnessKind::ClaudeCode);
        // The env override outranks the setting, as in the core.
        assert_eq!(kind(Some("aider"), "claude"), HarnessKind::Custom);
    }

    #[test]
    fn skips_entries_the_core_would_not_launch_and_falls_back_to_the_builtin_default() {
        // Non-object entries never reach here: the settings parse drops them.
        let s = settings(
            vec![
                parse(serde_json::json!({"id": "Bad Id", "command": "x", "assistantMayUse": true})),
                parse(serde_json::json!({"id": "nocmd", "command": "  ", "assistantMayUse": true})),
                parse(
                    serde_json::json!({"id": "claude", "command": "claude", "assistantMayUse": true}),
                ),
            ],
            Some("nocmd"),
        );
        assert_eq!(
            s.agent_harnesses(),
            vec![listing("claude", "Claude", HarnessKind::ClaudeCode, true)]
        );
    }

    #[test]
    fn verification_lists_only_harnesses_that_run_their_cli_directly() {
        let mut refused = stored("bun", "claude-code", "claude", false);
        refused.env = BTreeMap::from([("BUN_OPTIONS".to_string(), "x".to_string())]);
        let mut secret_refused = stored("pisecret", "pi", "pi", false);
        secret_refused.secret_env = vec!["PI_CODING_AGENT_DIR".into()];
        let mut zen = stored("zen", "opencode", "opencode", false);
        zen.secret_env = vec!["OPENCODE_API_KEY".into()];
        let s = settings(
            vec![
                stored("wrapped", "opencode", "ssh host opencode", false),
                stored("custom", "custom", "my-agent", false),
                refused,
                secret_refused,
                zen,
                stored("pi", "pi", "pi", false),
            ],
            None,
        );
        let listed: Vec<(String, HarnessKind)> = s
            .verification_harnesses()
            .into_iter()
            .map(|h| (h.id, h.kind))
            .collect();
        assert_eq!(
            listed,
            vec![
                ("claude".to_string(), HarnessKind::ClaudeCode),
                ("zen".to_string(), HarnessKind::Opencode),
                ("pi".to_string(), HarnessKind::Pi),
            ]
        );
    }

    #[test]
    fn the_builtin_runs_verification_as_claude_code_even_with_a_custom_command() {
        let s = HarnessSettings::new(None, None, Some("my-wrapper".into()), vec![], None);
        assert_eq!(s.verification_harnesses()[0].kind, HarnessKind::ClaudeCode);
    }

    #[test]
    fn choice_error_passes_the_default_without_remote_control() {
        assert_eq!(harness_choice_error(&[], None, false), None);
    }

    #[test]
    fn choice_error_refuses_an_unlisted_harness() {
        let listed = [listing("claude", "CLAUDE", HarnessKind::ClaudeCode, true)];
        let error = harness_choice_error(&listed, Some("nope"), false).unwrap();
        assert!(error.starts_with("\"nope\" is not a harness you may start"));
    }

    #[test]
    fn choice_error_refuses_remote_control_on_another_kind_and_names_the_fallback() {
        let listed = [
            listing("claude", "CLAUDE", HarnessKind::ClaudeCode, true),
            listing("pi", "PI", HarnessKind::Pi, false),
        ];
        let error = harness_choice_error(&listed, Some("pi"), true).unwrap();
        assert_eq!(
            error,
            "Remote Control needs a Claude Code harness, and \"PI\" isn't one; leave harness out to use the default, \"CLAUDE\", and tell the user \"PI\" can't take Remote Control"
        );
    }

    #[test]
    fn choice_error_asks_the_user_when_the_default_is_not_claude_code() {
        let listed = [
            listing("claude", "CLAUDE", HarnessKind::ClaudeCode, false),
            listing("pi", "PI", HarnessKind::Pi, true),
        ];
        let error = harness_choice_error(&listed, None, true).unwrap();
        assert!(error.ends_with("ask the user which Claude Code harness to use"));
    }
}
