//! The voice child processes: the local mlx-audio speech server and the turn
//! detector. One of each per settings file, shared by every request.
//!
//! A child reports what it does through a [`ChildSink`], called once per
//! output chunk, on exit, and once its output has ended. Tests hand the
//! managers a fake spawn that keeps the sink and calls it themselves.

use std::collections::HashMap;
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex, Once};

use tokio::io::{AsyncRead, AsyncReadExt};

use super::server::LocalSpeechServer;
use super::turn_detector::TurnDetector;
use crate::AppState;

/// How a child ended: an exit code, or the signal that killed it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExitInfo {
    pub code: Option<i32>,
    pub signal: Option<i32>,
}

impl ExitInfo {
    pub fn code(code: i32) -> Self {
        Self {
            code: Some(code),
            signal: None,
        }
    }

    /// `SIGTERM`, or `code 1`, as the status line shows it.
    pub fn describe(&self) -> String {
        match (self.signal, self.code) {
            (Some(signal), _) => signal_name(signal),
            (None, Some(code)) => format!("code {code}"),
            (None, None) => "code null".into(),
        }
    }
}

fn signal_name(signal: i32) -> String {
    match signal {
        libc::SIGTERM => "SIGTERM".into(),
        libc::SIGKILL => "SIGKILL".into(),
        libc::SIGINT => "SIGINT".into(),
        libc::SIGHUP => "SIGHUP".into(),
        libc::SIGABRT => "SIGABRT".into(),
        libc::SIGSEGV => "SIGSEGV".into(),
        other => format!("signal {other}"),
    }
}

#[derive(Debug, Clone)]
pub enum ChildEvent {
    Stdout(Vec<u8>),
    Stderr(Vec<u8>),
    /// The process ended. Its output may still be arriving.
    Exit(ExitInfo),
    /// The process ended and its stdout and stderr are closed.
    Close(ExitInfo),
    /// The child failed after it was spawned.
    Error {
        not_found: bool,
        message: String,
    },
}

pub type ChildSink = Arc<dyn Fn(ChildEvent) + Send + Sync>;

pub struct SpawnRequest {
    pub program: String,
    pub args: Vec<String>,
    /// The child's whole environment; nothing is inherited.
    pub env: Vec<(String, String)>,
    /// Where the child runs. Never the server's own working directory, which
    /// can be deleted under it, and `uv` refuses to start in a missing one.
    pub cwd: PathBuf,
    /// Keeps a pipe to the child's stdin open until it exits, so the child
    /// can treat its closing as the signal to stop.
    pub keep_stdin: bool,
}

/// Starts a child and answers its pid, or the error spawning it.
pub type SpawnFn = Arc<dyn Fn(SpawnRequest, ChildSink) -> io::Result<Option<u32>> + Send + Sync>;

/// The message a spawn error shows: uv missing gets the install command.
pub fn spawn_error_message(not_found: bool, message: &str) -> String {
    if not_found {
        "uv is not installed. Install it with `brew install uv`.".into()
    } else {
        message.to_string()
    }
}

/// Spawns `request` in its own process group, so stopping it reaches the
/// Python process `uv` starts.
pub fn spawn_child(request: SpawnRequest, sink: ChildSink) -> io::Result<Option<u32>> {
    // A missing folder fails the spawn with NotFound, which callers read as
    // uv not being installed.
    if !request.cwd.is_dir() {
        return Err(io::Error::other(format!(
            "the folder {} does not exist",
            request.cwd.display()
        )));
    }
    let mut command = tokio::process::Command::new(&request.program);
    command
        .args(&request.args)
        .env_clear()
        .envs(request.env)
        .current_dir(&request.cwd)
        .process_group(0)
        .stdin(if request.keep_stdin {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn()?;
    let pid = child.id();
    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    tokio::spawn(async move {
        let out = forward(stdout, sink.clone(), ChildEvent::Stdout);
        let err = forward(stderr, sink.clone(), ChildEvent::Stderr);
        let wait = async {
            let status = child.wait().await;
            // Held until the child exits: the turn detector stops when it closes.
            drop(stdin);
            match status {
                Ok(status) => {
                    let info = ExitInfo {
                        code: status.code(),
                        signal: status.signal(),
                    };
                    sink(ChildEvent::Exit(info));
                    info
                }
                Err(e) => {
                    sink(ChildEvent::Error {
                        not_found: false,
                        message: e.to_string(),
                    });
                    ExitInfo {
                        code: None,
                        signal: None,
                    }
                }
            }
        };
        let (_, _, info) = tokio::join!(out, err, wait);
        sink(ChildEvent::Close(info));
    });
    Ok(pid)
}

async fn forward<R: AsyncRead + Unpin>(
    stream: Option<R>,
    sink: ChildSink,
    event: fn(Vec<u8>) -> ChildEvent,
) {
    let Some(mut stream) = stream else { return };
    let mut buffer = vec![0u8; 8192];
    loop {
        match stream.read(&mut buffer).await {
            Ok(0) | Err(_) => return,
            Ok(n) => sink(event(buffer[..n].to_vec())),
        }
    }
}

/// Sends SIGTERM to a process group. A group already gone is fine.
pub fn kill_group(pid: u32) {
    let Ok(pid) = i32::try_from(pid) else { return };
    if pid <= 0 {
        return;
    }
    // SAFETY: kill(2) with a negative pid signals that process group.
    unsafe {
        libc::kill(-pid, libc::SIGTERM);
    }
}

/// The environment a speech child gets: the headless-run allowlist plus the
/// Hugging Face cache variables, so downloads land where the user keeps them.
/// Never the server's own environment, which holds provider keys and tokens
/// for its API.
pub fn speech_child_env() -> Vec<(String, String)> {
    let mut env = yarvis_agent_cli::claude_cli::claude_child_env();
    for key in ["HF_HOME", "HF_HUB_CACHE", "XDG_CACHE_HOME"] {
        if let Ok(value) = std::env::var(key) {
            env.push((key.to_string(), value));
        }
    }
    env
}

/// The speech server and turn detector one settings file's app shares.
pub struct VoiceProcesses {
    pub speech_server: LocalSpeechServer,
    pub turn_detector: TurnDetector,
}

/// Keyed by the settings file, so each test's app gets its own processes and
/// the real app has one pair.
static REGISTRY: Mutex<Option<HashMap<PathBuf, Arc<VoiceProcesses>>>> = Mutex::new(None);
static EXIT_HOOK: Once = Once::new();

/// This app's voice processes, made on first use.
pub fn processes(state: &AppState) -> Arc<VoiceProcesses> {
    let key = state.settings.path().to_path_buf();
    let mut registry = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let map = registry.get_or_insert_with(HashMap::new);
    if let Some(found) = map.get(&key) {
        return found.clone();
    }
    let made = Arc::new(VoiceProcesses {
        speech_server: LocalSpeechServer::new(
            state.settings.clone(),
            super::server::default_deps(&state.settings, &state.instance.name),
        ),
        turn_detector: TurnDetector::new(super::turn_detector::default_deps(&state.settings)),
    });
    map.insert(key, made.clone());
    install_exit_hook();
    made
}

/// Replaces this app's voice processes, for a test that fakes the children.
pub fn install(state: &AppState, processes: VoiceProcesses) -> Arc<VoiceProcesses> {
    let key = state.settings.path().to_path_buf();
    let processes = Arc::new(processes);
    let mut registry = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    registry
        .get_or_insert_with(HashMap::new)
        .insert(key, processes.clone());
    install_exit_hook();
    processes
}

/// Where the turn detector listens, token included, or `None` until it is
/// listening. Only the server's socket relay reads it, so the token never
/// reaches a client.
pub fn turn_detector_upstream(state: &AppState) -> Option<String> {
    processes(state).turn_detector.upstream_url()
}

extern "C" fn kill_children_at_exit() {
    // try_lock: a panic mid-update must not hang the exit.
    let Ok(registry) = REGISTRY.try_lock() else {
        return;
    };
    for processes in registry.iter().flat_map(|map| map.values()) {
        processes.turn_detector.kill_at_exit();
        processes.speech_server.kill_at_exit();
    }
}

/// A server this app owns must not outlive it, or the port stays taken with
/// nobody able to stop it.
fn install_exit_hook() {
    EXIT_HOOK.call_once(|| {
        // SAFETY: registers a plain function with no captured state.
        unsafe {
            libc::atexit(kill_children_at_exit);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn runs_the_child_in_the_requested_folder() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().canonicalize().unwrap();
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        let done_tx = Mutex::new(Some(done_tx));
        let output = Arc::new(Mutex::new(Vec::new()));
        let sink: ChildSink = {
            let output = output.clone();
            Arc::new(move |event| match event {
                ChildEvent::Stdout(bytes) => output.lock().unwrap().extend(bytes),
                ChildEvent::Close(_) => {
                    if let Some(tx) = done_tx.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                }
                _ => {}
            })
        };
        let request = SpawnRequest {
            program: "/bin/pwd".into(),
            args: vec!["-P".into()],
            env: Vec::new(),
            cwd: cwd.clone(),
            keep_stdin: false,
        };
        spawn_child(request, sink).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(10), done_rx)
            .await
            .expect("the child exits")
            .unwrap();
        let printed = String::from_utf8(output.lock().unwrap().clone()).unwrap();
        assert_eq!(printed.trim(), cwd.to_string_lossy());
    }

    #[test]
    fn reports_a_missing_folder_as_its_own_error_not_as_uv_missing() {
        let dir = tempfile::tempdir().unwrap();
        let request = SpawnRequest {
            program: "/bin/pwd".into(),
            args: Vec::new(),
            env: Vec::new(),
            cwd: dir.path().join("gone"),
            keep_stdin: false,
        };
        let error = spawn_child(request, Arc::new(|_| {})).unwrap_err();
        assert_ne!(error.kind(), io::ErrorKind::NotFound);
        assert!(error.to_string().contains("does not exist"));
    }
}
