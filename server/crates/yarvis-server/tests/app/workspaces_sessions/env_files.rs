//! Filling a repo's env template into a worktree, with real git and a fake
//! `op` program. Nothing here may run the real one.

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::http::StatusCode;
use chrono::Utc;
use serde_json::{Value, json};
use uuid::Uuid;
use yarvis_server::features::jobs::registry::find_job;
use yarvis_server::features::jobs::scheduler::{JobTrigger, run_job};
use yarvis_server::features::workspaces::State;
use yarvis_server::features::workspaces::service::{self, ArchiveWorkspaceInput};
use yarvis_server::secret_store::onepassword::read_references;

use super::git_fixture::{WorkspaceRepo, git, runner, workspace_repo};
use super::review_comments::Ctx;

/// Fills references the way `op inject` does and counts its calls. While a
/// file named `fail` sits beside it, it fails with that file's text.
const FAKE_OP: &str = r#"#!/bin/sh
here=$(dirname "$0")
[ "$1" = inject ] && [ $# = 1 ] || { echo "unexpected arguments" >&2; exit 2; }
echo call >> "$here/calls"
template=$(cat)
if [ -f "$here/fail" ]; then cat "$here/fail" >&2; exit 1; fi
printf '%s\n' "$template" | sed \
  -e 's/{{ op:\/\/Dev\/api\/key }}/hunter2/g' \
  -e 's/{{ op:\/\/Dev\/db\/url }}/it is $HOME # "x"/g' \
  -e 's/{{ op:\/\/Dev\/pem\/key }}/BEGIN\
END/g'
"#;

const TEMPLATE: &str = "# app\nAPI_KEY=op://Dev/api/key\nDB=\"{{ op://Dev/db/url }}\"\n";

fn fake_op(dir: &Path) -> PathBuf {
    let path = dir.join("op");
    fs::write(&path, FAKE_OP).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

struct Fixture {
    c: Ctx,
    repo: WorkspaceRepo,
    op: tempfile::TempDir,
    ws: Uuid,
    wr: Uuid,
}

impl Fixture {
    /// An active workspace on a real worktree that ignores `.env*`, whose
    /// repo has [`TEMPLATE`].
    async fn new() -> Self {
        let mut c = Ctx::new().await;
        let (ws, wr) = c.workspace_with_repo("widget").await;
        let repo = workspace_repo();
        fs::write(repo.worktree.join(".gitignore"), ".env*\n").unwrap();
        git(&repo.worktree, &["add", ".gitignore"]);
        git(&repo.worktree, &["commit", "-qm", "ignore"]);
        let db = c.api.db();
        for (sql, id, path) in [
            (
                "UPDATE workspace_repos SET worktree_path = $2, branch = 'yarvis/fix' WHERE id = $1",
                wr,
                &repo.worktree,
            ),
            (
                "UPDATE workspaces SET root_path = $2 WHERE id = $1",
                ws,
                &repo.root.join("ws"),
            ),
            (
                "UPDATE repos SET primary_clone_path = $2
                 WHERE id = (SELECT repo_id FROM workspace_repos WHERE id = $1)",
                wr,
                &repo.clone,
            ),
        ] {
            sqlx::query(sql)
                .bind(id)
                .bind(path.to_str().unwrap())
                .execute(db)
                .await
                .unwrap();
        }
        let op = tempfile::tempdir().unwrap();
        c.api.state.workspaces = State::with_root(&repo.root)
            .with_git(Arc::new(runner()))
            .with_op_bin(fake_op(op.path()));
        let f = Self {
            c,
            repo,
            op,
            ws,
            wr,
        };
        let (status, body) = f.save(json!({ "envTemplate": TEMPLATE })).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        f
    }

    /// Edits the workspace's repo.
    async fn save(&self, patch: Value) -> (StatusCode, Value) {
        let detail = self.detail().await;
        let id = detail.repos[0].repo_id;
        self.c
            .api
            .call("PATCH", &format!("/api/repos/{id}"), Some(patch))
            .await
    }

    async fn detail(&self) -> service::WorkspaceDetail {
        service::get_workspace(self.c.api.db(), self.ws)
            .await
            .unwrap()
            .unwrap()
    }

    async fn env(&self, method: &str) -> (StatusCode, Value) {
        let path = format!("/api/workspaces/{}/repos/{}/env", self.ws, self.wr);
        self.c.api.call(method, &path, None).await
    }

    fn file(&self, path: &str) -> PathBuf {
        self.repo.worktree.join(path)
    }

    fn op_calls(&self) -> usize {
        fs::read_to_string(self.op.path().join("calls")).map_or(0, |c| c.lines().count())
    }
}

#[tokio::test]
async fn fills_the_template_into_a_private_ignored_file() {
    let f = Fixture::new().await;
    let (status, body) = f.env("POST").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["path"], ".env");
    assert!(body["expiresAt"].is_null());
    assert!(!body.to_string().contains("hunter2"));

    let text = fs::read_to_string(f.file(".env")).unwrap();
    assert!(
        text.ends_with("# app\nAPI_KEY=hunter2\nDB='it is $HOME # \"x\"'\n"),
        "{text}"
    );
    let mode = fs::metadata(f.file(".env")).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    assert_eq!(git(&f.repo.worktree, &["status", "--porcelain"]), "");
    assert_eq!(f.op_calls(), 1);

    let (_, detail) = f.c.api.get(&format!("/api/workspaces/{}", f.ws)).await;
    assert_eq!(detail["repos"][0]["envFile"]["path"], ".env");
    assert!(!detail.to_string().contains("hunter2"));
    let rows: Vec<String> = sqlx::query_scalar("SELECT f::text FROM workspace_env_files f")
        .fetch_all(f.c.api.db())
        .await
        .unwrap();
    assert!(!rows[0].contains("hunter2"));
}

#[tokio::test]
async fn never_shows_a_filled_file_in_the_editor_or_a_diff() {
    let f = Fixture::new().await;
    f.env("POST").await;
    // Without its ignore rule the file turns up in the changes.
    fs::remove_file(f.file(".gitignore")).unwrap();
    for view in ["file", "diff"] {
        let path = format!("/api/workspaces/{}/repos/{}/{view}?path=.env", f.ws, f.wr);
        let (status, body) = f.c.api.get(&path).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{view}: {body}");
        assert!(body["error"].as_str().unwrap().contains("1Password"));
    }
}

#[tokio::test]
async fn refills_its_own_file_and_removes_it_on_request() {
    let f = Fixture::new().await;
    f.env("POST").await;
    f.save(json!({ "envTemplate": "NEW=op://Dev/api/key", "envPath": ".env.local" }))
        .await;
    let (status, body) = f.env("POST").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!f.file(".env").exists(), "the file at the old path goes");
    assert!(
        fs::read_to_string(f.file(".env.local"))
            .unwrap()
            .ends_with("NEW=hunter2\n")
    );

    let (status, body) = f.env("POST").await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, _) = f.env("DELETE").await;
    assert_eq!(status, StatusCode::OK);
    assert!(!f.file(".env.local").exists());
    assert!(f.detail().await.repos[0].env_file.is_none());
}

#[tokio::test]
async fn never_overwrites_or_removes_a_file_it_did_not_write() {
    let f = Fixture::new().await;
    fs::write(f.file(".env"), "MINE=1\n").unwrap();
    let (status, body) = f.env("POST").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body["error"].as_str().unwrap().contains("already exists"),
        "{body}"
    );
    assert_eq!(f.op_calls(), 0, "refused before 1Password was asked");

    // The same once the user replaced a file Yarvis did write.
    fs::remove_file(f.file(".env")).unwrap();
    assert_eq!(f.env("POST").await.0, StatusCode::OK);
    fs::write(f.file(".env"), "MINE=2\n").unwrap();
    assert_eq!(f.env("POST").await.0, StatusCode::BAD_REQUEST);
    assert_eq!(f.env("DELETE").await.0, StatusCode::OK);
    assert_eq!(fs::read_to_string(f.file(".env")).unwrap(), "MINE=2\n");
}

#[tokio::test]
async fn refuses_a_path_that_git_would_commit_or_that_leaves_the_worktree() {
    let f = Fixture::new().await;
    f.save(json!({ "envPath": "secrets.txt" })).await;
    let (status, body) = f.env("POST").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().unwrap().contains(".gitignore"));

    // Ignored by name, but already tracked.
    fs::write(f.file(".env.shared"), "x\n").unwrap();
    git(&f.repo.worktree, &["add", "-f", ".env.shared"]);
    fs::remove_file(f.file(".env.shared")).unwrap();
    f.save(json!({ "envPath": ".env.shared" })).await;
    assert_eq!(f.env("POST").await.0, StatusCode::BAD_REQUEST);

    let outside = tempfile::tempdir().unwrap();
    symlink(outside.path(), f.file("linked")).unwrap();
    f.save(json!({ "envPath": "linked/.env" })).await;
    assert_eq!(f.env("POST").await.0, StatusCode::BAD_REQUEST);
    assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);

    symlink(outside.path().join("target"), f.file(".env.link")).unwrap();
    f.save(json!({ "envPath": ".env.link" })).await;
    assert_eq!(f.env("POST").await.0, StatusCode::BAD_REQUEST);
    assert!(!outside.path().join("target").exists());
    assert_eq!(f.op_calls(), 0);
}

#[tokio::test]
async fn a_failed_read_keeps_the_file_already_there() {
    let f = Fixture::new().await;
    f.env("POST").await;
    let before = fs::read_to_string(f.file(".env")).unwrap();
    fs::write(f.op.path().join("fail"), "[ERROR] \"api\" isn't an item").unwrap();
    let (status, body) = f.env("POST").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body["error"].as_str().unwrap().contains("isn't an item"),
        "{body}"
    );
    assert_eq!(fs::read_to_string(f.file(".env")).unwrap(), before);
}

#[tokio::test]
async fn removes_a_file_once_its_time_limit_passes() {
    let f = Fixture::new().await;
    f.save(json!({ "envTtlMinutes": 30 })).await;
    let (_, body) = f.env("POST").await;
    assert!(body["expiresAt"].is_string(), "{body}");

    let job = find_job("env-file-expiry").expect("a built-in job");
    let run = || run_job(&job, &f.c.api.state, Utc::now(), JobTrigger::Manual);
    run().await.unwrap();
    assert!(f.file(".env").exists(), "not due yet");

    sqlx::query("UPDATE workspace_env_files SET expires_at = now() - interval '1 minute'")
        .execute(f.c.api.db())
        .await
        .unwrap();
    run().await.unwrap();
    assert!(!f.file(".env").exists());
    assert!(f.detail().await.repos[0].env_file.is_none());
}

#[tokio::test]
async fn archiving_removes_the_file_even_when_the_worktree_has_to_stay() {
    let f = Fixture::new().await;
    f.env("POST").await;
    fs::write(f.file("f"), "uncommitted\n").unwrap();
    let result = service::archive_workspace(&f.c.api.state, f.ws, ArchiveWorkspaceInput::default())
        .await
        .unwrap();
    assert!(!result.errors.is_empty(), "the dirty worktree stays");
    assert!(f.file("f").exists());
    assert!(!f.file(".env").exists());

    let (status, _) = f.env("POST").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "no refill while archiving");
    assert!(!f.file(".env").exists());
}

#[tokio::test]
async fn refuses_to_save_a_template_holding_a_value() {
    let f = Fixture::new().await;
    for patch in [
        json!({ "envTemplate": "API_KEY=hunter2" }),
        json!({ "envPath": "../.env" }),
        json!({ "envTtlMinutes": 0 }),
    ] {
        let (status, body) = f.save(patch).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(!body.to_string().contains("hunter2"), "{body}");
    }
    let (_, repo) = f.save(json!({ "envTemplate": null })).await;
    assert!(repo["envTemplate"].is_null());
    assert_eq!(f.env("POST").await.0, StatusCode::BAD_REQUEST);

    let (status, created) =
        f.c.api
            .call(
                "POST",
                "/api/repos",
                Some(json!({
                    "cloneUrl": "git@github.com:acme/other.git",
                    "envTemplate": TEMPLATE,
                    "envPath": "app/.env",
                    "envTtlMinutes": 60,
                })),
            )
            .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["envPath"], "app/.env");
    assert_eq!(created["envTtlMinutes"], 60);
}

#[test]
fn reads_each_value_whole_from_one_op_call() {
    let dir = tempfile::tempdir().unwrap();
    let bin = fake_op(dir.path());
    let references = ["op://Dev/pem/key", "op://Dev/api/key"];
    let values = read_references(Some(bin), &references).unwrap();
    assert_eq!(values, ["BEGIN\nEND", "hunter2"]);
    assert_eq!(
        fs::read_to_string(dir.path().join("calls")).unwrap(),
        "call\n"
    );
}
