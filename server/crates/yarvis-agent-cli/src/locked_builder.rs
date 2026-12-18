//! What a factory builder in `locked` isolation launches with: the settings
//! file and the flags its Claude Code gets on top of the agent command's
//! program. The server writes the files and types the line
//! (`yarvis-server`'s `pty/locked.rs`); the canary runs the real CLI with
//! the same settings and flags, so it checks what ships.
//!
//! The builder runs on the Mac, in its workspace, as a host builder does.
//! What changes is what loads and what its commands can reach:
//!
//! - Only the `project` and `local` setting sources: the workspace root's
//!   `.claude/settings.json`, which holds Yarvis's own hooks. The user's
//!   settings, hooks, plugins, MCP servers and `~/.claude/CLAUDE.md` don't load.
//! - Bash in a sandbox that must start, with no unsandboxed escape, reaching
//!   only the package registries and, when given, the one Unix socket the
//!   `gh` shim talks to Yarvis through.
//! - WebFetch and WebSearch denied, since they run outside the sandbox, and
//!   the home folder's credentials denied to Read and to Bash.
//! - Hooks stay on: Yarvis's own report idle, permission prompts and the
//!   session's registration.

use std::path::Path;

use serde_json::{Map, Value, json};

use crate::args::{DISABLED_BUILTIN_PLUGINS, SECRET_HOME_PATHS};

/// The package registries a locked builder's commands may reach. No GitHub
/// host: the builder's `gh` goes through Yarvis, and the engine publishes.
pub const LOCKED_BUILDER_DOMAINS: [&str; 9] = [
    "crates.io",
    // Cargo's sparse index, which `cargo` reads before any download.
    "index.crates.io",
    "static.crates.io",
    "registry.npmjs.org",
    "pypi.org",
    "files.pythonhosted.org",
    "bun.sh",
    // rustup's toolchain downloads.
    "static.rust-lang.org",
    "sh.rustup.rs",
];

/// Environment the builder's Claude Code starts with. Auto memory is read
/// whatever the setting sources say, so it is switched off here as well as in
/// the settings.
pub const LOCKED_BUILDER_ENV: [(&str, &str); 1] = [("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1")];

/// The permission mode a locked builder runs in: the same as a host builder.
/// Checked against 2.1.352: an interactive start with only the `project`
/// and `local` sources shows no auto-mode dialog.
pub const LOCKED_BUILDER_PERMISSION_MODE: &str = "auto";

/// Instruction files a locked builder doesn't load. Without the `user`
/// source Claude Code still walks up from the working folder, loading each
/// folder's instruction files, and at the home folder that walk reaches
/// `~/.claude/CLAUDE.md`. So the user's own instructions are excluded by
/// path, and so is every instruction file from the workspaces folder's
/// parent up to `/`: those are the user's, outside any workspace. The
/// workspace's own files, and its repos', still load.
pub fn claude_md_excludes(home: &Path, workspace: &Path) -> Vec<String> {
    let mut excludes = vec![
        home.join(".claude/CLAUDE.md")
            .to_string_lossy()
            .into_owned(),
        home.join(".claude/rules/**").to_string_lossy().into_owned(),
    ];
    // The workspace's parent is the workspaces folder; above it is the user's.
    let mut real = vec![workspace.to_path_buf()];
    if let Ok(canonical) = std::fs::canonicalize(workspace)
        && canonical != workspace
    {
        real.push(canonical);
    }
    for path in real {
        for dir in path.ancestors().skip(2) {
            for file in [
                "CLAUDE.md",
                "CLAUDE.local.md",
                "AGENTS.md",
                ".claude/CLAUDE.md",
                ".claude/rules/**",
            ] {
                let entry = dir.join(file).to_string_lossy().into_owned();
                if !excludes.contains(&entry) {
                    excludes.push(entry);
                }
            }
        }
    }
    excludes
}

/// The settings file a locked builder gets (`--settings`) for a session in
/// `workspace`. `gh_socket` is the Unix socket the builder's `gh` shim
/// reaches Yarvis through; every other socket stays blocked, the 1Password
/// and SSH agents' included.
pub fn locked_builder_settings(home: &Path, workspace: &Path, gh_socket: Option<&Path>) -> Value {
    let deny: Vec<String> = ["WebFetch", "WebSearch"]
        .into_iter()
        .map(String::from)
        .chain(
            SECRET_HOME_PATHS
                .iter()
                .flat_map(|p| [format!("Read(~/{p})"), format!("Read(~/{p}/**)")]),
        )
        .collect();
    let deny_read: Vec<String> = SECRET_HOME_PATHS
        .iter()
        .map(|p| home.join(p).to_string_lossy().into_owned())
        .collect();
    // The AGENTS.md plugin stays: it loads the workspace's own AGENTS.md,
    // which tells the builder how the workspace is laid out.
    let enabled_plugins: Map<String, Value> = DISABLED_BUILTIN_PLUGINS
        .iter()
        .filter(|name| **name != "cc-plugin-agents-md")
        .map(|name| (format!("{name}@builtin"), Value::Bool(false)))
        .collect();
    let mut network = json!({ "allowedDomains": LOCKED_BUILDER_DOMAINS });
    if let Some(socket) = gh_socket {
        network["allowUnixSockets"] = json!([socket.to_string_lossy()]);
    }
    json!({
        "claudeMdExcludes": claude_md_excludes(home, workspace),
        "autoMemoryEnabled": false,
        "enableAllProjectMcpServers": false,
        "enabledPlugins": enabled_plugins,
        "permissions": { "deny": deny },
        "sandbox": {
            "enabled": true,
            // Without this a sandbox that can't start is a warning and Bash
            // runs unsandboxed for the rest of the session.
            "failIfUnavailable": true,
            "autoAllowBashIfSandboxed": false,
            // Ignores `dangerouslyDisableSandbox`, so no command leaves it.
            "allowUnsandboxedCommands": false,
            "excludedCommands": [],
            "network": network,
            "filesystem": { "denyRead": deny_read },
        },
    })
}

/// The flags after the program. `mcp_config` names Yarvis's endpoint and
/// nothing else.
pub fn locked_builder_args(settings_file: &Path, mcp_config: &Path) -> Vec<String> {
    vec![
        "--setting-sources".into(),
        "project,local".into(),
        "--settings".into(),
        settings_file.to_string_lossy().into_owned(),
        "--strict-mcp-config".into(),
        "--mcp-config".into(),
        mcp_config.to_string_lossy().into_owned(),
        // Claude in Chrome acts in the user's signed-in browser, outside the
        // sandbox.
        "--no-chrome".into(),
        "--permission-mode".into(),
        LOCKED_BUILDER_PERMISSION_MODE.into(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_settings_keep_hooks_and_close_the_ways_out() {
        let home = Path::new("/Users/someone");
        let settings = locked_builder_settings(home, Path::new("/Users/someone/w/ws1"), None);
        // Yarvis's own hooks have to run.
        assert!(settings.get("disableAllHooks").is_none());
        let sandbox = &settings["sandbox"];
        assert_eq!(sandbox["enabled"], true);
        assert_eq!(sandbox["failIfUnavailable"], true);
        assert_eq!(sandbox["allowUnsandboxedCommands"], false);
        assert_eq!(sandbox["excludedCommands"], json!([]));
        let domains = sandbox["network"]["allowedDomains"].as_array().unwrap();
        assert!(
            domains
                .iter()
                .all(|d| !d.as_str().unwrap().contains("github"))
        );
        assert!(sandbox["network"].get("allowUnixSockets").is_none());
        assert!(sandbox["network"].get("allowLocalBinding").is_none());
        let deny_read = sandbox["filesystem"]["denyRead"].as_array().unwrap();
        assert!(deny_read.contains(&json!("/Users/someone/.ssh")));
        let deny = settings["permissions"]["deny"].as_array().unwrap();
        for rule in [
            "WebFetch",
            "WebSearch",
            "Read(~/.ssh/**)",
            "Read(~/.yarvis)",
        ] {
            assert!(deny.contains(&json!(rule)), "{rule}");
        }
        // The shim's `gh` is how a builder reads GitHub.
        assert!(
            !deny
                .iter()
                .any(|r| r.as_str().unwrap().starts_with("Bash(gh"))
        );
    }

    #[test]
    fn the_gh_socket_is_the_only_socket_allowed() {
        let settings = locked_builder_settings(
            Path::new("/Users/someone"),
            Path::new("/Users/someone/w/ws1"),
            Some(Path::new("/tmp/yarvis-gh/a.sock")),
        );
        assert_eq!(
            settings["sandbox"]["network"]["allowUnixSockets"],
            json!(["/tmp/yarvis-gh/a.sock"])
        );
    }

    #[test]
    fn the_users_instructions_and_those_above_the_workspaces_folder_are_excluded() {
        let excludes = claude_md_excludes(
            Path::new("/Users/someone"),
            Path::new("/nonexistent/someone/dev/workspaces/ws1"),
        );
        for path in [
            "/Users/someone/.claude/CLAUDE.md",
            "/Users/someone/.claude/rules/**",
            "/nonexistent/someone/dev/CLAUDE.md",
            "/nonexistent/someone/dev/AGENTS.md",
            "/nonexistent/someone/.claude/CLAUDE.md",
            "/CLAUDE.md",
        ] {
            assert!(excludes.contains(&path.to_string()), "{path}: {excludes:?}");
        }
        // The workspace's own files and the workspaces folder's stay.
        assert!(
            !excludes
                .iter()
                .any(|e| e.starts_with("/nonexistent/someone/dev/workspaces/"))
        );
    }

    #[test]
    fn the_flags_load_only_the_workspace_settings_and_yarvis_mcp() {
        let args = locked_builder_args(Path::new("/s/settings.json"), Path::new("/s/mcp.json"));
        assert_eq!(
            args,
            [
                "--setting-sources",
                "project,local",
                "--settings",
                "/s/settings.json",
                "--strict-mcp-config",
                "--mcp-config",
                "/s/mcp.json",
                "--no-chrome",
                "--permission-mode",
                "auto",
            ]
        );
    }
}
