//! `/ingest/github-read`: runs one allowlisted `gh` read for the build the
//! calling terminal belongs to, with the run's read-only installation token,
//! and returns its output. The token never leaves the server.

use std::time::Duration;

use axum::extract::State;
use axum::http::HeaderMap;
use axum::routing::post;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use yarvis_forge::github::app::InstallationAccess;
use yarvis_git::GitRunOptions;

use super::args::{self, PrRef};
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::attention::ingest::{
    SESSION_KEY_HEADER, SESSION_TOKEN_HEADER, session_token_matches,
};
use crate::features::factory::app_identity::{installation_token, workspace_build_run};
use crate::features::factory::steps::session_key_workspace;

/// More than any read a builder needs; a run log past this is cut.
const MAX_OUTPUT_BYTES: usize = 4 * 1024 * 1024;
/// At most this many arguments, each at most this long.
const MAX_ARGS: usize = 32;
const MAX_ARG_BYTES: usize = 4096;
/// A full run log can take a while to download.
const GH_TIMEOUT: Duration = Duration::from_secs(120);

pub fn router() -> Router<AppState> {
    Router::new().route("/", post(read_route))
}

#[derive(Deserialize)]
struct ReadBody {
    /// `gh`'s arguments as the builder typed them. They are parsed here,
    /// not trusted from the shim.
    args: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ReadOutput {
    stdout: String,
    stderr: String,
    exit_code: i32,
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
}

/// Cuts `text` to the cap on a char boundary and says so.
fn capped(mut text: String) -> String {
    if text.len() > MAX_OUTPUT_BYTES {
        let mut cut = MAX_OUTPUT_BYTES;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
        text.push_str("\n[output cut by Yarvis]\n");
    }
    text
}

async fn run_pr(db: &sqlx::PgPool, run_id: Uuid) -> sqlx::Result<Option<i32>> {
    sqlx::query_scalar("SELECT pr_number FROM factory_runs WHERE id = $1")
        .bind(run_id)
        .fetch_one(db)
        .await
}

async fn read_route(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<ReadBody>,
) -> ApiResult<Json<ReadOutput>> {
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
    let db = state.db.pool()?;
    let (run_id, owner, repo) = workspace_build_run(db, workspace_id)
        .await?
        .ok_or_else(not_a_build)?;
    if body.args.len() > MAX_ARGS || body.args.iter().any(|a| a.len() > MAX_ARG_BYTES) {
        return Err(ApiError::bad_request("too many or too long arguments"));
    }
    let full_name = format!("{owner}/{repo}");
    let default_pr = run_pr(db, run_id)
        .await?
        .and_then(|n| u64::try_from(n).ok())
        .map(PrRef::Number);
    let gh_args = args::parse(&body.args)
        .and_then(|request| request.gh_args(&full_name, default_pr.as_ref()))
        .map_err(|why| ApiError::bad_request(format!("gh (Yarvis): {why}")))?;
    let token = installation_token(
        &state,
        &owner,
        &repo,
        InstallationAccess::ReadOnly,
        &format!("read:{run_id}"),
    )
    .await
    .map_err(|e| {
        tracing::warn!("[factory] couldn't mint a read-only token for {full_name}: {e}");
        ApiError::new(axum::http::StatusCode::BAD_GATEWAY, e)
    })?;
    // No working folder: these reads name the repo with `--repo` or an api
    // path, so gh never reads a clone's git config.
    let result = state
        .forge
        .read_gh(&token.token)
        .run(
            gh_args,
            GitRunOptions {
                cwd: None,
                timeout: Some(GH_TIMEOUT),
                stdin: None,
            },
        )
        .await
        .map_err(|e| ApiError::new(axum::http::StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(ReadOutput {
        stdout: capped(result.stdout),
        stderr: capped(result.stderr),
        exit_code: result.exit_code,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_output_is_cut_on_a_char_boundary() {
        let text = "é".repeat(MAX_OUTPUT_BYTES);
        let cut = capped(text);
        assert!(cut.ends_with("[output cut by Yarvis]\n"));
        assert!(cut.len() <= MAX_OUTPUT_BYTES + 30);
        assert_eq!(capped("short".into()), "short");
    }
}
