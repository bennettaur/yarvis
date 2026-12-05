//! `resolve_worktree` and the worktree listing. Ported from the worktree
//! cases of `sidecar/src/workspaces/routes.test.ts` (as service calls; the
//! routes are 1A's) and `extraWorktrees` in `git.test.ts`.

use std::fs;
use std::path::{Path, PathBuf};

use uuid::Uuid;
use yarvis_git::runner::{exit, stdout};
use yarvis_git::{FakeGitRunner, GitRunResult};
use yarvis_server::features::workspaces::worktrees::*;

use super::git_fixture::{git, runner};
use crate::common::features::Api;

struct Provisioned {
    _dir: tempfile::TempDir,
    api: Api,
    workspace_id: Uuid,
    wr_id: Uuid,
    root: PathBuf,
    worktree: PathBuf,
    branch: String,
}

/// A workspace with one ready repo whose worktree folder exists.
async fn provisioned() -> Provisioned {
    let api = Api::new().await;
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap().join("ws");
    let worktree = root.join("widget");
    fs::create_dir_all(&worktree).unwrap();
    let workspace_id = Uuid::new_v4();
    let repo_id = Uuid::new_v4();
    let wr_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO workspaces (id, name, slug, status, root_path)
         VALUES ($1, 'ws', 'ws', 'active', $2)",
    )
    .bind(workspace_id)
    .bind(root.to_str().unwrap())
    .execute(api.db())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO repos (id, name, owner, repo, clone_url, primary_clone_path)
         VALUES ($1, 'widget', 'acme', 'widget', 'https://github.com/acme/widget.git', $2)",
    )
    .bind(repo_id)
    .bind(root.join("../.repos/widget").to_str().unwrap())
    .execute(api.db())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO workspace_repos (id, workspace_id, repo_id, status, branch, base_branch, worktree_path)
         VALUES ($1, $2, $3, 'ready', 'yarvis/ws', 'main', $4)",
    )
    .bind(wr_id)
    .bind(workspace_id)
    .bind(repo_id)
    .bind(worktree.to_str().unwrap())
    .execute(api.db())
    .await
    .unwrap();
    Provisioned {
        _dir: dir,
        api,
        workspace_id,
        wr_id,
        root,
        worktree,
        branch: "yarvis/ws".into(),
    }
}

/// A runner whose `worktree list` reports `paths`.
fn listing(paths: &[(&Path, Option<&str>)]) -> FakeGitRunner {
    let out: String = paths
        .iter()
        .map(|(path, branch)| {
            let branch =
                branch.map_or("detached".to_string(), |b| format!("branch refs/heads/{b}"));
            format!("worktree {}\0HEAD abc\0{branch}\0\0", path.display())
        })
        .collect();
    FakeGitRunner::new(move |args| {
        if args.first().map(String::as_str) == Some("worktree")
            && args.get(1).map(String::as_str) == Some("list")
        {
            stdout(&out)
        } else {
            GitRunResult::default()
        }
    })
}

#[tokio::test]
async fn lists_worktrees_inside_the_workspace_folder_and_nothing_outside_it() {
    let p = provisioned().await;
    let sibling = p.root.join("widget-api");
    fs::create_dir_all(&sibling).unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let other_ws = PathBuf::from(format!("{}-2/widget", p.root.display()));
    let runner = listing(&[
        (&p.worktree, Some(&p.branch)),
        (&sibling, Some("stack/api")),
        // Another workspace whose folder name starts with this one's.
        (&other_ws, Some("other")),
        (elsewhere.path(), Some("unrelated")),
        // Registered, but its folder was deleted out of band.
        (&p.root.join("widget-gone"), Some("stack/gone")),
    ]);

    let listed = list_workspace_worktrees(p.api.db(), p.workspace_id, &runner)
        .await
        .unwrap();

    assert_eq!(
        listed[0].worktrees,
        vec![
            WorkspaceWorktree {
                path: p.worktree.clone(),
                branch: Some(p.branch.clone()),
                primary: true
            },
            // The path the containment check ran on, with symlinks resolved.
            WorkspaceWorktree {
                path: fs::canonicalize(&sibling).unwrap(),
                branch: Some("stack/api".into()),
                primary: false
            },
        ]
    );
}

#[tokio::test]
async fn resolves_a_worktree_git_reports_and_refuses_a_folder_it_doesnt() {
    let p = provisioned().await;
    let sibling = p.root.join("widget-api");
    let stray = p.root.join("not-a-worktree");
    fs::create_dir_all(&sibling).unwrap();
    fs::create_dir_all(&stray).unwrap();
    let runner = listing(&[
        (&p.worktree, Some(&p.branch)),
        (&sibling, Some("stack/api")),
    ]);

    let resolved = resolve_worktree(p.api.db(), p.wr_id, Some(&sibling), &runner)
        .await
        .unwrap();
    assert_eq!(resolved.path, fs::canonicalize(&sibling).unwrap());
    assert_eq!(resolved.branch.as_deref(), Some("stack/api"));
    assert!(!resolved.primary);

    let err = resolve_worktree(p.api.db(), p.wr_id, Some(&stray), &runner)
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), "worktree not found in this workspace");
}

#[tokio::test]
async fn still_answers_with_the_primary_worktree_when_the_clone_cant_be_listed() {
    let p = provisioned().await;
    let broken = FakeGitRunner::new(|_| exit(128, "not a repo"));

    let resolved = resolve_worktree(p.api.db(), p.wr_id, None, &broken)
        .await
        .unwrap();
    assert_eq!(resolved.path, p.worktree);
    assert!(resolved.primary);
    let err = resolve_worktree(p.api.db(), p.wr_id, Some(&p.worktree), &broken)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("not a repo"), "{err}");
}

#[tokio::test]
async fn refuses_to_read_a_worktree_while_its_archive_is_still_running() {
    let p = provisioned().await;
    sqlx::query("UPDATE workspaces SET status = 'archiving', error = NULL WHERE id = $1")
        .bind(p.workspace_id)
        .execute(p.api.db())
        .await
        .unwrap();

    let err = resolve_worktree(p.api.db(), p.wr_id, None, &FakeGitRunner::ok())
        .await
        .unwrap_err();
    assert!(matches!(err, ResolveWorktreeError::BeingArchived));
    let api_error: yarvis_server::error::ApiError = err.into();
    assert_eq!(api_error.status, axum::http::StatusCode::CONFLICT);
}

#[tokio::test]
async fn still_reads_a_worktree_an_archive_stopped_on() {
    let p = provisioned().await;
    sqlx::query(
        "UPDATE workspaces SET status = 'archiving',
         error = 'one or more worktrees could not be removed' WHERE id = $1",
    )
    .bind(p.workspace_id)
    .execute(p.api.db())
    .await
    .unwrap();

    let resolved = resolve_worktree(p.api.db(), p.wr_id, None, &FakeGitRunner::ok())
        .await
        .unwrap();
    assert_eq!(resolved.path, p.worktree);
    assert!(resolved.primary);
}

#[tokio::test]
async fn doesnt_resolve_a_repo_of_an_archived_workspace() {
    // Not in the sidecar's suite: an archived workspace's folder name can be
    // reused, so its stale repo id must not reach the new one's worktrees.
    let p = provisioned().await;
    sqlx::query("UPDATE workspaces SET status = 'archived' WHERE id = $1")
        .bind(p.workspace_id)
        .execute(p.api.db())
        .await
        .unwrap();
    let err = resolve_worktree(p.api.db(), p.wr_id, None, &FakeGitRunner::ok())
        .await
        .unwrap_err();
    assert!(matches!(err, ResolveWorktreeError::RepoNotFound));
}

#[tokio::test]
async fn refuses_a_worktree_inside_a_git_directory() {
    let p = provisioned().await;
    let git_dir = p.root.join("nested/.git");
    fs::create_dir_all(&git_dir).unwrap();
    let runner = listing(&[(&p.worktree, Some(&p.branch)), (&git_dir, Some("forged"))]);

    let listed = list_workspace_worktrees(p.api.db(), p.workspace_id, &runner)
        .await
        .unwrap();
    let branches: Vec<_> = listed[0]
        .worktrees
        .iter()
        .map(|w| w.branch.clone())
        .collect();
    assert_eq!(branches, vec![Some(p.branch.clone())]);
    let err = resolve_worktree(p.api.db(), p.wr_id, Some(&git_dir), &runner)
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), "worktree not found in this workspace");
}

// ---- extraWorktrees (git.test.ts, "archive cleanup helpers") ----

#[tokio::test]
async fn finds_the_other_worktrees_inside_the_workspace_folder_and_none_outside_it() {
    let dir = tempfile::tempdir().unwrap();
    let parent = fs::canonicalize(dir.path()).unwrap();
    let clone = parent.join("clone");
    fs::create_dir(&clone).unwrap();
    git(&clone, &["init", "-q", "-b", "main"]);
    fs::write(clone.join("a.txt"), "a").unwrap();
    git(&clone, &["add", "-A"]);
    git(&clone, &["commit", "-qm", "init"]);
    git(&clone, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    let workspace_root = parent.join("ws");
    let own = workspace_root.join("service-a");
    let add = |branch: &str, path: &Path| {
        git(
            &clone,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                branch,
                path.to_str().unwrap(),
            ],
        );
    };
    add("task", &own);
    add("layer-2", &workspace_root.join("service-a-layer-2"));
    add("nested", &workspace_root.join("worktrees/nested"));
    add("elsewhere", &parent.join("elsewhere"));

    let found = extra_worktrees(&runner(), &clone, &workspace_root, &own)
        .await
        .unwrap();
    let mut names: Vec<String> = found
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, vec!["nested", "service-a-layer-2"]);
}
