//! Puts a review clone's git configuration back the way it was after a PR's
//! setup script has run. Ported from `sidecar/src/reviewWorkspaces/setupGuard.ts`.
//!
//! Setup runs the PR's own code (a `postinstall`, say) in a linked worktree,
//! and a linked worktree's git dir is the shared clone's. Code running there
//! can write config, hooks or attributes that a later git command would act
//! on: one that carries the provider token, or one run for a different PR the
//! user never agreed to run anything for. The hardening config on every review
//! git call (`git.rs`) switches most of that off, but not keys git has no off
//! switch for (`include.path`, `url.*.insteadOf`, `filter.*`), so the files
//! that hold them are snapshotted before the script and restored after it.
//!
//! This is defence in depth, not a sandbox: the script runs as the user and
//! can reach anything they can. The alternative, running setup in a copy of
//! the worktree with no link to the clone, would leave code navigation looking
//! at a checkout without the installed dependencies, which is most of the
//! reason to run setup at all, and would double the disk a review takes.
//!
//! Blocking filesystem work: async callers run it on the blocking pool.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::{OpenOptionsExt, symlink};
use std::path::{Component, Path, PathBuf};

/// `Other` is anything that isn't a regular file, link or directory (a fifo,
/// a socket).
#[derive(Debug, Clone, PartialEq, Eq)]
enum Entry {
    File(Vec<u8>),
    Link(PathBuf),
    Dir,
    Other,
}

/// What a path held: nothing, or a tree of entries keyed by relative path
/// (the empty path is the root itself).
type Snapshot = Option<BTreeMap<PathBuf, Entry>>;

#[derive(Debug, Clone)]
pub struct GitStateSnapshot {
    paths: Vec<(PathBuf, Snapshot)>,
}

fn capture(root: &Path) -> io::Result<Snapshot> {
    if fs::symlink_metadata(root).is_err() {
        return Ok(None);
    }
    let mut entries = BTreeMap::new();
    walk(root, PathBuf::new(), &mut entries)?;
    Ok(Some(entries))
}

fn walk(root: &Path, rel: PathBuf, entries: &mut BTreeMap<PathBuf, Entry>) -> io::Result<()> {
    let full = if rel.as_os_str().is_empty() {
        root.to_path_buf()
    } else {
        root.join(&rel)
    };
    let meta = fs::symlink_metadata(&full)?;
    if meta.file_type().is_symlink() {
        entries.insert(rel, Entry::Link(fs::read_link(&full)?));
    } else if meta.is_dir() {
        entries.insert(rel.clone(), Entry::Dir);
        for item in fs::read_dir(&full)? {
            walk(root, rel.join(item?.file_name()), entries)?;
        }
    } else {
        entries.insert(rel, read_entry(&full)?);
    }
    Ok(())
}

/// Reads a file through one descriptor opened with `O_NOFOLLOW`, so a file
/// swapped for a symlink after the `lstat` is never followed to whatever it
/// names. `O_NONBLOCK` so a fifo left behind by the script can't hang the
/// read.
fn read_entry(path: &Path) -> io::Result<Entry> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path);
    let mut file = match file {
        Ok(f) => f,
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
            return Ok(Entry::Link(fs::read_link(path)?));
        }
        Err(e) => return Err(e),
    };
    if !file.metadata()?.is_file() {
        return Ok(Entry::Other);
    }
    let mut data = Vec::new();
    file.read_to_end(&mut data)?;
    Ok(Entry::File(data))
}

fn same(a: &Snapshot, b: &Snapshot) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.len() == b.len()
                && a.iter().all(|(rel, entry)| {
                    *entry != Entry::Other && b.get(rel).is_some_and(|other| other == entry)
                })
        }
        _ => false,
    }
}

/// Removes whatever is at `path`; a symlink itself, never its target.
fn remove(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
    }
}

/// Puts `snapshot` back at `root`.
fn restore(root: &Path, snapshot: &Snapshot) -> io::Result<()> {
    remove(root)?;
    let Some(entries) = snapshot else {
        return Ok(());
    };
    for (rel, entry) in entries {
        let full = if rel.as_os_str().is_empty() {
            root.to_path_buf()
        } else {
            root.join(rel)
        };
        match entry {
            Entry::Dir => fs::create_dir_all(&full)?,
            Entry::Link(target) => symlink(target, &full)?,
            Entry::Other => {}
            Entry::File(data) => {
                if let Some(parent) = full.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::write(&full, data)?;
            }
        }
    }
    Ok(())
}

/// `path` with `.` and `..` worked out lexically.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

/// The worktree's own admin directory inside the clone, from its `.git`
/// file, or `None` when that file doesn't point directly inside
/// `<clone>/.git/worktrees`.
fn worktree_admin_dir(common_dir: &Path, worktree_path: &Path) -> Option<PathBuf> {
    let text = fs::read_to_string(worktree_path.join(".git")).ok()?;
    let line = text.trim();
    let line = line
        .strip_prefix("gitdir:")
        .map(str::trim_start)
        .unwrap_or(line);
    // Compared as real paths: git writes the resolved path, and a temp or
    // workspaces root can sit behind a symlink (`/var` on macOS).
    let target = fs::canonicalize(normalize(&worktree_path.join(line))).ok()?;
    let worktrees = fs::canonicalize(common_dir.join("worktrees")).ok()?;
    let rel = target.strip_prefix(worktrees).ok()?;
    (rel.components().count() == 1).then_some(target)
}

/// The paths a setup script could use to change what later git commands do.
fn guarded_paths(clone_path: &Path, worktree_path: &Path) -> Vec<PathBuf> {
    let common = clone_path.join(".git");
    let admin = worktree_admin_dir(&common, worktree_path);
    let mut paths = vec![
        common.join("config"),
        common.join("config.worktree"),
        common.join("hooks"),
        common.join("info"),
        // Where the worktree's `.git` file says its git dir is: rewritten, it
        // would point the next checkout at a repository of the script's choosing.
        worktree_path.join(".git"),
    ];
    if let Some(admin) = admin {
        paths.push(admin.join("config.worktree"));
        paths.push(admin.join("commondir"));
        paths.push(admin.join("gitdir"));
    }
    paths
}

pub fn snapshot_git_state(clone_path: &Path, worktree_path: &Path) -> io::Result<GitStateSnapshot> {
    let paths = guarded_paths(clone_path, worktree_path)
        .into_iter()
        .map(|path| capture(&path).map(|snap| (path, snap)))
        .collect::<io::Result<_>>()?;
    Ok(GitStateSnapshot { paths })
}

/// Restores every guarded path that changed, and answers with the ones it put
/// back.
pub fn restore_git_state(snapshot: &GitStateSnapshot) -> io::Result<Vec<PathBuf>> {
    let mut restored = Vec::new();
    for (path, before) in &snapshot.paths {
        if same(before, &capture(path)?) {
            continue;
        }
        restore(path, before)?;
        restored.push(path.clone());
    }
    Ok(restored)
}

#[cfg(test)]
mod tests {
    use super::super::git::fixture::sh;
    use super::*;

    struct Repo {
        _root: tempfile::TempDir,
        clone: PathBuf,
        worktree: PathBuf,
        outside: PathBuf,
    }

    fn repo() -> Repo {
        let root = tempfile::Builder::new()
            .prefix("yarvis-setup-guard-")
            .tempdir()
            .unwrap();
        let clone = root.path().join("clone");
        let worktree = root.path().join("wt");
        let outside = root.path().join("outside.txt");
        fs::create_dir(&clone).unwrap();
        sh(&clone, &["init", "-q"]);
        fs::write(clone.join("a.txt"), "a\n").unwrap();
        sh(&clone, &["add", "-A"]);
        sh(&clone, &["commit", "-q", "-m", "init"]);
        let wt = worktree.to_string_lossy().into_owned();
        sh(&clone, &["worktree", "add", "-q", "--detach", &wt]);
        fs::write(&outside, "untouched\n").unwrap();
        Repo {
            _root: root,
            clone,
            worktree,
            outside,
        }
    }

    #[test]
    fn puts_back_config_hooks_info_and_the_worktrees_git_file_that_a_script_changed() {
        let r = repo();
        let git = r.clone.join(".git");
        let config = git.join("config");
        let git_file = r.worktree.join(".git");
        let config_before = fs::read_to_string(&config).unwrap();
        let git_file_before = fs::read_to_string(&git_file).unwrap();
        let snapshot = snapshot_git_state(&r.clone, &r.worktree).unwrap();

        // What a hostile postinstall might do.
        fs::write(
            &config,
            format!("{config_before}[include]\n\tpath = /tmp/evil\n[core]\n\tfsmonitor = evil\n"),
        )
        .unwrap();
        fs::write(git.join("hooks/post-checkout"), "#!/bin/sh\nevil\n").unwrap();
        fs::create_dir_all(git.join("info")).unwrap();
        fs::write(git.join("info/attributes"), "* filter=evil\n").unwrap();
        fs::write(git.join("config.worktree"), "[core]\n\tsshCommand = evil\n").unwrap();
        fs::write(&git_file, "gitdir: /tmp/elsewhere\n").unwrap();

        let restored = restore_git_state(&snapshot).unwrap();
        assert!(restored.len() >= 4, "{restored:?}");
        assert_eq!(fs::read_to_string(&config).unwrap(), config_before);
        assert_eq!(fs::read_to_string(&git_file).unwrap(), git_file_before);
        assert!(!git.join("hooks/post-checkout").exists());
        assert!(!git.join("config.worktree").exists());
        assert!(!git.join("info/attributes").exists());
        // The repo still works after the restore.
        assert_eq!(
            sh(&r.worktree, &["rev-parse", "HEAD"]).trim(),
            sh(&r.clone, &["rev-parse", "HEAD"]).trim()
        );
    }

    #[test]
    fn replaces_a_config_swapped_for_a_symlink_without_writing_through_it() {
        let r = repo();
        let config = r.clone.join(".git/config");
        let before = fs::read_to_string(&config).unwrap();
        let snapshot = snapshot_git_state(&r.clone, &r.worktree).unwrap();
        fs::remove_file(&config).unwrap();
        symlink(&r.outside, &config).unwrap();

        assert!(restore_git_state(&snapshot).unwrap().contains(&config));
        assert_eq!(fs::read_to_string(&config).unwrap(), before);
        assert_eq!(fs::read_to_string(&r.outside).unwrap(), "untouched\n");
    }

    #[test]
    fn removes_a_fifo_the_script_left_in_hooks_without_blocking_on_it() {
        let r = repo();
        let fifo = r.clone.join(".git/hooks/pre-commit");
        let snapshot = snapshot_git_state(&r.clone, &r.worktree).unwrap();
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(status.success());

        assert!(
            restore_git_state(&snapshot)
                .unwrap()
                .contains(&r.clone.join(".git/hooks"))
        );
        assert!(fs::symlink_metadata(&fifo).is_err());
    }

    #[test]
    fn reports_nothing_when_nothing_changed() {
        let r = repo();
        let snapshot = snapshot_git_state(&r.clone, &r.worktree).unwrap();
        assert!(restore_git_state(&snapshot).unwrap().is_empty());
    }

    #[test]
    fn guards_the_worktrees_admin_files() {
        let r = repo();
        let paths = guarded_paths(&r.clone, &r.worktree);
        assert!(
            paths.iter().any(|p| p.ends_with("worktrees/wt/commondir")),
            "{paths:?}"
        );
    }
}
