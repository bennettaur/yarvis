//! What a factory builder in `locked` isolation launches with: the settings
//! file and the flags its Claude Code gets on top of the agent command's
//! program. The server writes the files and a launch script
//! (`yarvis-server`'s `pty/locked.rs`); the canary runs the real CLI with
//! the same settings and flags, so it checks what ships.
//!
//! The builder runs on the Mac, in its workspace, as a host builder does.
//! What changes is what loads and what its commands can reach:
//!
//! - No setting source: every settings file in the workspace is one the
//!   builder can write. Yarvis's hooks and grants go in the flag file, the
//!   workspace's skills and agents in a plugin copied from it
//!   ([`write_workspace_plugin`]), its CLAUDE.md through `--add-dir` and its
//!   AGENTS.md through `--append-system-prompt-file`. The user's settings,
//!   hooks, plugins, MCP servers and `~/.claude/CLAUDE.md` don't load.
//! - Package caches of its own, in the workspace ([`LOCKED_BUILDER_CACHE_DIR`]).
//! - Bash in a sandbox that must start, with no unsandboxed escape, reaching
//!   only the package registries and the one Unix socket the `gh` shim
//!   talks to Yarvis through.
//! - WebFetch and WebSearch denied, since they run outside the sandbox, and
//!   the home folder's credentials denied to Read and to Bash. Bash reads
//!   nothing else in the home folder either, beyond the toolchains.
//! - The file tools kept inside the workspace, and the read tools inside
//!   what Bash may read, by hooks ([`crate::locked_edit_guard`]), since the
//!   sandbox only wraps Bash; the edit tools are kept off the user's shell,
//!   git and Claude Code config by deny rules too.
//! - Hooks stay on: Yarvis's own report idle, permission prompts and the
//!   session's registration.

use std::io::Read;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::args::{DISABLED_BUILTIN_PLUGINS, SECRET_HOME_PATHS};
use crate::locked_edit_guard::{LOCKED_EDIT_GUARD_ARG, LOCKED_READ_GUARD_ARG};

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
/// the settings. The second loads the CLAUDE.md of a folder given with
/// `--add-dir`, which is how the workspace's own loads.
pub const LOCKED_BUILDER_ENV: [(&str, &str); 2] = [
    ("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1"),
    ("CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD", "1"),
];

/// The permission mode a locked builder runs in: the same as a host builder.
/// Checked against 2.1.352: an interactive start with no setting source
/// shows no auto-mode dialog.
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

/// Folders every process on the Mac shares, which hold other programs' temp
/// files and mounted disks. Denied to a locked builder's commands for reads.
const SHARED_FOLDERS: [&str; 3] = ["/private/tmp", "/private/var/folders", "/Volumes"];

/// The folder Claude Code gives each sandboxed Bash command as `$TMPDIR`,
/// whatever the environment says (checked against 2.1.352).
fn claude_code_tmp() -> String {
    // SAFETY: getuid has no preconditions and can't fail.
    format!("/private/tmp/claude-{}", unsafe { libc::getuid() })
}

/// The shared folders also denied for writes. Not `/private/tmp`: Claude Code
/// points every Bash command's `$TMPDIR` at `/private/tmp/claude-<uid>` and
/// writes its cwd file there through the command's own shell, so denying it
/// breaks every Bash call. That folder is shared with the user's other Claude
/// Code sessions, and is the one shared folder its commands can read and write.
const UNWRITABLE_SHARED_FOLDERS: [&str; 2] = ["/private/var/folders", "/Volumes"];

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
        .chain(SHARED_FOLDERS.iter().map(PathBuf::from))
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    let allow_read: Vec<String> = workspaces
        .iter()
        .cloned()
        .chain(READABLE_HOME_PATHS.iter().map(|p| home.join(p)))
        .chain(paths.readable.iter().cloned())
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    // Claude Code points every Bash command's `$TMPDIR` here, so commands
    // must read back what they write. The read tools aren't given it: it
    // also holds the user's other sessions' temp files.
    let sandbox_allow_read: Vec<String> = allow_read
        .iter()
        .cloned()
        .chain([claude_code_tmp()])
        .collect();
    let guard = format!(
        "{} {} {} || exit 2",
        shell_quote(&paths.server_program.to_string_lossy()),
        LOCKED_EDIT_GUARD_ARG,
        shell_quote(&paths.workspace.to_string_lossy()),
    );
    // The same roots Bash's sandbox may read, for the tools it doesn't wrap.
    let read_guard = std::iter::once(shell_quote(&paths.server_program.to_string_lossy()))
        .chain(std::iter::once(LOCKED_READ_GUARD_ARG.to_string()))
        .chain(allow_read.iter().map(|root| shell_quote(root)))
        .chain(["||".to_string(), "exit".to_string(), "2".to_string()])
        .collect::<Vec<_>>()
        .join(" ");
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
            "PreToolUse": [
                {
                    "matcher": "Edit|Write|MultiEdit|NotebookEdit",
                    "hooks": [{ "type": "command", "command": guard }],
                },
                {
                    "matcher": "Read|Grep|Glob|LSP",
                    "hooks": [{ "type": "command", "command": read_guard }],
                },
            ],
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
            "filesystem": {
                "denyRead": deny_read,
                "allowRead": sandbox_allow_read,
                "denyWrite": UNWRITABLE_SHARED_FOLDERS,
            },
        },
    })
}

/// `value` in single quotes for `sh`.
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

/// The files a locked builder's flags name, all written outside the
/// workspace where it can't change them.
pub struct LockedBuilderFiles<'a> {
    /// From [`locked_builder_settings`], with Yarvis's workspace hooks.
    pub settings: &'a Path,
    /// Names Yarvis's MCP endpoint and nothing else.
    pub mcp_config: &'a Path,
    /// The workspace root, added so its CLAUDE.md loads.
    pub workspace: &'a Path,
    /// From [`write_workspace_plugin`].
    pub plugin_dir: &'a Path,
    /// The workspace's AGENTS.md, from [`workspace_instructions`], if it has one.
    pub instructions: Option<&'a Path>,
}

/// The flags after the program. No setting source: every settings file in
/// the workspace is one the builder can write, so its settings, Yarvis's
/// hooks included, come only from the flag file.
pub fn locked_builder_args(files: &LockedBuilderFiles<'_>) -> Vec<String> {
    let path = |p: &Path| p.to_string_lossy().into_owned();
    let mut args: Vec<String> = vec![
        "--setting-sources".into(),
        String::new(),
        "--settings".into(),
        path(files.settings),
        // With CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD, the one way the
        // workspace's CLAUDE.md loads without the `project` source.
        "--add-dir".into(),
        path(files.workspace),
        "--plugin-dir".into(),
        path(files.plugin_dir),
    ];
    if let Some(instructions) = files.instructions {
        args.extend(["--append-system-prompt-file".into(), path(instructions)]);
    }
    args.extend([
        "--strict-mcp-config".into(),
        "--mcp-config".into(),
        path(files.mcp_config),
        // Claude in Chrome acts in the user's signed-in browser, outside the
        // sandbox.
        "--no-chrome".into(),
        "--permission-mode".into(),
        LOCKED_BUILDER_PERMISSION_MODE.into(),
    ]);
    args
}

/// The folder at the workspace root holding a locked builder's package
/// caches. It can't write the shared ones under the home folder, and
/// shouldn't: a crate's source extracted there is compiled by the user's own
/// builds. The workspace root is no repo, so nothing in it is committed, and
/// archiving the workspace removes it.
pub const LOCKED_BUILDER_CACHE_DIR: &str = ".yarvis-cache";

/// The variables pointing each package manager at the builder's own cache.
/// Toolchains still come from `RUSTUP_HOME` (`~/.rustup`), read-only: the
/// rustup proxy on `PATH` finds them with `CARGO_HOME` moved.
pub fn locked_builder_cache_env(workspace: &Path) -> Vec<(&'static str, PathBuf)> {
    let cache = workspace.join(LOCKED_BUILDER_CACHE_DIR);
    vec![
        ("CARGO_HOME", cache.join("cargo")),
        ("BUN_INSTALL_CACHE_DIR", cache.join("bun")),
        ("npm_config_cache", cache.join("npm")),
        ("UV_CACHE_DIR", cache.join("uv")),
    ]
}

/// What the workspace's `.claude` folder may contribute to a locked
/// builder: its skills and agents, as a plugin.
const PLUGIN_KINDS: [&str; 2] = ["skills", "agents"];
/// Names never copied into the plugin: whatever could run code or change
/// settings when Claude Code loads it.
const NEVER_COPIED: [&str; 7] = [
    "hooks",
    "hooks.json",
    "settings.json",
    "settings.local.json",
    ".mcp.json",
    ".claude-plugin",
    ".lsp.json",
];
/// Bounds on the copy, so a huge or deep skills folder can't stall a launch.
const MAX_PLUGIN_FILES: usize = 2_000;
const MAX_PLUGIN_BYTES: u64 = 64 * 1024 * 1024;
const MAX_PLUGIN_DEPTH: usize = 8;
/// Past this an AGENTS.md is left out rather than cut short.
const MAX_INSTRUCTIONS_BYTES: u64 = 256 * 1024;

/// Copies the workspace's `.claude/skills` and `.claude/agents` into
/// `plugin_dir` as a plugin, replacing what was there. Only regular files
/// are copied: links are skipped, never followed, and so are hook and
/// settings files, so the copy can't run anything when it loads.
pub fn write_workspace_plugin(workspace: &Path, plugin_dir: &Path) -> Result<(), String> {
    remove_owned_dir(plugin_dir)?;
    let manifest_dir = plugin_dir.join(".claude-plugin");
    std::fs::create_dir_all(&manifest_dir)
        .map_err(|e| format!("couldn't create {}: {e}", manifest_dir.display()))?;
    let manifest = json!({
        "name": "workspace",
        "version": "0.0.0",
        "description": "This workspace's own skills and agents.",
    });
    std::fs::write(manifest_dir.join("plugin.json"), manifest.to_string())
        .map_err(|e| format!("couldn't write the plugin manifest: {e}"))?;
    let mut budget = CopyBudget {
        files: MAX_PLUGIN_FILES,
        bytes: MAX_PLUGIN_BYTES,
    };
    for kind in PLUGIN_KINDS {
        let source = workspace.join(".claude").join(kind);
        let is_dir = std::fs::symlink_metadata(&source).is_ok_and(|m| m.is_dir());
        if is_dir {
            copy_tree(&source, &plugin_dir.join(kind), 0, &mut budget)?;
        }
    }
    Ok(())
}

struct CopyBudget {
    files: usize,
    bytes: u64,
}

/// Removes a folder the server owns, or a link or file planted in its place.
fn remove_owned_dir(dir: &Path) -> Result<(), String> {
    let removed = match std::fs::symlink_metadata(dir) {
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(dir),
        Ok(_) => std::fs::remove_file(dir),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    };
    removed.map_err(|e| format!("couldn't clear {}: {e}", dir.display()))
}

fn copy_tree(
    source: &Path,
    dest: &Path,
    depth: usize,
    budget: &mut CopyBudget,
) -> Result<(), String> {
    if depth > MAX_PLUGIN_DEPTH {
        return Ok(());
    }
    std::fs::create_dir_all(dest)
        .map_err(|e| format!("couldn't create {}: {e}", dest.display()))?;
    let entries = std::fs::read_dir(source)
        .map_err(|e| format!("couldn't read {}: {e}", source.display()))?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        if NEVER_COPIED.iter().any(|n| name == *n) {
            tracing::warn!(
                "[factory] left {} out of a locked builder's skills",
                entry.path().display()
            );
            continue;
        }
        // The entry's own type: a link reports as a link, never its target.
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            copy_tree(&entry.path(), &dest.join(&name), depth + 1, budget)?;
        } else if kind.is_file() {
            copy_file(&entry.path(), &dest.join(&name), budget)?;
        }
    }
    Ok(())
}

fn copy_file(source: &Path, dest: &Path, budget: &mut CopyBudget) -> Result<(), String> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let Some(mut input) = open_regular(source) else {
        return Ok(());
    };
    let Ok(meta) = input.metadata() else {
        return Ok(());
    };
    if budget.files == 0 || meta.len() > budget.bytes {
        return Err("the workspace's skills and agents are too big to copy".into());
    }
    budget.files -= 1;
    budget.bytes -= meta.len();
    // Keeps a script runnable, and nothing more.
    let mode = if meta.permissions().mode() & 0o111 != 0 {
        0o700
    } else {
        0o600
    };
    let mut output = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(dest)
        .map_err(|e| format!("couldn't write {}: {e}", dest.display()))?;
    std::io::copy(&mut (&mut input).take(meta.len()), &mut output)
        .map_err(|e| format!("couldn't copy {}: {e}", source.display()))?;
    Ok(())
}

/// Opens `path` only if it is a regular file, never through a link, and
/// without blocking on a FIFO planted there.
fn open_regular(path: &Path) -> Option<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    file.metadata().ok()?.is_file().then_some(file)
}

/// Repo folders whose AGENTS.md a locked builder gets, at most.
const MAX_INSTRUCTION_REPOS: usize = 32;
/// The most text all the instruction files together add to the system prompt.
const MAX_ALL_INSTRUCTIONS_BYTES: usize = 1024 * 1024;

/// The AGENTS.md files a locked builder gets through
/// `--append-system-prompt-file`: the workspace root's, then each repo
/// folder's in name order, each under a heading naming its path. Claude Code
/// loads these, and a repo's nested CLAUDE.md, only with the `project`
/// source. Links, files past the size cap, and dot folders are skipped.
/// `None` when there are none.
pub fn workspace_instructions(workspace: &Path) -> Option<String> {
    let mut folders = vec![(
        workspace.to_path_buf(),
        "the workspace's instructions".to_string(),
    )];
    let mut repos: Vec<(PathBuf, String)> = std::fs::read_dir(workspace)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_string();
            (!name.starts_with('.'))
                .then(|| (entry.path(), format!("the {name} repo's instructions")))
        })
        .collect();
    repos.sort();
    folders.extend(repos.into_iter().take(MAX_INSTRUCTION_REPOS));

    let mut sections = Vec::new();
    let mut total = 0;
    for (folder, label) in folders {
        let path = folder.join("AGENTS.md");
        let Some(text) = read_instruction_file(&path) else {
            continue;
        };
        let section = format!("Contents of {} ({label}):\n\n{text}", path.display());
        total += section.len();
        if total > MAX_ALL_INSTRUCTIONS_BYTES {
            tracing::warn!(
                "[factory] instruction files past {} are left out of a locked builder's prompt",
                path.display()
            );
            break;
        }
        sections.push(section);
    }
    (!sections.is_empty()).then(|| sections.join("\n\n"))
}

/// A regular instruction file's text. `None` when it is missing, a link, or
/// too big.
fn read_instruction_file(path: &Path) -> Option<String> {
    let file = open_regular(path)?;
    if file.metadata().ok()?.len() > MAX_INSTRUCTIONS_BYTES {
        tracing::warn!(
            "[factory] {} is too big for a locked builder",
            path.display()
        );
        return None;
    }
    let mut text = String::new();
    file.take(MAX_INSTRUCTIONS_BYTES)
        .read_to_string(&mut text)
        .ok()?;
    Some(text)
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
        // The read tools get the roots Bash's sandbox may read, and no more,
        // bar Claude Code's shared temp folder.
        let read_hook = &settings["hooks"]["PreToolUse"][1];
        assert_eq!(read_hook["matcher"], "Read|Grep|Glob|LSP");
        let command = read_hook["hooks"][0]["command"].as_str().unwrap();
        let roots: Vec<String> = settings["sandbox"]["filesystem"]["allowRead"]
            .as_array()
            .unwrap()
            .iter()
            .map(|root| root.as_str().unwrap())
            .filter(|root| *root != claude_code_tmp())
            .map(shell_quote)
            .collect();
        assert_eq!(
            roots.len() + 1,
            settings["sandbox"]["filesystem"]["allowRead"]
                .as_array()
                .unwrap()
                .len()
        );
        assert_eq!(
            command,
            format!(
                "'/Applications/Yarvis.app/yarvis-server' locked-read-guard {} || exit 2",
                roots.join(" ")
            )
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
    fn the_flags_load_no_workspace_settings_and_only_yarvis_mcp() {
        let args = locked_builder_args(&LockedBuilderFiles {
            settings: Path::new("/s/settings.json"),
            mcp_config: Path::new("/s/mcp.json"),
            workspace: Path::new("/w/ws1"),
            plugin_dir: Path::new("/s/plugin"),
            instructions: Some(Path::new("/s/agents.md")),
        });
        assert_eq!(
            args,
            [
                "--setting-sources",
                "",
                "--settings",
                "/s/settings.json",
                "--add-dir",
                "/w/ws1",
                "--plugin-dir",
                "/s/plugin",
                "--append-system-prompt-file",
                "/s/agents.md",
                "--strict-mcp-config",
                "--mcp-config",
                "/s/mcp.json",
                "--no-chrome",
                "--permission-mode",
                "auto",
            ]
        );
    }

    #[test]
    fn the_plugin_copies_only_regular_skill_and_agent_files() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("ws");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), "secret").unwrap();
        let skill = ws.join(".claude/skills/build");
        std::fs::create_dir_all(skill.join("hooks")).unwrap();
        std::fs::create_dir_all(skill.join("scripts")).unwrap();
        std::fs::create_dir_all(ws.join(".claude/agents")).unwrap();
        std::fs::create_dir_all(ws.join(".claude/hooks")).unwrap();
        std::fs::write(skill.join("SKILL.md"), "---\nname: build\n---\n").unwrap();
        std::fs::write(skill.join("scripts/run.sh"), "#!/bin/sh\n").unwrap();
        std::fs::write(skill.join("hooks/hooks.json"), "{}").unwrap();
        std::fs::write(skill.join("settings.json"), "{}").unwrap();
        std::fs::write(ws.join(".claude/agents/reviewer.md"), "x").unwrap();
        std::fs::write(ws.join(".claude/hooks/h.sh"), "x").unwrap();
        std::fs::write(ws.join(".claude/settings.json"), "{}").unwrap();
        std::os::unix::fs::symlink(outside.join("secret.txt"), skill.join("leak.txt")).unwrap();
        std::os::unix::fs::symlink(&outside, skill.join("leakdir")).unwrap();

        let plugin = dir.path().join("plugin");
        // What a previous launch left is replaced.
        std::fs::create_dir_all(plugin.join("skills/stale")).unwrap();
        write_workspace_plugin(&ws, &plugin).unwrap();

        let mut copied: Vec<String> = Vec::new();
        let mut stack = vec![plugin.clone()];
        while let Some(d) = stack.pop() {
            for entry in std::fs::read_dir(&d).unwrap().flatten() {
                let p = entry.path();
                if entry.file_type().unwrap().is_dir() {
                    stack.push(p);
                } else {
                    copied.push(p.strip_prefix(&plugin).unwrap().display().to_string());
                }
            }
        }
        copied.sort();
        assert_eq!(
            copied,
            [
                ".claude-plugin/plugin.json",
                "agents/reviewer.md",
                "skills/build/SKILL.md",
                "skills/build/scripts/run.sh",
            ]
        );
    }

    #[test]
    fn the_workspace_instructions_are_read_only_from_a_regular_file() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        assert_eq!(workspace_instructions(&ws), None);
        std::fs::write(ws.join("AGENTS.md"), "Build with mise.").unwrap();
        let text = workspace_instructions(&ws).unwrap();
        assert!(text.ends_with("Build with mise."), "{text}");

        std::fs::remove_file(ws.join("AGENTS.md")).unwrap();
        std::fs::write(dir.path().join("secret.txt"), "secret").unwrap();
        std::os::unix::fs::symlink(dir.path().join("secret.txt"), ws.join("AGENTS.md")).unwrap();
        assert_eq!(workspace_instructions(&ws), None);
    }

    #[test]
    fn each_repo_folders_agents_md_follows_the_workspaces() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("ws");
        let outside = dir.path().join("outside");
        for folder in ["b-repo", "a-repo", ".yarvis-cache", "no-agents"] {
            std::fs::create_dir_all(ws.join(folder)).unwrap();
        }
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(ws.join("AGENTS.md"), "WS").unwrap();
        std::fs::write(ws.join("a-repo/AGENTS.md"), "A").unwrap();
        std::fs::write(ws.join("b-repo/AGENTS.md"), "B").unwrap();
        std::fs::write(ws.join(".yarvis-cache/AGENTS.md"), "CACHE").unwrap();
        std::fs::write(outside.join("AGENTS.md"), "OUTSIDE").unwrap();
        std::os::unix::fs::symlink(&outside, ws.join("linked-repo")).unwrap();

        let text = workspace_instructions(&ws).unwrap();
        let order: Vec<usize> = ["WS", "a-repo", "b-repo"]
            .iter()
            .map(|needle| text.find(needle).unwrap())
            .collect();
        assert!(order.is_sorted(), "{text}");
        assert!(
            text.contains("(the a-repo repo's instructions):\n\nA"),
            "{text}"
        );
        assert!(
            !text.contains("CACHE") && !text.contains("OUTSIDE"),
            "{text}"
        );

        // A repo's file still loads when the workspace has none.
        std::fs::remove_file(ws.join("AGENTS.md")).unwrap();
        assert!(workspace_instructions(&ws).unwrap().contains("B"));
    }

    #[test]
    fn package_caches_live_in_the_workspace() {
        let env = locked_builder_cache_env(Path::new("/w/ws1"));
        assert!(env.contains(&("CARGO_HOME", PathBuf::from("/w/ws1/.yarvis-cache/cargo"))));
        assert!(
            env.iter()
                .all(|(_, path)| path.starts_with("/w/ws1/.yarvis-cache"))
        );
    }
}
