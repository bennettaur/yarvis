//! Real git repos for this layer's tests: a bare repo served over `file://`
//! with partial-clone filtering on, holding a base branch and a pull request
//! exposed the way providers expose them (`refs/pull/<n>/head`, and Azure's
//! `refs/pull/<n>/merge`). Ported from `sidecar/src/reviewWorkspaces/testRepo.ts`.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Runs git for fixture setup, with an identity and no signing. Panics on
/// failure.
pub fn sh(cwd: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "tag.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .current_dir(cwd)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

pub fn write(root: &Path, path: &str, content: impl AsRef<[u8]>) {
    let target = root.join(path);
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    std::fs::write(target, content).unwrap();
}

pub struct TestRemote {
    /// Scratch folder everything lives under; removed on drop.
    pub _root: tempfile::TempDir,
    /// The working repo commits are made in.
    pub work: PathBuf,
    pub bare: PathBuf,
    /// The bare repo, as a `file://` URL.
    pub url: String,
}

impl TestRemote {
    /// main: README.md, src/a.ts, src/old.ts, docs/gone.md
    /// PR #1 (branch `feature`): modifies src/a.ts, renames src/old.ts →
    /// src/new.ts, deletes docs/gone.md, adds image.bin (binary), latin1.txt
    /// (not UTF-8), big.txt and huge.txt (one byte over the file cap).
    /// main then moves on (adds later.md) so the merge-base is not main's tip.
    /// PR #2 is the same branch exposed only as an Azure-style merge ref.
    pub fn new() -> Self {
        let root = tempfile::Builder::new()
            .prefix("yarvis-review-remote-")
            .tempdir()
            .unwrap();
        let work = root.path().join("work");
        let bare = root.path().join("remote.git");
        std::fs::create_dir(&work).unwrap();
        sh(&work, &["init", "-q"]);
        write(&work, "README.md", "# Test\n");
        write(&work, "src/a.ts", "export const a = 1;\n");
        write(
            &work,
            "src/old.ts",
            "line one\nline two\nline three\nline four\nline five\n",
        );
        write(&work, "docs/gone.md", "bye\n");
        sh(&work, &["add", "-A"]);
        sh(&work, &["commit", "-q", "-m", "base"]);

        sh(&work, &["checkout", "-q", "-b", "feature"]);
        write(
            &work,
            "src/a.ts",
            "export const a = 2;\nexport const b = 3;\n",
        );
        sh(&work, &["mv", "src/old.ts", "src/new.ts"]);
        sh(&work, &["rm", "-q", "docs/gone.md"]);
        write(
            &work,
            "image.bin",
            [0x89u8, 0x50, 0x4e, 0x47, 0, 1, 2, 3, 0, 255],
        );
        write(&work, "big.txt", "x".repeat(5000));
        // One byte over the 2 MB file cap, so a diff of it is refused as too large.
        write(
            &work,
            "huge.txt",
            format!("{}\n", "y".repeat(99)).repeat(20_000) + "z",
        );
        // Latin-1 "café": no NUL, but not UTF-8 either.
        write(&work, "latin1.txt", [0x63u8, 0x61, 0x66, 0xe9, 0x0a]);
        sh(&work, &["add", "-A"]);
        sh(&work, &["commit", "-q", "-m", "feature work"]);

        sh(&work, &["checkout", "-q", "main"]);
        write(&work, "later.md", "after the branch\n");
        sh(&work, &["add", "-A"]);
        sh(&work, &["commit", "-q", "-m", "main moves on"]);

        // The Azure-style merge preview: first parent main, second parent the PR head.
        sh(&work, &["checkout", "-q", "-b", "merge-preview", "main"]);
        sh(&work, &["merge", "-q", "--no-ff", "--no-edit", "feature"]);
        sh(&work, &["checkout", "-q", "main"]);

        let bare_s = bare.to_string_lossy().into_owned();
        let work_s = work.to_string_lossy().into_owned();
        sh(root.path(), &["clone", "-q", "--bare", &work_s, &bare_s]);
        sh(&bare, &["config", "uploadpack.allowFilter", "true"]);
        sh(&bare, &["config", "uploadpack.allowAnySHA1InWant", "true"]);
        let feature = sh(&work, &["rev-parse", "feature"]).trim().to_string();
        let preview = sh(&work, &["rev-parse", "merge-preview"])
            .trim()
            .to_string();
        sh(&bare, &["update-ref", "refs/pull/1/head", &feature]);
        sh(&bare, &["update-ref", "refs/pull/2/merge", &preview]);
        // A fork's PR: the branch isn't in the remote, only the pull ref is.
        sh(&bare, &["branch", "-D", "feature"]);
        sh(&bare, &["branch", "-D", "merge-preview"]);

        let url = format!("file://{bare_s}");
        Self {
            _root: root,
            work,
            bare,
            url,
        }
    }

    /// Moves `refs/pull/1/head` on by one commit touching `path`.
    pub fn push_to_pr(&self, path: &str, content: &str) -> String {
        let work = &self.work;
        sh(work, &["checkout", "-q", "feature"]);
        write(work, path, content);
        sh(work, &["add", "-A"]);
        sh(work, &["commit", "-q", "-m", &format!("update {path}")]);
        let sha = sh(work, &["rev-parse", "HEAD"]).trim().to_string();
        sh(work, &["checkout", "-q", "main"]);
        let bare = self.bare.to_string_lossy().into_owned();
        sh(
            work,
            &["push", "-q", &bare, "feature:refs/pull/1/head", "--force"],
        );
        sha
    }
}
