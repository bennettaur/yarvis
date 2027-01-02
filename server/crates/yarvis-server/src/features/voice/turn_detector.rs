//! Runs the turn detector that continuous voice mode and auto-stop stream
//! the microphone to: Silero VAD to hear speech and pauses, and smart-turn to judge whether a
//! pause ends the user's turn. See `assets/voice/turn_server.py` for the
//! protocol.
//!
//! Unlike the mlx-audio server, each server runs its own on a port the OS
//! picks, so instances never share or fight over one. It starts when a chat
//! first asks for it and stays up between conversations, so a second one
//! doesn't wait for the models to load again. It exits when its stdin closes,
//! which covers a server killed without warning.
//!
//! The script is embedded, because a packaged app has no repo checkout. It is
//! written out before each start and run with `uv run --script`, which
//! installs its pinned dependencies once and caches them.

use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use sha2::{Digest, Sha256};

use super::processes::{
    ChildEvent, ChildSink, SpawnFn, SpawnRequest, kill_group, spawn_child, spawn_error_message,
    speech_child_env,
};
use crate::settings::SettingsStore;
use yarvis_llm::error::LineRedactor;

/// The server script, shipped inside the binary.
pub const TURN_SERVER_SCRIPT: &str = include_str!("../../../assets/voice/turn_server.py");

/// Lines of the server's output kept for the status view.
const LOG_TAIL_LINES: usize = 200;

/// Lines of that log written to the server log beside a failure.
const FAILURE_LOG_LINES: usize = 5;

const READY_PREFIX: &str = "YARVIS_TURN_READY ";

/// How long a start may take before it counts as hung. Generous, because the
/// first start installs the Python packages and downloads the models.
const START_TIMEOUT: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TurnDetectorState {
    Stopped,
    Starting,
    Running,
    Failed,
}

/// What clients see: never the address or token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TurnDetectorStatus {
    pub state: TurnDetectorState,
    pub log: Vec<String>,
    pub error: Option<String>,
}

/// Writes why the server stopped, and its last lines, to the log.
pub type ReportFn = Arc<dyn Fn(&str, &[String]) + Send + Sync>;

/// What the detector needs from the outside world, swapped out by tests.
pub struct TurnDetectorDeps {
    pub spawn: SpawnFn,
    /// Writes the server script and returns its path.
    pub write_script: Arc<dyn Fn() -> io::Result<PathBuf> + Send + Sync>,
    /// The token every websocket connection must present.
    pub new_token: Arc<dyn Fn() -> String + Send + Sync>,
    /// Kills the server's process group.
    pub kill: Arc<dyn Fn(u32) + Send + Sync>,
    pub start_timeout: Duration,
    pub report: ReportFn,
}

pub fn default_deps(settings: &SettingsStore) -> TurnDetectorDeps {
    let dir = settings_dir(settings);
    TurnDetectorDeps {
        spawn: Arc::new(spawn_child),
        write_script: Arc::new(move || write_script(&dir, "turn_server", TURN_SERVER_SCRIPT)),
        new_token: Arc::new(|| {
            rand::random::<[u8; 32]>()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect()
        }),
        kill: Arc::new(kill_group),
        start_timeout: START_TIMEOUT,
        report: Arc::new(|error, lines| tracing::warn!("[voice] {error} {lines:?}")),
    }
}

/// The folder settings.json sits in; voice files are kept beside it.
pub(super) fn settings_dir(settings: &SettingsStore) -> PathBuf {
    settings
        .path()
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default()
}

/// Writes an embedded Python script to `<settings dir>/voice` and returns its
/// path. `name` is its file name without the hash and extension.
///
/// Instances share ~/.yarvis, so the file is named for its contents: two
/// builds never run each other's script. Older builds' files are left in
/// place, since one may still be running. Written to a temp file and renamed,
/// so another instance's uv never reads half of it.
pub(super) fn write_script(settings_dir: &Path, name: &str, source: &str) -> io::Result<PathBuf> {
    let dir = settings_dir.join("voice");
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    let hash = Sha256::digest(source.as_bytes());
    let hex: String = hash.iter().map(|b| format!("{b:02x}")).collect();
    let file = dir.join(format!("{name}.{}.py", &hex[..12]));
    let temp = PathBuf::from(format!("{}.{}.tmp", file.display(), std::process::id()));
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temp)?;
    out.write_all(source.as_bytes())?;
    drop(out);
    std::fs::rename(&temp, &file)?;
    Ok(file)
}

struct Running {
    id: u64,
    pid: Option<u32>,
}

#[derive(Default)]
struct Inner {
    child: Option<Running>,
    /// The last process started. Kept after it exits so its final output is
    /// still logged; output from earlier processes is ignored.
    latest: u64,
    next_id: u64,
    port: Option<u16>,
    token: String,
    log: Vec<String>,
    redactor: LineRedactor,
    error: Option<String>,
}

impl Inner {
    fn is_current(&self, id: u64) -> bool {
        self.child.as_ref().is_some_and(|c| c.id == id)
    }

    fn append(&mut self, line: &str) {
        if line.trim().is_empty() {
            return;
        }
        // Served to clients: a uv error can echo an index URL with its credentials.
        self.log.push(self.redactor.redact(line));
        if self.log.len() > LOG_TAIL_LINES {
            let extra = self.log.len() - LOG_TAIL_LINES;
            self.log.drain(..extra);
        }
    }
}

pub struct TurnDetector {
    inner: Arc<Mutex<Inner>>,
    deps: Arc<TurnDetectorDeps>,
}

impl TurnDetector {
    pub fn new(deps: TurnDetectorDeps) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner::default())),
            deps: Arc::new(deps),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        lock(&self.inner)
    }

    pub fn status(&self) -> TurnDetectorStatus {
        status_of(&self.lock())
    }

    /// Where to connect, token included, or `None` until the server is
    /// listening. Only the server's socket relay reads it.
    pub fn upstream_url(&self) -> Option<String> {
        let inner = self.lock();
        inner.child.as_ref()?;
        let port = inner.port?;
        Some(format!(
            "ws://127.0.0.1:{port}/?token={}",
            encode_uri_component(&inner.token)
        ))
    }

    /// The process to kill when the server exits, if one is running.
    pub fn exit_target(&self) -> Option<u32> {
        self.lock().child.as_ref().and_then(|c| c.pid)
    }

    pub(super) fn kill_at_exit(&self) {
        if let Ok(inner) = self.inner.try_lock()
            && let Some(pid) = inner.child.as_ref().and_then(|c| c.pid)
        {
            (self.deps.kill)(pid);
        }
    }

    /// Starts the server unless it is already starting or running. Answers
    /// at once.
    pub fn start(&self) -> TurnDetectorStatus {
        let (id, token) = {
            let mut inner = self.lock();
            if inner.child.is_some() {
                return status_of(&inner);
            }
            inner.port = None;
            inner.log.clear();
            inner.redactor = LineRedactor::default();
            inner.error = None;
            inner.token = (self.deps.new_token)();
            inner.next_id += 1;
            (inner.next_id, inner.token.clone())
        };

        let path = match (self.deps.write_script)() {
            Ok(path) => path,
            Err(e) => {
                let mut inner = self.lock();
                report(
                    &mut inner,
                    &self.deps,
                    &format!("could not write the turn detector script: {e}"),
                );
                return status_of(&inner);
            }
        };

        // The built environment keeps provider keys and the server's own
        // tokens out of the child; the turn token is the one secret it gets.
        let mut env = speech_child_env();
        env.push(("YARVIS_TURN_TOKEN".into(), token));
        env.push(("HF_HUB_DISABLE_TELEMETRY".into(), "1".into()));
        let request = SpawnRequest {
            program: "uv".into(),
            // No `--quiet`: uv's install output is what the status shows while starting.
            args: vec![
                "run".into(),
                "--script".into(),
                path.to_string_lossy().into_owned(),
            ],
            env,
            cwd: path.parent().map(Path::to_path_buf).unwrap_or_default(),
            keep_stdin: true,
        };

        // Marked running before the spawn, so an event from a child that
        // fails at once is never taken for a stale one's.
        {
            let mut inner = self.lock();
            inner.child = Some(Running { id, pid: None });
            inner.latest = id;
        }
        let sink = self.sink(id);
        match (self.deps.spawn)(request, sink) {
            Ok(pid) => {
                let mut inner = self.lock();
                if let Some(child) = inner.child.as_mut().filter(|c| c.id == id) {
                    child.pid = pid;
                }
            }
            Err(e) => {
                let mut inner = self.lock();
                if inner.is_current(id) {
                    inner.child = None;
                    let message = spawn_error_message(
                        e.kind() == io::ErrorKind::NotFound,
                        &format!("spawn uv: {e}"),
                    );
                    report(&mut inner, &self.deps, &message);
                }
                return status_of(&inner);
            }
        }
        self.arm_start_timer(id);
        self.status()
    }

    fn arm_start_timer(&self, id: u64) {
        let inner = Arc::downgrade(&self.inner);
        let deps = self.deps.clone();
        tokio::spawn(async move {
            tokio::time::sleep(deps.start_timeout).await;
            let Some(inner) = inner.upgrade() else { return };
            let mut inner = lock(&inner);
            if !inner.is_current(id) || inner.port.is_some() {
                return;
            }
            let pid = inner.child.take().and_then(|c| c.pid);
            inner.port = None;
            report(
                &mut inner,
                &deps,
                "the turn detector didn't start in time; see its log",
            );
            if let Some(pid) = pid {
                (deps.kill)(pid);
            }
        });
    }

    fn sink(&self, id: u64) -> ChildSink {
        let inner = Arc::downgrade(&self.inner);
        let deps = self.deps.clone();
        let partial_out = Mutex::new(String::new());
        let partial_err = Mutex::new(String::new());
        Arc::new(move |event| {
            let Some(inner) = inner.upgrade() else { return };
            match event {
                ChildEvent::Stdout(chunk) => {
                    for line in split_lines(&partial_out, &chunk, &['\n']) {
                        let mut inner = lock(&inner);
                        match ready_port(&line) {
                            Some(port) if inner.is_current(id) => inner.port = Some(port),
                            _ if inner.latest == id => inner.append(&line),
                            _ => {}
                        }
                    }
                }
                ChildEvent::Stderr(chunk) => {
                    for line in split_lines(&partial_err, &chunk, &['\n']) {
                        let mut inner = lock(&inner);
                        if inner.latest == id {
                            inner.append(&line);
                        }
                    }
                }
                ChildEvent::Error { not_found, message } => {
                    let mut inner = lock(&inner);
                    if !inner.is_current(id) {
                        return;
                    }
                    inner.child = None;
                    report(&mut inner, &deps, &spawn_error_message(not_found, &message));
                }
                // Close, not Exit: it waits for stdout and stderr to end, so
                // the log written beside the failure has the traceback's last
                // lines.
                ChildEvent::Exit(_) => {}
                ChildEvent::Close(info) => {
                    let mut inner = lock(&inner);
                    if !inner.is_current(id) {
                        return;
                    }
                    inner.child = None;
                    inner.port = None;
                    let message = format!(
                        "the turn detector exited ({}); see its log",
                        info.describe()
                    );
                    report(&mut inner, &deps, &message);
                }
            }
        })
    }
}

fn lock(inner: &Mutex<Inner>) -> std::sync::MutexGuard<'_, Inner> {
    inner.lock().unwrap_or_else(|e| e.into_inner())
}

fn status_of(inner: &Inner) -> TurnDetectorStatus {
    let state = match (&inner.child, inner.port, &inner.error) {
        (Some(_), None, _) => TurnDetectorState::Starting,
        (Some(_), Some(_), _) => TurnDetectorState::Running,
        (None, _, Some(_)) => TurnDetectorState::Failed,
        (None, _, None) => TurnDetectorState::Stopped,
    };
    TurnDetectorStatus {
        state,
        log: inner.log.clone(),
        error: inner.error.clone(),
    }
}

/// Records why the server stopped or couldn't start, in the status and in
/// the server log.
fn report(inner: &mut Inner, deps: &TurnDetectorDeps, error: &str) {
    inner.error = Some(error.to_string());
    let start = inner.log.len().saturating_sub(FAILURE_LOG_LINES);
    (deps.report)(error, &inner.log[start..]);
}

/// Splits a stream into lines at any of `ends`, holding back a line that
/// hasn't ended yet.
pub(super) fn split_lines(partial: &Mutex<String>, chunk: &[u8], ends: &[char]) -> Vec<String> {
    let mut partial = partial.lock().unwrap_or_else(|e| e.into_inner());
    // The held-back text has no line end, so only the chunk is searched.
    let held = partial.len();
    partial.push_str(&String::from_utf8_lossy(chunk));
    let Some(end) = partial[held..].rfind(ends).map(|at| held + at) else {
        return Vec::new();
    };
    let rest = partial.split_off(end + 1);
    let lines = partial
        .trim_end_matches(ends)
        .split(ends)
        .map(str::to_string)
        .collect();
    *partial = rest;
    lines
}

/// The port in a whole `YARVIS_TURN_READY <port>` line.
fn ready_port(line: &str) -> Option<u16> {
    let digits = line.trim().strip_prefix(READY_PREFIX)?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// JavaScript's `encodeURIComponent`.
fn encode_uri_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {

    use super::*;
    use crate::features::voice::processes::ExitInfo;

    #[derive(Clone)]
    struct Spawned {
        program: String,
        args: Vec<String>,
        env: Vec<(String, String)>,
        cwd: PathBuf,
        pid: u32,
        sink: ChildSink,
    }

    impl Spawned {
        fn env(&self, key: &str) -> Option<&str> {
            self.env
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.as_str())
        }
        fn stdout(&self, text: &str) {
            (self.sink)(ChildEvent::Stdout(text.as_bytes().to_vec()));
        }
        fn stderr(&self, text: &str) {
            (self.sink)(ChildEvent::Stderr(text.as_bytes().to_vec()));
        }
        fn close(&self, code: i32) {
            (self.sink)(ChildEvent::Close(ExitInfo::code(code)));
        }
        fn exit(&self, code: i32) {
            (self.sink)(ChildEvent::Exit(ExitInfo::code(code)));
        }
        fn error(&self, not_found: bool, message: &str) {
            (self.sink)(ChildEvent::Error {
                not_found,
                message: message.into(),
            });
        }
    }

    type Shared<T> = Arc<Mutex<Vec<T>>>;

    struct Harness {
        detector: TurnDetector,
        spawned: Shared<Spawned>,
        killed: Shared<u32>,
        warnings: Shared<(String, Vec<String>)>,
    }

    impl Harness {
        fn child(&self, i: usize) -> Spawned {
            self.spawned.lock().unwrap()[i].clone()
        }
        fn spawn_count(&self) -> usize {
            self.spawned.lock().unwrap().len()
        }
    }

    fn harness(customize: impl FnOnce(&mut TurnDetectorDeps)) -> Harness {
        let spawned: Shared<Spawned> = Arc::default();
        let killed: Shared<u32> = Arc::default();
        let warnings: Shared<(String, Vec<String>)> = Arc::default();
        let next_pid = Arc::new(Mutex::new(100u32));
        let mut deps = TurnDetectorDeps {
            spawn: {
                let spawned = spawned.clone();
                Arc::new(move |request: SpawnRequest, sink| {
                    let mut pid = next_pid.lock().unwrap();
                    *pid += 1;
                    spawned.lock().unwrap().push(Spawned {
                        program: request.program,
                        args: request.args,
                        env: request.env,
                        cwd: request.cwd,
                        pid: *pid,
                        sink,
                    });
                    Ok(Some(*pid))
                })
            },
            write_script: Arc::new(|| Ok(PathBuf::from("/tmp/turn_server.py"))),
            new_token: Arc::new(|| "tok en".into()),
            kill: {
                let killed = killed.clone();
                Arc::new(move |pid| killed.lock().unwrap().push(pid))
            },
            start_timeout: Duration::from_secs(60),
            report: {
                let warnings = warnings.clone();
                Arc::new(move |error: &str, lines: &[String]| {
                    warnings
                        .lock()
                        .unwrap()
                        .push((error.to_string(), lines.to_vec()))
                })
            },
        };
        customize(&mut deps);
        Harness {
            detector: TurnDetector::new(deps),
            spawned,
            killed,
            warnings,
        }
    }

    fn detector() -> Harness {
        harness(|_| {})
    }

    #[tokio::test]
    async fn runs_the_embedded_script_with_uv_and_hands_the_server_its_token_and_nothing_else_secret()
     {
        let h = detector();
        assert_eq!(h.detector.start().state, TurnDetectorState::Starting);
        let child = h.child(0);
        assert_eq!(child.program, "uv");
        assert_eq!(child.args, ["run", "--script", "/tmp/turn_server.py"]);
        assert_eq!(child.cwd, Path::new("/tmp"));
        assert_eq!(child.env("YARVIS_TURN_TOKEN"), Some("tok en"));
        assert_eq!(child.env("HF_HUB_DISABLE_TELEMETRY"), Some("1"));
        // Built, not inherited: only the allowlist, the speech children's
        // cache and network settings, and the two above.
        let allowed = [
            "PATH",
            "HOME",
            "USER",
            "LOGNAME",
            "SHELL",
            "LANG",
            "LC_ALL",
            "TERM",
            "TZ",
            "TMPDIR",
            "HF_HOME",
            "HF_HUB_CACHE",
            "XDG_CACHE_HOME",
            "HF_ENDPOINT",
            "UV_INDEX_URL",
            "UV_DEFAULT_INDEX",
            "UV_INDEX",
            "UV_EXTRA_INDEX_URL",
            "UV_NATIVE_TLS",
            "SSL_CERT_FILE",
            "SSL_CERT_DIR",
            "HTTPS_PROXY",
            "https_proxy",
            "HTTP_PROXY",
            "http_proxy",
            "NO_PROXY",
            "no_proxy",
            "YARVIS_TURN_TOKEN",
            "HF_HUB_DISABLE_TELEMETRY",
        ];
        for (key, _) in &child.env {
            assert!(allowed.contains(&key.as_str()), "{key} reached the child");
        }
    }

    #[tokio::test]
    async fn reports_the_websocket_url_once_the_server_says_it_is_listening() {
        let h = detector();
        h.detector.start();
        h.child(0).stdout("Installed 22 packages\nYARVIS_TURN_");
        assert_eq!(h.detector.status().state, TurnDetectorState::Starting);
        // The ready line can arrive split across chunks.
        h.child(0).stdout("READY 5123\n");

        let status = h.detector.status();
        assert_eq!(status.state, TurnDetectorState::Running);
        assert_eq!(
            h.detector.upstream_url().as_deref(),
            Some("ws://127.0.0.1:5123/?token=tok%20en")
        );
        let json = serde_json::to_value(&status).unwrap();
        assert!(json.get("url").is_none());
        assert_eq!(status.log, ["Installed 22 packages"]);
    }

    #[tokio::test]
    async fn starts_one_server_however_many_chats_ask() {
        let h = detector();
        h.detector.start();
        h.detector.start();
        assert_eq!(h.spawn_count(), 1);
    }

    #[tokio::test]
    async fn reports_a_server_that_exits_and_starts_a_fresh_one_on_the_next_request() {
        let h = detector();
        h.detector.start();
        h.child(0).close(1);

        let failed = h.detector.status();
        assert_eq!(failed.state, TurnDetectorState::Failed);
        assert!(failed.error.unwrap().contains("exited (code 1)"));
        assert_eq!(h.detector.upstream_url(), None);

        h.detector.start();
        assert_eq!(h.spawn_count(), 2);
    }

    #[tokio::test]
    async fn says_how_to_install_uv_when_it_is_missing() {
        let h = detector();
        h.detector.start();
        h.child(0).error(true, "spawn uv ENOENT");
        assert!(
            h.detector
                .status()
                .error
                .unwrap()
                .contains("brew install uv")
        );
    }

    #[tokio::test]
    async fn says_how_to_install_uv_when_the_spawn_itself_fails() {
        let h = harness(|deps| {
            deps.spawn = Arc::new(|_, _| Err(io::Error::from(io::ErrorKind::NotFound)));
        });
        let status = h.detector.start();
        assert_eq!(status.state, TurnDetectorState::Failed);
        assert!(status.error.unwrap().contains("brew install uv"));
    }

    #[tokio::test]
    async fn passes_on_any_other_spawn_error_as_it_is() {
        let h = detector();
        h.detector.start();
        h.child(0).error(false, "spawn uv EACCES");
        assert_eq!(
            h.detector.status().error.as_deref(),
            Some("spawn uv EACCES")
        );
    }

    #[tokio::test]
    async fn ignores_an_error_from_a_replaced_server() {
        let h = detector();
        h.detector.start();
        h.child(0).close(1);
        h.detector.start();

        h.child(0).error(false, "late failure");
        assert_eq!(h.detector.status().state, TurnDetectorState::Starting);
        assert_eq!(h.detector.status().error, None);
    }

    #[tokio::test]
    async fn writes_why_the_server_stopped_to_the_log_with_its_last_lines() {
        let h = detector();
        h.detector.start();
        for i in 1..=7 {
            h.child(0).stderr(&format!("line {i}\n"));
        }
        h.child(0).close(1);

        assert_eq!(
            *h.warnings.lock().unwrap(),
            [(
                "the turn detector exited (code 1); see its log".to_string(),
                ["line 3", "line 4", "line 5", "line 6", "line 7"]
                    .map(String::from)
                    .to_vec()
            )]
        );
    }

    #[tokio::test]
    async fn waits_for_the_servers_output_to_end_before_writing_why_it_stopped() {
        let h = detector();
        h.detector.start();
        h.child(0).exit(1);
        h.child(0).stderr("RuntimeError: model load failed\n");
        h.child(0).close(1);

        assert_eq!(
            *h.warnings.lock().unwrap(),
            [(
                "the turn detector exited (code 1); see its log".to_string(),
                vec!["RuntimeError: model load failed".to_string()]
            )]
        );
    }

    #[tokio::test]
    async fn only_takes_a_whole_line_as_the_ready_signal() {
        let h = detector();
        h.detector.start();
        h.child(0)
            .stdout("echo YARVIS_TURN_READY 1\nYARVIS_TURN_READY 2 done\n");
        assert_eq!(h.detector.status().state, TurnDetectorState::Starting);
        assert_eq!(
            h.detector.status().log,
            ["echo YARVIS_TURN_READY 1", "YARVIS_TURN_READY 2 done"]
        );
    }

    // The exit hook kills `exit_target` when the server exits.

    #[tokio::test]
    async fn kills_a_running_server_however_often_it_restarts() {
        let h = detector();
        h.detector.start();
        h.child(0).close(1);
        h.detector.start();
        let second = h.child(1).pid;
        h.detector.kill_at_exit();
        assert_eq!(*h.killed.lock().unwrap(), [second]);
    }

    #[tokio::test]
    async fn kills_nothing_once_the_server_has_stopped() {
        let h = detector();
        h.detector.start();
        h.child(0).close(0);
        h.detector.kill_at_exit();
        assert!(h.killed.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn uses_a_new_token_for_each_server() {
        let n = Arc::new(Mutex::new(0));
        let h = harness(|deps| {
            deps.new_token = Arc::new(move || {
                let mut n = n.lock().unwrap();
                *n += 1;
                format!("token-{n}")
            });
        });
        h.detector.start();
        h.child(0).close(1);
        h.detector.start();
        let tokens: Vec<_> = h
            .spawned
            .lock()
            .unwrap()
            .iter()
            .map(|s| s.env("YARVIS_TURN_TOKEN").unwrap().to_string())
            .collect();
        assert_eq!(tokens, ["token-1", "token-2"]);
    }

    #[tokio::test]
    async fn ignores_a_replaced_servers_exit_and_ready_line() {
        let h = detector();
        h.detector.start();
        h.child(0).close(1);
        h.detector.start();

        h.child(0).close(0);
        h.child(0).stdout("YARVIS_TURN_READY 9999\n");
        assert_eq!(h.detector.status().state, TurnDetectorState::Starting);
    }

    #[tokio::test]
    async fn reports_a_script_it_couldnt_write_without_starting_anything() {
        let h = harness(|deps| {
            deps.write_script = Arc::new(|| Err(io::Error::other("read-only file system")));
        });
        let status = h.detector.start();
        assert_eq!(status.state, TurnDetectorState::Failed);
        assert!(status.error.unwrap().contains("read-only file system"));
        assert_eq!(h.spawn_count(), 0);
    }

    #[tokio::test]
    async fn keeps_stderr_lines_whole_when_they_arrive_in_pieces() {
        let h = detector();
        h.detector.start();
        h.child(0).stderr("Traceback (most re");
        h.child(0).stderr("cent call last):\n");
        assert_eq!(
            h.detector.status().log,
            ["Traceback (most recent call last):"]
        );
    }

    #[tokio::test]
    async fn keeps_a_private_key_out_of_the_log_and_forgets_it_on_restart() {
        let h = detector();
        h.detector.start();
        h.child(0)
            .stderr("-----BEGIN PRIVATE KEY-----\nMIIEvQIBADAN\n");
        assert_eq!(
            h.detector.status().log,
            ["[redacted-token]", "[redacted-token]"]
        );
        h.child(0).close(1);

        h.detector.start();
        h.child(1).stderr("ready\n");
        assert_eq!(h.detector.status().log, ["ready"]);
    }

    #[tokio::test]
    async fn keeps_the_last_200_lines_and_skips_blank_ones() {
        let h = detector();
        h.detector.start();
        h.child(0).stderr("\n  \n");
        assert!(h.detector.status().log.is_empty());

        for i in 1..=250 {
            h.child(0).stderr(&format!("line {i}\n"));
        }
        let log = h.detector.status().log;
        assert_eq!(log.len(), 200);
        assert_eq!(log[0], "line 51");
        assert_eq!(log[199], "line 250");
    }

    #[tokio::test]
    async fn keeps_an_exited_servers_last_lines_but_not_a_replaced_ones() {
        let h = detector();
        h.detector.start();
        h.child(0).close(1);
        h.child(0).stderr("ModuleNotFoundError: onnxruntime\n");
        assert_eq!(
            h.detector.status().log,
            ["ModuleNotFoundError: onnxruntime"]
        );

        h.detector.start();
        h.child(0).stderr("late line\n");
        h.child(0).stdout("late stdout\n");
        h.child(1).stderr("Downloading model\n");
        assert_eq!(h.detector.status().log, ["Downloading model"]);
    }

    #[tokio::test]
    async fn kills_a_start_that_never_becomes_ready_and_lets_the_next_request_retry() {
        let h = harness(|deps| deps.start_timeout = Duration::from_millis(20));
        h.detector.start();
        for _ in 0..200 {
            if h.detector.status().state == TurnDetectorState::Failed {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let status = h.detector.status();
        assert_eq!(status.state, TurnDetectorState::Failed);
        assert!(status.error.unwrap().contains("didn't start in time"));
        let first = h.child(0).pid;
        assert_eq!(*h.killed.lock().unwrap(), [first]);

        h.detector.start();
        assert_eq!(h.spawn_count(), 2);
    }

    // write_script

    #[test]
    fn names_the_file_for_its_contents_so_builds_never_share_one() {
        let dir = tempfile::tempdir().unwrap();
        let one = write_script(dir.path(), "turn_server", "print('one')\n").unwrap();
        let two = write_script(dir.path(), "turn_server", "print('two')\n").unwrap();

        let name = one.file_name().unwrap().to_string_lossy().into_owned();
        let hash = name
            .strip_prefix("turn_server.")
            .and_then(|n| n.strip_suffix(".py"))
            .unwrap();
        assert_eq!(hash.len(), 12);
        assert!(hash.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_ne!(two, one);
        assert_eq!(
            write_script(dir.path(), "turn_server", "print('one')\n").unwrap(),
            one
        );
        assert_eq!(std::fs::read_to_string(&one).unwrap(), "print('one')\n");
    }

    #[test]
    fn keeps_the_script_private_to_the_user_even_in_a_folder_made_too_open() {
        let root = tempfile::tempdir().unwrap();
        let file = write_script(root.path(), "turn_server", "print('mode')\n").unwrap();
        let dir = file.parent().unwrap();
        assert_eq!(dir.file_name().unwrap(), "voice");
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755)).unwrap();

        let file = write_script(root.path(), "turn_server", "print('mode')\n").unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(dir), 0o700);
        assert_eq!(mode(&file), 0o600);
    }

    // the embedded server script

    /// uv reads the `# /// script` block as TOML; a stray line there stops the
    /// detector before it starts.
    #[test]
    fn has_script_metadata_uv_can_parse_with_no_upload_date_cutoff() {
        let block: String = TURN_SERVER_SCRIPT
            .lines()
            .skip_while(|line| *line != "# /// script")
            .skip(1)
            .take_while(|line| *line != "# ///")
            .map(|line| {
                line.strip_prefix("# ")
                    .unwrap_or(line.trim_start_matches('#'))
            })
            .collect::<Vec<_>>()
            .join("\n");
        let metadata: toml::Table = toml::from_str(&block).expect("script metadata is TOML");
        assert!(
            metadata["dependencies"]
                .as_array()
                .is_some_and(|d| !d.is_empty())
        );
        // A mirror that serves no upload dates would have every file dropped.
        let uv = metadata.get("tool").and_then(|tool| tool.get("uv"));
        assert!(uv.and_then(|uv| uv.get("exclude-newer")).is_none());
    }

    #[test]
    fn is_the_turn_server_pinned_to_fixed_model_revisions() {
        assert!(TURN_SERVER_SCRIPT.contains("YARVIS_TURN_READY"));
        for name in ["SILERO_REVISION", "SMART_TURN_REVISION"] {
            let prefix = format!("{name} = \"");
            let start = TURN_SERVER_SCRIPT.find(&prefix).expect(name) + prefix.len();
            let rest = &TURN_SERVER_SCRIPT[start..];
            let end = rest.find('"').unwrap();
            assert_eq!(end, 40, "{name}");
            assert!(rest[..end].bytes().all(|b| b.is_ascii_hexdigit()));
        }
    }
}
