//! The token-free `gh` a factory builder runs: the server binary as
//! `yarvis-server github-read`, against a fake session listener.

#![cfg(unix)]

use std::process::Command;
use std::sync::{Arc, Mutex};

use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{Value, json};

type Seen = Arc<Mutex<Vec<(HeaderMap, Value)>>>;

/// A session listener answering every read with `status` and `body`, and
/// recording what it was sent. Returns its port.
async fn listener(status: StatusCode, body: Value, seen: Seen) -> u16 {
    let router = Router::new().route(
        "/ingest/github-read",
        post(move |headers: HeaderMap, Json(sent): Json<Value>| {
            let body = body.clone();
            let seen = seen.clone();
            async move {
                seen.lock().unwrap().push((headers, sent));
                (status, Json(body))
            }
        }),
    );
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = socket.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(socket, router).await.unwrap() });
    port
}

struct Ran {
    code: i32,
    stdout: String,
    stderr: String,
}

/// The variables a builder's terminal gives its `gh`, for the listener on
/// `port`.
fn session_env(port: u16) -> Vec<(&'static str, String)> {
    vec![
        ("YARVIS_SIDECAR_PORT", port.to_string()),
        ("YARVIS_ATTENTION_TOKEN", "attention".into()),
        ("YARVIS_SESSION_KEY", "ws-claude:x".into()),
        ("YARVIS_SESSION_TOKEN", "t".repeat(64)),
    ]
}

async fn run(port: Option<u16>, args: &[&str]) -> Ran {
    run_with(port.map(session_env).unwrap_or_default(), args).await
}

async fn run_with(env: Vec<(&'static str, String)>, args: &[&str]) -> Ran {
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    tokio::task::spawn_blocking(move || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_yarvis-server"));
        command
            .arg("github-read")
            .args(&args)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("GH_TOKEN", "ghp_users_own")
            .envs(env);
        let out = command.output().unwrap();
        Ran {
            code: out.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn a_read_prints_the_server_s_output_and_exit_code() {
    let seen = Seen::default();
    let port = listener(
        StatusCode::OK,
        json!({ "stdout": "checks out\n", "stderr": "a warning\n", "exitCode": 8 }),
        seen.clone(),
    )
    .await;
    let ran = run(Some(port), &["pr", "checks", "--json", "name,state"]).await;
    assert_eq!(ran.code, 8);
    assert_eq!(ran.stdout, "checks out\n");
    assert_eq!(ran.stderr, "a warning\n");
    let seen = seen.lock().unwrap();
    let (headers, body) = &seen[0];
    assert_eq!(
        body,
        &json!({ "args": ["pr", "checks", "--json", "name,state"] })
    );
    assert_eq!(headers["authorization"], "Bearer attention");
    assert_eq!(headers["x-yarvis-session-key"], "ws-claude:x");
    let sent = format!("{headers:?}{body}");
    assert!(!sent.contains("ghp_users_own"), "{sent}");
}

/// A locked builder's sandbox blocks loopback, so its `gh` goes through the
/// session's own socket, which hands the read to the listener.
#[tokio::test]
async fn a_locked_builders_read_goes_through_its_socket() {
    let seen = Seen::default();
    let port = listener(
        StatusCode::OK,
        json!({ "stdout": "via the socket\n", "stderr": "", "exitCode": 0 }),
        seen.clone(),
    )
    .await;
    let base = tempfile::tempdir().unwrap();
    let socket = yarvis_server::pty::open_gh_read_socket(base.path(), port, "ws-claude:x").unwrap();
    let mut env = session_env(port);
    env.retain(|(name, _)| *name != "YARVIS_SIDECAR_PORT");
    env.push(("YARVIS_GH_SOCKET", socket.path().display().to_string()));
    let ran = run_with(env, &["pr", "view", "7"]).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.stdout, "via the socket\n");
    let seen = seen.lock().unwrap();
    let (headers, body) = &seen[0];
    assert_eq!(body, &json!({ "args": ["pr", "view", "7"] }));
    assert_eq!(headers["x-yarvis-session-key"], "ws-claude:x");
    assert_eq!(headers["authorization"], "Bearer attention");
}

#[tokio::test]
async fn a_refused_read_says_what_works_and_fails() {
    let port = listener(
        StatusCode::BAD_REQUEST,
        json!({ "error": "gh (Yarvis): the flag --web isn't allowed" }),
        Seen::default(),
    )
    .await;
    let ran = run(Some(port), &["pr", "view", "--web"]).await;
    assert_eq!(ran.code, 1);
    assert!(ran.stderr.contains("--web isn't allowed"), "{}", ran.stderr);
    assert!(
        ran.stderr.contains("gh pr view, gh pr diff"),
        "{}",
        ran.stderr
    );
    assert!(ran.stdout.is_empty());
}

#[tokio::test]
async fn outside_a_build_session_it_fails_without_calling_anything() {
    let ran = run(None, &["pr", "checks"]).await;
    assert_eq!(ran.code, 1);
    assert!(
        ran.stderr.contains("only inside a Yarvis factory build"),
        "{}",
        ran.stderr
    );
}
