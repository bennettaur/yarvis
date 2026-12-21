//! `git_pinned` against real repos: it must read the clone's own git data
//! whatever a workspace session does to the worktree or the user's config.

mod common;

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use common::{git, git_raw};
use yarvis_git::{GitError, git_pinned};

/// A throwaway HOME holding a `.gitconfig` that names an fsmonitor hook which
/// writes a marker file. Set once for the whole test binary: every test in it
/// runs with the same value, so the process-wide `set_var` can't race with a
/// test that expects something else.
struct PoisonedHome {
    _dir: tempfile::TempDir,
    marker: PathBuf,
}

fn poisoned_home() -> &'static PoisonedHome {
    static HOME: OnceLock<PoisonedHome> = OnceLock::new();
    HOME.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("fsmonitor-ran");
        let hook = dir.path().join("hook.sh");
        std::fs::write(&hook, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).unwrap();
        std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        std::fs::write(
            dir.path().join(".gitconfig"),
            format!("[core]\n\tfsmonitor = {}\n", hook.display()),
        )
        .unwrap();
        // SAFETY: runs inside this OnceLock, before any test spawns git, and
        // nothing else in this binary reads or writes these variables.
        unsafe {
            std::env::set_var("HOME", dir.path());
            std::env::remove_var("XDG_CONFIG_HOME");
        }
        PoisonedHome { _dir: dir, marker }
    })
}

/// A clone with one commit on `main`, committed with the test identity.
fn clone_with_commit() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q", "-b", "main"]);
    std::fs::write(dir.path().join("a.txt"), "a").unwrap();
    git(dir.path(), &["add", "a.txt"]);
    git(dir.path(), &["commit", "-q", "-m", "one"]);
    let sha = git(dir.path(), &["rev-parse", "HEAD"]).trim().to_string();
    (dir, sha)
}

#[tokio::test]
async fn ignores_a_worktree_git_file_that_points_at_another_repo() {
    poisoned_home();
    let (clone, clone_sha) = clone_with_commit();
    let (other, _) = clone_with_commit();
    // A distinct commit, so reading the wrong repo can't pass by coincidence.
    std::fs::write(other.path().join("b.txt"), "b").unwrap();
    git(other.path(), &["add", "b.txt"]);
    git(other.path(), &["commit", "-q", "-m", "two"]);
    let other_sha = git(other.path(), &["rev-parse", "HEAD"]).trim().to_string();
    assert_ne!(clone_sha, other_sha);

    let worktree = tempfile::tempdir().unwrap();
    let worktree_path = worktree.path().join("wt");
    git(
        clone.path(),
        &[
            "worktree",
            "add",
            "-q",
            worktree_path.to_str().unwrap(),
            "-b",
            "feature",
        ],
    );
    std::fs::write(
        worktree_path.join(".git"),
        format!("gitdir: {}\n", other.path().join(".git").display()),
    )
    .unwrap();
    // The rewritten file really does redirect plain git discovery.
    let discovered = git_raw(&worktree_path, &["rev-parse", "HEAD"]);
    assert_eq!(
        String::from_utf8_lossy(&discovered.stdout).trim(),
        other_sha
    );

    let read = git_pinned(clone.path(), &["rev-parse", "refs/heads/main"])
        .await
        .unwrap();
    assert_eq!(read.trim(), clone_sha);
}

#[tokio::test]
async fn refuses_a_clone_with_a_symlink_in_its_git_data() {
    poisoned_home();
    let (clone, _) = clone_with_commit();
    let elsewhere = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), clone.path().join(".git/refs/heads/evil"))
        .unwrap();

    let err = git_pinned(clone.path(), &["rev-parse", "refs/heads/main"])
        .await
        .unwrap_err();
    assert!(matches!(err, GitError::Refused(_)), "got {err:?}");
}

#[tokio::test]
async fn does_not_read_the_users_global_config() {
    let home = poisoned_home();
    let (clone, _) = clone_with_commit();

    // Control: without the pinned env, git does run the hook, so the
    // assertions below can fail.
    assert!(
        plain_git_fires_the_hook(clone.path(), &["status", "--porcelain"]),
        "the poisoned config should fire for plain git"
    );
    std::fs::remove_file(&home.marker).unwrap();

    let configured = git_pinned(clone.path(), &["config", "--get", "core.fsmonitor"])
        .await
        .unwrap();
    assert_eq!(configured.trim(), "false");
    git_pinned(clone.path(), &["status", "--porcelain"])
        .await
        .unwrap();
    assert!(!home.marker.exists(), "the fsmonitor hook ran");
}

/// Runs plain git with the process's HOME and no config overrides, and
/// answers whether the poisoned hook fired.
fn plain_git_fires_the_hook(cwd: &Path, args: &[&str]) -> bool {
    let marker = &poisoned_home().marker;
    let _ = std::fs::remove_file(marker);
    std::process::Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("git runs");
    marker.exists()
}
