//! Ported from `sidecar/src/workspaces/symlinkScan.test.ts`. The integrity
//! check's test moves with `integrity.ts` to the workspace sessions port.

mod common;

use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{git, strings};
use yarvis_git::symlink_scan::{common_git_dir_for, scan_git_dir_for_symlinks};
use yarvis_git::*;

/// A clone with two workspaces' worktrees on their own branches, a
/// remote-tracking ref, and a file and a folder of the test's own for a
/// symlink to point at.
struct SharedClone {
    _root: tempfile::TempDir,
    root: PathBuf,
    clone: PathBuf,
    ours: PathBuf,
    theirs: PathBuf,
    git_dir: PathBuf,
    target: PathBuf,
    target_dir: PathBuf,
}

fn shared_clone() -> SharedClone {
    let tmp = tempfile::Builder::new()
        .prefix("yarvis-symlink-")
        .tempdir()
        .unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let clone = root.join(".repos").join("acme-api");
    std::fs::create_dir_all(&clone).unwrap();
    git(&clone, &["init", "-q", "-b", "main"]);
    std::fs::write(clone.join("f"), "a\n").unwrap();
    git(&clone, &["add", "f"]);
    git(&clone, &["commit", "-qm", "init"]);
    let ours = root.join("ws-a").join("api");
    let theirs = root.join("ws-b").join("api");
    git(
        &clone,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "yarvis/a",
            ours.to_str().unwrap(),
        ],
    );
    git(
        &clone,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "yarvis/b",
            theirs.to_str().unwrap(),
        ],
    );
    let head = git(&clone, &["rev-parse", "HEAD"]);
    let remotes = clone.join(".git/refs/remotes/origin");
    std::fs::create_dir_all(&remotes).unwrap();
    std::fs::write(remotes.join("main"), head).unwrap();
    let target = root.join("target.txt");
    std::fs::write(&target, "keep\n").unwrap();
    let target_dir = root.join("target-dir");
    std::fs::create_dir(&target_dir).unwrap();
    SharedClone {
        _root: tmp,
        git_dir: clone.join(".git"),
        root,
        clone,
        ours,
        theirs,
        target,
        target_dir,
    }
}

/// The admin directory git made for a worktree, found from its `gitdir` file.
fn admin_dir_of(git_dir: &Path, worktree: &Path) -> PathBuf {
    for entry in std::fs::read_dir(git_dir.join("worktrees")).unwrap() {
        let dir = entry.unwrap().path();
        let gitdir = std::fs::read_to_string(dir.join("gitdir")).unwrap();
        if Path::new(gitdir.trim()) == worktree.join(".git") {
            return dir;
        }
    }
    panic!("no admin dir for {}", worktree.display());
}

fn branch_tip(clone: &Path, branch: &str) -> String {
    git(clone, &["rev-parse", &format!("refs/heads/{branch}")])
        .trim()
        .to_string()
}

fn mkfifo(path: &Path) {
    assert!(Command::new("mkfifo").arg(path).status().unwrap().success());
}

fn wheres(git_dir: &Path) -> Vec<PathBuf> {
    scan_git_dir_for_symlinks(git_dir)
        .into_iter()
        .map(|f| f.path)
        .collect()
}

async fn run_in(cwd: &Path, args: &[&str]) -> GitRunResult {
    default_git_runner()
        .run(
            strings(args),
            GitRunOptions {
                cwd: Some(cwd.to_path_buf()),
                timeout: Some(Duration::from_secs(5)),
                stdin: None,
            },
        )
        .await
        .unwrap()
}

fn is_empty_dir(dir: &Path) -> bool {
    std::fs::read_dir(dir).unwrap().next().is_none()
}

#[tokio::test]
async fn finds_nothing_in_a_freshly_provisioned_clone_and_lets_git_run() {
    let t = shared_clone();
    assert_eq!(scan_git_dir_for_symlinks(&t.git_dir), vec![]);
    assert_eq!(run_in(&t.ours, &["status", "--short"]).await.exit_code, 0);
    assert_eq!(run_in(&t.clone, &["rev-parse", "HEAD"]).await.exit_code, 0);
}

#[test]
fn maps_a_worktree_to_its_clones_git_folder() {
    let t = shared_clone();
    assert_eq!(common_git_dir_for(&t.ours), Some(t.git_dir.clone()));
    assert_eq!(common_git_dir_for(&t.ours.join("nowhere")), None);
}

#[test]
fn hands_back_a_linked_or_fifo_git_as_is_without_following_or_reading_it() {
    let t = shared_clone();
    let linked = t.root.join("linked");
    std::fs::create_dir(&linked).unwrap();
    symlink(t.root.join("nowhere"), linked.join(".git")).unwrap();
    assert_eq!(common_git_dir_for(&linked), Some(linked.join(".git")));

    let piped = t.root.join("piped");
    std::fs::create_dir(&piped).unwrap();
    mkfifo(&piped.join(".git"));
    assert_eq!(common_git_dir_for(&piped), Some(piped.join(".git")));
}

#[tokio::test]
async fn refuses_a_clone_with_a_symlink_under_refs_remotes_leaving_other_branches_alone() {
    let t = shared_clone();
    let before = branch_tip(&t.clone, "yarvis/b");
    let link = t.git_dir.join("refs/remotes/origin/x");
    symlink(&t.target_dir, &link).unwrap();
    // The handler is process-wide and tests run in parallel, so it records
    // only this test's clone.
    let reported: Arc<Mutex<Vec<Vec<PathBuf>>>> = Arc::default();
    let sink = reported.clone();
    let ours_git_dir = t.git_dir.clone();
    set_symlink_handler(Some(Arc::new(move |git_dir, findings| {
        if git_dir == ours_git_dir {
            sink.lock()
                .unwrap()
                .push(findings.iter().map(|f| f.path.clone()).collect());
        }
    })));

    assert_eq!(wheres(&t.git_dir), vec![link.clone()]);
    for cwd in [&t.clone, &t.ours] {
        let result = run_in(cwd, &["fetch", "origin"]).await;
        assert_eq!(result.exit_code, 128);
        assert!(result.stderr.contains("symlink"), "{}", result.stderr);
    }
    assert_eq!(
        *reported.lock().unwrap(),
        vec![vec![link.clone()], vec![link]]
    );
    assert!(is_empty_dir(&t.target_dir));
    assert_eq!(branch_tip(&t.clone, "yarvis/b"), before);
}

#[tokio::test]
async fn refuses_a_worktree_whose_merge_msg_is_a_symlink_leaving_the_file_it_points_at_alone() {
    let t = shared_clone();
    let link = admin_dir_of(&t.git_dir, &t.ours).join("MERGE_MSG");
    symlink(&t.target, &link).unwrap();

    assert_eq!(wheres(&t.git_dir), vec![link]);
    let result = run_in(&t.ours, &["merge", "--no-edit", "refs/heads/main"]).await;
    assert_eq!(result.exit_code, 128);
    assert_eq!(std::fs::read_to_string(&t.target).unwrap(), "keep\n");
}

#[tokio::test]
async fn refuses_a_worktree_whose_reflog_folder_is_a_symlink() {
    let t = shared_clone();
    let logs = admin_dir_of(&t.git_dir, &t.ours).join("logs");
    let _ = std::fs::remove_dir_all(&logs);
    symlink(&t.target_dir, &logs).unwrap();

    assert_eq!(wheres(&t.git_dir), vec![logs]);
    assert_eq!(run_in(&t.ours, &["status"]).await.exit_code, 128);
    assert!(is_empty_dir(&t.target_dir));
}

#[tokio::test]
async fn refuses_a_clone_whose_worktree_admin_folder_was_swapped_for_a_symlink() {
    let t = shared_clone();
    let admin = admin_dir_of(&t.git_dir, &t.theirs);
    let moved = t.root.join("moved-admin");
    std::fs::rename(&admin, &moved).unwrap();
    symlink(&moved, &admin).unwrap();

    assert_eq!(wheres(&t.git_dir), vec![admin]);
    assert_eq!(
        run_in(&t.clone, &["worktree", "prune"]).await.exit_code,
        128
    );
}

#[tokio::test]
async fn refuses_for_gh_too_since_gh_stack_drives_git_in_the_worktree() {
    let t = shared_clone();
    symlink(&t.target_dir, t.git_dir.join("refs/remotes/origin/x")).unwrap();
    // Refused before gh is started, so this never reaches the network.
    let result = GhRunner::new(None)
        .run(
            strings(&["stack", "view"]),
            GitRunOptions {
                cwd: Some(t.ours.clone()),
                timeout: Some(Duration::from_secs(5)),
                stdin: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(result.exit_code, 128);
}

#[tokio::test]
async fn refuses_a_worktree_with_a_fifo_in_its_git_data_before_git_can_block_on_it() {
    let t = shared_clone();
    let fifo = admin_dir_of(&t.git_dir, &t.ours).join("MERGE_HEAD");
    mkfifo(&fifo);

    assert_eq!(wheres(&t.git_dir), vec![fifo]);
    // Refused before git starts, so the test can't hang on the FIFO.
    assert_eq!(run_in(&t.ours, &["status"]).await.exit_code, 128);
}

#[tokio::test]
async fn refuses_a_linked_git_folder_itself() {
    let t = shared_clone();
    let linked = t.root.join("linked");
    std::fs::create_dir(&linked).unwrap();
    symlink(&t.git_dir, linked.join(".git")).unwrap();
    assert_eq!(wheres(&linked.join(".git")), vec![linked.join(".git")]);
    assert_eq!(run_in(&linked, &["status"]).await.exit_code, 128);
}
