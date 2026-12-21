//! What a workspace's Claude Code sandbox may write in each repo's clone.
//!
//! A worktree's git data lives in its repo's primary clone under `.repos/`,
//! outside the workspace folder the sandbox is limited to, so without these
//! every commit, rebase and push leaves the sandbox and asks the user. The
//! clone is shared by every workspace on that repo, and its `.git` decides
//! what git runs, so the grant is no wider than this workspace's own commits
//! need: its worktrees' admin directories, the object store, and each
//! worktree's branch and that branch's remote-tracking ref, which a push
//! updates. A worktree is the workspace's own, or one Yarvis added for it. A
//! fetch that would update other remote-tracking refs asks. Everything that
//! can make git run code, or change what another workspace's git sees, is
//! denied even where an allowed path covers it. The server's own git refuses
//! a clone with a symlink in any of these places (`yarvis_git::symlink_refusal`),
//! since it runs outside the sandbox and would write through one.

use std::collections::HashSet;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use regex::Regex;
use std::sync::LazyLock;
use yarvis_git::canonical_path;

/// One worktree of a workspace, as the sandbox needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxRepo {
    /// The repo's primary clone, whose `.git` every worktree of the repo shares.
    pub clone_path: PathBuf,
    /// The branch this worktree commits to.
    pub branch: String,
    /// This worktree's directory under `.git/worktrees`, or `None` when it
    /// couldn't be matched.
    pub admin_name: Option<String>,
}

/// A name git might give a worktree's admin directory, and nothing that
/// climbs out of it.
fn is_safe_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment != "."
        && segment != ".."
        && segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Branch names become paths under `refs/heads`, so every segment must be a
/// plain one.
pub fn is_safe_branch(branch: &str) -> bool {
    branch.split('/').all(is_safe_segment) && !branch.ends_with(".lock")
}

/// The admin directory under `<clone>/.git/worktrees` whose `gitdir` file
/// points back at this worktree. Matched from the admin side because a session
/// can rewrite the worktree's own `.git` file, but not the admin directory's
/// `gitdir`, which the sandbox is denied. `None` when none, or more than one,
/// matches, and when the worktree path is itself a symlink, which could stand
/// in for another workspace's worktree.
pub fn resolve_admin_name(clone_path: &Path, worktree_path: &Path) -> Option<String> {
    match std::fs::symlink_metadata(worktree_path) {
        Ok(meta) if !meta.file_type().is_symlink() => {}
        _ => return None,
    }
    let admin_root = clone_path.join(".git").join("worktrees");
    let entries = std::fs::read_dir(&admin_root).ok()?;
    let target = canonical_path(worktree_path);
    let mut matches = entries.filter_map(Result::ok).filter_map(|entry| {
        let name = entry.file_name().into_string().ok()?;
        if !is_safe_segment(&name) {
            return None;
        }
        let git_file = std::fs::read_to_string(admin_root.join(&name).join("gitdir")).ok()?;
        let parent = Path::new(git_file.trim()).parent()?;
        (canonical_path(parent) == target).then_some(name)
    });
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

/// Checks that a worktree's `.git` is a regular file naming the admin
/// directory git itself lists for it ([`resolve_admin_name`], read from the
/// clone's side). A session can rewrite that file to point git at a folder of
/// its own, whose config and hooks the next unsandboxed git would run.
pub fn check_worktree_git_file(clone_path: &Path, worktree_path: &Path) -> Result<(), String> {
    let git_file = worktree_path.join(".git");
    let refused = |why: &str| Err(format!("{}: {why}", git_file.display()));
    // One descriptor, opened without following a link or blocking on a fifo,
    // so what is checked is what is read.
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&git_file);
    let file = match file {
        Ok(file) if file.metadata().is_ok_and(|meta| meta.is_file()) => file,
        Ok(_) => return refused("isn't a regular file"),
        Err(e) => return refused(&e.to_string()),
    };
    let Some(admin) = resolve_admin_name(clone_path, worktree_path) else {
        return refused("git lists no worktree here");
    };
    let expected = canonical_path(&clone_path.join(".git").join("worktrees").join(admin));
    let mut text = String::new();
    // A gitfile is one short line; more than this isn't one git wrote.
    if let Err(e) = file.take(4096).read_to_string(&mut text) {
        return refused(&e.to_string());
    }
    let named = text
        .lines()
        .find_map(|line| line.strip_prefix("gitdir:"))
        .map(str::trim)
        .filter(|rest| !rest.is_empty());
    match named {
        Some(named) if canonical_path(&worktree_path.join(named)) == expected => Ok(()),
        _ => refused(&format!("doesn't name {}", expected.display())),
    }
}

fn git_dir(repo: &SandboxRepo) -> String {
    format!("{}/.git", repo.clone_path.display())
}

/// The sandbox's `allowWrite` entries for these repos.
pub fn sandbox_allow_write(repos: &[SandboxRepo]) -> Vec<String> {
    unique(repos.iter().flat_map(|repo| {
        let git = git_dir(repo);
        let mut paths = vec![format!("{git}/objects")];
        let branch = &repo.branch;
        if is_safe_branch(branch) {
            // Only the folders' leaves: a session that could create entries
            // beside them could plant a symlink for a later fetch to write
            // through.
            paths.extend([
                format!("{git}/refs/heads/{branch}"),
                format!("{git}/refs/heads/{branch}.lock"),
                format!("{git}/logs/refs/heads/{branch}"),
                format!("{git}/refs/remotes/origin/{branch}"),
                format!("{git}/refs/remotes/origin/{branch}.lock"),
                format!("{git}/logs/refs/remotes/origin/{branch}"),
            ]);
        }
        if let Some(admin) = repo.admin_name.as_deref().filter(|a| is_safe_segment(a)) {
            paths.push(format!("{git}/worktrees/{admin}"));
        }
        paths
    }))
}

/// The sandbox's `denyWrite` entries for these repos: what decides which
/// program git runs (config, hooks, submodule git directories), where it looks
/// for the repo (`commondir`, a worktree's `gitdir`), and what every workspace
/// sees (replaced objects, packed refs, the shared excludes, and tags, which
/// outrank remote-tracking refs when git resolves a short name like
/// `origin/main`, so a fetch that brings a new tag asks). The locks are denied
/// too, so git fails to take one rather than leaving it behind. Packing refs
/// therefore fails inside the sandbox; git does that as housekeeping after a
/// commit and reports it without failing the commit.
pub fn sandbox_deny_write(repos: &[SandboxRepo]) -> Vec<String> {
    const CLONE_DENIED: [&str; 11] = [
        "config",
        "config.lock",
        "hooks",
        "commondir",
        "modules",
        "info",
        "refs/replace",
        "refs/tags",
        "objects/info",
        "packed-refs",
        "packed-refs.lock",
    ];
    const ADMIN_DENIED: [&str; 4] = ["commondir", "gitdir", "config.worktree", "modules"];
    unique(repos.iter().flat_map(|repo| {
        let git = git_dir(repo);
        let mut paths: Vec<String> = CLONE_DENIED.iter().map(|p| format!("{git}/{p}")).collect();
        if let Some(admin) = repo.admin_name.as_deref().filter(|a| is_safe_segment(a)) {
            paths.extend(
                ADMIN_DENIED
                    .iter()
                    .map(|p| format!("{git}/worktrees/{admin}/{p}")),
            );
        }
        paths
    }))
}

/// Two worktrees of one clone share its object store and its denied paths;
/// each is listed once, in first-seen order.
fn unique(paths: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    paths
        .into_iter()
        .filter(|p| seen.insert(p.clone()))
        .collect()
}

/// What a path Yarvis writes into the sandbox lists looks like, after the
/// clone's `/.repos/<name>/`. A user's own entry never has this shape unless
/// they wrote one of these exact paths themselves. The first two are what an
/// earlier version granted.
static OUR_SUFFIXES: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"^\.git$",
        r"^\.claude/worktrees$",
        r"^\.git/(objects|objects/info|refs/remotes|logs/refs/remotes|refs/tags|refs/replace)$",
        r"^\.git/(config|config\.lock|hooks|commondir|modules|info|packed-refs|packed-refs\.lock)$",
        r"^\.git/(refs|logs/refs)/(heads|remotes/origin)/.+$",
        r"^\.git/worktrees/[^/]+(/(commondir|gitdir|config\.worktree|modules))?$",
    ]
    .iter()
    .map(|p| Regex::new(p).expect("sandbox suffix pattern"))
    .collect()
});

/// The path after the first `/.repos/<name>/` in an entry.
static REPOS_SUFFIX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"/\.repos/[^/]+/(.+)$").expect("repos suffix pattern"));

/// True for a sandbox list entry Yarvis wrote for some repo clone.
pub fn is_our_sandbox_entry(entry: &serde_json::Value) -> bool {
    let Some(entry) = entry.as_str() else {
        return false;
    };
    let Some(suffix) = REPOS_SUFFIX.captures(entry).and_then(|c| c.get(1)) else {
        return false;
    };
    OUR_SUFFIXES.iter().any(|re| re.is_match(suffix.as_str()))
}

/// Creates the directories the branch's loose refs and reflogs live in, for
/// the branch and its remote-tracking ref. The sandbox may write those files
/// but not create the folders above them, and packing refs removes a folder
/// once it empties, so without this a commit or push from inside the sandbox
/// couldn't write them.
pub fn ensure_branch_ref_dirs(repo: &SandboxRepo) -> std::io::Result<()> {
    if !is_safe_branch(&repo.branch) {
        return Ok(());
    }
    let git = repo.clone_path.join(".git");
    if !git.exists() {
        return Ok(());
    }
    for base in [
        "refs/heads",
        "logs/refs/heads",
        "refs/remotes/origin",
        "logs/refs/remotes/origin",
    ] {
        if let Some(parent) = git.join(base).join(&repo.branch).parent() {
            std::fs::create_dir_all(parent)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod worktree_git_file_tests {
    use super::*;

    /// A clone with one worktree, laid out as `git worktree add` leaves it.
    fn layout() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let clone = dir.path().join("clone");
        let worktree = dir.path().join("ws/repo");
        let admin = clone.join(".git/worktrees/repo");
        std::fs::create_dir_all(&admin).unwrap();
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::write(
            admin.join("gitdir"),
            format!("{}\n", worktree.join(".git").display()),
        )
        .unwrap();
        std::fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", admin.display()),
        )
        .unwrap();
        (dir, clone, worktree)
    }

    #[test]
    fn a_worktree_naming_its_own_admin_folder_passes() {
        let (_dir, clone, worktree) = layout();
        assert_eq!(check_worktree_git_file(&clone, &worktree), Ok(()));
    }

    #[test]
    fn a_rewritten_or_linked_git_file_is_refused() {
        let (dir, clone, worktree) = layout();
        let evil = dir.path().join("evil");
        std::fs::create_dir_all(&evil).unwrap();
        std::fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", evil.display()),
        )
        .unwrap();
        assert!(check_worktree_git_file(&clone, &worktree).is_err());

        std::fs::remove_file(worktree.join(".git")).unwrap();
        std::os::unix::fs::symlink(evil.join("x"), worktree.join(".git")).unwrap();
        assert!(check_worktree_git_file(&clone, &worktree).is_err());

        std::fs::remove_file(worktree.join(".git")).unwrap();
        std::fs::create_dir(worktree.join(".git")).unwrap();
        assert!(check_worktree_git_file(&clone, &worktree).is_err());
    }
}
