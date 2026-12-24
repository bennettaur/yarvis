//! Starts a headless CLI process and hands its stdout over line by line, for a
//! caller that reacts to a run while it works rather than reading its answer
//! at the end.
//!
//! Each run is its own process group. Claude Code starts tools (a test suite, a
//! build) as children of its own, which would outlive a kill aimed only at it
//! and go on writing into the checkout, so every kill here is aimed at the group.

use std::collections::HashSet;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Mutex, Once};
use std::time::Duration;

use process_wrap::tokio::{CommandWrap, ProcessGroup};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

use crate::claude_cli::claude_child_env;

/// Longest stdout line read. A line is one stream-json message, and a tool
/// result echoes whatever the tool returned (a whole file, say), so this is
/// generous; a longer line is skipped rather than buffered without bound.
pub const MAX_LINE_BYTES: usize = 4_000_000;

/// How much stderr is kept for the error message of a failed run.
const MAX_STDERR_BYTES: usize = 20_000;

/// How long a process is given to exit on SIGTERM before it is killed outright.
const KILL_GRACE: Duration = Duration::from_secs(5);

/// Splits stdout chunks into lines, skipping any longer than `max`. A line can
/// end in the same chunk that takes it over the limit, so the length is
/// checked when a line ends as well as while it is still being buffered.
pub struct LineSplitter {
    buffer: Vec<u8>,
    skipping: bool,
    skipped: usize,
    max: usize,
}

impl LineSplitter {
    pub fn new(max: usize) -> Self {
        Self {
            buffer: Vec::new(),
            skipping: false,
            skipped: 0,
            max,
        }
    }

    pub fn push(&mut self, chunk: &[u8], on_line: &mut dyn FnMut(String)) {
        let mut pieces = chunk.split(|b| *b == b'\n').peekable();
        while let Some(piece) = pieces.next() {
            if pieces.peek().is_none() {
                // The last piece is the start of the next line.
                if self.skipping {
                    return;
                }
                self.buffer.extend_from_slice(piece);
                if self.buffer.len() > self.max {
                    self.buffer.clear();
                    self.skipping = true;
                }
                return;
            }
            if self.skipping || self.buffer.len() + piece.len() > self.max {
                self.skipped += 1;
            } else {
                self.buffer.extend_from_slice(piece);
                on_line(String::from_utf8_lossy(&self.buffer).into_owned());
            }
            self.buffer.clear();
            self.skipping = false;
        }
    }

    /// Hands over a last line with no newline and returns how many were skipped.
    pub fn end(&mut self, on_line: &mut dyn FnMut(String)) -> usize {
        if self.skipping || self.buffer.len() > self.max {
            self.skipped += 1;
        } else if !self.buffer.is_empty() {
            on_line(String::from_utf8_lossy(&self.buffer).into_owned());
        }
        self.buffer.clear();
        self.skipping = false;
        self.skipped
    }
}

pub struct StreamingLaunch {
    pub program: String,
    pub args: Vec<String>,
    /// Written to the child's stdin, then closed.
    pub stdin: String,
    pub cwd: PathBuf,
    /// Set over the built environment, e.g. a harness pointing a CLI at
    /// another provider. Can hold credentials, so never logged.
    pub env: Vec<(String, String)>,
    /// Cancelling it stops the run: the whole process group is terminated.
    pub cancel: CancellationToken,
    pub timeout: Duration,
}

#[derive(Debug, Clone)]
pub struct StreamingExit {
    pub code: Option<i32>,
    pub stderr: String,
    pub timed_out: bool,
    /// The caller's token cancelled the run.
    pub aborted: bool,
    /// How many stdout lines were over the size limit and dropped.
    pub skipped_lines: usize,
}

fn kill_group(pgid: i32, signal: i32) {
    // SAFETY: killpg only sends a signal; an error means the group is gone.
    unsafe {
        libc::killpg(pgid, signal);
    }
}

/// Whether any process in the group is still alive.
pub fn group_alive(pgid: i32) -> bool {
    // SAFETY: signal 0 only checks for existence and permission.
    pgid > 0 && unsafe { libc::killpg(pgid, 0) } == 0
}

/// Groups of runs in flight, killed if the server itself exits.
static LIVE_GROUPS: Mutex<Option<HashSet<i32>>> = Mutex::new(None);
static EXIT_HOOK: Once = Once::new();

fn live_groups() -> std::sync::MutexGuard<'static, Option<HashSet<i32>>> {
    LIVE_GROUPS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Kills every live run's group. Runs at process exit; a SIGKILLed server runs
/// nothing, and the startup sweep catches what that leaves behind.
pub fn kill_live_groups() {
    if let Some(groups) = live_groups().as_ref() {
        for pgid in groups {
            kill_group(*pgid, libc::SIGKILL);
        }
    }
}

extern "C" fn kill_live_groups_at_exit() {
    kill_live_groups();
}

fn install_exit_hook() {
    EXIT_HOOK.call_once(|| {
        // SAFETY: registers a plain function with no captured state.
        unsafe {
            libc::atexit(kill_live_groups_at_exit);
        }
    });
}

/// When a process started, as `ps` reports it. Stored with a run's pid so a
/// later sweep can tell the process it started from an unrelated one that has
/// since been given the same pid. `Ok(None)` when there is no such process; an
/// error when `ps` couldn't be asked, which must not read as "no such process".
pub async fn process_start_time(pid: i32) -> std::io::Result<Option<String>> {
    let output = tokio::process::Command::new("/bin/ps")
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .stdin(Stdio::null())
        .output()
        .await?;
    let started = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if !started.is_empty() {
        return Ok(Some(started));
    }
    // `ps` exits 1 with no output for a pid it can't find.
    if output.status.code().is_some() {
        Ok(None)
    } else {
        Err(std::io::Error::other("ps was killed before answering"))
    }
}

/// Kills what is left of a run's process group from an earlier server, if it
/// is still the same group. A pgid can't be reused while any member of the
/// group is alive, so a live group whose leader is gone is still ours; a live
/// leader must have the start time recorded for it.
pub async fn kill_leftover_group(pgid: i32, recorded_start: Option<&str>) -> bool {
    try_kill_leftover_group(pgid, recorded_start)
        .await
        .unwrap_or_else(|e| {
            tracing::error!("[agent-runs] could not check process {pgid}; leaving it alone: {e}");
            false
        })
}

/// [`kill_leftover_group`], for a caller that must know the group is gone: an
/// error means it couldn't be checked and may still be running.
pub async fn try_kill_leftover_group(
    pgid: i32,
    recorded_start: Option<&str>,
) -> std::io::Result<bool> {
    if pgid <= 0 {
        return Ok(false);
    }
    let ours = match process_start_time(pgid).await? {
        None => group_alive(pgid),
        Some(start) => recorded_start == Some(start.as_str()),
    };
    if ours {
        kill_group(pgid, libc::SIGKILL);
    }
    Ok(ours)
}

/// Runs `launch` to the end, handing each stdout line to `on_line` and the
/// group id (the child's pid) to `on_spawn` once it is running. Errors only
/// when the program can't be started.
pub async fn launch_streaming(
    launch: StreamingLaunch,
    on_spawn: impl FnOnce(i32),
    mut on_line: impl FnMut(String),
) -> std::io::Result<StreamingExit> {
    install_exit_hook();
    let StreamingLaunch {
        program,
        args,
        stdin,
        cwd,
        env,
        cancel,
        timeout,
    } = launch;
    let mut command = CommandWrap::with_new(&program, |c| {
        // No shell: the directory and arguments reach the child as argv, so
        // nothing in them is ever interpreted as a command.
        c.args(&args)
            .current_dir(&cwd)
            .env_clear()
            .envs(claude_child_env())
            .envs(env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
    });
    // Its own process group, so cancelling reaches everything it started.
    command.wrap(ProcessGroup::leader());
    let mut child = command.spawn()?;
    let pgid = child.id().map_or(0, |id| id as i32);
    if pgid > 0 {
        live_groups().get_or_insert_default().insert(pgid);
        on_spawn(pgid);
    }

    if let Some(mut pipe) = child.stdin().take() {
        tokio::spawn(async move {
            // A child that exits before reading its stdin makes the write
            // fail; how it exited is what the caller needs, not that.
            let _ = pipe.write_all(stdin.as_bytes()).await;
        });
    }
    let mut stdout = child.stdout().take();
    let mut stderr_pipe = child.stderr().take();
    let (exit_tx, mut exit_rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let _ = exit_tx.send(child.wait().await.ok());
    });

    let deadline = tokio::time::sleep(timeout);
    tokio::pin!(deadline);
    let mut lines = LineSplitter::new(MAX_LINE_BYTES);
    let mut stderr = Vec::new();
    let (mut out_buf, mut err_buf) = (vec![0u8; 64 * 1024], vec![0u8; 8 * 1024]);
    let (mut timed_out, mut aborted) = (false, false);
    let mut exited: Option<Option<i32>> = None;
    let mut force_kill: Option<tokio::task::JoinHandle<()>> = None;
    let stop = |force_kill: &mut Option<tokio::task::JoinHandle<()>>| {
        if pgid <= 0 {
            return;
        }
        kill_group(pgid, libc::SIGTERM);
        force_kill.get_or_insert_with(|| {
            tokio::spawn(async move {
                tokio::time::sleep(KILL_GRACE).await;
                kill_group(pgid, libc::SIGKILL);
            })
        });
    };

    while stdout.is_some() || stderr_pipe.is_some() || exited.is_none() {
        tokio::select! {
            _ = cancel.cancelled(), if !aborted => {
                aborted = true;
                stop(&mut force_kill);
            }
            _ = &mut deadline, if !timed_out => {
                timed_out = true;
                stop(&mut force_kill);
            }
            status = &mut exit_rx, if exited.is_none() => {
                exited = Some(status.ok().flatten().and_then(|s| s.code()));
                // Anything still in the group once the CLI exits was started
                // by the run and left behind. Nothing is left to read its
                // output, and while it holds the pipes open they never close.
                stop(&mut force_kill);
            }
            read = async { stdout.as_mut().unwrap().read(&mut out_buf).await }, if stdout.is_some() => {
                match read {
                    Ok(n) if n > 0 => lines.push(&out_buf[..n], &mut on_line),
                    _ => stdout = None,
                }
            }
            read = async { stderr_pipe.as_mut().unwrap().read(&mut err_buf).await }, if stderr_pipe.is_some() => {
                match read {
                    Ok(n) if n > 0 => {
                        let room = MAX_STDERR_BYTES.saturating_sub(stderr.len());
                        stderr.extend_from_slice(&err_buf[..n.min(room)]);
                    }
                    _ => stderr_pipe = None,
                }
            }
        }
    }

    if pgid > 0 {
        live_groups().get_or_insert_default().remove(&pgid);
    }
    let skipped_lines = lines.end(&mut on_line);
    // Keep the pending SIGKILL only for a straggler that ignored SIGTERM.
    if let Some(task) = force_kill
        && !group_alive(pgid)
    {
        task.abort();
    }
    Ok(StreamingExit {
        code: exited.flatten(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
        timed_out,
        aborted,
        skipped_lines,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::sync::{Arc, Mutex as StdMutex};
    use std::time::Instant;

    fn fake(dir: &Path, name: &str, body: &str) -> String {
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path.to_string_lossy().into_owned()
    }

    fn is_alive(pid: i32) -> bool {
        // SAFETY: signal 0 only checks for existence.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    async fn wait_for(mut check: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !check() {
            assert!(Instant::now() < deadline, "timed out waiting");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn read_pid(file: &Path) -> i32 {
        wait_for(|| {
            std::fs::read_to_string(file)
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false)
        })
        .await;
        std::fs::read_to_string(file)
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }

    /// A fake script runs as `/bin/sh <script>`: macOS scans a freshly
    /// written executable on its first exec, which takes seconds and times
    /// out tests running side by side. A missing program is launched as given.
    fn launch(dir: &Path, program: String) -> StreamingLaunch {
        let (program, args) = if Path::new(&program).exists() {
            ("/bin/sh".to_string(), vec![program])
        } else {
            (program, vec![])
        };
        StreamingLaunch {
            program,
            args,
            stdin: String::new(),
            cwd: dir.to_path_buf(),
            env: vec![],
            cancel: CancellationToken::new(),
            timeout: Duration::from_secs(10),
        }
    }

    async fn run(launch: StreamingLaunch) -> (std::io::Result<StreamingExit>, Vec<String>) {
        let mut lines = Vec::new();
        let exit = launch_streaming(launch, |_| {}, |l| lines.push(l)).await;
        (exit, lines)
    }

    // a streaming launch

    #[tokio::test]
    async fn hands_over_stdout_a_line_at_a_time_including_a_last_line_with_no_newline() {
        let dir = tempfile::tempdir().unwrap();
        let program = fake(
            dir.path(),
            "lines",
            "printf 'one\\ntwo\\nthr'; sleep 0.05; printf 'ee'",
        );
        let (exit, lines) = run(launch(dir.path(), program)).await;
        let exit = exit.unwrap();
        assert_eq!(
            (exit.code, exit.timed_out, exit.aborted),
            (Some(0), false, false)
        );
        assert_eq!(lines, ["one", "two", "three"]);
    }

    #[tokio::test]
    async fn passes_the_prompt_on_stdin_where_a_leading_dash_is_just_text() {
        let dir = tempfile::tempdir().unwrap();
        let mut l = launch(dir.path(), fake(dir.path(), "stdin", "cat"));
        l.stdin = "--help me; touch pwned".into();
        let (_, lines) = run(l).await;
        assert_eq!(lines, ["--help me; touch pwned"]);
        assert!(!dir.path().join("pwned").exists());
    }

    #[tokio::test]
    async fn passes_arguments_as_argv_never_through_a_shell() {
        let dir = tempfile::tempdir().unwrap();
        let mut l = launch(
            dir.path(),
            fake(dir.path(), "args", "printf '%s\\n' \"$@\""),
        );
        l.args
            .extend(["--settings".to_string(), "{}; touch pwned".to_string()]);
        let (_, lines) = run(l).await;
        assert_eq!(lines, ["--settings", "{}; touch pwned"]);
        assert!(!dir.path().join("pwned").exists());
    }

    #[tokio::test]
    async fn keeps_the_servers_secrets_out_of_the_childs_environment() {
        // Set on this test process only for the duration of the check; the
        // variable name is unique to this test.
        // SAFETY: no other test reads or writes this variable.
        unsafe { std::env::set_var("YARVIS_AGENT_CLI_TEST_SECRET", "should-not-leak") };
        let dir = tempfile::tempdir().unwrap();
        let program = fake(
            dir.path(),
            "env",
            "echo \"token=$YARVIS_AGENT_CLI_TEST_SECRET\"",
        );
        let (_, lines) = run(launch(dir.path(), program)).await;
        unsafe { std::env::remove_var("YARVIS_AGENT_CLI_TEST_SECRET") };
        assert_eq!(lines, ["token="]);
    }

    #[tokio::test]
    async fn skips_a_line_too_long_to_buffer_and_counts_it() {
        let dir = tempfile::tempdir().unwrap();
        let program = fake(
            dir.path(),
            "long",
            "head -c 4100000 /dev/zero | tr '\\0' 'x'; printf '\\nafter\\n'",
        );
        let (exit, lines) = run(launch(dir.path(), program)).await;
        assert_eq!(exit.unwrap().skipped_lines, 1);
        assert_eq!(lines, ["after"]);
    }

    #[tokio::test]
    async fn cancels_the_whole_process_group_so_what_the_run_started_stops_with_it() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("grandchild.pid");
        let program = fake(
            dir.path(),
            "cancel",
            &format!("sleep 60 &\necho $! > \"{}\"\nwait", pid_file.display()),
        );
        let l = launch(dir.path(), program);
        let cancel = l.cancel.clone();
        let task = tokio::spawn(run(l));
        let grandchild = read_pid(&pid_file).await;
        assert!(is_alive(grandchild));
        cancel.cancel();
        assert!(task.await.unwrap().0.unwrap().aborted);
        wait_for(|| !is_alive(grandchild)).await;
    }

    #[tokio::test]
    async fn finishes_when_the_cli_exits_even_if_something_it_started_holds_the_pipes() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("holder.pid");
        // The backgrounded sleep inherits stdout, so the pipes stay open for
        // its minute unless the group is killed when the leader exits.
        let program = fake(
            dir.path(),
            "holder",
            &format!(
                "sleep 60 &\necho $! > \"{}\"\necho done",
                pid_file.display()
            ),
        );
        let started = Instant::now();
        let (exit, lines) = run(launch(dir.path(), program)).await;
        assert_eq!(exit.unwrap().code, Some(0));
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(lines, ["done"]);
        let holder = read_pid(&pid_file).await;
        wait_for(|| !is_alive(holder)).await;
    }

    #[tokio::test]
    async fn stops_a_run_that_outlives_its_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let mut l = launch(dir.path(), fake(dir.path(), "slow", "sleep 30"));
        l.timeout = Duration::from_millis(100);
        let started = Instant::now();
        let (exit, _) = run(l).await;
        assert!(exit.unwrap().timed_out);
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn reports_the_group_it_started() {
        let dir = tempfile::tempdir().unwrap();
        let spawned = Arc::new(StdMutex::new(0));
        let seen = spawned.clone();
        launch_streaming(
            launch(dir.path(), fake(dir.path(), "quick", "true")),
            move |pid| *seen.lock().unwrap() = pid,
            |_| {},
        )
        .await
        .unwrap();
        assert!(*spawned.lock().unwrap() > 0);
    }

    #[tokio::test]
    async fn errors_when_the_program_cant_be_started() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir
            .path()
            .join("no-such-claude")
            .to_string_lossy()
            .into_owned();
        assert!(run(launch(dir.path(), missing)).await.0.is_err());
    }

    // cleaning up after a crashed server

    #[tokio::test]
    async fn kills_a_leftover_group_whose_leader_is_the_process_it_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("leftover.pid");
        let program = fake(
            dir.path(),
            "leftover",
            &format!("echo $$ > \"{}\"; sleep 60", pid_file.display()),
        );
        // Not awaited: this stands in for a run whose server died.
        let l = launch(dir.path(), program);
        let cancel = l.cancel.clone();
        let task = tokio::spawn(run(l));
        let pid = read_pid(&pid_file).await;
        let started = process_start_time(pid).await.unwrap();
        assert!(started.is_some());

        assert!(!kill_leftover_group(pid, Some("Mon Jan  1 00:00:00 2001")).await);
        assert!(group_alive(pid));

        assert!(kill_leftover_group(pid, started.as_deref()).await);
        wait_for(|| !group_alive(pid)).await;
        cancel.cancel();
        let _ = task.await;
    }

    #[tokio::test]
    async fn kills_what_a_finished_run_left_behind_even_when_it_ignores_sigterm() {
        let dir = tempfile::tempdir().unwrap();
        // The child holds stdout open, so the run can't end until it is gone.
        let ready = dir.path().join("ready");
        let program = fake(
            dir.path(),
            "straggler",
            &format!(
                "(trap '' TERM; : > '{0}'; while :; do sleep 0.1; done) &\nuntil [ -f '{0}' ]; do sleep 0.05; done\necho done",
                ready.display()
            ),
        );
        let mut l = launch(dir.path(), program);
        l.timeout = Duration::from_secs(60);
        let (exit, lines) = run(l).await;
        assert!(!exit.unwrap().timed_out);
        assert_eq!(lines, ["done"]);
    }

    #[tokio::test]
    async fn leaves_a_pid_alone_when_nothing_is_running_under_it() {
        assert!(!kill_leftover_group(999_999, Some("whenever")).await);
    }

    // line splitter

    #[test]
    fn skips_a_line_that_ends_in_the_same_chunk_that_takes_it_over_the_limit() {
        let mut lines = Vec::new();
        let mut split = LineSplitter::new(10);
        split.push(b"12345678", &mut |l| lines.push(l));
        split.push(b"901234\nok\nlast", &mut |l| lines.push(l));
        assert_eq!(split.end(&mut |l| lines.push(l)), 1);
        assert_eq!(lines, ["ok", "last"]);
    }

    #[test]
    fn skips_a_line_over_the_limit_that_arrives_in_one_chunk() {
        let mut lines = Vec::new();
        let mut split = LineSplitter::new(10);
        split.push(b"12345678901\nok\n", &mut |l| lines.push(l));
        assert_eq!(split.end(&mut |l| lines.push(l)), 1);
        assert_eq!(lines, ["ok"]);
    }
}
