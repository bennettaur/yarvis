//! The read-only `gh` a factory builder on an app-identity repo runs. Builders
//! still need to read checks and CI logs, but hold no write credential.
//!
//! The core puts a `gh` script first on the builder's `PATH` (see
//! `pty::factory_app_launch_line`). It runs this server binary as
//! `yarvis-server github-credential <gh args>`, which shows the terminal's
//! `YARVIS_SESSION_TOKEN` to the session listener and gets a read-only
//! installation token for the run's repo ([`router`]), then runs the real
//! `gh` with it. The server reuses one token per run until shortly before it
//! expires. When no token comes back it fails; it never falls back
//! to the user's own `gh` login.

use std::ffi::OsString;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};

use axum::extract::State;
use axum::http::HeaderMap;
use axum::routing::post;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use yarvis_forge::github::app::InstallationAccess;

use super::{installation_token, workspace_build_run};
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::attention::ingest::{
    SESSION_KEY_HEADER, SESSION_TOKEN_HEADER, session_token_matches,
};
use crate::features::factory::steps::session_key_workspace;
use crate::pty::FACTORY_GH_SHIM_DIR;

/// Set on the real `gh` this runs, so a `PATH` that leads back to the
/// wrapper fails at once instead of looping.
const WRAPPED_ENV: &str = "YARVIS_GH_WRAPPED";

/// `/ingest/github-credential`, behind the session listener's attention
/// token like the rest of `/ingest`.
pub fn router() -> Router<AppState> {
    Router::new().route("/", post(credential_route))
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
}

/// A read-only installation token for the run the calling terminal builds.
/// Only a workspace's agent terminal, proven by its session token, whose
/// workspace is an app-identity build in flight gets one.
async fn credential_route(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let session_key = header(&headers, SESSION_KEY_HEADER);
    if !session_token_matches(
        &state.session_tokens.signing_key,
        session_key,
        header(&headers, SESSION_TOKEN_HEADER),
    ) {
        return Err(ApiError::forbidden(
            "session token does not match the session key",
        ));
    }
    let not_a_build = || {
        ApiError::forbidden(
            "this terminal isn't a factory build on a repo that uses the GitHub App",
        )
    };
    let workspace_id = session_key_workspace(session_key).ok_or_else(not_a_build)?;
    let (run_id, owner, repo) = workspace_build_run(state.db.pool()?, workspace_id)
        .await?
        .ok_or_else(not_a_build)?;
    let token = installation_token(
        &state,
        &owner,
        &repo,
        InstallationAccess::ReadOnly,
        &format!("read:{run_id}"),
    )
    .await
    .map_err(|e| {
        tracing::warn!("[factory] couldn't mint a read-only token for {owner}/{repo}: {e}");
        ApiError::new(axum::http::StatusCode::BAD_GATEWAY, e)
    })?;
    Ok(Json(json!({
        "token": token.token,
        "expiresAt": token.expires_at,
        "repo": format!("{owner}/{repo}"),
    })))
}

#[derive(Deserialize)]
struct Credential {
    token: String,
}

/// The connection details the core put in the terminal's environment.
pub(crate) struct SessionEnv {
    pub(crate) port: String,
    pub(crate) attention_token: String,
    pub(crate) session_key: String,
    pub(crate) session_token: String,
}

pub(crate) fn session_env(var: impl Fn(&str) -> Option<String>) -> Option<SessionEnv> {
    let get = |name: &str| var(name).filter(|v| !v.is_empty());
    let port = get("YARVIS_SIDECAR_PORT")?;
    // Digits only: the port is spliced into the URL.
    if !port.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(SessionEnv {
        port,
        attention_token: get("YARVIS_ATTENTION_TOKEN")?,
        session_key: get("YARVIS_SESSION_KEY")?,
        session_token: get("YARVIS_SESSION_TOKEN")?,
    })
}

/// The first `gh` on `path` that isn't the wrapper's own folder.
fn real_gh(path: &OsString) -> Option<PathBuf> {
    std::env::split_paths(path)
        .filter(|dir| dir.file_name() != Some(std::ffi::OsStr::new(FACTORY_GH_SHIM_DIR)))
        .map(|dir| dir.join("gh"))
        .find(|candidate| is_executable(candidate))
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

async fn fetch_read_only_token(env: &SessionEnv) -> Result<String, String> {
    let url = format!("http://127.0.0.1:{}/ingest/github-credential", env.port);
    // Loopback only: a proxy set in the session's environment never sees
    // the session's tokens.
    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .map_err(|e| format!("couldn't reach Yarvis: {e}"))?;
    let response = client
        .post(url)
        .header("authorization", format!("Bearer {}", env.attention_token))
        .header(SESSION_KEY_HEADER, &env.session_key)
        .header(SESSION_TOKEN_HEADER, &env.session_token)
        .send()
        .await
        .map_err(|e| format!("couldn't reach Yarvis: {e}"))?;
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    if !status.is_success() {
        let why = serde_json::from_str::<Value>(&body)
            .ok()
            .and_then(|v| v["error"].as_str().map(str::to_string))
            .unwrap_or(body);
        return Err(format!("Yarvis refused a GitHub token ({status}): {why}"));
    }
    serde_json::from_str::<Credential>(&body)
        .map(|c| c.token)
        .map_err(|_| "Yarvis's answer had no token".to_string())
}

/// `yarvis-server github-credential <gh args>`: runs the real `gh` with a
/// fresh read-only token. Returns an exit code only when it couldn't.
pub async fn run_wrapper() -> i32 {
    if std::env::var_os(WRAPPED_ENV).is_some() {
        eprintln!("gh (Yarvis): PATH leads back to the wrapper; no real gh found");
        return 127;
    }
    let Some(env) = session_env(|name| std::env::var(name).ok()) else {
        eprintln!("gh (Yarvis): this gh works only inside a Yarvis factory build session");
        return 1;
    };
    let token = match fetch_read_only_token(&env).await {
        Ok(token) => token,
        Err(e) => {
            eprintln!("gh (Yarvis): {e}");
            return 1;
        }
    };
    let path = std::env::var_os("PATH").unwrap_or_default();
    let Some(gh) = real_gh(&path) else {
        eprintln!("gh (Yarvis): no gh found on PATH");
        return 127;
    };
    let args: Vec<OsString> = std::env::args_os().skip(2).collect();
    // GH_TOKEN outranks the user's stored login, so the real gh reads with
    // this token only; GitHub refuses any write with it.
    let error = std::process::Command::new(gh)
        .args(args)
        .env("GH_TOKEN", token)
        .env_remove("GITHUB_TOKEN")
        .env(WRAPPED_ENV, "1")
        .exec();
    eprintln!("gh (Yarvis): couldn't run gh: {error}");
    126
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_session_env_needs_every_variable_and_a_numeric_port() {
        let full = |name: &str| {
            Some(
                match name {
                    "YARVIS_SIDECAR_PORT" => "4321",
                    _ => "x",
                }
                .to_string(),
            )
        };
        assert!(session_env(full).is_some());
        assert!(
            session_env(|name| (name != "YARVIS_SESSION_TOKEN").then(|| "1".to_string())).is_none()
        );
        assert!(
            session_env(|name| {
                Some(
                    if name == "YARVIS_SIDECAR_PORT" {
                        "43/x"
                    } else {
                        "x"
                    }
                    .to_string(),
                )
            })
            .is_none()
        );
    }

    #[test]
    fn the_real_gh_is_found_past_the_wrappers_folder() {
        let root = tempfile::tempdir().unwrap();
        let shim = root.path().join("bin").join(FACTORY_GH_SHIM_DIR);
        let real = root.path().join("usr-bin");
        for dir in [&shim, &real] {
            std::fs::create_dir_all(dir).unwrap();
            let gh = dir.join("gh");
            std::fs::write(&gh, "#!/bin/sh\n").unwrap();
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let path = std::env::join_paths([&shim, &real]).unwrap();
        assert_eq!(real_gh(&path), Some(real.join("gh")));
        let only_shim = std::env::join_paths([&shim]).unwrap();
        assert_eq!(real_gh(&only_shim), None);
    }
}
