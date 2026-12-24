//! `/ingest/github-read`: runs one allowlisted `gh` read for the build the
//! calling terminal belongs to, with the run's read-only installation token,
//! and returns its output. The token never leaves the server.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use uuid::Uuid;
use yarvis_forge::github::app::InstallationAccess;
use yarvis_git::GitRunOptions;
use yarvis_git::exec::{CappedRunResult, Stopped};

use super::args::{self, PrRef};
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::attention::ingest::{
    SESSION_KEY_HEADER, SESSION_TOKEN_HEADER, session_token_matches,
};
use crate::features::factory::app_identity::{installation_token, workspace_build_ticket};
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

/// gh's output, saying where Yarvis stopped it.
fn output(result: CappedRunResult) -> ReadOutput {
    let mut stdout = result.stdout;
    match result.stopped {
        Some(Stopped::Bytes) => stdout.push_str("\n[output cut by Yarvis]\n"),
        Some(Stopped::Timeout) => stdout.push_str("\n[gh timed out; output cut by Yarvis]\n"),
        None => {}
    }
    ReadOutput {
        stdout,
        stderr: result.stderr,
        exit_code: result.exit_code,
    }
}

/// Reads a run may have going at once. Each holds up to twice
/// [`MAX_OUTPUT_BYTES`] in memory, so a builder can't pile them up.
const READS_PER_RUN: usize = 2;
/// How long a read waits for a slot before it's turned away.
const SLOT_WAIT: Duration = Duration::from_secs(5);

/// The read slots of each run with a read going or waiting.
static RUN_SLOTS: LazyLock<Mutex<HashMap<Uuid, Arc<Semaphore>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

async fn read_slot(run_id: Uuid, wait: Duration) -> Result<OwnedSemaphorePermit, ApiError> {
    let slots = {
        let mut all = RUN_SLOTS.lock().unwrap_or_else(|e| e.into_inner());
        // A run nobody holds or waits on needs no entry.
        all.retain(|_, slots| Arc::strong_count(slots) > 1);
        all.entry(run_id)
            .or_insert_with(|| Arc::new(Semaphore::new(READS_PER_RUN)))
            .clone()
    };
    match tokio::time::timeout(wait, slots.acquire_owned()).await {
        Ok(Ok(permit)) => Ok(permit),
        _ => Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            format!("at most {READS_PER_RUN} gh reads run at once for a build; try again"),
        )),
    }
}

async fn ticket_pr(db: &sqlx::PgPool, ticket_id: Uuid) -> sqlx::Result<Option<i32>> {
    sqlx::query_scalar("SELECT pr_number FROM factory_tickets WHERE id = $1")
        .bind(ticket_id)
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
    let (ticket_id, owner, repo) = workspace_build_ticket(db, workspace_id)
        .await?
        .ok_or_else(not_a_build)?;
    if body.args.len() > MAX_ARGS || body.args.iter().any(|a| a.len() > MAX_ARG_BYTES) {
        return Err(ApiError::bad_request("too many or too long arguments"));
    }
    let full_name = format!("{owner}/{repo}");
    let default_pr = ticket_pr(db, ticket_id)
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
        &format!("read:{ticket_id}"),
    )
    .await
    .map_err(|e| {
        tracing::warn!("[factory] couldn't mint a read-only token for {full_name}: {e}");
        ApiError::new(StatusCode::BAD_GATEWAY, e)
    })?;
    let _slot = read_slot(ticket_id, SLOT_WAIT).await?;
    // No working folder: these reads name the repo with `--repo` or an api
    // path, so gh never reads a clone's git config.
    let result = state
        .forge
        .read_gh(&token.token)
        .run_capped(
            gh_args,
            GitRunOptions {
                cwd: None,
                timeout: Some(GH_TIMEOUT),
                stdin: None,
            },
            MAX_OUTPUT_BYTES,
        )
        .await
        .map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(output(result)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(stopped: Option<Stopped>) -> CappedRunResult {
        CappedRunResult {
            stdout: "out\n".into(),
            stderr: String::new(),
            exit_code: 0,
            stopped,
        }
    }

    #[test]
    fn a_stopped_read_says_yarvis_cut_it() {
        assert_eq!(output(result(None)).stdout, "out\n");
        assert!(
            output(result(Some(Stopped::Bytes)))
                .stdout
                .ends_with("[output cut by Yarvis]\n")
        );
        assert!(
            output(result(Some(Stopped::Timeout)))
                .stdout
                .contains("gh timed out")
        );
    }

    #[tokio::test]
    async fn a_run_gets_two_reads_at_once_and_a_third_waits_then_is_turned_away() {
        const WAIT: Duration = Duration::from_millis(50);
        let run = Uuid::new_v4();
        let first = read_slot(run, WAIT).await.unwrap();
        let _second = read_slot(run, WAIT).await.unwrap();
        // Another run has slots of its own.
        let _other = read_slot(Uuid::new_v4(), WAIT).await.unwrap();
        let err = read_slot(run, WAIT).await.unwrap_err();
        assert_eq!(err.status, StatusCode::TOO_MANY_REQUESTS);
        drop(first);
        assert!(read_slot(run, WAIT).await.is_ok());
    }
}
