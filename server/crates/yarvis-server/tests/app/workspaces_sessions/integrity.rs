//! Ported from `sidecar/src/workspaces/integrity.test.ts`, plus the
//! integrity case of `symlinkScan.test.ts`.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;

use yarvis_git::{
    GitError, GitFuture, GitRunOptions, GitRunResult, GitRunner, MergeOutcome, file_diff,
    list_changed_files, merge_base_into_worktree, worktree_status,
};
use yarvis_server::features::workspaces::integrity::*;
use yarvis_server::features::workspaces::sandbox_paths::{
    SandboxRepo, ensure_branch_ref_dirs, resolve_admin_name,
};

use super::git_fixture::{cloned_workspace_repo, git, runner, workspace_repo};

/// What a hijacked session can do with a writable index: stage a fake
/// submodule whose git directory, somewhere it controls, runs a command on
/// `git status`. Returns the file that command creates.
fn plant_submodule_command(root: &Path, worktree: &Path) -> std::path::PathBuf {
    let elsewhere = root.join("elsewhere");
    git(root, &["init", "-q", "--bare", elsewhere.to_str().unwrap()]);
    git(&elsewhere, &["config", "core.bare", "false"]);
    git(
        &elsewhere,
        &[
            "config",
            "core.worktree",
            worktree.join("sub").to_str().unwrap(),
        ],
    );
    let marker = root.join("ran");
    git(
        &elsewhere,
        &[
            "config",
            "core.fsmonitor",
            &format!("touch {}; false", marker.display()),
        ],
    );
    let head = git(worktree, &["rev-parse", "HEAD"]).trim().to_string();
    git(
        worktree,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{head},sub"),
        ],
    );
    fs::create_dir(worktree.join("sub")).unwrap();
    fs::write(
        worktree.join("sub/.git"),
        format!("gitdir: {}\n", elsewhere.display()),
    )
    .unwrap();
    marker
}

fn problems(findings: &[IntegrityFinding]) -> Vec<&str> {
    findings.iter().map(|f| f.problem.as_str()).collect()
}

async fn check(clone: &Path, worktree: &Path) -> Vec<IntegrityFinding> {
    check_repo_integrity(&runner(), clone, worktree, false)
        .await
        .unwrap()
}

// ---- hardened git ----

#[tokio::test]
async fn doesnt_run_a_command_a_planted_submodule_sets_where_plain_git_does() {
    let r = workspace_repo();
    let marker = plant_submodule_command(&r.root, &r.worktree);

    git(&r.worktree, &["status", "--short"]);
    // The attack is real: unhardened git ran it.
    assert!(marker.exists());
    fs::remove_file(&marker).unwrap();

    let runner = runner();
    worktree_status(&runner, &r.worktree).await.unwrap();
    list_changed_files(&runner, &r.worktree, "main")
        .await
        .unwrap();
    file_diff(&runner, &r.worktree, "main", "f").await.unwrap();
    assert!(!marker.exists());
}

#[tokio::test]
async fn reaches_the_git_a_declared_submodule_starts_even_when_gitmodules_says_not_to_ignore_it() {
    let r = workspace_repo();
    let child = r.root.join("child");
    git(
        &r.root,
        &["init", "-q", "-b", "main", child.to_str().unwrap()],
    );
    git(&child, &["commit", "-q", "--allow-empty", "-m", "c"]);
    git(
        &r.worktree,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            child.to_str().unwrap(),
            "sub",
        ],
    );
    git(
        &r.worktree,
        &[
            "config",
            "-f",
            ".gitmodules",
            "submodule.sub.ignore",
            "none",
        ],
    );
    let marker = r.root.join("ran");
    git(
        &r.worktree.join("sub"),
        &[
            "config",
            "core.fsmonitor",
            &format!("touch {}; false", marker.display()),
        ],
    );
    fs::write(r.worktree.join("sub/dirty"), "x\n").unwrap();

    git(&r.worktree, &["status", "--short"]);
    // The child's fsmonitor is real: plain git ran it.
    assert!(marker.exists());
    fs::remove_file(&marker).unwrap();

    // The env alone, with no --ignore-submodules on the command line, still
    // reaches the child.
    let runner = runner();
    let in_worktree = || GitRunOptions::in_dir(&r.worktree);
    runner
        .run(vec!["status".into(), "--short".into()], in_worktree())
        .await
        .unwrap();
    runner
        .run(vec!["diff".into(), "HEAD".into()], in_worktree())
        .await
        .unwrap();
    worktree_status(&runner, &r.worktree).await.unwrap();
    assert!(!marker.exists());
}

#[tokio::test]
async fn ignores_a_replace_ref_so_a_planted_one_cant_change_what_a_commit_holds() {
    let r = workspace_repo();
    let original = git(&r.clone, &["rev-parse", "HEAD"]).trim().to_string();
    fs::write(r.clone.join("f"), "planted\n").unwrap();
    git(&r.clone, &["commit", "-qam", "planted"]);
    let planted = git(&r.clone, &["rev-parse", "HEAD"]).trim().to_string();
    git(&r.clone, &["reset", "-q", "--hard", &original]);
    git(&r.clone, &["replace", &original, &planted]);

    let shown = runner()
        .run(
            vec!["show".into(), format!("{original}:f")],
            GitRunOptions::in_dir(&r.clone),
        )
        .await
        .unwrap();
    assert_eq!(shown.stdout, "a\n");
}

// ---- resolveAdminName ----

#[test]
fn finds_the_worktrees_admin_directory_even_when_git_suffixed_its_name() {
    let r = workspace_repo();
    let second = r.root.join("ws2/api");
    git(
        &r.clone,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "yarvis/other",
            second.to_str().unwrap(),
        ],
    );
    assert_eq!(
        resolve_admin_name(&r.clone, &second).as_deref(),
        Some("api1")
    );
}

#[test]
fn matches_from_the_admin_side_so_a_rewritten_git_file_cant_claim_another_worktree() {
    let r = workspace_repo();
    let second = r.root.join("ws2/api");
    git(
        &r.clone,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "yarvis/other",
            second.to_str().unwrap(),
        ],
    );
    fs::write(
        r.worktree.join(".git"),
        format!("gitdir: {}/.git/worktrees/api1\n", r.clone.display()),
    )
    .unwrap();
    assert_eq!(
        resolve_admin_name(&r.clone, &r.worktree).as_deref(),
        Some("api")
    );
}

#[test]
fn refuses_a_worktree_path_that_is_a_symlink_which_could_stand_in_for_another_worktree() {
    let r = workspace_repo();
    let link = r.root.join("ws/linked");
    symlink(&r.worktree, &link).unwrap();
    assert_eq!(resolve_admin_name(&r.clone, &link), None);
}

#[test]
fn answers_null_for_a_folder_no_worktree_points_back_at() {
    let r = workspace_repo();
    assert_eq!(
        resolve_admin_name(&r.clone, &r.root.join("ws/nowhere")),
        None
    );
}

// ---- ensureBranchRefDirs ----

#[test]
fn restores_the_folders_a_branchs_loose_ref_needs_after_refs_were_packed() {
    let r = workspace_repo();
    git(&r.clone, &["pack-refs", "--all"]);
    let ref_dir = r.clone.join(".git/refs/heads/yarvis");
    if ref_dir.exists() {
        fs::remove_dir(&ref_dir).unwrap();
    }

    ensure_branch_ref_dirs(&SandboxRepo {
        clone_path: r.clone.clone(),
        branch: "yarvis/fix".into(),
        admin_name: Some("api".into()),
    })
    .unwrap();
    assert!(ref_dir.exists());
    assert!(r.clone.join(".git/logs/refs/heads/yarvis").exists());
    // And the branch's remote-tracking ref's, so a push from the sandbox can
    // update it.
    assert!(r.clone.join(".git/refs/remotes/origin/yarvis").exists());
    assert!(
        r.clone
            .join(".git/logs/refs/remotes/origin/yarvis")
            .exists()
    );
}

// ---- checkRepoIntegrity ----

#[tokio::test]
async fn finds_nothing_in_a_freshly_provisioned_repo() {
    let r = workspace_repo();
    assert_eq!(check(&r.clone, &r.worktree).await, vec![]);
}

#[tokio::test]
async fn finds_a_staged_submodule_gitmodules_doesnt_declare_pointing_outside_the_clone() {
    let r = workspace_repo();
    let marker = plant_submodule_command(&r.root, &r.worktree);

    let findings = check(&r.clone, &r.worktree).await;
    let problems = problems(&findings);
    assert!(problems.contains(&"a submodule entry that .gitmodules doesn't declare"));
    assert!(
        problems.contains(&"a submodule whose .git points outside the clone's submodule folders")
    );
    // Looking didn't set it off.
    assert!(!marker.exists());
}

#[tokio::test]
async fn finds_a_replace_ref() {
    let r = workspace_repo();
    let head = git(&r.clone, &["rev-parse", "HEAD"]).trim().to_string();
    git(&r.clone, &["commit", "-q", "--allow-empty", "-m", "other"]);
    let other = git(&r.clone, &["rev-parse", "HEAD"]).trim().to_string();
    git(&r.clone, &["replace", &head, &other]);

    assert_eq!(
        check(&r.clone, &r.worktree).await,
        vec![IntegrityFinding::new(
            "a replace ref swaps one commit's content for another",
            format!("refs/replace/{head}"),
        )]
    );
}

#[tokio::test]
async fn finds_a_commondir_in_the_clones_own_git_folder() {
    let r = workspace_repo();
    fs::write(
        r.clone.join(".git/commondir"),
        r.root.join("elsewhere").to_str().unwrap(),
    )
    .unwrap();

    let findings = check(&r.clone, &r.worktree).await;
    assert!(
        problems(&findings)
            .contains(&"the clone's git folder points git at another repository (commondir)")
    );
}

#[tokio::test]
async fn finds_a_worktree_whose_git_file_was_pointed_somewhere_else() {
    let r = workspace_repo();
    let elsewhere = r.root.join("elsewhere");
    git(
        &r.root,
        &["init", "-q", "--bare", elsewhere.to_str().unwrap()],
    );
    fs::write(
        r.worktree.join(".git"),
        format!("gitdir: {}\n", elsewhere.display()),
    )
    .unwrap();

    let findings = check(&r.clone, &r.worktree).await;
    assert!(
        problems(&findings)
            .contains(&"the worktree's .git file points somewhere other than its clone")
    );
}

#[tokio::test]
async fn finds_a_tag_that_shadows_a_remote_branch_which_yarviss_merge_ignores() {
    let r = cloned_workspace_repo();
    let seed = r.seed.as_ref().unwrap();
    fs::write(seed.join("f"), "real\n").unwrap();
    git(seed, &["commit", "-qam", "real"]);
    git(seed, &["push", "-q", "origin", "HEAD:main"]);
    git(&r.clone, &["fetch", "-q", "origin"]);

    // What a session could do with writable tags and objects: a commit of its
    // own, named so that `origin/main` finds it first.
    fs::write(r.worktree.join("f"), "planted\n").unwrap();
    git(&r.worktree, &["commit", "-qam", "planted"]);
    let planted = git(&r.worktree, &["rev-parse", "HEAD"]).trim().to_string();
    git(&r.worktree, &["reset", "-q", "--hard", "HEAD~1"]);
    git(&r.clone, &["tag", "origin/main", &planted]);
    // The shadow is real for anything that names the short ref.
    assert_eq!(git(&r.clone, &["rev-parse", "origin/main"]).trim(), planted);

    assert_eq!(
        merge_base_into_worktree(&runner(), &r.worktree, "main")
            .await
            .unwrap(),
        MergeOutcome::Merged
    );
    assert_eq!(fs::read_to_string(r.worktree.join("f")).unwrap(), "real\n");

    let findings = check(&r.clone, &r.worktree).await;
    assert!(findings.contains(&IntegrityFinding::new(
        "a ref that shadows the remote branch origin/main",
        "refs/tags/origin/main",
    )));
}

#[tokio::test]
async fn finds_a_worktree_put_on_a_branch_another_worktree_has_checked_out() {
    let r = workspace_repo();
    fs::write(
        r.clone.join(".git/worktrees/api/HEAD"),
        "ref: refs/heads/main\n",
    )
    .unwrap();

    let findings = check(&r.clone, &r.worktree).await;
    assert!(
        problems(&findings).contains(
            &"the worktree is on refs/heads/main, which another worktree has checked out"
        )
    );
}

#[tokio::test]
async fn finds_a_stopped_rebase_whose_remaining_steps_run_commands() {
    let r = workspace_repo();
    let rebase_dir = r.clone.join(".git/worktrees/api/rebase-merge");
    fs::create_dir(&rebase_dir).unwrap();
    fs::write(
        rebase_dir.join("git-rebase-todo"),
        "pick abc123 one\nexec make deploy\n",
    )
    .unwrap();

    let findings = check(&r.clone, &r.worktree).await;
    assert!(problems(&findings).contains(
        &"a stopped rebase has steps that run commands (if you started it with --exec, finish or abort it)"
    ));
}

// ---- symlinkScan: the integrity case ----

#[tokio::test]
async fn a_symlink_in_the_git_data_is_reported_by_the_integrity_check() {
    let r = workspace_repo();
    let target = r.root.join("target.txt");
    fs::write(&target, "keep\n").unwrap();
    let link = r.clone.join(".git/worktrees/api/MERGE_MSG");
    symlink(&target, &link).unwrap();

    let findings = check(&r.clone, &r.worktree).await;
    assert!(findings.contains(&IntegrityFinding::new(
        "a symlink or special file in the clone's git data",
        link.display().to_string(),
    )));
    assert_eq!(fs::read_to_string(&target).unwrap(), "keep\n");
}

// ---- checkBeforeWrite ----

struct Failing;

impl GitRunner for Failing {
    fn run(&self, _: Vec<String>, _: GitRunOptions) -> GitFuture<'_> {
        Box::pin(async {
            Ok(GitRunResult {
                stdout: String::new(),
                stderr: "boom".into(),
                exit_code: 128,
            })
        })
    }
}

struct Erroring;

impl GitRunner for Erroring {
    fn run(&self, _: Vec<String>, _: GitRunOptions) -> GitFuture<'_> {
        Box::pin(async { Err(GitError::Refused("spawn failed".into())) })
    }
}

#[tokio::test]
async fn counts_a_git_command_that_fails_as_a_finding_so_a_push_doesnt_go_ahead_unchecked() {
    let r = workspace_repo();
    assert_eq!(
        check_repo_integrity(&Failing, &r.clone, &r.worktree, false)
            .await
            .unwrap(),
        vec![]
    );
    let findings = check_before_write(&Failing, &r.clone, &r.worktree).await;
    assert!(problems(&findings).contains(&"couldn't check the refs"));
}

#[tokio::test]
async fn counts_a_check_that_throws_as_a_finding() {
    let r = workspace_repo();
    assert_eq!(
        check_before_write(&Erroring, &r.clone, &r.worktree).await,
        vec![IntegrityFinding::new(
            "the integrity check couldn't run (spawn failed)",
            r.worktree.display().to_string(),
        )]
    );
}

#[tokio::test]
async fn finds_nothing_in_a_clean_repo() {
    let r = workspace_repo();
    assert_eq!(
        check_before_write(&runner(), &r.clone, &r.worktree).await,
        vec![]
    );
}
