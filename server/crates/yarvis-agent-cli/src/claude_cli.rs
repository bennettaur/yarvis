//! What every headless Claude Code launch shares, whether it is a scheduled
//! job or a streamed agent run: which program to start, where it may start,
//! and the environment it is given. Ported from `lib/claudeCli.ts`.

use std::path::{Path, PathBuf};

/// Claude Code's `--effort` levels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClaudeEffort {
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl ClaudeEffort {
    pub const ALL: [Self; 5] = [Self::Low, Self::Medium, Self::High, Self::Xhigh, Self::Max];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|e| e.as_str() == raw)
    }
}

/// Where the headless Claude Code binary is looked up when nothing is configured.
pub const DEFAULT_CLAUDE_COMMAND: &str = "claude";

/// The base command a headless run launches, from the `agentCommand` setting
/// the PTY sessions use too, so a user who pointed the app at a specific build
/// gets that build here as well. Only the program is taken: the setting is a
/// command line with flags for an interactive session, which don't belong on a
/// headless run. The caller reads the setting; this crate reads none.
pub fn claude_program(configured: Option<&str>) -> String {
    program_of(configured).unwrap_or_else(|| DEFAULT_CLAUDE_COMMAND.to_string())
}

/// The program part of a stored command line, or `None` when it has none.
pub fn program_of(command: Option<&str>) -> Option<String> {
    let first = command?.split_whitespace().next()?;
    // A setting is hand-editable, and this value becomes argv[0] of a child
    // process: anything with a control character in it is not a program name.
    if first.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7f) {
        return None;
    }
    Some(first.to_string())
}

/// Rejects a working directory that isn't an existing absolute directory path.
///
/// The value decides where an agent with write access runs. A relative path
/// would resolve against the server's own cwd, which is not a place the user
/// chose.
pub fn validate_working_dir(dir: &str) -> Result<PathBuf, String> {
    let trimmed = dir.trim();
    if trimmed.is_empty() {
        return Err("a working directory is required".into());
    }
    if !Path::new(trimmed).is_absolute() {
        return Err("the working directory must be an absolute path".into());
    }
    if trimmed.contains('\0') {
        return Err("the working directory is not a valid path".into());
    }
    if !Path::new(trimmed).is_dir() {
        return Err(format!("no such directory: {trimmed}"));
    }
    Ok(PathBuf::from(trimmed))
}

/// The variables a headless run may inherit from the server.
const INHERITED: [&str; 10] = [
    "PATH", "HOME", "USER", "LOGNAME", "SHELL", "LANG", "LC_ALL", "TERM", "TZ", "TMPDIR",
];

/// The environment a headless run is given.
///
/// Built rather than inherited. The server's environment can hold provider
/// keys, the database URL and tokens for its own API, which includes the route
/// that creates scheduled jobs. A run that followed an instruction planted in
/// the repository it was pointed at could otherwise use such a token to write
/// itself a new job with whatever permissions it liked. Claude Code
/// authenticates from its own configuration under `HOME`.
pub fn claude_child_env() -> Vec<(String, String)> {
    INHERITED
        .iter()
        .filter_map(|key| std::env::var(key).ok().map(|v| (key.to_string(), v)))
        .collect()
}

/// The first `name` on the server's `PATH`, or `None`.
pub fn on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.exists())
}

#[cfg(test)]
mod tests {
    use super::*;

    // resolving the program to launch

    #[test]
    fn takes_only_the_program_from_a_configured_command_line() {
        assert_eq!(
            program_of(Some("/opt/claude --dangerously-skip-permissions")).as_deref(),
            Some("/opt/claude")
        );
    }

    #[test]
    fn has_no_program_for_a_blank_or_control_character_setting() {
        assert_eq!(program_of(Some("   ")), None);
        assert_eq!(program_of(Some("cla\u{3}ude")), None);
    }

    // the working directory

    #[test]
    fn accepts_an_existing_absolute_directory() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_str().unwrap();
        assert_eq!(validate_working_dir(path).unwrap(), PathBuf::from(path));
    }

    #[test]
    fn refuses_a_relative_path() {
        assert!(
            validate_working_dir("repo/src")
                .unwrap_err()
                .contains("absolute path")
        );
    }

    #[test]
    fn refuses_a_directory_that_isnt_there() {
        assert!(
            validate_working_dir("/definitely/not/here")
                .unwrap_err()
                .contains("no such directory")
        );
    }

    // the program a job launches

    #[test]
    fn falls_back_to_claude_when_nothing_is_configured() {
        assert_eq!(claude_program(None), "claude");
    }

    #[test]
    fn takes_the_configured_build_without_the_flags_meant_for_a_terminal() {
        assert_eq!(
            claude_program(Some("/opt/claude-next --permission-mode auto")),
            "/opt/claude-next"
        );
    }

    #[test]
    fn passes_on_only_the_allowlisted_variables() {
        let env = claude_child_env();
        assert!(env.iter().all(|(k, _)| INHERITED.contains(&k.as_str())));
    }
}
