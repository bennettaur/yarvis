//! `yarvis-server github-read <gh args>`: what a builder's `gh` runs. It sends
//! the arguments to the session listener's `/ingest/github-read` with the
//! terminal's session token and prints what the server's `gh` printed. It
//! holds no GitHub token and never runs a `gh` of its own.

use std::io::Write;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};

use super::args::ALLOWED_COMMANDS;
use crate::features::attention::ingest::{SESSION_KEY_HEADER, SESSION_TOKEN_HEADER};
use crate::features::factory::app_identity::credential::session_env;

/// Longer than the server's own `gh` timeout, so its answer arrives first.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(150);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReadOutput {
    stdout: String,
    stderr: String,
    exit_code: i32,
}

/// Runs the read and returns `gh`'s exit code, or 1 when Yarvis refused it
/// or couldn't be reached.
pub async fn run() -> i32 {
    let args: Vec<String> = std::env::args().skip(2).collect();
    let Some(env) = session_env(|name| std::env::var(name).ok()) else {
        eprintln!("gh (Yarvis): this gh works only inside a Yarvis factory build session");
        return 1;
    };
    let url = format!("http://127.0.0.1:{}/ingest/github-read", env.port);
    // Loopback only: a proxy set in the session's environment never sees
    // the session's tokens.
    let client = match reqwest::Client::builder()
        .no_proxy()
        .timeout(REQUEST_TIMEOUT)
        .build()
    {
        Ok(client) => client,
        Err(e) => {
            eprintln!("gh (Yarvis): couldn't reach Yarvis: {e}");
            return 1;
        }
    };
    let response = match client
        .post(url)
        .header("authorization", format!("Bearer {}", env.attention_token))
        .header(SESSION_KEY_HEADER, &env.session_key)
        .header(SESSION_TOKEN_HEADER, &env.session_token)
        .json(&json!({ "args": args }))
        .send()
        .await
    {
        Ok(response) => response,
        Err(e) => {
            eprintln!("gh (Yarvis): couldn't reach Yarvis: {e}");
            return 1;
        }
    };
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    if !status.is_success() {
        let why = serde_json::from_str::<Value>(&body)
            .ok()
            .and_then(|v| v["error"].as_str().map(str::to_string))
            .unwrap_or(body);
        eprintln!("{why}");
        if status == reqwest::StatusCode::BAD_REQUEST && !why.contains(ALLOWED_COMMANDS) {
            eprintln!("gh (Yarvis): what works here: {ALLOWED_COMMANDS}");
        }
        return 1;
    }
    let Ok(output) = serde_json::from_str::<ReadOutput>(&body) else {
        eprintln!("gh (Yarvis): Yarvis's answer wasn't readable");
        return 1;
    };
    let _ = std::io::stdout().write_all(output.stdout.as_bytes());
    let _ = std::io::stderr().write_all(output.stderr.as_bytes());
    output.exit_code
}
