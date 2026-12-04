//! Looks for symlinks in a clone's git data before the server runs git on it.
//!
//! A workspace session's sandbox may write parts of the clone's `.git`, and
//! the server's own git runs outside that sandbox. A symlink the session left
//! there would make the server's git write wherever it points: a fetch through
//! a linked ref directory moves another workspace's branch, and a merge
//! through a linked `MERGE_MSG` overwrites the file behind it. git never
//! creates symlinks in its own data, so any one found is refused.
//!
//! Only the places the sandbox can write, or that git writes through, are
//! walked: every top-level entry, `refs`, `logs`, each worktree's admin
//! directory, and the object store's top two levels (git writes objects by
//! rename into those folders). That keeps it to a few thousand `lstat` calls
//! on a large clone. It is checked right before each command, so a session
//! that keeps running can still plant a link between the check and the write.

use std::fs::{File, Metadata};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, RwLock};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymlinkFinding {
    pub problem: String,
    /// The link or special file found.
    pub path: PathBuf,
}

/// Stops a clone with a pathological number of refs from stalling every git
/// call.
const MAX_ENTRIES: usize = 200_000;

/// The folders walked in full, relative to the git directory.
const WALKED: [&str; 3] = ["refs", "logs", "worktrees"];

const FOUND: &str = "a symlink or special file in the clone's git data";

/// The git directory a command run in `cwd` uses: `cwd/.git` for a clone, or
/// the clone's `.git` for a worktree (its `.git` file names
/// `<clone>/.git/worktrees/<name>`). `None` when `cwd` isn't a repo root,
/// which means there is nothing to scan.
pub fn common_git_dir_for(cwd: &Path) -> Option<PathBuf> {
    let dot_git = cwd.join(".git");
    // One descriptor for the type check and the read, opened without following
    // a link or blocking on a FIFO, so `.git` can't be swapped in between.
    let mut file = match File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&dot_git)
    {
        Ok(file) => file,
        // A link is still scanned, so the scan reports it; anything else means
        // no repo.
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => return Some(dot_git),
        Err(_) => return None,
    };
    let meta = file.metadata().ok()?;
    if !meta.is_file() {
        return Some(dot_git);
    }
    let mut text = String::new();
    file.read_to_string(&mut text).ok()?;
    let target = text
        .lines()
        .find_map(|line| line.strip_prefix("gitdir: "))?
        .trim();
    if target.is_empty() {
        return None;
    }
    let git_dir = normalize(&cwd.join(target));
    // A worktree's admin directory sits two levels under the shared one.
    let in_worktrees = git_dir.file_name().is_some()
        && git_dir
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|name| name == "worktrees");
    if in_worktrees {
        git_dir
            .parent()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
    } else {
        Some(git_dir)
    }
}

/// Symlinks in `git_dir` where the server's git would write through them, and
/// FIFOs or other special files, which would make it hang when it opens one.
pub fn scan_git_dir_for_symlinks(git_dir: &Path) -> Vec<SymlinkFinding> {
    let mut scan = Scan::default();
    if scan.check(git_dir) == Entry::Unsafe {
        scan.flag(git_dir);
        return scan.findings;
    }
    for path in children(git_dir) {
        if scan.check(&path) == Entry::Unsafe {
            scan.flag(&path);
        }
    }
    for name in WALKED {
        let path = git_dir.join(name);
        if scan.check(&path) == Entry::Dir {
            scan.walk(&path);
        }
    }
    let objects = git_dir.join("objects");
    if scan.check(&objects) == Entry::Dir {
        for path in children(&objects) {
            match scan.check(&path) {
                Entry::Unsafe => scan.flag(&path),
                Entry::Dir => {
                    for child in children(&path) {
                        if scan.check(&child) == Entry::Unsafe {
                            scan.flag(&child);
                        }
                    }
                }
                Entry::File | Entry::Unreadable => {}
            }
        }
    }
    if scan.visited > MAX_ENTRIES {
        scan.findings.push(SymlinkFinding {
            problem: "too many entries to check the clone's git data".into(),
            path: git_dir.to_path_buf(),
        });
    }
    scan.findings
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Entry {
    File,
    Dir,
    /// Anything but a plain file or folder.
    Unsafe,
    Unreadable,
}

#[derive(Default)]
struct Scan {
    findings: Vec<SymlinkFinding>,
    visited: usize,
}

impl Scan {
    fn check(&mut self, path: &Path) -> Entry {
        self.visited += 1;
        match std::fs::symlink_metadata(path) {
            Ok(meta) => classify(&meta),
            Err(_) => Entry::Unreadable,
        }
    }

    fn flag(&mut self, path: &Path) {
        self.findings.push(SymlinkFinding {
            problem: FOUND.into(),
            path: path.to_path_buf(),
        });
    }

    fn walk(&mut self, dir: &Path) {
        for path in children(dir) {
            if self.visited > MAX_ENTRIES {
                return;
            }
            match self.check(&path) {
                Entry::Unsafe => self.flag(&path),
                Entry::Dir => self.walk(&path),
                Entry::File | Entry::Unreadable => {}
            }
        }
    }
}

fn classify(meta: &Metadata) -> Entry {
    let kind = meta.file_type();
    if kind.is_dir() {
        Entry::Dir
    } else if kind.is_file() {
        Entry::File
    } else {
        Entry::Unsafe
    }
}

fn children(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .map(|entries| entries.flatten().map(|e| e.path()).collect())
        .unwrap_or_default()
}

/// Told about every refused command, so the workspaces it belongs to can be
/// flagged. Takes the canonical git directory and what was found.
pub type SymlinkHandler = Arc<dyn Fn(&Path, &[SymlinkFinding]) + Send + Sync>;

static HANDLER: RwLock<Option<SymlinkHandler>> = RwLock::new(None);

pub fn set_symlink_handler(next: Option<SymlinkHandler>) {
    *HANDLER.write().unwrap_or_else(|e| e.into_inner()) = next;
}

/// The reason to refuse a git command run in `cwd`, or `None` when its git
/// data has no symlinks. Reports a refusal to the handler and the log.
///
/// Blocking filesystem work: async callers run it on the blocking pool, as
/// the runners in this crate do.
pub fn symlink_refusal(cwd: Option<&Path>) -> Option<String> {
    let cwd = cwd?;
    let git_dir = common_git_dir_for(cwd)?;
    let findings = scan_git_dir_for_symlinks(&git_dir);
    let first = findings.first()?;
    let canonical = std::fs::canonicalize(&git_dir).unwrap_or_else(|_| git_dir.clone());
    let wheres: Vec<String> = findings
        .iter()
        .map(|f| f.path.display().to_string())
        .collect();
    tracing::error!(
        "[workspaces] refused to run git in {}: {}",
        cwd.display(),
        wheres.join(", ")
    );
    let handler = HANDLER.read().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(handler) = handler {
        let reported = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            handler(&canonical, &findings)
        }));
        if reported.is_err() {
            tracing::error!("[workspaces] reporting a symlink in git data failed");
        }
    }
    Some(format!(
        "refused: the clone's git data has a symlink ({}); Yarvis won't run git on it until it's removed",
        first.path.display()
    ))
}

/// `path` with `.` and `..` worked out lexically, as Node's `path.resolve`
/// does. Nothing on disk is read.
pub(crate) fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            // `..` at the root stays at the root; a relative path keeps it.
            Component::ParentDir => {
                if !out.pop() && !out.has_root() {
                    out.push(component);
                }
            }
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_dot_segments_lexically() {
        assert_eq!(
            normalize(Path::new("/a/b/../c/./d/")),
            PathBuf::from("/a/c/d")
        );
        assert_eq!(normalize(Path::new("/../a")), PathBuf::from("/a"));
    }

    #[test]
    fn a_folder_without_git_has_nothing_to_scan() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(common_git_dir_for(dir.path()), None);
        assert_eq!(symlink_refusal(Some(dir.path())), None);
        assert_eq!(symlink_refusal(None), None);
    }

    #[test]
    fn a_git_file_without_a_gitdir_line_is_no_repo() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".git"), "nothing here\n").unwrap();
        assert_eq!(common_git_dir_for(dir.path()), None);
    }

    #[test]
    fn a_relative_gitdir_resolves_against_the_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let wt = dir.path().join("wt");
        std::fs::create_dir(&wt).unwrap();
        std::fs::write(wt.join(".git"), "gitdir: ../clone/.git/worktrees/wt\n").unwrap();
        assert_eq!(
            common_git_dir_for(&wt),
            Some(dir.path().join("clone").join(".git"))
        );
    }
}
