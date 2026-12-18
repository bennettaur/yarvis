//! The second listener, on `127.0.0.1` and a port the OS picks, for what
//! agent sessions, their hooks, the channel relay and the browser host call:
//! `/ingest/*`, `/mcp` and `/browser/*` ([`crate::features::session_router`]).
//! Each of those routes takes its own scoped token rather than a device
//! token, so none of them is served on the main listener, which may face the
//! network.
//!
//! Sessions find it through [`PORT_ENV`].

use std::sync::Arc;
use std::sync::atomic::{AtomicU16, Ordering};

use axum::Router;
use axum::extract::Request;
use axum::http::header;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use tokio::net::TcpListener;

use crate::AppState;
use crate::error::ApiError;

/// Carries the listener's port into each session, for the hooks, `.mcp.json`
/// and the channel relay to read.
pub const PORT_ENV: &str = "YARVIS_SERVER_PORT";

/// Set alongside [`PORT_ENV`] because a workspace's `.mcp.json` and hooks can
/// still name it until the workspace is provisioned again.
pub const LEGACY_PORT_ENV: &str = "YARVIS_SIDECAR_PORT";

/// The session listener's port, or none until it binds.
#[derive(Clone, Default)]
pub struct SessionPort(Arc<AtomicU16>);

impl SessionPort {
    pub fn get(&self) -> Option<u16> {
        match self.0.load(Ordering::SeqCst) {
            0 => None,
            port => Some(port),
        }
    }

    pub fn set(&self, port: u16) {
        self.0.store(port, Ordering::SeqCst);
    }
}

/// Binds the listener and records its port in `state.session_port`, so
/// sessions spawned from now on are given it.
pub async fn bind(state: &AppState) -> std::io::Result<TcpListener> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    state.session_port.set(listener.local_addr()?.port());
    Ok(listener)
}

/// The session routes, behind a check that the `Host` names loopback: a page
/// can point a name it controls at 127.0.0.1 and reach a loopback port from
/// the user's browser.
pub fn app(state: AppState) -> Router {
    crate::features::session_router(&state)
        .layer(axum::middleware::from_fn(loopback_host))
        .with_state(state)
}

async fn loopback_host(request: Request, next: Next) -> Response {
    let host = request
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .or_else(|| request.uri().authority().map(|a| a.as_str()))
        .unwrap_or("");
    if !is_loopback_host(host) {
        return ApiError::forbidden("unknown host").into_response();
    }
    next.run(request).await
}

/// `127.0.0.1` or `localhost`, with or without a port.
fn is_loopback_host(host: &str) -> bool {
    let name = match host.rsplit_once(':') {
        Some((name, port)) if port.chars().all(|c| c.is_ascii_digit()) => name,
        _ => host,
    };
    name == "127.0.0.1" || name.eq_ignore_ascii_case("localhost")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_loopback_names_are_accepted() {
        for ok in ["127.0.0.1", "127.0.0.1:4321", "localhost:4321", "LOCALHOST"] {
            assert!(is_loopback_host(ok), "{ok}");
        }
        for bad in [
            "",
            "evil.example",
            "evil.example:4321",
            "127.0.0.1.evil.example",
        ] {
            assert!(!is_loopback_host(bad), "{bad}");
        }
    }
}
