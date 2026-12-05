//! The right column's routes: worktrees, files, changes, file read and save,
//! and closing the agent tab. Ported from those cases of
//! `sidecar/src/workspaces/routes.test.ts`.

use std::fs;
use std::sync::Arc;

use axum::http::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;
use yarvis_server::features::workspaces::service;

use super::git_fixture::{git, runner};
use super::review_comments::Ctx;

async fn worktree_of(c: &Ctx, ws: Uuid, wr: Uuid) -> String {
    let detail = service::get_workspace(c.api.db(), ws)
        .await
        .unwrap()
        .unwrap();
    detail
        .repos
        .iter()
        .find(|r| r.id == wr)
        .unwrap()
        .worktree_path
        .clone()
}

#[tokio::test]
async fn reads_a_file_from_a_worktree_and_writes_an_edit_back() {
    let c = Ctx::new().await;
    let (ws, wr) = c.workspace_with_repo("editing").await;
    let worktree = worktree_of(&c, ws, wr).await;
    fs::write(format!("{worktree}/a.ts"), "const a = 1;\n").unwrap();

    let (status, file) = c
        .api
        .get(&format!("/api/workspaces/{ws}/repos/{wr}/file?path=a.ts"))
        .await;
    assert_eq!(status, StatusCode::OK, "{file}");
    assert_eq!(file["content"], "const a = 1;\n");

    let (status, saved) = c
        .api
        .call(
            "PUT",
            &format!("/api/workspaces/{ws}/repos/{wr}/file"),
            Some(json!({ "path": "a.ts", "content": "const a = 2;\n", "expectedHash": file["hash"] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(
        fs::read_to_string(format!("{worktree}/a.ts")).unwrap(),
        "const a = 2;\n"
    );
}

#[tokio::test]
async fn refuses_a_save_whose_base_is_no_longer_what_is_on_disk() {
    let c = Ctx::new().await;
    let (ws, wr) = c.workspace_with_repo("conflict").await;
    let path = format!("{}/a.ts", worktree_of(&c, ws, wr).await);
    fs::write(&path, "const a = 1;\n").unwrap();
    let (_, file) = c
        .api
        .get(&format!("/api/workspaces/{ws}/repos/{wr}/file?path=a.ts"))
        .await;
    // The agent working in this worktree gets there first.
    fs::write(&path, "const a = 3;\n").unwrap();

    let (status, _) = c
        .api
        .call(
            "PUT",
            &format!("/api/workspaces/{ws}/repos/{wr}/file"),
            Some(json!({ "path": "a.ts", "content": "const a = 2;\n", "expectedHash": file["hash"] })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(fs::read_to_string(&path).unwrap(), "const a = 3;\n");
}

#[tokio::test]
async fn refuses_a_file_path_that_leaves_the_worktree() {
    let c = Ctx::new().await;
    let (ws, wr) = c.workspace_with_repo("traversal").await;
    let (read, _) = c
        .api
        .get(&format!(
            "/api/workspaces/{ws}/repos/{wr}/file?path=..%2F..%2Fetc%2Fhosts"
        ))
        .await;
    assert_eq!(read, StatusCode::BAD_REQUEST);
    let (saved, _) = c
        .api
        .call(
            "PUT",
            &format!("/api/workspaces/{ws}/repos/{wr}/file"),
            Some(
                json!({ "path": "../escape.txt", "content": "x", "expectedHash": "0".repeat(64) }),
            ),
        )
        .await;
    assert_eq!(saved, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn returns_404_for_files_of_an_unknown_workspace_repo() {
    let c = Ctx::new().await;
    let (status, _) = c
        .api
        .get("/api/workspaces/x/repos/00000000-0000-0000-0000-000000000000/files")
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn rejects_a_worktree_that_isnt_an_absolute_path_before_it_reaches_git() {
    let c = Ctx::new().await;
    let (ws, wr) = c.workspace_with_repo("widget").await;
    let (status, _) = c
        .api
        .get(&format!(
            "/api/workspaces/{ws}/repos/{wr}/files?worktree=../elsewhere"
        ))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn shows_each_stacked_worktrees_own_layer_measured_from_the_one_below() {
    let mut c = Ctx::new().await;
    let (ws, wr) = c.workspace_with_repo("widget").await;
    let worktree = worktree_of(&c, ws, wr).await;
    let detail = service::get_workspace(c.api.db(), ws)
        .await
        .unwrap()
        .unwrap();
    let root = std::path::PathBuf::from(&detail.root_path);
    let branch = detail.repos[0].branch.clone();

    let clone_dir = tempfile::tempdir().unwrap();
    let clone = clone_dir.path();
    let commit = |cwd: &std::path::Path, file: &str| {
        fs::write(cwd.join(file), file).unwrap();
        git(cwd, &["add", file]);
        git(cwd, &["commit", "-q", "-m", file]);
    };
    git(clone, &["init", "-q", "-b", "main"]);
    commit(clone, "base.ts");
    git(clone, &["update-ref", "refs/remotes/origin/main", "main"]);
    // Provisioning with the fake runner left an empty folder where the real
    // worktree goes.
    fs::remove_dir_all(&worktree).unwrap();
    git(
        clone,
        &["worktree", "add", "-q", "-b", &branch, &worktree, "main"],
    );
    commit(std::path::Path::new(&worktree), "feature.ts");
    let auth = root.join("widget-auth");
    let api = root.join("widget-api");
    git(
        clone,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "stack/auth",
            auth.to_str().unwrap(),
            "main",
        ],
    );
    commit(&auth, "auth.ts");
    git(
        clone,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "stack/api",
            api.to_str().unwrap(),
            "stack/auth",
        ],
    );
    commit(&api, "api.ts");
    sqlx::query("UPDATE repos SET primary_clone_path = $1 WHERE id = $2")
        .bind(clone.to_str().unwrap())
        .bind(detail.repos[0].repo_id)
        .execute(c.api.db())
        .await
        .unwrap();
    c.api.state.workspaces = c.api.state.workspaces.with_git(Arc::new(runner()));

    let changed = async |worktree: Option<&std::path::Path>| -> Vec<String> {
        let query = worktree
            .map(|w| format!("?worktree={}", urlencoding(w.to_str().unwrap())))
            .unwrap_or_default();
        let (status, body) = c
            .api
            .get(&format!("/api/workspaces/{ws}/repos/{wr}/changes{query}"))
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body.as_array()
            .unwrap()
            .iter()
            .map(|f| f["path"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(changed(None).await, vec!["feature.ts"]);
    assert_eq!(changed(Some(&auth)).await, vec!["auth.ts"]);
    assert_eq!(changed(Some(&api)).await, vec!["api.ts"]);

    let (_, listed) = c.api.get(&format!("/api/workspaces/{ws}/worktrees")).await;
    let worktrees = listed[0]["worktrees"].as_array().unwrap();
    assert_eq!(worktrees[0]["branch"], json!(branch));
    let mut others: Vec<_> = worktrees[1..]
        .iter()
        .map(|w| w["branch"].as_str().unwrap().to_string())
        .collect();
    others.sort();
    assert_eq!(others, vec!["stack/api", "stack/auth"]);
}

/// Percent-encodes what a path can hold that a query string can't carry as is.
fn urlencoding(raw: &str) -> String {
    raw.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[tokio::test]
async fn ends_the_agent_tabs_registration_when_the_user_closes_it() {
    let c = Ctx::new().await;
    let (ws, _) = c.workspace_with_repo("widget").await;
    let tab = format!("ws-claude:{ws}");
    for (key, session) in [(tab.as_str(), Uuid::new_v4()), ("pane-1", Uuid::new_v4())] {
        sqlx::query(
            "INSERT INTO workspace_agent_sessions (workspace_id, session_key, claude_session_id, pid)
             VALUES ($1, $2, $3, 1)",
        )
        .bind(ws)
        .bind(key)
        .bind(session.to_string())
        .execute(c.api.db())
        .await
        .unwrap();
    }

    let (status, body) = c
        .api
        .call("POST", &format!("/api/workspaces/{ws}/agent/stop"), None)
        .await;
    assert_eq!((status, body), (StatusCode::OK, json!({ "ok": true })));
    let ended: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT session_key, end_reason FROM workspace_agent_sessions
         WHERE workspace_id = $1 ORDER BY session_key",
    )
    .bind(ws)
    .fetch_all(c.api.db())
    .await
    .unwrap();
    assert_eq!(
        ended,
        vec![("pane-1".into(), None), (tab, Some("stopped".into()))]
    );
    let (bad, _): (StatusCode, Value) = c
        .api
        .call("POST", "/api/workspaces/nope/agent/stop", None)
        .await;
    assert_eq!(bad, StatusCode::BAD_REQUEST);
}
