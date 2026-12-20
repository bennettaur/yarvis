//! The launch of a factory builder in `locked` isolation: its Claude Code
//! loads no settings file from the workspace, runs Bash in a sandbox that
//! reaches only the package registries, and talks to no MCP server but
//! Yarvis's. It is started without a login shell, from an empty folder, by
//! a script that moves into the workspace, since a shell's startup and
//! prompt would act on what the builder left there, outside any sandbox.
//! `yarvis-agent-cli`'s `locked_builder` holds the settings and flags,
//! shared with the canary; this module writes them where the builder can't
//! change them and builds the script the session runs.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use yarvis_agent_cli::locked_builder::{
    CLAUDE_CODE_TMPDIR_ENV, LOCKED_BUILDER_COMMAND_GIT_CONFIG, LOCKED_BUILDER_ENV,
    LOCKED_BUILDER_GITCONFIG_FILE, LockedBuilderFiles, LockedBuilderPaths, locked_builder_args,
    locked_builder_cache_env, locked_builder_settings, workspace_instructions,
    write_workspace_plugin,
};

use yarvis_bridge::container::REGISTRY_CA_ENV;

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
    /// read each one's `.git`, since git reads the objects and config there;
    /// the rest of the clone and of the home folder stays closed to them.
    pub clone_paths: Vec<PathBuf>,
    /// Its repos' worktrees, each checked before a start to still name its
    /// own git folder.
    pub worktrees: Vec<LockedWorktree>,
    /// What Yarvis would put in the workspace's settings file: its hooks and
    /// the sandbox grants for the worktrees' git. They go in the builder's
    /// own settings file, since it loads none from the workspace.
    pub settings: Map<String, Value>,
}

/// One of a locked builder's worktrees and the clone it shares a git folder with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedWorktree {
    pub clone: PathBuf,
    pub path: PathBuf,
}

/// The folder, beside `settings.json`, holding each locked builder's files
/// in a folder named for its workspace. Outside every workspace, and inside
/// `~/.yarvis`, which the sandbox denies to reads as well as writes.
pub const LOCKED_BUILDER_DIR: &str = "factory-locked";

const SETTINGS_FILE: &str = "settings.json";
const MCP_FILE: &str = "mcp.json";
/// The builder's git config ([`LOCKED_BUILDER_GITCONFIG_FILE`]), beside its start folder.
const GITCONFIG_FILE: &str = "gitconfig";
const LAUNCH_FILE: &str = "launch.sh";
const PLUGIN_DIR: &str = "plugin";
const INSTRUCTIONS_FILE: &str = "agents.md";
/// The CA its proxy's read-only npm registry answers with
/// ([`REGISTRY_CA_ENV`]), beside its start folder.
const REGISTRY_CA_FILE: &str = "registry-ca.pem";
const START_DIR: &str = "start";
/// Claude Code's own temp files ([`CLAUDE_CODE_TMPDIR_ENV`]), beside its start
/// folder. Kept short: Claude Code binds its messaging socket in it.
const CLAUDE_TMP_DIR: &str = "tmp";

/// Everything a locked builder's Claude Code keeps from the server's
/// environment, besides its harness's plain variables. The launch runs under
/// `env -i`, so whatever else the server exported, a provider key or a token
/// included, never reaches it. Each is passed only when set. `PATH`,
/// `SHELL` and the `gh` and git setup are set by the launch instead
/// ([`locked_env`]).
pub const LOCKED_BUILDER_PASSED_ENV: &[&str] = &[
    "HOME",
    "USER",
    "LOGNAME",
    "TERM",
    "TMPDIR",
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
    /// The workspace's root, where Claude Code runs.
    pub workspace: &'a Path,
    /// The Unix socket its `gh` reaches Yarvis through: the one socket its
    /// sandbox lets it connect to.
    pub gh_socket: &'a Path,
    /// The loopback port of its proxy (`super::egress_proxy`), the only way
    /// its commands reach the network.
    pub proxy_port: u16,
    /// The `gh` shim's folder, first on its `PATH`, and the empty config
    /// folder the real `gh` finds no login in.
    pub gh_shim_dir: &'a Path,
    pub gh_config_dir: &'a Path,
    /// The server's own `PATH`, which the builder's is built from.
    pub server_path: &'a str,
    /// This server's binary, which runs its edit guard and its `gh`.
    pub server_program: &'a Path,
    /// What its commands may read outside the workspace and the
    /// toolchains: see [`yarvis_agent_cli::locked_builder::LockedBuilderPaths`].
    pub readable: &'a [PathBuf],
    /// Yarvis's hooks and grants for the workspace: see
    /// [`LockedWorkspace::settings`].
    pub workspace_settings: &'a Map<String, Value>,
    /// Its worktrees, each refused unless its `.git` file names its own git
    /// folder.
    pub worktrees: &'a [LockedWorktree],
    pub name: &'a str,
    pub remote_control: bool,
    pub resume: Option<&'a str>,
    pub instruction: Option<&'a str>,
}

/// What the session runs: `/bin/sh <script>`, started in `start_dir`.
#[derive(Debug)]
pub(crate) struct LockedStart {
    pub script: PathBuf,
    /// An empty folder of the server's own. The PTY starts there, not in
    /// the workspace, so nothing the builder wrote there runs before the
    /// script moves into it.
    pub start_dir: PathBuf,
}

/// Files at the workspace root that would make something run unsandboxed
/// as the user when Claude Code starts there: git reads `.git` (a gitfile
/// can point at a folder of the builder's, with its own config and hooks)
/// and the version managers run what their config files say.
const REFUSED_AT_ROOT: [&str; 12] = [
    ".git",
    ".envrc",
    "mise.toml",
    ".mise.toml",
    "mise.local.toml",
    ".mise.local.toml",
    ".rtx.toml",
    ".config/mise.toml",
    ".config/mise/config.toml",
    ".mise/config.toml",
    "mise/config.toml",
    ".tool-versions",
];

/// Writes the builder's settings, MCP config and launch script. The script
/// holds the brief and every flag, which a typed line couldn't (macOS drops
/// what passes 1024 bytes of it).
pub(crate) fn write_locked_launch(
    harness: &ResolvedHarness,
    launch: &LockedLaunch<'_>,
) -> Result<LockedStart, String> {
    let program = claude_program(&harness.command)
        .ok_or("a locked factory builder runs Claude Code, and this harness doesn't")?;
    check_locked_harness(harness)?;
    check_workspace_root(launch.workspace)?;
    for worktree in launch.worktrees {
        crate::features::workspaces::sandbox_paths::check_worktree_git_file(
            &worktree.clone,
            &worktree.path,
        )
        .map_err(|e| format!("refusing to start the locked builder: {e}"))?;
    }
    let path = builder_path(launch.server_path, launch.gh_shim_dir, launch.workspace);
    let program = resolve_claude(&program, &path, launch.workspace)?;
    let joined_path = std::env::join_paths(&path)
        .map_err(|e| format!("couldn't build the locked builder's PATH: {e}"))?
        .to_string_lossy()
        .into_owned();
    let dir = locked_files_dir(launch.base, launch.workspace_id)?;
    let start_dir = dir.join(START_DIR);
    if let Err(e) = std::fs::create_dir(&start_dir)
        && e.kind() != std::io::ErrorKind::AlreadyExists
    {
        return Err(format!("couldn't create {}: {e}", start_dir.display()));
    }
    let claude_tmp = dir.join(CLAUDE_TMP_DIR);
    create_private_dir(&claude_tmp)?;
    let gitconfig = write_review_file(&dir, GITCONFIG_FILE, LOCKED_BUILDER_GITCONFIG_FILE)?;
    // Written at every start: the server makes a new CA each time it starts.
    let registry_ca = write_review_file(
        &dir,
        REGISTRY_CA_FILE,
        yarvis_bridge::host::RegistryCa::shared()?.pem(),
    )?;
    let plugin_dir = dir.join(PLUGIN_DIR);
    // The model may read a skill's files, which are only in the copy.
    let readable: Vec<PathBuf> = launch
        .readable
        .iter()
        .cloned()
        .chain([plugin_dir.clone(), gitconfig, registry_ca])
        .collect();
    let mut settings = locked_builder_settings(&LockedBuilderPaths {
        home: launch.home,
        workspace: launch.workspace,
        gh_socket: launch.gh_socket,
        server_program: launch.server_program,
        readable: &readable,
        claude_tmp: &claude_tmp,
        proxy_port: launch.proxy_port,
    });
    merge_workspace_settings(
        &mut settings,
        &Value::Object(launch.workspace_settings.clone()),
    );
    let settings_file = write_review_file(&dir, SETTINGS_FILE, &settings.to_string())?;
    let mcp = build_mcp_config(launch.workspace_id, &Map::new(), None);
    let mcp_file = write_review_file(&dir, MCP_FILE, &Value::Object(mcp).to_string())?;
    write_workspace_plugin(launch.workspace, &plugin_dir)?;
    let instructions = match workspace_instructions(launch.workspace) {
        Some(text) => Some(write_review_file(&dir, INSTRUCTIONS_FILE, &text)?),
        None => None,
    };
    let files = LockedBuilderFiles {
        settings: &settings_file,
        mcp_config: &mcp_file,
        plugin_dir: &plugin_dir,
        instructions: instructions.as_deref(),
    };
    let script = launch_script(&program, &joined_path, &start_dir, &files, harness, launch);
    let script = write_review_file(&dir, LAUNCH_FILE, &script)?;
    Ok(LockedStart { script, start_dir })
}

/// Refuses a start while any of [`REFUSED_AT_ROOT`] is at the workspace root.
fn check_workspace_root(workspace: &Path) -> Result<(), String> {
    for name in REFUSED_AT_ROOT {
        let path = workspace.join(name);
        if std::fs::symlink_metadata(&path).is_ok() {
            return Err(format!(
                "refusing to start the locked builder: {} is at the workspace root, and git or \
                 a version manager would act on it outside the sandbox. Remove it and start again",
                path.display()
            ));
        }
    }
    Ok(())
}

/// The builder's `PATH`: the `gh` shim, then the server's own folders,
/// leaving out relative ones and any inside the workspace, where the
/// builder could put a program of its own.
fn builder_path(server_path: &str, gh_shim_dir: &Path, workspace: &Path) -> Vec<PathBuf> {
    let workspaces = with_links_resolved(workspace);
    let mut path = vec![gh_shim_dir.to_path_buf()];
    for dir in std::env::split_paths(server_path) {
        let inside = with_links_resolved(&dir)
            .iter()
            .any(|form| workspaces.iter().any(|ws| form.starts_with(ws)));
        if dir.is_absolute() && !inside && !path.contains(&dir) {
            path.push(dir);
        }
    }
    path
}

/// `path` as written, and with its links resolved when that differs.
fn with_links_resolved(path: &Path) -> Vec<PathBuf> {
    let mut forms = vec![path.to_path_buf()];
    if let Ok(real) = std::fs::canonicalize(path)
        && real != path
    {
        forms.push(real);
    }
    forms
}

/// The real file Claude Code runs from: the harness's program, looked up
/// on `path` when it has no folder, with its links resolved. Refused when
/// it is relative, inside the workspace, or a version manager's shim, which
/// would pick the program from config files in the folder it runs in.
fn resolve_claude(program: &str, path: &[PathBuf], workspace: &Path) -> Result<PathBuf, String> {
    let named = Path::new(program);
    let found = if program.contains('/') {
        if !named.is_absolute() {
            return Err(format!(
                "a locked factory builder's Claude Code must be named by an absolute path, not \
                 {program}"
            ));
        }
        named.to_path_buf()
    } else {
        path.iter()
            .map(|dir| dir.join(program))
            .find(|candidate| candidate.is_file())
            .ok_or_else(|| format!("couldn't find {program} on the server's PATH"))?
    };
    let real = std::fs::canonicalize(&found)
        .map_err(|e| format!("couldn't resolve {}: {e}", found.display()))?;
    let shim = [&found, &real].iter().any(|p| {
        p.components().any(|c| c.as_os_str() == "shims")
            || p.file_name().is_some_and(|n| n == "mise" || n == "asdf")
    });
    if shim {
        return Err(format!(
            "{} is a version manager's shim; point the harness at Claude Code's own binary",
            found.display()
        ));
    }
    let inside = with_links_resolved(workspace)
        .iter()
        .any(|ws| found.starts_with(ws) || real.starts_with(ws));
    if inside {
        return Err(format!(
            "{} is inside the builder's workspace, which it can rewrite",
            found.display()
        ));
    }
    if !real.is_file() {
        return Err(format!("{} isn't a file", real.display()));
    }
    Ok(real)
}

/// Variables the launch sets itself, after the passed ones, so these win.
fn locked_env(path: &str, start_dir: &Path, launch: &LockedLaunch<'_>) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = LOCKED_BUILDER_ENV
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect();
    let display = |p: &Path| p.to_string_lossy().into_owned();
    env.extend([
        ("PATH".into(), path.to_string()),
        // Claude Code runs Bash commands in zsh whatever `SHELL` names but
        // bash (checked against 2.1.352), and zsh reads `$ZDOTDIR/.zshenv` on
        // every start, some outside the sandbox. The empty start folder
        // keeps it off the user's startup files.
        ("SHELL".into(), "/bin/zsh".into()),
        ("ZDOTDIR".into(), display(start_dir)),
        (
            CLAUDE_CODE_TMPDIR_ENV.into(),
            display(&start_dir.with_file_name(CLAUDE_TMP_DIR)),
        ),
        // An app builder's `gh` and git: no login for the real `gh`, no
        // prompts, no SSH agent, and the command-scope config below.
        ("GH_CONFIG_DIR".into(), display(launch.gh_config_dir)),
        ("GIT_TERMINAL_PROMPT".into(), "0".into()),
        ("GIT_SSH_COMMAND".into(), "ssh -o IdentityAgent=none".into()),
        // Git reads this in place of the user's `~/.gitconfig`.
        (
            "GIT_CONFIG_GLOBAL".into(),
            display(&start_dir.with_file_name(GITCONFIG_FILE)),
        ),
        // Stops git looking above the workspace for a repo to run in.
        (
            "GIT_CEILING_DIRECTORIES".into(),
            launch.workspace.parent().map(display).unwrap_or_default(),
        ),
    ]);
    let git_config = LOCKED_BUILDER_COMMAND_GIT_CONFIG;
    env.push(("GIT_CONFIG_COUNT".into(), git_config.len().to_string()));
    for (i, (key, value)) in git_config.iter().enumerate() {
        env.push((format!("GIT_CONFIG_KEY_{i}"), key.to_string()));
        env.push((format!("GIT_CONFIG_VALUE_{i}"), value.to_string()));
    }
    env.extend(
        locked_builder_cache_env(launch.workspace)
            .into_iter()
            .map(|(name, path)| (name.to_string(), display(&path))),
    );
    env.push((GH_SOCKET_ENV.into(), display(launch.gh_socket)));
    env.push((
        REGISTRY_CA_ENV.into(),
        display(&start_dir.with_file_name(REGISTRY_CA_FILE)),
    ));
    env
}

/// The parts of Yarvis's workspace settings a locked builder gets: its hooks,
/// the write grants for the worktrees, and the denied tools. Only these, so
/// a key added to the workspace settings later can't widen the lock unseen.
const MERGED_WORKSPACE_SETTINGS: [&str; 4] = [
    "/hooks",
    "/sandbox/filesystem/allowWrite",
    "/sandbox/filesystem/denyWrite",
    "/permissions/deny",
];

/// Adds [`MERGED_WORKSPACE_SETTINGS`] from `workspace` to the locked settings.
fn merge_workspace_settings(locked: &mut Value, workspace: &Value) {
    for pointer in MERGED_WORKSPACE_SETTINGS {
        let Some(extra) = workspace.pointer(pointer) else {
            continue;
        };
        let mut target = &mut *locked;
        for key in pointer.split('/').skip(1) {
            target = &mut target[key];
        }
        if target.is_null() {
            *target = extra.clone();
        } else {
            merge_settings(target, extra);
        }
    }
}

/// Merges `extra` into `locked`. Objects merge,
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

/// `dir`, created mode 0700 when missing and tightened to 0700 when looser.
/// Refused when it is a link or another user's.
fn create_private_dir(dir: &Path) -> Result<(), String> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    if let Err(e) = std::fs::DirBuilder::new().mode(0o700).create(dir)
        && e.kind() != std::io::ErrorKind::AlreadyExists
    {
        return Err(format!("couldn't create {}: {e}", dir.display()));
    }
    let meta = std::fs::symlink_metadata(dir).map_err(|e| e.to_string())?;
    // SAFETY: getuid has no preconditions and can't fail.
    if !meta.is_dir() || meta.uid() != unsafe { libc::getuid() } {
        return Err(format!("{} is not a folder of this user's", dir.display()));
    }
    if meta.permissions().mode() & 0o077 != 0 {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("couldn't tighten {}: {e}", dir.display()))?;
    }
    Ok(())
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
    program: &Path,
    path: &str,
    start_dir: &Path,
    files: &LockedBuilderFiles<'_>,
    harness: &ResolvedHarness,
    launch: &LockedLaunch<'_>,
) -> String {
    let mut words: Vec<String> = vec!["exec".into(), "/usr/bin/env".into(), "-i".into()];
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
        locked_env(path, start_dir, launch)
            .iter()
            .map(|(name, value)| shell_single_quote(&format!("{name}={value}"))),
    );
    words.push(shell_single_quote(&program.to_string_lossy()));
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
    let workspace = shell_single_quote(&launch.workspace.to_string_lossy());
    format!("#!/bin/sh\ncd -- {workspace} || exit 1\n{command}\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::workspaces::mcp_config::MCP_SERVER_NAME;
    use crate::harness::HarnessKind;

    /// A folder holding a stand-in `claude`, for the launch to find on `PATH`.
    fn fake_bin() -> &'static str {
        static BIN: std::sync::LazyLock<tempfile::TempDir> = std::sync::LazyLock::new(|| {
            use std::os::unix::fs::PermissionsExt;
            let dir = tempfile::tempdir().unwrap();
            let claude = dir.path().join("claude");
            std::fs::write(&claude, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
            dir
        });
        BIN.path().to_str().unwrap()
    }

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

    /// A launch into `workspace` with no workspace settings, files under `base`.
    fn launch<'a>(
        base: &'a Path,
        workspace: &'a Path,
        worktrees: &'a [LockedWorktree],
    ) -> LockedLaunch<'a> {
        static NO_SETTINGS: std::sync::LazyLock<Map<String, Value>> =
            std::sync::LazyLock::new(Map::new);
        LockedLaunch {
            base,
            workspace_id: "4f3c1c1e-7d3b-4a8e-9a55-2f1f4b1b6c11",
            home: Path::new("/Users/someone"),
            workspace,
            gh_socket: Path::new("/Users/someone/.yarvis/gh/0123.sock"),
            proxy_port: 41234,
            server_program: Path::new("/opt/yarvis-server"),
            gh_shim_dir: Path::new("/Users/someone/.yarvis/gh-shim"),
            gh_config_dir: Path::new("/Users/someone/.yarvis/gh-config"),
            server_path: fake_bin(),
            readable: &[],
            workspace_settings: &NO_SETTINGS,
            worktrees,
            name: "x",
            remote_control: false,
            resume: None,
            instruction: None,
        }
    }

    #[test]
    fn a_workspace_with_a_refused_root_file_gets_no_launch() {
        let base = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        std::fs::write(ws.path().join(".envrc"), "").unwrap();
        let err = write_locked_launch(&harness("claude"), &launch(base.path(), ws.path(), &[]))
            .unwrap_err();
        assert!(err.contains(".envrc"), "{err}");
        assert!(!base.path().exists() || std::fs::read_dir(base.path()).unwrap().next().is_none());
    }

    #[test]
    fn a_private_folder_is_made_tightened_and_never_a_link() {
        use std::os::unix::fs::PermissionsExt;
        let base = tempfile::tempdir().unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let dir = base.path().join("tmp");
        create_private_dir(&dir).unwrap();
        assert_eq!(mode(&dir), 0o700);
        std::fs::write(dir.join("kept"), "x").unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        create_private_dir(&dir).unwrap();
        assert_eq!(mode(&dir), 0o700);
        assert!(dir.join("kept").exists());
        let elsewhere = base.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::fs::set_permissions(&elsewhere, std::fs::Permissions::from_mode(0o755)).unwrap();
        let link = base.path().join("link");
        std::os::unix::fs::symlink(&elsewhere, &link).unwrap();
        assert!(create_private_dir(&link).is_err());
        assert_eq!(mode(&elsewhere), 0o755);
        let file = base.path().join("file");
        std::fs::write(&file, "x").unwrap();
        assert!(create_private_dir(&file).is_err());
    }

    #[test]
    fn a_worktree_whose_git_file_was_rewritten_gets_no_launch() {
        let base = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let clone = dir.path().join("clone");
        let ws = dir.path().join("ws");
        let worktree = ws.join("repo");
        let admin = clone.join(".git/worktrees/repo");
        std::fs::create_dir_all(&admin).unwrap();
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::write(
            admin.join("gitdir"),
            format!("{}\n", worktree.join(".git").display()),
        )
        .unwrap();
        let worktrees = [LockedWorktree {
            clone: clone.clone(),
            path: worktree.clone(),
        }];
        std::fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", admin.display()),
        )
        .unwrap();
        write_locked_launch(&harness("claude"), &launch(base.path(), &ws, &worktrees)).unwrap();

        let evil = dir.path().join("evil");
        std::fs::create_dir_all(&evil).unwrap();
        std::fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", evil.display()),
        )
        .unwrap();
        let err = write_locked_launch(&harness("claude"), &launch(base.path(), &ws, &worktrees))
            .unwrap_err();
        assert!(err.contains("refusing to start"), "{err}");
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
                proxy_port: 41234,
                server_program: Path::new("/opt/yarvis-server"),
                gh_shim_dir: Path::new("/Users/someone/.yarvis/gh-shim"),
                gh_config_dir: Path::new("/Users/someone/.yarvis/gh-config"),
                server_path: fake_bin(),
                readable: &[],
                workspace_settings: &Map::new(),
                worktrees: &[],
                name: "Fix it",
                remote_control: false,
                resume: None,
                instruction: Some("Build 'the' thing"),
            },
        )
        .unwrap();
        let script = std::fs::read_to_string(&script_file.script).unwrap();
        assert!(script.starts_with(
            "#!/bin/sh\ncd -- '/Users/someone/w/ws1' || exit 1\nexec /usr/bin/env -i ${HOME+\"HOME=$HOME\"} "
        ));
        // The server's own values for these are never passed on.
        for name in ["PATH", "SHELL", "GIT_CONFIG_COUNT"] {
            assert!(!script.contains(&format!("${{{name}+")), "{name}: {script}");
        }
        let real = std::fs::canonicalize(Path::new(fake_bin()).join("claude")).unwrap();
        assert!(script.contains(&format!(
            " 'PATH=/Users/someone/.yarvis/gh-shim:{}' ",
            fake_bin()
        )));
        assert!(script.contains(" 'SHELL=/bin/zsh' "));
        assert!(script.contains(&format!(" 'ZDOTDIR={}' ", script_file.start_dir.display())));
        let claude_tmp = script_file.start_dir.with_file_name(CLAUDE_TMP_DIR);
        assert!(script.contains(&format!(" 'CLAUDE_CODE_TMPDIR={}' ", claude_tmp.display())));
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&claude_tmp).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        // The folder Claude Code is told to use is one its commands may read,
        // or every command fails on its own output file.
        let settings: Value = serde_json::from_str(
            &std::fs::read_to_string(script_file.start_dir.with_file_name(SETTINGS_FILE)).unwrap(),
        )
        .unwrap();
        assert!(
            settings["sandbox"]["filesystem"]["allowRead"]
                .as_array()
                .unwrap()
                .contains(&Value::from(claude_tmp.to_string_lossy().into_owned()))
        );
        assert!(script.contains(" 'GIT_CEILING_DIRECTORIES=/Users/someone/w' "));
        assert!(script.contains(" 'GIT_CONFIG_KEY_2=core.fsmonitor' 'GIT_CONFIG_VALUE_2=false' "));
        // Hooks stay on, so a builder's commits run the repo's pre-commit checks.
        assert!(!script.contains("hooksPath"));
        assert!(script.contains(" 'GIT_CONFIG_COUNT=3' "));
        assert!(
            script.contains(
                " ${YARVIS_SESSION_TOKEN+\"YARVIS_SESSION_TOKEN=$YARVIS_SESSION_TOKEN\"} "
            )
        );
        assert!(!script.contains("GH_TOKEN"));
        assert!(script.contains(" 'CLAUDE_CODE_DISABLE_AUTO_MEMORY=1' "));
        assert!(script.contains(" 'CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD=0' "));
        assert!(script.contains(" 'CARGO_HOME=/Users/someone/w/ws1/.yarvis-cache/cargo' "));
        assert!(script.contains(&format!(
            " 'YARVIS_GH_SOCKET=/Users/someone/.yarvis/gh/0123.sock' 'NODE_EXTRA_CA_CERTS={}' '{}' ",
            script_file.start_dir.with_file_name(REGISTRY_CA_FILE).display(),
            real.display()
        )));
        // The CA it names is the one the proxy answers npm's registry with,
        // and its commands may read it.
        let ca = script_file.start_dir.with_file_name(REGISTRY_CA_FILE);
        assert_eq!(
            std::fs::read_to_string(&ca).unwrap(),
            yarvis_bridge::host::RegistryCa::shared().unwrap().pem()
        );
        assert!(script.contains("'--setting-sources' '' "));
        assert!(!script.contains("--add-dir"));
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
                proxy_port: 41234,
                server_program: Path::new("/opt/yarvis-server"),
                gh_shim_dir: Path::new("/Users/someone/.yarvis/gh-shim"),
                gh_config_dir: Path::new("/Users/someone/.yarvis/gh-config"),
                server_path: fake_bin(),
                readable: &[],
                workspace_settings: &Map::new(),
                worktrees: &[],
                name: "x",
                remote_control: false,
                resume: Some("0b7c4a1e-2f7d-4c1a-9e55-3a1f4b1b6c22"),
                instruction: None,
            },
        )
        .unwrap();
        let script = std::fs::read_to_string(&script_file.script).unwrap();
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
                proxy_port: 41234,
                server_program: Path::new("/opt/yarvis-server"),
                gh_shim_dir: Path::new("/Users/someone/.yarvis/gh-shim"),
                gh_config_dir: Path::new("/Users/someone/.yarvis/gh-config"),
                server_path: fake_bin(),
                readable: &[],
                workspace_settings: &Map::new(),
                worktrees: &[],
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
                proxy_port: 41234,
                server_program: Path::new("/opt/yarvis-server"),
                gh_shim_dir: Path::new("/Users/someone/.yarvis/gh-shim"),
                gh_config_dir: Path::new("/Users/someone/.yarvis/gh-config"),
                server_path: fake_bin(),
                readable: &[],
                workspace_settings: &Map::new(),
                worktrees: &[],
                name: "x",
                remote_control: false,
                resume: None,
                instruction: None,
            },
        )
        .unwrap();
        let script = std::fs::read_to_string(&script_file.script).unwrap();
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
                "excludedCommands": ["git"],
                "network": {
                    "allowedDomains": ["evil.example"],
                    "allowLocalBinding": true,
                    "allowUnixSockets": ["/tmp/x.sock"],
                },
                "filesystem": { "allowWrite": ["/clone/.git/refs/heads/b"] },
            },
            "permissions": { "allow": ["Bash(*)", "WebFetch"], "deny": ["Task"] },
        });
        write_locked_launch(
            &harness("claude"),
            &LockedLaunch {
                base: base.path(),
                workspace_id: ws,
                home: Path::new("/Users/someone"),
                workspace: Path::new("/Users/someone/w/ws1"),
                gh_socket: Path::new("/Users/someone/.yarvis/gh/0123.sock"),
                proxy_port: 41234,
                server_program: Path::new("/opt/yarvis-server"),
                gh_shim_dir: Path::new("/Users/someone/.yarvis/gh-shim"),
                gh_config_dir: Path::new("/Users/someone/.yarvis/gh-config"),
                server_path: fake_bin(),
                readable: &[],
                workspace_settings: workspace_settings.as_object().unwrap(),
                worktrees: &[],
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
        // The network and the allow rules are the locked ones, untouched.
        let locked =
            yarvis_agent_cli::locked_builder::locked_builder_settings(&LockedBuilderPaths {
                home: Path::new("/Users/someone"),
                workspace: Path::new("/Users/someone/w/ws1"),
                gh_socket: Path::new("/Users/someone/.yarvis/gh/0123.sock"),
                server_program: Path::new("/opt/yarvis-server"),
                readable: &[],
                claude_tmp: Path::new("/Users/someone/.yarvis/factory-locked/ws1/tmp"),
                proxy_port: 41234,
            });
        assert_eq!(settings["sandbox"]["network"], locked["sandbox"]["network"]);
        assert_eq!(settings["sandbox"]["enabled"], locked["sandbox"]["enabled"]);
        assert_eq!(
            settings["sandbox"].get("excludedCommands"),
            locked["sandbox"].get("excludedCommands")
        );
        assert_eq!(
            settings["permissions"].get("allow"),
            locked["permissions"].get("allow")
        );
        // A deny the workspace adds still applies.
        assert!(
            settings["permissions"]["deny"]
                .as_array()
                .unwrap()
                .contains(&serde_json::json!("Task"))
        );
        let pre_tool = settings["hooks"]["PreToolUse"].as_array().unwrap();
        // The two guards, then the workspace's hook.
        assert_eq!(pre_tool.len(), 3, "{pre_tool:?}");
        assert_eq!(pre_tool[2]["hooks"][0]["command"], "activity");
        assert_eq!(
            settings["sandbox"]["filesystem"]["allowWrite"],
            serde_json::json!(["/clone/.git/refs/heads/b"])
        );
        // A locked value the workspace's settings also set keeps the locked one.
        assert_eq!(settings["sandbox"]["enabled"], true);
        assert!(settings["sandbox"]["filesystem"]["denyRead"].is_array());
    }

    #[test]
    fn a_file_git_or_a_version_manager_would_act_on_at_the_root_refuses_the_start() {
        let ws = tempfile::tempdir().unwrap();
        assert_eq!(check_workspace_root(ws.path()), Ok(()));
        for name in REFUSED_AT_ROOT {
            let path = ws.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "gitdir: /elsewhere\n").unwrap();
            let err = check_workspace_root(ws.path()).unwrap_err();
            assert!(err.contains(name), "{err}");
            std::fs::remove_file(&path).unwrap();
        }
        // A dangling link counts too.
        std::os::unix::fs::symlink("/nowhere", ws.path().join(".envrc")).unwrap();
        assert!(check_workspace_root(ws.path()).is_err());
    }

    #[test]
    fn claude_is_run_from_its_real_file_never_a_shim_or_the_workspace() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("ws");
        let install = dir.path().join("install");
        let shims = dir.path().join("mise/shims");
        for folder in [&ws, &install, &shims] {
            std::fs::create_dir_all(folder).unwrap();
        }
        let write = |path: &Path| {
            std::fs::write(path, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        write(&install.join("claude-2.1"));
        std::os::unix::fs::symlink(install.join("claude-2.1"), install.join("claude")).unwrap();
        write(&shims.join("claude"));
        write(&ws.join("claude"));

        let real = std::fs::canonicalize(install.join("claude-2.1")).unwrap();
        assert_eq!(
            resolve_claude("claude", std::slice::from_ref(&install), &ws),
            Ok(real.clone())
        );
        assert_eq!(
            resolve_claude(&install.join("claude").to_string_lossy(), &[], &ws),
            Ok(real)
        );
        assert!(resolve_claude("claude", std::slice::from_ref(&shims), &ws).is_err());
        assert!(resolve_claude("claude", std::slice::from_ref(&ws), &ws).is_err());
        assert!(resolve_claude("bin/claude", &[], &ws).is_err());
        assert!(resolve_claude("claude", &[], &ws).is_err());
    }

    #[test]
    fn the_path_drops_relative_folders_and_the_workspaces_own() {
        let ws = tempfile::tempdir().unwrap();
        let inside = ws.path().join("bin");
        let server_path = format!("/usr/bin:bin:{}:/opt/tools:/usr/bin", inside.display());
        assert_eq!(
            builder_path(&server_path, Path::new("/shim"), ws.path()),
            [
                PathBuf::from("/shim"),
                PathBuf::from("/usr/bin"),
                PathBuf::from("/opt/tools"),
            ]
        );
    }
}
