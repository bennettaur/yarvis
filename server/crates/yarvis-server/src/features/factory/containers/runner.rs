//! Every program the container runtime support starts goes through
//! [`ContainerRunner`], so tests can answer for a `container` CLI that isn't
//! installed. Arguments are always argv: nothing here builds a shell string.

use std::collections::VecDeque;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

/// The programs the runtime support may start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Program {
    /// Apple's `container` CLI.
    Container,
    /// `sw_vers`, for the macOS version.
    SwVers,
    /// `uname`, for the CPU architecture.
    Uname,
    /// Claude Code, for its version. The program comes from the `agentCommand`
    /// setting, as for the app's other Claude Code runs.
    Claude(String),
}

impl Program {
    fn executable(&self) -> &str {
        match self {
            Self::Container => "container",
            Self::SwVers => "sw_vers",
            Self::Uname => "uname",
            Self::Claude(program) => program,
        }
    }
}

/// One invocation.
#[derive(Debug, Clone)]
pub struct Invocation {
    pub program: Program,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub timeout: Duration,
}

/// What a finished program printed. `success` is false for a non-zero exit.
#[derive(Debug, Clone, Default)]
pub struct Output {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

pub type RunFuture<'a> = Pin<Box<dyn Future<Output = Result<Output, String>> + Send + 'a>>;

/// Starts a program and waits for it. `Err` means it couldn't run or timed
/// out; a program that ran and failed is `Ok` with `success` false.
pub trait ContainerRunner: Send + Sync {
    fn run(&self, invocation: Invocation) -> RunFuture<'_>;
}

/// The most of each stream a run keeps: its end, where an error is.
pub const CAPTURE_TAIL_BYTES: usize = 64 * 1024;

/// The only variables a program gets: `container` keeps its state under
/// `HOME`, and none of them needs the server's own environment, which can
/// hold provider keys and the database URL.
pub(crate) const PASSED_ENV: [&str; 3] = ["PATH", "HOME", "TMPDIR"];

/// Runs the real programs.
pub struct SystemRunner;

/// Reads a stream to its end, keeping only its last [`CAPTURE_TAIL_BYTES`],
/// so a build that prints for an hour holds no more than that.
async fn read_tail(stream: Option<impl AsyncRead + Unpin>) -> String {
    let Some(mut stream) = stream else {
        return String::new();
    };
    let mut tail: VecDeque<u8> = VecDeque::with_capacity(CAPTURE_TAIL_BYTES);
    let mut chunk = [0u8; 8192];
    loop {
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                tail.extend(&chunk[..n]);
                let over = tail.len().saturating_sub(CAPTURE_TAIL_BYTES);
                tail.drain(..over);
            }
        }
    }
    String::from_utf8_lossy(tail.make_contiguous()).into_owned()
}

/// Kills the program and everything it started. On container 1.7.1, killing
/// the `container build` CLI also stops the build in its builder VM.
pub(super) fn kill_group(pid: Option<u32>) {
    let Some(pgid) = pid.and_then(|pid| i32::try_from(pid).ok()) else {
        return;
    };
    // SAFETY: killpg(2) with a plain group id and signal; a group that is
    // already gone is an ESRCH we ignore.
    unsafe {
        libc::killpg(pgid, libc::SIGKILL);
    }
}

impl ContainerRunner for SystemRunner {
    fn run(&self, invocation: Invocation) -> RunFuture<'_> {
        Box::pin(async move {
            let name = invocation.program.executable().to_string();
            let mut command = Command::new(&name);
            command
                .args(&invocation.args)
                .env_clear()
                .envs(
                    PASSED_ENV
                        .iter()
                        .filter_map(|key| std::env::var_os(key).map(|value| (key, value))),
                )
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .process_group(0)
                .kill_on_drop(true);
            if let Some(cwd) = &invocation.cwd {
                command.current_dir(cwd);
            }
            let mut child = command.spawn().map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => format!("`{name}` isn't installed"),
                _ => format!("couldn't run `{name}`: {e}"),
            })?;
            let pid = child.id();
            let stdout = tokio::spawn(read_tail(child.stdout.take()));
            let stderr = tokio::spawn(read_tail(child.stderr.take()));
            let status = match tokio::time::timeout(invocation.timeout, child.wait()).await {
                Ok(status) => status.map_err(|e| format!("couldn't wait for `{name}`: {e}"))?,
                Err(_) => {
                    kill_group(pid);
                    let _ = child.wait().await;
                    return Err(format!("`{name}` didn't finish in time and was stopped"));
                }
            };
            Ok(Output {
                success: status.success(),
                stdout: stdout.await.unwrap_or_default(),
                stderr: stderr.await.unwrap_or_default(),
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_stream_keeps_only_its_end() {
        let text = format!("{}tail", "x".repeat(CAPTURE_TAIL_BYTES * 2));
        let tail = read_tail(Some(text.as_bytes())).await;
        assert_eq!(tail.len(), CAPTURE_TAIL_BYTES);
        assert!(tail.ends_with("tail"));
    }

    #[tokio::test]
    async fn a_program_gets_only_path_home_and_tmpdir() {
        let out = SystemRunner
            .run(Invocation {
                program: Program::Claude("/usr/bin/env".into()),
                args: Vec::new(),
                cwd: None,
                timeout: Duration::from_secs(10),
            })
            .await
            .unwrap();
        let names: Vec<&str> = out
            .stdout
            .lines()
            .filter_map(|line| line.split_once('=').map(|(name, _)| name))
            .collect();
        assert!(
            names.iter().all(|name| PASSED_ENV.contains(name)),
            "{names:?}"
        );
    }

    #[tokio::test]
    async fn a_program_past_its_timeout_is_stopped_with_what_it_started() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("child-ran");
        // The background child would write the marker after the timeout if
        // only the shell were killed.
        let script = format!("(sleep 2; touch '{}') & sleep 30", marker.display());
        let started = std::time::Instant::now();
        let err = SystemRunner
            .run(Invocation {
                program: Program::Claude("/bin/sh".into()),
                args: vec!["-c".into(), script],
                cwd: None,
                timeout: Duration::from_millis(300),
            })
            .await
            .unwrap_err();
        assert!(err.contains("didn't finish in time"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(10));
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert!(!marker.exists(), "the background child outlived the kill");
    }
}
