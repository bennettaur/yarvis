//! The git and gh runners: every command gets the hardened environment, and a
//! clone whose git data holds a symlink is refused before the command starts.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use crate::exec::{self, CappedRunResult, ExecError, RunOptions, Stopped};
use crate::symlink_scan::symlink_refusal;

/// Network git operations (clone, fetch, push) can take a while.
pub const NETWORK_TIMEOUT: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GitRunResult {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
}

#[derive(Debug, Clone, Default)]
pub struct GitRunOptions {
    /// The repo or worktree the command operates in.
    pub cwd: Option<PathBuf>,
    /// `None` is [`exec::DEFAULT_TIMEOUT`].
    pub timeout: Option<Duration>,
    pub stdin: Option<String>,
}

impl GitRunOptions {
    pub fn in_dir(cwd: impl Into<PathBuf>) -> Self {
        Self {
            cwd: Some(cwd.into()),
            ..Self::default()
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum GitError {
    /// git ran and exited non-zero.
    #[error("git {args} failed ({code}): {stderr}")]
    Failed {
        args: String,
        code: i32,
        stderr: String,
    },
    #[error(transparent)]
    Exec(#[from] ExecError),
    /// A check of our own refused the operation; the message says why.
    #[error("{0}")]
    Refused(String),
}

pub type GitFuture<'a> = Pin<Box<dyn Future<Output = Result<GitRunResult, GitError>> + Send + 'a>>;

/// Runs `git <args>` (or `gh <args>`). Injectable, so command construction can
/// be tested without a real repo. A non-zero exit is a result, not an error;
/// an error means the command couldn't run or timed out.
pub trait GitRunner: Send + Sync {
    fn run(&self, args: Vec<String>, opts: GitRunOptions) -> GitFuture<'_>;

    /// Like [`Self::run`], for output that can be far bigger than anyone
    /// wants: stdout and stderr each keep at most `max_bytes`, and a timeout
    /// answers with what came in. This default cuts after the command ends;
    /// a real runner stops the process at the cap instead.
    fn run_capped(
        &self,
        args: Vec<String>,
        opts: GitRunOptions,
        max_bytes: usize,
    ) -> CappedGitFuture<'_> {
        let run = self.run(args, opts);
        Box::pin(async move {
            let result = run.await?;
            let over = result.stdout.len() > max_bytes;
            Ok(CappedRunResult {
                stdout: cut_at(result.stdout, max_bytes),
                stderr: cut_at(result.stderr, max_bytes),
                exit_code: result.exit_code,
                stopped: over.then_some(Stopped::Bytes),
            })
        })
    }
}

pub type CappedGitFuture<'a> =
    Pin<Box<dyn Future<Output = Result<CappedRunResult, GitError>> + Send + 'a>>;

/// `text` cut to at most `max` bytes, on a char boundary.
fn cut_at(mut text: String, max: usize) -> String {
    if text.len() > max {
        let mut cut = max;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
    }
    text
}

/// Config every git the server starts runs with. A workspace session's
/// sandbox can write a worktree's index and files, which is enough to stage a
/// fake submodule whose own git directory sets `core.fsmonitor`; a plain
/// `git status` would then run that command outside the sandbox. These
/// switch off the settings that attack uses. Config passed this way outranks
/// every config file and reaches the git processes git starts for
/// submodules, and `gh` passes it on to the git it drives. It covers these
/// keys only, not every way a config file can name a program.
const HARDENED_GIT_CONFIG: [(&str, &str); 5] = [
    ("core.fsmonitor", "false"),
    ("submodule.recurse", "false"),
    ("protocol.file.allow", "never"),
    ("diff.ignoreSubmodules", "all"),
    ("status.submoduleSummary", "false"),
];

/// The variables that apply [`HARDENED_GIT_CONFIG`] and ignore replace refs,
/// so a planted `refs/replace/*` can't change what a merge or push contains.
pub fn hardened_git_env() -> BTreeMap<String, String> {
    let mut env = BTreeMap::from([
        ("GIT_NO_REPLACE_OBJECTS".to_string(), "1".to_string()),
        (
            "GIT_CONFIG_COUNT".to_string(),
            HARDENED_GIT_CONFIG.len().to_string(),
        ),
    ]);
    for (i, (key, value)) in HARDENED_GIT_CONFIG.iter().enumerate() {
        env.insert(format!("GIT_CONFIG_KEY_{i}"), (*key).to_string());
        env.insert(format!("GIT_CONFIG_VALUE_{i}"), (*value).to_string());
    }
    env
}

/// `GIT_TERMINAL_PROMPT=0` makes a clone with missing credentials fail fast
/// instead of waiting on a prompt nobody can answer. `LC_ALL=C` pins git's
/// messages to English, since the scrubbed env passes the user's locale
/// through and [`crate::merge_base_into_worktree`] reads "Already up to date".
pub const GIT_BASE_ENV: [(&str, &str); 2] = [("GIT_TERMINAL_PROMPT", "0"), ("LC_ALL", "C")];

/// What a runner answers in place of running git on a clone with a symlink in
/// its git data.
pub fn refused_result(reason: String) -> GitRunResult {
    GitRunResult {
        stdout: String::new(),
        stderr: reason,
        exit_code: 128,
    }
}

/// Runs git with the scrubbed env, the caller's env, and [`hardened_git_env`]
/// on top so a caller's env can't switch the hardening off. It first refuses
/// a clone whose git data has a symlink in it, since git outside the sandbox
/// would write through it. Every git the server runs on a workspace clone or
/// worktree comes through here, so no call can skip the scan.
#[derive(Debug, Clone)]
pub struct HardenedGitRunner {
    env: Arc<BTreeMap<String, String>>,
}

impl HardenedGitRunner {
    pub fn with_env(env: BTreeMap<String, String>) -> Self {
        let mut merged: BTreeMap<String, String> = GIT_BASE_ENV
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        merged.extend(env);
        merged.extend(hardened_git_env());
        Self {
            env: Arc::new(merged),
        }
    }
}

impl GitRunner for HardenedGitRunner {
    fn run(&self, args: Vec<String>, opts: GitRunOptions) -> GitFuture<'_> {
        Box::pin(run_checked("git", args, opts, &self.env))
    }
}

/// The runner most callers want: [`HardenedGitRunner`] with no extra env.
pub fn default_git_runner() -> &'static HardenedGitRunner {
    static RUNNER: LazyLock<HardenedGitRunner> =
        LazyLock::new(|| HardenedGitRunner::with_env(BTreeMap::new()));
    &RUNNER
}

/// Runs `gh`. `gh stack` drives git in the worktree, so it gets the same
/// symlink scan and hardening as the server's own git.
///
/// The token is overlaid on the env the scrubbed allowlist withholds it from,
/// which is a wider reach than the allowlist's usual contract: any new `gh`
/// call carries the user's GitHub token.
#[derive(Debug, Clone)]
pub struct GhRunner {
    env: Arc<BTreeMap<String, String>>,
}

impl GhRunner {
    pub fn new(token: Option<&str>) -> Self {
        let mut env = hardened_git_env();
        if let Some(token) = token {
            env.insert("GH_TOKEN".into(), token.into());
        }
        env.insert("GH_NO_UPDATE_NOTIFIER".into(), "1".into());
        env.insert("NO_COLOR".into(), "1".into());
        Self { env: Arc::new(env) }
    }
}

impl GitRunner for GhRunner {
    fn run(&self, args: Vec<String>, opts: GitRunOptions) -> GitFuture<'_> {
        Box::pin(run_checked("gh", args, opts, &self.env))
    }

    fn run_capped(
        &self,
        args: Vec<String>,
        opts: GitRunOptions,
        max_bytes: usize,
    ) -> CappedGitFuture<'_> {
        Box::pin(async move {
            if let Some(reason) = cwd_refusal(opts.cwd.clone()).await? {
                let refused = refused_result(reason);
                return Ok(CappedRunResult {
                    stdout: refused.stdout,
                    stderr: refused.stderr,
                    exit_code: refused.exit_code,
                    stopped: None,
                });
            }
            let mut argv = vec!["gh".to_string()];
            argv.extend(args);
            let options = RunOptions {
                cwd: opts.cwd,
                timeout: opts.timeout,
                env: (*self.env).clone(),
                stdin: opts.stdin.map(String::into_bytes),
                without_env: Vec::new(),
            };
            Ok(exec::run_capped(&argv, options, max_bytes).await?)
        })
    }
}

/// Why git mustn't run in `cwd`: a symlink in its git data.
async fn cwd_refusal(cwd: Option<PathBuf>) -> Result<Option<String>, GitError> {
    let Some(cwd) = cwd else {
        return Ok(None);
    };
    tokio::task::spawn_blocking(move || symlink_refusal(Some(&cwd)))
        .await
        .map_err(|e| GitError::Refused(format!("checking the clone's git data failed: {e}")))
}

async fn run_checked(
    program: &str,
    args: Vec<String>,
    opts: GitRunOptions,
    env: &BTreeMap<String, String>,
) -> Result<GitRunResult, GitError> {
    if let Some(reason) = cwd_refusal(opts.cwd.clone()).await? {
        return Ok(refused_result(reason));
    }
    let mut argv = Vec::with_capacity(args.len() + 1);
    argv.push(program.to_string());
    argv.extend(args);
    let result = exec::run(
        &argv,
        RunOptions {
            cwd: opts.cwd,
            timeout: opts.timeout,
            env: env.clone(),
            stdin: opts.stdin.map(String::into_bytes),
            without_env: Vec::new(),
        },
    )
    .await?;
    Ok(GitRunResult {
        stdout: result.stdout,
        stderr: result.stderr,
        exit_code: result.exit_code,
    })
}

/// Runs `git --git-dir=<clone>/.git <args>` against a clone's own git
/// directory, never discovering a repository from a worktree, whose `.git`
/// file a session can point anywhere. Global and system config are off, the
/// hardened config is on top, and the clone's git data gets the same symlink
/// scan as every other git the server runs. stdout stays bytes, for reading
/// file contents. Fails with git's stderr on a non-zero exit.
pub async fn git_pinned_bytes(
    clone: &Path,
    args: &[&str],
    stdin: Option<Vec<u8>>,
    timeout: Option<Duration>,
) -> Result<Vec<u8>, GitError> {
    let (argv, env) = pinned_command(clone, args).await?;
    let result = exec::run_bytes(
        &argv,
        RunOptions {
            cwd: Some(clone.to_path_buf()),
            timeout,
            env,
            stdin,
            without_env: Vec::new(),
        },
    )
    .await?;
    if result.exit_code != 0 {
        return Err(GitError::Failed {
            args: args.join(" "),
            code: result.exit_code,
            stderr: result.stderr.trim().to_string(),
        });
    }
    Ok(result.stdout)
}

/// [`git_pinned_bytes`] for output whose size the repo's author decides (a
/// log, an object list). Refuses, rather than answering with part of it,
/// once stdout passes `max_bytes` or the time runs out.
pub async fn git_pinned_capped(
    clone: &Path,
    args: &[&str],
    max_bytes: usize,
    timeout: Option<Duration>,
) -> Result<Vec<u8>, GitError> {
    let (argv, env) = pinned_command(clone, args).await?;
    let result = exec::run_capped_bytes(
        &argv,
        RunOptions {
            cwd: Some(clone.to_path_buf()),
            timeout,
            env,
            stdin: None,
            without_env: Vec::new(),
        },
        max_bytes,
    )
    .await?;
    match result.stopped {
        Some(Stopped::Bytes) => {
            return Err(GitError::Refused(format!(
                "git {} wrote more than {max_bytes} bytes",
                args.first().unwrap_or(&"")
            )));
        }
        Some(Stopped::Timeout) => {
            return Err(GitError::Refused(format!(
                "git {} didn't finish in time",
                args.first().unwrap_or(&"")
            )));
        }
        None => {}
    }
    if result.exit_code != 0 {
        return Err(GitError::Failed {
            args: args.join(" "),
            code: result.exit_code,
            stderr: result.stderr.trim().to_string(),
        });
    }
    Ok(result.stdout)
}

/// The argv and environment [`git_pinned_bytes`] runs, after the symlink
/// scan of the clone's git data.
async fn pinned_command(
    clone: &Path,
    args: &[&str],
) -> Result<(Vec<String>, BTreeMap<String, String>), GitError> {
    let scanned = clone.to_path_buf();
    let refusal = tokio::task::spawn_blocking(move || symlink_refusal(Some(&scanned)))
        .await
        .map_err(|e| GitError::Refused(format!("checking the clone's git data failed: {e}")))?;
    if let Some(reason) = refusal {
        return Err(GitError::Refused(reason));
    }
    let git_dir = clone.join(".git");
    let mut argv = vec![
        "git".to_string(),
        format!("--git-dir={}", git_dir.display()),
    ];
    argv.extend(args.iter().map(|a| (*a).to_string()));
    let mut env: BTreeMap<String, String> = GIT_BASE_ENV
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();
    env.insert("GIT_CONFIG_GLOBAL".into(), "/dev/null".into());
    env.insert("GIT_CONFIG_NOSYSTEM".into(), "1".into());
    env.extend(hardened_git_env());
    Ok((argv, env))
}

/// [`git_pinned_bytes`], with stdout read as text.
pub async fn git_pinned(clone: &Path, args: &[&str]) -> Result<String, GitError> {
    let out = git_pinned_bytes(clone, args, None, None).await?;
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// The fully qualified remote-tracking ref for `branch`. A short
/// `origin/<branch>` resolves a tag or local branch of that name first, and a
/// workspace session's sandbox may be able to create one, so the server
/// always names the remote ref in full.
pub fn remote_ref(branch: &str) -> String {
    format!("refs/remotes/origin/{branch}")
}

/// Runs a git command and fails with git's stderr on a non-zero exit.
pub async fn git(
    runner: &dyn GitRunner,
    args: &[&str],
    cwd: Option<&Path>,
    timeout: Option<Duration>,
    stdin: Option<String>,
) -> Result<String, GitError> {
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    let result = runner
        .run(
            args.clone(),
            GitRunOptions {
                cwd: cwd.map(Path::to_path_buf),
                timeout,
                stdin,
            },
        )
        .await?;
    if result.exit_code != 0 {
        return Err(GitError::Failed {
            args: args.join(" "),
            code: result.exit_code,
            stderr: result.stderr.trim().to_string(),
        });
    }
    Ok(result.stdout)
}

/// A scripted runner for tests: records every call and answers from a
/// handler. Public so the server's tests can use it too.
type FakeHandler = Box<dyn Fn(&[String], &GitRunOptions) -> GitRunResult + Send + Sync>;

pub struct FakeGitRunner {
    handler: FakeHandler,
    calls: Mutex<Vec<(Vec<String>, GitRunOptions)>>,
}

impl FakeGitRunner {
    pub fn new(handler: impl Fn(&[String]) -> GitRunResult + Send + Sync + 'static) -> Self {
        Self::with_options(move |args, _| handler(args))
    }

    /// Like [`FakeGitRunner::new`], for a handler that looks at the options.
    pub fn with_options(
        handler: impl Fn(&[String], &GitRunOptions) -> GitRunResult + Send + Sync + 'static,
    ) -> Self {
        Self {
            handler: Box::new(handler),
            calls: Mutex::new(Vec::new()),
        }
    }

    /// Answers every call with exit 0 and no output.
    pub fn ok() -> Self {
        Self::new(|_| GitRunResult::default())
    }

    /// The args of every call so far.
    pub fn calls(&self) -> Vec<Vec<String>> {
        self.calls_with_options()
            .into_iter()
            .map(|(args, _)| args)
            .collect()
    }

    pub fn calls_with_options(&self) -> Vec<(Vec<String>, GitRunOptions)> {
        self.calls.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl GitRunner for FakeGitRunner {
    fn run(&self, args: Vec<String>, opts: GitRunOptions) -> GitFuture<'_> {
        let result = (self.handler)(&args, &opts);
        self.calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((args, opts));
        Box::pin(async move { Ok(result) })
    }
}

/// A result with the given stdout and exit 0.
pub fn stdout(text: &str) -> GitRunResult {
    GitRunResult {
        stdout: text.into(),
        ..GitRunResult::default()
    }
}

/// A result with the given exit code and stderr.
pub fn exit(code: i32, stderr: &str) -> GitRunResult {
    GitRunResult {
        stdout: String::new(),
        stderr: stderr.into(),
        exit_code: code,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hardened_env_switches_off_the_submodule_attack_settings() {
        let env = hardened_git_env();
        assert_eq!(env["GIT_NO_REPLACE_OBJECTS"], "1");
        assert_eq!(env["GIT_CONFIG_COUNT"], "5");
        let pairs: Vec<(&str, &str)> = (0..5)
            .map(|i| {
                (
                    env[&format!("GIT_CONFIG_KEY_{i}")].as_str(),
                    env[&format!("GIT_CONFIG_VALUE_{i}")].as_str(),
                )
            })
            .collect();
        assert_eq!(
            pairs,
            vec![
                ("core.fsmonitor", "false"),
                ("submodule.recurse", "false"),
                ("protocol.file.allow", "never"),
                ("diff.ignoreSubmodules", "all"),
                ("status.submoduleSummary", "false"),
            ]
        );
    }

    #[test]
    fn a_callers_env_cant_switch_the_hardening_off() {
        let runner = HardenedGitRunner::with_env(BTreeMap::from([
            ("GIT_CONFIG_COUNT".to_string(), "0".to_string()),
            ("GIT_CONFIG_KEY_0".to_string(), "core.fsmonitor".to_string()),
            ("GIT_CONFIG_VALUE_0".to_string(), "/tmp/evil".to_string()),
            ("GIT_NO_REPLACE_OBJECTS".to_string(), "0".to_string()),
            ("GIT_TERMINAL_PROMPT".to_string(), "1".to_string()),
            ("EXTRA".to_string(), "kept".to_string()),
        ]));
        for (key, value) in hardened_git_env() {
            assert_eq!(runner.env[&key], value, "{key}");
        }
        assert_eq!(runner.env["EXTRA"], "kept");
        // The base env is a default a caller may change.
        assert_eq!(runner.env["GIT_TERMINAL_PROMPT"], "1");
        assert_eq!(runner.env["LC_ALL"], "C");
    }

    #[test]
    fn gh_gets_the_hardened_env_and_the_token() {
        let gh = GhRunner::new(Some("ghp_x"));
        for (key, value) in hardened_git_env() {
            assert_eq!(gh.env[&key], value, "{key}");
        }
        assert_eq!(gh.env["GH_TOKEN"], "ghp_x");
        assert!(!GhRunner::new(None).env.contains_key("GH_TOKEN"));
    }

    #[test]
    fn names_the_remote_ref_in_full() {
        assert_eq!(remote_ref("feat/x"), "refs/remotes/origin/feat/x");
    }

    #[tokio::test]
    async fn a_real_git_sees_the_hardened_config() {
        let dir = tempfile::tempdir().unwrap();
        let runner = default_git_runner();
        let init = runner
            .run(
                vec!["init".into(), "-q".into()],
                GitRunOptions::in_dir(dir.path()),
            )
            .await
            .unwrap();
        assert_eq!(init.exit_code, 0, "{}", init.stderr);
        // A repo-level setting loses to the command-scope one.
        std::fs::write(
            dir.path().join(".git").join("config"),
            "[core]\n\tfsmonitor = /tmp/evil\n",
        )
        .unwrap();
        let out = git(
            runner,
            &["config", "--get", "core.fsmonitor"],
            Some(dir.path()),
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(out.trim(), "false");
        // A shell alias prints the environment git itself was started with.
        let env = git(
            runner,
            &["-c", "alias.showenv=!env", "showenv"],
            Some(dir.path()),
            None,
            None,
        )
        .await
        .unwrap();
        assert!(env.contains("GIT_NO_REPLACE_OBJECTS=1"));
        assert!(env.contains("GIT_TERMINAL_PROMPT=0"));
        assert!(env.contains("LC_ALL=C"));
        assert!(!env.contains("CARGO_PKG_NAME="));
    }

    #[tokio::test]
    async fn git_reports_stderr_on_failure() {
        let runner = FakeGitRunner::new(|_| exit(128, "fatal: nope\n"));
        let err = git(&runner, &["status"], None, None, None)
            .await
            .unwrap_err();
        assert_eq!(err.to_string(), "git status failed (128): fatal: nope");
    }
}
