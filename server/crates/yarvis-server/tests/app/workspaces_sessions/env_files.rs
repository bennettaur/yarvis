//! Filling a repo's env template into a worktree, with real git and a fake
//! `op` program. Nothing here may run the real one.

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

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
use crate::common::until;

/// Fills references the way `op inject` does and counts its calls. Files
/// beside it change that: `during` runs first, as the prompt would keep the
/// user busy, `fail` makes it fail with that text, and `leak` makes it fail
/// or answer oddly with a value already printed.
const FAKE_OP: &str = r#"#!/bin/sh
here=$(dirname "$0")
[ "$1" = inject ] && [ $# = 1 ] || { echo "unexpected arguments" >&2; exit 2; }
echo call >> "$here/calls"
template=$(cat)
if [ -f "$here/during" ]; then . "$here/during"; fi
if [ -f "$here/leak" ]; then echo hunter2; echo hunter2 >&2; exit "$(cat "$here/leak")"; fi
if [ -f "$here/fail" ]; then cat "$here/fail" >&2; exit 1; fi
printf '%s\n' "$template" | sed \
  -e 's/{{ op:\/\/Dev\/api\/key }}/hunter2/g' \
  -e 's/{{ op:\/\/Dev\/db\/url }}/it is $HOME # "x"/g' \
  -e "s/{{ op:\/\/Dev\/odd\/key }}/hunter2's \\\$HOME/g" \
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

    /// Has the fake `op` run a shell script before it answers.
    fn during_prompt(&self, script: &str) {
        fs::write(self.op.path().join("during"), script).unwrap();
    }

    async fn set_env_path(&self, path: &str) {
        let (status, body) = self.save(json!({ "envPath": path })).await;
        assert_eq!(status, StatusCode::OK, "{body}");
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
async fn an_ignored_env_file_is_listed_when_asked_for_and_can_be_edited() {
    let f = Fixture::new().await;
    fs::write(f.file(".env"), "A=1\n").unwrap();
    let repo = format!("/api/workspaces/{}/repos/{}", f.ws, f.wr);

    let (_, tracked) = f.c.api.get(&format!("{repo}/files")).await;
    let (status, all) = f.c.api.get(&format!("{repo}/files?untracked=1")).await;
    assert_eq!(status, StatusCode::OK, "{all}");
    let has = |list: &Value, path: &str| list.as_array().unwrap().contains(&json!(path));
    assert!(has(&tracked, ".gitignore") && !has(&tracked, ".env"));
    assert!(has(&all, ".gitignore") && has(&all, ".env"));

    let (_, file) = f.c.api.get(&format!("{repo}/file?path=.env")).await;
    let edit = json!({ "path": ".env", "content": "A=2\n", "expectedHash": file["hash"] });
    let (status, saved) =
        f.c.api
            .call("PUT", &format!("{repo}/file"), Some(edit))
            .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(fs::read_to_string(f.file(".env")).unwrap(), "A=2\n");
}

#[tokio::test]
async fn never_shows_a_filled_file_in_the_editor_or_a_diff() {
    let f = Fixture::new().await;
    f.env("POST").await;
    // Without its ignore rule the file turns up in the changes.
    fs::remove_file(f.file(".gitignore")).unwrap();
    fs::create_dir(f.file("sub")).unwrap();
    let absolute = f.file(".env");
    for path in [
        "./.env",
        "sub/../.env",
        "sub/./../.env",
        ".//.env",
        absolute.to_str().unwrap(),
    ] {
        let url = format!("/api/workspaces/{}/repos/{}/diff?path={path}", f.ws, f.wr);
        let (status, body) = f.c.api.get(&url).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {body}");
        assert!(!body.to_string().contains("hunter2"), "{path}");
    }
    // Reached through a folder link that Yarvis's own path check refuses.
    let other = tempfile::tempdir().unwrap();
    fs::copy(f.file(".env"), other.path().join(".env")).unwrap();
    symlink(other.path(), f.file("linked")).unwrap();
    let url = format!(
        "/api/workspaces/{}/repos/{}/diff?path=linked/.env",
        f.ws, f.wr
    );
    let (status, body) = f.c.api.get(&url).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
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
    let (status, body) = f.env("DELETE").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body["error"].as_str().unwrap().contains("was changed"),
        "{body}"
    );
    assert_eq!(fs::read_to_string(f.file(".env")).unwrap(), "MINE=2\n");
    assert!(f.detail().await.repos[0].env_file.is_none());
}

#[tokio::test]
async fn refuses_a_path_that_git_would_commit_or_that_leaves_the_worktree() {
    let f = Fixture::new().await;
    f.set_env_path("secrets.txt").await;
    let (status, body) = f.env("POST").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().unwrap().contains(".gitignore"));

    // Ignored by name, but already tracked.
    fs::write(f.file(".env.shared"), "x\n").unwrap();
    git(&f.repo.worktree, &["add", "-f", ".env.shared"]);
    fs::remove_file(f.file(".env.shared")).unwrap();
    f.set_env_path(".env.shared").await;
    assert_eq!(f.env("POST").await.0, StatusCode::BAD_REQUEST);

    let outside = tempfile::tempdir().unwrap();
    symlink(outside.path(), f.file("linked")).unwrap();
    f.set_env_path("linked/.env").await;
    assert_eq!(f.env("POST").await.0, StatusCode::BAD_REQUEST);
    assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);

    symlink(outside.path().join("target"), f.file(".env.link")).unwrap();
    f.set_env_path(".env.link").await;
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
async fn checks_the_worktree_again_after_the_prompt() {
    // The user's own file turned up.
    let f = Fixture::new().await;
    f.during_prompt(&format!("echo MINE=1 > '{}'", f.file(".env").display()));
    let (status, body) = f.env("POST").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(fs::read_to_string(f.file(".env")).unwrap(), "MINE=1\n");
    assert!(f.detail().await.repos[0].env_file.is_none());

    // The ignore rule went away.
    let f = Fixture::new().await;
    f.during_prompt(&format!(": > '{}'", f.file(".gitignore").display()));
    let (status, body) = f.env("POST").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(!f.file(".env").exists());

    // The filled file being replaced was edited.
    let f = Fixture::new().await;
    assert_eq!(f.env("POST").await.0, StatusCode::OK);
    f.during_prompt(&format!("echo MINE=1 > '{}'", f.file(".env").display()));
    let (status, body) = f.env("POST").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(fs::read_to_string(f.file(".env")).unwrap(), "MINE=1\n");
}

#[tokio::test]
async fn an_archive_started_during_the_prompt_wins() {
    let f = Fixture::new().await;
    f.during_prompt(r#": > "$here/asked"; while [ ! -f "$here/answer" ]; do sleep 0.05; done"#);
    let archive = async {
        until("1Password to be asked", async || {
            f.op.path().join("asked").exists().then_some(())
        })
        .await;
        sqlx::query("UPDATE workspaces SET status = 'archiving' WHERE id = $1")
            .bind(f.ws)
            .execute(f.c.api.db())
            .await
            .unwrap();
        fs::write(f.op.path().join("answer"), "").unwrap();
    };
    let ((status, body), ()) = tokio::join!(f.env("POST"), archive);
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(!f.file(".env").exists());
}

#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Logs {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn no_answer_or_log_holds_a_value() {
    let f = Fixture::new().await;
    let logs = Logs::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    // `op` fails, then answers in an unreadable form, each with a value printed.
    for exit in ["1", "0"] {
        fs::write(f.op.path().join("leak"), exit).unwrap();
        let (status, body) = f.env("POST").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(!body.to_string().contains("hunter2"), "{body}");
        assert!(!f.file(".env").exists());
    }
    fs::remove_file(f.op.path().join("leak")).unwrap();

    f.save(json!({ "envTemplate": "ODD=op://Dev/odd/key" }))
        .await;
    let (status, body) = f.env("POST").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let error = body["error"].as_str().unwrap();
    assert!(
        error.contains("ODD") && !error.contains("hunter2"),
        "{body}"
    );

    f.save(json!({ "envTemplate": TEMPLATE })).await;
    assert_eq!(f.env("POST").await.0, StatusCode::OK);
    tracing::info!("the log is captured");
    let logged = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    assert!(logged.contains("the log is captured"));
    assert!(!logged.contains("hunter2"), "{logged}");
}

#[tokio::test]
async fn refuses_another_workspaces_repo_and_code_in_a_container() {
    let mut f = Fixture::new().await;
    assert_eq!(f.env("POST").await.0, StatusCode::OK);
    let (other, _) = f.c.workspace_with_repo("other").await;
    let own = std::mem::replace(&mut f.ws, other);
    for method in ["POST", "DELETE"] {
        assert_eq!(f.env(method).await.0, StatusCode::NOT_FOUND, "{method}");
    }
    assert!(f.file(".env").exists());

    f.ws = own;
    sqlx::query("UPDATE workspaces SET code_in_container = true WHERE id = $1")
        .bind(f.ws)
        .execute(f.c.api.db())
        .await
        .unwrap();
    assert_eq!(f.env("POST").await.0, StatusCode::BAD_REQUEST);
    assert_eq!(f.op_calls(), 1);
}

#[tokio::test]
async fn removes_a_file_once_its_time_limit_passes() {
    let f = Fixture::new().await;
    f.save(json!({ "envTtlMinutes": 30 })).await;
    let (_, body) = f.env("POST").await;
    let at = |key: &str| chrono::DateTime::parse_from_rfc3339(body[key].as_str().unwrap()).unwrap();
    let minutes = (at("expiresAt") - at("writtenAt")).num_seconds() as f64 / 60.0;
    assert!((29.0..=31.0).contains(&minutes), "{minutes}");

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
async fn keeps_track_of_a_file_it_could_not_remove() {
    let f = Fixture::new().await;
    f.save(json!({ "envTtlMinutes": 30 })).await;
    f.env("POST").await;
    let filled = fs::read_to_string(f.file(".env")).unwrap();
    fs::write(f.file(".env"), format!("EXTRA=1\n{filled}")).unwrap();
    sqlx::query("UPDATE workspace_env_files SET expires_at = now() - interval '1 minute'")
        .execute(f.c.api.db())
        .await
        .unwrap();
    let job = find_job("env-file-expiry").expect("a built-in job");
    let run = || run_job(&job, &f.c.api.state, Utc::now(), JobTrigger::Manual);
    let failure = run().await.unwrap().detail.unwrap_or_default();
    assert!(failure.contains("was changed"), "{failure}");
    assert!(f.file(".env").exists());
    assert!(
        f.detail().await.repos[0].env_file.is_some(),
        "the workspace still shows it"
    );

    fs::write(f.file(".env"), filled).unwrap();
    run().await.unwrap();
    assert!(!f.file(".env").exists());
    assert!(f.detail().await.repos[0].env_file.is_none());
}

#[tokio::test]
async fn archiving_removes_the_file_even_when_the_worktree_has_to_stay() {
    let f = Fixture::new().await;
    assert_eq!(f.env("POST").await.0, StatusCode::OK);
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
async fn archiving_removes_the_file_even_when_an_offloaded_task_cannot_be_stopped() {
    let f = Fixture::new().await;
    assert_eq!(f.env("POST").await.0, StatusCode::OK);
    // Stopping the workspace's tasks fails without their table.
    sqlx::query("ALTER TABLE offload_tasks RENAME TO offload_tasks_away")
        .execute(f.c.api.db())
        .await
        .unwrap();
    let result = service::archive_workspace(&f.c.api.state, f.ws, ArchiveWorkspaceInput::default())
        .await
        .unwrap();
    assert!(
        format!("{:?}", result.errors).contains("offloaded tasks"),
        "{:?}",
        result.errors
    );
    assert!(f.file("f").exists(), "the worktree stays");
    assert!(!f.file(".env").exists());
}

#[tokio::test]
async fn fills_plain_values_beside_references() {
    let f = Fixture::new().await;
    let template =
        "PORT=3000\nCOLOR=#fff\nNOTE='{{ op://Dev/api/key }} stays' # x\nAPI_KEY=op://Dev/api/key";
    let (status, repo) = f.save(json!({ "envTemplate": template })).await;
    assert_eq!(status, StatusCode::OK, "{repo}");
    assert_eq!(repo["envTemplate"], template);
    assert_eq!(f.env("POST").await.0, StatusCode::OK);
    let text = fs::read_to_string(f.file(".env")).unwrap();
    assert!(
        text.ends_with(
            "\nPORT=3000\nCOLOR='#fff'\nNOTE='{{ op://Dev/api/key }} stays' # x\nAPI_KEY=hunter2\n"
        ),
        "{text}"
    );
    assert_eq!(f.op_calls(), 1);

    // With nothing to look up, 1Password isn't asked.
    f.save(json!({ "envTemplate": "PORT=4000" })).await;
    assert_eq!(f.env("POST").await.0, StatusCode::OK);
    assert!(
        fs::read_to_string(f.file(".env"))
            .unwrap()
            .ends_with("\nPORT=4000\n")
    );
    assert_eq!(f.op_calls(), 1);
}

#[tokio::test]
async fn warns_about_a_likely_secret_but_saves_it() {
    let f = Fixture::new().await;
    let template = "PORT=3000\nDB_PASSWORD=hunter2hunter2";
    let (status, body) =
        f.c.api
            .call(
                "POST",
                "/api/repos/env-template/check",
                Some(json!({ "template": template })),
            )
            .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["warnings"].as_array().unwrap().len(), 1, "{body}");
    assert_eq!(body["warnings"][0]["line"], 2);
    assert!(!body.to_string().contains("hunter2"), "{body}");
    let (status, _) = f.save(json!({ "envTemplate": template })).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn refuses_env_settings_it_cannot_use() {
    let f = Fixture::new().await;
    for patch in [
        json!({ "envTemplate": "API_KEY=op://hunter2/x" }),
        json!({ "envPath": "../.env" }),
        json!({ "envTtlMinutes": 0 }),
        json!({ "envTtlMinutes": 7 * 24 * 60 + 1 }),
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
fn reads_values_bigger_than_a_pipe_holds() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("op");
    let script = r#"#!/bin/sh
big=$(head -c 200000 /dev/zero | tr '\0' x)
{ cat; echo; } | sed "s/{{ .* }}/BIG/" | while IFS= read -r line; do
  printf '%s%s%s\n' "${line%%BIG*}" "$big" "${line#*BIG}"
done
"#;
    fs::write(&bin, script).unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
    let values = read_references(Some(bin), &["op://Dev/api/key"]).unwrap();
    assert_eq!(values[0].len(), 200_000);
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
