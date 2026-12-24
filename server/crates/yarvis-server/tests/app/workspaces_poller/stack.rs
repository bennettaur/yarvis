//! Stack cases ("workspace stack" and "stack in another worktree"), as service
//! calls with fake runners.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::json;
use uuid::Uuid;
use yarvis_forge::types::pr::MergeMethod;
use yarvis_git::runner::stdout;
use yarvis_git::{FakeGitRunner, GitRunOptions, GitRunResult};
use yarvis_server::features::workspaces::service::WorkspaceError;
use yarvis_server::features::workspaces::stack::{
    StackMerge, merge_workspace_repo_stack_with, workspace_repo_stack_with,
};

use crate::common::features::Api;

struct Provisioned {
    _dir: tempfile::TempDir,
    api: Api,
    workspace_id: Uuid,
    wr_id: Uuid,
    root: PathBuf,
    worktree: PathBuf,
    clone: PathBuf,
}

/// A workspace with one ready repo on `clone_url` whose worktree folder exists.
/// The clone has no `.git` unless a test makes one, so the integrity check has
/// nothing to read.
async fn provisioned(clone_url: &str) -> Provisioned {
    let api = Api::new().await;
    let dir = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(dir.path()).unwrap();
    let root = base.join("ws");
    let worktree = root.join("widget");
    let clone = base.join(".repos/widget");
    fs::create_dir_all(&worktree).unwrap();
    let workspace_id = insert_workspace(&api, &root, "ws").await;
    let wr_id = insert_repo(&api, workspace_id, clone_url, &clone, &worktree).await;
    Provisioned {
        _dir: dir,
        api,
        workspace_id,
        wr_id,
        root,
        worktree,
        clone,
    }
}

async fn insert_workspace(api: &Api, root: &Path, slug: &str) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO workspaces (id, name, slug, status, root_path)
         VALUES ($1, $2, $2, 'active', $3)",
    )
    .bind(id)
    .bind(slug)
    .bind(root.to_str().unwrap())
    .execute(api.db())
    .await
    .unwrap();
    id
}

async fn insert_repo(
    api: &Api,
    workspace_id: Uuid,
    clone_url: &str,
    clone: &Path,
    worktree: &Path,
) -> Uuid {
    let repo_id = Uuid::new_v4();
    let wr_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO repos (id, name, owner, repo, clone_url, primary_clone_path)
         VALUES ($1, $1::text, 'acme', 'widget', $2, $3)",
    )
    .bind(repo_id)
    .bind(clone_url)
    .bind(clone.to_str().unwrap())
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
    wr_id
}

/// A git whose `worktree list` reports `paths` and answers everything else
/// with nothing.
fn listing(paths: &[(&Path, &str)]) -> FakeGitRunner {
    let out: String = paths
        .iter()
        .map(|(path, branch)| {
            format!(
                "worktree {}\0HEAD abc\0branch refs/heads/{branch}\0\0",
                path.display()
            )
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

fn view() -> String {
    json!({
        "trunk": "main",
        "currentBranch": "api",
        "branches": [
            { "name": "auth", "pr": { "number": 1, "state": "OPEN" } },
            { "name": "api", "isCurrent": true, "pr": { "number": 2, "state": "OPEN" } },
        ],
    })
    .to_string()
}

/// The head commit `gh pr view` reports for PR `number`.
fn seen_head(number: i64) -> String {
    format!("{number:040}")
}

/// A `gh` that answers `stack view` with [`view`], `pr view` with
/// [`seen_head`] and `stack merge` with
/// "merged", recording each call and where it ran.
struct RecordingGh {
    runner: FakeGitRunner,
    ran_in: std::sync::Arc<Mutex<Vec<PathBuf>>>,
}

fn recording_gh() -> RecordingGh {
    let ran_in = std::sync::Arc::new(Mutex::new(Vec::new()));
    let seen = ran_in.clone();
    let body = view();
    let runner = FakeGitRunner::with_options(move |args, opts: &GitRunOptions| {
        if let Some(cwd) = &opts.cwd {
            seen.lock().unwrap().push(cwd.clone());
        }
        if args.first().map(String::as_str) == Some("pr")
            && args.get(1).map(String::as_str) == Some("view")
        {
            stdout(&format!("{}\n", seen_head(args[2].parse().unwrap())))
        } else if args.get(1).map(String::as_str) == Some("merge") {
            stdout("merged")
        } else {
            stdout(&body)
        }
    });
    RecordingGh { runner, ran_in }
}

fn subcommands(gh: &FakeGitRunner) -> Vec<String> {
    gh.calls().iter().map(|c| c[1].clone()).collect()
}

fn message(e: WorkspaceError) -> String {
    e.to_string()
}

async fn merge(
    p: &Provisioned,
    up_to: i64,
    expected: &[i64],
    method: Option<MergeMethod>,
    worktree: Option<&Path>,
    gh: &FakeGitRunner,
    git: &FakeGitRunner,
) -> Result<serde_json::Value, String> {
    let heads: HashMap<i64, String> = expected.iter().map(|n| (*n, seen_head(*n))).collect();
    merge_with_heads(p, up_to, expected, &heads, (method, worktree), gh, git).await
}

async fn merge_with_heads(
    p: &Provisioned,
    up_to: i64,
    expected: &[i64],
    expected_heads: &HashMap<i64, String>,
    (method, worktree): (Option<MergeMethod>, Option<&Path>),
    gh: &FakeGitRunner,
    git: &FakeGitRunner,
) -> Result<serde_json::Value, String> {
    merge_workspace_repo_stack_with(
        &p.api.state,
        p.workspace_id,
        p.wr_id,
        StackMerge {
            up_to,
            expected,
            expected_heads,
            method,
            worktree,
            may_approve: true,
        },
        gh,
        git,
    )
    .await
    .map(|r| serde_json::to_value(r).unwrap())
    .map_err(message)
}

const GITHUB: &str = "git@github.com:acme/widget.git";

// describe("workspace stack")

#[tokio::test]
async fn reads_the_stack_for_a_workspace_repo() {
    let p = provisioned(GITHUB).await;
    let gh = recording_gh().runner;

    let result = workspace_repo_stack_with(
        &p.api.state,
        p.workspace_id,
        p.wr_id,
        None,
        &gh,
        &FakeGitRunner::ok(),
    )
    .await
    .unwrap();

    assert_eq!(gh.calls()[0], ["stack", "view", "--json"]);
    let stack = result.stack.unwrap();
    let numbers: Vec<i64> = stack.entries.iter().map(|e| e.number).collect();
    assert_eq!(numbers, [1, 2]);
    // No token is configured, so nothing was asked of GitHub and the layers
    // carry only what the CLI knows.
    assert!(!stack.entries.iter().all(|e| e.status_known));
}

#[tokio::test]
async fn refuses_a_pull_request_that_is_not_a_layer_of_the_stack() {
    let p = provisioned(GITHUB).await;
    let gh = recording_gh().runner;

    let err = merge(&p, 99, &[99], None, None, &gh, &FakeGitRunner::ok())
        .await
        .unwrap_err();
    assert!(err.contains("#99 is not part of this stack"), "{err}");
    // The safety property: it never reached the merge.
    assert!(!subcommands(&gh).contains(&"merge".to_string()));
}

// `gh stack merge` widens downward, so confirming "2 PRs" and merging five is
// the failure that matters. An agent restacking in this same worktree between
// the click and the call is ordinary use, not an exotic race.
#[tokio::test]
async fn refuses_when_the_stack_no_longer_matches_what_the_user_confirmed() {
    let p = provisioned(GITHUB).await;
    let gh = recording_gh().runner;

    let err = merge(&p, 2, &[2], None, None, &gh, &FakeGitRunner::ok())
        .await
        .unwrap_err();
    assert!(err.contains("the stack changed since you looked"), "{err}");
    assert!(!subcommands(&gh).contains(&"merge".to_string()));
}

#[tokio::test]
async fn merges_once_the_plan_matches_what_was_confirmed() {
    let p = provisioned(GITHUB).await;
    let gh = recording_gh().runner;

    let result = merge(
        &p,
        2,
        &[1, 2],
        Some(MergeMethod::Squash),
        None,
        &gh,
        &FakeGitRunner::ok(),
    )
    .await
    .unwrap();

    assert_eq!(result["merged"], true);
    assert_eq!(
        gh.calls().last().unwrap(),
        &["stack", "merge", "2", "--yes", "--squash"]
    );
}

// The plan pins which PRs merge; the heads pin what is in them. A push to a
// layer between the click and the call must not merge unseen commits.
#[tokio::test]
async fn refuses_when_a_layer_has_commits_the_user_didnt_see() {
    let p = provisioned(GITHUB).await;
    let gh = recording_gh().runner;
    let mut heads: HashMap<i64, String> = [1, 2].map(|n| (n, seen_head(n))).into();
    heads.insert(1, "f".repeat(40));
    let err = merge_with_heads(
        &p,
        2,
        &[1, 2],
        &heads,
        (None, None),
        &gh,
        &FakeGitRunner::ok(),
    )
    .await
    .unwrap_err();
    assert!(err.contains("#1 has new commits since you looked"), "{err}");
    assert!(!subcommands(&gh).contains(&"merge".to_string()));

    heads.remove(&1);
    let err = merge_with_heads(
        &p,
        2,
        &[1, 2],
        &heads,
        (None, None),
        &gh,
        &FakeGitRunner::ok(),
    )
    .await
    .unwrap_err();
    assert!(err.contains("#1's head commit wasn't sent"), "{err}");
    assert!(!subcommands(&gh).contains(&"merge".to_string()));
}

#[tokio::test]
async fn refuses_to_merge_a_stack_gh_could_not_read() {
    let p = provisioned(GITHUB).await;
    let gh = FakeGitRunner::new(|_| GitRunResult {
        stdout: String::new(),
        stderr: "no stack here".into(),
        exit_code: 1,
    });

    let err = merge(&p, 2, &[1, 2], None, None, &gh, &FakeGitRunner::ok())
        .await
        .unwrap_err();
    assert!(err.contains("gh stack is not available here"), "{err}");
}

// A repo can only be merged through the workspace that holds its worktree.
#[tokio::test]
async fn refuses_a_repo_addressed_through_the_wrong_workspace() {
    let p = provisioned(GITHUB).await;
    let other = insert_workspace(&p.api, &p.root.join("../other"), "other").await;
    let gh = recording_gh().runner;

    let err = workspace_repo_stack_with(
        &p.api.state,
        other,
        p.wr_id,
        None,
        &gh,
        &FakeGitRunner::ok(),
    )
    .await
    .unwrap_err();
    assert!(
        message(err).contains("workspace repo not found"),
        "wrong error"
    );
}

#[tokio::test]
async fn refuses_a_repo_that_isnt_on_github() {
    let p = provisioned("https://acme@dev.azure.com/acme/Shop/_git/widget").await;
    let gh = recording_gh().runner;

    let err = workspace_repo_stack_with(
        &p.api.state,
        p.workspace_id,
        p.wr_id,
        None,
        &gh,
        &FakeGitRunner::ok(),
    )
    .await
    .unwrap_err();
    assert!(
        message(err).contains("stacked pull requests are a GitHub feature"),
        "wrong error"
    );
    assert!(gh.calls().is_empty());
}

// `gh stack merge` runs git in the worktree, so the clone's git data is
// checked right before, and anything found stops the merge.
#[tokio::test]
async fn refuses_to_merge_when_the_clones_git_data_was_tampered_with() {
    let p = provisioned(GITHUB).await;
    fs::create_dir_all(p.clone.join(".git")).unwrap();
    fs::write(p.clone.join(".git/commondir"), "/elsewhere\n").unwrap();
    let gh = recording_gh().runner;

    let err = merge(&p, 2, &[1, 2], None, None, &gh, &FakeGitRunner::ok())
        .await
        .unwrap_err();
    assert!(
        err.contains("the clone's git data has been changed"),
        "{err}"
    );
    assert!(err.contains("commondir"), "{err}");
    assert!(!subcommands(&gh).contains(&"merge".to_string()));
}

// describe("stack in another worktree")

// `gh stack` acts on whatever branch its cwd has checked out, so reading or
// merging in the wrong worktree reads or merges a different stack, and the
// plan check would not notice, because it is read in the same wrong place.
#[tokio::test]
async fn reads_and_merges_in_the_picked_worktree() {
    let p = provisioned(GITHUB).await;
    let sibling = p.root.join("widget-api");
    fs::create_dir_all(&sibling).unwrap();
    let git = listing(&[(&p.worktree, "yarvis/ws"), (&sibling, "stack/api")]);
    let gh = recording_gh();

    let read = workspace_repo_stack_with(
        &p.api.state,
        p.workspace_id,
        p.wr_id,
        Some(&sibling),
        &gh.runner,
        &git,
    )
    .await
    .unwrap();
    let numbers: Vec<i64> = read
        .stack
        .unwrap()
        .entries
        .iter()
        .map(|e| e.number)
        .collect();
    assert_eq!(numbers, [1, 2]);
    merge(&p, 2, &[1, 2], None, Some(&sibling), &gh.runner, &git)
        .await
        .unwrap();

    let ran_in = gh.ran_in.lock().unwrap().clone();
    assert!(!ran_in.is_empty());
    let sibling = fs::canonicalize(&sibling).unwrap();
    assert!(ran_in.iter().all(|cwd| cwd == &sibling), "{ran_in:?}");
}

#[tokio::test]
async fn refuses_to_merge_through_a_worktree_git_doesnt_list() {
    let p = provisioned(GITHUB).await;
    let stray = p.root.join("not-a-worktree");
    fs::create_dir_all(&stray).unwrap();
    let gh = recording_gh().runner;
    let git = listing(&[(&p.worktree, "yarvis/ws")]);

    let err = merge(&p, 2, &[1, 2], None, Some(&stray), &gh, &git)
        .await
        .unwrap_err();
    assert!(
        err.contains("worktree not found in this workspace"),
        "{err}"
    );
    assert!(gh.calls().is_empty());
}

/// Marks PR 1 of acme/widget as one a factory run on the app identity has
/// open, published and approved at the head the user saw.
async fn factory_layer(p: &Provisioned) {
    sqlx::query(
        "WITH run AS (
            INSERT INTO factory_runs
                (repo_id, source_kind, source_number, source_title, source_body, source_url,
                 position, status)
            SELECT repo_id, 'github_issue', 7, 'Ticket', 'Do it.',
                'https://github.com/acme/widget/issues/7', 1, 'pr_open'
            FROM workspace_repos WHERE id = $1
            RETURNING id, repo_id)
         INSERT INTO factory_tickets
            (run_id, repo_id, status, pr_number, github_identity, published_head_sha,
             approval_sha)
         SELECT id, repo_id, 'pr_open', 1, 'app', $2, $2 FROM run",
    )
    .bind(p.wr_id)
    .bind(seen_head(1))
    .execute(p.api.db())
    .await
    .unwrap();
}

async fn merge_as(
    p: &Provisioned,
    expected_heads: &HashMap<i64, String>,
    may_approve: bool,
    gh: &FakeGitRunner,
) -> Result<serde_json::Value, WorkspaceError> {
    merge_workspace_repo_stack_with(
        &p.api.state,
        p.workspace_id,
        p.wr_id,
        StackMerge {
            up_to: 2,
            expected: &[1, 2],
            expected_heads,
            method: None,
            worktree: None,
            may_approve,
        },
        gh,
        &FakeGitRunner::ok(),
    )
    .await
    .map(|r| serde_json::to_value(r).unwrap())
}

// A stack merge lands every layer below the one clicked, so a factory PR in
// it is held to what merging that PR alone needs.
#[tokio::test]
async fn a_stack_with_a_factory_layer_needs_the_approve_scope() {
    let p = provisioned(GITHUB).await;
    factory_layer(&p).await;
    let heads: HashMap<i64, String> = [1, 2].map(|n| (n, seen_head(n))).into();
    let gh = recording_gh().runner;

    let err = merge_as(&p, &heads, false, &gh).await.unwrap_err();
    assert_eq!(err.status(), axum::http::StatusCode::FORBIDDEN);
    assert!(err.to_string().contains("#1 is a factory PR"), "{err}");
    assert!(!subcommands(&gh).contains(&"merge".to_string()));

    let result = merge_as(&p, &heads, true, &gh).await.unwrap();
    assert_eq!(result["merged"], true);
}

#[tokio::test]
async fn a_stack_with_a_factory_layer_the_user_didnt_approve_is_refused() {
    let p = provisioned(GITHUB).await;
    factory_layer(&p).await;
    sqlx::query("UPDATE factory_tickets SET approval_sha = NULL")
        .execute(p.api.db())
        .await
        .unwrap();
    let heads: HashMap<i64, String> = [1, 2].map(|n| (n, seen_head(n))).into();
    let gh = recording_gh().runner;

    let err = merge_as(&p, &heads, true, &gh).await.unwrap_err();
    assert_eq!(err.status(), axum::http::StatusCode::BAD_REQUEST);
    assert!(err.to_string().starts_with("#1: "), "{err}");
    assert!(!subcommands(&gh).contains(&"merge".to_string()));
}
