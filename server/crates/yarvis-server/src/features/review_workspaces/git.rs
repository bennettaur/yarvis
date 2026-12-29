//! Git operations for review workspaces: one blobless clone per repo, a
//! detached worktree per pull request, and the read-only queries the review UI
//! runs against them (changed files, the tree, file contents by side, per-file
//! diffs).
//!
//! Everything reads commits, never the working tree. The worktree is there for
//! tools that need files on disk (a setup script, code navigation), but what
//! the reviewer is shown comes from the objects at the recorded shas, so
//! nothing a setup script writes can change what a diff says, and a review can
//! start before the checkout has finished.
//!
//! Two runners, because the clone is shared with code the user may have agreed
//! to run (a PR's setup script runs in a worktree whose git dir is this
//! clone's):
//!  - `network` talks to the remote and is the only one that carries the
//!    provider token. It runs clone, fetch, the batched blob downloads, and
//!    the changed-file diff, which is itself a batched download.
//!  - `local` never reaches the network: `GIT_NO_LAZY_FETCH` makes a missing
//!    blob an error instead of a silent fetch, so blobs a read needs are
//!    fetched explicitly, in one narrow call, with `network`.
//!
//! Every runner carries [`yarvis_git::hardened_git_env`] plus
//! [`hardening_config`], and refuses a clone whose git data holds a symlink
//! before git starts.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use uuid::Uuid;
use yarvis_git::exec::{self, CappedRunResult, ExecError, RunBytesResult, RunOptions};
use yarvis_git::{
    GIT_BASE_ENV, GitError, GitFuture, GitRunOptions, GitRunResult, GitRunner, NETWORK_TIMEOUT,
    existing_worktree, git, hardened_git_env, parse_raw_numstat, refused_result, remote_ref,
    split_nul_fields, symlink_refusal,
};

use crate::features::workspaces::files::{MAX_FILE_BYTES, has_control_characters, is_binary};

/// How to authenticate to the provider over https.
#[derive(Clone)]
pub struct GitCredentials {
    pub host: String,
    pub username: String,
    pub token: String,
}

impl std::fmt::Debug for GitCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitCredentials")
            .field("host", &self.host)
            .field("username", &self.username)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Default)]
pub struct ReviewGitOptions {
    pub credentials: Option<GitCredentials>,
    /// Lets tests use a `file://` remote; never set outside them.
    pub allow_file_protocol: bool,
}

/// Which of a review clone's runners an environment is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunnerKind {
    Network,
    Local,
}

/// Configuration applied to every review git command, as command-line config
/// so it outranks anything in the clone's own config. Each line closes a way
/// for config written into the shared clone (by a setup script, say) to act on
/// a later command:
///  - hooks: `core.hooksPath` points at nothing, so no hook runs;
///  - `core.fsmonitor` would run its value as a command on every
///    status/checkout;
///  - `core.askPass` would run a program when credentials are wanted;
///  - `http.sslVerify` and an empty `http.proxy` keep traffic, and the token
///    in it, going straight to the real host over verified TLS;
///  - transports are limited to https and ssh (`ext::` and the like execute
///    commands); `file` is allowed only for tests;
///  - the empty `credential.helper` clears every helper configured elsewhere,
///    so a planted helper can't receive the token and the user's keychain
///    helper can't store it.
///
/// What can't be switched off this way (`include.path`, `url.*.insteadOf`,
/// `filter.*` and similar keys with names of their own) is why the clone's
/// config is also snapshotted and restored around a setup run
/// (`setup_guard`). Diffs also pass `--no-ext-diff --no-textconv`, since
/// `diff.external` and textconv drivers are commands too.
pub fn hardening_config(allow_file_protocol: bool) -> Vec<(String, String)> {
    let mut pairs = vec![
        ("core.hooksPath", "/dev/null"),
        ("core.fsmonitor", "false"),
        ("core.askPass", ""),
        ("http.sslVerify", "true"),
        ("http.proxy", ""),
        ("protocol.allow", "never"),
        ("protocol.https.allow", "always"),
        ("protocol.ssh.allow", "always"),
    ];
    if allow_file_protocol {
        pairs.push(("protocol.file.allow", "always"));
    }
    pairs.push(("credential.helper", ""));
    pairs
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// A credential helper that answers only for `https://<host>`, reading the
/// secret from the environment. git runs a `!`-prefixed helper through the
/// shell with the operation (`get`, `store`, `erase`) as its argument and the
/// request on stdin; everything but a matching `get` is ignored, so the token
/// is never handed to another host and never stored anywhere.
const CREDENTIAL_HELPER: &str = concat!(
    "!f() { ",
    "test \"$1\" = get || exit 0; ",
    "proto=; host=; ",
    "while IFS= read -r line; do ",
    "case \"$line\" in protocol=*) proto=\"${line#protocol=}\";; host=*) host=\"${line#host=}\";; esac; ",
    "done; ",
    "test \"$proto\" = https && test \"$host\" = \"$YARVIS_GIT_HOST\" || exit 0; ",
    "printf 'username=%s\\npassword=%s\\n' \"$YARVIS_GIT_USERNAME\" \"$YARVIS_GIT_TOKEN\"; ",
    "}; f"
);

/// The environment for one runner: the server-wide hardening first, then
/// [`hardening_config`] after it, so where both set a key (`core.fsmonitor`,
/// `protocol.file.allow` in tests) the review value is the one git reads last.
/// With credentials, the helper above is added after the hardening config
/// cleared every other one, and the token rides in the environment only, never
/// in argv or any config file.
pub fn review_git_env(options: &ReviewGitOptions, kind: RunnerKind) -> BTreeMap<String, String> {
    let mut env: BTreeMap<String, String> = GIT_BASE_ENV
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();
    let base = hardened_git_env();
    let base_count: usize = base
        .get("GIT_CONFIG_COUNT")
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    env.extend(base);

    let mut pairs = hardening_config(options.allow_file_protocol);
    let creds = match kind {
        RunnerKind::Network => options.credentials.as_ref(),
        RunnerKind::Local => None,
    };
    if creds.is_some() {
        pairs.push(("credential.helper".into(), CREDENTIAL_HELPER.into()));
    }
    for (i, (key, value)) in pairs.iter().enumerate() {
        env.insert(format!("GIT_CONFIG_KEY_{}", base_count + i), key.clone());
        env.insert(
            format!("GIT_CONFIG_VALUE_{}", base_count + i),
            value.clone(),
        );
    }
    env.insert(
        "GIT_CONFIG_COUNT".into(),
        (base_count + pairs.len()).to_string(),
    );
    if kind == RunnerKind::Local {
        env.insert("GIT_NO_LAZY_FETCH".into(), "1".into());
    }
    if let Some(creds) = creds {
        env.insert("YARVIS_GIT_HOST".into(), creds.host.clone());
        env.insert("YARVIS_GIT_USERNAME".into(), creds.username.clone());
        env.insert("YARVIS_GIT_TOKEN".into(), creds.token.clone());
    }
    env
}

pub type SpawnFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, ExecError>> + Send + 'a>>;

/// Starts processes for the review runners. Injectable so tests can see every
/// command and the environment it ran with.
pub trait Spawner: Send + Sync {
    fn run_bytes(&self, args: Vec<String>, opts: RunOptions) -> SpawnFuture<'_, RunBytesResult>;
    fn run_capped(
        &self,
        args: Vec<String>,
        opts: RunOptions,
        max_bytes: usize,
    ) -> SpawnFuture<'_, CappedRunResult>;
}

/// [`Spawner`] over [`yarvis_git::exec`].
pub struct ExecSpawner;

impl Spawner for ExecSpawner {
    fn run_bytes(&self, args: Vec<String>, opts: RunOptions) -> SpawnFuture<'_, RunBytesResult> {
        Box::pin(async move { exec::run_bytes(&args, opts).await })
    }

    fn run_capped(
        &self,
        args: Vec<String>,
        opts: RunOptions,
        max_bytes: usize,
    ) -> SpawnFuture<'_, CappedRunResult> {
        Box::pin(async move { exec::run_capped(&args, opts, max_bytes).await })
    }
}

/// Reads stdout as bytes; injectable like [`GitRunner`].
pub trait GitBytesRunner: Send + Sync {
    fn run_bytes(
        &self,
        args: Vec<String>,
        opts: GitRunOptions,
    ) -> Pin<Box<dyn Future<Output = Result<RunBytesResult, GitError>> + Send + '_>>;
}

/// Runs a git command whose output is cut off at a byte cap or a timeout
/// rather than failing (a search, a diff of a huge generated file).
pub trait CappedGitRunner: Send + Sync {
    fn run_capped(
        &self,
        args: Vec<String>,
        cwd: PathBuf,
        timeout: Duration,
        max_bytes: usize,
    ) -> Pin<Box<dyn Future<Output = Result<CappedRunResult, GitError>> + Send + '_>>;
}

/// One review runner: its environment, and the spawner it starts git with.
struct ReviewRunner {
    env: Arc<BTreeMap<String, String>>,
    spawner: Arc<dyn Spawner>,
}

impl ReviewRunner {
    fn options(&self, opts: GitRunOptions) -> RunOptions {
        RunOptions {
            cwd: opts.cwd,
            timeout: opts.timeout,
            env: (*self.env).clone(),
            stdin: opts.stdin.map(String::into_bytes),
            without_env: Vec::new(),
        }
    }
}

/// Why git must not run in `cwd`, checked off the async runtime.
async fn refusal(cwd: Option<PathBuf>) -> Result<Option<String>, GitError> {
    let Some(cwd) = cwd else { return Ok(None) };
    tokio::task::spawn_blocking(move || symlink_refusal(Some(&cwd)))
        .await
        .map_err(|e| GitError::Refused(format!("checking the clone's git data failed: {e}")))
}

fn argv(args: Vec<String>) -> Vec<String> {
    let mut argv = Vec::with_capacity(args.len() + 1);
    argv.push("git".to_string());
    argv.extend(args);
    argv
}

impl GitRunner for ReviewRunner {
    fn run(&self, args: Vec<String>, opts: GitRunOptions) -> GitFuture<'_> {
        Box::pin(async move {
            if let Some(reason) = refusal(opts.cwd.clone()).await? {
                return Ok(refused_result(reason));
            }
            let result = self
                .spawner
                .run_bytes(argv(args), self.options(opts))
                .await?;
            Ok(GitRunResult {
                stdout: String::from_utf8_lossy(&result.stdout).into_owned(),
                stderr: result.stderr,
                exit_code: result.exit_code,
            })
        })
    }
}

impl GitBytesRunner for ReviewRunner {
    fn run_bytes(
        &self,
        args: Vec<String>,
        opts: GitRunOptions,
    ) -> Pin<Box<dyn Future<Output = Result<RunBytesResult, GitError>> + Send + '_>> {
        Box::pin(async move {
            if let Some(reason) = refusal(opts.cwd.clone()).await? {
                return Ok(RunBytesResult {
                    stdout: Vec::new(),
                    stderr: reason,
                    exit_code: 128,
                });
            }
            Ok(self
                .spawner
                .run_bytes(argv(args), self.options(opts))
                .await?)
        })
    }
}

impl CappedGitRunner for ReviewRunner {
    fn run_capped(
        &self,
        args: Vec<String>,
        cwd: PathBuf,
        timeout: Duration,
        max_bytes: usize,
    ) -> Pin<Box<dyn Future<Output = Result<CappedRunResult, GitError>> + Send + '_>> {
        Box::pin(async move {
            if let Some(reason) = refusal(Some(cwd.clone())).await? {
                return Ok(CappedRunResult {
                    stdout: String::new(),
                    stderr: reason,
                    exit_code: 128,
                    stopped: None,
                });
            }
            let opts = GitRunOptions {
                cwd: Some(cwd),
                timeout: Some(timeout),
                stdin: None,
            };
            Ok(self
                .spawner
                .run_capped(argv(args), self.options(opts), max_bytes)
                .await?)
        })
    }
}

/// The runners for one review clone; see the module comment for which is
/// which. Cheap to clone.
#[derive(Clone)]
pub struct ReviewGit {
    pub network: Arc<dyn GitRunner>,
    pub local: Arc<dyn GitRunner>,
    pub bytes: Arc<dyn GitBytesRunner>,
    /// Local, with output cut off at a byte cap or a timeout rather than
    /// failing (a search).
    pub search: Arc<dyn CappedGitRunner>,
}

/// Builds the runners for a review clone.
pub fn review_git(options: &ReviewGitOptions) -> ReviewGit {
    review_git_with(options, Arc::new(ExecSpawner))
}

/// [`review_git`] with the process spawner given, for tests.
pub fn review_git_with(options: &ReviewGitOptions, spawner: Arc<dyn Spawner>) -> ReviewGit {
    let network = Arc::new(ReviewRunner {
        env: Arc::new(review_git_env(options, RunnerKind::Network)),
        spawner: spawner.clone(),
    });
    let local = Arc::new(ReviewRunner {
        env: Arc::new(review_git_env(options, RunnerKind::Local)),
        spawner,
    });
    ReviewGit {
        network,
        local: local.clone(),
        bytes: local.clone(),
        search: local,
    }
}

/// What this module's functions fail with.
#[derive(Debug, thiserror::Error)]
pub enum ReviewGitError {
    #[error(transparent)]
    Git(#[from] GitError),
    #[error(transparent)]
    UnsafePath(#[from] UnsafePathError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Other(String),
}

/// Makes sure a blobless clone of `url` exists at `clone_path` with `origin`
/// pointing at `url`. Not shallow: a review diffs against the merge-base,
/// which can be any distance back. Commits and trees come down now; file
/// contents arrive when fetched. The URL is re-pointed when it changed (a repo
/// registered after its first review switches to the registered remote).
pub async fn ensure_review_clone(
    runners: &ReviewGit,
    url: &str,
    clone_path: &Path,
) -> Result<(), ReviewGitError> {
    if !tokio::fs::try_exists(clone_path.join(".git"))
        .await
        .unwrap_or(false)
    {
        if let Some(parent) = clone_path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let path = clone_path.to_string_lossy();
        git(
            &*runners.network,
            &[
                "clone",
                "--filter=blob:none",
                "--no-checkout",
                "--",
                url,
                &path,
            ],
            None,
            Some(NETWORK_TIMEOUT),
            None,
        )
        .await?;
        return Ok(());
    }
    let current = git(
        &*runners.local,
        &["remote", "get-url", "origin"],
        Some(clone_path),
        None,
        None,
    )
    .await?;
    if current.trim() != url {
        git(
            &*runners.local,
            &["remote", "set-url", "origin", url],
            Some(clone_path),
            None,
            None,
        )
        .await?;
    }
    Ok(())
}

/// Where a pull request's head comes from, which differs by provider and by
/// fork.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeadSource {
    /// A ref whose tip *is* the head: GitHub's `refs/pull/<n>/head`, or a
    /// branch.
    Ref(String),
    /// Azure's `refs/pull/<id>/merge`, whose second parent is the source
    /// commit.
    MergeParent(String),
}

/// The local ref a pull request's fetched head (or merge commit) is kept
/// under.
fn local_pr_ref(pr_number: i64, kind: &str) -> String {
    format!("refs/yarvis-review/pr-{pr_number}/{kind}")
}

/// The refspecs that bring down a pull request's head and its base branch.
pub fn pr_fetch_refspecs(pr_number: i64, head: &HeadSource, base_branch: &str) -> [String; 2] {
    let (source, kind) = match head {
        HeadSource::Ref(r) => (r, "head"),
        HeadSource::MergeParent(r) => (r, "merge"),
    };
    [
        format!("+{source}:{}", local_pr_ref(pr_number, kind)),
        format!("+refs/heads/{base_branch}:{}", remote_ref(base_branch)),
    ]
}

/// The commits a review diffs: the PR's head, the base tip, and their
/// merge-base.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrShas {
    pub head_sha: String,
    pub base_sha: String,
    pub merge_base_sha: String,
}

/// Fetches a pull request's head and base into the review clone and resolves
/// the three commits a review reads. Fetching the head by its pull ref rather
/// than by branch is what makes a fork's PR reviewable: the ref lives in the
/// target repo even though the branch doesn't.
pub async fn fetch_pr(
    runners: &ReviewGit,
    clone_path: &Path,
    pr_number: i64,
    head: &HeadSource,
    base_branch: &str,
) -> Result<PrShas, ReviewGitError> {
    let [head_spec, base_spec] = pr_fetch_refspecs(pr_number, head, base_branch);
    git(
        &*runners.network,
        &["fetch", "--no-tags", "origin", &head_spec, &base_spec],
        Some(clone_path),
        Some(NETWORK_TIMEOUT),
        None,
    )
    .await?;
    let head_rev = match head {
        HeadSource::Ref(_) => local_pr_ref(pr_number, "head"),
        HeadSource::MergeParent(_) => format!("{}^2", local_pr_ref(pr_number, "merge")),
    };
    shas_of(runners, clone_path, &head_rev, base_branch).await
}

/// Where a coding session's commit is kept in the review clone while it is
/// reviewed.
fn draft_ref(id: Uuid) -> String {
    format!("refs/yarvis-review/draft-{id}/head")
}

/// Brings a commit no remote has yet into the review clone, from the clone a
/// coding session works in, with its base branch as the remote has it now.
pub async fn fetch_draft(
    runners: &ReviewGit,
    clone_path: &Path,
    source_clone: &Path,
    id: Uuid,
    head_sha: &str,
    base_branch: &str,
) -> Result<PrShas, ReviewGitError> {
    let base = remote_ref(base_branch);
    git(
        &*runners.network,
        &[
            "fetch",
            "--no-tags",
            "origin",
            &format!("+refs/heads/{base_branch}:{base}"),
        ],
        Some(clone_path),
        Some(NETWORK_TIMEOUT),
        None,
    )
    .await?;
    if let Some(reason) = refusal(Some(source_clone.to_path_buf())).await? {
        return Err(ReviewGitError::Other(reason));
    }
    let head_ref = draft_ref(id);
    // The source sends deltas against blobs this blobless clone may lack, so
    // git has to be able to fetch those from the remote.
    git(
        &*runners.network,
        &[
            "-c",
            "protocol.file.allow=always",
            "fetch",
            "--no-tags",
            "--no-recurse-submodules",
            "--no-write-fetch-head",
            "--",
            &source_clone.to_string_lossy(),
            &format!("+{head_sha}:{head_ref}"),
        ],
        Some(clone_path),
        Some(NETWORK_TIMEOUT),
        None,
    )
    .await?;
    shas_of(runners, clone_path, &head_ref, base_branch).await
}

/// Lets git collect a reviewed draft's commit again.
pub async fn drop_draft(runners: &ReviewGit, clone_path: &Path, id: Uuid) -> Result<(), GitError> {
    git(
        &*runners.local,
        &["update-ref", "-d", &draft_ref(id)],
        Some(clone_path),
        None,
        None,
    )
    .await
    .map(|_| ())
}

/// The three commits a review of `head_rev` against `base_branch` reads.
async fn shas_of(
    runners: &ReviewGit,
    clone_path: &Path,
    head_rev: &str,
    base_branch: &str,
) -> Result<PrShas, ReviewGitError> {
    let head_sha = rev_parse(&*runners.local, clone_path, head_rev).await?;
    let base_sha = rev_parse(&*runners.local, clone_path, &remote_ref(base_branch)).await?;
    let merge_base = runners
        .local
        .run(
            vec!["merge-base".into(), base_sha.clone(), head_sha.clone()],
            GitRunOptions::in_dir(clone_path),
        )
        .await?;
    let merge_base_sha = merge_base.stdout.trim().to_string();
    if merge_base.exit_code != 0 || merge_base_sha.is_empty() {
        return Err(ReviewGitError::Other(
            "the pull request shares no history with its base branch".into(),
        ));
    }
    Ok(PrShas {
        head_sha,
        base_sha,
        merge_base_sha,
    })
}

async fn rev_parse(runner: &dyn GitRunner, cwd: &Path, rev: &str) -> Result<String, GitError> {
    let spec = format!("{rev}^{{commit}}");
    Ok(git(
        runner,
        &["rev-parse", "--verify", "--quiet", &spec],
        Some(cwd),
        None,
        None,
    )
    .await?
    .trim()
    .to_string())
}

/// Downloads blobs by id in one request, the way git's own lazy fetch does,
/// but on purpose and with the credentials only this call carries.
pub async fn fetch_blobs(
    runners: &ReviewGit,
    clone_path: &Path,
    oids: &[String],
) -> Result<(), GitError> {
    if oids.is_empty() {
        return Ok(());
    }
    git(
        &*runners.network,
        &[
            "-c",
            "fetch.negotiationAlgorithm=noop",
            "fetch",
            "origin",
            "--no-tags",
            "--no-write-fetch-head",
            "--recurse-submodules=no",
            "--filter=blob:none",
            "--stdin",
        ],
        Some(clone_path),
        Some(NETWORK_TIMEOUT),
        Some(format!("{}\n", oids.join("\n"))),
    )
    .await?;
    Ok(())
}

/// Downloads every blob in the tree at `sha` that the clone doesn't have yet.
pub async fn prefetch_tree(
    runners: &ReviewGit,
    clone_path: &Path,
    sha: &str,
) -> Result<(), GitError> {
    // `--missing=print` lists what is absent instead of fetching it;
    // `--no-walk` keeps this to the one commit's tree.
    let out = git(
        &*runners.local,
        &["rev-list", "--objects", "--no-walk", "--missing=print", sha],
        Some(clone_path),
        None,
        None,
    )
    .await?;
    let missing: Vec<String> = out
        .lines()
        .filter_map(|line| line.strip_prefix('?'))
        .map(|oid| oid.trim().to_string())
        .collect();
    fetch_blobs(runners, clone_path, &missing).await
}

/// Registers a detached worktree at `worktree_path` without checking anything
/// out, unless one is already there. Only this touches the clone's worktree
/// list; the slow part, the checkout, is [`checkout_worktree`], which the
/// caller runs without holding the clone.
pub async fn register_worktree(
    runner: &dyn GitRunner,
    clone_path: &Path,
    worktree_path: &Path,
    sha: &str,
) -> Result<(), ReviewGitError> {
    if existing_worktree(runner, clone_path, worktree_path)
        .await?
        .is_some()
    {
        return Ok(());
    }
    if let Some(parent) = worktree_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let path = worktree_path.to_string_lossy();
    git(
        runner,
        &[
            "worktree",
            "add",
            "--no-checkout",
            "--detach",
            "--",
            &path,
            sha,
        ],
        Some(clone_path),
        None,
        None,
    )
    .await?;
    Ok(())
}

/// Checks the worktree out at `sha`. Forced: this checkout is for reading,
/// and a setup script that rewrote a lockfile must not stop a refresh.
/// Untracked files (installed dependencies) are left alone so a refresh
/// doesn't undo the setup. Local only: run [`prefetch_tree`] first.
pub async fn checkout_worktree(
    runner: &dyn GitRunner,
    worktree_path: &Path,
    sha: &str,
) -> Result<(), GitError> {
    git(
        runner,
        &["checkout", "--force", "--detach", sha],
        Some(worktree_path),
        Some(NETWORK_TIMEOUT),
        None,
    )
    .await?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ChangeStatus {
    Added,
    Modified,
    Deleted,
    Renamed,
}

impl ChangeStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Modified => "modified",
            Self::Deleted => "deleted",
            Self::Renamed => "renamed",
        }
    }

    /// From git's status letter. Copies aren't detected (`-M` only), but a
    /// new file that came from another is still an addition as far as a
    /// reviewer is concerned.
    fn from_code(code: &str) -> Self {
        match code.chars().next() {
            Some('A') | Some('C') => Self::Added,
            Some('D') => Self::Deleted,
            Some('R') => Self::Renamed,
            _ => Self::Modified,
        }
    }
}

/// A changed file plus the blob sizes a diff request is checked against.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangedFileWithSizes {
    pub path: String,
    /// Where a renamed file came from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    pub status: ChangeStatus,
    pub additions: u64,
    pub deletions: u64,
    /// git reported no line counts, i.e. it treats the file as binary.
    pub binary: bool,
    /// Bytes on the base side; 0 for an added file.
    pub old_size: u64,
    /// Bytes on the head side; 0 for a deleted file.
    pub new_size: u64,
}

/// Flags every diff here passes, so no configured program runs on a diff and
/// no submodule is read.
const SAFE_DIFF_FLAGS: [&str; 3] = ["--no-ext-diff", "--no-textconv", "--ignore-submodules=all"];

fn is_null_oid(oid: &str) -> bool {
    !oid.is_empty() && oid.bytes().all(|b| b == b'0')
}

/// Every file the pull request changes, `from..to` (merge-base to head), with
/// no cap on how many. One `diff --raw --numstat` gives the kind of change,
/// the line counts and both sides' blob ids. On a blobless clone that same
/// diff is what downloads every changed blob, both sides, in a single batched
/// fetch, which is why it runs on the network runner, and why every file and
/// diff the reviewer opens afterwards can be read locally.
pub async fn changed_files_between(
    runners: &ReviewGit,
    clone_path: &Path,
    from: &str,
    to: &str,
) -> Result<Vec<ChangedFileWithSizes>, GitError> {
    let range = format!("{from}..{to}");
    let mut args: Vec<&str> = vec!["diff"];
    args.extend(SAFE_DIFF_FLAGS);
    args.extend(["--raw", "--numstat", "-z", "-M", "--no-abbrev", &range]);
    let out = git(
        &*runners.network,
        &args,
        Some(clone_path),
        Some(NETWORK_TIMEOUT),
        None,
    )
    .await?;
    let records = parse_raw_numstat(&out);
    let oids: Vec<String> = records
        .iter()
        .flat_map(|r| [r.old_oid.as_deref(), r.new_oid.as_deref()])
        .flatten()
        .filter(|o| !o.is_empty() && !is_null_oid(o))
        .map(str::to_string)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let sizes = blob_sizes(&*runners.local, clone_path, &oids).await?;
    let size_of = |oid: &Option<String>| {
        oid.as_ref()
            .and_then(|o| sizes.get(o).copied())
            .unwrap_or(0)
    };
    let mut files: Vec<ChangedFileWithSizes> = records
        .iter()
        .map(|r| ChangedFileWithSizes {
            path: r.path.clone(),
            old_path: r.old_path.clone().filter(|_| r.code.starts_with('R')),
            status: ChangeStatus::from_code(&r.code),
            additions: r.additions,
            deletions: r.deletions,
            binary: r.binary,
            old_size: size_of(&r.old_oid),
            new_size: size_of(&r.new_oid),
        })
        .collect();
    files.sort_by(|a, b| compare_paths(&a.path, &b.path));
    Ok(files)
}

/// Where a submodule was added, moved to another commit or removed between
/// `from` and `to`. [`changed_files_between`] leaves these out.
pub async fn changed_submodules_between(
    runner: &dyn GitRunner,
    clone_path: &Path,
    from: &str,
    to: &str,
) -> Result<Vec<String>, GitError> {
    const SUBMODULE: &str = "160000";
    let args = [
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        // Unlike in `SAFE_DIFF_FLAGS`, submodules are wanted here. Comparing
        // two commits never looks inside one.
        "--ignore-submodules=none",
        "--no-renames",
        "--raw",
        "-z",
        from,
        to,
    ];
    let out = git(runner, &args, Some(clone_path), None, None).await?;
    let fields: Vec<&str> = out.split_terminator('\0').collect();
    Ok(fields
        .as_chunks::<2>()
        .0
        .iter()
        .filter(|[entry, _]| {
            let mut modes = entry.trim_start_matches(':').split(' ').take(2);
            modes.any(|mode| mode == SUBMODULE)
        })
        .map(|[_, path]| path.to_string())
        .collect())
}

/// Orders paths the way `localeCompare` does for the ASCII paths repos hold:
/// case-insensitively first, so `README.md` sits among the `r`s.
pub fn compare_paths(a: &str, b: &str) -> std::cmp::Ordering {
    a.to_lowercase()
        .cmp(&b.to_lowercase())
        .then_with(|| b.cmp(a))
}

/// Sizes of blobs, in one `cat-file --batch-check` (they are local by now).
async fn blob_sizes(
    runner: &dyn GitRunner,
    clone_path: &Path,
    oids: &[String],
) -> Result<HashMap<String, u64>, GitError> {
    if oids.is_empty() {
        return Ok(HashMap::new());
    }
    let out = git(
        runner,
        &["cat-file", "--batch-check=%(objectname) %(objectsize)"],
        Some(clone_path),
        None,
        Some(format!("{}\n", oids.join("\n"))),
    )
    .await?;
    Ok(out
        .lines()
        .filter_map(|line| {
            let mut parts = line.split(' ');
            let oid = parts.next()?;
            let size = parts.next()?;
            if oid.is_empty() || size.is_empty() || !size.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            Some((oid.to_string(), size.parse().ok()?))
        })
        .collect())
}

/// Every file path in the tree at `sha`.
pub async fn tree_paths(
    runner: &dyn GitRunner,
    clone_path: &Path,
    sha: &str,
) -> Result<Vec<String>, GitError> {
    let out = git(
        runner,
        &["ls-tree", "-r", "-z", "--name-only", sha],
        Some(clone_path),
        None,
        None,
    )
    .await?;
    Ok(split_nul_fields(&out)
        .into_iter()
        .map(str::to_string)
        .collect())
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid path: {0}")]
pub struct UnsafePathError(String);

impl UnsafePathError {
    fn new(path: &str) -> Self {
        let shown: String = path.chars().take(200).collect();
        Self(serde_json::to_string(&shown).unwrap_or_default())
    }
}

/// Fails unless `path` is a plain repo-relative path: no absolute paths, no
/// empty, `.` or `..` segments, no control characters. Reads go through git's
/// object database rather than the filesystem, so this is about refusing a
/// request that can't name a real tree entry, not containment on disk; but a
/// path that passes here is also one that can never climb out of a worktree.
pub fn assert_safe_repo_path(path: &str) -> Result<(), UnsafePathError> {
    if path.is_empty()
        || path.encode_utf16().count() > 4096
        || has_control_characters(path)
        || path.starts_with('/')
    {
        return Err(UnsafePathError::new(path));
    }
    if path
        .split('/')
        .any(|segment| segment.is_empty() || segment == "." || segment == "..")
    {
        return Err(UnsafePathError::new(path));
    }
    Ok(())
}

/// One entry of `git ls-tree -l`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeEntry {
    pub mode: String,
    pub kind: String,
    pub object: String,
    /// `None` for entries git reports no size for (trees, submodules).
    pub size: Option<u64>,
    pub path: String,
}

/// Parses `git ls-tree -z -l` output.
pub fn parse_tree_entries(out: &str) -> Vec<TreeEntry> {
    split_nul_fields(out)
        .into_iter()
        .filter_map(|record| {
            let (meta, path) = record.split_once('\t')?;
            let mut parts = meta.split_whitespace();
            let mode = parts.next()?;
            let kind = parts.next()?;
            let object = parts.next()?;
            let size = parts
                .next()
                .filter(|s| *s != "-")
                .and_then(|s| s.parse().ok());
            Some(TreeEntry {
                mode: mode.into(),
                kind: kind.into(),
                object: object.into(),
                size,
                path: path.into(),
            })
        })
        .collect()
}

/// The tree entry at exactly `path` in `sha`, or `None` when there is none.
/// `--literal-pathspecs` keeps a `*` or `:(glob)` in a requested path from
/// matching anything but a file of that literal name. Trees are always local
/// in a blobless clone.
async fn tree_entry(
    runner: &dyn GitRunner,
    clone_path: &Path,
    sha: &str,
    path: &str,
) -> Result<Option<TreeEntry>, GitError> {
    let out = git(
        runner,
        &[
            "--literal-pathspecs",
            "ls-tree",
            "-z",
            "--full-tree",
            sha,
            "--",
            path,
        ],
        Some(clone_path),
        None,
        None,
    )
    .await?;
    Ok(parse_tree_entries(&out)
        .into_iter()
        .find(|entry| entry.path == path))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileAtSide {
    pub content: String,
    pub binary: bool,
    pub too_large: bool,
    /// Bytes in the file, whether or not its content was returned.
    pub size: u64,
}

async fn has_blob(runners: &ReviewGit, clone_path: &Path, object: &str) -> Result<bool, GitError> {
    let present = runners
        .local
        .run(
            vec!["cat-file".into(), "-e".into(), object.into()],
            GitRunOptions::in_dir(clone_path),
        )
        .await?;
    Ok(present.exit_code == 0)
}

/// The regular file at `path` in commit `sha`, whole, and whether it is
/// executable. `None` when there is none: a symlink or submodule isn't one.
pub async fn read_whole_file(
    runners: &ReviewGit,
    clone_path: &Path,
    sha: &str,
    path: &str,
) -> Result<Option<(Vec<u8>, bool)>, ReviewGitError> {
    assert_safe_repo_path(path)?;
    let Some(entry) = tree_entry(&*runners.local, clone_path, sha, path)
        .await?
        .filter(|entry| entry.mode.starts_with("100"))
    else {
        return Ok(None);
    };
    if !has_blob(runners, clone_path, &entry.object).await? {
        fetch_blobs(runners, clone_path, std::slice::from_ref(&entry.object)).await?;
    }
    let read = runners
        .bytes
        .run_bytes(
            vec!["cat-file".into(), "blob".into(), entry.object.clone()],
            GitRunOptions::in_dir(clone_path),
        )
        .await?;
    if read.exit_code != 0 {
        return Err(ReviewGitError::Other(format!(
            "git cat-file failed ({}): {}",
            read.exit_code,
            read.stderr.trim()
        )));
    }
    Ok(Some((read.stdout, entry.mode == "100755")))
}

/// The contents of `path` at commit `sha`, or `None` when the tree has no
/// file there. Only blobs are read: a directory or submodule at that path is
/// "not a file". A blob the clone doesn't have yet (any file the PR didn't
/// change) is fetched by id first, the one network call a read can make,
/// unless `fetch_missing` is false, which reads a missing blob as no file.
/// Anything over `max_bytes` comes back `too_large` with no content. A file is
/// binary when git would say so (a NUL near the start) or when it isn't valid
/// UTF-8, which the editor couldn't show faithfully anyway.
pub async fn read_file_at(
    runners: &ReviewGit,
    clone_path: &Path,
    sha: &str,
    path: &str,
    max_bytes: u64,
    fetch_missing: bool,
) -> Result<Option<FileAtSide>, ReviewGitError> {
    assert_safe_repo_path(path)?;
    let Some(entry) = tree_entry(&*runners.local, clone_path, sha, path).await? else {
        return Ok(None);
    };
    if entry.kind != "blob" {
        return Ok(None);
    }
    if !has_blob(runners, clone_path, &entry.object).await? {
        if !fetch_missing {
            return Ok(None);
        }
        fetch_blobs(runners, clone_path, std::slice::from_ref(&entry.object)).await?;
    }
    let size_out = git(
        &*runners.local,
        &["cat-file", "-s", &entry.object],
        Some(clone_path),
        None,
        None,
    )
    .await?;
    let size: u64 = size_out
        .trim()
        .parse()
        .map_err(|_| ReviewGitError::Other(format!("git cat-file -s answered {size_out:?}")))?;
    if size > max_bytes {
        return Ok(Some(FileAtSide {
            content: String::new(),
            binary: false,
            too_large: true,
            size,
        }));
    }
    let result = runners
        .bytes
        .run_bytes(
            vec!["cat-file".into(), "blob".into(), entry.object.clone()],
            GitRunOptions::in_dir(clone_path),
        )
        .await?;
    if result.exit_code != 0 {
        return Err(ReviewGitError::Other(format!(
            "git cat-file failed ({}): {}",
            result.exit_code,
            result.stderr.trim()
        )));
    }
    let binary = FileAtSide {
        content: String::new(),
        binary: true,
        too_large: false,
        size,
    };
    if is_binary(&result.stdout) {
        return Ok(Some(binary));
    }
    Ok(Some(match String::from_utf8(result.stdout) {
        Ok(content) => FileAtSide {
            content,
            binary: false,
            too_large: false,
            size,
        },
        Err(_) => binary,
    }))
}

/// [`read_file_at`] with the editor's size cap, fetching a missing blob.
pub async fn read_file(
    runners: &ReviewGit,
    clone_path: &Path,
    sha: &str,
    path: &str,
) -> Result<Option<FileAtSide>, ReviewGitError> {
    read_file_at(runners, clone_path, sha, path, MAX_FILE_BYTES, true).await
}

/// The unified patch for one file between two commits. Passing the old path
/// too keeps a rename a rename: with only the new path as the pathspec, git
/// can't see the other half and reports a whole-file addition. Local: the
/// changed-file listing that the caller checks the path against has already
/// downloaded both sides.
pub async fn file_diff_between(
    runner: &dyn GitRunner,
    clone_path: &Path,
    from: &str,
    to: &str,
    path: &str,
    old_path: Option<&str>,
) -> Result<String, ReviewGitError> {
    let args = file_diff_args(from, to, path, old_path)?;
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    Ok(git(runner, &args, Some(clone_path), None, None).await?)
}

fn file_diff_args(
    from: &str,
    to: &str,
    path: &str,
    old_path: Option<&str>,
) -> Result<Vec<String>, UnsafePathError> {
    assert_safe_repo_path(path)?;
    if let Some(old) = old_path {
        assert_safe_repo_path(old)?;
    }
    let mut args: Vec<String> = vec!["--literal-pathspecs".into(), "diff".into()];
    args.extend(SAFE_DIFF_FLAGS.map(String::from));
    args.extend(["-M".into(), format!("{from}..{to}"), "--".into()]);
    match old_path {
        Some(old) if !old.is_empty() && old != path => {
            args.push(old.into());
            args.push(path.into());
        }
        _ => args.push(path.into()),
    }
    Ok(args)
}

const GENERATED_ATTRIBUTES: [&str; 2] = ["linguist-generated", "linguist-vendored"];

/// Which of `paths` the `.gitattributes` files at commit `sha` mark generated
/// or vendored. Read from the commit (`--source`), not a checkout, so the
/// caller decides whose word counts: the merge-base's, which a PR can't edit.
/// On the network runner, since a blobless clone may not have that commit's
/// `.gitattributes` yet.
pub async fn generated_by_attributes(
    runner: &dyn GitRunner,
    clone_path: &Path,
    sha: &str,
    paths: &[String],
) -> Result<BTreeSet<String>, GitError> {
    let mut marked = BTreeSet::new();
    if paths.is_empty() {
        return Ok(marked);
    }
    let source = format!("--source={sha}");
    let mut args = vec!["check-attr", &source, "-z", "--stdin"];
    args.extend(GENERATED_ATTRIBUTES);
    let mut stdin = paths.join("\0");
    stdin.push('\0');
    let out = git(
        runner,
        &args,
        Some(clone_path),
        Some(NETWORK_TIMEOUT),
        Some(stdin),
    )
    .await?;
    let fields: Vec<&str> = out.split('\0').collect();
    let mut i = 0;
    while i + 2 < fields.len() {
        if matches!(fields[i + 2], "set" | "true") {
            marked.insert(fields[i].to_string());
        }
        i += 3;
    }
    Ok(marked)
}

/// How long one capped file diff may take; a multi-megabyte generated file
/// takes a few seconds.
const CAPPED_DIFF_TIMEOUT: Duration = Duration::from_secs(60);

/// A patch read up to a byte cap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CappedPatch {
    pub patch: String,
    /// False when the output reached the cap or the time ran out; the patch is
    /// then what had arrived, cut at a line.
    pub complete: bool,
}

/// [`file_diff_between`], read only up to `max_bytes`: for a reader of every
/// changed file, where one generated file's diff can run to hundreds of
/// megabytes.
#[allow(clippy::too_many_arguments)]
pub async fn file_diff_capped(
    runner: &dyn CappedGitRunner,
    clone_path: &Path,
    from: &str,
    to: &str,
    path: &str,
    old_path: Option<&str>,
    max_bytes: usize,
) -> Result<CappedPatch, ReviewGitError> {
    let args = file_diff_args(from, to, path, old_path)?;
    let result = runner
        .run_capped(
            args.clone(),
            clone_path.to_path_buf(),
            CAPPED_DIFF_TIMEOUT,
            max_bytes,
        )
        .await?;
    if result.stopped.is_none() && result.exit_code != 0 {
        return Err(ReviewGitError::Other(format!(
            "git {} failed ({}): {}",
            args.join(" "),
            result.exit_code,
            result.stderr.trim()
        )));
    }
    Ok(CappedPatch {
        complete: result.stopped.is_none(),
        patch: result.stdout,
    })
}

#[cfg(test)]
#[path = "git_fixture.rs"]
pub(crate) mod fixture;

#[cfg(test)]
#[path = "git_tests.rs"]
mod integration_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_tree_entries_reads_mode_type_object_size_and_a_path_with_spaces() {
        let out = [
            "100644 blob abc123     42\tdir/a file.txt",
            "160000 commit def456       -\tsub",
            "",
        ]
        .join("\0");
        assert_eq!(
            parse_tree_entries(&out),
            vec![
                TreeEntry {
                    mode: "100644".into(),
                    kind: "blob".into(),
                    object: "abc123".into(),
                    size: Some(42),
                    path: "dir/a file.txt".into(),
                },
                TreeEntry {
                    mode: "160000".into(),
                    kind: "commit".into(),
                    object: "def456".into(),
                    size: None,
                    path: "sub".into(),
                },
            ]
        );
    }

    #[test]
    fn pr_fetch_refspecs_maps_the_pr_head_and_the_base_branch_to_local_refs() {
        assert_eq!(
            pr_fetch_refspecs(7, &HeadSource::Ref("refs/pull/7/head".into()), "main"),
            [
                "+refs/pull/7/head:refs/yarvis-review/pr-7/head",
                "+refs/heads/main:refs/remotes/origin/main",
            ]
        );
        assert_eq!(
            pr_fetch_refspecs(
                9,
                &HeadSource::MergeParent("refs/pull/9/merge".into()),
                "release/1"
            ),
            [
                "+refs/pull/9/merge:refs/yarvis-review/pr-9/merge",
                "+refs/heads/release/1:refs/remotes/origin/release/1",
            ]
        );
    }

    #[test]
    fn assert_safe_repo_path_accepts_plain_paths() {
        for p in ["src/a.ts", "a b/c.d", ".github/workflows/ci.yml", "x..y"] {
            assert!(assert_safe_repo_path(p).is_ok(), "{p}");
        }
    }

    #[test]
    fn assert_safe_repo_path_refuses_the_rest() {
        for p in [
            "",
            "/etc/passwd",
            "../x",
            "a/../../b",
            "a//b",
            "./a",
            "a/",
            "a\0b",
            "a\nb",
        ] {
            let err = assert_safe_repo_path(p).unwrap_err();
            assert!(err.to_string().contains("invalid path"), "{p}");
        }
    }

    #[test]
    fn local_runners_never_carry_the_token_and_never_fetch_lazily() {
        let options = ReviewGitOptions {
            credentials: Some(GitCredentials {
                host: "example.com".into(),
                username: "u".into(),
                token: "tok".into(),
            }),
            allow_file_protocol: false,
        };
        let local = review_git_env(&options, RunnerKind::Local);
        assert!(!local.contains_key("YARVIS_GIT_TOKEN"));
        assert_eq!(local["GIT_NO_LAZY_FETCH"], "1");
        let network = review_git_env(&options, RunnerKind::Network);
        assert_eq!(network["YARVIS_GIT_TOKEN"], "tok");
        assert!(!network.contains_key("GIT_NO_LAZY_FETCH"));
    }

    #[test]
    fn the_env_holds_the_server_hardening_and_the_review_hardening() {
        let env = review_git_env(&ReviewGitOptions::default(), RunnerKind::Local);
        let pairs = config_pairs(&env);
        for (key, value) in hardened_git_env()
            .iter()
            .filter(|(k, _)| k.starts_with("GIT_CONFIG_KEY_"))
            .map(|(k, v)| (v.clone(), env[&k.replace("KEY", "VALUE")].clone()))
        {
            assert!(pairs.contains(&(key.clone(), value.clone())), "{key}");
        }
        for pair in hardening_config(false) {
            assert!(pairs.contains(&pair), "{pair:?}");
        }
        assert_eq!(env["GIT_NO_REPLACE_OBJECTS"], "1");
    }

    /// The `GIT_CONFIG_*` pairs in an environment, in order.
    pub(crate) fn config_pairs(env: &BTreeMap<String, String>) -> Vec<(String, String)> {
        let count: usize = env["GIT_CONFIG_COUNT"].parse().unwrap();
        (0..count)
            .map(|i| {
                (
                    env[&format!("GIT_CONFIG_KEY_{i}")].clone(),
                    env[&format!("GIT_CONFIG_VALUE_{i}")].clone(),
                )
            })
            .collect()
    }

    #[test]
    fn paths_sort_case_insensitively() {
        let mut paths = vec!["src/a.ts", "README.md", "big.txt", "docs/x"];
        paths.sort_by(|a, b| compare_paths(a, b));
        assert_eq!(paths, vec!["big.txt", "docs/x", "README.md", "src/a.ts"]);
    }
}
