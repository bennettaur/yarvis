//! Real git repos laid out as provisioning lays them out, for the tests that
//! need git itself.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use yarvis_git::HardenedGitRunner;

/// Enough identity to commit, with the developer's own config kept out so a
/// signing or hook setting can't get in the way.
pub const GIT_TEST_ENV: [(&str, &str); 6] = [
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_CONFIG_SYSTEM", "/dev/null"),
    ("GIT_AUTHOR_NAME", "t"),
    ("GIT_AUTHOR_EMAIL", "t@example.com"),
    ("GIT_COMMITTER_NAME", "t"),
    ("GIT_COMMITTER_EMAIL", "t@example.com"),
];

/// Runs plain, unhardened git in `cwd` and answers with its stdout.
pub fn git(cwd: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .envs(GIT_TEST_ENV)
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {}: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// The server's hardened runner, with the test identity.
pub fn runner() -> HardenedGitRunner {
    HardenedGitRunner::with_env(
        GIT_TEST_ENV
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    )
}

pub struct WorkspaceRepo {
    pub _dir: tempfile::TempDir,
    pub root: PathBuf,
    pub clone: PathBuf,
    pub worktree: PathBuf,
    /// Set by [`cloned_workspace_repo`]: a second clone of the remote.
    pub seed: Option<PathBuf>,
}

fn temp_root() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    (dir, root)
}

/// A clone under `.repos/` with one worktree on a `yarvis/` branch.
pub fn workspace_repo() -> WorkspaceRepo {
    let (dir, root) = temp_root();
    let clone = root.join(".repos/acme-api");
    fs::create_dir_all(&clone).unwrap();
    git(&clone, &["init", "-q", "-b", "main"]);
    fs::write(clone.join("f"), "a\n").unwrap();
    git(&clone, &["add", "f"]);
    git(&clone, &["commit", "-qm", "init"]);
    let worktree = root.join("ws/api");
    git(
        &clone,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "yarvis/fix",
            worktree.to_str().unwrap(),
        ],
    );
    WorkspaceRepo {
        _dir: dir,
        root,
        clone,
        worktree,
        seed: None,
    }
}

/// Like [`workspace_repo`], but cloned from a bare remote, so `origin/main`
/// exists.
pub fn cloned_workspace_repo() -> WorkspaceRepo {
    let (dir, root) = temp_root();
    let remote = root.join("remote.git");
    git(
        &root,
        &[
            "init",
            "-q",
            "--bare",
            "-b",
            "main",
            remote.to_str().unwrap(),
        ],
    );
    let seed = root.join("seed");
    git(
        &root,
        &[
            "clone",
            "-q",
            remote.to_str().unwrap(),
            seed.to_str().unwrap(),
        ],
    );
    fs::write(seed.join("f"), "a\n").unwrap();
    git(&seed, &["add", "f"]);
    git(&seed, &["commit", "-qm", "init"]);
    git(&seed, &["push", "-q", "origin", "HEAD:main"]);
    let clone = root.join(".repos/acme-api");
    git(
        &root,
        &[
            "clone",
            "-q",
            remote.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    let worktree = root.join("ws/api");
    git(
        &clone,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "yarvis/fix",
            worktree.to_str().unwrap(),
            "origin/main",
        ],
    );
    WorkspaceRepo {
        _dir: dir,
        root,
        clone,
        worktree,
        seed: Some(seed),
    }
}
