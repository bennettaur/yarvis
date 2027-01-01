//! Spawns processes for the server with a scrubbed environment and a timeout.
//!
//! The server holds provider secrets (`ANTHROPIC_API_KEY`, `GITHUB_TOKEN`, …)
//! in its own environment. Git and user-written setup scripts must not see
//! them, so every command starts from an empty environment plus an allowlist
//! and whatever the caller adds. The timeout keeps a hung fetch or a runaway
//! script from blocking forever.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);

/// How long a repo's setup script may run before it is killed.
pub const SETUP_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// How much of a setup script's output is kept on the row once it finishes.
/// The live stream carries all of it; the stored tail is where a failure says
/// why.
pub const SETUP_LOG_CAP: usize = 16 * 1024;

/// After a timeout the process gets SIGTERM, so git can remove its lock
/// files, and SIGKILL if it is still there after this long.
const KILL_GRACE: Duration = Duration::from_secs(5);

/// Variables passed through to spawned commands. Every provider secret is
/// left out. These are what git, ssh and common build tools need.
const ENV_ALLOWLIST: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TERM",
    "TMPDIR",
    // git over SSH needs the user's agent.
    "SSH_AUTH_SOCK",
    "SSH_AGENT_PID",
    "GIT_SSH",
    "GIT_SSH_COMMAND",
    "XDG_CONFIG_HOME",
];

/// The allowlisted variables from this process's environment, minus
/// `without`, with `extra` laid over them.
pub fn scrubbed_env<'a>(
    extra: impl IntoIterator<Item = (&'a String, &'a String)>,
    without: &[String],
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for key in ENV_ALLOWLIST {
        if without.iter().any(|w| w == key) {
            continue;
        }
        if let Ok(value) = std::env::var(key) {
            out.insert((*key).to_string(), value);
        }
    }
    for (key, value) in extra {
        out.insert(key.clone(), value.clone());
    }
    out
}

#[derive(Debug, thiserror::Error)]
pub enum ExecError {
    #[error("couldn't start {program}: {source}")]
    Spawn {
        program: String,
        #[source]
        source: std::io::Error,
    },
    #[error("command timed out after {}ms: {command}", timeout.as_millis())]
    Timeout { timeout: Duration, command: String },
    #[error("reading the output of {command} failed: {source}")]
    Io {
        command: String,
        #[source]
        source: std::io::Error,
    },
}

#[derive(Debug, Clone, Default)]
pub struct RunOptions {
    pub cwd: Option<PathBuf>,
    /// `None` is [`DEFAULT_TIMEOUT`].
    pub timeout: Option<Duration>,
    /// Laid over the scrubbed allowlist.
    pub env: BTreeMap<String, String>,
    /// Written to the command's stdin. Without it stdin is closed.
    pub stdin: Option<Vec<u8>>,
    /// Allowlisted variables to withhold from this command.
    pub without_env: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunResult {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunBytesResult {
    pub stdout: Vec<u8>,
    pub stderr: String,
    pub exit_code: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stopped {
    /// stdout reached `max_bytes`.
    Bytes,
    Timeout,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CappedRunResult {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
    pub stopped: Option<Stopped>,
}

/// [`CappedRunResult`] with stdout kept as bytes, uncut.
#[derive(Debug)]
pub struct CappedBytesResult {
    pub stdout: Vec<u8>,
    pub stderr: String,
    pub exit_code: i32,
    pub stopped: Option<Stopped>,
}

/// Runs a command to completion and collects its output. Never inherits
/// secrets.
pub async fn run(args: &[String], opts: RunOptions) -> Result<RunResult, ExecError> {
    let result = run_bytes(args, opts).await?;
    Ok(RunResult {
        stdout: String::from_utf8_lossy(&result.stdout).into_owned(),
        stderr: result.stderr,
        exit_code: result.exit_code,
    })
}

/// Like [`run`], but stdout stays bytes. For reading file contents out of
/// git, where decoding as text would mangle a binary file before anything
/// could tell it was one.
pub async fn run_bytes(args: &[String], opts: RunOptions) -> Result<RunBytesResult, ExecError> {
    let timeout = opts.timeout.unwrap_or(DEFAULT_TIMEOUT);
    let mut child = spawn(args, &opts)?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let collect = async {
        let (out, err) = tokio::join!(read_all(stdout), read_all(stderr));
        let status = child.wait().await;
        (out, err, status)
    };
    let (out, err, status) = match tokio::time::timeout(timeout, collect).await {
        Ok(done) => done,
        Err(_) => {
            terminate(&mut child).await;
            return Err(ExecError::Timeout {
                timeout,
                command: args.join(" "),
            });
        }
    };
    let io = |source| ExecError::Io {
        command: args.join(" "),
        source,
    };
    Ok(RunBytesResult {
        stdout: out.map_err(io)?,
        stderr: String::from_utf8_lossy(&err.map_err(io)?).into_owned(),
        exit_code: exit_code(status.map_err(io)?),
    })
}

/// Like [`run`], for a command whose output can be far bigger than anyone
/// wants (a search). stdout is read as it arrives, and the process is killed
/// once `max_bytes` have come in or the time runs out. Either way it answers
/// with what it had, cut back to the last complete line, rather than failing.
/// stderr keeps its first `max_bytes`.
pub async fn run_capped(
    args: &[String],
    opts: RunOptions,
    max_bytes: usize,
) -> Result<CappedRunResult, ExecError> {
    let out = run_capped_bytes(args, opts, max_bytes).await?;
    let mut stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    if out.stopped.is_some() {
        stdout.truncate(stdout.rfind('\n').map_or(0, |i| i + 1));
    }
    Ok(CappedRunResult {
        stdout,
        stderr: out.stderr,
        exit_code: out.exit_code,
        stopped: out.stopped,
    })
}

/// [`run_capped`] with stdout as the bytes that came in, for output that
/// isn't text or isn't split in lines.
pub async fn run_capped_bytes(
    args: &[String],
    opts: RunOptions,
    max_bytes: usize,
) -> Result<CappedBytesResult, ExecError> {
    let timeout = opts.timeout.unwrap_or(DEFAULT_TIMEOUT);
    let io = |source| ExecError::Io {
        command: args.join(" "),
        source,
    };
    let mut child = spawn(args, &opts)?;
    let mut stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let stderr_task = tokio::spawn(read_capped(stderr, max_bytes));

    let mut bytes = Vec::new();
    let mut stopped = None;
    let read = async {
        let Some(out) = stdout.as_mut() else {
            return Ok(false);
        };
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = out.read(&mut buf).await?;
            if n == 0 {
                return Ok(false);
            }
            bytes.extend_from_slice(&buf[..n]);
            if bytes.len() >= max_bytes {
                return Ok::<bool, std::io::Error>(true);
            }
        }
    };
    match tokio::time::timeout(timeout, read).await {
        Ok(Ok(true)) => stopped = Some(Stopped::Bytes),
        Ok(Ok(false)) => {}
        Ok(Err(e)) => return Err(io(e)),
        Err(_) => stopped = Some(Stopped::Timeout),
    }
    drop(stdout);
    let exit_code = if stopped.is_some() {
        terminate(&mut child).await
    } else {
        // stdout closed, so the process is exiting; the deadline still holds
        // for one that closed stdout and kept running.
        match tokio::time::timeout(timeout, child.wait()).await {
            Ok(status) => exit_code(status.map_err(io)?),
            Err(_) => {
                stopped = Some(Stopped::Timeout);
                terminate(&mut child).await
            }
        }
    };
    let stderr = match tokio::time::timeout(KILL_GRACE, stderr_task).await {
        Ok(Ok(Ok(err))) => String::from_utf8_lossy(&err).into_owned(),
        _ => String::new(),
    };
    Ok(CappedBytesResult {
        stdout: bytes,
        stderr,
        exit_code,
        stopped,
    })
}

/// Which of a command's two outputs a chunk came from. Their chunks can
/// interleave in the middle of a line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputSource {
    Stdout,
    Stderr,
}

/// Runs a command, handing stdout and stderr to `on_chunk` as they arrive,
/// and answers with the exit code. Used to show setup-script output live.
pub async fn run_streaming(
    args: &[String],
    mut opts: RunOptions,
    on_chunk: &mut (dyn FnMut(OutputSource, &str) + Send),
) -> Result<i32, ExecError> {
    opts.stdin = None;
    // A hung script (waiting on stdin, or a long-lived server it started) must
    // not block provisioning forever while it holds the per-repo lock.
    let timeout = opts.timeout.unwrap_or(DEFAULT_TIMEOUT);
    let io = |source| ExecError::Io {
        command: args.join(" "),
        source,
    };
    let mut child = spawn(args, &opts)?;
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let pump = async {
        let mut out_buf = vec![0u8; 16 * 1024];
        let mut err_buf = vec![0u8; 16 * 1024];
        while stdout.is_some() || stderr.is_some() {
            tokio::select! {
                n = read_some(&mut stdout, &mut out_buf), if stdout.is_some() => {
                    match n? {
                        0 => stdout = None,
                        n => on_chunk(OutputSource::Stdout, &String::from_utf8_lossy(&out_buf[..n])),
                    }
                }
                n = read_some(&mut stderr, &mut err_buf), if stderr.is_some() => {
                    match n? {
                        0 => stderr = None,
                        n => on_chunk(OutputSource::Stderr, &String::from_utf8_lossy(&err_buf[..n])),
                    }
                }
            }
        }
        child.wait().await
    };
    match tokio::time::timeout(timeout, pump).await {
        Ok(status) => Ok(exit_code(status.map_err(io)?)),
        Err(_) => {
            terminate(&mut child).await;
            Err(ExecError::Timeout {
                timeout,
                command: args.join(" "),
            })
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupScriptResult {
    pub exit_code: i32,
    /// The last [`SETUP_LOG_CAP`] bytes of output, cut on a character boundary.
    pub log_tail: String,
}

/// Runs a repo's setup script in `cwd`, streaming its output to `on_chunk`.
/// `bash -c`, not `-lc`: a login shell would source the user's profile and
/// re-import the provider secrets the scrubbed environment strips.
/// `without_env` withholds allowlisted variables on top of that.
pub async fn run_setup_script(
    cwd: PathBuf,
    script: &str,
    on_chunk: &mut (dyn FnMut(OutputSource, &str) + Send),
    without_env: Vec<String>,
) -> Result<SetupScriptResult, ExecError> {
    let mut log_tail = String::new();
    let args = ["bash", "-c", script].map(String::from);
    let opts = RunOptions {
        cwd: Some(cwd),
        timeout: Some(SETUP_TIMEOUT),
        without_env,
        ..RunOptions::default()
    };
    let exit_code = run_streaming(&args, opts, &mut |source, text: &str| {
        log_tail.push_str(text);
        keep_tail(&mut log_tail, SETUP_LOG_CAP);
        on_chunk(source, text);
    })
    .await?;
    Ok(SetupScriptResult {
        exit_code,
        log_tail,
    })
}

/// Drops the front of `text` so at most `cap` bytes remain, never splitting a
/// character.
pub fn keep_tail(text: &mut String, cap: usize) {
    if text.len() <= cap {
        return;
    }
    let mut cut = text.len() - cap;
    while !text.is_char_boundary(cut) {
        cut += 1;
    }
    text.drain(..cut);
}

fn spawn(args: &[String], opts: &RunOptions) -> Result<Child, ExecError> {
    let program = args.first().map(String::as_str).unwrap_or_default();
    let mut cmd = Command::new(program);
    cmd.args(args.iter().skip(1))
        .env_clear()
        .envs(scrubbed_env(&opts.env, &opts.without_env))
        .stdin(if opts.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(cwd) = &opts.cwd {
        cmd.current_dir(cwd);
    }
    let mut child = cmd.spawn().map_err(|source| ExecError::Spawn {
        program: program.to_string(),
        source,
    })?;
    if let (Some(input), Some(mut pipe)) = (opts.stdin.clone(), child.stdin.take()) {
        // A command that exits without reading its stdin closes the pipe;
        // that is its business, not an error here.
        tokio::spawn(async move {
            let _ = pipe.write_all(&input).await;
        });
    }
    Ok(child)
}

async fn read_all<R: AsyncRead + Unpin>(reader: Option<R>) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    if let Some(mut reader) = reader {
        reader.read_to_end(&mut out).await?;
    }
    Ok(out)
}

/// The first `max` bytes of a stream. The rest is read and dropped, so the
/// writer never blocks on a full pipe.
async fn read_capped<R: AsyncRead + Unpin>(
    reader: Option<R>,
    max: usize,
) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let Some(mut reader) = reader else {
        return Ok(out);
    };
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf).await?;
        if n == 0 {
            return Ok(out);
        }
        let room = max.saturating_sub(out.len());
        out.extend_from_slice(&buf[..n.min(room)]);
    }
}

async fn read_some<R: AsyncRead + Unpin>(
    reader: &mut Option<R>,
    buf: &mut [u8],
) -> std::io::Result<usize> {
    match reader {
        Some(r) => r.read(buf).await,
        None => Ok(0),
    }
}

/// SIGTERM, then SIGKILL after [`KILL_GRACE`]. Answers with the exit code.
async fn terminate(child: &mut Child) -> i32 {
    if let Some(pid) = child.id() {
        // SAFETY: `pid` is our own child, which has not been reaped yet, since
        // `id()` returns `None` once it has.
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGTERM);
        }
        if let Ok(Ok(status)) = tokio::time::timeout(KILL_GRACE, child.wait()).await {
            return exit_code(status);
        }
    }
    let _ = child.kill().await;
    child.wait().await.map(exit_code).unwrap_or(-1)
}

/// The exit code, or 128 plus the signal for a process a signal ended, as a
/// shell reports it.
fn exit_code(status: ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    status
        .code()
        .or_else(|| status.signal().map(|s| 128 + s))
        .unwrap_or(-1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| s.to_string()).collect()
    }

    // This doesn't set the secrets in the process environment: `set_var` is
    // unsafe while other test threads read it. A variable outside the
    // allowlist that is always set stands in for them.
    #[test]
    fn strips_provider_secrets_but_keeps_allowlisted_vars() {
        let env = scrubbed_env(&BTreeMap::new(), &[]);
        assert!(!env.contains_key("ANTHROPIC_API_KEY"));
        assert!(!env.contains_key("GITHUB_TOKEN"));
        assert!(!env.contains_key("CARGO_PKG_NAME"));
        assert!(std::env::var("CARGO_PKG_NAME").is_ok());
        assert_eq!(
            env.get("PATH").cloned().unwrap_or_default(),
            std::env::var("PATH").unwrap_or_default()
        );
    }

    #[test]
    fn overlays_explicit_extras_on_top_of_the_allowlist() {
        let extra = BTreeMap::from([("GIT_TERMINAL_PROMPT".to_string(), "0".to_string())]);
        let env = scrubbed_env(&extra, &[]);
        assert_eq!(
            env.get("GIT_TERMINAL_PROMPT").map(String::as_str),
            Some("0")
        );
    }

    #[test]
    fn withholds_an_allowlisted_variable_on_request() {
        let env = scrubbed_env(&BTreeMap::new(), &["PATH".to_string()]);
        assert!(!env.contains_key("PATH"));
    }

    #[tokio::test]
    async fn a_spawned_command_sees_only_the_scrubbed_env() {
        let extra = BTreeMap::from([("YARVIS_EXTRA".to_string(), "1".to_string())]);
        let out = run(
            &strings(&["/usr/bin/env"]),
            RunOptions {
                env: extra,
                ..RunOptions::default()
            },
        )
        .await
        .unwrap();
        assert!(out.stdout.contains("YARVIS_EXTRA=1"));
        assert!(!out.stdout.contains("CARGO_PKG_NAME="));
    }

    #[tokio::test]
    async fn passes_stdin_and_collects_both_streams() {
        let out = run(
            &strings(&["sh", "-c", "cat; echo oops >&2; exit 3"]),
            RunOptions {
                stdin: Some(b"hello".to_vec()),
                ..RunOptions::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(out.stdout, "hello");
        assert_eq!(out.stderr, "oops\n");
        assert_eq!(out.exit_code, 3);
    }

    #[tokio::test]
    async fn times_out_a_hung_command() {
        let err = run(
            &strings(&["sleep", "30"]),
            RunOptions {
                timeout: Some(Duration::from_millis(200)),
                ..RunOptions::default()
            },
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("timed out after 200ms"), "{err}");
    }

    #[tokio::test]
    async fn a_capped_run_stops_at_max_bytes_on_a_line_boundary() {
        let out = run_capped(
            &strings(&["sh", "-c", "yes 0123456789"]),
            RunOptions::default(),
            1000,
        )
        .await
        .unwrap();
        assert_eq!(out.stopped, Some(Stopped::Bytes));
        assert!(out.stdout.ends_with('\n'));
        assert!(out.stdout.lines().all(|l| l == "0123456789"));
        assert!(out.stdout.len() >= 1000 - 11);
    }

    #[tokio::test]
    async fn a_capped_run_answers_with_what_it_had_on_timeout() {
        let out = run_capped(
            &strings(&["sh", "-c", "echo one; printf tw; exec sleep 30"]),
            RunOptions {
                timeout: Some(Duration::from_millis(300)),
                ..RunOptions::default()
            },
            1 << 20,
        )
        .await
        .unwrap();
        assert_eq!(out.stopped, Some(Stopped::Timeout));
        assert_eq!(out.stdout, "one\n");
    }

    #[tokio::test]
    async fn a_capped_run_keeps_only_the_start_of_a_huge_stderr() {
        let out = run_capped(
            &strings(&[
                "sh",
                "-c",
                "head -c 300000 /dev/zero | tr '\\0' x >&2; echo done",
            ]),
            RunOptions::default(),
            1000,
        )
        .await
        .unwrap();
        assert_eq!(out.stderr.len(), 1000);
        assert_eq!(out.stdout, "done\n");
        assert_eq!(out.exit_code, 0);
    }

    #[tokio::test]
    async fn a_capped_run_that_finishes_keeps_everything() {
        let out = run_capped(
            &strings(&["sh", "-c", "printf 'a\\nb'"]),
            RunOptions::default(),
            1 << 20,
        )
        .await
        .unwrap();
        assert_eq!(out.stopped, None);
        assert_eq!(out.stdout, "a\nb");
    }

    #[tokio::test]
    async fn streams_stdout_and_stderr_and_keeps_the_setup_tail() {
        let (mut stdout, mut stderr) = (String::new(), String::new());
        let dir = tempfile::tempdir().unwrap();
        let result = run_setup_script(
            dir.path().to_path_buf(),
            "echo out; echo err >&2; exit 2",
            &mut |source, text: &str| match source {
                OutputSource::Stdout => stdout.push_str(text),
                OutputSource::Stderr => stderr.push_str(text),
            },
            vec![],
        )
        .await
        .unwrap();
        assert_eq!(result.exit_code, 2);
        assert_eq!((stdout.as_str(), stderr.as_str()), ("out\n", "err\n"));
        assert_eq!(result.log_tail.len(), stdout.len() + stderr.len());
    }

    #[test]
    fn keeps_only_the_tail_without_splitting_a_character() {
        let mut text = "aé".repeat(10);
        keep_tail(&mut text, 5);
        assert!(text.len() <= 5);
        assert!(text.ends_with('é'));
    }
}
