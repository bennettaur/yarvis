//! What a factory builder in `locked` isolation launches with: the settings
//! file and the flags its Claude Code gets on top of the agent command's
//! program. The server writes the files and a launch script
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
//!   only the package registries and the one Unix socket the `gh` shim
//!   talks to Yarvis through.
//! - WebFetch and WebSearch denied, since they run outside the sandbox, and
//!   the home folder's credentials denied to Read and to Bash. Bash reads
//!   nothing else in the home folder either, beyond the toolchains.
//! - The file tools kept inside the workspace by a hook
//!   ([`crate::locked_edit_guard`]), since the sandbox only wraps Bash, and
//!   kept off the user's shell, git and Claude Code config by deny rules too.
//! - Hooks stay on: Yarvis's own report idle, permission prompts and the
//!   session's registration.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::args::{DISABLED_BUILTIN_PLUGINS, SECRET_HOME_PATHS};
use crate::locked_edit_guard::LOCKED_EDIT_GUARD_ARG;

/// The package registries a locked builder's commands may reach. No GitHub
/// host: the builder's `gh` goes through Yarvis, and the engine publishes.
const LOCKED_BUILDER_DOMAINS: [&str; 9] = [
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
const LOCKED_BUILDER_PERMISSION_MODE: &str = "auto";

/// Instruction files a locked builder doesn't load. Without the `user`
/// source Claude Code still walks up from the working folder, loading each
/// folder's instruction files, and at the home folder that walk reaches
/// `~/.claude/CLAUDE.md`. So the user's own instructions are excluded by
/// path, and so is every instruction file from the workspaces folder's
/// parent up to `/`: those are the user's, outside any workspace. The
/// workspace's own files, and its repos', still load.
///
/// Claude Code matches an exclude against the path it read, which may be a
/// link's target (`~/.claude/CLAUDE.md` is often a link into a dotfiles
/// repo), so every entry goes in as written and with its links resolved.
fn claude_md_excludes(home: &Path, workspace: &Path) -> Vec<String> {
    let mut excludes = Vec::new();
    let mut push = |path: PathBuf| {
        for form in with_links_resolved(&path) {
            let entry = form.to_string_lossy().into_owned();
            if !excludes.contains(&entry) {
                excludes.push(entry);
            }
        }
    };
    for home in with_links_resolved(home) {
        push(home.join(".claude/CLAUDE.md"));
        push(home.join(".claude/rules/**"));
    }
    // The workspace's parent is the workspaces folder; above it is the user's.
    for path in with_links_resolved(workspace) {
        for dir in path.ancestors().skip(2) {
            for file in [
                "CLAUDE.md",
                "CLAUDE.local.md",
                "AGENTS.md",
                ".claude/CLAUDE.md",
                ".claude/rules/**",
            ] {
                push(dir.join(file));
            }
        }
    }
    excludes
}

/// `path` as written, and with its links resolved when that differs. A
/// trailing `/**` is kept off the resolution and put back.
fn with_links_resolved(path: &Path) -> Vec<PathBuf> {
    let (base, glob) = match path.to_str().and_then(|p| p.strip_suffix("/**")) {
        Some(base) => (Path::new(base), true),
        None => (path, false),
    };
    let mut forms = vec![path.to_path_buf()];
    if let Ok(real) = std::fs::canonicalize(base) {
        let real = if glob { real.join("**") } else { real };
        if real != path {
            forms.push(real);
        }
    }
    forms
}

/// Folders under the home folder a locked builder's commands may read,
/// besides its workspace: the toolchains and their download caches, and git's
/// own config. The rest of the home folder is denied to them.
const READABLE_HOME_PATHS: [&str; 11] = [
    ".cargo/bin",
    ".cargo/registry",
    ".cargo/git",
    ".rustup",
    ".local/share/mise",
    // mise's list of trusted config files, without which it refuses a
    // repo's `mise.toml`.
    ".local/state/mise",
    "Library/Caches/mise",
    ".npm",
    ".bun",
    ".cache/uv",
    ".gitconfig",
];

/// Files outside its workspace a locked builder's Edit and Write tools are
/// refused even if the edit guard fails: the user's shell and git startup
/// files, launch agents, Claude Code's config and Yarvis's.
const NEVER_EDITED_HOME_PATHS: [&str; 7] = [
    ".claude/**",
    ".zshrc",
    ".zprofile",
    ".bashrc",
    ".gitconfig",
    "Library/LaunchAgents/**",
    ".yarvis/**",
];

/// What [`locked_builder_settings`] needs to know about where things are.
pub struct LockedBuilderPaths<'a> {
    pub home: &'a Path,
    /// The workspace root the session starts in.
    pub workspace: &'a Path,
    /// The Unix socket the builder's `gh` shim reaches Yarvis through.
    pub gh_socket: &'a Path,
    /// The `yarvis-server` binary, which runs the edit guard
    /// ([`crate::locked_edit_guard`]).
    pub server_program: &'a Path,
    /// What else its commands may read: its repos' clones, which its
    /// worktrees' git reads, the `gh` shim and its config, and the server
    /// binary the shim runs.
    pub readable: &'a [PathBuf],
}

/// The settings file a locked builder gets (`--settings`). Every socket but
/// its `gh` socket stays blocked, the 1Password and SSH agents' included.
pub fn locked_builder_settings(paths: &LockedBuilderPaths<'_>) -> Value {
    let home = paths.home;
    let workspaces: Vec<PathBuf> = with_links_resolved(paths.workspace);
    // `//` makes a rule's path absolute; one `/` is relative to the settings
    // file's folder.
    let edit_denies = NEVER_EDITED_HOME_PATHS
        .iter()
        .map(|p| format!("Edit(~/{p})"))
        .chain(
            workspaces
                .iter()
                .map(|ws| format!("Edit(/{}/.claude/**)", ws.display())),
        );
    let deny: Vec<String> = ["WebFetch", "WebSearch"]
        .into_iter()
        .map(String::from)
        .chain(
            SECRET_HOME_PATHS
                .iter()
                .flat_map(|p| [format!("Read(~/{p})"), format!("Read(~/{p}/**)")]),
        )
        .chain(edit_denies)
        .collect();
    // The home folder is denied as a whole, and the credential folders again
    // by name, so an allowed folder above one never re-opens it.
    let deny_read: Vec<String> = std::iter::once(home.to_path_buf())
        .chain(SECRET_HOME_PATHS.iter().map(|p| home.join(p)))
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    let allow_read: Vec<String> = workspaces
        .iter()
        .cloned()
        .chain(READABLE_HOME_PATHS.iter().map(|p| home.join(p)))
        .chain(paths.readable.iter().cloned())
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    let guard = format!(
        "{} {} {} || exit 2",
        shell_quote(&paths.server_program.to_string_lossy()),
        LOCKED_EDIT_GUARD_ARG,
        shell_quote(&paths.workspace.to_string_lossy()),
    );
    // The AGENTS.md plugin stays: it loads the workspace's own AGENTS.md,
    // which tells the builder how the workspace is laid out.
    let enabled_plugins: Map<String, Value> = DISABLED_BUILTIN_PLUGINS
        .iter()
        .filter(|name| **name != "cc-plugin-agents-md")
        .map(|name| (format!("{name}@builtin"), Value::Bool(false)))
        .collect();
    json!({
        "claudeMdExcludes": claude_md_excludes(home, paths.workspace),
        "autoMemoryEnabled": false,
        "enableAllProjectMcpServers": false,
        "enabledPlugins": enabled_plugins,
        "permissions": { "deny": deny },
        "hooks": {
            "PreToolUse": [{
                "matcher": "Edit|Write|MultiEdit|NotebookEdit",
                "hooks": [{ "type": "command", "command": guard }],
            }],
        },
        "sandbox": {
            "enabled": true,
            // Without this a sandbox that can't start is a warning and Bash
            // runs unsandboxed for the rest of the session.
            "failIfUnavailable": true,
            "autoAllowBashIfSandboxed": false,
            // Ignores `dangerouslyDisableSandbox`, so no command leaves it.
            "allowUnsandboxedCommands": false,
            "excludedCommands": [],
            "network": {
                "allowedDomains": LOCKED_BUILDER_DOMAINS,
                "allowUnixSockets": [paths.gh_socket.to_string_lossy()],
            },
            "filesystem": { "denyRead": deny_read, "allowRead": allow_read },
        },
    })
}

/// `value` in single quotes for `sh`.
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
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

    fn settings_for(workspace: &Path, readable: &[PathBuf]) -> Value {
        locked_builder_settings(&LockedBuilderPaths {
            home: Path::new("/Users/someone"),
            workspace,
            gh_socket: Path::new("/tmp/yarvis-gh/a.sock"),
            server_program: Path::new("/Applications/Yarvis.app/yarvis-server"),
            readable,
        })
    }

    fn strings(value: &Value) -> Vec<&str> {
        value
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect()
    }

    #[test]
    fn the_settings_keep_hooks_and_close_the_ways_out() {
        let settings = settings_for(Path::new("/Users/someone/w/ws1"), &[]);
        // Yarvis's own hooks have to run.
        assert!(settings.get("disableAllHooks").is_none());
        let sandbox = &settings["sandbox"];
        assert_eq!(sandbox["enabled"], true);
        assert_eq!(sandbox["failIfUnavailable"], true);
        assert_eq!(sandbox["allowUnsandboxedCommands"], false);
        assert_eq!(sandbox["excludedCommands"], json!([]));
        let domains = strings(&sandbox["network"]["allowedDomains"]);
        assert!(domains.iter().all(|d| !d.contains("github")));
        assert!(sandbox["network"].get("allowLocalBinding").is_none());
        let deny = strings(&settings["permissions"]["deny"]);
        for rule in [
            "WebFetch",
            "WebSearch",
            "Read(~/.ssh/**)",
            "Read(~/.yarvis)",
        ] {
            assert!(deny.contains(&rule), "{rule}");
        }
        // The shim's `gh` is how a builder reads GitHub.
        assert!(!deny.iter().any(|r| r.starts_with("Bash(gh")));
    }

    #[test]
    fn the_gh_socket_is_the_only_socket_allowed() {
        let settings = settings_for(Path::new("/Users/someone/w/ws1"), &[]);
        assert_eq!(
            settings["sandbox"]["network"]["allowUnixSockets"],
            json!(["/tmp/yarvis-gh/a.sock"])
        );
    }

    #[test]
    fn commands_read_only_the_workspace_toolchains_and_what_the_launch_adds() {
        let clone = PathBuf::from("/Users/someone/w/.repos/r");
        let settings = settings_for(Path::new("/Users/someone/w/ws1"), &[clone]);
        let filesystem = &settings["sandbox"]["filesystem"];
        let deny_read = strings(&filesystem["denyRead"]);
        assert_eq!(deny_read[0], "/Users/someone");
        assert!(deny_read.contains(&"/Users/someone/.ssh"));
        let allow_read = strings(&filesystem["allowRead"]);
        for path in [
            "/Users/someone/w/ws1",
            "/Users/someone/w/.repos/r",
            "/Users/someone/.cargo/registry",
            "/Users/someone/.gitconfig",
        ] {
            assert!(allow_read.contains(&path), "{path}: {allow_read:?}");
        }
        // Not the whole of ~/.cargo, which holds the registry login.
        assert!(!allow_read.contains(&"/Users/someone/.cargo"));
    }

    #[test]
    fn the_file_tools_are_guarded_and_kept_off_the_users_config() {
        let settings = settings_for(Path::new("/Users/someone/w/it's"), &[]);
        let deny = strings(&settings["permissions"]["deny"]);
        for rule in [
            "Edit(~/.zshrc)",
            "Edit(~/.claude/**)",
            "Edit(~/.yarvis/**)",
            "Edit(~/Library/LaunchAgents/**)",
            "Edit(//Users/someone/w/it's/.claude/**)",
        ] {
            assert!(deny.contains(&rule), "{rule}: {deny:?}");
        }
        let hook = &settings["hooks"]["PreToolUse"][0];
        assert_eq!(hook["matcher"], "Edit|Write|MultiEdit|NotebookEdit");
        assert_eq!(
            hook["hooks"][0]["command"],
            r"'/Applications/Yarvis.app/yarvis-server' locked-edit-guard '/Users/someone/w/it'\''s' || exit 2"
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
    fn a_linked_instruction_file_is_excluded_at_its_target_too() {
        let dir = tempfile::tempdir().unwrap();
        let real = std::fs::canonicalize(dir.path()).unwrap();
        let home = real.join("home");
        let dotfiles = real.join("dotfiles");
        let workspace = real.join("dev/workspaces/ws1");
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        std::fs::create_dir_all(dotfiles.join("rules")).unwrap();
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(dotfiles.join("CLAUDE.md"), "mine").unwrap();
        std::fs::write(dotfiles.join("AGENTS.md"), "mine").unwrap();
        std::os::unix::fs::symlink(dotfiles.join("CLAUDE.md"), home.join(".claude/CLAUDE.md"))
            .unwrap();
        std::os::unix::fs::symlink(dotfiles.join("rules"), home.join(".claude/rules")).unwrap();
        std::os::unix::fs::symlink(dotfiles.join("AGENTS.md"), real.join("dev/AGENTS.md")).unwrap();
        // The home folder through a link of its own.
        let home_link = real.join("home-link");
        std::os::unix::fs::symlink(&home, &home_link).unwrap();

        let excludes = claude_md_excludes(&home_link, &workspace);
        for path in [
            home_link.join(".claude/CLAUDE.md"),
            home.join(".claude/CLAUDE.md"),
            dotfiles.join("CLAUDE.md"),
            dotfiles.join("rules/**"),
            real.join("dev/AGENTS.md"),
            dotfiles.join("AGENTS.md"),
        ] {
            let path = path.to_string_lossy().into_owned();
            assert!(excludes.contains(&path), "{path}: {excludes:?}");
        }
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
