//! The `gh` wrapper a factory builder runs: the server binary as
//! `yarvis-server github-credential`, against a fake session listener and a
//! fake `gh` that records what it was started with.

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use axum::Router;
use axum::http::StatusCode;
use axum::routing::post;
use serde_json::json;

/// Writes, through a temp name, `<GH_TOKEN>|<GITHUB_TOKEN or unset>|<args>`
/// to the marker file named by `MARKER`.
const FAKE_GH: &str = "#!/bin/sh\nprintf '%s|%s|%s' \"$GH_TOKEN\" \"${GITHUB_TOKEN-unset}\" \"$*\" > \"$MARKER.tmp\" && mv \"$MARKER.tmp\" \"$MARKER\"\n";

struct Setup {
    dir: tempfile::TempDir,
    bin: PathBuf,
    marker: PathBuf,
}

fn setup() -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let gh = bin.join("gh");
    std::fs::write(&gh, FAKE_GH).unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let marker = dir.path().join("marker");
    Setup { dir, bin, marker }
}

/// A session listener answering every credential request with `status` and
/// `body`. Returns its port.
async fn listener(status: StatusCode, body: serde_json::Value) -> u16 {
    let router = Router::new().route(
        "/ingest/github-credential",
        post(move || {
            let body = body.clone();
            async move { (status, axum::Json(body)) }
        }),
    );
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = socket.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(socket, router).await.unwrap() });
    port
}

/// Runs the wrapper with only `env` (and `PATH`, `MARKER`) set. Blocking, so
/// it runs on its own thread while the listener answers.
async fn run(setup: &Setup, env: Vec<(&'static str, String)>) -> i32 {
    let bin = setup.bin.clone();
    let marker = setup.marker.clone();
    tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_yarvis-server"))
            .args(["github-credential", "pr", "checks", "5"])
            .env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .env("MARKER", &marker)
            .env("GITHUB_TOKEN", "ghp_users_own")
            .envs(env)
            .status()
            .unwrap()
            .code()
            .unwrap_or(-1)
    })
    .await
    .unwrap()
}

fn session_env(port: u16) -> Vec<(&'static str, String)> {
    vec![
        ("YARVIS_SIDECAR_PORT", port.to_string()),
        ("YARVIS_ATTENTION_TOKEN", "attention".into()),
        ("YARVIS_SESSION_KEY", "ws-claude:x".into()),
        ("YARVIS_SESSION_TOKEN", "t".repeat(64)),
    ]
}

fn ran(marker: &Path) -> Option<String> {
    std::fs::read_to_string(marker).ok()
}

#[tokio::test]
async fn outside_a_build_session_the_wrapper_fails_without_running_gh() {
    let setup = setup();
    assert_ne!(run(&setup, Vec::new()).await, 0);
    assert_eq!(ran(&setup.marker), None);
}

#[tokio::test]
async fn a_refused_token_fails_without_running_gh() {
    let setup = setup();
    let port = listener(StatusCode::FORBIDDEN, json!({ "error": "not a build" })).await;
    assert_ne!(run(&setup, session_env(port)).await, 0);
    assert_eq!(ran(&setup.marker), None);
}

#[tokio::test]
async fn a_path_that_leads_back_to_the_wrapper_stops_at_once() {
    let setup = setup();
    let mut env = session_env(1);
    env.push(("YARVIS_GH_WRAPPED", "1".into()));
    assert_eq!(run(&setup, env).await, 127);
    assert_eq!(ran(&setup.marker), None);
}

#[tokio::test]
async fn the_real_gh_runs_with_the_read_only_token_and_not_the_users() {
    let setup = setup();
    let port = listener(StatusCode::OK, json!({ "token": "ghs_read_only" })).await;
    assert_eq!(run(&setup, session_env(port)).await, 0);
    assert_eq!(
        ran(&setup.marker).as_deref(),
        Some("ghs_read_only|unset|pr checks 5")
    );
    drop(setup.dir);
}
