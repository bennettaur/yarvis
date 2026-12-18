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

/// Longer than the server's own `gh` timeout, so its answer arrives first.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(150);

/// How the read reaches Yarvis.
#[derive(Debug, PartialEq)]
enum Target {
    /// The session listener on loopback.
    Port(String),
    /// A locked builder's own socket, since its sandbox blocks loopback.
    Socket(std::path::PathBuf),
}

/// The connection details the core put in the terminal's environment.
struct SessionEnv {
    target: Target,
    attention_token: String,
    session_key: String,
    session_token: String,
}

fn session_env(var: impl Fn(&str) -> Option<String>) -> Option<SessionEnv> {
    let get = |name: &str| var(name).filter(|v| !v.is_empty());
    let target = match get(crate::pty::GH_SOCKET_ENV) {
        Some(socket) => Target::Socket(socket.into()),
        None => {
            let port = get("YARVIS_SIDECAR_PORT")?;
            // Digits only: the port is spliced into the URL.
            if !port.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            Target::Port(port)
        }
    };
    Some(SessionEnv {
        target,
        attention_token: get("YARVIS_ATTENTION_TOKEN")?,
        session_key: get("YARVIS_SESSION_KEY")?,
        session_token: get("YARVIS_SESSION_TOKEN")?,
    })
}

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
    // Loopback or a socket only: a proxy set in the session's environment
    // never sees the session's tokens.
    let client_builder = reqwest::Client::builder()
        .no_proxy()
        .timeout(REQUEST_TIMEOUT);
    let (url, client_builder) = match &env.target {
        Target::Port(port) => (
            format!("http://127.0.0.1:{port}/ingest/github-read"),
            client_builder,
        ),
        Target::Socket(path) => (
            "http://localhost/ingest/github-read".to_string(),
            client_builder.unix_socket(path.as_path()),
        ),
    };
    let client = match client_builder.build() {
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Every variable set, `port` as the port, and a socket only when given.
    fn env_with(port: &str, socket: Option<&str>) -> impl Fn(&str) -> Option<String> {
        let port = port.to_string();
        let socket = socket.map(str::to_string);
        move |name: &str| match name {
            "YARVIS_SIDECAR_PORT" => Some(port.clone()),
            crate::pty::GH_SOCKET_ENV => socket.clone(),
            _ => Some("x".to_string()),
        }
    }

    #[test]
    fn the_session_env_needs_every_variable_and_a_numeric_port() {
        assert_eq!(
            session_env(env_with("4321", None)).unwrap().target,
            Target::Port("4321".into())
        );
        assert!(
            session_env(|name| (name != "YARVIS_SESSION_TOKEN").then(|| "1".to_string())).is_none()
        );
        assert!(session_env(env_with("43/x", None)).is_none());
    }

    #[test]
    fn a_locked_builders_socket_wins_over_the_port() {
        assert_eq!(
            session_env(env_with("4321", Some("/s/gh.sock")))
                .unwrap()
                .target,
            Target::Socket("/s/gh.sock".into())
        );
        // With a socket the port isn't needed.
        assert!(session_env(env_with("", Some("/s/gh.sock"))).is_some());
    }
}
