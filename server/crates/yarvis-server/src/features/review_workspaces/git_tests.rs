//! The credential helper and a review clone against a real `file://` remote.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use yarvis_git::exec::{self, CappedRunResult, RunBytesResult, RunOptions};
use yarvis_git::{GitFuture, GitRunOptions, GitRunResult, GitRunner, RemoveWorktree};

use super::fixture::{TestRemote, sh};
use super::tests::config_pairs;
use super::*;

const CREDENTIALS: fn() -> GitCredentials = || GitCredentials {
    host: "example.com".into(),
    username: "x-access-token".into(),
    token: "s3cret-token".into(),
};

/// Runs `git credential <op>` the way a review git command would, with a
/// user whose global config stores every credential git approves.
fn credential(home: &Path, op: &str, input: &str) -> String {
    use std::io::Write;
    let env = review_git_env(
        &ReviewGitOptions {
            credentials: Some(CREDENTIALS()),
            allow_file_protocol: false,
        },
        RunnerKind::Network,
    );
    let mut child = Command::new("git")
        .args(["credential", op])
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", home)
        .envs(&env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    String::from_utf8_lossy(&child.wait_with_output().unwrap().stdout).into_owned()
}

fn credential_home() -> (tempfile::TempDir, std::path::PathBuf) {
    let home = tempfile::Builder::new()
        .prefix("yarvis-cred-home-")
        .tempdir()
        .unwrap();
    let stored = home.path().join("stored-credentials");
    std::fs::write(
        home.path().join(".gitconfig"),
        format!(
            "[credential]\n\thelper = store --file={}\n",
            stored.display()
        ),
    )
    .unwrap();
    (home, stored)
}

#[test]
fn credentials_keep_the_token_out_of_every_config_value() {
    let env = review_git_env(
        &ReviewGitOptions {
            credentials: Some(CREDENTIALS()),
            allow_file_protocol: false,
        },
        RunnerKind::Network,
    );
    for (key, value) in &env {
        if key != "YARVIS_GIT_TOKEN" {
            assert!(!value.contains("s3cret-token"), "{key}");
        }
    }
}

#[test]
fn credentials_answer_an_https_request_for_its_host() {
    let (home, _) = credential_home();
    let out = credential(home.path(), "fill", "protocol=https\nhost=example.com\n\n");
    assert!(out.contains("username=x-access-token"), "{out}");
    assert!(out.contains("password=s3cret-token"), "{out}");
}

#[test]
fn credentials_answer_nothing_for_a_lookalike_host_or_plain_http() {
    let (home, _) = credential_home();
    for host in ["example.com.evil.net", "evilexample.com", "example.co"] {
        let out = credential(
            home.path(),
            "fill",
            &format!("protocol=https\nhost={host}\n\n"),
        );
        assert!(!out.contains("s3cret-token"), "{host}");
    }
    let out = credential(home.path(), "fill", "protocol=http\nhost=example.com\n\n");
    assert!(!out.contains("s3cret-token"));
}

#[test]
fn credentials_clear_the_users_own_helper_so_approving_stores_nothing() {
    let (home, stored) = credential_home();
    credential(
        home.path(),
        "approve",
        "protocol=https\nhost=example.com\nusername=x-access-token\npassword=s3cret-token\n\n",
    );
    assert!(!stored.exists());
}

/// A command and the environment it ran with.
type Call = (Vec<String>, BTreeMap<String, String>);

/// A spawner that records every command and the environment it ran with.
#[derive(Default)]
struct Recording {
    calls: Mutex<Vec<Call>>,
}

impl Spawner for Recording {
    fn run_bytes(&self, args: Vec<String>, opts: RunOptions) -> SpawnFuture<'_, RunBytesResult> {
        self.calls
            .lock()
            .unwrap()
            .push((args.clone(), opts.env.clone()));
        Box::pin(async move { exec::run_bytes(&args, opts).await })
    }

    fn run_capped(
        &self,
        args: Vec<String>,
        opts: RunOptions,
        max_bytes: usize,
    ) -> SpawnFuture<'_, CappedRunResult> {
        self.calls
            .lock()
            .unwrap()
            .push((args.clone(), opts.env.clone()));
        Box::pin(async move { exec::run_capped(&args, opts, max_bytes).await })
    }
}

/// The git subcommand in an argv, past any `-c key=value` and global flags.
fn subcommand(args: &[String]) -> &str {
    let mut i = 1;
    while i < args.len() {
        let arg = &args[i];
        if arg == "-c" {
            i += 1;
        } else if !arg.starts_with('-') {
            return arg;
        }
        i += 1;
    }
    ""
}

fn test_runners() -> ReviewGit {
    review_git(&ReviewGitOptions {
        credentials: None,
        allow_file_protocol: true,
    })
}

fn ref_head(n: &str) -> HeadSource {
    HeadSource::Ref(format!("refs/pull/{n}/head"))
}

/// The steps share one clone and worktree, in order.
#[tokio::test]
async fn review_clone_integration() {
    let remote = TestRemote::new();
    let root = tempfile::Builder::new()
        .prefix("yarvis-review-ws-")
        .tempdir()
        .unwrap();
    let clone_path = root.path().join(".review-repos/github/o/r");
    let ws_dir = root.path().join(".review/ws1");
    let worktree_path = ws_dir.join("gh-o-r-1");
    let recording = Arc::new(Recording::default());
    let runners = review_git_with(
        &ReviewGitOptions {
            allow_file_protocol: true,
            credentials: Some(GitCredentials {
                host: "example.invalid".into(),
                username: "u".into(),
                token: "tok-123".into(),
            }),
        },
        recording.clone(),
    );

    // Clones blobless, fetches a fork-style PR ref, and checks out a detached worktree.
    ensure_review_clone(&runners, &remote.url, &clone_path)
        .await
        .unwrap();
    assert_eq!(
        sh(&clone_path, &["config", "remote.origin.partialclonefilter"]).trim(),
        "blob:none"
    );
    let shas = fetch_pr(&runners, &clone_path, 1, &ref_head("1"), "main")
        .await
        .unwrap();
    assert_eq!(
        shas.head_sha,
        sh(&remote.bare, &["rev-parse", "refs/pull/1/head"]).trim()
    );
    assert_eq!(
        shas.base_sha,
        sh(&remote.bare, &["rev-parse", "main"]).trim()
    );
    assert_eq!(
        shas.merge_base_sha,
        sh(&remote.work, &["rev-parse", "main~1"]).trim()
    );
    register_worktree(&*runners.local, &clone_path, &worktree_path, &shas.head_sha)
        .await
        .unwrap();
    // Registered but not yet checked out: nothing on disk but the `.git` file.
    assert!(!worktree_path.join("src/new.ts").exists());
    // The checkout runs without credentials or lazy fetching, so it only works
    // once the tree's blobs have been fetched explicitly.
    assert!(
        checkout_worktree(&*runners.local, &worktree_path, &shas.head_sha)
            .await
            .is_err()
    );
    prefetch_tree(&runners, &clone_path, &shas.head_sha)
        .await
        .unwrap();
    checkout_worktree(&*runners.local, &worktree_path, &shas.head_sha)
        .await
        .unwrap();
    assert_eq!(
        sh(&worktree_path, &["rev-parse", "HEAD"]).trim(),
        shas.head_sha
    );
    assert_eq!(sh(&worktree_path, &["branch", "--show-current"]).trim(), "");
    assert!(worktree_path.join("src/new.ts").exists());

    // Reads the tree and files by side.
    let head = sh(&clone_path, &["rev-parse", "refs/yarvis-review/pr-1/head"])
        .trim()
        .to_string();
    let base = sh(&clone_path, &["merge-base", &head, "origin/main"])
        .trim()
        .to_string();
    let tree = tree_paths(&*runners.local, &clone_path, &head)
        .await
        .unwrap();
    assert!(tree.contains(&"src/new.ts".to_string()));
    assert!(!tree.contains(&"src/old.ts".to_string()));
    assert_eq!(
        read_file(&runners, &clone_path, &head, "src/a.ts")
            .await
            .unwrap(),
        Some(FileAtSide {
            content: "export const a = 2;\nexport const b = 3;\n".into(),
            binary: false,
            too_large: false,
            size: 40,
        })
    );
    assert_eq!(
        read_file(&runners, &clone_path, &base, "src/a.ts")
            .await
            .unwrap()
            .unwrap()
            .content,
        "export const a = 1;\n"
    );
    // A NUL byte, and bytes that aren't UTF-8, both read as binary.
    for path in ["image.bin", "latin1.txt"] {
        let file = read_file(&runners, &clone_path, &head, path)
            .await
            .unwrap()
            .unwrap();
        assert!(file.binary && file.content.is_empty(), "{path}");
    }
    assert_eq!(
        read_file_at(&runners, &clone_path, &head, "big.txt", 1000, true)
            .await
            .unwrap(),
        Some(FileAtSide {
            content: String::new(),
            binary: false,
            too_large: true,
            size: 5000,
        })
    );
    // Absent on that side, a directory, or a glob: none of them is a file.
    for path in ["docs/gone.md", "src", "src/*.ts"] {
        assert_eq!(
            read_file(&runners, &clone_path, &head, path).await.unwrap(),
            None,
            "{path}"
        );
    }
    let err = read_file(&runners, &clone_path, &head, "../remote.git/config")
        .await
        .unwrap_err();
    assert!(err.to_string().contains("invalid path"));
    let renamed = file_diff_between(
        &*runners.local,
        &clone_path,
        &base,
        &head,
        "src/new.ts",
        Some("src/old.ts"),
    )
    .await
    .unwrap();
    assert!(renamed.contains("rename from src/old.ts"));
    assert!(renamed.contains("rename to src/new.ts"));
    let modified = file_diff_between(&*runners.local, &clone_path, &base, &head, "src/a.ts", None)
        .await
        .unwrap();
    assert!(modified.contains("-export const a = 1;"));
    assert!(modified.contains("+export const b = 3;"));

    // Resolves an Azure-style merge ref to its second parent.
    let azure = fetch_pr(
        &runners,
        &clone_path,
        2,
        &HeadSource::MergeParent("refs/pull/2/merge".into()),
        "main",
    )
    .await
    .unwrap();
    assert_eq!(
        azure.head_sha,
        sh(&remote.work, &["rev-parse", "feature"]).trim()
    );

    // Moves the worktree to a new head on refresh.
    let new_head = remote.push_to_pr("src/a.ts", "export const a = 3;\n");
    // Something a setup script might leave behind must not block the move.
    std::fs::write(worktree_path.join("src/a.ts"), "locally edited\n").unwrap();
    ensure_review_clone(&runners, &remote.url, &clone_path)
        .await
        .unwrap();
    let shas = fetch_pr(&runners, &clone_path, 1, &ref_head("1"), "main")
        .await
        .unwrap();
    assert_eq!(shas.head_sha, new_head);
    register_worktree(&*runners.local, &clone_path, &worktree_path, &shas.head_sha)
        .await
        .unwrap();
    prefetch_tree(&runners, &clone_path, &shas.head_sha)
        .await
        .unwrap();
    checkout_worktree(&*runners.local, &worktree_path, &shas.head_sha)
        .await
        .unwrap();
    assert_eq!(sh(&worktree_path, &["rev-parse", "HEAD"]).trim(), new_head);

    // Removes the worktree and keeps the clone.
    yarvis_git::remove_worktree(
        &*runners.local,
        &clone_path,
        &worktree_path,
        RemoveWorktree {
            force: true,
            workspace_root: &ws_dir,
        },
    )
    .await
    .unwrap();
    assert!(!worktree_path.exists());
    assert!(clone_path.join(".git").exists());
    assert!(
        !sh(&clone_path, &["worktree", "list", "--porcelain"])
            .contains(&*worktree_path.to_string_lossy())
    );

    // Hardened every command, and gave credentials only to network ones.
    let hardening = hardening_config(true);
    let calls = recording.calls.lock().unwrap().clone();
    assert!(calls.len() > 10);
    for (args, env) in &calls {
        let pairs = config_pairs(env);
        for pair in &hardening {
            assert!(pairs.contains(pair), "{args:?} lacks {pair:?}");
        }
        assert_eq!(env["GIT_NO_REPLACE_OBJECTS"], "1");
        let sub = subcommand(args);
        if [
            "checkout",
            "worktree",
            "rev-parse",
            "ls-tree",
            "cat-file",
            "merge-base",
            "rev-list",
            "remote",
        ]
        .contains(&sub)
        {
            assert!(!env.contains_key("YARVIS_GIT_TOKEN"), "{args:?}");
            assert_eq!(env["GIT_NO_LAZY_FETCH"], "1");
        }
        if ["clone", "fetch"].contains(&sub) {
            assert_eq!(env["YARVIS_GIT_TOKEN"], "tok-123", "{args:?}");
        }
    }
    assert!(calls.iter().any(|(a, _)| subcommand(a) == "checkout"));
    assert!(calls.iter().any(|(a, _)| subcommand(a) == "fetch"));
}

/// The network runner with `GIT_TRACE`, collecting the fetches git starts.
struct Tracing {
    env: BTreeMap<String, String>,
    fetches: Mutex<Vec<String>>,
}

impl GitRunner for Tracing {
    fn run(&self, args: Vec<String>, opts: GitRunOptions) -> GitFuture<'_> {
        Box::pin(async move {
            let mut argv = vec!["git".to_string()];
            argv.extend(args);
            let result = exec::run(
                &argv,
                RunOptions {
                    cwd: opts.cwd,
                    timeout: opts.timeout,
                    env: self.env.clone(),
                    stdin: opts.stdin.map(String::into_bytes),
                    without_env: Vec::new(),
                },
            )
            .await?;
            self.fetches.lock().unwrap().extend(
                result
                    .stderr
                    .lines()
                    .filter(|l| l.contains("built-in: git fetch origin"))
                    .map(str::to_string),
            );
            Ok(GitRunResult {
                stdout: result.stdout,
                stderr: result.stderr,
                exit_code: result.exit_code,
            })
        })
    }
}

#[tokio::test]
async fn lists_every_changed_file_with_sizes_prefetching_all_their_blobs_in_one_fetch() {
    let remote = TestRemote::new();
    let root = tempfile::tempdir().unwrap();
    // A fresh clone, so no blob is local yet.
    let fresh = root.path().join("fresh");
    let runners = test_runners();
    ensure_review_clone(&runners, &remote.url, &fresh)
        .await
        .unwrap();
    let shas = fetch_pr(&runners, &fresh, 1, &ref_head("1"), "main")
        .await
        .unwrap();

    let options = ReviewGitOptions {
        credentials: None,
        allow_file_protocol: true,
    };
    let mut env = review_git_env(&options, RunnerKind::Network);
    env.insert("GIT_TRACE".into(), "1".into());
    let tracing = Arc::new(Tracing {
        env,
        fetches: Mutex::new(Vec::new()),
    });
    let traced = ReviewGit {
        network: tracing.clone(),
        ..test_runners()
    };
    let files = changed_files_between(&traced, &fresh, &shas.merge_base_sha, &shas.head_sha)
        .await
        .unwrap();
    assert_eq!(tracing.fetches.lock().unwrap().len(), 1);

    let summary: Vec<(&str, ChangeStatus, Option<&str>, bool)> = files
        .iter()
        .map(|f| (f.path.as_str(), f.status, f.old_path.as_deref(), f.binary))
        .collect();
    assert_eq!(
        summary,
        vec![
            ("big.txt", ChangeStatus::Added, None, false),
            ("docs/gone.md", ChangeStatus::Deleted, None, false),
            ("huge.txt", ChangeStatus::Added, None, false),
            ("image.bin", ChangeStatus::Added, None, true),
            ("latin1.txt", ChangeStatus::Added, None, false),
            ("src/a.ts", ChangeStatus::Modified, None, false),
            (
                "src/new.ts",
                ChangeStatus::Renamed,
                Some("src/old.ts"),
                false
            ),
        ]
    );
    let big = files.iter().find(|f| f.path == "big.txt").unwrap();
    assert_eq!((big.old_size, big.new_size), (0, 5000));
    let gone = files.iter().find(|f| f.path == "docs/gone.md").unwrap();
    assert_eq!((gone.old_size, gone.new_size), (4, 0));
    // main's later commit is not part of the PR.
    assert!(!files.iter().any(|f| f.path == "later.md"));

    // Everything changed is local now: reading it needs no further fetch.
    let range = format!("{}..{}", shas.merge_base_sha, shas.head_sha);
    let missing = sh(
        &fresh,
        &["rev-list", "--objects", "--missing=print", &range],
    );
    assert!(missing.lines().all(|l| !l.starts_with('?')));

    // A file the PR didn't touch isn't local; reading it fetches just that blob.
    let readme = read_file(&traced, &fresh, &shas.head_sha, "README.md")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(readme.content, "# Test\n");
}

#[tokio::test]
async fn refuses_git_on_a_clone_whose_git_data_holds_a_symlink() {
    let remote = TestRemote::new();
    let root = tempfile::tempdir().unwrap();
    let clone = root.path().join("clone");
    let runners = test_runners();
    ensure_review_clone(&runners, &remote.url, &clone)
        .await
        .unwrap();
    std::os::unix::fs::symlink("/tmp", clone.join(".git/refs/heads/planted")).unwrap();
    let err = fetch_pr(&runners, &clone, 1, &ref_head("1"), "main")
        .await
        .unwrap_err();
    assert!(err.to_string().contains("symlink"), "{err}");
}

/// Every review runner's git sees the server's hardening, and every diff
/// leaves submodules out, so a PR's fake submodule can't run anything.
#[tokio::test]
async fn every_review_diff_is_hardened_and_ignores_submodules() {
    let remote = TestRemote::new();
    let root = tempfile::tempdir().unwrap();
    let clone = root.path().join("clone");
    let recording = Arc::new(Recording::default());
    let options = ReviewGitOptions {
        credentials: None,
        allow_file_protocol: true,
    };
    let runners = review_git_with(&options, recording.clone());
    ensure_review_clone(&runners, &remote.url, &clone)
        .await
        .unwrap();
    let shas = fetch_pr(&runners, &clone, 1, &ref_head("1"), "main")
        .await
        .unwrap();
    let (from, to) = (&shas.merge_base_sha, &shas.head_sha);
    changed_files_between(&runners, &clone, from, to)
        .await
        .unwrap();
    file_diff_between(&*runners.local, &clone, from, to, "src/a.ts", None)
        .await
        .unwrap();
    file_diff_capped(&*runners.search, &clone, from, to, "src/a.ts", None, 10_000)
        .await
        .unwrap();

    let calls = recording.calls.lock().unwrap();
    let hardening = config_pairs(&hardened_git_env());
    for (args, env) in calls.iter() {
        let pairs = config_pairs(env);
        for pair in &hardening {
            assert!(pairs.contains(pair), "{args:?} lacks {pair:?}");
        }
    }
    let diffs: Vec<&Vec<String>> = calls
        .iter()
        .map(|(args, _)| args)
        .filter(|args| subcommand(args) == "diff")
        .collect();
    assert_eq!(diffs.len(), 3, "{diffs:?}");
    for args in diffs {
        assert!(
            args.iter().any(|a| a == "--ignore-submodules=all"),
            "{args:?}"
        );
    }
}

#[tokio::test]
async fn takes_a_draft_commit_whose_deltas_need_a_blob_the_clone_never_fetched() {
    let remote = TestRemote::new();
    let lines: Vec<String> = (0..4000)
        .map(|n| format!("line {n} {}", n * 7919))
        .collect();
    std::fs::write(remote.work.join("long.txt"), lines.join("\n")).unwrap();
    sh(&remote.work, &["add", "-A"]);
    sh(&remote.work, &["commit", "-q", "-m", "a long file"]);
    let bare = remote.bare.to_string_lossy().into_owned();
    sh(&remote.work, &["push", "-q", &bare, "main"]);

    let root = tempfile::tempdir().unwrap();
    let clone_path = root.path().join("clone");
    let runners = test_runners();
    ensure_review_clone(&runners, &remote.url, &clone_path)
        .await
        .unwrap();
    // The session's own clone, with a commit it hasn't pushed.
    let session = root.path().join("session");
    let session_s = session.to_string_lossy().into_owned();
    sh(root.path(), &["clone", "-q", &remote.url, &session_s]);
    let mut edited = lines;
    edited[2000] = "changed".into();
    std::fs::write(session.join("long.txt"), edited.join("\n")).unwrap();
    sh(&session, &["commit", "-q", "-am", "draft"]);
    let head = sh(&session, &["rev-parse", "HEAD"]).trim().to_string();

    let id = Uuid::new_v4();
    let shas = fetch_draft(&runners, &clone_path, &session, id, &head, "main")
        .await
        .unwrap();
    assert_eq!(shas.head_sha, head);
    assert_eq!(shas.merge_base_sha, shas.base_sha);
    let read = sh(&clone_path, &["show", &format!("{head}:long.txt")]);
    assert_eq!(read, edited.join("\n"));

    drop_draft(&runners, &clone_path, id).await.unwrap();
    assert_eq!(
        sh(&clone_path, &["for-each-ref", "refs/yarvis-review/"]),
        ""
    );
}
