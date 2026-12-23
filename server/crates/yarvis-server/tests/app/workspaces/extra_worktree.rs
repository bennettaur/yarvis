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
