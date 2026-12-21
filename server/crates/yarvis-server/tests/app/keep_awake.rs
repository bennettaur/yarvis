//! Tests for keeping the machine awake, with a fake caffeinate that records
//! how it was started and then waits to be killed.

use std::path::{Path, PathBuf};

use axum::http::StatusCode;
use serde_json::json;
use yarvis_server::features::keep_awake;

use crate::common::features::Api;
use crate::common::until;

/// Each start writes "<pid> <args>" to `started`, then sleeps until killed.
fn fake_caffeinate(dir: &Path) -> PathBuf {
    let script = dir.join("caffeinate");
    let started = dir.join("started");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\necho \"$$ $*\" > '{0}.tmp' && mv '{0}.tmp' '{0}'\nexec sleep 600\n",
            started.display()
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    script
}

async fn with_fake() -> (Api, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let mut api = Api::new().await;
    api.state.keep_awake = keep_awake::State::with_program(Some(fake_caffeinate(dir.path())));
    (api, dir)
}

/// The pid and arguments of the fake's latest start, once it differs from `before`.
async fn started(dir: &Path, before: Option<&str>) -> (String, String) {
    let line = until("the fake caffeinate to start", || async {
        std::fs::read_to_string(dir.join("started"))
            .ok()
            .filter(|line| Some(line.as_str()) != before)
    })
    .await;
    let (pid, args) = line.trim().split_once(' ').unwrap();
    (pid.to_string(), args.to_string())
}

fn alive(pid: &str) -> bool {
    std::process::Command::new("kill")
        .args(["-0", pid])
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap()
        .success()
}

#[tokio::test]
async fn refuses_the_switch_where_there_is_no_caffeinate() {
    let api = Api::new().await;
    let (status, body) = api.get("/api/keep-awake").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["supported"], false);
    assert_eq!(body["active"], false);
    let (status, _) = api
        .call("PUT", "/api/keep-awake", Some(json!({ "on": true })))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn the_switch_holds_caffeinate_until_turned_off() {
    let (api, dir) = with_fake().await;
    let (status, body) = api
        .call("PUT", "/api/keep-awake", Some(json!({ "on": true })))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["on"], true);
    assert_eq!(body["active"], true);
    let (pid, args) = started(dir.path(), None).await;
    // Held only while the server lives, so a killed server lets it sleep.
    assert_eq!(args, format!("-i -w {}", std::process::id()));

    // Keeping the display on restarts it with `-d`.
    let (status, _) = api
        .call(
            "PUT",
            "/api/keep-awake/config",
            Some(json!({ "keepDisplayOn": true, "duringHeadsDown": false })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let first = format!("{pid} {args}\n");
    let (second_pid, args) = started(dir.path(), Some(&first)).await;
    assert_eq!(args, format!("-i -d -w {}", std::process::id()));
    assert!(!alive(&pid), "the first caffeinate is still running");

    let (status, body) = api
        .call("PUT", "/api/keep-awake", Some(json!({ "on": false })))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["active"], false);
    assert!(!alive(&second_pid), "caffeinate outlived the switch");
}

#[tokio::test]
async fn stays_awake_while_heads_down_runs_when_asked() {
    let (api, dir) = with_fake().await;
    let (status, _) = api
        .call(
            "PUT",
            "/api/keep-awake/config",
            Some(json!({ "keepDisplayOn": false, "duringHeadsDown": true })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    keep_awake::start(&api.state);

    let (status, _) = api.call("POST", "/api/heads-down/start", None).await;
    assert_eq!(status, StatusCode::OK);
    let (pid, _) = started(dir.path(), None).await;
    let (_, body) = api.get("/api/keep-awake").await;
    assert_eq!(body["forHeadsDown"], true);
    assert_eq!(body["on"], false);

    // A paused run runs no passes, so the machine may sleep again.
    let (status, _) = api.call("POST", "/api/heads-down/pause", None).await;
    assert_eq!(status, StatusCode::OK);
    until("caffeinate to stop once heads-down pauses", || async {
        (!alive(&pid)).then_some(())
    })
    .await;
    let (_, body) = api.get("/api/keep-awake").await;
    assert_eq!(body["forHeadsDown"], false);
    assert_eq!(body["active"], false);
}

#[tokio::test]
async fn heads_down_alone_keeps_nothing_awake_unless_the_setting_is_on() {
    let (api, _dir) = with_fake().await;
    let (status, _) = api.call("POST", "/api/heads-down/start", None).await;
    assert_eq!(status, StatusCode::OK);
    let (_, body) = api.get("/api/keep-awake").await;
    assert_eq!(body["forHeadsDown"], false);
    assert_eq!(body["active"], false);
}

#[tokio::test]
async fn saving_the_settings_needs_admin() {
    let api = Api::new().await;
    let token = api
        .token_with(&[
            yarvis_server::auth::Scope::Read,
            yarvis_server::auth::Scope::Chat,
        ])
        .await;
    let body = json!({ "keepDisplayOn": true, "duringHeadsDown": true });
    let (status, _) = api
        .call_as(Some(&token), "PUT", "/api/keep-awake/config", Some(body))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn stopping_heads_down_or_unticking_the_setting_lets_it_sleep() {
    let (api, dir) = with_fake().await;
    let config = |during: bool| json!({ "keepDisplayOn": false, "duringHeadsDown": during });
    api.call("PUT", "/api/keep-awake/config", Some(config(true)))
        .await;
    keep_awake::start(&api.state);

    let (status, _) = api.call("POST", "/api/heads-down/start", None).await;
    assert_eq!(status, StatusCode::OK);
    let (pid, args) = started(dir.path(), None).await;
    let (status, _) = api.call("POST", "/api/heads-down/stop", None).await;
    assert_eq!(status, StatusCode::OK);
    until("caffeinate to stop with heads-down", || async {
        (!alive(&pid)).then_some(())
    })
    .await;

    let (status, _) = api.call("POST", "/api/heads-down/start", None).await;
    assert_eq!(status, StatusCode::OK);
    let (pid, _) = started(dir.path(), Some(&format!("{pid} {args}\n"))).await;
    let (status, _) = api
        .call("PUT", "/api/keep-awake/config", Some(config(false)))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(!alive(&pid), "caffeinate outlived the setting");
}

#[tokio::test]
async fn an_instance_that_runs_no_passes_stays_out_of_heads_down() {
    let (mut api, _dir) = with_fake().await;
    api.state.instance.background_workers = false;
    api.call(
        "PUT",
        "/api/keep-awake/config",
        Some(json!({ "keepDisplayOn": false, "duringHeadsDown": true })),
    )
    .await;
    let (status, _) = api.call("POST", "/api/heads-down/start", None).await;
    assert_eq!(status, StatusCode::OK);
    let (_, body) = api.get("/api/keep-awake").await;
    assert_eq!(body["forHeadsDown"], false);
    assert_eq!(body["active"], false);
}

#[tokio::test]
async fn a_caffeinate_killed_from_outside_is_started_again() {
    let (api, dir) = with_fake().await;
    api.call("PUT", "/api/keep-awake", Some(json!({ "on": true })))
        .await;
    let (pid, args) = started(dir.path(), None).await;
    std::process::Command::new("kill")
        .arg(&pid)
        .status()
        .unwrap();
    // The next look replaces it, once it has gone.
    let first = format!("{pid} {args}\n");
    let (second, _) = until("a new caffeinate", || async {
        api.get("/api/keep-awake").await;
        std::fs::read_to_string(dir.path().join("started"))
            .ok()
            .filter(|line| *line != first)
    })
    .await
    .trim()
    .split_once(' ')
    .map(|(pid, args)| (pid.to_string(), args.to_string()))
    .unwrap();
    assert!(alive(&second));
}

#[tokio::test]
async fn a_switch_that_couldnt_start_caffeinate_stays_off() {
    let mut api = Api::new().await;
    api.state.keep_awake =
        keep_awake::State::with_program(Some(PathBuf::from("/nonexistent/caffeinate")));
    let (status, _) = api
        .call("PUT", "/api/keep-awake", Some(json!({ "on": true })))
        .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    let (_, body) = api.get("/api/keep-awake").await;
    assert_eq!(body["on"], false);
    assert_eq!(body["active"], false);
}
