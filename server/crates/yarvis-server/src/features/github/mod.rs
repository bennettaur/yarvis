//! GitHub routes, the sign-in flow and review syncing.
//! Ported from `sidecar/src/github/`.

pub mod auth_routes;
pub mod config;
pub mod pr_hooks;
pub mod reviewing;
pub mod routes;
pub mod service;
pub mod state;

pub use auth_routes::router as auth_router;
pub use routes::router;
pub use state::State;

use yarvis_forge::github::{GithubClient, create_github_client};

use crate::AppState;
use crate::features::llm::secret_or_env;

/// The saved GitHub token, else `GITHUB_TOKEN` from the server's environment
/// (the demo sets that). `Ok(None)` when neither is set. The error is the
/// secrets store's message, for the log.
pub async fn github_token(state: &AppState) -> Result<Option<String>, String> {
    let root = state.secrets.read_root_async().await?;
    Ok(secret_or_env(
        &root,
        "github_token",
        "GITHUB_TOKEN",
        |name| std::env::var(name).ok(),
    ))
}

/// A client for the configured token, sharing this process's rate-limit
/// backoff and HTTP clients. `Ok(None)` when no token is configured.
pub async fn github_client(state: &AppState) -> Result<Option<GithubClient>, String> {
    Ok(github_token(state)
        .await?
        .map(|token| create_github_client(state.forge.github_config(), &token)))
}
