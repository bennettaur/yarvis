//! The launch of a factory builder in `locked` isolation: its Claude Code
//! loads only the workspace's own settings, runs Bash in a sandbox that
//! reaches only the package registries, and talks to no MCP server but
//! Yarvis's. `yarvis-agent-cli`'s `locked_builder` holds the settings and
//! flags, shared with the canary; this module writes them where the builder
//! can't change them and builds the script the session runs.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use yarvis_agent_cli::locked_builder::{
    LOCKED_BUILDER_ENV, LockedBuilderFiles, LockedBuilderPaths, locked_builder_args,
    locked_builder_cache_env, locked_builder_settings, workspace_instructions,
    write_workspace_plugin,
};

use super::gh_socket::GH_SOCKET_ENV;
use super::guards::{agent_launch_command, shell_single_quote};
use super::review::write_review_file;
use crate::features::workspaces::mcp_config::build_mcp_config;
use crate::harness::{self, ResolvedHarness};

/// How a factory build workspace's agent sessions launch. Read from the
/// database for every session started there, whoever starts it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FactoryBuilder {
    /// Not a factory builder on the app identity: the user's own session.
    No,
    /// A builder on the app identity: the `gh` shim, no SSH agent, no
    /// credential helper, unsigned commits.
    App,
    /// All of `App`, plus the locked launch in this module.
    Locked(LockedWorkspace),
}

impl FactoryBuilder {
    pub fn github_app(&self) -> bool {
        *self != Self::No
    }
}

/// What a locked launch reads from the workspace's rows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LockedWorkspace {
    /// The clones its worktrees share a git folder with. Its commands may
    /// read them, since git reads the objects and config there; the rest of
    /// the home folder stays closed to them.
    pub clone_paths: Vec<PathBuf>,
    /// What Yarvis would put in the workspace's settings file: its hooks and
    /// the sandbox grants for the worktrees' git. They go in the builder's
    /// own settings file, since it loads none from the workspace.
    pub settings: Map<String, Value>,
}

/// The folder, beside `settings.json`, holding each locked builder's files
/// in a folder named for its workspace. Outside every workspace, and inside
/// `~/.yarvis`, which the sandbox denies to reads as well as writes.
pub const LOCKED_BUILDER_DIR: &str = "factory-locked";

const SETTINGS_FILE: &str = "settings.json";
const MCP_FILE: &str = "mcp.json";
const LAUNCH_FILE: &str = "launch.sh";
const PLUGIN_DIR: &str = "plugin";
const INSTRUCTIONS_FILE: &str = "agents.md";

/// Everything a locked builder's Claude Code keeps from the terminal it
/// starts in, besides its harness's plain variables. The launch runs under
/// `env -i`, so whatever else the server or the login shell exported, a
/// provider key or a token included, never reaches it. Each is passed only
/// when set.
pub const LOCKED_BUILDER_PASSED_ENV: &[&str] = &[
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "TERM",
    "TMPDIR",
    // Taken after the login shell ran, so mise's tools are on it.
    "PATH",
    "LANG",
    "LC_ALL",
    "LC_COLLATE",
    "LC_CTYPE",
    "LC_MESSAGES",
    "LC_MONETARY",
    "LC_NUMERIC",
    "LC_TIME",
    // Where cargo, rustup and mise keep their toolchains.
    "CARGO_HOME",
    "RUSTUP_HOME",
    "MISE_DATA_DIR",
    "MISE_CONFIG_DIR",
    "MISE_CACHE_DIR",
    "MISE_STATE_DIR",
    "MISE_SHELL",
    // An app builder's `gh` and git setup (`factory_app_launch_line`).
    "GH_CONFIG_DIR",
    "GIT_TERMINAL_PROMPT",
    "GIT_SSH_COMMAND",
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG_KEY_0",
    "GIT_CONFIG_VALUE_0",
    "GIT_CONFIG_KEY_1",
    "GIT_CONFIG_VALUE_1",
    // Yarvis's session variables, which its hooks and MCP entry expand.
    "YARVIS_SIDECAR_PORT",
    "YARVIS_ATTENTION_TOKEN",
    "YARVIS_SESSION_KEY",
    "YARVIS_SESSION_TOKEN",
    "YARVIS_MCP_TOKEN",
    "YARVIS_WORKSPACE_ID",
    "YARVIS_AGENT_HARNESS",
    "YARVIS_AGENT_HARNESS_TOKEN",
];

/// Refuses a harness a locked builder can't run as configured. It signs in
/// with Claude Code's own login, so a harness with secret variables is
/// refused rather than started without them, and a plain variable that
/// would move its config or load code into it is refused as for a headless
/// run.
pub(crate) fn check_locked_harness(harness: &ResolvedHarness) -> Result<(), String> {
    if !harness.secret_env.is_empty() {
        return Err(format!(
            "the harness \"{}\" has secret variables, which a locked factory builder doesn't \
             take: it signs in with Claude Code's own login. Remove them from the harness, or \
             build this line on the host",
            harness.name
        ));
    }
    for (name, _) in &harness.env {
        let plain_name = name
            .chars()
            .next()
            .is_some_and(|c| c == '_' || c.is_ascii_alphabetic())
            && name.chars().all(|c| c == '_' || c.is_ascii_alphanumeric());
        if !plain_name || harness::refused_in_headless_run(harness.kind, name) {
            return Err(format!(
                "the harness \"{}\" sets {name}, which a locked factory builder can't take",
                harness.name
            ));
        }
    }
    Ok(())
}

/// The agent command's program alone. Its flags could widen what the
/// lockdown allows (`--dangerously-skip-permissions`, `--settings`,
/// `--mcp-config`), and a leading `VAR=value` would land after `env -u` and
/// put back a variable the launch removes. `None` unless it runs Claude
/// Code, since the lockdown is made of Claude Code flags.
fn claude_program(command: &str) -> Option<String> {
    harness::runs_claude_code(command)
        .then(|| harness::program_of(command))
        .flatten()
}

/// What a locked launch needs besides the harness.
pub(crate) struct LockedLaunch<'a> {
    /// `<settings folder>/factory-locked`.
    pub base: &'a Path,
    pub workspace_id: &'a str,
    pub home: &'a Path,
    /// The folder the session starts in: the workspace's root.
    pub workspace: &'a Path,
    /// The Unix socket its `gh` reaches Yarvis through: the one socket its
    /// sandbox lets it connect to.
    pub gh_socket: &'a Path,
    /// This server's binary, which runs its edit guard and its `gh`.
    pub server_program: &'a Path,
    /// What its commands may read outside the workspace and the
    /// toolchains: see [`yarvis_agent_cli::locked_builder::LockedBuilderPaths`].
    pub readable: &'a [PathBuf],
    /// Yarvis's hooks and grants for the workspace: see
    /// [`LockedWorkspace::settings`].
    pub workspace_settings: &'a Map<String, Value>,
    pub name: &'a str,
    pub remote_control: bool,
    pub resume: Option<&'a str>,
    pub instruction: Option<&'a str>,
}

/// Writes the builder's settings, MCP config and launch script, and returns
/// the script's path. The session runs `/bin/sh <script>`: the script holds
/// the brief and every flag, which a typed line couldn't (macOS drops what
/// passes 1024 bytes of it).
pub(crate) fn write_locked_launch(
    harness: &ResolvedHarness,
    launch: &LockedLaunch<'_>,
) -> Result<PathBuf, String> {
    let program = claude_program(&harness.command)
        .ok_or("a locked factory builder runs Claude Code, and this harness doesn't")?;
    check_locked_harness(harness)?;
    let dir = locked_files_dir(launch.base, launch.workspace_id)?;
    let mut settings = locked_builder_settings(&LockedBuilderPaths {
        home: launch.home,
        workspace: launch.workspace,
        gh_socket: launch.gh_socket,
        server_program: launch.server_program,
        readable: launch.readable,
    });
    merge_settings(
        &mut settings,
        &Value::Object(launch.workspace_settings.clone()),
    );
    let settings_file = write_review_file(&dir, SETTINGS_FILE, &settings.to_string())?;
    let mcp = build_mcp_config(launch.workspace_id, &Map::new(), None);
    let mcp_file = write_review_file(&dir, MCP_FILE, &Value::Object(mcp).to_string())?;
    let plugin_dir = dir.join(PLUGIN_DIR);
    write_workspace_plugin(launch.workspace, &plugin_dir)?;
    let instructions = match workspace_instructions(launch.workspace) {
        Some(text) => Some(write_review_file(&dir, INSTRUCTIONS_FILE, &text)?),
        None => None,
    };
    let files = LockedBuilderFiles {
        settings: &settings_file,
        mcp_config: &mcp_file,
        workspace: launch.workspace,
        plugin_dir: &plugin_dir,
        instructions: instructions.as_deref(),
    };
    let script = launch_script(&program, &files, harness, launch);
    let script_file = write_review_file(&dir, LAUNCH_FILE, &script)?;
    Ok(script_file)
}

/// Adds Yarvis's workspace settings to the locked ones. Objects merge,
/// lists add the entries they lack (so both sets of hooks and grants stay),
/// and where both set a plain value the locked one wins.
fn merge_settings(locked: &mut Value, extra: &Value) {
    match (locked, extra) {
        (Value::Object(locked), Value::Object(extra)) => {
            for (key, value) in extra {
                match locked.get_mut(key) {
                    Some(existing) => merge_settings(existing, value),
                    None => {
                        locked.insert(key.clone(), value.clone());
                    }
                }
            }
        }
        (Value::Array(locked), Value::Array(extra)) => {
            for value in extra {
                if !locked.contains(value) {
                    locked.push(value.clone());
                }
            }
        }
        _ => {}
    }
}

/// `<base>/<workspace_id>`, created when missing, refused when it is a link.
fn locked_files_dir(base: &Path, workspace_id: &str) -> Result<PathBuf, String> {
    crate::features::core::validate_workspace_id(workspace_id)?;
    std::fs::create_dir_all(base)
        .map_err(|e| format!("couldn't create {}: {e}", base.display()))?;
    let dir = base.join(workspace_id);
    if let Err(e) = std::fs::create_dir(&dir)
        && e.kind() != std::io::ErrorKind::AlreadyExists
    {
        return Err(format!("couldn't create {}: {e}", dir.display()));
    }
    let meta = std::fs::symlink_metadata(&dir).map_err(|e| e.to_string())?;
    if !meta.is_dir() {
        return Err(format!("{} is not a folder", dir.display()));
    }
    Ok(dir)
}

fn launch_script(
    program: &str,
    files: &LockedBuilderFiles<'_>,
    harness: &ResolvedHarness,
    launch: &LockedLaunch<'_>,
) -> String {
    let mut words: Vec<String> = vec!["exec".into(), "env".into(), "-i".into()];
    let mut passed: Vec<&str> = LOCKED_BUILDER_PASSED_ENV.to_vec();
    for (name, _) in &harness.env {
        if !passed.contains(&name.as_str()) {
            passed.push(name);
        }
    }
    // Expanded by the script's shell: `NAME=value` when set, nothing when
    // not. The names are checked plain (`check_locked_harness`).
    words.extend(
        passed
            .iter()
            .map(|name| format!("${{{name}+\"{name}=${name}\"}}")),
    );
    words.extend(
        LOCKED_BUILDER_ENV
            .iter()
            .map(|(name, value)| format!("{name}={value}")),
    );
    // After the passed variables, so these win over a `CARGO_HOME` the
    // login shell or the harness set.
    words.extend(
        locked_builder_cache_env(launch.workspace)
            .iter()
            .map(|(name, path)| shell_single_quote(&format!("{name}={}", path.display()))),
    );
    words.push(shell_single_quote(&format!(
        "{GH_SOCKET_ENV}={}",
        launch.gh_socket.display()
    )));
    words.push(program.into());
    words.extend(
        locked_builder_args(files)
            .iter()
            .map(|arg| shell_single_quote(arg)),
    );
    let launch_prefix = words.join(" ");
    let command = agent_launch_command(
        &launch_prefix,
        launch.name,
        launch.remote_control,
        launch.resume,
        launch.instruction,
        harness.prompt_args.as_deref(),
    );
    format!("#!/bin/sh\n{command}\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::workspaces::mcp_config::MCP_SERVER_NAME;
    use crate::harness::HarnessKind;

    fn harness(command: &str) -> ResolvedHarness {
        ResolvedHarness {
            id: "builtin".into(),
            name: "Claude Code".into(),
            kind: HarnessKind::ClaudeCode,
            command: command.into(),
            prompt_args: None,
            env: vec![],
            secret_env: vec![],
            assistant_may_use: true,
        }
    }

    #[test]
    fn the_agent_commands_own_flags_are_dropped() {
        assert_eq!(
            claude_program("claude --dangerously-skip-permissions --mcp-config x.json").as_deref(),
            Some("claude")
        );
        assert_eq!(
            claude_program("GH_TOKEN=x /opt/bin/claude --model opus").as_deref(),
            Some("/opt/bin/claude")
        );
        assert_eq!(claude_program("codex --full-auto"), None);
    }

    #[test]
    fn the_script_execs_claude_with_the_locked_flags_and_without_credentials() {
        let base = tempfile::tempdir().unwrap();
        let ws = "4f3c1c1e-7d3b-4a8e-9a55-2f1f4b1b6c11";
        let script_file = write_locked_launch(
            &harness("claude --permission-mode bypassPermissions"),
            &LockedLaunch {
                base: base.path(),
                workspace_id: ws,
                home: Path::new("/Users/someone"),
                workspace: Path::new("/Users/someone/w/ws1"),
                gh_socket: Path::new("/Users/someone/.yarvis/gh/0123.sock"),
                server_program: Path::new("/opt/yarvis-server"),
                readable: &[],
                workspace_settings: &Map::new(),
                name: "Fix it",
                remote_control: false,
                resume: None,
                instruction: Some("Build 'the' thing"),
            },
        )
        .unwrap();
        let script = std::fs::read_to_string(&script_file).unwrap();
        assert!(script.starts_with("#!/bin/sh\nexec env -i ${HOME+\"HOME=$HOME\"} "));
        assert!(
            script.contains(
                " ${YARVIS_SESSION_TOKEN+\"YARVIS_SESSION_TOKEN=$YARVIS_SESSION_TOKEN\"} "
            )
        );
        assert!(!script.contains("GH_TOKEN"));
        assert!(script.contains(" CLAUDE_CODE_DISABLE_AUTO_MEMORY=1 "));
        assert!(script.contains(" CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD=1 "));
        assert!(script.contains(" 'CARGO_HOME=/Users/someone/w/ws1/.yarvis-cache/cargo' "));
        assert!(script.contains(" 'YARVIS_GH_SOCKET=/Users/someone/.yarvis/gh/0123.sock' claude "));
        assert!(script.contains("'--setting-sources' '' "));
        assert!(script.contains("'--add-dir' '/Users/someone/w/ws1'"));
        assert!(script.contains("'--permission-mode' 'auto'"));
        assert!(!script.contains("bypassPermissions"));
        // The brief is one quoted argument.
        assert!(script.contains(r"'Build '\''the'\'' thing'"));

        let dir = base.path().join(ws);
        let settings: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join(SETTINGS_FILE)).unwrap())
                .unwrap();
        assert_eq!(settings["sandbox"]["enabled"], true);
        assert_eq!(
            settings["sandbox"]["network"]["allowUnixSockets"],
            serde_json::json!(["/Users/someone/.yarvis/gh/0123.sock"])
        );
        let mcp: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join(MCP_FILE)).unwrap()).unwrap();
        let servers = mcp["mcpServers"].as_object().unwrap();
        assert_eq!(servers.len(), 1, "{mcp}");
        assert!(servers.contains_key(MCP_SERVER_NAME), "{mcp}");
    }

    #[test]
    fn a_resumed_session_keeps_the_locked_flags() {
        let base = tempfile::tempdir().unwrap();
        let script_file = write_locked_launch(
            &harness("claude"),
            &LockedLaunch {
                base: base.path(),
                workspace_id: "4f3c1c1e-7d3b-4a8e-9a55-2f1f4b1b6c11",
                home: Path::new("/Users/someone"),
                workspace: Path::new("/Users/someone/w/ws1"),
                gh_socket: Path::new("/Users/someone/.yarvis/gh/0123.sock"),
                server_program: Path::new("/opt/yarvis-server"),
                readable: &[],
                workspace_settings: &Map::new(),
                name: "x",
                remote_control: false,
                resume: Some("0b7c4a1e-2f7d-4c1a-9e55-3a1f4b1b6c22"),
                instruction: None,
            },
        )
        .unwrap();
        let script = std::fs::read_to_string(&script_file).unwrap();
        assert!(
            script.contains(
                "'--permission-mode' 'auto' --resume '0b7c4a1e-2f7d-4c1a-9e55-3a1f4b1b6c22'"
            ),
            "{script}"
        );
        assert!(script.contains("'--setting-sources' '' "));
    }

    #[test]
    fn a_harness_that_isnt_claude_code_is_refused() {
        let base = tempfile::tempdir().unwrap();
        let err = write_locked_launch(
            &harness("opencode"),
            &LockedLaunch {
                base: base.path(),
                workspace_id: "4f3c1c1e-7d3b-4a8e-9a55-2f1f4b1b6c11",
                home: Path::new("/Users/someone"),
                workspace: Path::new("/Users/someone/w/ws1"),
                gh_socket: Path::new("/Users/someone/.yarvis/gh/0123.sock"),
                server_program: Path::new("/opt/yarvis-server"),
                readable: &[],
                workspace_settings: &Map::new(),
                name: "x",
                remote_control: false,
                resume: None,
                instruction: None,
            },
        )
        .unwrap_err();
        assert!(err.contains("runs Claude Code"), "{err}");
    }

    #[test]
    fn a_harness_with_secrets_or_unsafe_variables_is_refused() {
        let mut with_secret = harness("claude");
        with_secret.secret_env = vec!["ANTHROPIC_API_KEY".into()];
        let err = check_locked_harness(&with_secret).unwrap_err();
        assert!(
            err.contains("\"Claude Code\" has secret variables"),
            "{err}"
        );

        for name in [
            "NODE_OPTIONS",
            "BUN_INSTALL",
            "CLAUDE_CONFIG_DIR",
            "A B",
            "X$(id)",
        ] {
            let mut unsafe_env = harness("claude");
            unsafe_env.env = vec![(name.into(), "1".into())];
            let err = check_locked_harness(&unsafe_env).unwrap_err();
            assert!(err.contains(&format!("sets {name}")), "{err}");
        }

        let mut plain = harness("claude");
        plain.env = vec![("RUST_LOG".into(), "debug".into())];
        assert_eq!(check_locked_harness(&plain), Ok(()));
    }

    #[test]
    fn a_harness_s_plain_variables_are_passed_by_name() {
        let base = tempfile::tempdir().unwrap();
        let mut with_env = harness("claude");
        with_env.env = vec![("RUST_LOG".into(), "debug".into())];
        let script_file = write_locked_launch(
            &with_env,
            &LockedLaunch {
                base: base.path(),
                workspace_id: "4f3c1c1e-7d3b-4a8e-9a55-2f1f4b1b6c11",
                home: Path::new("/Users/someone"),
                workspace: Path::new("/Users/someone/w/ws1"),
                gh_socket: Path::new("/Users/someone/.yarvis/gh/0123.sock"),
                server_program: Path::new("/opt/yarvis-server"),
                readable: &[],
                workspace_settings: &Map::new(),
                name: "x",
                remote_control: false,
                resume: None,
                instruction: None,
            },
        )
        .unwrap();
        let script = std::fs::read_to_string(&script_file).unwrap();
        assert!(
            script.contains(" ${RUST_LOG+\"RUST_LOG=$RUST_LOG\"} "),
            "{script}"
        );
        assert!(!script.contains("debug"), "{script}");
    }

    #[test]
    fn the_workspace_hooks_and_grants_join_the_locked_settings() {
        let base = tempfile::tempdir().unwrap();
        let ws = "4f3c1c1e-7d3b-4a8e-9a55-2f1f4b1b6c11";
        let workspace_settings = serde_json::json!({
            "hooks": { "PreToolUse": [{ "hooks": [{ "type": "command", "command": "activity" }] }] },
            "sandbox": {
                "enabled": false,
                "filesystem": { "allowWrite": ["/clone/.git/refs/heads/b"] },
            },
        });
        write_locked_launch(
            &harness("claude"),
            &LockedLaunch {
                base: base.path(),
                workspace_id: ws,
                home: Path::new("/Users/someone"),
                workspace: Path::new("/Users/someone/w/ws1"),
                gh_socket: Path::new("/Users/someone/.yarvis/gh/0123.sock"),
                server_program: Path::new("/opt/yarvis-server"),
                readable: &[],
                workspace_settings: workspace_settings.as_object().unwrap(),
                name: "x",
                remote_control: false,
                resume: None,
                instruction: None,
            },
        )
        .unwrap();
        let settings: Value = serde_json::from_str(
            &std::fs::read_to_string(base.path().join(ws).join(SETTINGS_FILE)).unwrap(),
        )
        .unwrap();
        let pre_tool = settings["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(pre_tool.len(), 2, "{pre_tool:?}");
        assert_eq!(pre_tool[1]["hooks"][0]["command"], "activity");
        assert_eq!(
            settings["sandbox"]["filesystem"]["allowWrite"],
            serde_json::json!(["/clone/.git/refs/heads/b"])
        );
        // A locked value the workspace's settings also set keeps the locked one.
        assert_eq!(settings["sandbox"]["enabled"], true);
        assert!(settings["sandbox"]["filesystem"]["denyRead"].is_array());
    }
}
