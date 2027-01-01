//! PTY sessions: the Terminal tab's shells and each workspace's agent session.
//!
//! Each session owns a real shell spawned through a PTY and lives in the
//! server, independent of any client. Clients attach by a stable id over
//! `/api/pty/{id}` ([`ws`]) and get the scrollback plus every byte after it,
//! so switching tabs, reloading the page, or watching from a second device
//! doesn't touch the shell. An agent team's teammates are the exception: their
//! terminals belong to tmux ([`tmux`]). The features type into sessions only through
//! [`PtyManager::send_session_instruction`] and
//! [`PtyManager::send_session_slash_command`].
//!
//! Everything here blocks (opening a PTY, reading the secrets store), so async
//! callers go through `spawn_blocking`.

pub mod core;
mod egress_proxy;
mod env;
mod gh_socket;
mod guards;
mod locked;
pub mod process;
mod review;
pub mod session;
pub mod tmux;
pub mod ws;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use portable_pty::{CommandBuilder, native_pty_system};
use serde::Serialize;

use crate::agent_policy::{
    agent_command_env, merge_allowed_slash_commands, resolve_agent_command, resolve_agent_name,
    resolve_max_sessions,
};
use crate::config::SshAgentConfig;
use crate::disk;
use crate::events::EventLog;
use crate::harness::{self, HarnessSummary, ResolvedHarness};
use crate::secret_blob::SecretBlob;
use crate::settings::SettingsStore;

pub use env::SessionAccess;
use env::{harness_token, session_env, shared_cargo_target_dir, ssh_auth_sock};
pub(crate) use env::{hmac_sha256_hex, session_token};
pub(crate) use guards::{MAX_INSTRUCTION_CHARS, sanitize_prompt_text};
use guards::{
    agent_launch_command, check_remote_control, check_resume, prepare_instruction,
    prepare_slash_command, shell_single_quote,
};
pub use review::review_session_id;
pub(crate) use review::review_shell_id;
use review::{
    REVIEW_PROMPT_FILE, REVIEW_SESSION_GUARDRAIL, REVIEW_SESSION_REPO_CONFIG_NOTE,
    REVIEW_SETTINGS_FILE, check_review_spawn, exec_claude_program, refuse_plain_review_session,
    review_files_dir, review_launch_command, review_settings_with_dirs, write_review_file,
};
use session::{Limits, Session, Size, Start, lock};

pub use egress_proxy::{EgressProxy, open as open_egress_proxy};
pub use gh_socket::{
    GH_SOCKET_DIR, GH_SOCKET_ENV, GhReadSocket, open as open_gh_read_socket,
    sweep_stale as sweep_stale_gh_sockets,
};
pub use locked::{
    FactoryBuilder, LOCKED_BUILDER_DIR, LOCKED_BUILDER_PASSED_ENV, LockedWorkspace, LockedWorktree,
};

/// Upper bound on per-session captured output, in bytes. Older output is
/// dropped from the front once exceeded so memory stays bounded.
pub const MAX_SCROLLBACK: usize = 1024 * 1024;

/// Most bytes one write may carry. Bounds what a single request or message
/// can shove at a shell. A client can still send many, so this is an extra
/// layer, not a defense on its own.
pub const MAX_WRITE_BYTES: usize = 64 * 1024;

/// Events queued per attached client before it is resynced from scrollback.
const CLIENT_QUEUE: usize = 256;

/// How long to wait between typing an instruction and pressing Enter. Claude
/// Code reads text that arrives in one burst as a paste, and a carriage return
/// inside a paste becomes a newline in the prompt rather than a submit. The
/// pause lets the paste settle so the Enter arrives as its own keypress. The
/// value is a margin chosen by hand, not a measured threshold.
const INSTRUCTION_SUBMIT_DELAY: Duration = Duration::from_millis(250);

/// The argument that makes this binary a factory builder's token-free `gh`:
/// it sends the read to the session listener and prints the answer.
pub const GITHUB_READ_ARG: &str = "github-read";

/// The folder, under the settings folder's `bin`, holding the factory's `gh`
/// shim.
pub const FACTORY_GH_SHIM_DIR: &str = "factory-github";

/// The empty folder, beside `settings.json`, that a factory builder's
/// `GH_CONFIG_DIR` points at, so the real `gh` finds no stored login.
pub const FACTORY_GH_CONFIG_DIR: &str = "factory-gh-config";

/// What a factory builder on a repo that uses the GitHub App identity runs
/// before its launch command, so its shell holds as little of the user's
/// GitHub access as Yarvis can take away:
///
/// - `PATH` starts with the folder holding the `gh` shim, which holds no
///   token and sends allowlisted reads to the server;
/// - `GH_CONFIG_DIR` is an empty folder, so the real `gh` run by path finds
///   no login;
/// - no SSH agent, and git runs ssh with no agent, so a push can't use the
///   user's keys through it;
/// - git has no credential helper and never prompts;
/// - commits aren't signed, so the user's key never signs a builder's work:
///   the engine publishes it as commits GitHub signs.
///
/// Typed after the login shell's profile has run, since the profile can set
/// `PATH` or `SSH_AUTH_SOCK` again. The whole line runs under `/bin/sh -c`
/// with each step chained by `&&`, so a login shell that isn't POSIX (fish,
/// say) can't skip a step and still start the agent. Commands the session
/// runs can still set any of these back; the shell only starts without them.
fn factory_app_launch_line(shim_dir: &Path, gh_config_dir: &Path, command: &str) -> String {
    let script = format!(
        "unset SSH_AUTH_SOCK GH_TOKEN GITHUB_TOKEN && export GH_CONFIG_DIR={config} \
         GIT_TERMINAL_PROMPT=0 GIT_SSH_COMMAND='ssh -o IdentityAgent=none' \
         GIT_CONFIG_COUNT=2 GIT_CONFIG_KEY_0=commit.gpgsign GIT_CONFIG_VALUE_0=false \
         GIT_CONFIG_KEY_1=credential.helper GIT_CONFIG_VALUE_1= && \
         export PATH={shim}:\"$PATH\" && exec env {command}",
        config = shell_single_quote(&gh_config_dir.to_string_lossy()),
        shim = shell_single_quote(&shim_dir.to_string_lossy()),
    );
    format!("/bin/sh -c {}", shell_single_quote(&script))
}

/// Variable carrying an agent session's harness id into its shell.
const AGENT_HARNESS_ENV: &str = "YARVIS_AGENT_HARNESS";
/// Variable carrying `harness_token` for that id.
const AGENT_HARNESS_TOKEN_ENV: &str = "YARVIS_AGENT_HARNESS_TOKEN";

/// Which harness an agent session runs, kept for as long as the session lives
/// so a later check judges it against what was launched there rather than
/// whatever the default has since become.
#[derive(Clone)]
pub struct SessionAgent {
    harness_id: String,
    harness_name: String,
    /// The launch command's program; what the foreground check compares
    /// against when no registered pid matches.
    program: Option<String>,
    /// A factory builder running in its build container: the PTY's own
    /// child is the `container exec` that runs it (see
    /// [`PtyManager::spawn_container_claude_session`]).
    in_container: bool,
}

/// Parameters for spawning a session.
struct SpawnSpec {
    size: Size,
    cwd: Option<String>,
    /// Typed into the fresh shell to run once on startup (e.g. launching `claude`).
    initial_command: Option<String>,
    /// Run in place of the shell, as argv, with only `TERM`, `HOME` and
    /// `PATH` in its environment.
    program: Option<Vec<String>>,
    /// Drop `ANTHROPIC_API_KEY` from the inherited env so a Claude Code session
    /// uses the user's subscription login (Remote Control does not support
    /// API-key auth). A harness that sets the key itself still gets it: its
    /// variables are applied after the strip.
    strip_provider_secrets: bool,
    /// Give the shell no SSH agent, for a factory builder that must not push
    /// with the user's keys.
    no_ssh_agent: bool,
    /// The harness an agent session runs and the environment it adds. `None`
    /// for a plain terminal.
    agent: Option<SpawnAgent>,
    /// Stream offset the new session's capture starts counting from. Non-zero
    /// only when this spawn replaces a dead session under the same id, so a
    /// client resuming from the dead session's last offset carries on into
    /// the new one rather than being told it lost bytes.
    start_offset: u64,
    /// A locked builder's `gh` socket and proxy, kept open until the shell
    /// exits.
    listeners: Option<BuilderListeners>,
    /// Run this program, in its own folder, instead of the login shell, for
    /// a locked builder: the shell's startup and prompt act on the folder
    /// they open in, outside any sandbox.
    direct: Option<DirectStart>,
}

/// The user's own login shell, with nothing typed into it.
fn plain_shell(size: Size, cwd: Option<String>, start_offset: u64) -> SpawnSpec {
    SpawnSpec {
        size,
        cwd,
        initial_command: None,
        program: None,
        strip_provider_secrets: false,
        no_ssh_agent: false,
        agent: None,
        start_offset,
        listeners: None,
        direct: None,
    }
}

/// What a locked builder's session reaches Yarvis and the network through.
struct BuilderListeners {
    _gh: gh_socket::GhReadSocket,
    _egress: egress_proxy::EgressProxy,
}

/// A program a session runs in place of the login shell.
struct DirectStart {
    argv: Vec<String>,
    cwd: PathBuf,
}

/// What an agent session's spawn needs from its harness.
struct SpawnAgent {
    identity: SessionAgent,
    /// The harness's plain and secret variables. Set before the server's
    /// session variables, so a harness variable can't override them.
    env: Vec<(String, String)>,
}

/// How sessions are spawned. The server sets only `path`, from `server.toml`;
/// the rest are knobs tests turn, and their defaults are what the server runs
/// with.
#[derive(Clone, Debug)]
pub struct PtyOptions {
    /// The shell every session runs. `None` means `$SHELL`, else `/bin/zsh`.
    pub shell: Option<String>,
    /// The `PATH` every shell starts with (`[server] path`). `None` means the
    /// server's own.
    pub path: Option<String>,
    pub scrollback_cap: usize,
    pub client_queue: usize,
    /// How long one WebSocket send may block before the client is dropped.
    pub send_timeout: Duration,
    /// The pause between an agent send's text and its Enter. See
    /// [`INSTRUCTION_SUBMIT_DELAY`].
    pub submit_delay: Duration,
    /// `TMUX_TMPDIR` for finding agent teams' tmux servers. `None` means the
    /// server's own.
    pub tmux_tmpdir: Option<PathBuf>,
}

impl Default for PtyOptions {
    fn default() -> Self {
        Self {
            shell: None,
            path: None,
            scrollback_cap: MAX_SCROLLBACK,
            client_queue: CLIENT_QUEUE,
            send_timeout: Duration::from_secs(10),
            submit_delay: INSTRUCTION_SUBMIT_DELAY,
            tmux_tmpdir: None,
        }
    }
}

impl PtyOptions {
    fn limits(&self) -> Limits {
        Limits {
            scrollback_cap: self.scrollback_cap,
            client_queue: self.client_queue,
        }
    }
}

/// Every PTY session, and what spawning one needs.
#[derive(Clone)]
pub struct PtyManager {
    inner: Arc<Inner>,
}

struct Inner {
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    settings: SettingsStore,
    secrets: SecretBlob,
    events: EventLog,
    ssh_agent: SshAgentConfig,
    /// The server ssh-agent's socket path. See [`PtyManager::set_server_ssh_agent`].
    server_ssh_agent: RwLock<Option<PathBuf>>,
    session: SessionAccess,
    options: PtyOptions,
    teams: tmux::Teams,
    next_client: AtomicU64,
    /// See [`PtyManager::set_free_space_check`].
    free_space_check: AtomicBool,
    /// Held across a locked builder's spawn, from the check that no session
    /// holds its id to the insert. Its files are shared per workspace, so a
    /// spawn that loses the race would otherwise leave them naming its own
    /// socket, which is removed with it.
    locked_spawn: Mutex<()>,
}

/// The harness a live agent session runs, so its tab is titled after it.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionHarness {
    id: String,
    name: String,
}

/// What [`PtyManager::headless_harness`] answers: which CLI it is, its program, and its environment.
pub struct HeadlessHarness {
    pub kind: harness::HarnessKind,
    pub program: String,
    pub env: Vec<(String, String)>,
}

/// One row of `GET /api/pty`.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PtySessionRow {
    pub id: String,
    pub kind: &'static str,
    /// The workspace its id names, for a workspace's agent or one of its panes.
    pub workspace_id: Option<String>,
    pub cwd: Option<String>,
    /// The harness an agent session was launched with; `None` for a shell.
    pub harness: Option<SessionHarness>,
    pub started_at: i64,
    pub running: bool,
    pub exit_code: Option<u32>,
    /// Clients attached now.
    pub attached: usize,
}

/// What a session id says it is: a workspace's agent (`ws-claude:`), a review
/// workspace's Ask Claude session (`review-claude:`), or a shell.
fn session_kind(id: &str) -> &'static str {
    if id.starts_with("ws-claude:") {
        "agent"
    } else if review::is_review_session(id) {
        "review"
    } else {
        "shell"
    }
}

/// `GET /api/pty`: the sessions a terminal device can attach to at
/// `/api/pty/{id}`.
pub async fn list_route(
    axum::extract::State(state): axum::extract::State<crate::AppState>,
    _: crate::auth::Authed<crate::auth::Terminal>,
) -> axum::Json<serde_json::Value> {
    axum::Json(serde_json::json!({ "sessions": state.pty.list() }))
}

/// The workspace (or review workspace) a session id names.
fn session_workspace_id(id: &str) -> Option<&str> {
    env::attention_workspace_id(id).or_else(|| {
        id.strip_prefix(review::REVIEW_CLAUDE_PREFIX)
            .filter(|rest| !rest.is_empty())
    })
}

impl From<&SessionAgent> for SessionHarness {
    fn from(agent: &SessionAgent) -> Self {
        Self {
            id: agent.harness_id.clone(),
            name: agent.harness_name.clone(),
        }
    }
}

/// The agent a workspace surfaces: the default harness's tab title and base
/// command, plus every harness a session can be started with.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentConfig {
    name: String,
    command: String,
    harnesses: Vec<HarnessSummary>,
    default_harness: String,
}

impl PtyManager {
    pub fn new(
        settings: SettingsStore,
        secrets: SecretBlob,
        events: EventLog,
        ssh_agent: SshAgentConfig,
        session: SessionAccess,
        options: PtyOptions,
    ) -> Self {
        let teams = tmux::Teams::new(
            options.path.clone(),
            options.tmux_tmpdir.clone(),
            options.limits(),
        );
        Self {
            inner: Arc::new(Inner {
                teams,
                sessions: Mutex::new(HashMap::new()),
                settings,
                secrets,
                events,
                ssh_agent,
                server_ssh_agent: RwLock::new(None),
                session,
                options,
                next_client: AtomicU64::new(0),
                free_space_check: AtomicBool::new(true),
                locked_spawn: Mutex::new(()),
            }),
        }
    }

    pub fn secrets(&self) -> &SecretBlob {
        &self.inner.secrets
    }

    /// Whether a new agent session waits for free disk space (see
    /// [`crate::disk`]). On unless turned off; tests turn it off, since a
    /// runner's disk says nothing about the code under test.
    pub fn set_free_space_check(&self, on: bool) {
        self.inner.free_space_check.store(on, Ordering::Relaxed);
    }

    pub fn options(&self) -> &PtyOptions {
        &self.inner.options
    }

    /// The port and tokens sessions are given to reach the server.
    pub fn session_access(&self) -> &SessionAccess {
        &self.inner.session
    }

    /// Sets the server ssh-agent's socket path, used when `ssh_agent.enabled`
    /// is on. The path is fixed and the socket comes and goes with the vault,
    /// so a shell started while locked can sign once it unlocks.
    pub fn set_server_ssh_agent(&self, socket: Option<PathBuf>) {
        *self
            .inner
            .server_ssh_agent
            .write()
            .unwrap_or_else(|e| e.into_inner()) = socket;
    }

    /// The terminals of agent teams' split-pane teammates.
    pub fn teams(&self) -> &tmux::Teams {
        &self.inner.teams
    }

    pub(crate) fn next_client_id(&self) -> u64 {
        self.inner.next_client.fetch_add(1, Ordering::SeqCst) + 1
    }

    fn get(&self, id: &str) -> Option<Arc<Session>> {
        lock(&self.inner.sessions).get(id).cloned()
    }

    /// Refuses a new agent session while the disk holding its folder, or the
    /// temp folder, is under the critical free-space threshold. Read on each
    /// launch, so space freed (or a threshold changed) applies to the next one.
    /// `cwd` is `None` for a session with no folder on this Mac.
    fn check_free_space(&self, cwd: Option<&str>) -> Result<(), String> {
        let thresholds = disk::Thresholds::from_settings(&self.inner.settings.snapshot());
        if !self.inner.free_space_check.load(Ordering::Relaxed) || thresholds.critical_bytes == 0 {
            return Ok(());
        }
        let paths: Vec<PathBuf> = cwd
            .map(PathBuf::from)
            .into_iter()
            .chain([std::env::temp_dir()])
            .collect();
        let volumes = disk::volumes_of(&paths);
        disk::critical_refusal(&volumes, thresholds).map_or(Ok(()), Err)
    }

    fn max_sessions(&self) -> usize {
        resolve_max_sessions(self.inner.settings.snapshot().max_pty_sessions)
    }

    /// The configured (or default) base command a workspace's agent is
    /// launched from, read on each use so a change applies to the next session.
    fn agent_command(&self) -> String {
        resolve_agent_command(
            agent_command_env(),
            self.inner.settings.snapshot().agent_command,
        )
    }

    /// The built-in harness, the stored ones, and the stored default id, as
    /// they are stored on disk.
    fn harness_settings(&self) -> (ResolvedHarness, Vec<harness::AgentHarness>, Option<String>) {
        let settings = self.inner.settings.snapshot();
        (
            harness::builtin(
                resolve_agent_name(settings.agent_name.clone()),
                resolve_agent_command(agent_command_env(), settings.agent_command),
            ),
            settings.agent_harnesses.unwrap_or_default(),
            settings.default_agent_harness,
        )
    }

    /// The harness `requested` names, or the default.
    fn resolve_harness(&self, requested: Option<&str>) -> Result<ResolvedHarness, String> {
        let (builtin, stored, default_id) = self.harness_settings();
        harness::resolve(builtin, &stored, default_id.as_deref(), requested)
    }

    /// The harness a launch runs (`requested` when given, otherwise the
    /// default) and the full environment it gets: its plain variables plus its
    /// secret ones. The secrets are read here, at launch, so the secret store
    /// is only touched for a harness that declares some.
    fn launch_harness(
        &self,
        requested: Option<&str>,
    ) -> Result<(ResolvedHarness, Vec<(String, String)>), String> {
        let harness = self.resolve_harness(requested)?;
        let mut env = harness.env.clone();
        if !harness.secret_env.is_empty() {
            let root = self.inner.secrets.read_root()?;
            env.extend(harness::secret_env_from_root(&root, &harness)?);
        }
        Ok((harness, env))
    }

    /// The kind, program and full environment, secrets included, a headless
    /// run uses for harness `id`. See [`harness::headless_run_env`].
    pub fn headless_harness(&self, id: &str) -> Result<HeadlessHarness, String> {
        let (builtin, stored, default_id) = self.harness_settings();
        let harness = harness::resolve(builtin, &stored, default_id.as_deref(), Some(id))?;
        let (program, env) =
            harness::headless_run_env(&harness, || self.inner.secrets.read_root())?;
        Ok(HeadlessHarness {
            kind: harness.kind,
            program,
            env,
        })
    }

    /// Refuses a harness the feature code names on the assistant's behalf that
    /// the user hasn't allowed it to start. See
    /// [`harness::check_assistant_may_launch`].
    pub fn check_feature_harness(
        &self,
        requested: Option<&str>,
        resuming: bool,
    ) -> Result<(), String> {
        let (builtin, stored, default_id) = self.harness_settings();
        harness::check_assistant_may_launch(
            builtin,
            &stored,
            default_id.as_deref(),
            requested,
            resuming,
        )
    }

    /// Returns the configured agent harnesses, so a client's own launches use
    /// the same commands the server's own launches are built from and label the
    /// tab the same way.
    pub fn agent_config(&self) -> AgentConfig {
        let (builtin, stored, default_id) = self.harness_settings();
        let harnesses = harness::all(builtin, &stored);
        let default_harness = harness::default_id(&stored, default_id.as_deref());
        let default = harnesses
            .iter()
            .find(|h| h.id == default_harness)
            .unwrap_or(&harnesses[0]);
        AgentConfig {
            name: default.name.clone(),
            command: default.command.clone(),
            default_harness,
            harnesses: harnesses.iter().map(Into::into).collect(),
        }
    }

    /// Spawns a shell in a new PTY. It opens in `spec.cwd` when given (e.g. a
    /// workspace folder), otherwise in `$HOME`.
    fn spawn_session(
        &self,
        id: &str,
        spec: &SpawnSpec,
        listeners: Option<BuilderListeners>,
    ) -> Result<Arc<Session>, String> {
        let pair = native_pty_system()
            .openpty(spec.size.pty())
            .map_err(|e| e.to_string())?;
        if let Some(argv) = &spec.program {
            let cmd = self.program_command(argv)?;
            let child = pair.slave.spawn_command(cmd).map_err(|e| e.to_string())?;
            return self.start_session(id, spec, pair, child, listeners);
        }

        let mut cmd = match &spec.direct {
            Some(direct) => {
                let mut cmd = CommandBuilder::new(&direct.argv[0]);
                cmd.args(&direct.argv[1..]);
                cmd
            }
            None => CommandBuilder::new(
                self.inner
                    .options
                    .shell
                    .clone()
                    .or_else(|| std::env::var("SHELL").ok())
                    .unwrap_or_else(|| "/bin/zsh".to_string()),
            ),
        };
        cmd.env("TERM", "xterm-256color");
        if let Some(path) = &self.inner.options.path {
            cmd.env("PATH", path);
        }
        let server_agent = self
            .inner
            .server_ssh_agent
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        match ssh_auth_sock(
            &self.inner.ssh_agent,
            server_agent.as_deref(),
            std::env::var_os("SSH_AUTH_SOCK"),
        ) {
            Some(socket) if !spec.no_ssh_agent => cmd.env("SSH_AUTH_SOCK", socket),
            _ => cmd.env_remove("SSH_AUTH_SOCK"),
        }
        if spec.strip_provider_secrets {
            cmd.env_remove("ANTHROPIC_API_KEY");
        }
        // The server's own database URL, which reaches its account and device
        // tables. A shell's rc files can still set one; this only stops the
        // server handing over its own.
        cmd.env_remove(crate::database_url::ENV_VAR);
        // Before the harness's variables, so a harness that names its own
        // build folder keeps it.
        if let Some(dir) =
            shared_cargo_target_dir(id, self.inner.settings.snapshot().shared_cargo_target_dir)
        {
            cmd.env("CARGO_TARGET_DIR", dir);
        }
        // After the strip, so a harness that sets its own provider key keeps it.
        if let Some(agent) = &spec.agent {
            for (key, value) in &agent.env {
                cmd.env(key, value);
            }
            // Read back by the SessionStart hook, so a relaunch after a restart
            // resumes with the harness the session started with. Signed below,
            // once the signing key is in reach.
            cmd.env(AGENT_HARNESS_ENV, &agent.identity.harness_id);
        }
        // Every session the UI can show carries the session listener's port
        // and the two scoped tokens, so whatever runs in it can post to the
        // ingest endpoint (keyed by this exact PTY id) and call the MCP
        // endpoint. The signing key only signs tokens and never reaches it.
        let access = &self.inner.session;
        if let Some(port) = access.port.get() {
            let tokens = &access.tokens;
            for (key, value) in session_env(
                id,
                port,
                &tokens.attention,
                &tokens.signing_key,
                Some(&tokens.mcp),
            ) {
                cmd.env(key, value);
            }
            // Without it, anything running in the terminal could register the
            // session under another saved harness and have it relaunched with
            // that one after a restart.
            if let Some(agent) = &spec.agent {
                cmd.env(
                    AGENT_HARNESS_TOKEN_ENV,
                    harness_token(&tokens.signing_key, id, &agent.identity.harness_id),
                );
            }
        }
        if let Some(direct) = &spec.direct {
            cmd.cwd(&direct.cwd);
        } else if let Some(dir) = spec
            .cwd
            .clone()
            .filter(|d| !d.is_empty())
            .or_else(|| std::env::var("HOME").ok())
        {
            cmd.cwd(dir);
        }

        let child = pair.slave.spawn_command(cmd).map_err(|e| e.to_string())?;
        self.start_session(id, spec, pair, child, listeners)
    }

    /// `argv` run directly, with no shell, the server's variables or the
    /// session tokens: whatever it needs comes in its own arguments.
    fn program_command(&self, argv: &[String]) -> Result<CommandBuilder, String> {
        let (program, args) = argv.split_first().ok_or("no program to run")?;
        let mut cmd = CommandBuilder::new(program);
        cmd.args(args);
        cmd.env_clear();
        cmd.env("TERM", "xterm-256color");
        let home = std::env::var_os("HOME");
        if let Some(home) = &home {
            cmd.env("HOME", home);
            cmd.cwd(home);
        }
        match &self.inner.options.path {
            Some(path) => cmd.env("PATH", path),
            None => {
                if let Some(path) = std::env::var_os("PATH") {
                    cmd.env("PATH", path);
                }
            }
        }
        Ok(cmd)
    }

    fn start_session(
        &self,
        id: &str,
        spec: &SpawnSpec,
        pair: portable_pty::PtyPair,
        child: Box<dyn portable_pty::Child + Send + Sync>,
        listeners: Option<BuilderListeners>,
    ) -> Result<Arc<Session>, String> {
        let events = self.inner.events.clone();
        let manager = Arc::downgrade(&self.inner);
        let runtime = tokio::runtime::Handle::try_current().ok();
        let session_id = id.to_string();
        Session::start(
            pair,
            child,
            Start {
                size: spec.size,
                start_offset: spec.start_offset,
                initial_command: spec.initial_command.clone(),
                agent: spec.agent.as_ref().map(|a| a.identity.clone()),
                cwd: spec.cwd.clone().filter(|d| !d.is_empty()),
                limits: self.inner.options.limits(),
                on_exit: Box::new(move |session, code| {
                    // The builder's gh socket and proxy go with its shell.
                    drop(listeners);
                    // A spawn that lost a race for its id never held it, so its
                    // exit says nothing about the session clients see there.
                    let held = manager.upgrade().is_some_and(|inner| {
                        lock(&inner.sessions)
                            .get(&session_id)
                            .is_none_or(|current| Arc::ptr_eq(current, session))
                    });
                    let Some(runtime) = runtime.filter(|_| held) else {
                        return;
                    };
                    runtime.spawn(async move {
                        let data = serde_json::json!({ "id": session_id, "code": code });
                        if let Err(e) = events.append(None, "pty.exited", data).await {
                            tracing::error!("couldn't record a PTY exit: {e}");
                        }
                    });
                }),
            },
        )
    }

    /// Spawns a session and inserts it under `id`, enforcing the session cap
    /// and handling a concurrent spawn of the same id. Returns the session that
    /// holds the id afterwards, which is the other spawn's when it won.
    fn spawn_into_state(&self, id: &str, mut spec: SpawnSpec) -> Result<Arc<Session>, String> {
        // Moved out so the shell's on-exit hook can own it; `spawn_session`
        // only borrows the spec.
        let listeners = spec.listeners.take();
        refuse_plain_review_session(id, spec.initial_command.as_deref())?;
        if id.starts_with(tmux::TEAMMATE_PREFIX) {
            return Err("a teammate's terminal can't be started from here".into());
        }
        // Checked before spawning, not after, so a flood of attaches doesn't
        // briefly hold more shells than the cap allows.
        {
            let cap = self.max_sessions();
            let sessions = lock(&self.inner.sessions);
            if sessions.len() >= cap && !sessions.contains_key(id) {
                return Err(too_many(cap));
            }
        }

        // Spawned outside the lock: openpty, spawn and the threads do real I/O
        // and would otherwise block every other PTY call meanwhile.
        let session = self.spawn_session(id, &spec, listeners)?;

        let mut sessions = lock(&self.inner.sessions);
        if let Some(winner) = sessions.get(id) {
            // A concurrent spawn for the same id won the race. Keep it and kill
            // ours, so no orphan shell is left behind.
            session.kill();
            return Ok(winner.clone());
        }
        // Checked again: spawns for different ids can all pass the check above
        // while each is still spawning.
        let cap = self.max_sessions();
        if sessions.len() >= cap {
            session.kill();
            return Err(too_many(cap));
        }
        sessions.insert(id.to_string(), session.clone());
        drop(sessions);
        self.announce_start(id);
        Ok(session)
    }

    /// Appends `pty.started`, so clients listing sessions see a new one
    /// without polling.
    fn announce_start(&self, id: &str) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let events = self.inner.events.clone();
        let data = serde_json::json!({
            "id": id,
            "kind": session_kind(id),
            "workspaceId": session_workspace_id(id),
        });
        runtime.spawn(async move {
            if let Err(e) = events.append(None, "pty.started", data).await {
                tracing::error!("couldn't record a PTY start: {e}");
            }
        });
    }

    /// Every session the server holds, exited ones included until something
    /// attaches there again and replaces them. Sorted oldest first.
    pub fn list(&self) -> Vec<PtySessionRow> {
        let sessions: Vec<(String, Arc<Session>)> = lock(&self.inner.sessions)
            .iter()
            .map(|(id, session)| (id.clone(), session.clone()))
            .collect();
        let mut rows: Vec<PtySessionRow> = sessions
            .into_iter()
            .map(|(id, session)| PtySessionRow {
                kind: session_kind(&id),
                workspace_id: session_workspace_id(&id).map(str::to_string),
                cwd: session.cwd().map(str::to_string),
                harness: session.agent().map(SessionHarness::from),
                started_at: session.started_at(),
                running: session.is_running(),
                exit_code: session.exit_code(),
                attached: session.attached(),
                id,
            })
            .collect();
        rows.sort_by(|a, b| a.started_at.cmp(&b.started_at).then(a.id.cmp(&b.id)));
        rows
    }

    /// Removes a dead session under `id` and returns the offset its stream
    /// ended at, or returns the live one. Either way the caller decides what
    /// to spawn.
    fn reap(&self, id: &str) -> Result<u64, Arc<Session>> {
        let mut sessions = lock(&self.inner.sessions);
        let Some(session) = sessions.get(id) else {
            return Ok(0);
        };
        if session.is_running() {
            return Err(session.clone());
        }
        let end = session.end_offset();
        sessions.remove(id);
        Ok(end)
    }

    /// The live session `id`, never spawning one. For an id a plain shell
    /// mustn't take, such as a factory builder's agent tab, where it would
    /// run with the user's `gh`, SSH agent and signing.
    pub fn attach_live(&self, id: &str) -> Result<Arc<Session>, String> {
        self.get(id)
            .filter(|s| s.is_running())
            .ok_or_else(|| "the factory builder's session has ended".to_string())
    }

    /// The live session `id`, spawning a plain shell there when there is none
    /// or its shell has exited. The new shell carries on the dead one's offsets
    /// (see `SpawnSpec::start_offset`).
    pub fn attach_or_spawn(
        &self,
        id: &str,
        size: Size,
        cwd: Option<String>,
    ) -> Result<Arc<Session>, String> {
        let start_offset = match self.reap(id) {
            Ok(offset) => offset,
            Err(live) => return Ok(live),
        };
        if review::is_review_shell(id) {
            return Err("this pull request's terminal has ended".into());
        }
        self.spawn_into_state(id, plain_shell(size, cwd, start_offset))
    }

    /// Opens the user's own shell in a review workspace PR's checkout, or
    /// leaves the one already running. `cwd` is the server's record of the
    /// checkout. Nothing confines the shell, and the checkout is code the PR's
    /// author wrote, so only a client's `pty_start_review_shell` calls this.
    pub(crate) fn spawn_review_shell(&self, pr_id: uuid::Uuid, cwd: String) -> Result<(), String> {
        let id = review_shell_id(pr_id);
        let Ok(start_offset) = self.reap(&id) else {
            return Ok(());
        };
        let size = Size {
            cols: 120,
            rows: 32,
        };
        self.spawn_into_state(&id, plain_shell(size, Some(cwd), start_offset))
            .map(|_| ())
    }

    /// True if a live session (its shell still running) exists for `id`.
    pub fn exists(&self, id: &str) -> bool {
        self.get(id).is_some_and(|s| s.is_running())
    }

    /// True when a non-shell foreground process is running in the PTY (the
    /// user is in vim, tailing logs, or running tests). False for unknown
    /// sessions and where the platform can't report a process group.
    pub fn is_busy(&self, id: &str) -> bool {
        self.get(id).is_some_and(|s| s.foreground_pid().is_some())
    }

    /// Whether process `pid` is in the group holding session `id`'s
    /// foreground. `None` when there is no such session, or it can't be told.
    pub fn in_foreground(&self, id: &str, pid: i32) -> Option<bool> {
        self.get(id)?.in_foreground(pid)
    }

    /// The harness the live session `id` was launched with, or `None` when no
    /// agent session is running there.
    pub fn session_harness(&self, id: &str) -> Option<SessionHarness> {
        self.get(id)?.agent().map(SessionHarness::from)
    }

    pub async fn write(&self, id: &str, data: String) -> Result<(), String> {
        if data.len() > MAX_WRITE_BYTES {
            return Err(format!("pty_write payload exceeds {MAX_WRITE_BYTES} bytes"));
        }
        let session = self.get(id).ok_or("no such session")?;
        session.write(None, data.into_bytes()).await
    }

    pub fn resize(&self, id: &str, cols: u16, rows: u16) -> Result<(), String> {
        let session = self.get(id).ok_or("no such session")?;
        session.resize(Size { cols, rows })
    }

    /// Removes a session and kills its shell. No-op when the session is absent.
    pub fn kill(&self, id: &str) {
        let removed = lock(&self.inner.sessions).remove(id);
        if let Some(session) = removed {
            // Killing the child closes its PTY end; the reader then sees EOF
            // and reports the exit to clients and the event log.
            session.kill();
        }
    }

    /// Kills every session, for shutdown.
    pub fn kill_all(&self) {
        let sessions: Vec<_> = lock(&self.inner.sessions).drain().collect();
        for (_, session) in sessions {
            session.kill();
        }
    }

    /// Writes the `gh` a factory builder on an app-identity repo runs, and
    /// returns its folder. The script runs this server binary as
    /// `github-read`, which sends the read to the session listener and
    /// prints what the server's own `gh` answered, so the builder never
    /// holds a GitHub token. It sits beside `settings.json`, outside every
    /// workspace. Also makes the
    /// empty folder the builder's `GH_CONFIG_DIR` points at, and returns both.
    fn write_factory_gh_shim(&self) -> Result<(PathBuf, PathBuf), String> {
        static TEMP_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let base = self
            .inner
            .settings
            .path()
            .parent()
            .ok_or("the settings file has no folder")?;
        let config_dir = base.join(FACTORY_GH_CONFIG_DIR);
        std::fs::create_dir_all(&config_dir)
            .map_err(|e| format!("couldn't create {}: {e}", config_dir.display()))?;
        let dir = base.join("bin").join(FACTORY_GH_SHIM_DIR);
        let exe = std::env::current_exe()
            .map_err(|e| format!("couldn't find the server binary for the gh wrapper: {e}"))?;
        let script = format!(
            "#!/bin/sh\nexec {} {} \"$@\"\n",
            shell_single_quote(&exe.to_string_lossy()),
            GITHUB_READ_ARG
        );
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("couldn't create {}: {e}", dir.display()))?;
        let path = dir.join("gh");
        // Written under a temp name and renamed, so a session starting now
        // never runs a half-written script. The counter keeps two spawns in
        // this process from sharing a temp file.
        let n = TEMP_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let temp = dir.join(format!(".gh.{}.{n}", std::process::id()));
        std::fs::write(&temp, script)
            .and_then(|()| {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o755))
            })
            .and_then(|()| std::fs::rename(&temp, &path))
            .map_err(|e| {
                let _ = std::fs::remove_file(&temp);
                format!("couldn't write the gh wrapper: {e}")
            })?;
        Ok((dir, config_dir))
    }

    /// Starts an agent session in `cwd` under the stable id
    /// `ws-claude:<workspace_id>`, which clients later attach to. Returns once
    /// the session is registered; it keeps running until killed or the server
    /// exits.
    ///
    /// The launch line is built here rather than taken from the caller, so a
    /// caller (`Core` included) chooses only *whether* to start
    /// an agent and which saved harness, by id, never what runs. The command
    /// itself comes from settings, which only an admin device can write; the
    /// one caller-supplied value that reaches the line is `name`, which
    /// `sanitize_session_name` strips before it is quoted. This is not argv
    /// safety, since the line is typed into an interactive shell, so both of
    /// those matter.
    ///
    /// `remote_control` adds Claude Code's `--remote-control`, which is only
    /// wanted when the launch came from somewhere the user isn't at the
    /// machine, such as a Telegram turn.
    ///
    /// `resume` is the id of a Claude Code session to continue, which the
    /// startup sweep passes when it relaunches a workspace's agent after a
    /// restart.
    ///
    /// `harness` is the id of a saved harness; `None` means the default. An id
    /// that names no saved harness is refused rather than replaced by the
    /// default.
    ///
    /// `builder` marks a factory builder on a repo that uses the GitHub App
    /// identity, which gets [`factory_app_launch_line`], and a locked one,
    /// whose Claude Code also starts locked down (`locked.rs`).
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_claude_session(
        &self,
        workspace_id: &str,
        cwd: String,
        name: &str,
        remote_control: bool,
        resume: Option<&str>,
        instruction: Option<&str>,
        harness: Option<&str>,
        builder: FactoryBuilder,
    ) -> Result<(), String> {
        // A resume brings back a session a restart cut off rather than adding
        // one, so only a new session waits for space.
        if resume.is_none() {
            self.check_free_space(Some(&cwd))?;
        }
        // A locked builder refuses a harness with secrets before the store
        // is read, so the refusal is the error it sees.
        let locked = match &builder {
            FactoryBuilder::Locked(workspace) => Some(workspace),
            _ => None,
        };
        let (harness, env) = if locked.is_some() {
            let harness = self.resolve_harness(harness)?;
            locked::check_locked_harness(&harness)?;
            let env = harness.env.clone();
            (harness, env)
        } else {
            self.launch_harness(harness)?
        };
        check_resume(harness.kind, resume)?;
        check_remote_control(harness.kind, remote_control)?;
        let id = format!("ws-claude:{workspace_id}");
        let github_app = builder.github_app();
        let _spawning = locked.is_some().then(|| lock(&self.inner.locked_spawn));
        // Written first, since a locked builder's settings let it read them.
        let gh_shim = if github_app {
            Some(self.write_factory_gh_shim()?)
        } else {
            None
        };
        let mut builder_listeners = None;
        let mut direct = None;
        let command = if let Some(workspace) = locked {
            // A running session's settings name its own socket. Rewriting
            // them for a spawn that `spawn_into_state` would drop anyway
            // could hand it one that is about to be removed.
            if self.exists(&id) {
                return Ok(());
            }
            let settings_dir = self
                .inner
                .settings
                .path()
                .parent()
                .ok_or("the settings file has no folder")?;
            let port = self.inner.session.port.get().ok_or(
                "Yarvis's session listener isn't up, so a locked builder's gh couldn't reach it",
            )?;
            let socket = gh_socket::open(settings_dir, port, &id)?;
            let egress =
                egress_proxy::open(&yarvis_agent_cli::locked_builder::LOCKED_BUILDER_DOMAINS)?;
            let server_program = std::env::current_exe()
                .map_err(|e| format!("couldn't find the server binary: {e}"))?;
            let (shim_dir, gh_config_dir) = gh_shim
                .clone()
                .ok_or("a locked builder is always an app builder")?;
            // Only each clone's git folder: its working tree can hold untracked
            // files such as a `.env` that the worktrees don't share.
            let readable: Vec<PathBuf> = workspace
                .clone_paths
                .iter()
                .map(|clone| clone.join(".git"))
                .chain([
                    shim_dir.clone(),
                    gh_config_dir.clone(),
                    server_program.clone(),
                ])
                .collect();
            let server_path = self
                .inner
                .options
                .path
                .clone()
                .or_else(|| std::env::var("PATH").ok())
                .unwrap_or_default();
            let start = locked::write_locked_launch(
                &harness,
                &locked::LockedLaunch {
                    base: &settings_dir.join(LOCKED_BUILDER_DIR),
                    workspace_id,
                    home: &yarvis_agent_cli::args::home_dir(),
                    workspace: Path::new(&cwd),
                    gh_socket: socket.path(),
                    proxy_port: egress.port(),
                    gh_shim_dir: &shim_dir,
                    gh_config_dir: &gh_config_dir,
                    server_path: &server_path,
                    server_program: &server_program,
                    readable: &readable,
                    workspace_settings: &workspace.settings,
                    worktrees: &workspace.worktrees,
                    name,
                    remote_control,
                    resume,
                    instruction,
                },
            )?;
            builder_listeners = Some(BuilderListeners {
                _gh: socket,
                _egress: egress,
            });
            direct = Some(DirectStart {
                argv: vec![
                    "/bin/sh".into(),
                    start.script.to_string_lossy().into_owned(),
                ],
                cwd: start.start_dir,
            });
            None
        } else {
            // A locked builder reads no `.mcp.json` from its workspace.
            crate::features::workspaces::claude_settings::check_mcp_approval(
                Path::new(&cwd),
                workspace_id,
            );
            let command = agent_launch_command(
                &harness.command,
                name,
                remote_control,
                resume,
                instruction,
                harness.prompt_args.as_deref(),
            );
            match gh_shim {
                Some((shim_dir, gh_config_dir)) => {
                    let command = factory_app_launch_line(&shim_dir, &gh_config_dir, &command);
                    // macOS drops what passes 1024 bytes of a line typed before
                    // the shell's editor starts, which would lose the agent command.
                    if command.len() > review::MAX_LAUNCH_LINE_BYTES {
                        return Err("the factory builder's launch line is too long to type".into());
                    }
                    Some(command)
                }
                None => Some(command),
            }
        };
        self.spawn_into_state(
            &id,
            SpawnSpec {
                size: Size {
                    cols: 120,
                    rows: 32,
                },
                cwd: Some(cwd),
                initial_command: command,
                program: None,
                strip_provider_secrets: true,
                no_ssh_agent: github_app,
                agent: Some(SpawnAgent {
                    identity: SessionAgent {
                        program: harness.program(),
                        harness_id: harness.id,
                        harness_name: harness.name,
                        in_container: false,
                    },
                    env,
                }),
                // Nothing to carry: `spawn_into_state` keeps a session already
                // holding the id, so this spawn only lands where none does.
                start_offset: 0,
                listeners: builder_listeners,
                direct,
            },
        )
        .map(|_| ())
    }

    /// Starts a factory builder's Claude Code inside its build container,
    /// under `ws-claude:<workspace_id>`. `argv` is the `container exec` the
    /// core built, run as the PTY's own child with no host shell, so nothing
    /// in a login shell's rc files runs and nothing is typed. A session
    /// already running there is left alone; an exited one is replaced, and
    /// the new one's output carries on from the old one's offsets. Unless
    /// `resume` is set, it waits for free disk space like any new session.
    ///
    /// The foreground check is weaker for these sessions: the host sees only
    /// the `container exec`, so [`foreground_is_agent`] passes while that
    /// process holds the PTY, whatever runs in the foreground inside the
    /// container.
    pub fn spawn_container_claude_session(
        &self,
        workspace_id: &str,
        argv: Vec<String>,
        resume: bool,
    ) -> Result<(), String> {
        let id = format!("ws-claude:{workspace_id}");
        let start_offset = match self.reap(&id) {
            Ok(offset) => offset,
            Err(_live) => return Ok(()),
        };
        if !resume {
            self.check_free_space(None)?;
        }
        self.spawn_into_state(
            &id,
            SpawnSpec {
                size: Size {
                    cols: 120,
                    rows: 32,
                },
                cwd: None,
                initial_command: None,
                program: Some(argv),
                // The program's environment is cleared anyway; these say so.
                strip_provider_secrets: true,
                no_ssh_agent: true,
                agent: Some(SpawnAgent {
                    identity: SessionAgent {
                        harness_id: "container".into(),
                        harness_name: "Claude Code (container)".into(),
                        program: None,
                        in_container: true,
                    },
                    env: Vec::new(),
                }),
                start_offset,
                listeners: None,
                direct: None,
            },
        )
        .map(|_| ())
    }

    /// Starts Claude Code for a review workspace under
    /// `review-claude:<workspace_id>`, for the user to ask questions about its
    /// PRs. Like [`Self::spawn_claude_session`], the caller chooses only
    /// whether to start it: the program comes from the built-in agent's command
    /// (`agentCommand`), and the flags are fixed here. The feature code supplies
    /// the folder to start in, the checkouts to add, the settings, a line of
    /// context for the prompt and whether the user chose to load the repos' own
    /// config, as it already does for the headless runs it spawns itself, so
    /// this grants it nothing new. Refused when the built-in agent isn't Claude
    /// Code, since the lockdown is made of Claude Code flags. Saved harnesses
    /// don't apply: a review session always runs the built-in agent.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_review_claude_session(
        &self,
        workspace_id: &str,
        cwd: String,
        add_dirs: &[String],
        settings: &str,
        context: &str,
        load_repo_config: bool,
    ) -> Result<(), String> {
        let program = exec_claude_program(&self.agent_command(), load_repo_config)
            .ok_or("the built-in agent is not Claude Code, so it can't run a review session")?;
        let context = check_review_spawn(workspace_id, &cwd, add_dirs, settings, context)?;
        let id = review_session_id(workspace_id);
        // A running session is left alone, before anything is written or
        // spawned. An exited one is replaced, and the new session's output
        // carries on from the old one's offsets.
        let start_offset = match self.reap(&id) {
            Ok(offset) => offset,
            Err(_live) => return Ok(()),
        };
        self.check_free_space(Some(&cwd))?;
        let real_cwd = std::fs::canonicalize(&cwd).map_err(|e| e.to_string())?;
        let dir = review_files_dir(&real_cwd, workspace_id)?;
        let settings_file = write_review_file(
            &dir,
            REVIEW_SETTINGS_FILE,
            &review_settings_with_dirs(settings, add_dirs)?,
        )?;
        let mut prompt = REVIEW_SESSION_GUARDRAIL.to_string();
        if load_repo_config {
            prompt = format!("{prompt} {REVIEW_SESSION_REPO_CONFIG_NOTE}");
        }
        if !context.trim().is_empty() {
            prompt = format!("{prompt} {}", context.trim());
        }
        let prompt_file = write_review_file(&dir, REVIEW_PROMPT_FILE, &prompt)?;
        let launch =
            review_launch_command(&program, &settings_file, &prompt_file, load_repo_config)?;
        self.spawn_into_state(
            &id,
            SpawnSpec {
                size: Size {
                    cols: 120,
                    rows: 32,
                },
                cwd: Some(cwd),
                initial_command: Some(launch),
                program: None,
                strip_provider_secrets: true,
                no_ssh_agent: false,
                start_offset,
                listeners: None,
                direct: None,
                agent: None,
            },
        )
        .map(|_| ())
    }

    /// Types `instruction` at the prompt of the agent session for
    /// `workspace_id` and submits it, exactly as if the user had typed it there.
    ///
    /// Refused unless the agent holds the PTY's foreground: a registered Claude
    /// process, or the program of the harness the session was launched with
    /// (see [`foreground_is_agent`]). The session is a real terminal: its agent
    /// can be interrupted, leaving the bare shell (where the text would run as
    /// a command line), or replaced by whatever the user ran next, and text
    /// plus a carriage return typed into `vim` or a REPL is no better. The
    /// check needs the foreground process group, so it is refused on platforms
    /// that can't report one.
    ///
    /// `agent_pids` are the agent processes the SessionStart hook registered for
    /// this session. They only widen what is recognised as the agent: a pid that
    /// has exited or doesn't lead the foreground matches nothing.
    ///
    /// What it still cannot establish is *what the agent is showing*. An agent
    /// sitting on a permission prompt or any select-list dialog also holds the
    /// foreground, and there the trailing carriage return answers the dialog
    /// rather than submitting a request. Callers must not describe this as
    /// unable to answer a prompt.
    ///
    /// The text and the Enter are separate writes, `INSTRUCTION_SUBMIT_DELAY`
    /// apart, and the checks run before each. An error that says the text was
    /// "typed but not submitted" means the text is sitting in the prompt
    /// unsent.
    pub fn send_session_instruction(
        &self,
        workspace_id: &str,
        instruction: &str,
        agent_pids: &[u32],
    ) -> Result<(), String> {
        let text = prepare_instruction(instruction)?;
        self.submit_at_agent_prompt(workspace_id, &text, agent_pids)
    }

    /// Types an allowed slash command, with any arguments, at the agent
    /// session's prompt for `workspace_id` and submits it. Held to the same
    /// foreground checks as [`Self::send_session_instruction`]. The difference
    /// is that the line may open with `/`, because the command comes from an
    /// allowlist only the user edits. The list is read on each send so a change
    /// applies right away.
    pub fn send_session_slash_command(
        &self,
        workspace_id: &str,
        command: &str,
        arguments: Option<&str>,
        agent_pids: &[u32],
    ) -> Result<(), String> {
        let allowed =
            merge_allowed_slash_commands(self.inner.settings.snapshot().allowed_slash_commands);
        let line = prepare_slash_command(command, arguments, &allowed)?;
        self.submit_at_agent_prompt(workspace_id, &line, agent_pids)
    }

    /// Types already-checked `text` at the agent's prompt, pauses, re-checks
    /// that the same agent still holds the prompt, then presses Enter. Client
    /// input waits from the text to the Enter, so nobody typing meanwhile can
    /// land keys inside the instruction or submit it early.
    fn submit_at_agent_prompt(
        &self,
        workspace_id: &str,
        text: &str,
        agent_pids: &[u32],
    ) -> Result<(), String> {
        let id = format!("ws-claude:{workspace_id}");
        let session = self.agent_session_for_input(&id, agent_pids)?;
        let gate = session.hold_input()?;
        // Checked again once what clients queued before the gate has reached
        // the PTY, since that input may have ended the agent.
        session.write_and_wait(&gate, b"")?;
        check_agent_reads_prompt(&session, agent_pids)?;
        session.write_and_wait(&gate, text.as_bytes())?;
        let typed_into = (session.shell_pid(), session.foreground_pid());
        std::thread::sleep(self.inner.options.submit_delay);
        let not_submitted = |e: String| format!("the text was typed but not submitted: {e}");
        // Checked again before the Enter: if the agent exited or was replaced
        // during the pause, the Enter would run the typed text in whatever
        // reads it now. Comparing pids also catches a different agent process
        // that would still pass `foreground_is_agent`, and the map lookup
        // catches the session itself being replaced.
        let current = self
            .agent_session_for_input(&id, agent_pids)
            .map_err(not_submitted)?;
        if !Arc::ptr_eq(&current, &session)
            || (session.shell_pid(), session.foreground_pid()) != typed_into
        {
            return Err(not_submitted(
                "the agent was replaced during the pause".into(),
            ));
        }
        session.write_and_wait(&gate, b"\r").map_err(not_submitted)
    }

    /// The running session `id`, when the agent it was launched with is what
    /// reads its prompt; otherwise why text must not be typed there.
    fn agent_session_for_input(
        &self,
        id: &str,
        agent_pids: &[u32],
    ) -> Result<Arc<Session>, String> {
        let session = self
            .get(id)
            .ok_or("no agent session is running for that workspace")?;
        check_agent_reads_prompt(&session, agent_pids)?;
        Ok(session)
    }
}

fn check_agent_reads_prompt(session: &Session, agent_pids: &[u32]) -> Result<(), String> {
    if !session.is_running() {
        return Err("the agent session has exited".into());
    }
    if !foreground_is_agent(session, agent_pids) {
        return Err(
            "the configured agent is not what is reading that session's prompt; open the workspace and check what is running there".into(),
        );
    }
    Ok(())
}

fn too_many(cap: usize) -> String {
    format!("too many PTY sessions (cap: {cap}); close one before opening another")
}

/// True when the process reading the PTY's input is the agent the session was
/// launched with. Two ways to know that:
///
/// - `agent_pids`, the Claude Code processes that registered themselves for
///   this session through the workspace's SessionStart hook. A match means
///   that agent leads the PTY's foreground process group, whatever its
///   executable is called on disk. Only the leader counts: a registered
///   `claude -p` run as a child of a script in the foreground is in the
///   script's group, and the script is what reads the terminal.
/// - Otherwise, the foreground executable's file name against the program of
///   the harness the session was launched with (past any leading `VAR=value`).
///   This covers an agent that registers nothing: Pi, OpenCode, a built-in
///   command that isn't Claude Code, or a session started before the hook was
///   installed. Claude Code's native installer fails it: `claude` links to
///   `versions/<version>`, and that version-numbered file is what the OS
///   reports. A saved custom harness has no program to match (see
///   [`ResolvedHarness::program`]), so it passes only through a registered pid.
///
/// Matching on the process rather than on "anything that isn't the shell" is
/// what makes this a gate: `vim`, a language REPL, or a test run left in the
/// foreground would all pass the weaker check and then be handed a line of
/// text and a carriage return.
///
/// It fails closed, and an unregistered agent installed as a script rather
/// than a binary fails with it: the foreground executable is then the
/// interpreter (`node`, `bun`), which doesn't match the harness's program, so
/// the send is refused rather than delivered to a process this can't identify.
fn foreground_is_agent(session: &Session, agent_pids: &[u32]) -> bool {
    // Pids registered from inside a container are the VM's, and mean nothing
    // here.
    if session.agent().is_some_and(|agent| agent.in_container) {
        let leads = session.child_leads_foreground();
        if !leads {
            tracing::warn!(
                "refused instruction: the container session's `container exec` doesn't hold its foreground"
            );
        }
        return leads;
    }
    let Some(pid) = session.foreground_pid() else {
        tracing::warn!(
            "refused instruction: no process other than the shell holds the session's foreground"
        );
        return false;
    };
    if agent_pids.contains(&pid) {
        return true;
    }
    let Some(exe) = process::process_executable(pid) else {
        tracing::warn!("refused instruction: could not read the executable of pid {pid}");
        return false;
    };
    let Some(argv0) = session.agent().and_then(|agent| agent.program.as_deref()) else {
        tracing::warn!(
            "refused instruction: the session has no program to compare the foreground against (a plain terminal, or a custom harness)"
        );
        return false;
    };
    let expected = Path::new(argv0).file_name().unwrap_or(argv0.as_ref());
    let matched = Path::new(&exe).file_name() == Some(expected);
    if !matched {
        // The command itself isn't logged: it is user-written and can carry
        // an inline `VAR=secret` assignment.
        tracing::warn!(
            "refused instruction: foreground executable {exe} is not the session's agent, and none of the {} registered agent pid(s) leads the foreground process group",
            agent_pids.len()
        );
    }
    matched
}

#[cfg(test)]
mod list_tests {
    use super::{session_kind, session_workspace_id};

    #[test]
    fn a_session_id_says_its_kind_and_workspace() {
        for (id, kind, workspace) in [
            ("ws-claude:w1", "agent", Some("w1")),
            ("review-claude:r1", "review", Some("r1")),
            ("review-claude:", "review", None),
            ("review-shell:p1", "shell", None),
            ("ws:w1/t1/p1", "shell", Some("w1")),
            ("tab:terminal/t1/p1", "shell", None),
        ] {
            assert_eq!(session_kind(id), kind, "{id}");
            assert_eq!(session_workspace_id(id), workspace, "{id}");
        }
    }
}

#[cfg(test)]
mod launch_line_tests {
    use std::path::Path;

    use super::factory_app_launch_line;

    #[test]
    fn the_builders_launch_line_hardens_the_shell_then_execs_the_agent() {
        let line = factory_app_launch_line(
            Path::new("/opt/shim dir"),
            Path::new("/opt/it's config"),
            "FOO=bar sh -c 'printf \"%s|%s|%s|%s\" \"${SSH_AUTH_SOCK-unset}\" \"$GH_CONFIG_DIR\" \"$FOO\" \"${PATH%%:*}\"'",
        );
        assert!(line.starts_with("/bin/sh -c '"), "{line}");
        // The login shell only has to run one quoted command, which every
        // shell parses the same way.
        let out = std::process::Command::new("/bin/sh")
            .args(["-c", &line])
            .env("SSH_AUTH_SOCK", "/tmp/agent.sock")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "unset|/opt/it's config|bar|/opt/shim dir"
        );
    }
}
