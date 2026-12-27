//! The cases for adding an extra worktree.

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::process::Command;
use std::sync::Mutex;

use yarvis_git::{GitFuture, GitRunOptions, GitRunner, HardenedGitRunner, list_local_branches};
use yarvis_server::features::workspaces::claude_settings::{
    ExtraWorktreeForSettings, RepoForSettings, WorkspaceForSettings, write_claude_settings,
};
use yarvis_server::features::workspaces::extra_worktree::{
    AddExtraWorktreeInput, AddExtraWorktreeResult,
};
use yarvis_server::features::workspaces::sandbox_paths::resolve_admin_name;
use yarvis_server::features::workspaces::service::{
    ArchiveWorkspaceInput, ExtraWorktreeError, ProvisionEvent, ProvisionOptions, WorkspaceDetail,
};

use super::*;

/// Enough identity to commit, with the developer's own config kept out so a
/// signing or hook setting can't get in the way.
const GIT_TEST_ENV: [(&str, &str); 6] = [
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_CONFIG_SYSTEM", "/dev/null"),
    ("GIT_AUTHOR_NAME", "t"),
    ("GIT_AUTHOR_EMAIL", "t@t"),
    ("GIT_COMMITTER_NAME", "t"),
    ("GIT_COMMITTER_EMAIL", "t@t"),
];

fn git_output(cwd: &Path, args: &[&str]) -> std::process::Output {
    Command::new("git")
        .args(args)
        .current_dir(cwd)
        .envs(GIT_TEST_ENV)
        .output()
        .expect("git runs")
}

/// Runs plain git in `cwd` and answers with its trimmed stdout.
fn git(cwd: &Path, args: &[&str]) -> String {
    let out = git_output(cwd, args);
    assert!(
        out.status.success(),
        "git {}: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn commit(cwd: &Path, file: &str) {
    fs::write(cwd.join(file), file).unwrap();
    git(cwd, &["add", file]);
    git(cwd, &["commit", "-qm", file]);
}

type AfterAdd = Box<dyn FnOnce() + Send>;

/// The hardened runner, except that fetching is a no-op: it refuses local
/// remotes, so `origin`'s branches are written as remote-tracking refs.
struct RealGit {
    git: HardenedGitRunner,
    /// Runs once git has checked out a new worktree, as an agent racing the add would.
    after_add: Mutex<Option<AfterAdd>>,
}

impl GitRunner for RealGit {
    fn run(&self, args: Vec<String>, opts: GitRunOptions) -> GitFuture<'_> {
        Box::pin(async move {
            // Past the `-c` pair that turns hooks off.
            let command = args.iter().find(|a| *a != "-c" && !a.contains('='));
            if command.map(String::as_str) == Some("fetch") {
                return Ok(GitRunResult::default());
            }
            let adds_worktree =
                args.iter().any(|a| a == "worktree") && args.iter().any(|a| a == "add");
            let result = self.git.run(args, opts).await;
            if adds_worktree && let Some(after) = self.after_add.lock().unwrap().take() {
                after();
            }
            result
        })
    }
}

struct Fixture {
    api: Api,
    _dirs: [tempfile::TempDir; 2],
    workspace_id: Uuid,
    repo_id: Uuid,
    wr_id: Uuid,
    /// The workspace folder.
    root: PathBuf,
    branch: String,
    worktree: PathBuf,
    clone: PathBuf,
    git: Arc<RealGit>,
}

impl Fixture {
    async fn add(
        &self,
        branch: &str,
        base: Option<&str>,
    ) -> Result<AddExtraWorktreeResult, ExtraWorktreeError> {
        self.add_to("widget", branch, base).await
    }

    async fn add_to(
        &self,
        repo: &str,
        branch: &str,
        base: Option<&str>,
    ) -> Result<AddExtraWorktreeResult, ExtraWorktreeError> {
        service::add_extra_worktree(
            &self.api.state,
            self.workspace_id,
            AddExtraWorktreeInput {
                repo: repo.into(),
                branch: branch.into(),
                base: base.map(str::to_string),
            },
        )
        .await
    }

    async fn refusal(&self, branch: &str, base: Option<&str>) -> String {
        self.add(branch, base).await.unwrap_err().to_string()
    }

    async fn detail(&self) -> WorkspaceDetail {
        service::get_workspace(self.api.db(), self.workspace_id)
            .await
            .unwrap()
            .unwrap()
    }

    async fn extra_worktree_count(&self) -> usize {
        self.detail().await.repos[0].extra_worktrees.len()
    }

    async fn archive(&self, force: bool) -> service::ArchiveResult {
        service::archive_workspace(
            &self.api.state,
            self.workspace_id,
            ArchiveWorkspaceInput {
                force,
                ..ArchiveWorkspaceInput::default()
            },
        )
        .await
        .unwrap()
    }

    async fn local_branches(&self) -> Vec<String> {
        list_local_branches(self.git.as_ref(), &self.clone)
            .await
            .unwrap()
    }

    fn after_worktree_add(&self, after: impl FnOnce() + Send + 'static) {
        *self.git.after_add.lock().unwrap() = Some(Box::new(after));
    }

    /// The service's settings write, for a workspace read back from the database.
    async fn write_settings(&self) {
        let detail = self.detail().await;
        write_claude_settings(&WorkspaceForSettings {
            id: detail.id.to_string(),
            root_path: detail.root_path.clone().into(),
            repos: detail
                .repos
                .iter()
                .map(|wr| RepoForSettings {
                    status: wr.status.as_str().to_string(),
                    branch: wr.branch.clone(),
                    worktree_path: wr.worktree_path.clone().into(),
                    primary_clone_path: wr.repo.primary_clone_path.clone().into(),
                    extra_worktrees: wr
                        .extra_worktrees
                        .iter()
                        .map(|e| ExtraWorktreeForSettings {
                            branch: e.branch.clone(),
                            worktree_path: e.worktree_path.clone().into(),
                        })
                        .collect(),
                })
                .collect(),
            denied_tools: Vec::new(),
            code_in_container: false,
            shaping: false,
        });
    }

    /// The sandbox's `allowWrite` and `denyWrite` from the workspace's settings.
    fn settings(&self) -> (Vec<String>, Vec<String>) {
        let text = fs::read_to_string(self.root.join(".claude/settings.json")).unwrap();
        let settings: Value = serde_json::from_str(&text).unwrap();
        let list = |key: &str| -> Vec<String> {
            serde_json::from_value(settings["sandbox"]["filesystem"][key].clone()).unwrap()
        };
        (list("allowWrite"), list("denyWrite"))
    }

    /// Another workspace on the same repo, as `createWorkspace` leaves it.
    async fn other_workspace(&self, name: &str) -> service::Workspace {
        workspace_service(&self.api, name, vec![self.repo_id]).await
    }
}

/// A workspace provisioned with the fake runner, then given a real clone and
/// worktree: `origin` has `main`, `pushed/feature` and `develop`, and only
/// `main` and the workspace's own branch are local.
async fn with_real_clone() -> Fixture {
    let workspaces = tempfile::tempdir().unwrap();
    let mut api = Api::new().await;
    api.state.workspaces = State::with_root(fs::canonicalize(workspaces.path()).unwrap())
        .with_git(Arc::new(fake_git()));
    let repo_id = id(&widget(&api).await);
    let workspace_id = id(&create_workspace(
        &api,
        json!({ "name": "with worktrees", "repoIds": [repo_id] }),
    )
    .await);
    let provisioned =
        service::provision_and_wait(&api.state, workspace_id, ProvisionOptions::default()).await;
    assert!(
        matches!(provisioned, ProvisionEvent::Done { status } if status == WorkspaceStatus::Active),
        "{provisioned:?}"
    );
    let detail = service::get_workspace(api.db(), workspace_id)
        .await
        .unwrap()
        .unwrap();
    let wr = &detail.repos[0];
    let worktree = PathBuf::from(&wr.worktree_path);

    // Under `.repos/`, as every real clone is: that is how a settings rewrite
    // tells its own sandbox entries from the user's.
    let scratch = tempfile::tempdir().unwrap();
    let clone = fs::canonicalize(scratch.path())
        .unwrap()
        .join(".repos/acme-widget");
    fs::create_dir_all(&clone).unwrap();
    git(&clone, &["init", "-q", "-b", "main"]);
    git(
        &clone,
        &[
            "remote",
            "add",
            "origin",
            "https://example.invalid/widget.git",
        ],
    );
    commit(&clone, "base.ts");
    git(&clone, &["update-ref", "refs/remotes/origin/main", "main"]);
    git(&clone, &["checkout", "-q", "-b", "pushed/feature"]);
    commit(&clone, "pushed.ts");
    git(
        &clone,
        &[
            "update-ref",
            "refs/remotes/origin/pushed/feature",
            "pushed/feature",
        ],
    );
    git(&clone, &["checkout", "-q", "-b", "develop", "main"]);
    commit(&clone, "develop.ts");
    git(
        &clone,
        &["update-ref", "refs/remotes/origin/develop", "develop"],
    );
    git(&clone, &["checkout", "-q", "main"]);
    git(&clone, &["branch", "-q", "-D", "pushed/feature", "develop"]);
    // Packed, as a clone's refs are after `git gc`: a case-variant name then
    // isn't seen by a lookup of its own loose file.
    git(&clone, &["pack-refs", "--all"]);
    fs::remove_dir_all(&worktree).unwrap();
    git(
        &clone,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            &wr.branch,
            worktree.to_str().unwrap(),
            "main",
        ],
    );
    sqlx::query("UPDATE repos SET primary_clone_path = $2 WHERE id = $1")
        .bind(repo_id)
        .bind(clone.to_str().unwrap())
        .execute(api.db())
        .await
        .unwrap();

    let real = Arc::new(RealGit {
        git: HardenedGitRunner::with_env(
            GIT_TEST_ENV
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        ),
        after_add: Mutex::new(None),
    });
    api.state.workspaces = api.state.workspaces.with_git(real.clone());
    Fixture {
        workspace_id,
        repo_id,
        wr_id: wr.id,
        root: PathBuf::from(&detail.root_path),
        branch: wr.branch.clone(),
        worktree,
        clone,
        git: real,
        api,
        _dirs: [workspaces, scratch],
    }
}

fn has_branch(clone: &Path, branch: &str) -> bool {
    git_output(
        clone,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ],
    )
    .status
    .success()
}

#[tokio::test]
async fn cuts_a_new_branch_from_the_base_and_lets_the_sandbox_commit_to_it() {
    let f = with_real_clone().await;
    f.write_settings().await;
    let (before, _) = f.settings();

    let added = f.add("stack/two", None).await.unwrap();

    assert_eq!(
        added,
        AddExtraWorktreeResult {
            path: format!("{}/widget-stack-two", f.root.display()),
            branch: "stack/two".into(),
            started_from: "origin/main".into(),
            note: None,
        }
    );
    assert!(Path::new(&added.path).join("base.ts").exists());
    let admin = resolve_admin_name(&f.clone, Path::new(&added.path)).expect("an admin dir");
    let (allow, deny) = f.settings();
    let git = format!("{}/.git", f.clone.display());
    // Exactly the new branch and worktree, on top of what the workspace had.
    let mut new: Vec<&String> = allow.iter().filter(|p| !before.contains(p)).collect();
    new.sort();
    let mut expected = [
        format!("{git}/logs/refs/heads/stack/two"),
        format!("{git}/logs/refs/remotes/origin/stack/two"),
        format!("{git}/refs/heads/stack/two"),
        format!("{git}/refs/heads/stack/two.lock"),
        format!("{git}/refs/remotes/origin/stack/two"),
        format!("{git}/refs/remotes/origin/stack/two.lock"),
        format!("{git}/worktrees/{admin}"),
    ];
    expected.sort();
    assert_eq!(new, expected.iter().collect::<Vec<_>>());
    assert!(before.iter().all(|p| allow.contains(p)));
    assert!(deny.contains(&format!("{git}/worktrees/{admin}/gitdir")));
    // Shared entries are listed once.
    let objects = format!("{git}/objects");
    assert_eq!(allow.iter().filter(|p| **p == objects).count(), 1);
    // Nothing is left beside the workspace folders.
    let staging: Vec<_> = fs::read_dir(f.root.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".worktree-staging"))
        .collect();
    assert_eq!(staging, Vec::<String>::new());
}

#[tokio::test]
async fn cuts_a_new_branch_from_the_base_it_is_given() {
    let f = with_real_clone().await;

    let added = f.add("on-develop", Some("develop")).await.unwrap();

    assert_eq!(added.started_from, "origin/develop");
    assert!(Path::new(&added.path).join("develop.ts").exists());
}

#[tokio::test]
async fn runs_none_of_the_repos_hooks_on_the_checkout() {
    let f = with_real_clone().await;
    let marker = f.clone.join("hook-ran");
    let hook = f.clone.join(".git/hooks/post-checkout");
    fs::write(
        &hook,
        format!("#!/bin/sh\ntouch \"{}\"\n", marker.display()),
    )
    .unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();

    f.add("fresh", None).await.unwrap();

    assert!(!marker.exists());
}

#[tokio::test]
async fn refuses_a_path_something_already_holds_a_symlink_included() {
    let f = with_real_clone().await;
    let victim = tempfile::tempdir().unwrap();
    symlink(victim.path(), f.root.join("widget-fresh")).unwrap();

    let err = f.refusal("fresh", None).await;

    assert!(err.contains("already exists"), "{err}");
}

#[tokio::test]
async fn undoes_a_failed_move_without_touching_a_worktree_the_agent_pointed_a_symlink_at() {
    let f = with_real_clone().await;
    let (target, planted) = (f.worktree.clone(), f.root.join("widget-fresh"));
    // The agent swaps the destination for a symlink once git has checked out.
    f.after_worktree_add(move || symlink(target, planted).unwrap());

    assert!(f.add("fresh", None).await.is_err());

    assert!(f.worktree.join("base.ts").exists());
    assert!(!has_branch(&f.clone, "fresh"));
    assert_eq!(f.extra_worktree_count().await, 0);
}

#[tokio::test]
async fn removes_the_moved_worktree_when_recording_it_fails_after_the_move() {
    let f = with_real_clone().await;
    let gitdir = f.clone.join(".git/worktrees/widget-fresh/gitdir");
    // A read-only admin `gitdir` file still matches the staged worktree, but
    // the write after the rename fails.
    f.after_worktree_add(move || {
        fs::set_permissions(gitdir, fs::Permissions::from_mode(0o444)).unwrap();
    });

    assert!(f.add("fresh", None).await.is_err());

    assert!(!f.root.join("widget-fresh").exists());
    assert!(f.worktree.join("base.ts").exists());
    assert!(!has_branch(&f.clone, "fresh"));
    assert_eq!(f.extra_worktree_count().await, 0);
}

#[tokio::test]
async fn runs_no_lfs_filter_on_the_checkout() {
    let f = with_real_clone().await;
    let marker = f.clone.join("smudge-ran");
    fs::write(f.clone.join(".gitattributes"), "*.ts filter=lfs\n").unwrap();
    git(&f.clone, &["add", ".gitattributes"]);
    git(&f.clone, &["commit", "-qm", "attributes"]);
    git(
        &f.clone,
        &["update-ref", "refs/remotes/origin/main", "main"],
    );
    git(
        &f.clone,
        &[
            "config",
            "filter.lfs.smudge",
            &format!("sh -c 'touch \"{}\"; cat'", marker.display()),
        ],
    );
    git(&f.clone, &["config", "filter.lfs.required", "true"]);

    let added = f.add("fresh", None).await.unwrap();

    assert!(Path::new(&added.path).join("base.ts").exists());
    assert!(!marker.exists());
}

#[tokio::test]
async fn refuses_a_branch_that_would_nest_with_a_remote_one() {
    let f = with_real_clone().await;
    for branch in ["pushed", "pushed/feature/x"] {
        let err = f.refusal(branch, None).await;
        assert!(
            err.contains("collides with the remote branch pushed/feature"),
            "{branch}: {err}"
        );
    }
}

#[tokio::test]
async fn adds_a_worktree_again_where_a_removed_one_was() {
    let f = with_real_clone().await;
    let first = f.add("stack/two", None).await.unwrap();
    git(&f.clone, &["worktree", "remove", &first.path]);
    git(&f.clone, &["branch", "-q", "-D", "stack/two"]);

    let again = f.add("stack/two", None).await.unwrap();

    assert_eq!(again.path, first.path);
    let (allow, _) = f.settings();
    assert!(allow.contains(&format!("{}/.git/refs/heads/stack/two", f.clone.display())));
    assert_eq!(f.extra_worktree_count().await, 1);
}

#[tokio::test]
async fn checks_out_a_branch_that_is_only_on_the_remote() {
    let f = with_real_clone().await;

    let added = f.add("pushed/feature", None).await.unwrap();

    assert_eq!(added.started_from, "origin/pushed/feature");
    assert!(Path::new(&added.path).join("pushed.ts").exists());
}

#[tokio::test]
async fn drops_a_removed_worktrees_grant_the_next_time_the_settings_are_written() {
    let f = with_real_clone().await;
    let added = f.add("stack/two", None).await.unwrap();

    git(&f.clone, &["worktree", "remove", &added.path]);
    f.write_settings().await;

    let (allow, _) = f.settings();
    assert!(!allow.contains(&format!("{}/.git/refs/heads/stack/two", f.clone.display())));
}

#[tokio::test]
async fn refuses_a_branch_it_would_be_unsafe_to_grant() {
    let f = with_real_clone().await;
    git(&f.clone, &["branch", "kept", "main"]);

    let cases: [(&str, Option<&str>, &str); 12] = [
        (&f.branch, None, "collides with the existing branch"),
        ("main", None, "collides with the existing branch main"),
        // The same ref file as `main` on a case-insensitive filesystem.
        ("MAIN", None, "collides with the existing branch main"),
        ("Kept", None, "collides with the existing branch kept"),
        ("kept/inner", None, "collides with the existing branch kept"),
        ("origin/main", None, "can't be used as a branch name"),
        ("FETCH_HEAD", None, "can't be used as a branch name"),
        ("Pushed/Feature", None, "use that exact name"),
        ("--upload-pack=x", None, "unsupported branch name"),
        ("../escape", None, "unsupported branch name"),
        ("pushed/feature", Some("main"), "already on the remote"),
        ("fresh", Some("nowhere"), "no remote branch nowhere"),
    ];
    for (branch, base, expected) in cases {
        let err = f.refusal(branch, base).await;
        assert!(err.contains(expected), "{branch}: {err}");
    }
    let err = f.add_to("other", "fresh", None).await.unwrap_err();
    assert!(err.to_string().contains("no ready repo \"other\""), "{err}");
    assert_eq!(f.extra_worktree_count().await, 0);
}

#[tokio::test]
async fn refuses_a_remote_branch_another_workspace_on_the_repo_stacks_on() {
    let f = with_real_clone().await;
    let other = f.other_workspace("stacked").await;
    sqlx::query(
        "UPDATE workspace_repos SET base_branch = 'pushed/feature' WHERE workspace_id = $1",
    )
    .bind(other.id)
    .execute(f.api.db())
    .await
    .unwrap();

    let err = f.refusal("pushed/feature", None).await;

    assert!(
        err.contains("collides with the existing branch pushed/feature"),
        "{err}"
    );
}

#[tokio::test]
async fn refuses_while_the_workspace_isnt_active() {
    let f = with_real_clone().await;
    sqlx::query("UPDATE workspaces SET status = 'archiving' WHERE id = $1")
        .bind(f.workspace_id)
        .execute(f.api.db())
        .await
        .unwrap();

    let err = f.refusal("fresh", None).await;

    assert!(err.contains("archiving, not active"), "{err}");
}

/// Commits a new file in `worktree`.
fn commit_work(worktree: &Path, file: &str) {
    fs::write(worktree.join(file), file).unwrap();
    git(worktree, &["add", file]);
    git(worktree, &["commit", "-qm", file]);
}

fn assert_archived(result: &service::ArchiveResult) {
    assert_eq!(result.status, WorkspaceStatus::Archived);
    assert!(result.errors.is_empty(), "{:?}", result.errors);
}

#[tokio::test]
async fn deletes_the_landed_branches_on_archive_and_keeps_one_with_new_work() {
    let f = with_real_clone().await;
    f.add("stack/landed", None).await.unwrap();
    let working = f.add("stack/working", None).await.unwrap();
    commit_work(Path::new(&working.path), "new.ts");

    let result = f.archive(false).await;

    assert_archived(&result);
    let branches = f.local_branches().await;
    // The workspace's own branch and stack/landed have nothing main lacks.
    assert!(!branches.contains(&f.branch));
    assert!(!branches.contains(&"stack/landed".to_string()));
    assert!(branches.contains(&"stack/working".to_string()));
    assert_eq!(f.extra_worktree_count().await, 0);
}

#[tokio::test]
async fn deletes_a_landed_branch_on_archive_after_its_worktree_was_removed() {
    let f = with_real_clone().await;
    let removed = f.add("stack/removed", None).await.unwrap();
    git(&f.clone, &["worktree", "remove", &removed.path]);
    // Adding a worktree must not forget the removed one, or archive never sees its branch.
    f.add("stack/later", None).await.unwrap();

    let result = f.archive(false).await;

    assert_archived(&result);
    let branches = f.local_branches().await;
    assert!(!branches.contains(&"stack/removed".to_string()));
    assert!(!branches.contains(&"stack/later".to_string()));
}

#[tokio::test]
async fn keeps_an_added_branch_with_commits_the_base_doesnt_have() {
    let f = with_real_clone().await;
    let added = f.add("stack/work", None).await.unwrap();
    commit_work(Path::new(&added.path), "work.ts");
    git(&f.clone, &["worktree", "remove", &added.path]);

    let result = f.archive(false).await;

    assert_eq!(result.status, WorkspaceStatus::Archived);
    assert!(f.local_branches().await.contains(&"stack/work".to_string()));
}

#[tokio::test]
async fn stops_on_commits_made_after_a_squash_merge_and_deletes_them_on_a_forced_retry() {
    let f = with_real_clone().await;
    commit_work(&f.worktree, "feature.ts");
    let pr_head = git(
        &f.clone,
        &["rev-parse", &format!("refs/heads/{}", f.branch)],
    );
    // A squash merge of the PR onto origin/main: its tree, with main as the only parent.
    let squash = git(
        &f.clone,
        &[
            "commit-tree",
            &format!("{pr_head}^{{tree}}"),
            "-p",
            "refs/remotes/origin/main",
            "-m",
            "squash",
        ],
    );
    git(
        &f.clone,
        &["update-ref", "refs/remotes/origin/main", &squash],
    );
    sqlx::query(
        "INSERT INTO workspace_repo_pr
           (workspace_repo_id, pr_number, pr_state, head_sha, head_branch)
         VALUES ($1, 7, 'merged', $2, $3)",
    )
    .bind(f.wr_id)
    .bind(&pr_head)
    .bind(&f.branch)
    .execute(f.api.db())
    .await
    .unwrap();
    commit_work(&f.worktree, "late.ts");

    let blocked = f.archive(false).await;

    assert_eq!(blocked.status, WorkspaceStatus::Archiving);
    assert!(
        blocked.errors[0]
            .message
            .contains("1 commit(s) that no remote has"),
        "{:?}",
        blocked.errors
    );
    assert!(f.worktree.exists());
    assert!(f.local_branches().await.contains(&f.branch));

    let forced = f.archive(true).await;

    assert_archived(&forced);
    assert!(!f.local_branches().await.contains(&f.branch));
}

#[tokio::test]
async fn keeps_a_landed_branch_on_archive_that_another_workspace_stacks_on() {
    let f = with_real_clone().await;
    f.add("stack/shared", None).await.unwrap();
    let other = f.other_workspace("stacked").await;
    // A different case, which is the same ref file on macOS.
    sqlx::query("UPDATE workspace_repos SET base_branch = 'Stack/Shared' WHERE workspace_id = $1")
        .bind(other.id)
        .execute(f.api.db())
        .await
        .unwrap();

    let result = f.archive(false).await;

    assert_archived(&result);
    assert!(
        f.local_branches()
            .await
            .contains(&"stack/shared".to_string())
    );
}

#[tokio::test]
async fn treats_another_workspaces_added_branch_as_in_use() {
    let f = with_real_clone().await;
    f.add("stack/mine", None).await.unwrap();
    let other = f.other_workspace("sibling").await;
    let (other_wr, _) = first_workspace_repo(&f.api, other.id).await;
    // As if the sibling had added these, and its own stack/theirs folder was since deleted.
    for branch in ["stack/mine", "stack/theirs"] {
        sqlx::query(
            "INSERT INTO workspace_extra_worktrees (workspace_repo_id, branch, worktree_path)
             VALUES ($1, $2, $3)",
        )
        .bind(other_wr)
        .bind(branch)
        .bind(format!(
            "{}/widget-{}",
            other.root_path,
            branch.replace('/', "-")
        ))
        .execute(f.api.db())
        .await
        .unwrap();
    }

    let err = f.refusal("stack/theirs", None).await;
    assert!(
        err.contains("collides with the existing branch stack/theirs"),
        "{err}"
    );
    let result = f.archive(false).await;
    assert_archived(&result);
    assert!(f.local_branches().await.contains(&"stack/mine".to_string()));
}

mod track_current_branch {
    use yarvis_server::features::workspaces::service::{
        TrackBranchError, TrackBranchResult, TrackRepo, track_current_branch,
    };

    use super::*;

    impl Fixture {
        async fn track(&self) -> Result<TrackBranchResult, TrackBranchError> {
            track_current_branch(
                &self.api.state,
                self.workspace_id,
                TrackRepo::Named("widget"),
            )
            .await
        }

        async fn link(&self, number: i32, head_branch: &str) {
            sqlx::query(
                "INSERT INTO workspace_repo_pr (workspace_repo_id, pr_number, head_branch)
                 VALUES ($1, $2, $3)",
            )
            .bind(self.wr_id)
            .bind(number)
            .bind(head_branch)
            .execute(self.api.db())
            .await
            .unwrap();
        }

        async fn linked(&self) -> Vec<i32> {
            sqlx::query_scalar(
                "SELECT pr_number FROM workspace_repo_pr WHERE workspace_repo_id = $1
                 ORDER BY pr_number",
            )
            .bind(self.wr_id)
            .fetch_all(self.api.db())
            .await
            .unwrap()
        }
    }

    #[tokio::test]
    async fn tracks_a_branch_stacked_on_the_original_and_moves_its_prs_and_sandbox_with_it() {
        let f = with_real_clone().await;
        f.write_settings().await;
        f.link(1, &f.branch).await;
        f.link(2, "someone/else").await;
        git(&f.worktree, &["checkout", "-q", "-b", "stacked"]);

        let tracked = f.track().await.unwrap();

        assert_eq!(
            tracked,
            TrackBranchResult {
                repo: "widget".into(),
                previous_branch: f.branch.clone(),
                branch: "stacked".into(),
                changed: true,
                unlinked_prs: vec![1],
                detect_error: None,
            }
        );
        let wr = &f.detail().await.repos[0];
        assert_eq!(wr.branch, "stacked");
        assert!(wr.existing_branch);
        // Only the previous branch's PR goes; one linked from elsewhere stays.
        assert_eq!(f.linked().await, vec![2]);
        let (allow, _) = f.settings();
        let git_dir = format!("{}/.git", f.clone.display());
        assert!(allow.contains(&format!("{git_dir}/refs/heads/stacked")));
        assert!(!allow.contains(&format!("{git_dir}/refs/heads/{}", f.branch)));
    }

    #[tokio::test]
    async fn changes_nothing_when_the_repo_already_tracks_the_checked_out_branch() {
        let f = with_real_clone().await;
        f.link(1, &f.branch).await;

        let tracked = f.track().await.unwrap();

        assert!(!tracked.changed);
        assert_eq!(tracked.branch, f.branch);
        assert_eq!(f.linked().await, vec![1]);
    }

    #[tokio::test]
    async fn refuses_a_detached_head() {
        let f = with_real_clone().await;
        git(&f.worktree, &["checkout", "-q", "--detach"]);

        let refusal = f.track().await.unwrap_err().to_string();

        assert!(refusal.contains("detached HEAD"), "{refusal}");
        assert_eq!(f.detail().await.repos[0].branch, f.branch);
    }

    #[tokio::test]
    async fn refuses_the_base_branch() {
        let f = with_real_clone().await;
        git(
            &f.worktree,
            &["checkout", "-q", "--ignore-other-worktrees", "main"],
        );

        let refusal = f.track().await.unwrap_err().to_string();

        assert!(refusal.contains("base branch"), "{refusal}");
        assert_eq!(f.detail().await.repos[0].branch, f.branch);
    }

    #[tokio::test]
    async fn lets_only_the_user_track_a_branch_that_isnt_stacked_on_the_tracked_one() {
        let f = with_real_clone().await;
        commit(&f.worktree, "mine.ts");
        git(&f.worktree, &["checkout", "-q", "-b", "elsewhere", "main"]);
        commit(&f.worktree, "elsewhere.ts");

        let refusal = f.track().await.unwrap_err().to_string();
        assert!(refusal.contains("isn't stacked on"), "{refusal}");
        assert_eq!(f.detail().await.repos[0].branch, f.branch);

        let tracked = track_current_branch(&f.api.state, f.workspace_id, TrackRepo::Id(f.wr_id))
            .await
            .unwrap();
        assert_eq!(tracked.branch, "elsewhere");
    }

    #[tokio::test]
    async fn refuses_the_agent_a_branch_an_archived_workspace_kept() {
        let f = with_real_clone().await;
        let other = f.other_workspace("old").await;
        sqlx::query("UPDATE workspaces SET status = 'archived' WHERE id = $1")
            .bind(other.id)
            .execute(f.api.db())
            .await
            .unwrap();
        sqlx::query("UPDATE workspace_repos SET branch = 'kept' WHERE workspace_id = $1")
            .bind(other.id)
            .execute(f.api.db())
            .await
            .unwrap();
        git(&f.worktree, &["checkout", "-q", "-b", "kept"]);

        let refusal = f.track().await.unwrap_err().to_string();

        assert!(refusal.contains("a workspace already uses"), "{refusal}");
        assert_eq!(f.detail().await.repos[0].branch, f.branch);
    }

    #[tokio::test]
    async fn keeps_a_pr_the_user_unlinked_so_it_stays_unlinked() {
        let f = with_real_clone().await;
        f.link(1, &f.branch).await;
        sqlx::query("UPDATE workspace_repo_pr SET dismissed = true WHERE pr_number = 1")
            .execute(f.api.db())
            .await
            .unwrap();
        git(&f.worktree, &["checkout", "-q", "-b", "stacked"]);

        let tracked = f.track().await.unwrap();

        assert!(tracked.unlinked_prs.is_empty());
        assert_eq!(f.linked().await, vec![1]);
    }

    #[tokio::test]
    async fn refuses_a_reserved_name() {
        let f = with_real_clone().await;
        git(&f.worktree, &["checkout", "-q", "-b", "origin/sneaky"]);

        let refusal = f.track().await.unwrap_err().to_string();

        assert!(refusal.contains("can't be tracked"), "{refusal}");
        assert_eq!(f.detail().await.repos[0].branch, f.branch);
    }

    #[tokio::test]
    async fn refuses_a_branch_that_isnt_in_the_clone() {
        let f = with_real_clone().await;
        // An unborn branch, as a session writing HEAD itself could leave it.
        git(&f.worktree, &["symbolic-ref", "HEAD", "refs/heads/ghost"]);

        let refusal = f.track().await.unwrap_err().to_string();

        assert!(refusal.contains("not a local branch"), "{refusal}");
        assert_eq!(f.detail().await.repos[0].branch, f.branch);
    }

    #[tokio::test]
    async fn refuses_a_branch_another_active_workspace_tracks() {
        let f = with_real_clone().await;
        let other = f.other_workspace("other").await;
        sqlx::query("UPDATE workspace_repos SET branch = 'shared' WHERE workspace_id = $1")
            .bind(other.id)
            .execute(f.api.db())
            .await
            .unwrap();
        git(&f.worktree, &["checkout", "-q", "-b", "Shared"]);

        let refusal = f.track().await.unwrap_err().to_string();

        assert!(refusal.contains("collides with shared"), "{refusal}");
        assert_eq!(f.detail().await.repos[0].branch, f.branch);
    }

    #[tokio::test]
    async fn the_route_retracks_and_the_sync_reports_the_checked_out_branch() {
        let f = with_real_clone().await;
        git(&f.worktree, &["checkout", "-q", "-b", "stacked"]);
        let base = format!("/api/workspaces/{}/repos/{}", f.workspace_id, f.wr_id);

        let (status, sync) = f.api.get(&format!("{base}/sync")).await;
        assert_eq!(status, StatusCode::OK, "{sync}");
        assert_eq!(sync["checkedOutBranch"], "stacked");

        let (status, body) = f
            .api
            .call("POST", &format!("{base}/track-branch"), None)
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["branch"], "stacked");
        assert_eq!(body["previousBranch"], f.branch.as_str());
        assert_eq!(body["changed"], true);

        git(&f.worktree, &["checkout", "-q", "--detach"]);
        let (status, body) = f
            .api
            .call("POST", &format!("{base}/track-branch"), None)
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }
}

/// A locked builder's sandbox is set when its session starts, so it is told
/// the new worktree's git works only after a restart.
#[tokio::test]
async fn a_locked_builder_is_told_the_new_worktree_commits_after_a_restart() {
    let f = with_real_clone().await;
    f.write_settings().await;
    let added = f.add("stack/two", None).await.unwrap();
    assert_eq!(added.note, None);

    sqlx::query(
        "UPDATE workspaces SET factory_app_builder = true, factory_builder_isolation = 'locked'
         WHERE id = $1",
    )
    .bind(f.workspace_id)
    .execute(f.api.db())
    .await
    .unwrap();
    let added = f.add("stack/three", None).await.unwrap();
    let note = added.note.expect("no note for a locked builder");
    assert!(note.contains("after the session restarts"), "{note}");
}

/// Offloaded harness tasks, which work in an extra worktree. A fake `claude`
/// stands in for the harness: it records its prompt, commits one file and
/// answers.
mod offload_harness {
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::time::Duration;

    use yarvis_agent_cli::process::{group_alive, process_start_time};
    use yarvis_server::features::offload::State as OffloadState;
    use yarvis_server::features::offload::harness::{HarnessExecutor, resolve_target};
    use yarvis_server::features::offload::runner::{Assistants, YarvisExecutor, pump};
    use yarvis_server::features::offload::store::{self, NewTask, OffloadTask, TaskStatus};

    use super::*;

    const COMMIT: &str = r#"echo change > harness.txt
git add harness.txt
git -c user.name=t -c user.email=t@t -c commit.gpgsign=false commit -qm "Harness change""#;
    const SUCCEED: &str = r#"printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"Made the change."}'"#;

    /// A clone whose harness tasks run a shell script in place of the CLI.
    struct Harnessed {
        f: Fixture,
        dir: tempfile::TempDir,
    }

    impl Harnessed {
        /// `$OUT` in the script is a folder the test can read.
        async fn new(script: &str) -> Self {
            let mut f = with_real_clone().await;
            let dir = tempfile::tempdir().unwrap();
            let program = dir.path().join("cli");
            fs::write(
                &program,
                format!(
                    "#!/bin/sh\nexport GIT_CONFIG_GLOBAL=/dev/null\nOUT='{}'\n{script}\n",
                    dir.path().display()
                ),
            )
            .unwrap();
            fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
            f.api.state.offload = OffloadState::with_executor(Arc::new(Assistants {
                yarvis: YarvisExecutor,
                harness: HarnessExecutor::with_program(program.to_string_lossy()),
            }));
            Self { f, dir }
        }

        /// Beats every 50ms and stops a task after `timeout`.
        fn with_timeout(mut self, timeout: Duration) -> Self {
            let offload = self.f.api.state.offload.clone();
            self.f.api.state.offload = offload.with_timings(Duration::from_millis(50), timeout);
            self
        }

        fn save_settings(&self, settings: Value) {
            fs::write(self.f.api.state.settings.path(), settings.to_string()).unwrap();
        }

        async fn queue(&self, branch: Option<&str>) -> OffloadTask {
            self.queue_from(branch, None).await
        }

        async fn queue_from(&self, branch: Option<&str>, base: Option<&str>) -> OffloadTask {
            let (repo, branch) =
                resolve_target(&self.f.api.state, self.f.workspace_id, None, branch)
                    .await
                    .unwrap();
            let task = store::enqueue(
                self.f.api.db(),
                NewTask {
                    workspace_id: Some(self.f.workspace_id),
                    assistant: "harness",
                    task: "Fix the typo in base.ts",
                    context: Some("the review comment"),
                    repo: Some(&repo),
                    branch: Some(&branch),
                    base,
                },
            )
            .await
            .unwrap();
            pump(&self.f.api.state).await.unwrap();
            task
        }

        async fn get(&self, id: Uuid) -> OffloadTask {
            store::get_task(self.f.api.db(), id, Some(self.f.workspace_id))
                .await
                .unwrap()
                .unwrap()
        }

        async fn finished(&self, id: Uuid) -> OffloadTask {
            crate::common::until("the task to finish", || async {
                let task = self.get(id).await;
                task.status.is_finished().then_some(task)
            })
            .await
        }

        async fn run(&self, branch: Option<&str>) -> OffloadTask {
            let task = self.queue(branch).await;
            self.finished(task.id).await
        }

        fn out(&self, name: &str) -> Option<String> {
            fs::read_to_string(self.dir.path().join(name)).ok()
        }

        async fn harness_pid(&self) -> i32 {
            crate::common::until("the harness to be recorded", || async {
                sqlx::query_scalar::<_, i32>(
                    "SELECT harness_pid FROM offload_tasks WHERE harness_pid IS NOT NULL",
                )
                .fetch_optional(self.f.api.db())
                .await
                .unwrap()
            })
            .await
        }

        /// A process group recorded on a running task of `runner` that last
        /// beat `beat_ago` ago, with nothing here running it.
        async fn orphan(&self, runner: &str, beat_ago: &str) -> std::process::Child {
            let orphan = Command::new("/bin/sleep")
                .arg("300")
                .process_group(0)
                .spawn()
                .unwrap();
            let pid = orphan.id() as i32;
            sqlx::query(
                "INSERT INTO offload_tasks (workspace_id, assistant, task, repo, branch, status, runner,
                                            heartbeat_at, harness_pid, harness_pid_started_at)
                 VALUES ($1, 'harness', 'edit', 'widget', 'stack/base', 'running', $5,
                         now() - $2::interval, $3, $4)",
            )
            .bind(self.f.workspace_id)
            .bind(beat_ago)
            .bind(pid)
            .bind(process_start_time(pid).await.unwrap())
            .bind(runner)
            .execute(self.f.api.db())
            .await
            .unwrap();
            orphan
        }

        async fn cancel(&self, id: Uuid) {
            store::cancel(self.f.api.db(), id, Some(self.f.workspace_id))
                .await
                .unwrap();
            self.f.api.state.offload.cancel_local(id);
        }
    }

    fn work(task: &OffloadTask) -> &Value {
        task.work.as_ref().expect("the task's work")
    }

    fn subjects(task: &OffloadTask) -> Vec<&str> {
        work(task)["commits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["subject"].as_str().unwrap())
            .collect()
    }

    #[tokio::test]
    async fn commits_on_a_fresh_branch_in_its_own_worktree_and_lists_the_commits() {
        let h = Harnessed::new(&format!(
            "cat > \"$OUT/prompt.txt\"\necho \"$@\" > \"$OUT/args.txt\"\n{COMMIT}\n{SUCCEED}"
        ))
        .await;

        let done = h.run(None).await;

        assert_eq!(done.status, TaskStatus::Succeeded, "{:?}", done.error);
        assert_eq!(done.result.as_deref(), Some("Made the change."));
        let branch = done.branch.clone().unwrap();
        assert!(branch.starts_with("offload/"), "{branch}");
        assert_eq!(work(&done)["branch"], branch.as_str());
        let worktree = PathBuf::from(work(&done)["worktree"].as_str().unwrap());
        assert_eq!(
            git(&worktree, &["rev-parse", "--abbrev-ref", "HEAD"]),
            branch
        );
        assert_eq!(subjects(&done), ["Harness change"]);
        assert_eq!(work(&done)["pushed"], false);
        // The session's own checkout is untouched.
        assert_ne!(worktree, h.f.worktree);
        assert!(!h.f.worktree.join("harness.txt").exists());

        let prompt = h.out("prompt.txt").unwrap();
        assert!(prompt.contains(&format!("on branch {branch}")), "{prompt}");
        assert!(prompt.contains("--force-with-lease"), "{prompt}");
        assert!(prompt.contains("Fix the typo in base.ts"), "{prompt}");
        assert!(prompt.contains("the review comment"), "{prompt}");
        let args = h.out("args.txt").unwrap();
        assert!(args.contains("bypassPermissions"), "{args}");
        let (_, settings) = args.split_once("--settings ").unwrap();
        let settings: Value = serde_json::from_str(settings).unwrap();
        let deny = settings["permissions"]["deny"].as_array().unwrap();
        assert!(
            deny.contains(&json!("Bash(*gh *pr merge *--admin*)")),
            "{deny:?}"
        );
        assert!(
            deny.contains(&json!("Bash(*gh *api *mergePullRequest*)")),
            "{deny:?}"
        );
        assert!(prompt.contains("past its branch rules"), "{prompt}");
    }

    #[tokio::test]
    async fn lists_only_its_own_commits_after_a_rebase_and_says_they_were_pushed() {
        let h = Harnessed::new(&format!(
            "{COMMIT}\ngit -c user.name=t -c user.email=t@t rebase -q origin/develop\n\
             git push -q --force-with-lease --force-if-includes origin HEAD:stack/top\n{SUCCEED}"
        ))
        .await;
        let remote = h.dir.path().join("remote.git");
        git(
            &h.f.clone,
            &["init", "-q", "--bare", remote.to_str().unwrap()],
        );
        git(
            &h.f.clone,
            &["remote", "set-url", "origin", remote.to_str().unwrap()],
        );

        let done = h.run(Some("stack/top")).await;

        assert_eq!(done.status, TaskStatus::Succeeded, "{:?}", done.error);
        let worktree = PathBuf::from(work(&done)["worktree"].as_str().unwrap());
        assert!(worktree.join("develop.ts").exists(), "the rebase ran");
        assert_eq!(subjects(&done), ["Harness change"]);
        assert_eq!(work(&done)["pushed"], true);
    }

    #[tokio::test]
    async fn reports_the_work_of_a_task_that_failed() {
        let h = Harnessed::new(&format!(
            r#"{COMMIT}
printf '%s\n' '{{"type":"result","subtype":"error_max_turns","is_error":true,"result":"gave up"}}'"#
        ))
        .await;

        let failed = h.run(None).await;

        assert_eq!(failed.status, TaskStatus::Failed);
        assert!(failed.error.as_deref().unwrap().contains("gave up"));
        assert_eq!(subjects(&failed), ["Harness change"]);
    }

    #[tokio::test]
    async fn doesnt_claim_a_running_task_committed_nothing() {
        let h = Harnessed::new("while :; do sleep 0.1; done").await;
        let task = h.queue(None).await;
        h.harness_pid().await;

        let running = h.get(task.id).await;

        assert_eq!(work(&running)["branch"], running.branch.as_deref().unwrap());
        assert_eq!(work(&running).get("commits"), None);
        assert_eq!(work(&running).get("pushed"), None);
        h.f.archive(true).await;
    }

    #[tokio::test]
    async fn cuts_a_new_branch_from_the_base_the_task_names() {
        let h = Harnessed::new(SUCCEED).await;
        let task = h.queue_from(Some("stack/two"), Some("develop")).await;

        let done = h.finished(task.id).await;

        assert_eq!(done.status, TaskStatus::Succeeded, "{:?}", done.error);
        let worktree = PathBuf::from(work(&done)["worktree"].as_str().unwrap());
        assert!(worktree.join("develop.ts").exists());
    }

    #[tokio::test]
    async fn gives_a_saved_harness_its_variables_and_hides_their_credentials() {
        let h = Harnessed::new(
            r#"echo "$ANTHROPIC_BASE_URL" > "$OUT/base_url"
printf '{"type":"result","subtype":"success","is_error":false,"result":"used %s"}\n' "$ANTHROPIC_AUTH_TOKEN""#,
        )
        .await;
        h.save_settings(json!({
            "agentHarnesses": [{
                "id": "gateway", "name": "Gateway", "kind": "claude-code", "command": "claude",
                "env": {
                    "ANTHROPIC_BASE_URL": "http://localhost:4000",
                    "ANTHROPIC_AUTH_TOKEN": "gateway-pass-123",
                },
            }],
            "offload": { "harness": "gateway" },
        }));

        let done = h.run(None).await;

        assert_eq!(
            done.result.as_deref(),
            Some("used [redacted]"),
            "{:?}",
            done.error
        );
        assert_eq!(
            h.out("base_url").as_deref(),
            Some("http://localhost:4000\n")
        );
    }

    #[tokio::test]
    async fn refuses_a_harness_that_is_neither_claude_code_nor_opencode() {
        let h = Harnessed::new(SUCCEED).await;
        h.save_settings(json!({
            "agentHarnesses": [{ "id": "pi", "name": "Pi", "kind": "pi", "command": "pi" }],
            "offload": { "harness": "pi" },
        }));

        let failed = h.run(None).await;

        let error = failed.error.unwrap();
        assert!(error.contains("is neither"), "{error}");
    }

    #[tokio::test]
    async fn runs_an_opencode_harness_whatever_tools_it_uses() {
        let h = Harnessed::new(
            r#"echo "$@" > "$OUT/args.txt"
printf '%s' "$OPENCODE_CONFIG_CONTENT" > "$OUT/config.json"
printf '%s\n' '{"type":"tool_use","part":{"tool":"bash","state":{"status":"completed","input":{"command":"ls"}}}}'
printf '%s\n' '{"type":"text","part":{"text":"Done with OpenCode."}}'
printf '%s\n' '{"type":"step_finish","part":{"reason":"stop"}}'"#,
        )
        .await;
        h.save_settings(json!({
            "agentHarnesses": [
                { "id": "oc", "name": "OpenCode", "kind": "opencode", "command": "opencode" },
            ],
            "offload": { "harness": "oc" },
        }));

        let done = h.run(None).await;

        assert_eq!(
            done.result.as_deref(),
            Some("Done with OpenCode."),
            "{:?}",
            done.error
        );
        let args = h.out("args.txt").unwrap();
        assert!(args.starts_with("run --standalone --auto"), "{args}");
        let config: Value = serde_json::from_str(&h.out("config.json").unwrap()).unwrap();
        let policies = config["policies"].as_array().unwrap();
        assert!(
            policies.contains(&json!({
                "action": "tool.use",
                "resource": "shell:*gh *pr merge *--admin*",
                "effect": "deny",
            })),
            "{policies:?}"
        );
        assert!(
            policies
                .iter()
                .any(|p| p["resource"] == "shell:*gh *api *mergePullRequest*"),
            "{policies:?}"
        );
    }

    #[tokio::test]
    async fn reuses_the_worktree_the_session_added_for_the_branch() {
        let h = Harnessed::new(&format!("{COMMIT}\n{SUCCEED}")).await;
        let added = h.f.add("stack/base", None).await.unwrap();

        let done = h.run(Some("stack/base")).await;

        assert_eq!(work(&done)["worktree"], added.path.as_str());
        assert!(PathBuf::from(&added.path).join("harness.txt").exists());
    }

    #[tokio::test]
    async fn refuses_a_worktree_holding_the_sessions_uncommitted_work() {
        let h = Harnessed::new(&format!("{COMMIT}\n{SUCCEED}")).await;
        let added = h.f.add("stack/base", None).await.unwrap();
        let draft = PathBuf::from(&added.path).join("draft.ts");
        fs::write(&draft, "half done").unwrap();

        let failed = h.run(Some("stack/base")).await;

        assert_eq!(failed.status, TaskStatus::Failed);
        let error = failed.error.unwrap();
        assert!(error.contains("uncommitted changes"), "{error}");
        assert!(!PathBuf::from(&added.path).join("harness.txt").exists());
    }

    #[tokio::test]
    async fn refuses_a_worktree_switched_to_another_branch() {
        let h = Harnessed::new(&format!("{COMMIT}\n{SUCCEED}")).await;
        let added = h.f.add("stack/base", None).await.unwrap();
        git(
            Path::new(&added.path),
            &["checkout", "-q", "-b", "elsewhere"],
        );

        let failed = h.run(Some("stack/base")).await;

        assert_eq!(failed.status, TaskStatus::Failed);
        let error = failed.error.unwrap();
        assert!(error.contains("is on elsewhere, not stack/base"), "{error}");
    }

    #[tokio::test]
    async fn refuses_the_branch_the_session_works_on() {
        let f = with_real_clone().await;
        let err = resolve_target(
            &f.api.state,
            f.workspace_id,
            None,
            Some(&f.branch.to_uppercase()),
        )
        .await
        .unwrap_err();
        assert!(err.contains("the branch the session works on"), "{err}");
    }

    #[tokio::test]
    async fn starts_on_a_branch_only_once_a_cancelled_run_there_is_gone() {
        // The first run ignores SIGTERM, so it lives until the SIGKILL.
        let h = Harnessed::new(&format!(
            r#"if [ -f "$OUT/first" ]; then
  kill -0 "$(cat "$OUT/first")" 2>/dev/null && echo yes > "$OUT/overlap"
  {SUCCEED}
  exit 0
fi
trap '' TERM
echo $$ > "$OUT/first.tmp" && mv "$OUT/first.tmp" "$OUT/first"
while :; do sleep 0.1; done"#
        ))
        .await;
        let first = h.queue(Some("stack/base")).await;
        crate::common::until("the first run to start", || async { h.out("first") }).await;
        h.harness_pid().await;
        h.cancel(first.id).await;

        let second = h.run(Some("stack/base")).await;

        assert_eq!(second.status, TaskStatus::Succeeded, "{:?}", second.error);
        assert_eq!(h.out("overlap"), None);
        assert_eq!(h.get(first.id).await.status, TaskStatus::Cancelled);
    }

    #[tokio::test]
    async fn an_archive_stops_the_workspaces_harness() {
        let h = Harnessed::new("while :; do sleep 0.1; done").await;
        let task = h.queue(None).await;
        let pid = h.harness_pid().await;

        h.f.archive(true).await;

        assert!(!group_alive(pid));
        assert_eq!(h.get(task.id).await.status, TaskStatus::Cancelled);
    }

    /// Its signal once it is killed.
    async fn killed_by(mut orphan: std::process::Child) -> Option<i32> {
        tokio::time::timeout(
            Duration::from_secs(10),
            tokio::task::spawn_blocking(move || orphan.wait().unwrap()),
        )
        .await
        .expect("the orphan to be killed")
        .unwrap()
        .signal()
    }

    #[tokio::test]
    async fn an_archive_kills_a_harness_no_server_is_running() {
        let h = Harnessed::new(SUCCEED)
            .await
            .with_timeout(Duration::from_secs(600));
        let orphan = h.orphan("another-instance", "0 seconds").await;
        // Reaped as it dies, since a zombie still counts as alive.
        let killed = tokio::task::spawn_blocking(move || {
            let mut orphan = orphan;
            orphan.wait().unwrap().signal()
        });

        h.f.archive(true).await;

        assert!(killed.is_finished(), "the archive outran the kill");
        assert_eq!(killed.await.unwrap(), Some(9));
    }

    #[tokio::test]
    async fn kills_only_what_this_instance_left_running_when_it_crashed() {
        let h = Harnessed::new(SUCCEED).await;
        let mut others = h.orphan("another-instance", "1 hour").await;
        let own = h.orphan(&h.f.api.state.instance.name, "1 hour").await;

        pump(&h.f.api.state).await.unwrap();

        assert_eq!(killed_by(own).await, Some(9));
        assert!(others.try_wait().unwrap().is_none());
        others.kill().unwrap();
        others.wait().unwrap();
    }

    #[tokio::test]
    async fn stops_a_harness_it_cant_record() {
        let h = Harnessed::new("while :; do sleep 0.1; done").await;
        sqlx::query("ALTER TABLE offload_tasks ADD CHECK (harness_pid IS NULL)")
            .execute(h.f.api.db())
            .await
            .unwrap();

        let failed = h.run(None).await;

        let error = failed.error.unwrap();
        assert!(error.contains("couldn't be recorded"), "{error}");
    }

    #[tokio::test]
    async fn an_archive_keeps_the_worktrees_when_the_tasks_cant_be_stopped() {
        let h = Harnessed::new(SUCCEED).await;
        let done = h.run(None).await;
        let worktree = PathBuf::from(work(&done)["worktree"].as_str().unwrap());
        sqlx::query("ALTER TABLE offload_tasks RENAME harness_pid TO harness_pid_gone")
            .execute(h.f.api.db())
            .await
            .unwrap();

        h.f.archive(true).await;

        assert!(worktree.exists());
        let status: String =
            sqlx::query_scalar("SELECT status::text FROM workspaces WHERE id = $1")
                .bind(h.f.workspace_id)
                .fetch_one(h.f.api.db())
                .await
                .unwrap();
        assert_eq!(status, "archiving");
    }

    #[tokio::test]
    async fn leaves_its_own_harness_running_after_the_mac_slept() {
        let h = Harnessed::new("while :; do sleep 0.1; done").await;
        let task = h.queue(None).await;
        let pid = h.harness_pid().await;
        // What the row looks like on waking, before the next beat.
        sqlx::query("UPDATE offload_tasks SET heartbeat_at = now() - interval '1 hour'")
            .execute(h.f.api.db())
            .await
            .unwrap();

        pump(&h.f.api.state).await.unwrap();

        assert!(group_alive(pid));
        assert_eq!(h.harness_pid().await, pid);
        assert_eq!(h.get(task.id).await.status, TaskStatus::Running);
        h.f.archive(true).await;
    }
}
