//! What the PR reviewer reads. The PR's head and base commits come from
//! GitHub or Azure DevOps. They are fetched from the remote into a bare repo the server
//! keeps for the factory, one per repo, beside `settings.json`: never the
//! repo's primary clone, whose object store every workspace session may
//! write. Git doesn't re-hash an object it reads, so a session that
//! overwrote one could show the reviewer a different tree under the same
//! commit. The snapshot repo is in no sandbox's write grants, isn't in a
//! workspace folder and borrows no objects from the clone. The head commit
//! is exported, read-only, into the review's context folder, and its diff
//! is taken against where it left the base, whole for the reviewer and file by
//! file for its blind readers.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio::process::Command;
use yarvis_forge::types::pr::{PrHead, is_commit_sha};
use yarvis_git::runner::{GitRunner, git};

use super::floor::{
    Change, FloorInput, LOCKFILES, app_flag, binary_paths, case_clashes, changed_files_text,
    parse_raw,
};
use super::reviewer::{CHANGES_FILE, DIFF_FILE, EXPORT_DIR};
use crate::AppState;
use crate::features::review_workspaces::patch_files::{
    BoxError, PatchRead, PatchSource, PatchText, bulk_kind,
};
use crate::features::review_workspaces::since_review::count_changes;
use crate::features::workspaces::integrity::{check_before_write, describe_findings};

/// About a sixth of the reviewer's context. Past it, the reviewer reads the
/// rest from the export and a person is asked to look.
pub const MAX_DIFF_BYTES: usize = 120_000;
/// One fetch brings the head and the base. The first for a repo downloads
/// its whole history, so it gets longer than a routine fetch.
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(8 * 60);
/// For the archive and for unpacking it, each.
const EXPORT_TIMEOUT: Duration = Duration::from_secs(120);
/// A head commit whose files total more than this isn't exported: the
/// review fails rather than read part of it.
const MAX_EXPORT_BYTES: u64 = 512 * 1024 * 1024;

/// The lock every fetch into `repo_id`'s snapshot repo holds.
pub fn snapshot_lock(repo_id: uuid::Uuid) -> String {
    format!("factory-snapshot:{repo_id}")
}

/// Where the snapshot repo keeps container run `run_id`'s PR branch, for
/// its publishes.
pub fn published_ref(run_id: uuid::Uuid) -> String {
    format!("refs/factory/published/{run_id}")
}

/// The server-owned bare repo the factory reviews `repo_id`'s PRs from,
/// beside `settings.json` like the server's other state. Its git data is the
/// folder's `.git`, so the runner's symlink scan covers it.
pub fn snapshot_repo(state: &AppState, repo_id: uuid::Uuid) -> PathBuf {
    state
        .settings
        .path()
        .parent()
        .unwrap_or(Path::new("."))
        .join("factory")
        .join("snapshots")
        .join(repo_id.to_string())
}

/// What the snapshot needs about the build's repo: the server-owned repo it
/// reads, the remote it fetches from, the branch the run targets, and the
/// primary clone and builder's worktree the integrity check looks at.
pub struct Checkout<'a> {
    pub repo: &'a Path,
    pub remote_url: &'a str,
    pub target_branch: &'a str,
    /// The repo's `protected_paths`.
    pub protected_paths: &'a [String],
    pub clone: &'a Path,
    pub worktree: &'a Path,
    /// The build workspace's `code_in_container`, read from the database:
    /// there is no host checkout to check for tampering.
    pub code_in_container: bool,
    /// The lock fetches into `repo` take.
    pub repo_lock: String,
}
/// What the review read: which commit, and the app's reason a person must
/// look, if any.
pub struct Snapshot {
    pub head_sha: String,
    pub diff_truncated: bool,
    pub app_flag: Option<String>,
    /// Every path in the head commit's tree, those the export left out included.
    pub files: Vec<String>,
    /// Each changed file, its patch read when it is written out.
    pub sources: Vec<PatchSource>,
}

/// Settings that would make git run a program or read attributes from
/// outside the commits it is given. The attribute source is git's empty
/// tree, standing in for every `.gitattributes`, so nothing the PR commits
/// can hide a diff, drop or rewrite a file in the export, or name a filter
/// for git to run. No sandbox can write the repo's config, so these are a
/// second line. The ssh command and credential helpers are left alone:
/// they come from the user's global config, and the fetch needs them.
const HARDENING: [&str; 8] = [
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.attributesFile=/dev/null",
    "--bare",
    "--attr-source=4b825dc642cb6eb9a060e54bf8d69288fbee4904",
];

/// Runs git on the snapshot repo with no work tree. `--git-dir` names it
/// outright, and the repo folder is the working directory so the runner's
/// symlink scan covers it.
pub(crate) async fn run_git(
    runner: &dyn GitRunner,
    repo: &Path,
    args: &[&str],
    timeout: Option<Duration>,
) -> Result<String, String> {
    let git_dir = format!("--git-dir={}", repo.join(".git").display());
    let mut all: Vec<&str> = vec![&git_dir];
    all.extend_from_slice(&HARDENING);
    all.extend_from_slice(args);
    git(runner, &all, Some(repo), timeout, None)
        .await
        .map_err(|e| e.to_string())
}

/// A branch name safe to hand git as a refspec: no option, no refspec syntax.
pub fn checked_branch(branch: &str) -> Result<&str, String> {
    let bad = branch.is_empty()
        || branch.starts_with('-')
        || branch.chars().any(|c| {
            c.is_whitespace() || c.is_control() || matches!(c, ':' | '^' | '~' | '?' | '*' | '[')
        });
    if bad {
        return Err("one of the PR's branches has a name git can't be given".into());
    }
    Ok(branch)
}

/// Checks the repo has `sha` as a commit.
async fn has_commit(runner: &dyn GitRunner, repo: &Path, sha: &str) -> Result<bool, String> {
    let commit = format!("{sha}^{{commit}}");
    let found = run_git(runner, repo, &["rev-parse", "--verify", &commit], None).await?;
    Ok(found.trim() == sha)
}

/// Fetches `branch` of `repo_id`'s repo into its snapshot repo, and returns
/// the commit it is at.
pub(crate) async fn fetch_branch(
    state: &AppState,
    repo_id: uuid::Uuid,
    remote_url: &str,
    branch: &str,
) -> Result<String, String> {
    let branch = checked_branch(branch)?;
    if remote_url.is_empty() || remote_url.starts_with('-') {
        return Err("the repo has no remote URL git can be given".into());
    }
    let runner = state.workspaces.git();
    let repo = snapshot_repo(state, repo_id);
    let _lock = state
        .workspaces
        .repo_locks()
        .lock(&snapshot_lock(repo_id))
        .await;
    ensure_repo(runner, &repo).await?;
    let fetched = format!("refs/factory/base/{branch}");
    let spec = format!("+refs/heads/{branch}:{fetched}");
    run_git(
        runner,
        &repo,
        &[
            "fetch",
            "--no-tags",
            "--no-recurse-submodules",
            "--",
            remote_url,
            &spec,
        ],
        Some(FETCH_TIMEOUT),
    )
    .await
    .map_err(|e| format!("couldn't fetch {branch} from the remote: {e}"))?;
    let commit = format!("{fetched}^{{commit}}");
    let sha = run_git(runner, &repo, &["rev-parse", "--verify", &commit], None).await?;
    Ok(sha.trim().to_string())
}

/// Fetches the PR's head and base into the snapshot repo, writes the
/// changed-file list, the diff and an export of the head commit into
/// `context`, and works out the app's own reason a person must look. Refused
/// while the build's clone or worktree shows signs of tampering, and when
/// the PR targets a branch other than the run's.
pub async fn take(
    state: &AppState,
    checkout: &Checkout<'_>,
    pr_number: i32,
    head: &PrHead,
    context: &Path,
) -> Result<Snapshot, String> {
    if !is_commit_sha(&head.head_sha) || !is_commit_sha(&head.base_sha) {
        return Err("the PR has no usable head or base commit".into());
    }
    if head.base_ref != checkout.target_branch {
        return Err(format!(
            "the PR targets {} rather than the run's branch, {}",
            head.base_ref, checkout.target_branch
        ));
    }
    let sha = head.head_sha.as_str();
    let base_sha = head.base_sha.as_str();
    let base_branch = checked_branch(&head.base_ref)?;
    let head_ref = checked_branch(&head.head_ref)?;
    if checkout.remote_url.is_empty() || checkout.remote_url.starts_with('-') {
        return Err("the repo has no remote URL git can be given".into());
    }
    let runner = state.workspaces.git();
    let repo = checkout.repo;

    let findings = if checkout.code_in_container {
        Vec::new()
    } else {
        check_before_write(runner, checkout.clone, checkout.worktree).await
    };
    if !findings.is_empty() {
        return Err(format!(
            "the build's checkout shows signs of tampering: {}",
            describe_findings(&findings)
        ));
    }

    {
        let _lock = state
            .workspaces
            .repo_locks()
            .lock(&checkout.repo_lock)
            .await;
        ensure_repo(runner, repo).await?;
        let pull = format!("+{head_ref}:refs/factory/pull/{pr_number}");
        let base_spec = format!("+refs/heads/{base_branch}:refs/factory/base/{base_branch}");
        run_git(
            runner,
            repo,
            &[
                "fetch",
                "--no-tags",
                "--no-recurse-submodules",
                "--",
                checkout.remote_url,
                &pull,
                &base_spec,
            ],
            Some(FETCH_TIMEOUT),
        )
        .await
        .map_err(|e| format!("couldn't fetch the PR from the remote: {e}"))?;
    }
    if !has_commit(runner, repo, sha)
        .await
        .map_err(|e| format!("the PR's head commit wasn't fetched: {e}"))?
    {
        return Err("the fetched PR head isn't the commit the PR names".into());
    }
    if !has_commit(runner, repo, base_sha)
        .await
        .map_err(|e| format!("the PR's base commit wasn't fetched: {e}"))?
    {
        return Err("the fetched base isn't the commit the PR names".into());
    }
    let base = run_git(runner, repo, &["merge-base", base_sha, sha], None)
        .await
        .map_err(|e| format!("couldn't find where the PR left {base_branch}: {e}"))?
        .trim()
        .to_string();

    // Commit to commit, with no work tree, so submodules are only entries:
    // listing them is how a bump is seen.
    let raw = run_git(
        runner,
        repo,
        &[
            "diff",
            "--no-color",
            "--no-ext-diff",
            "-M",
            "--raw",
            "-z",
            &base,
            sha,
        ],
        None,
    )
    .await
    .map_err(|e| format!("couldn't list the PR's changed files: {e}"))?;
    let changes = parse_raw(&raw);
    std::fs::write(context.join(CHANGES_FILE), changed_files_text(&changes))
        .map_err(|e| format!("couldn't write the changed-file list: {e}"))?;
    let numstat = run_git(
        runner,
        repo,
        &[
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "-M",
            "--numstat",
            "-z",
            &base,
            sha,
        ],
        None,
    )
    .await
    .map_err(|e| format!("couldn't count the PR's changes: {e}"))?;
    let binary = binary_paths(&numstat);

    let excludes: Vec<String> = LOCKFILES
        .iter()
        .map(|name| format!(":(exclude,glob,icase)**/{name}"))
        .collect();
    let mut body = vec![
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--ignore-submodules=all",
        "-M",
        &base,
        sha,
        "--",
        ".",
    ];
    body.extend(excludes.iter().map(String::as_str));
    // The runner hands back all of stdout at once, so the cap applies after
    // the read.
    let mut text = run_git(runner, repo, &body, None)
        .await
        .map_err(|e| format!("couldn't read the PR's diff: {e}"))?;
    let diff_truncated = text.len() > MAX_DIFF_BYTES;
    if diff_truncated {
        let mut cut = MAX_DIFF_BYTES;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
    }
    std::fs::write(context.join(DIFF_FILE), &text)
        .map_err(|e| format!("couldn't write the PR's diff: {e}"))?;

    let tree = export(runner, repo, sha, context).await?;
    // Every review fetches the PR again, so its ref has done its job. The
    // objects go when git next collects garbage.
    {
        let _lock = state
            .workspaces
            .repo_locks()
            .lock(&checkout.repo_lock)
            .await;
        let pull_ref = format!("refs/factory/pull/{pr_number}");
        if let Err(e) = run_git(runner, repo, &["update-ref", "-d", &pull_ref], None).await {
            tracing::warn!("[factory] couldn't drop {pull_ref} from the snapshot repo: {e}");
        }
    }
    let case_clashes = case_clashes(tree.paths.iter().map(String::as_str));
    let app_flag = app_flag(&FloorInput {
        changes: &changes,
        protected: checkout.protected_paths,
        binary: &binary,
        case_clashes: &case_clashes,
        diff_truncated,
    });
    let sources = changes
        .iter()
        .map(|change| {
            let binary = binary.contains(&change.new);
            patch_source(
                state.workspaces.git_arc(),
                repo,
                (&base, sha),
                change,
                binary,
            )
        })
        .collect();
    Ok(Snapshot {
        head_sha: sha.to_string(),
        diff_truncated,
        app_flag,
        files: tree.paths,
        sources,
    })
}

/// One changed file for the blind readers. `range` is where the PR left its
/// base, then its head.
fn patch_source(
    runner: Arc<dyn GitRunner>,
    repo: &Path,
    range: (&str, &str),
    change: &Change,
    binary: bool,
) -> PatchSource {
    let status = match change.status {
        'A' => "added",
        'D' => "deleted",
        'R' => "renamed",
        'C' => "copied",
        _ => "modified",
    };
    let old_path = (change.old != change.new).then(|| change.old.clone());
    let read: PatchRead = {
        let (repo, path, old_path) = (repo.to_path_buf(), change.new.clone(), old_path.clone());
        let (base, head) = (range.0.to_string(), range.1.to_string());
        Arc::new(move || {
            let (runner, repo) = (runner.clone(), repo.clone());
            let (base, head) = (base.clone(), head.clone());
            let paths: Vec<String> = [Some(&path), old_path.as_ref()]
                .into_iter()
                .flatten()
                .map(|path| format!(":(literal){path}"))
                .collect();
            Box::pin(async move {
                file_patch(&*runner, &repo, (&base, &head), &paths)
                    .await
                    .map_err(BoxError::from)
            })
        })
    };
    PatchSource {
        path: change.new.clone(),
        old_path,
        status: status.into(),
        additions: 0,
        deletions: 0,
        binary,
        unavailable: None,
        skim: skim(change),
        marked_by_pr: false,
        read,
    }
}

/// The kind of bulk a changed file is, which nobody reads line by line.
fn skim(change: &Change) -> Option<String> {
    let bulk = |path: &str| bulk_kind(path, &BTreeSet::new(), true);
    let is_lockfile = |path: &str| {
        let name = path.rsplit('/').next().unwrap_or_default();
        LOCKFILES.iter().any(|l| l.eq_ignore_ascii_case(name)) || bulk(path) == Some("lockfile")
    };
    // Both names, or code could be moved to a lockfile's name to hide it.
    if is_lockfile(&change.old) && is_lockfile(&change.new) {
        return Some("lockfile".into());
    }
    // A file the PR adds, moves or copies may hold code of its own, minified or not.
    if matches!(change.status, 'A' | 'R' | 'C') {
        return None;
    }
    bulk(&change.new).map(Into::into)
}

/// The patch of the file at `paths`, its old path included when it moved.
async fn file_patch(
    runner: &dyn GitRunner,
    repo: &Path,
    (base, head): (&str, &str),
    paths: &[String],
) -> Result<PatchText, String> {
    let mut args = vec![
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--ignore-submodules=all",
        "-M",
        base,
        head,
        "--",
    ];
    args.extend(paths.iter().map(String::as_str));
    let patch = run_git(runner, repo, &args, None)
        .await
        .map_err(|e| format!("couldn't read a changed file's diff: {e}"))?;
    let (additions, deletions) = count_changes(&patch);
    Ok(PatchText {
        patch,
        complete: true,
        additions: Some(additions),
        deletions: Some(deletions),
    })
}

/// Makes the snapshot repo on first use: an empty bare repo that borrows no
/// objects from anywhere.
pub(crate) async fn ensure_repo(runner: &dyn GitRunner, repo: &Path) -> Result<(), String> {
    if repo.join(".git").join("HEAD").is_file() {
        return Ok(());
    }
    std::fs::create_dir_all(repo).map_err(|e| format!("couldn't make the snapshot repo: {e}"))?;
    let git_dir = repo.join(".git").to_string_lossy().into_owned();
    git(
        runner,
        &["init", "--bare", "--quiet", &git_dir],
        Some(repo),
        None,
        None,
    )
    .await
    .map(|_| ())
    .map_err(|e| format!("couldn't make the snapshot repo: {e}"))
}

/// What the head's tree holds, from `ls-tree -r -l -z`: the total size of
/// its files, and its symlinks, which the export leaves out.
pub(crate) struct TreeListing {
    bytes: u64,
    links: Vec<String>,
    /// Every path, links and submodules included.
    paths: Vec<String>,
}

fn parse_tree_listing(listing: &str) -> TreeListing {
    let mut out = TreeListing {
        bytes: 0,
        links: Vec::new(),
        paths: Vec::new(),
    };
    for entry in listing.split('\0').filter(|e| !e.is_empty()) {
        let Some((meta, path)) = entry.split_once('\t') else {
            continue;
        };
        let mut fields = meta.split_whitespace();
        let mode = fields.next().unwrap_or("");
        let size = fields
            .nth(2)
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        out.paths.push(path.to_string());
        if mode == "120000" {
            out.links.push(path.to_string());
        } else {
            out.bytes += size;
        }
    }
    out
}

/// Writes the files of commit `sha` into `context/EXPORT_DIR`, with no git
/// data and no symlinks, so the reviewer reads exactly that commit and
/// nothing a link could point it at. Links are left out of the archive
/// rather than removed after unpacking, so tar never writes through one (on
/// a case-insensitive disk, a link `A` and a file `a/x`). The tree is sized
/// first, so one past the cap is never written. `--worktree-attributes`
/// makes the archive take attributes from the empty-tree source too; without
/// it, archive reads the commit's own `.gitattributes`, filters included.
pub(crate) async fn export(
    runner: &dyn GitRunner,
    repo: &Path,
    sha: &str,
    context: &Path,
) -> Result<TreeListing, String> {
    let listing = run_git(runner, repo, &["ls-tree", "-r", "-l", "-z", sha], None)
        .await
        .map_err(|e| format!("couldn't list the PR's head: {e}"))?;
    let tree = parse_tree_listing(&listing);
    if tree.bytes > MAX_EXPORT_BYTES {
        return Err(format!(
            "the PR's head is too big to export ({} MB, past {} MB)",
            tree.bytes / 1024 / 1024,
            MAX_EXPORT_BYTES / 1024 / 1024
        ));
    }
    let archive = context.join("export.tar");
    let archive_path = archive.to_string_lossy().into_owned();
    let skip: Vec<String> = tree
        .links
        .iter()
        .map(|path| format!(":(exclude,literal){path}"))
        .collect();
    let mut args = vec![
        "archive",
        "--worktree-attributes",
        "--format=tar",
        "-o",
        &archive_path,
        sha,
        "--",
        ".",
    ];
    args.extend(skip.iter().map(String::as_str));
    run_git(runner, repo, &args, Some(EXPORT_TIMEOUT))
        .await
        .map_err(|e| format!("couldn't export the PR's head: {e}"))?;
    let size = std::fs::metadata(&archive)
        .map_err(|e| format!("couldn't read the export: {e}"))?
        .len();
    if size > MAX_EXPORT_BYTES + MAX_EXPORT_BYTES / 8 {
        return Err("the PR's head export came out bigger than its files".into());
    }
    let dir = context.join(EXPORT_DIR);
    std::fs::create_dir(&dir).map_err(|e| format!("couldn't make the export folder: {e}"))?;
    let unpack = Command::new("tar")
        .args(["-x", "--no-same-owner", "--no-same-permissions", "-f"])
        .arg(&archive)
        .arg("-C")
        .arg(&dir)
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(EXPORT_TIMEOUT, unpack)
        .await
        .map_err(|_| "unpacking the PR's head timed out".to_string())?
        .map_err(|e| format!("couldn't unpack the PR's head: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "couldn't unpack the PR's head: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    std::fs::remove_file(&archive).map_err(|e| format!("couldn't clear the archive: {e}"))?;
    remove_symlinks(&dir).map_err(|e| format!("couldn't clear links from the export: {e}"))?;
    Ok(tree)
}

fn remove_symlinks(dir: &Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        let meta = std::fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            std::fs::remove_file(&path)?;
        } else if meta.is_dir() {
            remove_symlinks(&path)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use yarvis_git::runner::HardenedGitRunner;

    use super::*;

    fn git_in(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    #[tokio::test]
    async fn each_changed_file_has_a_patch_of_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        git_in(repo, &["init", "-q"]);
        std::fs::write(repo.join("old.rs"), "one\ntwo\nthree\nfour\n").unwrap();
        std::fs::write(repo.join("a*.rs"), "a\n").unwrap();
        std::fs::write(repo.join("ab.rs"), "b\n").unwrap();
        git_in(repo, &["add", "."]);
        git_in(repo, &["commit", "-qm", "base"]);
        let base = git_in(repo, &["rev-parse", "HEAD"]);
        std::fs::remove_file(repo.join("old.rs")).unwrap();
        std::fs::write(repo.join("new.rs"), "one\ntwo\nthree\nfive\nsix\n").unwrap();
        std::fs::write(repo.join("a*.rs"), "aa\n").unwrap();
        std::fs::write(repo.join("ab.rs"), "bb\n").unwrap();
        git_in(repo, &["add", "-A"]);
        git_in(repo, &["commit", "-qm", "head"]);
        let head = git_in(repo, &["rev-parse", "HEAD"]);

        let raw = git_in(repo, &["diff", "-M", "--raw", "-z", &base, &head]);
        let mut patches = Vec::new();
        for change in parse_raw(&raw) {
            let runner = Arc::new(HardenedGitRunner::with_env(BTreeMap::new()));
            let source = patch_source(runner, repo, (&base, &head), &change, false);
            let text = (source.read)().await.unwrap();
            assert_eq!(text.patch.matches("diff --git").count(), 1, "{text:?}");
            patches.push((source, text));
        }
        let (moved, text) = patches.iter().find(|(s, _)| s.path == "new.rs").unwrap();
        assert_eq!(moved.status, "renamed");
        assert_eq!(moved.old_path.as_deref(), Some("old.rs"));
        assert_eq!((text.additions, text.deletions), (Some(2), Some(1)));
        // A name git would read as a pattern names only itself.
        let (_, starred) = patches.iter().find(|(s, _)| s.path == "a*.rs").unwrap();
        assert!(starred.patch.contains("+aa"), "{starred:?}");
        assert!(!starred.patch.contains("+bb"), "{starred:?}");
    }

    #[test]
    fn only_bulk_the_base_already_had_is_skimmed() {
        let kind = |status: &str, path: &str| {
            let moved = status.starts_with(['R', 'C']);
            let from = if moved { "src/lib.js\0" } else { "" };
            let raw = format!(":100644 100644 a b {status}\0{from}{path}\0");
            skim(&parse_raw(&raw)[0])
        };
        assert_eq!(kind("M", "app/uv.lock").as_deref(), Some("lockfile"));
        assert_eq!(kind("M", "vendor/lib.js").as_deref(), Some("vendored"));
        assert_eq!(kind("A", "vendor/lib.js"), None);
        assert_eq!(kind("R90", "vendor/lib.js"), None);
        assert_eq!(kind("M", "web/a.min.js").as_deref(), Some("minified"));
        for status in ["A", "R90", "C90"] {
            assert_eq!(kind(status, "web/a.min.js"), None, "{status}");
        }
        assert_eq!(kind("A", "app/uv.lock").as_deref(), Some("lockfile"));
        assert_eq!(kind("R90", "app/uv.lock"), None);
        assert_eq!(kind("M", "src/lib.js"), None);
    }

    #[test]
    fn a_base_branch_git_could_misread_is_refused() {
        assert!(checked_branch("main").is_ok());
        assert!(checked_branch("release/1.2").is_ok());
        for bad in ["", "-x", "a:b", "a b", "a^", "a*"] {
            assert!(checked_branch(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_tree_listing_totals_file_sizes_and_lists_links() {
        let listing = "100644 blob aa       10\ta/f\0\
                       120000 blob bb        9\tlink\0\
                       160000 commit cc       -\tvendor/lib\0\
                       100755 blob dd       32\twe ird\tname\0";
        let tree = parse_tree_listing(listing);
        assert_eq!(tree.bytes, 42);
        assert_eq!(tree.links, ["link"]);
    }

    #[test]
    fn links_are_removed_from_an_export() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/a.rs"), "a").unwrap();
        std::os::unix::fs::symlink("/etc/hosts", dir.path().join("src/hosts")).unwrap();
        std::os::unix::fs::symlink("/etc", dir.path().join("etc")).unwrap();
        remove_symlinks(dir.path()).unwrap();
        assert!(dir.path().join("src/a.rs").exists());
        assert!(std::fs::symlink_metadata(dir.path().join("src/hosts")).is_err());
        assert!(std::fs::symlink_metadata(dir.path().join("etc")).is_err());
    }
}
