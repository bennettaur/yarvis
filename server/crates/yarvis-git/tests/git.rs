mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use common::{GIT_TEST_ENV, git, git_raw, strings};
use yarvis_git::runner::{exit, stdout};
use yarvis_git::*;

fn calls_eq(calls: &[Vec<String>], i: usize, expected: &[&str]) {
    assert_eq!(calls[i], strings(expected), "call {i}");
}

const HOOKS_AND_LFS_OFF: [&str; 8] = [
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "filter.lfs.process=",
    "-c",
    "filter.lfs.smudge=",
    "-c",
    "filter.lfs.required=false",
];

/// `args` after the options that switch hooks and the LFS filter off.
fn hooks_and_lfs_off(args: &[&str]) -> Vec<String> {
    strings(&[&HOOKS_AND_LFS_OFF[..], args].concat())
}

fn tempdir() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("yarvis-wt-")
        .tempdir()
        .unwrap()
}

// detectDefaultBranch

#[tokio::test]
async fn asks_the_remote_which_branch_its_head_points_at() {
    let runner = FakeGitRunner::new(|args| {
        if args[0] == "ls-remote" {
            stdout("ref: refs/heads/trunk\tHEAD\n0123abcd\tHEAD\n")
        } else {
            GitRunResult::default()
        }
    });
    assert_eq!(
        detect_default_branch(&runner, Path::new("/repo"))
            .await
            .unwrap(),
        Some("trunk".into())
    );
    calls_eq(
        &runner.calls(),
        0,
        &["ls-remote", "--symref", "origin", "HEAD"],
    );
}

#[tokio::test]
async fn never_reads_the_local_origin_head_which_a_session_can_write() {
    let runner = FakeGitRunner::new(|args| {
        if args[0] == "symbolic-ref" {
            stdout("origin/planted\n")
        } else {
            exit(1, "")
        }
    });
    assert_eq!(
        detect_default_branch(&runner, Path::new("/repo"))
            .await
            .unwrap(),
        None
    );
    assert!(!runner.calls().iter().any(|c| c[0] == "symbolic-ref"));
}

#[tokio::test]
async fn returns_none_when_the_remote_cant_be_reached_or_doesnt_say() {
    let unreachable = FakeGitRunner::new(|_| exit(128, ""));
    assert_eq!(
        detect_default_branch(&unreachable, Path::new("/repo"))
            .await
            .unwrap(),
        None
    );
    let silent = FakeGitRunner::new(|_| stdout("0123abcd\tHEAD\n"));
    assert_eq!(
        detect_default_branch(&silent, Path::new("/repo"))
            .await
            .unwrap(),
        None
    );
}

// fetchRemote

#[tokio::test]
async fn fetches_every_branch_with_prune_and_the_hooks_off() {
    let runner = FakeGitRunner::ok();
    fetch_remote(&runner, Path::new("/repo")).await.unwrap();
    calls_eq(
        &runner.calls(),
        0,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "fetch",
            "origin",
            "--prune",
        ],
    );
}

// updateDefaultBranch

#[tokio::test]
async fn fetches_the_branch_with_prune_and_no_checkout() {
    let runner = FakeGitRunner::ok();
    update_default_branch(&runner, Path::new("/repo"), "main")
        .await
        .unwrap();
    calls_eq(&runner.calls(), 0, &["fetch", "origin", "main", "--prune"]);
}

// branchExists

#[tokio::test]
async fn maps_a_zero_exit_to_true_and_non_zero_to_false() {
    let present = FakeGitRunner::ok();
    assert!(
        branch_exists(&present, Path::new("/repo"), "feature")
            .await
            .unwrap()
    );
    let absent = FakeGitRunner::new(|_| exit(1, ""));
    assert!(
        !branch_exists(&absent, Path::new("/repo"), "feature")
            .await
            .unwrap()
    );
}

// createWorktree

#[tokio::test]
async fn prunes_then_adds_a_worktree_branched_from_origin_base() {
    let parent = tempdir();
    let runner = FakeGitRunner::ok();
    let worktree_path = parent.path().join("service-a");
    create_worktree(
        &runner,
        Path::new("/repo"),
        &worktree_path,
        "yarvis/task",
        "main",
    )
    .await
    .unwrap();
    let calls = runner.calls();
    calls_eq(&calls, 0, &["worktree", "prune"]);
    calls_eq(
        &calls,
        1,
        &[
            "worktree",
            "add",
            "-b",
            "yarvis/task",
            worktree_path.to_str().unwrap(),
            "refs/remotes/origin/main",
        ],
    );
}

// existingWorktree

/// A runner answering `worktree list` with the given NUL-separated records.
fn listing(records: &[String]) -> FakeGitRunner {
    let out: String = records.iter().map(|r| format!("{r}\0")).collect();
    FakeGitRunner::new(move |args| {
        if args[0] == "worktree" && args[1] == "list" {
            stdout(&out)
        } else {
            GitRunResult::default()
        }
    })
}

/// One porcelain record: fields NUL-terminated, closed by an empty field.
fn record(fields: &[&str]) -> String {
    fields.join("\0")
}

#[tokio::test]
async fn prunes_before_listing_so_a_folder_deleted_out_of_band_reads_as_free() {
    let runner = listing(&[]);
    assert_eq!(
        existing_worktree(&runner, Path::new("/repo"), Path::new("/ws/service-a"))
            .await
            .unwrap(),
        None
    );
    let calls = runner.calls();
    calls_eq(&calls, 0, &["worktree", "prune"]);
    // `-z`, so a path containing a newline can't be read as a record boundary.
    calls_eq(&calls, 1, &["worktree", "list", "--porcelain", "-z"]);
}

#[tokio::test]
async fn answers_with_the_branch_checked_out_at_the_path() {
    let runner = listing(&[
        record(&["worktree /repo", "HEAD abc", "branch refs/heads/main"]),
        record(&[
            "worktree /ws/service-a",
            "HEAD def",
            "branch refs/heads/yarvis/task",
        ]),
    ]);
    assert_eq!(
        existing_worktree(&runner, Path::new("/repo"), Path::new("/ws/service-a"))
            .await
            .unwrap(),
        Some(ExistingWorktree {
            branch: Some("yarvis/task".into())
        })
    );
}

#[tokio::test]
async fn reports_a_detached_worktree_as_having_no_branch() {
    let runner = listing(&[record(&["worktree /ws/service-a", "HEAD def", "detached"])]);
    assert_eq!(
        existing_worktree(&runner, Path::new("/repo"), Path::new("/ws/service-a"))
            .await
            .unwrap(),
        Some(ExistingWorktree { branch: None })
    );
}

#[tokio::test]
async fn reads_a_record_carrying_extra_attribute_lines() {
    // `locked`/`prunable` sit alongside the fields we want, so matching by
    // prefix rather than by position is what keeps the parse honest.
    let runner = listing(&[record(&[
        "worktree /ws/service-a",
        "HEAD def",
        "branch refs/heads/yarvis/task",
        "locked",
    ])]);
    assert_eq!(
        existing_worktree(&runner, Path::new("/repo"), Path::new("/ws/service-a"))
            .await
            .unwrap(),
        Some(ExistingWorktree {
            branch: Some("yarvis/task".into())
        })
    );
}

#[tokio::test]
async fn reads_a_path_containing_a_newline_which_is_why_z_is_asked_for() {
    let runner = listing(&[
        record(&[
            "worktree /ws/odd\nworktree /ws/service-a",
            "HEAD def",
            "branch refs/heads/decoy",
        ]),
        record(&[
            "worktree /ws/service-a",
            "HEAD abc",
            "branch refs/heads/yarvis/task",
        ]),
    ]);
    assert_eq!(
        existing_worktree(&runner, Path::new("/repo"), Path::new("/ws/service-a"))
            .await
            .unwrap(),
        Some(ExistingWorktree {
            branch: Some("yarvis/task".into())
        })
    );
}

#[tokio::test]
async fn returns_none_for_a_path_no_worktree_is_registered_at() {
    let runner = listing(&[record(&[
        "worktree /ws/other",
        "HEAD def",
        "branch refs/heads/other",
    ])]);
    assert_eq!(
        existing_worktree(&runner, Path::new("/repo"), Path::new("/ws/service-a"))
            .await
            .unwrap(),
        None
    );
}

#[tokio::test]
async fn matches_through_a_symlinked_path_which_is_what_git_reports() {
    // The workspaces root sits under /var on macOS, which git resolves to
    // /private/var; a plain string compare would call the path free and then
    // fail on `worktree add`.
    let parent = tempdir();
    let worktree_path = parent.path().join("service-a");
    std::fs::create_dir(&worktree_path).unwrap();
    let real = std::fs::canonicalize(&worktree_path).unwrap();
    let runner = listing(&[record(&[
        &format!("worktree {}", real.display()),
        "HEAD def",
        "branch refs/heads/yarvis/task",
    ])]);
    assert_eq!(
        existing_worktree(&runner, Path::new("/repo"), &worktree_path)
            .await
            .unwrap(),
        Some(ExistingWorktree {
            branch: Some("yarvis/task".into())
        })
    );
}

#[tokio::test]
async fn names_an_unrelated_directory_occupying_the_path_rather_than_letting_the_add_fail() {
    let parent = tempdir();
    let worktree_path = parent.path().join("service-a");
    std::fs::create_dir(&worktree_path).unwrap();
    std::fs::write(worktree_path.join("stray"), "").unwrap();
    let err = existing_worktree(&listing(&[]), Path::new("/repo"), &worktree_path)
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("remove it to provision again"),
        "{err}"
    );
}

#[tokio::test]
async fn names_a_file_on_the_path_too() {
    let parent = tempdir();
    let worktree_path = parent.path().join("service-a");
    std::fs::write(&worktree_path, "").unwrap();
    let err = existing_worktree(&listing(&[]), Path::new("/repo"), &worktree_path)
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("remove it to provision again"),
        "{err}"
    );
}

#[tokio::test]
async fn treats_an_empty_leftover_folder_as_free_which_git_accepts() {
    let parent = tempdir();
    let worktree_path = parent.path().join("service-a");
    std::fs::create_dir(&worktree_path).unwrap();
    assert_eq!(
        existing_worktree(&listing(&[]), Path::new("/repo"), &worktree_path)
            .await
            .unwrap(),
        None
    );
}

// listWorktrees

#[tokio::test]
async fn lists_each_worktree_with_its_branch_leaving_out_a_bare_entry() {
    let rec = |fields: &[&str]| format!("{}\0\0", fields.join("\0"));
    let out = rec(&["worktree /repo.git", "bare"])
        + &rec(&[
            "worktree /ws/api",
            "HEAD abc",
            "branch refs/heads/stack/api",
        ])
        + &rec(&["worktree /ws/scratch", "HEAD def", "detached"]);
    let runner = FakeGitRunner::new(move |args| {
        if args[0] == "worktree" {
            stdout(&out)
        } else {
            GitRunResult::default()
        }
    });
    assert_eq!(
        list_worktrees(&runner, Path::new("/repo.git"))
            .await
            .unwrap(),
        vec![
            WorktreeEntry {
                path: "/ws/api".into(),
                branch: Some("stack/api".into())
            },
            WorktreeEntry {
                path: "/ws/scratch".into(),
                branch: None
            },
        ]
    );
}

// nearestBaseRef

/// A real repo, since which branch is nearest depends on the commit graph:
/// `main`, `auth` stacked on it, `api` stacked on `auth`, and `docs` cut from
/// `main` beside them.
struct StackedRepo {
    dir: tempfile::TempDir,
}

impl StackedRepo {
    async fn new() -> Self {
        let repo = Self {
            dir: tempfile::Builder::new()
                .prefix("yarvis-stack-")
                .tempdir()
                .unwrap(),
        };
        repo.git(&["init", "-b", "main"]).await;
        repo.commit("base").await;
        repo.git(&["checkout", "-b", "auth"]).await;
        repo.commit("auth-1").await;
        repo.commit("auth-2").await;
        repo.git(&["checkout", "-b", "api"]).await;
        repo.commit("api-1").await;
        repo.git(&["checkout", "-b", "docs", "main"]).await;
        repo.commit("docs-1").await;
        repo
    }

    async fn git(&self, args: &[&str]) {
        let mut full = vec![
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
        ];
        full.extend(args);
        let result = default_git_runner()
            .run(strings(&full), GitRunOptions::in_dir(self.dir.path()))
            .await
            .unwrap();
        assert_eq!(result.exit_code, 0, "{}", result.stderr);
    }

    async fn commit(&self, file: &str) {
        std::fs::write(self.dir.path().join(file), file).unwrap();
        self.git(&["add", file]).await;
        self.git(&["commit", "-m", file]).await;
    }

    async fn nearest(&self) -> String {
        let candidates = strings(&["refs/heads/auth", "refs/heads/api", "refs/heads/docs"]);
        nearest_base_ref(default_git_runner(), self.dir.path(), "main", &candidates)
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn picks_the_branch_a_layer_is_stacked_on() {
    let repo = StackedRepo::new().await;
    repo.git(&["checkout", "api"]).await;
    assert_eq!(repo.nearest().await, "refs/heads/auth");
}

#[tokio::test]
async fn falls_back_to_the_base_for_the_bottom_layer_skipping_the_layer_above_it() {
    let repo = StackedRepo::new().await;
    repo.git(&["checkout", "auth"]).await;
    assert_eq!(repo.nearest().await, "main");
}

// A layer below that gained commits since isn't an ancestor any more, but its
// fork point is still the closest: the state `gh stack rebase` exists for.
#[tokio::test]
async fn still_finds_a_parent_that_moved_on_after_the_layer_was_cut() {
    let repo = StackedRepo::new().await;
    repo.git(&["checkout", "auth"]).await;
    repo.commit("auth-3").await;
    repo.git(&["checkout", "api"]).await;
    assert_eq!(repo.nearest().await, "refs/heads/auth");
}

// Two branches cut from the same commit fork from each other exactly where
// they fork from main, and neither is stacked on the other.
#[tokio::test]
async fn prefers_the_base_over_an_unrelated_branch_cut_from_the_same_commit() {
    let repo = StackedRepo::new().await;
    repo.git(&["checkout", "docs"]).await;
    assert_eq!(repo.nearest().await, "main");
}

// fetchBranch

#[tokio::test]
async fn fetches_a_single_branch_with_no_checkout() {
    let runner = FakeGitRunner::ok();
    fetch_branch(&runner, Path::new("/repo"), "feat/login")
        .await
        .unwrap();
    calls_eq(&runner.calls(), 0, &["fetch", "origin", "feat/login"]);
}

// remoteExists

#[tokio::test]
async fn runs_exactly_ls_remote_url_with_a_30_second_timeout() {
    let runner = FakeGitRunner::ok();
    remote_exists(&runner, "git@github.com:acme/widget.git")
        .await
        .unwrap();
    let calls = runner.calls_with_options();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].0,
        strings(&["ls-remote", "git@github.com:acme/widget.git"])
    );
    assert_eq!(calls[0].1.timeout, Some(Duration::from_secs(30)));
}

#[tokio::test]
async fn resolves_for_an_empty_repo_with_no_refs() {
    let runner = FakeGitRunner::new(|_| stdout(""));
    remote_exists(&runner, "https://github.com/acme/empty.git")
        .await
        .unwrap();
}

#[tokio::test]
async fn remote_exists_fails_with_gits_stderr() {
    let runner = FakeGitRunner::new(|_| exit(128, "ERROR: Repository not found."));
    let err = remote_exists(&runner, "git@github.com:acme/nope.git")
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Repository not found"), "{err}");
}

// listRemoteBranches

#[tokio::test]
async fn strips_the_origin_prefix_and_drops_origin_head() {
    let runner = FakeGitRunner::new(|_| stdout("origin/HEAD\norigin/main\norigin/feat/login\n"));
    assert_eq!(
        list_remote_branches(&runner, Path::new("/repo"))
            .await
            .unwrap(),
        strings(&["main", "feat/login"])
    );
    calls_eq(
        &runner.calls(),
        0,
        &[
            "for-each-ref",
            "--format=%(refname:short)",
            "refs/remotes/origin",
        ],
    );
}

// addExistingBranchWorktree

#[tokio::test]
async fn checks_out_the_local_branch_when_there_is_one() {
    let parent = tempdir();
    let runner = FakeGitRunner::ok();
    let worktree_path = parent.path().join("service-a");
    add_existing_branch_worktree(&runner, Path::new("/repo"), &worktree_path, "feat/login")
        .await
        .unwrap();
    let calls = runner.calls();
    calls_eq(&calls, 0, &["worktree", "prune"]);
    calls_eq(
        &calls,
        1,
        &["rev-parse", "--verify", "--quiet", "refs/heads/feat/login"],
    );
    calls_eq(
        &calls,
        2,
        &[
            "worktree",
            "add",
            worktree_path.to_str().unwrap(),
            "feat/login",
        ],
    );
}

#[tokio::test]
async fn tracks_the_remote_branch_named_in_full_when_there_is_no_local_one() {
    // A bare name would let git pick any remote's ref of that name.
    let parent = tempdir();
    let runner = FakeGitRunner::new(|args| {
        if args[0] == "rev-parse" {
            exit(1, "")
        } else {
            GitRunResult::default()
        }
    });
    let worktree_path = parent.path().join("service-a");
    add_existing_branch_worktree(&runner, Path::new("/repo"), &worktree_path, "feat/login")
        .await
        .unwrap();
    calls_eq(
        &runner.calls(),
        2,
        &[
            "worktree",
            "add",
            "--track",
            "-b",
            "feat/login",
            worktree_path.to_str().unwrap(),
            "refs/remotes/origin/feat/login",
        ],
    );
}

// ensurePrimaryClone

#[tokio::test]
async fn turns_off_fetching_tags_on_a_new_clone_and_on_one_already_there() {
    let parent = tempfile::Builder::new()
        .prefix("yarvis-clone-")
        .tempdir()
        .unwrap();
    let existing = parent.path().join("existing");
    std::fs::create_dir_all(existing.join(".git")).unwrap();
    let runner = FakeGitRunner::ok();
    ensure_primary_clone(&runner, "https://github.com/acme/api.git", &existing)
        .await
        .unwrap();
    assert_eq!(
        runner.calls(),
        vec![strings(&["config", "remote.origin.tagOpt", "--no-tags"])]
    );

    let fresh = parent.path().join("fresh");
    let second = FakeGitRunner::ok();
    ensure_primary_clone(&second, "https://github.com/acme/api.git", &fresh)
        .await
        .unwrap();
    assert_eq!(
        second.calls(),
        vec![
            strings(&[
                "clone",
                "https://github.com/acme/api.git",
                fresh.to_str().unwrap()
            ]),
            strings(&["config", "remote.origin.tagOpt", "--no-tags"]),
        ]
    );
}

// removeWorktree

/// A real clone with one commit, and a worktree of it inside a workspace
/// folder.
struct CloneWithWorktree {
    _parent: tempfile::TempDir,
    clone: PathBuf,
    workspace_root: PathBuf,
    worktree_path: PathBuf,
}

fn clone_with_worktree() -> CloneWithWorktree {
    let parent = tempdir();
    let clone = parent.path().join("clone");
    std::fs::create_dir(&clone).unwrap();
    git(&clone, &["init", "-q", "-b", "main"]);
    std::fs::write(clone.join("a.txt"), "a").unwrap();
    git(&clone, &["add", "-A"]);
    git(&clone, &["commit", "-qm", "init"]);
    let workspace_root = parent.path().join("ws");
    let worktree_path = workspace_root.join("service-a");
    git(
        &clone,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "task",
            worktree_path.to_str().unwrap(),
        ],
    );
    CloneWithWorktree {
        _parent: parent,
        clone,
        workspace_root,
        worktree_path,
    }
}

impl CloneWithWorktree {
    async fn remove(&self, path: &Path, force: bool) -> Result<(), GitError> {
        remove_worktree(
            default_git_runner(),
            &self.clone,
            path,
            RemoveWorktree {
                force,
                workspace_root: &self.workspace_root,
            },
        )
        .await
    }

    async fn registered_paths(&self) -> Vec<PathBuf> {
        list_worktrees(default_git_runner(), &self.clone)
            .await
            .unwrap()
            .into_iter()
            .map(|e| std::fs::canonicalize(e.path).unwrap())
            .collect()
    }

    fn only_the_clone(&self) -> Vec<PathBuf> {
        vec![std::fs::canonicalize(&self.clone).unwrap()]
    }
}

#[tokio::test]
async fn removes_a_registered_worktree() {
    let t = clone_with_worktree();
    t.remove(&t.worktree_path, false).await.unwrap();
    assert!(!t.worktree_path.exists());
    assert_eq!(t.registered_paths().await, t.only_the_clone());
}

#[tokio::test]
async fn refuses_a_dirty_worktree_without_force_and_discards_it_with_force() {
    let t = clone_with_worktree();
    std::fs::write(t.worktree_path.join("a.txt"), "changed").unwrap();
    let err = t.remove(&t.worktree_path, false).await.unwrap_err();
    assert!(err.to_string().contains("worktree remove"), "{err}");
    t.remove(&t.worktree_path, true).await.unwrap();
    assert!(!t.worktree_path.exists());
}

#[tokio::test]
async fn treats_a_worktree_whose_folder_is_already_gone_as_removed() {
    let t = clone_with_worktree();
    std::fs::remove_dir_all(&t.worktree_path).unwrap();
    t.remove(&t.worktree_path, false).await.unwrap();
    assert_eq!(t.registered_paths().await, t.only_the_clone());
}

#[tokio::test]
async fn succeeds_on_a_retry_after_git_already_let_go_of_the_worktree() {
    let t = clone_with_worktree();
    t.remove(&t.worktree_path, false).await.unwrap();
    t.remove(&t.worktree_path, false).await.unwrap();
    assert!(!t.worktree_path.exists());
    assert_eq!(t.registered_paths().await, t.only_the_clone());
}

#[tokio::test]
async fn keeps_leftover_files_without_force_and_deletes_them_with_force() {
    let t = clone_with_worktree();
    t.remove(&t.worktree_path, false).await.unwrap();
    std::fs::create_dir_all(t.worktree_path.join("node_modules")).unwrap();
    std::fs::write(t.worktree_path.join("node_modules").join("x.js"), "").unwrap();

    let err = t.remove(&t.worktree_path, false).await.unwrap_err();
    assert!(
        err.to_string().contains("force remove to delete it"),
        "{err}"
    );
    assert!(t.worktree_path.exists());

    t.remove(&t.worktree_path, true).await.unwrap();
    assert!(!t.worktree_path.exists());
}

#[tokio::test]
async fn treats_a_plain_file_at_the_path_as_leftover_too() {
    let t = clone_with_worktree();
    t.remove(&t.worktree_path, false).await.unwrap();
    std::fs::write(&t.worktree_path, "").unwrap();
    let err = t.remove(&t.worktree_path, false).await.unwrap_err();
    assert!(
        err.to_string().contains("force remove to delete it"),
        "{err}"
    );
    t.remove(&t.worktree_path, true).await.unwrap();
    assert!(!t.worktree_path.exists());
}

#[tokio::test]
async fn clears_an_empty_leftover_folder_without_force() {
    let t = clone_with_worktree();
    t.remove(&t.worktree_path, false).await.unwrap();
    std::fs::create_dir(&t.worktree_path).unwrap();
    t.remove(&t.worktree_path, false).await.unwrap();
    assert!(!t.worktree_path.exists());
}

// The path comes from the repo's display name, which isn't validated: a repo
// named `..` must not turn a force archive into deleting the workspaces root.
#[tokio::test]
async fn never_deletes_a_path_that_isnt_directly_inside_the_workspace_folder_even_with_force() {
    let t = clone_with_worktree();
    t.remove(&t.worktree_path, false).await.unwrap();
    std::fs::write(t.workspace_root.join("AGENTS.md"), "").unwrap();

    for path in [
        t.workspace_root.join(".."),
        t.workspace_root.join("."),
        t.workspace_root.clone(),
    ] {
        let err = t.remove(&path, true).await.unwrap_err();
        assert!(
            err.to_string().contains("outside its workspace folder"),
            "{}: {err}",
            path.display()
        );
    }
    assert!(t.workspace_root.join("AGENTS.md").exists());
    assert!(t.clone.exists());
}

#[tokio::test]
async fn keeps_gits_own_error_when_it_cant_check_whether_the_worktree_is_registered() {
    let runner = FakeGitRunner::new(|args| {
        if args[1] == "remove" {
            exit(1, "remove went wrong")
        } else {
            exit(1, "prune went wrong")
        }
    });
    let err = remove_worktree(
        &runner,
        Path::new("/repo"),
        Path::new("/ws/service-a"),
        RemoveWorktree {
            force: true,
            workspace_root: Path::new("/ws"),
        },
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("remove went wrong"), "{err}");
}

// A prune skips a locked worktree, so git still holds it after its folder is
// gone; that must surface git's error, not read as already removed.
#[tokio::test]
async fn doesnt_count_a_locked_worktree_with_its_folder_gone_as_removed() {
    let t = clone_with_worktree();
    git(
        &t.clone,
        &["worktree", "lock", t.worktree_path.to_str().unwrap()],
    );
    std::fs::remove_dir_all(&t.worktree_path).unwrap();
    let err = t.remove(&t.worktree_path, true).await.unwrap_err();
    assert!(err.to_string().contains("locked"), "{err}");
}

#[tokio::test]
async fn gives_the_removal_longer_than_the_default_two_minute_timeout() {
    let t = clone_with_worktree();
    let runner = FakeGitRunner::with_options(|_, _| GitRunResult::default());
    remove_worktree(
        &runner,
        &t.clone,
        &t.worktree_path,
        RemoveWorktree {
            force: false,
            workspace_root: &t.workspace_root,
        },
    )
    .await
    .unwrap();
    let timeout = runner
        .calls_with_options()
        .into_iter()
        .find(|(args, _)| args[1] == "remove")
        .and_then(|(_, opts)| opts.timeout);
    assert!(timeout.unwrap() > Duration::from_secs(120));
}

// archive cleanup helpers

/// A clone whose `origin/main` is its first commit, with a worktree in a
/// workspace folder.
struct CloneWithOrigin {
    _parent: tempfile::TempDir,
    clone: PathBuf,
    workspace_root: PathBuf,
    own: PathBuf,
}

fn clone_with_origin() -> CloneWithOrigin {
    let parent = tempfile::Builder::new()
        .prefix("yarvis-landed-")
        .tempdir()
        .unwrap();
    let clone = parent.path().join("clone");
    std::fs::create_dir(&clone).unwrap();
    git(&clone, &["init", "-q", "-b", "main"]);
    std::fs::write(clone.join("a.txt"), "a").unwrap();
    git(&clone, &["add", "-A"]);
    git(&clone, &["commit", "-qm", "init"]);
    git(&clone, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    let workspace_root = parent.path().join("ws");
    let own = workspace_root.join("service-a");
    git(
        &clone,
        &["worktree", "add", "-q", "-b", "task", own.to_str().unwrap()],
    );
    CloneWithOrigin {
        _parent: parent,
        clone,
        workspace_root,
        own,
    }
}

impl CloneWithOrigin {
    fn commit(&self, name: &str) {
        std::fs::write(self.own.join(name), name).unwrap();
        git(&self.own, &["add", "-A"]);
        git(&self.own, &["commit", "-qm", name]);
    }

    fn rev(&self, r: &str) -> String {
        git(&self.clone, &["rev-parse", r]).trim().to_string()
    }

    async fn landed(&self, branch: &str, pr_merged: bool) -> Option<String> {
        landed_tip(default_git_runner(), &self.clone, branch, "main", pr_merged)
            .await
            .unwrap()
    }

    async fn unpushed(&self, merged_head: Option<&str>) -> Result<u64, GitError> {
        unpushed_commit_count(
            default_git_runner(),
            &self.clone,
            "refs/heads/task",
            merged_head,
        )
        .await
    }

    async fn remove_own(&self) {
        remove_worktree(
            default_git_runner(),
            &self.clone,
            &self.own,
            RemoveWorktree {
                force: false,
                workspace_root: &self.workspace_root,
            },
        )
        .await
        .unwrap();
    }

    async fn exists(&self, branch: &str) -> bool {
        branch_exists(default_git_runner(), &self.clone, branch)
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn counts_a_branch_the_base_already_contains_as_landed_and_returns_its_tip() {
    let t = clone_with_origin();
    let tip = t.rev("refs/heads/task");
    assert_eq!(t.landed("task", false).await, Some(tip));
}

#[tokio::test]
async fn never_counts_a_branch_that_points_at_another_branch_as_landed() {
    let t = clone_with_origin();
    git(&t.clone, &["branch", "other", "refs/heads/task"]);
    git(
        &t.clone,
        &["symbolic-ref", "refs/heads/alias", "refs/heads/other"],
    );
    assert_eq!(t.landed("alias", true).await, None);
}

#[tokio::test]
async fn doesnt_count_a_branch_with_its_own_commits_as_landed_unless_its_pr_merged() {
    let t = clone_with_origin();
    t.commit("b.txt");
    assert_eq!(t.landed("task", false).await, None);
    assert!(t.landed("task", true).await.is_some());
}

#[tokio::test]
async fn keeps_a_merged_branch_with_commits_its_remote_branch_doesnt_have() {
    let t = clone_with_origin();
    t.commit("pushed.txt");
    git(
        &t.clone,
        &["update-ref", "refs/remotes/origin/task", "refs/heads/task"],
    );
    assert!(t.landed("task", true).await.is_some());

    t.commit("after-merge.txt");
    assert_eq!(t.landed("task", true).await, None);
}

#[tokio::test]
async fn counts_the_commits_on_a_branch_that_no_remote_has() {
    let t = clone_with_origin();
    assert_eq!(t.unpushed(None).await.unwrap(), 0);
    t.commit("one.txt");
    t.commit("two.txt");
    assert_eq!(t.unpushed(None).await.unwrap(), 2);
}

#[tokio::test]
async fn counts_a_squash_merged_branchs_commits_as_kept_by_its_pr_but_not_work_after_it() {
    let t = clone_with_origin();
    t.commit("pushed.txt");
    let pr_head = t.rev("refs/heads/task");
    // Squash-merge onto main. The branch has no remote branch, as after a
    // pruning fetch.
    let squash = git(
        &t.clone,
        &[
            "commit-tree",
            "refs/heads/task^{tree}",
            "-p",
            "refs/remotes/origin/main",
            "-m",
            "squash",
        ],
    );
    git(
        &t.clone,
        &["update-ref", "refs/remotes/origin/main", squash.trim()],
    );

    assert_eq!(t.unpushed(None).await.unwrap(), 1);
    assert_eq!(t.unpushed(Some(&pr_head)).await.unwrap(), 0);

    t.commit("after-merge.txt");
    assert_eq!(t.unpushed(Some(&pr_head)).await.unwrap(), 1);
}

#[tokio::test]
async fn fails_rather_than_counts_when_the_merged_head_isnt_in_the_clone() {
    let t = clone_with_origin();
    assert!(t.unpushed(Some(&"e".repeat(40))).await.is_err());
}

#[tokio::test]
async fn refuses_a_merged_head_that_isnt_a_commit_id_before_it_reaches_git() {
    let t = clone_with_origin();
    let sha = "a".repeat(40);
    for bad in [
        "--all".to_string(),
        format!("{sha} --all"),
        format!("--all {sha}"),
        sha[1..].to_string(),
        format!("{sha}b"),
    ] {
        let err = t.unpushed(Some(&bad)).await.unwrap_err();
        assert!(err.to_string().contains("not a commit id"), "{bad}: {err}");
    }
}

#[tokio::test]
async fn sees_untracked_files_as_changes_a_worktree_removal_would_refuse_to_drop() {
    let t = clone_with_origin();
    assert!(
        !has_uncommitted_changes(default_git_runner(), &t.own)
            .await
            .unwrap()
    );
    std::fs::write(t.own.join("notes.txt"), "notes").unwrap();
    assert!(
        has_uncommitted_changes(default_git_runner(), &t.own)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn doesnt_count_a_branch_that_isnt_there_as_landed() {
    let t = clone_with_origin();
    assert_eq!(t.landed("gone", true).await, None);
}

#[tokio::test]
async fn deletes_a_branch_once_no_worktree_has_it_checked_out() {
    let t = clone_with_origin();
    let err = delete_branch(default_git_runner(), &t.clone, "task", None)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("branch -D"), "{err}");
    t.remove_own().await;
    delete_branch(default_git_runner(), &t.clone, "task", None)
        .await
        .unwrap();
    assert!(!t.exists("task").await);
}

#[tokio::test]
async fn deletes_a_branch_at_the_tip_it_was_checked_at_with_its_config() {
    let t = clone_with_origin();
    let tip = t.rev("refs/heads/task");
    git(
        &t.clone,
        &["config", "branch.task.merge", "refs/heads/task"],
    );
    let err = delete_branch(default_git_runner(), &t.clone, "task", Some(&tip))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("checked out"), "{err}");
    t.remove_own().await;
    delete_branch(default_git_runner(), &t.clone, "task", Some(&tip))
        .await
        .unwrap();
    assert!(!t.exists("task").await);
    let config = git_raw(&t.clone, &["config", "--get-regexp", "^branch\\.task\\."]);
    assert_eq!(String::from_utf8_lossy(&config.stdout), "");
}

#[tokio::test]
async fn deletes_only_the_symref_when_the_branch_points_at_another_branch() {
    let t = clone_with_origin();
    git(&t.clone, &["branch", "other", "refs/heads/task"]);
    git(
        &t.clone,
        &["symbolic-ref", "refs/heads/alias", "refs/heads/other"],
    );
    let tip = t.rev("refs/heads/other");
    delete_branch(default_git_runner(), &t.clone, "alias", Some(&tip))
        .await
        .unwrap();
    assert!(t.exists("other").await);
    assert!(!t.exists("alias").await);
}

#[tokio::test]
async fn keeps_a_branch_that_gained_a_commit_after_it_was_checked() {
    let t = clone_with_origin();
    let checked = t.landed("task", false).await.expect("landed");
    t.commit("late.txt");
    t.remove_own().await;

    assert!(
        delete_branch(default_git_runner(), &t.clone, "task", Some(&checked))
            .await
            .is_err()
    );
    assert!(t.exists("task").await);
}

// listFiles

#[tokio::test]
async fn lists_tracked_files_with_their_names_unquoted() {
    let t = clone_with_origin();
    std::fs::create_dir(t.clone.join("notes")).unwrap();
    commit_file(&t.clone, "notes/ünï.md", "");
    assert_eq!(
        list_files(default_git_runner(), &t.clone).await.unwrap(),
        strings(&["a.txt", "notes/ünï.md"])
    );
}

#[tokio::test]
async fn lists_untracked_and_ignored_files_but_not_a_wholly_ignored_folder() {
    let t = clone_with_origin();
    let write = |path: &str, text: &str| {
        let path = t.clone.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write(".gitignore", ".env\nnode_modules/\n");
    write(".env", "A=1\n");
    write("app/.env", "B=1\n");
    write("node_modules/pkg/index.js", "");
    write("notes/ünï.md", "");

    let mut files = list_untracked_files(default_git_runner(), &t.clone)
        .await
        .unwrap();
    files.sort();
    assert_eq!(
        files,
        strings(&[".env", ".gitignore", "app/.env", "notes/ünï.md"])
    );
}

// listChangedFiles

fn changed(path: &str, status: &str, additions: u64, deletions: u64) -> ChangedFile {
    ChangedFile {
        path: path.into(),
        status: status.into(),
        additions,
        deletions,
    }
}

fn merge_base_abc(args: &[String]) -> Option<GitRunResult> {
    (args[0] == "merge-base").then(|| stdout("abc123\n"))
}

#[tokio::test]
async fn diffs_against_the_merge_base_start_ref_not_origins_tip() {
    let runner = FakeGitRunner::new(|args| merge_base_abc(args).unwrap_or_default());
    list_changed_files(&runner, Path::new("/wt"), "origin/main")
        .await
        .unwrap();
    let calls = runner.calls();
    calls_eq(&calls, 0, &["merge-base", "origin/main", "HEAD"]);
    // Both the name-status and numstat diffs use the resolved start ref.
    assert!(
        calls
            .iter()
            .filter(|c| c[0] == "diff")
            .all(|c| c.last().unwrap() == "abc123")
    );
}

#[tokio::test]
async fn falls_back_to_origin_base_when_there_is_no_merge_base() {
    let runner = FakeGitRunner::new(|args| {
        if args[0] == "merge-base" {
            exit(1, "")
        } else {
            GitRunResult::default()
        }
    });
    list_changed_files(&runner, Path::new("/wt"), "origin/main")
        .await
        .unwrap();
    assert!(
        runner
            .calls()
            .iter()
            .filter(|c| c[0] == "diff")
            .all(|c| c.last().unwrap() == "origin/main")
    );
}

#[tokio::test]
async fn asks_for_z_on_every_list_it_parses() {
    let runner = FakeGitRunner::new(|args| merge_base_abc(args).unwrap_or_default());
    list_changed_files(&runner, Path::new("/wt"), "origin/main")
        .await
        .unwrap();
    // The fixtures below are all hand-written NUL strings, so nothing else
    // here would notice `-z` going missing and #308 coming back.
    let parsed: Vec<Vec<String>> = runner
        .calls()
        .into_iter()
        .filter(|c| c[0] == "diff" || c[0] == "ls-files")
        .collect();
    assert_eq!(parsed.len(), 3);
    assert!(parsed.iter().all(|c| c.iter().any(|a| a == "-z")));
}

#[tokio::test]
async fn returns_nothing_when_the_branch_matches_its_base() {
    let runner = FakeGitRunner::new(|args| merge_base_abc(args).unwrap_or_else(|| stdout("")));
    assert_eq!(
        list_changed_files(&runner, Path::new("/wt"), "origin/main")
            .await
            .unwrap(),
        vec![]
    );
}

#[tokio::test]
async fn merges_name_status_numstat_and_untracked_files() {
    let runner = FakeGitRunner::new(|args| {
        if let Some(r) = merge_base_abc(args) {
            return r;
        }
        if args[1] == "--name-status" {
            return stdout(concat!(
                "M\0src/a.ts\0",
                "A\0src/b.ts\0",
                "D\0src/gone.ts\0",
                "R085\0old.ts\0new.ts\0",
                "C088\0src/a.ts\0src/copy.ts\0",
                "R100\0pic.png\0moved.png\0",
                "M\0bin.png\0",
            ));
        }
        if args[1] == "--numstat" {
            return stdout(concat!(
                "3\t1\tsrc/a.ts\0",
                "10\t0\tsrc/b.ts\0",
                "0\t4\tsrc/gone.ts\0",
                "2\t2\t\0old.ts\0new.ts\0",
                "1\t0\t\0src/a.ts\0src/copy.ts\0",
                "-\t-\t\0pic.png\0moved.png\0",
                "-\t-\tbin.png\0",
            ));
        }
        if args[0] == "ls-files" {
            return stdout("src/c.ts\0");
        }
        GitRunResult::default()
    });

    // Asserted whole and in order: a record the parser mis-sizes shifts every
    // record after it, which point lookups would miss.
    assert_eq!(
        list_changed_files(&runner, Path::new("/wt"), "origin/main")
            .await
            .unwrap(),
        vec![
            changed("bin.png", "modified", 0, 0),
            changed("moved.png", "renamed", 0, 0),
            changed("new.ts", "renamed", 2, 2),
            changed("src/a.ts", "modified", 3, 1),
            changed("src/b.ts", "added", 10, 0),
            changed("src/c.ts", "untracked", 0, 0),
            changed("src/copy.ts", "copied", 1, 0),
            changed("src/gone.ts", "deleted", 0, 4),
        ]
    );
}

#[tokio::test]
async fn keeps_a_rename_that_moves_directories_as_one_file_at_its_new_path() {
    let runner = FakeGitRunner::new(|args| {
        if let Some(r) = merge_base_abc(args) {
            return r;
        }
        if args[1] == "--name-status" {
            return stdout(
                "R050\0llm/graphql/rate_limit/ip_extractor.py\0llm/common/client_ip.py\0",
            );
        }
        // Without -z git would compact this to
        // "llm/{graphql/rate_limit/ip_extractor.py => common/client_ip.py}",
        // which splits into folders that don't exist (#308).
        if args[1] == "--numstat" {
            return stdout(
                "1\t0\t\0llm/graphql/rate_limit/ip_extractor.py\0llm/common/client_ip.py\0",
            );
        }
        GitRunResult::default()
    });
    assert_eq!(
        list_changed_files(&runner, Path::new("/wt"), "origin/main")
            .await
            .unwrap(),
        vec![changed("llm/common/client_ip.py", "renamed", 1, 0)]
    );
}

#[tokio::test]
async fn keeps_a_path_with_a_special_character_intact() {
    let runner = FakeGitRunner::new(|args| {
        if let Some(r) = merge_base_abc(args) {
            return r;
        }
        // -z leaves the path raw; the line output would C-quote it.
        if args[1] == "--name-status" {
            return stdout("M\0src/say \"hi\".ts\0");
        }
        if args[1] == "--numstat" {
            return stdout("1\t1\tsrc/say \"hi\".ts\0");
        }
        GitRunResult::default()
    });
    assert_eq!(
        list_changed_files(&runner, Path::new("/wt"), "origin/main")
            .await
            .unwrap(),
        vec![changed("src/say \"hi\".ts", "modified", 1, 1)]
    );
}

#[tokio::test]
async fn keeps_a_path_containing_a_tab_whole() {
    let runner = FakeGitRunner::new(|args| {
        if let Some(r) = merge_base_abc(args) {
            return r;
        }
        // A tab is legal in a filename and -z leaves it raw, so numstat's
        // third column is not the end of the path.
        if args[1] == "--name-status" {
            return stdout("M\0src/my\tfile.ts\0");
        }
        if args[1] == "--numstat" {
            return stdout("1\t1\tsrc/my\tfile.ts\0");
        }
        GitRunResult::default()
    });
    assert_eq!(
        list_changed_files(&runner, Path::new("/wt"), "origin/main")
            .await
            .unwrap(),
        vec![changed("src/my\tfile.ts", "modified", 1, 1)]
    );
}

async fn run_real_git(args: Vec<String>, opts: GitRunOptions) -> Result<GitRunResult, GitError> {
    let mut argv = vec!["git".to_string()];
    argv.extend(args);
    let env = GIT_TEST_ENV
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let out = yarvis_git::exec::run(
        &argv,
        yarvis_git::exec::RunOptions {
            cwd: opts.cwd,
            env,
            ..Default::default()
        },
    )
    .await?;
    Ok(GitRunResult {
        stdout: out.stdout,
        stderr: out.stderr,
        exit_code: out.exit_code,
    })
}

// listChangedFiles against a real repo

/// The fake-runner tests above feed the parser hand-written fixtures, so they
/// still pass if `-z` is dropped from the git commands. Only a real `git` can
/// show that #308 stays fixed.
#[tokio::test]
async fn reports_a_cross_directory_rename_at_its_destination_not_as_a_compacted_path() {
    let repo = tempfile::Builder::new()
        .prefix("yarvis-changed-")
        .tempdir()
        .unwrap();
    let dir = repo.path();
    git(dir, &["init", "-q"]);
    std::fs::create_dir_all(dir.join("llm/graphql/rate_limit")).unwrap();
    std::fs::create_dir_all(dir.join("llm/common")).unwrap();
    std::fs::write(
        dir.join("llm/graphql/rate_limit/ip_extractor.py"),
        "a\nb\nc\n",
    )
    .unwrap();
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-qm", "init"]);
    git(
        dir,
        &[
            "mv",
            "llm/graphql/rate_limit/ip_extractor.py",
            "llm/common/client_ip.py",
        ],
    );
    std::fs::write(dir.join("llm/common/client_ip.py"), "a\nb\nc\nd\n").unwrap();
    git(dir, &["add", "-A"]);

    // There is no origin here, so stand in for the merge-base with the commit
    // the rename sits on top of. Everything else runs the real git.
    struct RealGit;
    impl GitRunner for RealGit {
        fn run(&self, args: Vec<String>, opts: GitRunOptions) -> GitFuture<'_> {
            Box::pin(async move {
                if args[0] == "merge-base" {
                    return Ok(stdout("HEAD\n"));
                }
                run_real_git(args, opts).await
            })
        }
    }

    assert_eq!(
        list_changed_files(&RealGit, dir, "main").await.unwrap(),
        vec![changed("llm/common/client_ip.py", "renamed", 1, 0)]
    );
}

// fileDiff

#[tokio::test]
async fn diffs_a_tracked_file_against_the_merge_base_start_ref_with_a_guarded_pathspec() {
    let runner = FakeGitRunner::new(|args| {
        if let Some(r) = merge_base_abc(args) {
            return r;
        }
        if args[0] == "diff" {
            stdout("@@ -1 +1 @@\n-old\n+new\n")
        } else {
            GitRunResult::default()
        }
    });
    let patch = file_diff(&runner, Path::new("/wt"), "origin/main", "src/a.ts")
        .await
        .unwrap();
    assert!(patch.contains("+new"));
    let calls = runner.calls();
    calls_eq(&calls, 0, &["merge-base", "origin/main", "HEAD"]);
    calls_eq(
        &calls,
        1,
        &[
            "diff",
            "--no-ext-diff",
            "--ignore-submodules=all",
            "abc123",
            "--",
            "src/a.ts",
        ],
    );
}

#[tokio::test]
async fn falls_back_to_a_no_index_diff_for_an_untracked_file() {
    let runner = FakeGitRunner::new(|args| {
        if let Some(r) = merge_base_abc(args) {
            return r;
        }
        if args.iter().any(|a| a == "--no-index") {
            return GitRunResult {
                stdout: "@@ -0,0 +1 @@\n+brand new\n".into(),
                stderr: String::new(),
                exit_code: 1,
            };
        }
        // The tracked diff is empty for an untracked path.
        stdout("")
    });
    let patch = file_diff(&runner, Path::new("/wt"), "origin/main", "new.ts")
        .await
        .unwrap();
    assert!(patch.contains("+brand new"));
    calls_eq(
        &runner.calls(),
        2,
        &[
            "diff",
            "--no-ext-diff",
            "--no-index",
            "--",
            "/dev/null",
            "new.ts",
        ],
    );
}

#[tokio::test]
async fn fails_when_no_index_fails_for_a_real_reason() {
    let runner = FakeGitRunner::new(|args| {
        if let Some(r) = merge_base_abc(args) {
            return r;
        }
        if args.iter().any(|a| a == "--no-index") {
            return exit(128, "boom");
        }
        stdout("")
    });
    let err = file_diff(&runner, Path::new("/wt"), "origin/main", "missing.ts")
        .await
        .unwrap_err();
    assert!(err.to_string().contains("boom"), "{err}");
}

// branchSync

#[tokio::test]
async fn counts_ahead_and_behind_against_the_remote_branch_when_it_has_been_pushed() {
    let runner = FakeGitRunner::new(|args| {
        if args[0] == "rev-parse" {
            // origin/<branch> exists
            return GitRunResult::default();
        }
        if args[0] == "rev-list" {
            match args[2].as_str() {
                // The base moved on.
                "HEAD..refs/remotes/origin/main" => return stdout("2\n"),
                // To push.
                "refs/remotes/origin/feature..HEAD" => return stdout("3\n"),
                // To pull.
                "HEAD..refs/remotes/origin/feature" => return stdout("1\n"),
                _ => {}
            }
        }
        GitRunResult::default()
    });
    assert_eq!(
        branch_sync(&runner, Path::new("/wt"), "feature", "main")
            .await
            .unwrap(),
        BranchSync {
            ahead: 3,
            behind: 1,
            base_behind: 2,
            has_remote: true
        }
    );
}

#[tokio::test]
async fn counts_commits_over_the_base_and_reports_behind_0_before_the_branch_is_pushed() {
    let runner = FakeGitRunner::new(|args| {
        if args[0] == "rev-parse" {
            // No origin/<branch> yet.
            return exit(1, "");
        }
        if args[0] == "rev-list" {
            match args[2].as_str() {
                "HEAD..refs/remotes/origin/main" => return stdout("0\n"),
                "refs/remotes/origin/main..HEAD" => return stdout("4\n"),
                _ => {}
            }
        }
        GitRunResult::default()
    });
    assert_eq!(
        branch_sync(&runner, Path::new("/wt"), "feature", "main")
            .await
            .unwrap(),
        BranchSync {
            ahead: 4,
            behind: 0,
            base_behind: 0,
            has_remote: false
        }
    );
}

// worktreeStatus

/// Answers the non-`status` probes the way a clean worktree on `feature` does.
fn clean_worktree(args: &[String]) -> GitRunResult {
    if args[0] == "symbolic-ref" {
        return stdout("feature\n");
    }
    if args[0] == "rev-parse" && args[1] == "--git-path" {
        return stdout("");
    }
    if args[0] == "rev-parse" {
        // No sequencer ref.
        return exit(1, "");
    }
    GitRunResult::default()
}

#[tokio::test]
async fn reports_modified_tracked_files_and_the_branch_they_are_on() {
    let runner = FakeGitRunner::new(|args| {
        // `-z` output: NUL-separated entries, no trailing newline.
        if args.iter().any(|a| a == "status") {
            return stdout(" M src/app.ts\0A  src/new.ts\0");
        }
        clean_worktree(args)
    });
    assert_eq!(
        worktree_status(&runner, Path::new("/wt")).await.unwrap(),
        WorktreeStatus {
            dirty_files: strings(&["src/app.ts", "src/new.ts"]),
            branch: Some("feature".into()),
            in_progress: None,
        }
    );
    // Untracked files never block a merge, so git is asked not to walk them.
    assert_eq!(
        runner.calls()[0],
        hooks_and_lfs_off(&[
            "status",
            "--porcelain",
            "-z",
            "--untracked-files=no",
            "--ignore-submodules=all",
        ])
    );
}

#[tokio::test]
async fn keeps_paths_git_would_have_quoted_and_takes_the_new_path_of_a_rename() {
    // Under `-z` a rename is "R  <new>\0<original>\0", the original second,
    // and nothing is quoted, so a path with a space or a non-ASCII character
    // arrives intact.
    let runner = FakeGitRunner::new(|args| {
        if args.iter().any(|a| a == "status") {
            return stdout("R  src/new name.ts\0src/old.ts\0 M src/café.ts\0");
        }
        clean_worktree(args)
    });
    let status = worktree_status(&runner, Path::new("/wt")).await.unwrap();
    assert_eq!(
        status.dirty_files,
        strings(&["src/new name.ts", "src/café.ts"])
    );
}

#[tokio::test]
async fn reports_a_detached_head_as_no_branch() {
    let runner = FakeGitRunner::new(|args| {
        if args[0] == "status" {
            return stdout("");
        }
        if args[0] == "symbolic-ref" {
            return exit(1, "");
        }
        clean_worktree(args)
    });
    assert_eq!(
        worktree_status(&runner, Path::new("/wt"))
            .await
            .unwrap()
            .branch,
        None
    );
}

#[tokio::test]
async fn names_the_sequencer_operation_already_under_way() {
    // A cherry-pick stopped on a conflict is as unsafe to merge into as a merge.
    for (sequencer_ref, expected) in [
        ("MERGE_HEAD", "merge"),
        ("CHERRY_PICK_HEAD", "cherry-pick"),
        ("REVERT_HEAD", "revert"),
        ("REBASE_HEAD", "rebase"),
    ] {
        let runner = FakeGitRunner::new(move |args| {
            if args[0] == "status" {
                return stdout("");
            }
            if args[0] == "rev-parse" && args[1] != "--git-path" {
                return if args[3] == sequencer_ref {
                    GitRunResult::default()
                } else {
                    exit(1, "")
                };
            }
            clean_worktree(args)
        });
        assert_eq!(
            worktree_status(&runner, Path::new("/wt"))
                .await
                .unwrap()
                .in_progress,
            Some(expected.to_string())
        );
    }
}

// mergeBaseIntoWorktree

#[tokio::test]
async fn merges_the_remote_base_branch_never_a_local_ref() {
    let runner = FakeGitRunner::new(|_| stdout("Merge made by the 'ort' strategy.\n"));
    assert_eq!(
        merge_base_into_worktree(&runner, Path::new("/wt"), "main")
            .await
            .unwrap(),
        MergeOutcome::Merged
    );
    assert_eq!(
        runner.calls()[0],
        hooks_and_lfs_off(&["merge", "--no-edit", "refs/remotes/origin/main"])
    );
}

#[tokio::test]
async fn distinguishes_an_already_merged_base_from_a_real_merge() {
    let runner = FakeGitRunner::new(|_| stdout("Already up to date.\n"));
    assert_eq!(
        merge_base_into_worktree(&runner, Path::new("/wt"), "main")
            .await
            .unwrap(),
        MergeOutcome::UpToDate
    );
}

#[tokio::test]
async fn reports_the_conflicted_files_and_leaves_the_merge_in_the_worktree() {
    let runner = FakeGitRunner::new(|args| match args[0].as_str() {
        _ if args.iter().any(|a| a == "merge") => exit(1, "Automatic merge failed"),
        _ if args.iter().any(|a| a == "diff") => stdout("src/app.ts\nREADME.md\n"),
        _ => GitRunResult::default(),
    });
    assert_eq!(
        merge_base_into_worktree(&runner, Path::new("/wt"), "main")
            .await
            .unwrap(),
        MergeOutcome::Conflict {
            files: strings(&["src/app.ts", "README.md"])
        }
    );
    // The conflict markers are the point; nothing may undo them.
    assert!(
        !runner
            .calls()
            .iter()
            .any(|c| c.iter().any(|a| a == "--abort"))
    );
    assert_eq!(
        runner.calls()[1],
        hooks_and_lfs_off(&[
            "diff",
            "--name-only",
            "--diff-filter=U",
            "--ignore-submodules=all",
        ])
    );
}

#[tokio::test]
async fn fails_when_the_merge_failed_for_a_reason_other_than_conflicts() {
    let runner = FakeGitRunner::new(|args| {
        if args.iter().any(|a| a == "merge") {
            return exit(128, "fatal: refusing to merge unrelated histories");
        }
        // No unmerged paths.
        GitRunResult::default()
    });
    let err = merge_base_into_worktree(&runner, Path::new("/wt"), "main")
        .await
        .unwrap_err();
    assert!(
        err.to_string()
            .contains("refusing to merge unrelated histories"),
        "{err}"
    );
}

// pushBranch

#[tokio::test]
async fn pushes_the_branch_and_sets_it_as_upstream() {
    let runner = FakeGitRunner::ok();
    push_branch(&runner, Path::new("/wt"), "yarvis/fix-the-widget")
        .await
        .unwrap();
    calls_eq(
        &runner.calls(),
        0,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "push",
            "--set-upstream",
            "origin",
            "yarvis/fix-the-widget",
        ],
    );
}

#[tokio::test]
async fn fails_with_gits_own_message_when_the_push_is_rejected() {
    let runner = FakeGitRunner::new(|_| exit(1, "! [rejected] fetch first"));
    let err = push_branch(&runner, Path::new("/wt"), "feature")
        .await
        .unwrap_err();
    assert!(err.to_string().contains("fetch first"), "{err}");
}

/// Plants a hook in the clone that leaves a marker file when it runs, and
/// answers the marker's path.
fn plant_hook(clone: &Path, hook: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let marker = clone.join(format!("{hook}-ran"));
    let path = clone.join(".git/hooks").join(hook);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        format!("#!/bin/sh\ntouch '{}'\nexit 1\n", marker.display()),
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    marker
}

// fastForwardWorktree

impl CloneWithOrigin {
    /// Points `origin/task` at a new commit on top of the worktree's and
    /// takes the worktree back off it, as a push from elsewhere would leave
    /// things after a fetch. Answers the remote commit.
    fn remote_moves_on(&self) -> String {
        self.commit("remote.txt");
        let remote = self.rev("refs/heads/task");
        git(&self.own, &["reset", "-q", "--hard", "HEAD~1"]);
        git(
            &self.clone,
            &["update-ref", "refs/remotes/origin/task", &remote],
        );
        remote
    }

    async fn fast_forward(&self) -> FastForward {
        fast_forward_worktree(default_git_runner(), &self.own, "task")
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn fast_forwards_to_the_remote_branch_without_running_hooks() {
    let t = clone_with_origin();
    let remote = t.remote_moves_on();
    let marker = plant_hook(&t.clone, "post-merge");

    assert_eq!(t.fast_forward().await, FastForward::FastForwarded);

    assert_eq!(t.rev("refs/heads/task"), remote);
    assert!(t.own.join("remote.txt").exists());
    assert!(!marker.exists());
}

#[tokio::test]
async fn reports_up_to_date_when_the_checkout_already_has_the_remote_commits() {
    let t = clone_with_origin();
    t.commit("b.txt");
    let head = t.rev("refs/heads/task");
    git(
        &t.clone,
        &[
            "update-ref",
            "refs/remotes/origin/task",
            "refs/remotes/origin/main",
        ],
    );

    assert_eq!(t.fast_forward().await, FastForward::UpToDate);
    assert_eq!(t.rev("refs/heads/task"), head);
}

#[tokio::test]
async fn leaves_a_diverged_branch_untouched_rather_than_merging() {
    let t = clone_with_origin();
    t.remote_moves_on();
    t.commit("local.txt");
    let head = t.rev("refs/heads/task");

    assert_eq!(t.fast_forward().await, FastForward::Diverged);
    assert_eq!(t.rev("refs/heads/task"), head);
    assert!(!t.own.join("remote.txt").exists());
}

#[tokio::test]
async fn fails_rather_than_guessing_when_the_remote_branch_is_missing() {
    let t = clone_with_origin();
    let err = fast_forward_worktree(default_git_runner(), &t.own, "task")
        .await
        .unwrap_err();
    assert!(err.to_string().contains("merge-base"), "{err}");
}

#[tokio::test]
async fn merges_the_base_without_running_hooks() {
    let t = clone_with_origin();
    std::fs::write(t.clone.join("base.txt"), "base").unwrap();
    git(&t.clone, &["add", "-A"]);
    git(&t.clone, &["commit", "-qm", "base moved"]);
    git(
        &t.clone,
        &["update-ref", "refs/remotes/origin/main", "HEAD"],
    );
    let marker = plant_hook(&t.clone, "post-merge");

    // A fast-forward, so the merge makes no commit: that would need an
    // identity and, with the developer's config, a signature. Git still runs
    // post-merge after one.
    assert_eq!(
        merge_base_into_worktree(default_git_runner(), &t.own, "main")
            .await
            .unwrap(),
        MergeOutcome::Merged
    );
    assert!(t.own.join("base.txt").exists());
    assert!(!marker.exists());
}

// tracksLfsFiles

#[tokio::test]
async fn finds_an_lfs_filter_in_any_gitattributes_of_the_revisions_asked_about() {
    let t = clone_with_origin();
    let lfs = |revs: &[&str]| {
        let revs: Vec<String> = revs.iter().map(|r| r.to_string()).collect();
        let own = t.own.clone();
        async move {
            let revs: Vec<&str> = revs.iter().map(String::as_str).collect();
            tracks_lfs_files(default_git_runner(), &own, &revs)
                .await
                .unwrap()
        }
    };
    std::fs::write(t.own.join(".gitattributes"), "*.txt text\n").unwrap();
    git(&t.own, &["add", "-A"]);
    git(&t.own, &["commit", "-qm", "attributes"]);
    assert!(!lfs(&["HEAD"]).await);

    std::fs::create_dir(t.own.join("assets")).unwrap();
    std::fs::write(
        t.own.join("assets/.gitattributes"),
        "*.psd filter=lfs diff=lfs merge=lfs -text\n",
    )
    .unwrap();
    git(&t.own, &["add", "-A"]);
    git(&t.own, &["commit", "-qm", "lfs"]);
    assert!(lfs(&["HEAD"]).await);
    // Either revision carrying it is enough.
    assert!(lfs(&["refs/remotes/origin/main", "HEAD"]).await);
    assert!(!lfs(&["refs/remotes/origin/main"]).await);
}

#[tokio::test]
async fn finds_an_lfs_filter_in_the_top_level_gitattributes() {
    let t = clone_with_origin();
    std::fs::write(t.own.join(".gitattributes"), "*.bin filter=lfs -text\n").unwrap();
    git(&t.own, &["add", "-A"]);
    git(&t.own, &["commit", "-qm", "lfs"]);
    assert!(
        tracks_lfs_files(default_git_runner(), &t.own, &["HEAD"])
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn fails_rather_than_reading_no_lfs_when_a_revision_is_missing() {
    let t = clone_with_origin();
    assert!(
        tracks_lfs_files(
            default_git_runner(),
            &t.own,
            &["HEAD", "refs/remotes/origin/gone"]
        )
        .await
        .is_err()
    );
}

// the sync's merge and push against a real repo

/// Real git without the server's hardening, which refuses the local path these
/// tests use as their remote.
struct LocalGit;

impl GitRunner for LocalGit {
    fn run(&self, args: Vec<String>, opts: GitRunOptions) -> GitFuture<'_> {
        Box::pin(run_real_git(args, opts))
    }
}

fn commit_file(dir: &Path, path: &str, text: &str) {
    std::fs::write(dir.join(path), text).unwrap();
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-qm", path]);
}

/// A clone on branch `feature`, one commit ahead of `origin/main` and one
/// behind it, so a sync makes a merge commit and has something to push.
/// `base_file` is what the base gained.
fn diverged_clone(root: &Path, base_file: (&str, &str)) -> PathBuf {
    let (origin, clone) = (root.join("origin.git"), root.join("clone"));
    let origin_arg = origin.to_str().unwrap();
    git(root, &["init", "-q", "--bare", "-b", "main", origin_arg]);
    git(root, &["clone", "-q", origin_arg, "clone"]);
    commit_file(&clone, "a.txt", "a");
    git(&clone, &["push", "-q", "origin", "HEAD:main"]);
    commit_file(&clone, base_file.0, base_file.1);
    git(&clone, &["push", "-q", "origin", "HEAD:main"]);
    git(&clone, &["switch", "-qc", "feature", "HEAD~1"]);
    commit_file(&clone, "b.txt", "b");
    clone
}

#[cfg(unix)]
fn write_script(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Plants every hook a sync could fire in a folder of the worktree, as husky
/// does, each one appending its name to the file this answers.
#[cfg(unix)]
fn plant_hooks(root: &Path, clone: &Path) -> PathBuf {
    let ran = root.join("ran");
    let hooks = clone.join(".husky");
    std::fs::create_dir(&hooks).unwrap();
    for hook in [
        "pre-merge-commit",
        "prepare-commit-msg",
        "commit-msg",
        "post-merge",
        "reference-transaction",
        "pre-push",
        // `git status` and `git diff` fire it when they rewrite the index.
        "post-index-change",
    ] {
        write_script(
            &hooks.join(hook),
            &format!("echo {hook} >> '{}'", ran.display()),
        );
    }
    git(clone, &["config", "core.hooksPath", ".husky"]);
    ran
}

#[cfg(unix)]
#[tokio::test]
async fn a_sync_runs_none_of_the_repos_hooks() {
    let root = tempdir();
    let clone = diverged_clone(root.path(), ("c.txt", "c"));
    // So the fetch has a ref to write, which fires `reference-transaction`.
    git(&clone, &["update-ref", "-d", "refs/remotes/origin/main"]);
    let ran = plant_hooks(root.path(), &clone);
    // A newer mtime makes `status` refresh the index.
    let touch = |secs| {
        std::fs::File::options()
            .write(true)
            .open(clone.join("a.txt"))
            .unwrap()
            .set_modified(std::time::SystemTime::now() + Duration::from_secs(secs))
            .unwrap();
    };
    touch(60);
    worktree_status(&LocalGit, &clone).await.unwrap();
    touch(120);
    assert!(!has_tracked_changes(&LocalGit, &clone).await.unwrap());
    fetch_remote(&LocalGit, &clone).await.unwrap();

    assert_eq!(
        merge_base_into_worktree(&LocalGit, &clone, "main")
            .await
            .unwrap(),
        MergeOutcome::Merged
    );
    push_branch(&LocalGit, &clone, "feature").await.unwrap();

    assert_eq!(std::fs::read_to_string(&ran).unwrap_or_default(), "");
    assert_eq!(
        git(&clone, &["rev-parse", "HEAD"]),
        git(&clone, &["rev-parse", "refs/remotes/origin/feature"])
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_conflicted_merge_runs_none_of_the_repos_hooks() {
    let root = tempdir();
    // The branch added b.txt too, so the merge stops on it.
    let clone = diverged_clone(root.path(), ("b.txt", "base"));
    let ran = plant_hooks(root.path(), &clone);

    assert_eq!(
        merge_base_into_worktree(&LocalGit, &clone, "main")
            .await
            .unwrap(),
        MergeOutcome::Conflict {
            files: strings(&["b.txt"])
        }
    );
    assert_eq!(std::fs::read_to_string(&ran).unwrap_or_default(), "");
}

#[cfg(unix)]
#[tokio::test]
async fn merging_and_reading_the_status_dont_run_the_lfs_filter() {
    let root = tempdir();
    let clone = diverged_clone(root.path(), ("big.bin", "pointer"));
    let ran = root.path().join("ran");
    let filter = root.path().join("filter");
    write_script(&filter, &format!("echo ran >> '{}'; cat", ran.display()));
    // As `git lfs install` leaves it: `process` wins over `clean` and
    // `smudge`.
    for key in [
        "filter.lfs.clean",
        "filter.lfs.smudge",
        "filter.lfs.process",
    ] {
        git(&clone, &["config", key, filter.to_str().unwrap()]);
    }
    git(&clone, &["config", "filter.lfs.required", "true"]);
    // Untracked, so it's in force without being in either commit.
    std::fs::write(clone.join(".gitattributes"), "*.bin filter=lfs\n").unwrap();

    merge_base_into_worktree(&LocalGit, &clone, "main")
        .await
        .unwrap();
    // A newer mtime makes `status` run the clean filter to compare content.
    std::fs::File::options()
        .write(true)
        .open(clone.join("big.bin"))
        .unwrap()
        .set_modified(std::time::SystemTime::now() + Duration::from_secs(60))
        .unwrap();
    worktree_status(&LocalGit, &clone).await.unwrap();

    assert!(clone.join("big.bin").exists());
    assert!(!ran.exists());
}

// diff record parsing

fn record_of(
    path: &str,
    old_path: Option<&str>,
    code: &str,
    additions: u64,
    deletions: u64,
    binary: bool,
) -> DiffRecord {
    DiffRecord {
        path: path.into(),
        old_path: old_path.map(String::from),
        code: code.into(),
        additions,
        deletions,
        binary,
        old_oid: None,
        new_oid: None,
    }
}

fn expected_records() -> Vec<DiffRecord> {
    vec![
        record_of("src/a.ts", None, "M", 2, 1, false),
        record_of("src/new.ts", Some("src/old.ts"), "R087", 1, 1, false),
        record_of("gone.md", None, "D", 0, 1, false),
        record_of("img.bin", None, "A", 0, 0, true),
    ]
}

const NAME_STATUS: &str = "M\0src/a.ts\0R087\0src/old.ts\0src/new.ts\0D\0gone.md\0A\0img.bin\0";
const NUMSTAT: &str =
    "2\t1\tsrc/a.ts\x001\t1\t\0src/old.ts\0src/new.ts\x000\t1\tgone.md\0-\t-\timg.bin\0";

fn without_oids(records: Vec<DiffRecord>) -> Vec<DiffRecord> {
    records
        .into_iter()
        .map(|r| DiffRecord {
            old_oid: None,
            new_oid: None,
            ..r
        })
        .collect()
}

#[test]
fn joins_name_status_and_numstat_keeping_renames_deletions_and_binaries() {
    assert_eq!(
        parse_name_status_and_numstat(NAME_STATUS, NUMSTAT),
        expected_records()
    );
}

#[test]
fn reads_the_same_records_plus_blob_ids_from_one_raw_numstat_run() {
    let oid = |c: &str| c.repeat(40);
    let raw = [
        format!(":100644 100644 {} {} M", oid("a"), oid("b")),
        "src/a.ts".into(),
        format!(":100644 100644 {} {} R087", oid("c"), oid("d")),
        "src/old.ts".into(),
        "src/new.ts".into(),
        format!(":100644 000000 {} {} D", oid("e"), oid("0")),
        "gone.md".into(),
        format!(":000000 100644 {} {} A", oid("0"), oid("f")),
        "img.bin".into(),
    ]
    .join("\0");
    let records = parse_raw_numstat(&format!("{raw}\0{NUMSTAT}"));
    assert_eq!(without_oids(records.clone()), expected_records());
    assert_eq!(records[1].old_oid, Some(oid("c")));
    assert_eq!(records[1].new_oid, Some(oid("d")));
}

#[test]
fn keeps_a_tab_inside_a_filename_as_part_of_the_path() {
    assert_eq!(
        parse_name_status_and_numstat("M\0a\tb.txt\0", "1\t0\ta\tb.txt\0"),
        vec![record_of("a\tb.txt", None, "M", 1, 0, false)]
    );
}

#[test]
fn agrees_with_itself_on_a_real_repo_whichever_form_git_printed() {
    let repo = tempfile::Builder::new()
        .prefix("yarvis-diff-parse-")
        .tempdir()
        .unwrap();
    let dir = repo.path();
    git(dir, &["init", "-q"]);
    std::fs::write(dir.join("keep.txt"), "one\ntwo\nthree\nfour\nfive\n").unwrap();
    std::fs::write(dir.join("edit.txt"), "a\n").unwrap();
    std::fs::write(dir.join("drop.txt"), "bye\n").unwrap();
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", "base"]);
    git(dir, &["mv", "keep.txt", "moved.txt"]);
    std::fs::write(dir.join("edit.txt"), "a\nb\n").unwrap();
    std::fs::write(dir.join("bin.dat"), [0u8, 1, 2]).unwrap();
    git(dir, &["rm", "-q", "drop.txt"]);
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", "change"]);
    let separate = parse_name_status_and_numstat(
        &git(dir, &["diff", "--name-status", "-z", "-M", "HEAD~1..HEAD"]),
        &git(dir, &["diff", "--numstat", "-z", "-M", "HEAD~1..HEAD"]),
    );
    let combined = parse_raw_numstat(&git(
        dir,
        &["diff", "--raw", "--numstat", "-z", "-M", "HEAD~1..HEAD"],
    ));
    assert_eq!(without_oids(combined), separate);
    let mut paths: Vec<String> = separate.into_iter().map(|r| r.path).collect();
    paths.sort();
    assert_eq!(
        paths,
        strings(&["bin.dat", "drop.txt", "edit.txt", "moved.txt"])
    );
}

// commitMessages

#[tokio::test]
async fn reads_the_messages_of_the_branchs_own_commits_newest_first() {
    let repo = StackedRepo::new().await;
    repo.git(&["checkout", "auth"]).await;
    repo.git(&[
        "commit",
        "--allow-empty",
        "-m",
        "auth-3",
        "-m",
        "Why it matters",
    ])
    .await;
    let read = |max| commit_messages(default_git_runner(), repo.dir.path(), "main", max);
    let all = read(50).await.unwrap();
    let lines: Vec<&str> = all.lines().filter(|l| !l.is_empty()).collect();
    assert_eq!(
        lines,
        ["- auth-3", "Why it matters", "- auth-2", "- auth-1"]
    );
    assert_eq!(read(1).await.unwrap().trim(), "- auth-3\nWhy it matters");
}
