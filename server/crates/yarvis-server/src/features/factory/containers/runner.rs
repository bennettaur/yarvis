//! Every program the container runtime support starts goes through
//! [`ContainerRunner`], so tests can answer for a `container` CLI that isn't
//! installed. Arguments are always argv: nothing here builds a shell string.

use std::collections::VecDeque;
use std::future::Future;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use yarvis_llm::error::{KEY_LEAD_BYTES, tail_for_redaction};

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
    /// The name to show in messages.
    fn name(&self) -> &str {
        match self {
            Self::Container => "container",
            Self::SwVers => "sw_vers",
            Self::Uname => "uname",
            Self::Claude(program) => program,
        }
    }

    /// What to start. `container` is always the file found first.
    fn executable(&self) -> PathBuf {
        match self {
            Self::Container => container_program().unwrap_or_else(|| PathBuf::from("container")),
            other => PathBuf::from(other.name()),
        }
    }
}

static CONTAINER_PROGRAM: OnceLock<PathBuf> = OnceLock::new();

/// The `container` CLI's absolute path, found on the server's `PATH` the
/// first time and then kept, so a file put earlier on `PATH` later can't
/// stand in for it. `None` (not installed yet) is looked up again next time.
pub fn container_program() -> Option<PathBuf> {
    if let Some(found) = CONTAINER_PROGRAM.get() {
        return Some(found.clone());
    }
    let found = std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("container"))
        .find(|path| {
            std::fs::metadata(path)
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        })?;
    Some(CONTAINER_PROGRAM.get_or_init(|| found).clone())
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

/// Files a [`ContainerRunner::run_piped`] program reads and writes in place
/// of its standard streams, for bundles and archives too big or too binary
/// for [`Output`].
#[derive(Debug, Clone, Default)]
pub struct Pipes {
    /// Fed to the program's stdin.
    pub stdin: Option<PathBuf>,
    /// Gets the program's stdout.
    pub stdout: Option<OutputFile>,
}

/// A file a program's stdout goes to. It must not exist yet, and the
/// program is stopped once it writes more than `max_bytes`.
#[derive(Debug, Clone)]
pub struct OutputFile {
    pub path: PathBuf,
    pub max_bytes: u64,
}

/// Starts a program and waits for it. `Err` means it couldn't run or timed
/// out; a program that ran and failed is `Ok` with `success` false.
pub trait ContainerRunner: Send + Sync {
    fn run(&self, invocation: Invocation) -> RunFuture<'_>;

    /// [`ContainerRunner::run`] with stdin from a file and stdout to one.
    /// The returned `stdout` is empty when it went to a file.
    fn run_piped(&self, invocation: Invocation, pipes: Pipes) -> RunFuture<'_> {
        let _ = (invocation, pipes);
        Box::pin(async { Err("this runner can't pipe files".to_string()) })
    }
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
/// so a build that prints for an hour doesn't fill memory. What comes just
/// before them is read too, to tell whether they start inside a private key.
async fn read_tail(stream: Option<impl AsyncRead + Unpin>) -> String {
    const HELD_BYTES: usize = CAPTURE_TAIL_BYTES + KEY_LEAD_BYTES;
    let Some(mut stream) = stream else {
        return String::new();
    };
    let mut held: VecDeque<u8> = VecDeque::with_capacity(HELD_BYTES);
    let mut chunk = [0u8; 8192];
    loop {
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                held.extend(&chunk[..n]);
                let over = held.len().saturating_sub(HELD_BYTES);
                held.drain(..over);
            }
        }
    }
    tail_for_redaction(
        &String::from_utf8_lossy(held.make_contiguous()),
        CAPTURE_TAIL_BYTES,
    )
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

/// Copies `stream` into a new file at `path`, failing once more than `limit`
/// bytes came. The file is created here, never opened through a link.
async fn write_capped(
    stream: Option<impl AsyncRead + Unpin>,
    path: PathBuf,
    limit: u64,
) -> Result<(), String> {
    let Some(mut stream) = stream else {
        return Ok(());
    };
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
        .await
        .map_err(|e| format!("couldn't create {}: {e}", path.display()))?;
    let mut written = 0u64;
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let n = stream
            .read(&mut chunk)
            .await
            .map_err(|e| format!("couldn't read the program's output: {e}"))?;
        if n == 0 {
            break;
        }
        written += n as u64;
        if written > limit {
            return Err(format!("the program wrote more than {limit} bytes"));
        }
        file.write_all(&chunk[..n])
            .await
            .map_err(|e| format!("couldn't write {}: {e}", path.display()))?;
    }
    file.flush()
        .await
        .map_err(|e| format!("couldn't write {}: {e}", path.display()))
}

impl SystemRunner {
    async fn run_with_pipes(invocation: Invocation, pipes: Pipes) -> Result<Output, String> {
        let name = invocation.program.name().to_string();
        let mut command = Command::new(invocation.program.executable());
        let stdin = match &pipes.stdin {
            Some(path) => Stdio::from(
                std::fs::OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW)
                    .open(path)
                    .map_err(|e| format!("couldn't open {}: {e}", path.display()))?,
            ),
            None => Stdio::null(),
        };
        command
            .args(&invocation.args)
            .env_clear()
            .envs(
                PASSED_ENV
                    .iter()
                    .filter_map(|key| std::env::var_os(key).map(|value| (key, value))),
            )
            .stdin(stdin)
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
        let stdout = match pipes.stdout {
            Some(OutputFile { path, max_bytes }) => tokio::spawn({
                let stream = child.stdout.take();
                async move {
                    write_capped(stream, path, max_bytes)
                        .await
                        .map(|()| String::new())
                }
            }),
            None => tokio::spawn({
                let stream = child.stdout.take();
                async move { Ok(read_tail(stream).await) }
            }),
        };
        let stderr = tokio::spawn(read_tail(child.stderr.take()));
        let readers = [stdout.abort_handle(), stderr.abort_handle()];
        let waited = async {
            let stdout = stdout
                .await
                .map_err(|e| format!("couldn't read `{name}`'s output: {e}"))
                .and_then(|copied| copied);
            // A copy that passed its limit stops the program at once, rather
            // than at the timeout.
            if stdout.is_err() {
                kill_group(pid);
            }
            (child.wait().await, stdout, stderr.await.unwrap_or_default())
        };
        match tokio::time::timeout(invocation.timeout, waited).await {
            Ok((status, stdout, stderr)) => Ok(Output {
                success: status
                    .map_err(|e| format!("couldn't wait for `{name}`: {e}"))?
                    .success(),
                stdout: stdout?,
                stderr,
            }),
            Err(_) => {
                // Stopped means gone: nothing is left running or writing.
                kill_group(pid);
                readers.iter().for_each(tokio::task::AbortHandle::abort);
                let _ = child.wait().await;
                Err(format!("`{name}` didn't finish in time and was stopped"))
            }
        }
    }
}

impl ContainerRunner for SystemRunner {
    fn run(&self, invocation: Invocation) -> RunFuture<'_> {
        Box::pin(Self::run_with_pipes(invocation, Pipes::default()))
    }

    fn run_piped(&self, invocation: Invocation, pipes: Pipes) -> RunFuture<'_> {
        Box::pin(Self::run_with_pipes(invocation, pipes))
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
    async fn a_key_the_kept_end_starts_inside_is_still_redacted() {
        let line = "MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQC7VJTUt9Us8cKj";
        // Sized so the kept end starts inside the last of a long key's 200 lines.
        let after = format!(
            "\n{line}\n-----END PRIVATE KEY-----\n{}",
            "x\n".repeat(CAPTURE_TAIL_BYTES / 2 - 60)
        );
        let lines = [line; 199].join("\n");
        let text = format!("-----BEGIN PRIVATE KEY-----\n{lines}{after}");
        let tail = read_tail(Some(text.as_bytes())).await;
        assert!(tail.contains(line));
        let redacted = yarvis_llm::error::redact_secrets(&tail);
        assert!(
            redacted.starts_with("[redacted-token]\nx\n"),
            "{}",
            &redacted[..200]
        );
        assert!(!redacted.contains(line));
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

    fn shell(script: &str) -> Invocation {
        Invocation {
            program: Program::Claude("/bin/sh".into()),
            args: vec!["-c".into(), script.into()],
            cwd: None,
            timeout: Duration::from_secs(10),
        }
    }

    #[tokio::test]
    async fn a_piped_program_reads_one_file_and_writes_another() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("in");
        let output = dir.path().join("out");
        std::fs::write(&input, b"bundle bytes\x00\xff").unwrap();
        let out = SystemRunner
            .run_piped(
                shell("cat"),
                Pipes {
                    stdin: Some(input),
                    stdout: Some(OutputFile {
                        path: output.clone(),
                        max_bytes: 1024,
                    }),
                },
            )
            .await
            .unwrap();
        assert!(out.success);
        assert!(out.stdout.is_empty());
        assert_eq!(std::fs::read(&output).unwrap(), b"bundle bytes\x00\xff");
    }

    #[tokio::test]
    async fn a_piped_program_past_its_limit_is_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let started = std::time::Instant::now();
        let err = SystemRunner
            .run_piped(
                shell("yes"),
                Pipes {
                    stdin: None,
                    stdout: Some(OutputFile {
                        path: dir.path().join("out"),
                        max_bytes: 1024 * 1024,
                    }),
                },
            )
            .await
            .unwrap_err();
        assert!(err.contains("more than"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[tokio::test]
    async fn a_piped_output_never_goes_through_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        std::fs::write(&target, "kept").unwrap();
        let link = dir.path().join("out");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let err = SystemRunner
            .run_piped(
                shell("echo replaced"),
                Pipes {
                    stdin: None,
                    stdout: Some(OutputFile {
                        path: link,
                        max_bytes: 1024,
                    }),
                },
            )
            .await
            .unwrap_err();
        assert!(err.contains("couldn't create"), "{err}");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "kept");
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
