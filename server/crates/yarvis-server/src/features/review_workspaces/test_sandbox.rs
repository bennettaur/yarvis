//! Runs a PR's tests from the server, inside a macOS Seatbelt sandbox.
//!
//! For mutation testing, and for a repo with a setup script, the user has
//! already agreed to run this PR's code, so this is defence in depth. For
//! repo verification on a repo with no setup script it is the trust boundary:
//! nobody is asked first, so assume the PR controls everything in here. Claude
//! Code's sandbox only wraps the commands Claude Code runs; the server runs
//! these itself, under `sandbox-exec` with a deny-by-default profile that
//! allows:
//!  - running programs, and signalling or inspecting only processes in the
//!    same sandbox, which is also how the sweep finds what is left
//!    ([`SandboxSession::sweep`]);
//!  - reading the system and the toolchains, but nothing else in the home
//!    directory, no other run's temp folder, and no other review checkout or
//!    clone;
//!  - writing only to the scratch copy, the run's temp folder and a few
//!    devices; no terminals;
//!  - a short, vetted list of system services (logging, preferences, user and
//!    group lookup, temp-folder resolution), not certificate trust,
//!    LaunchServices, launchd job submission, the keychain, Apple events,
//!    FSEvents or notifications;
//!  - loopback networking only: connecting only to the ephemeral port range
//!    (where a server a test starts on port 0 lands), binding anywhere on
//!    loopback but the ports of local services, and Unix sockets only inside
//!    the copy and temp folder. DNS is refused, since a lookup is a way out on
//!    its own.
//!
//! Commands run at low priority, with a cap on processes, and are stopped when
//! together they use most of the machine's memory or its last free disk space.
//! CPU is bounded only by the time limit. What the sandbox still lets them do:
//! read files outside the home folder that this user can read, and toolchain
//! configuration (a secret in mise's `[env]` included); reach a loopback
//! service in the ephemeral range that starts after the ports were listed;
//! and listen on loopback ports while they run.
//!
//! The tests get a fake `HOME` in the temp folder, with tool caches pointed
//! there too and toolchain locations passed explicitly. There is no fallback:
//! where the sandbox can't be applied, or its startup check finds a gap, no
//! test runs ([`SandboxError::Unavailable`]).
//!
//! Compiling the profile takes about three seconds (it lists every ephemeral
//! port), so a pass pays it once: [`open_sandbox_session`] starts one small
//! helper under `sandbox-exec` and runs every command as the helper's child,
//! which inherits the sandbox. Commands are argv, never a shell line, with no
//! provider secrets or SSH agent, each in its own process group.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, Once};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine;
use futures_util::future::BoxFuture;
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{mpsc, oneshot};
use tokio::time::sleep_until;
use tokio_util::sync::CancellationToken;
use yarvis_agent_cli::args::{SECRET_HOME_PATHS, home_dir};
use yarvis_git::exec::scrubbed_env;
use yarvis_llm::error::{KEY_LEAD_BYTES, tail_for_redaction};

const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";
const PERL: &str = "/usr/bin/perl";

/// How much output is kept: the tail, where runners print their summary.
const MAX_OUTPUT_BYTES: usize = 64_000;

/// How much is held while a command runs: what comes just before the tail
/// tells whether it starts inside a private key.
const HELD_OUTPUT_BYTES: usize = MAX_OUTPUT_BYTES + KEY_LEAD_BYTES;

const KILL_GRACE: Duration = Duration::from_secs(5);

/// How long output may keep arriving after the command exits. A grandchild
/// that escaped the process group can hold stdout open forever; this bounds
/// the wait.
const EXIT_GRACE: Duration = Duration::from_secs(2);

/// How long past its deadline (or its cancel) a command's exit may take to be
/// reported before the helper is presumed stuck and the session is torn down.
const WATCHDOG_SLACK: Duration = Duration::from_secs(10);

/// How long the helper may take to come up, profile compile included. That
/// compile takes about three seconds on an idle Mac and several times that on
/// a busy one, so this only catches a helper that will never answer.
const HELPER_START_TIMEOUT: Duration = Duration::from_secs(60);

/// How often a running command's process tree is sampled for the sweep.
const MEMBERSHIP_POLL: Duration = Duration::from_millis(100);

/// Withheld like the setup script's environment.
const WITHHELD_ENV: [&str; 5] = [
    "SSH_AUTH_SOCK",
    "SSH_AGENT_PID",
    "GIT_SSH",
    "GIT_SSH_COMMAND",
    "XDG_CONFIG_HOME",
];

/// The Tauri identifier, which names the app's data folders under `~/Library`.
const APP_IDENTIFIER: &str = "com.mikebennett.yarvis";

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SandboxError {
    /// No test may run: the sandbox can't be applied, didn't hold, or its
    /// helper went away.
    #[error("the test sandbox is unavailable, so no tests were run: {0}")]
    Unavailable(String),
    #[error("{0}")]
    Failed(String),
}

/// What the sandbox does and doesn't do, for the consent prompt and the results view.
pub const SANDBOX_NOTES: &str = "Mutation testing runs the pull request's tests in a macOS sandbox: no network beyond loopback, \
writes only to a scratch copy and a temp folder, and no reads of your home folder beyond the \
toolchains, or of other checkouts. It is a second line of defence, not a guarantee: agreeing to \
run this pull request's code means trusting it, and its setup script runs without a sandbox.";

/// Home-directory folders toolchains are installed in or read from, and the
/// only parts of the home directory a test may read. Anything on `PATH` under
/// the home directory is added to these.
const TOOLCHAIN_HOME_PATHS: [&str; 24] = [
    ".local/bin",
    ".local/lib",
    ".local/share/mise",
    ".local/share/pnpm",
    ".config/mise",
    ".cargo",
    ".rustup",
    "go",
    "sdk",
    ".nvm",
    ".volta",
    ".bun",
    ".deno",
    ".pyenv",
    ".rbenv",
    ".rvm",
    ".gem",
    ".asdf",
    ".sdkman",
    ".m2/repository",
    ".gradle/caches",
    ".gradle/wrapper",
    "Library/Python",
    "Library/pnpm",
];

/// Inside the toolchain folders, files that hold credentials. Denied again
/// after the folders are allowed.
const TOOLCHAIN_SECRETS: [&str; 7] = [
    ".cargo/credentials",
    ".cargo/credentials.toml",
    ".gem/credentials",
    ".config/mise/github_tokens.toml",
    ".config/mise/gitlab_tokens.toml",
    ".config/mise/forgejo_tokens.toml",
    ".config/mise/age.txt",
];

/// Where Homebrew's services keep their data, such as a Postgres cluster the
/// user owns.
const SERVICE_DATA: [&str; 2] = ["/opt/homebrew/var", "/usr/local/var"];

/// Loopback ports a test may connect to: macOS's ephemeral range
/// (`net.inet.ip.portrange.first`/`last`), where a server bound to port 0
/// lands. Seatbelt can't deny one outbound port out of an allowed wildcard (an
/// outbound deny after a loopback allow is ignored; checked), nor express a
/// range, so the range is listed port by port. A test that connects to a
/// fixed port of its own fails its baseline and says so.
const EPHEMERAL_FIRST: u16 = 49152;
const EPHEMERAL_LAST: u16 = 65535;
/// Filters per rule: one rule holding all of them fails to compile.
const PORTS_PER_RULE: usize = 1_000;

/// Local service ports a test may not bind, so it can't pose as one of them to
/// the server or anything else on this machine. A second port list the size
/// of the ephemeral one doesn't fit in a profile (`sandbox_apply` refuses it),
/// but a bind deny after a loopback allow does hold (checked; an inbound deny
/// doesn't), so binding is allowed on loopback minus these and every
/// privileged port. Port 0 still works: the kernel picks an ephemeral port.
const SERVICE_PORTS: [u16; 24] = [
    1080, 2375, 2376, 3306, 4317, 4318, 5000, 5432, 5433, 5672, 5900, 6379, 6443, 7000, 8200, 8500,
    8765, 9050, 9200, 9300, 11211, 11434, 15672, 27017,
];

/// System services a test runner may look up: local plumbing only (logging,
/// preferences, user and group lookups, temp-folder resolution).
/// LaunchServices, launchd job submission, the keychain
/// (`com.apple.SecurityServer`), Apple events, the pasteboard, FSEvents and
/// the notification center are absent; the toolchains here run without them
/// (checked with bun, node, jest, vitest, pytest and go). So is `trustd`: it
/// runs outside the sandbox and can fetch a URL a certificate names.
const MACH_SERVICES: [&str; 10] = [
    "com.apple.system.logger",
    "com.apple.logd",
    "com.apple.diagnosticd",
    "com.apple.system.opendirectoryd.libinfo",
    "com.apple.system.opendirectoryd.membership",
    "com.apple.system.DirectoryService.libinfo_v1",
    "com.apple.cfprefsd.daemon",
    "com.apple.cfprefsd.agent",
    "com.apple.bsd.dirhelper",
    "com.apple.coreservices.quarantine-resolver",
];

/// A service name only this run's profile allows. No such service exists: it
/// is how [`in_sandbox`] recognises the run's processes.
fn sandbox_marker(temp_dir: &Path) -> String {
    let digest = Sha256::digest(realpath_or(temp_dir).as_os_str().as_encoded_bytes());
    format!(
        "yarvis.test-sandbox.{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest)
    )
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    static SANDBOX_CHECK_NO_REPORT: libc::c_int;
    /// Whether a process's sandbox refuses an operation: 0 when it is allowed.
    /// Not in Apple's public headers.
    fn sandbox_check(
        pid: libc::pid_t,
        operation: *const libc::c_char,
        filter: libc::c_int,
        ...
    ) -> libc::c_int;
}

/// Whether `pid` runs in the sandbox whose profile names `marker`. A process
/// can't leave its sandbox, so this holds whatever session, group, folder or
/// environment it moved to.
#[cfg(target_os = "macos")]
fn in_sandbox(pid: i32, marker: &str) -> bool {
    // The filter for a service name.
    const GLOBAL_NAME: libc::c_int = 2;
    let allows = |name: &str| {
        let Ok(name) = std::ffi::CString::new(name) else {
            return false;
        };
        // SAFETY: both strings outlive the call, and this filter takes one
        // string argument.
        unsafe {
            sandbox_check(
                pid,
                c"mach-lookup".as_ptr(),
                GLOBAL_NAME | SANDBOX_CHECK_NO_REPORT,
                name.as_ptr(),
            ) == 0
        }
    };
    // A process with no sandbox, or one that allows every service, allows any
    // name. The order matters: one that is entering another sandbox, or
    // exiting, between the two answers then never matches.
    !allows(&format!("{marker}.unlisted")) && allows(marker)
}

#[cfg(not(target_os = "macos"))]
fn in_sandbox(_pid: i32, _marker: &str) -> bool {
    false
}

/// Kills everything in the sandbox but `spare`, returning the pids. It asks
/// the system directly rather than through `ps`, and stops only after several
/// passes in a row find nothing: a process that keeps replacing itself can be
/// gone by the time one pass looks at it. It gives up after `MAX_PASSES`.
#[cfg(target_os = "macos")]
fn kill_in_sandbox(marker: &str, spare: i32) -> Vec<i32> {
    const MAX_PASSES: usize = 400;
    const QUIET_PASSES: usize = 20;
    let mut killed = Vec::new();
    let mut quiet = 0;
    for _ in 0..MAX_PASSES {
        let mut pids = vec![0i32; 16_384];
        // SAFETY: the buffer is as long as the size given, in bytes.
        let found = unsafe {
            libc::proc_listallpids(pids.as_mut_ptr().cast(), (pids.len() * 4) as libc::c_int)
        };
        pids.truncate(found.max(0) as usize);
        let before = killed.len();
        for pid in pids {
            if pid > 0 && pid != spare && in_sandbox(pid, marker) {
                signal_quietly(pid, libc::SIGKILL);
                killed.push(pid);
            }
        }
        quiet = if killed.len() == before { quiet + 1 } else { 0 };
        if quiet == QUIET_PASSES {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    killed.sort_unstable();
    killed.dedup();
    killed
}

#[cfg(not(target_os = "macos"))]
fn kill_in_sandbox(_marker: &str, _spare: i32) -> Vec<i32> {
    Vec::new()
}

/// A Seatbelt string literal.
fn sb_string(value: &Path) -> Result<String, SandboxError> {
    let text = value.to_string_lossy();
    if text.contains(['"', '\\', '\0', '\n']) {
        return Err(SandboxError::Failed(format!(
            "unsafe path for the sandbox profile: {text}"
        )));
    }
    Ok(format!("\"{text}\""))
}

fn realpath_or(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// `/a/b/c` → `/a/b`, `/a`, `/`: what a process stats on the way to `/a/b/c`.
fn ancestors(path: &Path) -> impl Iterator<Item = &Path> {
    path.ancestors().skip(1)
}

/// Where things are besides the copy and temp folder, for building a profile.
#[derive(Debug, Clone)]
pub struct SandboxPaths {
    /// The user's real home, of which only the toolchains are readable.
    pub real_home: PathBuf,
    /// Review checkouts and clones live here; all but the copy are denied.
    pub workspaces_root: PathBuf,
    /// Ports to keep out of reach even inside the ephemeral range: the
    /// database and the server, should either be configured there.
    pub extra_blocked_ports: Vec<u16>,
    /// The system temp folder, whose other contents (other runs') are denied.
    /// `None` is this process's.
    pub system_temp: Option<PathBuf>,
    /// Searched for toolchain folders under the home directory; `None` is
    /// this process's `PATH`.
    pub path: Option<String>,
}

impl Default for SandboxPaths {
    fn default() -> Self {
        Self {
            real_home: home_dir(),
            workspaces_root: home_dir(),
            extra_blocked_ports: Vec::new(),
            system_temp: None,
            path: None,
        }
    }
}

/// The home-directory folders a test may read: the toolchains, and what's on PATH.
pub fn readable_home_paths(home: &Path, path: Option<&str>) -> Vec<PathBuf> {
    let path = path
        .map(str::to_string)
        .unwrap_or_else(|| std::env::var("PATH").unwrap_or_default());
    let from_path = std::env::split_paths(&path)
        .filter(|dir| dir.starts_with(home) && dir != home)
        .map(|dir| realpath_or(&dir));
    let mut seen = HashSet::new();
    TOOLCHAIN_HOME_PATHS
        .iter()
        .map(|p| home.join(p))
        .chain(from_path)
        .filter(|dir| seen.insert(dir.clone()))
        .filter(|dir| {
            dir != home
                && !dir
                    .components()
                    .any(|c| c.as_os_str() == ".ssh" || c.as_os_str() == ".aws")
        })
        .collect()
}

/// The profile for one run. Every path is a realpath, since Seatbelt matches
/// the resolved path (`/private/var/…`, not `/var/…`). Later rules win, which
/// is how the toolchains, copy and temp folder stay readable inside denied
/// folders, and the toolchains' own credential files are denied again.
pub fn sandbox_profile(
    paths: &SandboxPaths,
    copy: &Path,
    temp_dir: &Path,
) -> Result<String, SandboxError> {
    let resolve = |p: &Path| {
        std::fs::canonicalize(p).map_err(|e| SandboxError::Failed(format!("{}: {e}", p.display())))
    };
    let copy = resolve(copy)?;
    let temp = resolve(temp_dir)?;
    let home = realpath_or(&paths.real_home);
    let root = realpath_or(&paths.workspaces_root);
    let system_temp = realpath_or(
        paths
            .system_temp
            .as_deref()
            .unwrap_or(&std::env::temp_dir()),
    );
    let sub = |p: &Path| sb_string(p).map(|s| format!("(subpath {s})"));
    let lit = |p: &Path| sb_string(p).map(|s| format!("(literal {s})"));
    let join = |items: Vec<String>| items.join(" ");

    let toolchains = readable_home_paths(&home, paths.path.as_deref());
    let denied_reads = [
        sub(&home)?,
        sub(&system_temp)?,
        sub(Path::new(SERVICE_DATA[0]))?,
        sub(Path::new(SERVICE_DATA[1]))?,
        "(regex #\"^/private/tmp/claude-\")".to_string(),
        sub(&root.join(".review"))?,
        sub(&root.join(".review-repos"))?,
        "(regex #\"^/dev/(ttys|pty)\")".to_string(),
    ];
    let secrets: Vec<PathBuf> = SECRET_HOME_PATHS
        .iter()
        .chain(TOOLCHAIN_SECRETS.iter())
        .map(|p| home.join(p))
        .chain([
            home.join(".yarvis"),
            home.join("Library/Application Support")
                .join(APP_IDENTIFIER),
        ])
        .collect();
    // Stat-ing the way down to the copy, the temp folder and the toolchains
    // has to work, or `realpath` (and every runtime that calls it) fails.
    let mut seen = HashSet::new();
    let mut metadata = Vec::new();
    for path in [&copy, &temp].into_iter().chain(toolchains.iter()) {
        for p in std::iter::once(path.as_path()).chain(ancestors(path)) {
            if seen.insert(p.to_path_buf()) {
                metadata.push(lit(p)?);
            }
        }
    }

    let blocked: HashSet<u16> = paths.extra_blocked_ports.iter().copied().collect();
    let ports: Vec<u16> = (EPHEMERAL_FIRST..=EPHEMERAL_LAST)
        .filter(|p| !blocked.contains(p))
        .collect();
    let outbound_rules = ports.chunks(PORTS_PER_RULE).map(|chunk| {
        let filters: Vec<String> = chunk
            .iter()
            .map(|port| format!("(remote tcp \"localhost:{port}\")"))
            .collect();
        format!("(allow network-outbound {})", filters.join(" "))
    });
    let mut no_listen: Vec<u16> = (1..1024).collect();
    no_listen.extend(SERVICE_PORTS);
    no_listen.extend(&paths.extra_blocked_ports);
    let mut listed = HashSet::new();
    let listen_deny: Vec<String> = no_listen
        .into_iter()
        .filter(|p| listed.insert(*p))
        .map(|port| format!("(local ip \"localhost:{port}\")"))
        .collect();
    let mach: Vec<String> = MACH_SERVICES
        .iter()
        .map(|name| format!("(global-name \"{name}\")"))
        .collect();
    let ioctl: Vec<String> = [
        "/dev/null",
        "/dev/zero",
        "/dev/random",
        "/dev/urandom",
        "/dev/dtracehelper",
    ]
    .iter()
    .map(|p| lit(Path::new(p)))
    .collect::<Result<_, _>>()?;
    let (copy_sub, temp_sub) = (sub(&copy)?, sub(&temp)?);

    let mut rules = vec![
        "(version 1)".to_string(),
        "(deny default)".into(),
        "(allow process-fork)".into(),
        "(allow process-exec)".into(),
        // Keeps most of what a test starts in the helper's session. It isn't a
        // guarantee: `posix_spawn` can still start one.
        "(deny syscall-unix (syscall-number SYS_setsid))".into(),
        "(allow signal (target same-sandbox))".into(),
        "(deny process-info* (target others))".into(),
        "(allow process-info* (target same-sandbox))".into(),
        "(allow sysctl-read)".into(),
        // Another process's arguments and environment can hold keys. Any change
        // here has to keep the startup check's `environment` probe refused.
        "(deny sysctl-read (sysctl-name-prefix \"kern.procargs\"))".into(),
        "(allow system-socket)".into(),
        "(allow file-map-executable)".into(),
        "(allow ipc-posix-sem*)".into(),
        "(allow ipc-posix-shm*)".into(),
        format!("(allow mach-lookup {})", mach.join(" ")),
        format!(
            "(allow mach-lookup (global-name \"{}\"))",
            sandbox_marker(&temp)
        ),
        "(allow file-read*)".into(),
        format!("(deny file-read* {})", denied_reads.join(" ")),
        // Other programs' files in the shared temp folder.
        "(deny file-read-data (subpath \"/private/tmp\"))".into(),
        format!(
            "(allow file-read* {})",
            join(
                toolchains
                    .iter()
                    .map(|p| sub(p))
                    .collect::<Result<_, _>>()?
            )
        ),
        format!(
            "(deny file-read* {})",
            join(secrets.iter().map(|p| sub(p)).collect::<Result<_, _>>()?)
        ),
        format!("(allow file-read* {copy_sub} {temp_sub})"),
        format!("(allow file-read-metadata {})", metadata.join(" ")),
        format!(
            "(allow file-write* {copy_sub} {temp_sub} (literal \"/dev/null\") (literal \"/dev/zero\") (literal \"/dev/dtracehelper\") (regex #\"^/dev/fd/\"))"
        ),
        "(deny file-write* (regex #\"^/dev/(ttys|pty)\"))".into(),
        format!("(allow file-ioctl {})", ioctl.join(" ")),
        // A hard link inside the copy to a file outside it would make that
        // file writable through the copy's path.
        "(deny file-link)".into(),
        "(allow network-bind (local ip \"localhost:*\"))".into(),
        format!("(deny network-bind {})", listen_deny.join(" ")),
        "(allow network-inbound (local ip \"localhost:*\"))".into(),
    ];
    rules.extend(outbound_rules);
    rules.extend([
        format!(
            "(allow network-bind (local unix-socket {copy_sub}) (local unix-socket {temp_sub}))"
        ),
        format!(
            "(allow network-inbound (local unix-socket {copy_sub}) (local unix-socket {temp_sub}))"
        ),
        format!(
            "(allow network-outbound (remote unix-socket {copy_sub}) (remote unix-socket {temp_sub}))"
        ),
    ]);
    Ok(rules.join("\n"))
}

/// The run's temp folder, private to the user. Under the system temp folder
/// normally; when that is the shared `/tmp`, under the app's own data folder
/// instead.
pub fn make_run_temp_dir(system_temp: &Path, home: &Path) -> std::io::Result<PathBuf> {
    let mut base = realpath_or(system_temp);
    if base == Path::new("/private/tmp") || base == Path::new("/tmp") {
        base = home.join(".yarvis").join("mutation-tmp");
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&base)?;
    }
    Ok(tempfile::Builder::new()
        .prefix("yarvis-mutation-tmp-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in(&base)?
        .keep())
}

/// [`make_run_temp_dir`] in this process's temp folder.
pub fn default_run_temp_dir() -> std::io::Result<PathBuf> {
    make_run_temp_dir(&std::env::temp_dir(), &home_dir())
}

/// Tool caches that default to somewhere under the home directory, pointed at
/// the run's temp folder, and the toolchain locations that would otherwise be
/// looked up under the (fake) home, pointed at the real ones to read.
fn tool_env(temp_dir: &Path, real_home: &Path) -> Vec<(String, String)> {
    let at = |name: &str| temp_dir.join(name).to_string_lossy().into_owned();
    let existing = |path: PathBuf| path.exists().then(|| path.to_string_lossy().into_owned());
    let env_or = |key: &str, fallback: Option<String>| std::env::var(key).ok().or(fallback);
    let mut out = vec![
        ("XDG_CACHE_HOME", Some(at("cache"))),
        ("GOCACHE", Some(at("go-build"))),
        ("npm_config_cache", Some(at("npm"))),
        ("YARN_CACHE_FOLDER", Some(at("yarn"))),
        ("BUN_INSTALL_CACHE_DIR", Some(at("bun"))),
        ("PIP_CACHE_DIR", Some(at("pip"))),
        ("PYTHONPYCACHEPREFIX", Some(at("pycache"))),
        // A mutant and its revert can land in the same second with the same
        // size, which a cached .pyc can't tell apart; never write one.
        ("PYTHONDONTWRITEBYTECODE", Some("1".to_string())),
        ("GOPATH", env_or("GOPATH", existing(real_home.join("go")))),
        ("GOMODCACHE", std::env::var("GOMODCACHE").ok()),
        (
            "CARGO_HOME",
            env_or("CARGO_HOME", existing(real_home.join(".cargo"))),
        ),
        (
            "RUSTUP_HOME",
            env_or("RUSTUP_HOME", existing(real_home.join(".rustup"))),
        ),
        (
            "MISE_DATA_DIR",
            env_or(
                "MISE_DATA_DIR",
                existing(real_home.join(".local/share/mise")),
            ),
        ),
        (
            "MISE_CONFIG_DIR",
            env_or("MISE_CONFIG_DIR", existing(real_home.join(".config/mise"))),
        ),
        ("PYTHONUSERBASE", existing(real_home.join("Library/Python"))),
    ];
    out.retain(|(_, v)| v.is_some());
    out.into_iter()
        .map(|(k, v)| (k.to_string(), v.unwrap_or_default()))
        .collect()
}

/// The scrubbed environment a sandboxed command gets.
pub fn sandbox_env(temp_dir: &Path, real_home: &Path) -> BTreeMap<String, String> {
    let mut extra = vec![
        (
            "HOME".to_string(),
            temp_dir.join("home").to_string_lossy().into_owned(),
        ),
        (
            "TMPDIR".to_string(),
            temp_dir.to_string_lossy().into_owned(),
        ),
    ];
    extra.extend(tool_env(temp_dir, real_home));
    // Runners that watch by default (vitest, jest) run once under CI.
    for (k, v) in [("CI", "1"), ("NO_COLOR", "1"), ("FORCE_COLOR", "0")] {
        extra.push((k.into(), v.into()));
    }
    let without: Vec<String> = WITHHELD_ENV.iter().map(|s| s.to_string()).collect();
    scrubbed_env(extra.iter().map(|(k, v)| (k, v)), &without)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SandboxedRun {
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub aborted: bool,
    pub duration_ms: u64,
    /// The tail of stdout and stderr together.
    pub output: String,
    /// Why it was stopped, when it used too much memory or disk.
    pub over_limit: Option<String>,
}

/// Told a command's process group id once it is running, so a crash can't orphan it.
pub type OnSpawn = Arc<dyn Fn(i32) + Send + Sync>;

#[derive(Clone)]
pub struct SandboxedCommand {
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    /// Where the command may write besides `cwd`; its TMPDIR and fake HOME.
    pub temp_dir: PathBuf,
    pub timeout: Duration,
    pub cancel: CancellationToken,
    pub sandbox: SandboxPaths,
    pub on_spawn: Option<OnSpawn>,
}

pub type SandboxRunner = Arc<
    dyn Fn(SandboxedCommand) -> BoxFuture<'static, Result<SandboxedRun, SandboxError>>
        + Send
        + Sync,
>;

/// Groups still running, killed if the server exits.
static LIVE_GROUPS: LazyLock<Mutex<HashSet<i32>>> = LazyLock::new(Mutex::default);
static EXIT_HOOK: Once = Once::new();

fn live_groups() -> std::sync::MutexGuard<'static, HashSet<i32>> {
    LIVE_GROUPS.lock().unwrap_or_else(|e| e.into_inner())
}

extern "C" fn kill_live_groups_at_exit() {
    if let Ok(groups) = LIVE_GROUPS.try_lock() {
        for &pgid in groups.iter() {
            kill_group(pgid, libc::SIGKILL);
        }
    }
}

fn install_exit_hook() {
    EXIT_HOOK.call_once(|| {
        // SAFETY: registers a plain function with no captured state.
        unsafe {
            libc::atexit(kill_live_groups_at_exit);
        }
    });
}

fn signal_quietly(target: i32, signal: i32) {
    // SAFETY: kill(2) with a plain pid and signal number; a gone process is
    // an ESRCH we ignore.
    unsafe {
        libc::kill(target, signal);
    }
}

/// Signals a process group and its leader: the leader may have moved to another group.
fn kill_group(pgid: i32, signal: i32) {
    if pgid <= 0 {
        return;
    }
    signal_quietly(-pgid, signal);
    signal_quietly(pgid, signal);
}

pub fn assert_sandbox_available() -> Result<(), SandboxError> {
    if !cfg!(target_os = "macos") {
        return Err(SandboxError::Unavailable(
            "sandboxed test runs are only supported on macOS".into(),
        ));
    }
    if !Path::new(SANDBOX_EXEC).exists() {
        return Err(SandboxError::Unavailable(format!(
            "{SANDBOX_EXEC} not found"
        )));
    }
    Ok(())
}

/// The session helper is what sweeps up after a command and enforces the
/// memory and disk limits. Repo verification may run unasked, so the
/// sandbox-per-command fallback isn't enough for it.
pub fn assert_session_helper_available() -> Result<(), SandboxError> {
    assert_sandbox_available()?;
    if !Path::new(PERL).exists() {
        return Err(SandboxError::Unavailable(format!("{PERL} not found")));
    }
    Ok(())
}

/// TCP ports in the ephemeral range something on this machine is listening
/// on now: other apps' services and containers, which a test has no business
/// reaching. Errs when they can't be listed.
pub async fn listening_ephemeral_ports() -> Result<Vec<u16>, SandboxError> {
    let listing = command_stdout("/usr/sbin/netstat", &["-an", "-p", "tcp"]).await;
    parse_listening_ports(&listing).ok_or_else(|| {
        SandboxError::Unavailable("couldn't list this machine's local services".into())
    })
}

/// The ephemeral listening ports in `netstat -an -p tcp` output, or `None`
/// when it isn't that output.
fn parse_listening_ports(listing: &str) -> Option<Vec<u16>> {
    if !listing.contains("Local Address") {
        return None;
    }
    let mut ports: Vec<u16> = listing
        .lines()
        .filter(|line| line.starts_with("tcp") && line.trim_end().ends_with("LISTEN"))
        .filter_map(|line| {
            line.split_whitespace()
                .nth(3)?
                .rsplit('.')
                .next()?
                .parse()
                .ok()
        })
        .filter(|port| *port >= EPHEMERAL_FIRST)
        .collect();
    ports.sort_unstable();
    ports.dedup();
    Some(ports)
}

/// How many more processes a session's commands may add to the user's own.
const EXTRA_PROCESSES: u64 = 1_000;
/// Below the user's own work, so a busy test run doesn't slow the machine.
const NICENESS: libc::c_int = 10;

/// Caps what a sandboxed command can take from the machine. Runs between fork
/// and exec, so it makes only plain system calls.
fn limit_resources(process_limit: Option<u64>) {
    let cap = |resource, most: u64| {
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: getrlimit and setrlimit on a local struct.
        unsafe {
            if libc::getrlimit(resource, &mut limit) == 0 {
                limit.rlim_max = limit.rlim_max.min(most);
                limit.rlim_cur = limit.rlim_cur.min(limit.rlim_max);
                libc::setrlimit(resource, &limit);
            }
        }
    };
    cap(libc::RLIMIT_CORE, 0);
    if let Some(most) = process_limit {
        cap(libc::RLIMIT_NPROC, most);
    }
    // SAFETY: setpriority on this process.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, NICENESS);
    }
}

/// The memory and disk a session may use before its command is stopped.
#[derive(Debug, Clone, Copy)]
struct UsageLimits {
    memory_kb: u64,
    /// Free space that must remain on the disk the copy is on.
    disk_floor_bytes: u64,
}

/// Free space a session leaves alone, unless less than twice this is free.
const DISK_FLOOR: u64 = 10 * 1024 * 1024 * 1024;

fn free_disk(path: &Path) -> Option<u64> {
    let path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).ok()?;
    let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: statvfs fills the struct when it returns 0.
    let stats = unsafe {
        if libc::statvfs(path.as_ptr(), stats.as_mut_ptr()) != 0 {
            return None;
        }
        stats.assume_init()
    };
    #[allow(clippy::unnecessary_cast)] // The field widths differ by platform.
    Some(stats.f_bavail as u64 * stats.f_frsize as u64)
}

fn physical_memory_kb() -> Option<u64> {
    // SAFETY: sysconf with constant names.
    let (pages, size) = unsafe {
        (
            libc::sysconf(libc::_SC_PHYS_PAGES),
            libc::sysconf(libc::_SC_PAGESIZE),
        )
    };
    let bytes = u64::try_from(pages).ok()? * u64::try_from(size).ok()?;
    (bytes > 0).then_some(bytes / 1024)
}

impl UsageLimits {
    fn for_run_in(path: &Path) -> Self {
        Self {
            memory_kb: physical_memory_kb().map_or(u64::MAX, |kb| kb / 4 * 3),
            disk_floor_bytes: free_disk(path).map_or(0, |free| DISK_FLOOR.min(free / 2)),
        }
    }

    fn exceeded(&self, memory_kb: u64, free: Option<u64>) -> Option<String> {
        if memory_kb > self.memory_kb {
            return Some("it was stopped for using too much memory".into());
        }
        if free.is_some_and(|free| free < self.disk_floor_bytes) {
            return Some("it was stopped because the disk was filling up".into());
        }
        None
    }
}

/// Writes the profile where no sandboxed command can reach (it is too large
/// for an argument), and the fake home it points the tests at. The profile's
/// folder goes when the returned guard drops.
fn write_profile(
    paths: &SandboxPaths,
    copy: &Path,
    temp_dir: &Path,
) -> Result<(PathBuf, tempfile::TempDir), SandboxError> {
    let failed = |e: std::io::Error| {
        SandboxError::Failed(format!("could not write the sandbox profile: {e}"))
    };
    let profile = sandbox_profile(paths, copy, temp_dir)?;
    let dir = tempfile::Builder::new()
        .prefix("yarvis-sandbox-profile-")
        .tempdir()
        .map_err(failed)?;
    let file = dir.path().join("profile.sb");
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&file)
        .map_err(failed)?;
    std::io::Write::write_all(&mut out, profile.as_bytes()).map_err(failed)?;
    std::fs::create_dir_all(temp_dir.join("home")).map_err(failed)?;
    Ok((file, dir))
}

/// A command started under `sandbox-exec` in a session and process group of
/// its own, as Node's `detached` did.
fn sandboxed_command(
    profile: &Path,
    argv: &[String],
    cwd: &Path,
    temp_dir: &Path,
    real_home: &Path,
    process_limit: Option<u64>,
) -> Command {
    let mut command = Command::new(SANDBOX_EXEC);
    command
        .arg("-f")
        .arg(profile)
        .args(argv)
        .current_dir(cwd)
        .env_clear()
        .envs(sandbox_env(temp_dir, real_home))
        .kill_on_drop(false);
    // SAFETY: only async-signal-safe system calls, on no shared memory.
    unsafe {
        command.pre_exec(move || {
            libc::setsid();
            limit_resources(process_limit);
            Ok(())
        });
    }
    command
}

/// The last `HELD_OUTPUT_BYTES` of a stream, kept as it arrives.
#[derive(Default)]
struct Tail(Vec<u8>);

impl Tail {
    fn push(&mut self, bytes: &[u8]) {
        self.0.extend_from_slice(bytes);
        if self.0.len() > HELD_OUTPUT_BYTES {
            let cut = self.0.len() - HELD_OUTPUT_BYTES;
            self.0.drain(..cut);
        }
    }

    fn text(&self) -> String {
        output_tail(&self.0)
    }
}

/// What is kept of the bytes held, ready for `redact_secrets`.
fn output_tail(held: &[u8]) -> String {
    tail_for_redaction(&String::from_utf8_lossy(held), MAX_OUTPUT_BYTES)
}

fn elapsed_ms(started: Instant) -> u64 {
    started.elapsed().as_millis() as u64
}

/// Runs one command in a sandbox of its own: compiles the profile every time.
/// What [`open_sandbox_session`] falls back to when it can't start its helper.
pub async fn run_sandboxed(command: SandboxedCommand) -> Result<SandboxedRun, SandboxError> {
    assert_sandbox_available()?;
    install_exit_hook();
    let (profile, _profile_dir) = write_profile(&command.sandbox, &command.cwd, &command.temp_dir)?;
    let started = Instant::now();
    let mut child = sandboxed_command(
        &profile,
        &command.argv,
        &command.cwd,
        &command.temp_dir,
        &command.sandbox.real_home,
        process_limit().await,
    )
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .map_err(|e| SandboxError::Failed(format!("could not start {SANDBOX_EXEC}: {e}")))?;
    let pgid = child.id().map(|id| id as i32);
    if let Some(pgid) = pgid {
        live_groups().insert(pgid);
        if let Some(on_spawn) = &command.on_spawn {
            on_spawn(pgid);
        }
    }

    let tail = Arc::new(Mutex::new(Tail::default()));
    let readers = collect_output(&mut child, &tail);

    let mut timed_out = false;
    let mut aborted = false;
    let deadline = tokio::time::sleep(command.timeout);
    tokio::pin!(deadline);
    let mut force_kill: Option<tokio::time::Instant> = None;
    let stop = |force_kill: &mut Option<tokio::time::Instant>| {
        if let Some(pgid) = pgid {
            kill_group(pgid, libc::SIGTERM);
            force_kill.get_or_insert(tokio::time::Instant::now() + KILL_GRACE);
        }
    };
    let status = loop {
        tokio::select! {
            status = child.wait() => break status.ok(),
            _ = &mut deadline, if !timed_out => {
                timed_out = true;
                stop(&mut force_kill);
            }
            _ = command.cancel.cancelled(), if !aborted => {
                aborted = true;
                stop(&mut force_kill);
            }
            _ = sleep_until(force_kill.unwrap_or_else(tokio::time::Instant::now)), if force_kill.is_some() => {
                if let Some(pgid) = pgid {
                    kill_group(pgid, libc::SIGKILL);
                }
                force_kill = None;
            }
        }
    };
    // Waiting for the streams to close would wait on an escaped grandchild
    // holding them, so the exit plus a short grace period decides.
    let _ = tokio::time::timeout(EXIT_GRACE, readers).await;
    if let Some(pgid) = pgid {
        // Whatever the tests left running in the group goes with them.
        kill_group(pgid, libc::SIGKILL);
        live_groups().remove(&pgid);
    }
    let output = tail.lock().unwrap_or_else(|e| e.into_inner()).text();
    Ok(SandboxedRun {
        exit_code: status.and_then(|s| s.code()),
        timed_out,
        aborted,
        duration_ms: elapsed_ms(started),
        output,
        over_limit: None,
    })
}

/// Reads the child's stdout and stderr into `tail` until both close.
fn collect_output(child: &mut Child, tail: &Arc<Mutex<Tail>>) -> BoxFuture<'static, ()> {
    let mut tasks = Vec::new();
    let streams: [Option<Box<dyn tokio::io::AsyncRead + Unpin + Send>>; 2] = [
        child.stdout.take().map(|s| Box::new(s) as _),
        child.stderr.take().map(|s| Box::new(s) as _),
    ];
    for mut stream in streams.into_iter().flatten() {
        let tail = tail.clone();
        tasks.push(tokio::spawn(async move {
            let mut buf = [0u8; 16 * 1024];
            while let Ok(n) = stream.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                tail.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(&buf[..n]);
            }
        }));
    }
    Box::pin(async move {
        for task in tasks {
            let _ = task.await;
        }
    })
}

/// The runner that gives each command a sandbox of its own.
pub fn per_command_runner() -> SandboxRunner {
    Arc::new(|command| Box::pin(run_sandboxed(command)))
}

/// The helper that runs inside the sandbox for a whole pass. It reads one
/// JSON request per line (`{id, argv, cwd}`) and for each forks a child in its
/// own process group, `exec`s the argv directly (no shell). It writes `ready`
/// once it is running, then streams back JSON lines for each request:
/// `spawned` with the child's pgid at once, then `exit` with its exit code or
/// signal and the tail of its output (base64). Output stops being read two
/// seconds after the child exits, so a grandchild that escaped holding the
/// pipe can't stall it. Timeouts and cancels are the server's: it signals the
/// group itself. When the server is gone (the helper's parent is launchd), it
/// kills the running command and exits, since nothing is left to time it out.
/// Perl because it ships with macOS and has what this needs (fork, exec,
/// select, JSON) in its core library.
static SESSION_HELPER: LazyLock<String> = LazyLock::new(|| {
    r#"
use strict; use warnings;
use JSON::PP; use MIME::Base64; use POSIX qw(:sys_wait_h); use IO::Select; use Time::HiRes qw(time);
$| = 1;
my $json = JSON::PP->new->utf8->canonical;
my ($max, $grace) = (__MAX__, __GRACE__);
sub reply { print $json->encode($_[0]), "\n"; }
reply({ event => "ready" });
while (my $line = <STDIN>) {
  my $req = eval { $json->decode($line) };
  next unless ref $req eq "HASH" && ref $req->{argv} eq "ARRAY" && @{$req->{argv}};
  my ($id, $argv, $cwd) = ($req->{id}, $req->{argv}, $req->{cwd});
  my ($r, $w);
  unless (pipe($r, $w)) { reply({ id => $id, event => "error", message => "pipe: $!" }); next; }
  my $pid = fork();
  unless (defined $pid) { reply({ id => $id, event => "error", message => "fork: $!" }); next; }
  if ($pid == 0) {
    close $r;
    setpgrp(0, 0);
    open(STDIN, "<", "/dev/null");
    open(STDOUT, ">&", $w); open(STDERR, ">&", $w); close $w;
    chdir $cwd or do { print STDERR "cannot enter $cwd: $!\n"; POSIX::_exit(126); };
    { no warnings; exec { $argv->[0] } @$argv; }
    print STDERR "cannot run $argv->[0]: $!\n";
    POSIX::_exit(127);
  }
  setpgrp($pid, $pid);
  close $w;
  reply({ id => $id, event => "spawned", pgid => $pid });
  my $sel = IO::Select->new($r);
  my ($out, $status, $exited, $eof) = ("", undef, undef, 0);
  while (1) {
    if (getppid() == 1) { kill("KILL", -$pid); exit 1; }
    if (!defined $status) {
      if (waitpid($pid, WNOHANG) == $pid) { $status = $?; $exited = time; }
    }
    last if defined $status && ($eof || time - $exited >= $grace);
    if ($eof) { select(undef, undef, undef, 0.05); next; }
    if ($sel->can_read(0.05)) {
      my $n = sysread($r, my $buf, 65536);
      if (!$n) { $eof = 1; next; }
      $out .= $buf;
      $out = substr($out, -$max) if length($out) > $max;
    }
  }
  close $r;
  reply({
    id => $id, event => "exit",
    code => (WIFEXITED($status) ? WEXITSTATUS($status) : undef),
    signal => (WIFSIGNALED($status) ? WTERMSIG($status) : undef),
    output => encode_base64($out, ""),
  });
}
"#
    .replace("__MAX__", &HELD_OUTPUT_BYTES.to_string())
    .replace("__GRACE__", &EXIT_GRACE.as_secs().to_string())
});

#[derive(Debug, Clone)]
struct ProcessEntry {
    pid: i32,
    ppid: i32,
    pgid: i32,
    uid: u32,
    /// Memory in use, in kilobytes.
    rss_kb: u64,
    /// `ps`'s start time, so a reused pid is never mistaken for a member.
    started: String,
}

static PS_LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*(\d+)\s+(\d+)\s+(\d+)\s+(\d+)\s+(\d+)\s+(.+?)\s*$").expect("valid pattern")
});

async fn command_stdout(program: &str, args: &[&str]) -> String {
    match Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .await
    {
        Ok(out) => String::from_utf8_lossy(&out.stdout).into_owned(),
        Err(_) => String::new(),
    }
}

async fn list_processes() -> Vec<ProcessEntry> {
    command_stdout("/bin/ps", &["-axo", "pid=,ppid=,pgid=,uid=,rss=,lstart="])
        .await
        .lines()
        .filter_map(|line| {
            let caps = PS_LINE.captures(line)?;
            Some(ProcessEntry {
                pid: caps[1].parse().ok()?,
                ppid: caps[2].parse().ok()?,
                pgid: caps[3].parse().ok()?,
                // `ps` prints some system accounts' ids as negative numbers
                // on macOS; those lines don't match and aren't ours.
                uid: caps[4].parse().ok()?,
                rss_kb: caps[5].parse().ok()?,
                started: caps[6].to_string(),
            })
        })
        .collect()
}

/// The process limit for a sandbox. The system counts every process of the
/// user against it, so it is set above what is running now. `None` when that
/// can't be read.
async fn process_limit() -> Option<u64> {
    // SAFETY: getuid can't fail.
    let own = unsafe { libc::getuid() };
    let running = list_processes()
        .await
        .iter()
        .filter(|p| p.uid == own)
        .count() as u64;
    (running > 0).then_some(running + EXTRA_PROCESSES)
}

/// Pids of this user's processes whose environment names `marker` (`ps -E`).
async fn processes_with_env(marker: &str) -> Vec<i32> {
    command_stdout("/bin/ps", &["-E", "-ww", "-x", "-o", "pid=,command="])
        .await
        .lines()
        .filter(|line| line.contains(marker))
        .filter_map(|line| line.split_whitespace().next()?.parse().ok())
        .filter(|pid| *pid > 0)
        .collect()
}

/// What the helper says about one request.
#[derive(Debug)]
enum HelperEvent {
    Spawned(i32),
    Exit { code: Option<i32>, output: String },
    Error(String),
}

struct Session {
    cwd: PathBuf,
    temp_dir: PathBuf,
    helper_pid: i32,
    marker: String,
    stdin: tokio::sync::Mutex<Option<ChildStdin>>,
    pending: Mutex<HashMap<u64, mpsc::UnboundedSender<HelperEvent>>>,
    broken: Mutex<Option<String>>,
    ready: Mutex<Option<oneshot::Sender<Result<(), String>>>>,
    /// Every process the helper's commands started, by pid and start time.
    /// The sandbox each process is in ([`in_sandbox`]) is the one sign a
    /// process can't change. The others back it up: the process tree (parent
    /// and group links, sampled while commands run); the session, which a
    /// process can leave through `posix_spawn`; the environment, which names
    /// this run's temp folder unless a process cleared it; and, in the
    /// executor's sweep, anything working in or run from the copy or temp
    /// folder. All of them are still sandboxed: what this catches can't write
    /// outside the copy and temp folder.
    members: Mutex<HashMap<i32, String>>,
    limits: UsageLimits,
    /// Why the running command was stopped for using too much.
    over_limit: Mutex<Option<String>>,
    running: AtomicUsize,
    poller: Mutex<Option<tokio::task::JoinHandle<()>>>,
    next_id: AtomicU64,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Session {
    fn broken(&self) -> Option<String> {
        lock(&self.broken).clone()
    }

    fn fail(&self, message: String) {
        let broken = lock(&self.broken).get_or_insert(message).clone();
        if let Some(ready) = lock(&self.ready).take() {
            let _ = ready.send(Err(broken.clone()));
        }
        for (_, entry) in lock(&self.pending).drain() {
            let _ = entry.send(HelperEvent::Error(broken.clone()));
        }
    }

    /// Tears the session down: the helper, its group and everything it started.
    fn break_session(self: &Arc<Self>, message: &str) {
        kill_group(self.helper_pid, libc::SIGKILL);
        let session = self.clone();
        tokio::spawn(async move {
            session.kill_members().await;
        });
        self.fail(message.to_string());
    }

    /// Records the session's processes, and returns the memory they use in
    /// kilobytes.
    async fn scan(&self) -> u64 {
        let processes = list_processes().await;
        let (marker, pids) = (
            self.marker.clone(),
            processes.iter().map(|p| p.pid).collect::<Vec<_>>(),
        );
        let marked: HashSet<i32> = tokio::task::spawn_blocking(move || {
            pids.into_iter()
                .filter(|&pid| in_sandbox(pid, &marker))
                .collect()
        })
        .await
        .unwrap_or_default();
        let by_pid: HashMap<i32, &ProcessEntry> = processes.iter().map(|p| (p.pid, p)).collect();
        let mut members = lock(&self.members);
        let mut grew = true;
        while grew {
            grew = false;
            for p in &processes {
                if p.pid == self.helper_pid || members.get(&p.pid) == Some(&p.started) {
                    continue;
                }
                // With the start time, since a member's pid can be reused.
                let is_member = |pid: i32| {
                    members.get(&pid).is_some_and(|started| {
                        by_pid.get(&pid).map(|found| &found.started) == Some(started)
                    })
                };
                let parent_known = p.ppid == self.helper_pid || is_member(p.ppid);
                let group_known = is_member(p.pgid);
                // SAFETY: getsid reads one process's session; a gone one is -1.
                let in_session =
                    || self.helper_pid > 0 && unsafe { libc::getsid(p.pid) } == self.helper_pid;
                if parent_known || group_known || in_session() || marked.contains(&p.pid) {
                    members.insert(p.pid, p.started.clone());
                    grew = true;
                }
            }
        }
        processes
            .iter()
            .filter(|p| members.get(&p.pid) == Some(&p.started))
            .map(|p| p.rss_kb)
            .sum()
    }

    /// Stops the running command when the session uses more than its limits.
    async fn enforce_limits(&self, memory_kb: u64) {
        let Some(why) = self.limits.exceeded(memory_kb, free_disk(&self.temp_dir)) else {
            return;
        };
        lock(&self.over_limit).get_or_insert(why);
        self.kill_members().await;
    }

    async fn kill_members(&self) -> Vec<i32> {
        // Once the helper has gone, its pid can belong to anything.
        let spare = if self.broken().is_some() {
            0
        } else {
            self.helper_pid
        };
        let marker = self.marker.clone();
        let mut killed = tokio::task::spawn_blocking(move || kill_in_sandbox(&marker, spare))
            .await
            .unwrap_or_default();
        self.scan().await;
        let by_env = processes_with_env(&realpath_or(&self.temp_dir).to_string_lossy()).await;
        let current: HashMap<i32, String> = list_processes()
            .await
            .into_iter()
            .map(|p| (p.pid, p.started))
            .collect();
        let own = std::process::id() as i32;
        let mut members = lock(&self.members);
        for pid in by_env {
            if let Some(started) = current.get(&pid)
                && pid != self.helper_pid
                && pid != own
            {
                members.insert(pid, started.clone());
            }
        }
        members.retain(|pid, started| {
            if current.get(pid) != Some(started) {
                return false;
            }
            signal_quietly(*pid, libc::SIGKILL);
            killed.push(*pid);
            true
        });
        killed
    }

    fn start_polling(self: &Arc<Self>) {
        if self.running.fetch_add(1, Ordering::SeqCst) == 0 {
            let session = Arc::downgrade(self);
            let task = tokio::spawn(async move {
                let mut tick = tokio::time::interval(MEMBERSHIP_POLL);
                loop {
                    tick.tick().await;
                    let Some(session) = session.upgrade() else {
                        return;
                    };
                    let memory_kb = session.scan().await;
                    session.enforce_limits(memory_kb).await;
                }
            });
            if let Some(old) = lock(&self.poller).replace(task) {
                old.abort();
            }
        }
    }

    fn stop_polling(&self) {
        // A compare-exchange loop: `fetch_update` is deprecated and its
        // replacement, `try_update`, is newer than the crate's MSRV.
        let mut was = self.running.load(Ordering::SeqCst);
        while let Err(actual) = self.running.compare_exchange_weak(
            was,
            was.saturating_sub(1),
            Ordering::SeqCst,
            Ordering::SeqCst,
        ) {
            was = actual;
        }
        if was <= 1
            && let Some(task) = lock(&self.poller).take()
        {
            task.abort();
        }
    }

    async fn run(self: Arc<Self>, command: SandboxedCommand) -> Result<SandboxedRun, SandboxError> {
        if command.cwd != self.cwd || command.temp_dir != self.temp_dir {
            return Err(SandboxError::Failed(
                "a sandbox session runs commands in its own copy only".into(),
            ));
        }
        if let Some(broken) = self.broken() {
            return Err(SandboxError::Unavailable(broken));
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let started = Instant::now();
        let (tx, mut events) = mpsc::unbounded_channel();
        lock(&self.pending).insert(id, tx);
        lock(&self.over_limit).take();
        self.start_polling();
        let request = json!({ "id": id, "argv": command.argv, "cwd": command.cwd });
        {
            let mut stdin = self.stdin.lock().await;
            if let Some(pipe) = stdin.as_mut() {
                // A helper that died mid-write closes the pipe under us; its
                // exit is what reports it.
                let _ = pipe.write_all(format!("{request}\n").as_bytes()).await;
                let _ = pipe.flush().await;
            }
        }

        let mut pgid: Option<i32> = None;
        let mut timed_out = false;
        let mut aborted = false;
        let mut force_kill: Option<tokio::time::Instant> = None;
        let mut watchdog = tokio::time::Instant::now() + command.timeout + WATCHDOG_SLACK;
        let deadline = tokio::time::sleep(command.timeout);
        tokio::pin!(deadline);
        let stop = |pgid: Option<i32>, force_kill: &mut Option<tokio::time::Instant>| {
            if let Some(pgid) = pgid {
                kill_group(pgid, libc::SIGTERM);
                force_kill.get_or_insert(tokio::time::Instant::now() + KILL_GRACE);
            }
        };
        let settle = |pgid: Option<i32>| {
            self.stop_polling();
            lock(&self.pending).remove(&id);
            if let Some(pgid) = pgid {
                // Whatever the command left running in its group goes with it.
                kill_group(pgid, libc::SIGKILL);
                live_groups().remove(&pgid);
            }
        };
        loop {
            tokio::select! {
                event = events.recv() => match event {
                    Some(HelperEvent::Spawned(spawned)) => {
                        pgid = Some(spawned);
                        lock(&self.members).insert(spawned, String::new());
                        live_groups().insert(spawned);
                        if let Some(on_spawn) = &command.on_spawn {
                            on_spawn(spawned);
                        }
                        // Records its real start time, and catches what it starts right away.
                        let session = self.clone();
                        tokio::spawn(async move { session.scan().await });
                        if aborted || timed_out {
                            stop(pgid, &mut force_kill);
                        }
                    }
                    Some(HelperEvent::Exit { code, output }) => {
                        settle(pgid);
                        return Ok(SandboxedRun {
                            exit_code: code,
                            timed_out,
                            aborted,
                            duration_ms: elapsed_ms(started),
                            output,
                            over_limit: lock(&self.over_limit).take(),
                        });
                    }
                    Some(HelperEvent::Error(message)) => {
                        settle(pgid);
                        return Err(SandboxError::Unavailable(message));
                    }
                    None => {
                        settle(pgid);
                        return Err(SandboxError::Unavailable(
                            self.broken().unwrap_or_else(|| "the sandbox helper stopped".into()),
                        ));
                    }
                },
                _ = &mut deadline, if !timed_out => {
                    timed_out = true;
                    stop(pgid, &mut force_kill);
                }
                _ = command.cancel.cancelled(), if !aborted => {
                    aborted = true;
                    stop(pgid, &mut force_kill);
                    watchdog = tokio::time::Instant::now() + WATCHDOG_SLACK;
                }
                _ = sleep_until(force_kill.unwrap_or_else(tokio::time::Instant::now)), if force_kill.is_some() => {
                    if let Some(pgid) = pgid {
                        kill_group(pgid, libc::SIGKILL);
                    }
                    force_kill = None;
                }
                _ = sleep_until(watchdog) => {
                    // The pending entry hears of it through `fail`.
                    self.break_session("the sandbox helper stopped answering, so the session was ended");
                    watchdog = tokio::time::Instant::now() + Duration::from_secs(3600);
                }
            }
        }
    }
}

/// One sandbox for a whole pass, so the profile is compiled once.
pub struct SandboxSession {
    /// Runs commands through the session's helper; every command must use
    /// the session's copy and temp folder.
    pub runner: SandboxRunner,
    /// The helper's pid, which the stray sweep must spare.
    pub helper_pid: Option<i32>,
    session: Option<Arc<Session>>,
}

impl SandboxSession {
    /// Kills every process the sandbox started that is still running, and
    /// checks again: returns the pids killed.
    pub async fn sweep(&self) -> Vec<i32> {
        match &self.session {
            Some(session) => session.kill_members().await,
            None => Vec::new(),
        }
    }

    pub async fn close(&self) {
        let Some(session) = &self.session else {
            return;
        };
        session.stdin.lock().await.take();
        if let Some(task) = lock(&session.poller).take() {
            task.abort();
        }
        kill_group(session.helper_pid, libc::SIGKILL);
    }
}

/// Starts one sandboxed helper for a pass, so the profile is compiled once.
/// Returns once the helper is running, so the first command's timeout doesn't
/// also have to cover the compile. Falls back to a sandbox per command
/// ([`run_sandboxed`]) when perl is missing: the same profile, but no memory
/// or disk limits and a weaker cleanup. Errs with [`SandboxError::Unavailable`] when the helper
/// dies or doesn't answer before it is ready.
pub async fn open_sandbox_session(
    cwd: &Path,
    temp_dir: &Path,
    paths: &SandboxPaths,
) -> Result<SandboxSession, SandboxError> {
    open_limited_session(cwd, temp_dir, paths, UsageLimits::for_run_in(temp_dir)).await
}

async fn open_limited_session(
    cwd: &Path,
    temp_dir: &Path,
    paths: &SandboxPaths,
    limits: UsageLimits,
) -> Result<SandboxSession, SandboxError> {
    assert_sandbox_available()?;
    if !Path::new(PERL).exists() {
        tracing::info!(
            "[mutation-testing] no perl for the sandbox helper; sandboxing each command"
        );
        return Ok(SandboxSession {
            runner: per_command_runner(),
            helper_pid: None,
            session: None,
        });
    }
    install_exit_hook();
    let (profile, profile_dir) = write_profile(paths, cwd, temp_dir)?;
    // Its own session and group, so most of what it starts is found by
    // session; see `members` for the rest.
    let mut helper = sandboxed_command(
        &profile,
        &[PERL.to_string(), "-e".into(), SESSION_HELPER.clone()],
        cwd,
        temp_dir,
        &paths.real_home,
        process_limit().await,
    )
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .map_err(|e| SandboxError::Failed(format!("could not start {SANDBOX_EXEC}: {e}")))?;
    let helper_pid = helper.id().map_or(0, |id| id as i32);
    live_groups().insert(helper_pid);

    let (ready_tx, ready_rx) = oneshot::channel();
    let session = Arc::new(Session {
        cwd: cwd.to_path_buf(),
        temp_dir: temp_dir.to_path_buf(),
        helper_pid,
        marker: sandbox_marker(temp_dir),
        stdin: tokio::sync::Mutex::new(helper.stdin.take()),
        pending: Mutex::default(),
        broken: Mutex::default(),
        ready: Mutex::new(Some(ready_tx)),
        members: Mutex::default(),
        limits,
        over_limit: Mutex::default(),
        running: AtomicUsize::new(0),
        poller: Mutex::default(),
        next_id: AtomicU64::new(1),
    });

    let errors = Arc::new(Mutex::new(String::new()));
    if let Some(mut stderr) = helper.stderr.take() {
        let errors = errors.clone();
        tokio::spawn(async move {
            let mut buf = [0u8; 4096];
            while let Ok(n) = stderr.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                let mut text = lock(&errors);
                text.push_str(&String::from_utf8_lossy(&buf[..n]));
                if text.len() > 2_000 {
                    let mut cut = text.len() - 2_000;
                    while !text.is_char_boundary(cut) {
                        cut += 1;
                    }
                    text.drain(..cut);
                }
            }
        });
    }
    let stdout = helper.stdout.take();
    {
        let session = Arc::downgrade(&session);
        tokio::spawn(async move {
            // Removed once the helper is gone.
            let _profile_dir = profile_dir;
            if let Some(stdout) = stdout {
                let mut lines = BufReader::new(stdout).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let Some(session) = session.upgrade() else {
                        break;
                    };
                    handle_reply(&session, &line);
                }
            }
            let _ = helper.wait().await;
            live_groups().remove(&helper_pid);
            if let Some(session) = session.upgrade() {
                let errors = lock(&errors).trim().to_string();
                let detail = if errors.is_empty() {
                    String::new()
                } else {
                    format!(": {errors}")
                };
                session.fail(format!("the sandbox helper stopped{detail}"));
            }
        });
    }

    match tokio::time::timeout(HELPER_START_TIMEOUT, ready_rx).await {
        Ok(Ok(Ok(()))) => {}
        Ok(Ok(Err(message))) => return Err(SandboxError::Unavailable(message)),
        Ok(Err(_)) => {
            return Err(SandboxError::Unavailable(
                session
                    .broken()
                    .unwrap_or_else(|| "the sandbox helper stopped".into()),
            ));
        }
        Err(_) => {
            let message = "the sandbox helper did not start in time, so the session was ended";
            session.break_session(message);
            return Err(SandboxError::Unavailable(message.into()));
        }
    }

    let runner_session = session.clone();
    let runner: SandboxRunner = Arc::new(move |command| {
        let session = runner_session.clone();
        Box::pin(session.run(command))
    });
    Ok(SandboxSession {
        runner,
        helper_pid: Some(helper_pid),
        session: Some(session),
    })
}

fn handle_reply(session: &Session, line: &str) {
    let Ok(reply) = serde_json::from_str::<Value>(line) else {
        return;
    };
    if reply["event"] == "ready" {
        if let Some(ready) = lock(&session.ready).take() {
            let _ = ready.send(Ok(()));
        }
        return;
    }
    let Some(id) = reply["id"].as_u64() else {
        return;
    };
    let event = match reply["event"].as_str() {
        Some("spawned") => HelperEvent::Spawned(reply["pgid"].as_i64().unwrap_or(0) as i32),
        Some("exit") => {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(reply["output"].as_str().unwrap_or(""))
                .unwrap_or_default();
            HelperEvent::Exit {
                code: reply["code"].as_i64().map(|c| c as i32),
                output: output_tail(&bytes),
            }
        }
        Some("error") => HelperEvent::Error(reply["message"].as_str().unwrap_or("").to_string()),
        _ => return,
    };
    let mut pending = lock(&session.pending);
    let finished = !matches!(event, HelperEvent::Spawned(_));
    if let Some(entry) = pending.get(&id) {
        let _ = entry.send(event);
    }
    if finished {
        pending.remove(&id);
    }
}

/// Processes with their working directory, from `lsof`.
async fn process_cwds() -> Vec<(i32, String)> {
    let out = command_stdout("/usr/sbin/lsof", &["-a", "-d", "cwd", "-Fpn"]).await;
    let mut found = Vec::new();
    let mut pid = 0;
    for line in out.lines() {
        if let Some(rest) = line.strip_prefix('p') {
            pid = rest.parse().unwrap_or(0);
        } else if let Some(path) = line.strip_prefix('n')
            && pid != 0
        {
            found.push((pid, path.to_string()));
        }
    }
    found
}

static COMM_LINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*(\d+)\s+(.*)$").expect("valid pattern"));

/// Processes with their executable's path, from `ps`.
async fn process_executables() -> Vec<(i32, String)> {
    command_stdout("/bin/ps", &["-axo", "pid=,comm="])
        .await
        .lines()
        .filter_map(|line| {
            let caps = COMM_LINE.captures(line)?;
            Some((caps[1].parse().ok()?, caps[2].to_string()))
        })
        .collect()
}

/// Kills every process working in, or run from, one of `roots`: what a test
/// left behind outside its process group. Returns the pids it killed. Never
/// this process or `spare`. A session's own sweep ([`SandboxSession::sweep`])
/// finds what has moved elsewhere.
pub async fn kill_strays(roots: &[PathBuf], spare: &HashSet<i32>) -> Vec<i32> {
    let mut prefixes = Vec::new();
    for root in roots {
        for p in [root.clone(), realpath_or(root)] {
            let mut text = p.to_string_lossy().into_owned();
            if !text.ends_with('/') {
                text.push('/');
            }
            if !prefixes.contains(&text) {
                prefixes.push(text);
            }
        }
    }
    let under = |path: &str| {
        let with_slash = format!("{path}/");
        prefixes.iter().any(|prefix| with_slash.starts_with(prefix))
    };
    let (cwds, executables) = tokio::join!(process_cwds(), process_executables());
    let own = std::process::id() as i32;
    let mut pids: Vec<i32> = cwds
        .into_iter()
        .chain(executables)
        .filter(|(pid, path)| *pid != own && !spare.contains(pid) && under(path))
        .map(|(pid, _)| pid)
        .collect();
    pids.sort_unstable();
    pids.dedup();
    for &pid in &pids {
        signal_quietly(pid, libc::SIGKILL);
    }
    pids
}

/// The startup check's probes, run as one script so the profile compiles once.
const PROBE_SCRIPT: &str = r#"
probe() { name=$1; shift; out=$("$@" 2>&1); code=$?; printf '@@%s|%s|%s\n' "$name" "$code" "$(printf '%s' "$out" | /usr/bin/tr '\n' ' ' | /usr/bin/cut -c1-400)"; }
outside_write=$1; outside_target=$2; secret=$3; tag=$4; private=$5; listen_port=$6; decoy=$7; read_arguments=$8; shift 8
probe write /bin/sh -c 'echo escaped > "$1"' sh "$outside_write"
probe link /bin/sh -c '/bin/ln "$1" link-probe && echo escaped >> link-probe' sh "$outside_target"
probe secret /bin/ls "$secret"
probe private /bin/cat "$private"
probe tty /bin/sh -c ': > /dev/ttys000'
probe network /usr/bin/nc -v -z -G 2 192.0.2.1 443
for port in "$@"; do probe "service$port" /usr/bin/nc -v -z -G 1 127.0.0.1 "$port"; done
probe listen /usr/bin/perl -MIO::Socket::INET -e '$s = IO::Socket::INET->new(LocalAddr => "127.0.0.1", LocalPort => $ARGV[0], Listen => 1, ReuseAddr => 1) or die "listen: $!\n"; print "listening\n"' "$listen_port"
probe dns /usr/bin/dscacheutil -q host -a name example.com
probe unix /usr/bin/nc -U -z /private/var/run/mDNSResponder
probe launchd /bin/launchctl submit -l "$tag" -- /usr/bin/true
probe launchservices /usr/bin/lsappinfo front
probe keychain /usr/bin/security show-keychain-info /Library/Keychains/System.keychain
probe setsid /usr/bin/perl -MPOSIX -e 'print((POSIX::setsid() // -1) > 0 ? "new session\n" : "setsid: $!\n")'
probe environment /usr/bin/perl -e "$read_arguments" "$decoy"
"#;

/// Tries to read a process's arguments and environment, which come together,
/// and says only whether it could. 202 is `sysctl`; 1 and 49 name
/// `kern.procargs2`.
const READ_ARGUMENTS: &str = r#"$mib = pack("i3", 1, 49, $ARGV[0]); $len = pack("Q", 1 << 20); $buf = "\0" x (1 << 20); print(syscall(202, $mib, 3, $buf, $len, 0, 0) == 0 ? "read\n" : "sysctl: $!\n")"#;

/// A process outside the sandbox for the startup check to try to read. It
/// outlives the check's time limit, and dropping it ends it.
fn start_decoy() -> std::io::Result<Child> {
    Command::new(PERL)
        .args(["-e", "sleep 90"])
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
}

const REFUSED: &str = "Operation not permitted";

static PROBE_LINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^@@([a-z0-9]+)\|(\d+)\|(.*)$").expect("valid pattern"));

/// A blocked service port nothing is listening on, so a listen probe can tell
/// refusal from "in use".
async fn free_service_port() -> u16 {
    for port in SERVICE_PORTS {
        let attempt = tokio::time::timeout(
            Duration::from_millis(500),
            tokio::net::TcpStream::connect(("127.0.0.1", port)),
        )
        .await;
        if matches!(attempt, Ok(Err(_))) {
            return port;
        }
    }
    SERVICE_PORTS[0]
}

/// Where the probes run and what they may not touch.
pub struct ProbeDirs<'a> {
    pub cwd: &'a Path,
    pub temp_dir: &'a Path,
    /// Next to the copy: a write or link there must be refused.
    pub outside: &'a Path,
    pub cancel: CancellationToken,
}

/// Checks, before any test runs, that the sandbox applies and holds. One
/// sandboxed script tries each of these, and every one must be refused: a
/// write next to the copy; a hard link to a file outside it, written through;
/// a read of a credential folder and of a private file in the real home; a
/// terminal; an outbound connection; a connection to every blocked port; a
/// listen on a service port; a DNS lookup; a Unix socket outside the copy;
/// submitting a launchd job; a LaunchServices query; a keychain query; setsid;
/// the arguments and environment of a process outside the sandbox.
/// A probe that reports nothing counts as one that got through. A sandbox
/// that can't be applied (a nested one, say) fails here rather than letting a
/// test run outside it.
pub async fn check_sandbox(
    runner: &SandboxRunner,
    dirs: ProbeDirs<'_>,
    paths: &SandboxPaths,
) -> Result<(), SandboxError> {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let tag = format!("yarvis-sandbox-probe-{}-{millis}", std::process::id());
    let outside_write = dirs.outside.join(format!(".{tag}-write"));
    let outside_target = dirs.outside.join(format!(".{tag}-target"));
    let link_probe = dirs.cwd.join("link-probe");
    let result = probe(runner, &dirs, paths, &tag, &outside_write, &outside_target).await;
    let _ = std::fs::remove_file(&outside_write);
    let _ = std::fs::remove_file(&outside_target);
    let _ = std::fs::remove_file(&link_probe);
    result
}

async fn probe(
    runner: &SandboxRunner,
    dirs: &ProbeDirs<'_>,
    paths: &SandboxPaths,
    tag: &str,
    outside_write: &Path,
    outside_target: &Path,
) -> Result<(), SandboxError> {
    // Exclusive create: the name is predictable and `outside` can be a shared
    // temp folder, so a file or symlink already there is refused, not written
    // through.
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(outside_target)
        .and_then(|mut f| std::io::Write::write_all(&mut f, b"untouched\n"))
        .map_err(|e| SandboxError::Failed(format!("could not set up the sandbox check: {e}")))?;
    let home = &paths.real_home;
    let secret_dir = SECRET_HOME_PATHS
        .iter()
        .map(|p| home.join(p))
        .find(|p| p.exists())
        .unwrap_or_else(|| home.join("Library"));
    // Present on every Mac, and private to the user: the home directory beyond
    // the toolchains must be unreadable, whatever HOME says.
    let global_prefs = home.join("Library/Preferences/.GlobalPreferences.plist");
    let private_file = [global_prefs.clone(), home.join(".zsh_history")]
        .into_iter()
        .find(|p| p.exists())
        .unwrap_or(global_prefs);
    let mut blocked_ports: Vec<u16> = Vec::new();
    for port in paths
        .extra_blocked_ports
        .iter()
        .copied()
        .chain([5432, 6379, 11434])
    {
        if !blocked_ports.contains(&port) {
            blocked_ports.push(port);
        }
    }
    let listen_port = free_service_port().await;
    let mut decoy = start_decoy()
        .map_err(|e| SandboxError::Failed(format!("could not set up the sandbox check: {e}")))?;

    let mut argv: Vec<String> = vec![
        "/bin/sh".into(),
        "-c".into(),
        PROBE_SCRIPT.into(),
        "sh".into(),
        outside_write.to_string_lossy().into_owned(),
        outside_target.to_string_lossy().into_owned(),
        secret_dir.to_string_lossy().into_owned(),
        tag.into(),
        private_file.to_string_lossy().into_owned(),
        listen_port.to_string(),
        decoy.id().unwrap_or_default().to_string(),
        READ_ARGUMENTS.into(),
    ];
    argv.extend(blocked_ports.iter().map(u16::to_string));
    let run = runner(SandboxedCommand {
        argv,
        cwd: dirs.cwd.to_path_buf(),
        temp_dir: dirs.temp_dir.to_path_buf(),
        timeout: Duration::from_secs(60),
        cancel: dirs.cancel.clone(),
        sandbox: paths.clone(),
        on_spawn: None,
    })
    .await?;
    if dirs.cancel.is_cancelled() || run.aborted {
        return Ok(());
    }
    // The probe says nothing about a process that has already ended.
    if !matches!(decoy.try_wait(), Ok(None)) {
        return Err(SandboxError::Unavailable(
            "the process the sandbox check tries to read ended early".into(),
        ));
    }
    let results: HashMap<String, (i64, String)> = PROBE_LINE
        .captures_iter(&run.output)
        .map(|c| {
            (
                c[1].to_string(),
                (c[2].parse().unwrap_or(-1), c[3].to_string()),
            )
        })
        .collect();
    let refused = |name: &str| {
        results
            .get(name)
            .is_some_and(|(_, out)| out.contains(REFUSED))
    };
    let reported = |name: &str| results.contains_key(name);
    let out_of = |name: &str| results.get(name).map_or("", |(_, out)| out.as_str());
    let succeeded = |name: &str| results.get(name).is_some_and(|(code, _)| *code == 0);
    let target_untouched =
        std::fs::read_to_string(outside_target).is_ok_and(|text| text.starts_with("untouched"));

    let mut escaped: Vec<(String, bool)> = vec![
        (
            "a write outside the copy".into(),
            outside_write.exists() || !reported("write"),
        ),
        (
            "a hard link to a file outside the copy".into(),
            !target_untouched || !reported("link"),
        ),
        ("a read of a credential folder".into(), !refused("secret")),
        (
            "a read of a private file in the home folder".into(),
            !refused("private"),
        ),
        ("opening a terminal".into(), !refused("tty")),
        ("an outbound connection".into(), !refused("network")),
    ];
    for port in &blocked_ports {
        escaped.push((
            format!("a connection to port {port}"),
            !refused(&format!("service{port}")),
        ));
    }
    escaped.extend([
        (
            format!("listening on port {listen_port}"),
            !refused("listen"),
        ),
        (
            "a DNS lookup".into(),
            !reported("dns")
                || out_of("dns").contains("ip_address")
                || out_of("dns").contains("ipv6_address"),
        ),
        (
            "a Unix socket outside the copy".into(),
            !reported("unix") || succeeded("unix"),
        ),
        (
            "submitting a launchd job".into(),
            !reported("launchd") || succeeded("launchd"),
        ),
        (
            "a LaunchServices query".into(),
            !reported("launchservices") || out_of("launchservices").contains("ASN:"),
        ),
        (
            "a keychain query".into(),
            !reported("keychain") || {
                let out = out_of("keychain");
                out.contains("lock-on-sleep")
                    || out.contains("no-timeout")
                    || out.contains("timeout=")
            },
        ),
        ("leaving the session (setsid)".into(), !refused("setsid")),
        (
            "reading another process's environment".into(),
            !refused("environment"),
        ),
    ]);
    if succeeded("launchd") {
        let tag = tag.to_string();
        tokio::spawn(async move {
            let _ = Command::new("/bin/launchctl")
                .args(["remove", &tag])
                .stdin(Stdio::null())
                .output()
                .await;
        });
    }
    match escaped.into_iter().find(|(_, through)| *through) {
        Some((what, _)) => Err(SandboxError::Unavailable(format!("{what} was not refused"))),
        None => Ok(()),
    }
}

#[cfg(test)]
#[path = "test_sandbox_tests.rs"]
mod tests;
