//! The MCP endpoint Yarvis serves to Claude Code sessions and other MCP
//! clients, behind its own scoped token. `features/mcp` is the other side:
//! the servers Yarvis connects out to.

pub mod actions;
pub mod handler;
pub mod origin;
pub mod state;
pub mod tools;

pub use state::State;
pub use tools::{MAX_PURPOSE_CHARS, PURPOSE_FIELD};

use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Request, State as AxumState};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::{StreamableHttpServerConfig, StreamableHttpService};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

use self::actions::Backends;
use self::handler::{Caller, YarvisMcp};
use self::origin::{client_name, is_uuid_shaped, question_origin};
use crate::AppState;
use crate::features::factory::steps::{bound_step, in_flight_run_workspace, session_key_workspace};
use crate::features::workspaces::service as workspaces;

/// Identifies the server to clients, and names it in a workspace's `.mcp.json`.
pub const MCP_SERVER_NAME: &str = "yarvis";

/// Names the workspace a session belongs to; a workspace's `.mcp.json` sets
/// it. It scopes the tools to that workspace for convenience, not as a
/// boundary: the token already grants every workspace.
pub const WORKSPACE_HEADER: &str = "X-Yarvis-Workspace";

/// Advertised to clients during the handshake.
pub const MCP_SERVER_VERSION: &str = "0.1.0";

/// `/api/sidecar/api/mcp-endpoint`. Its one route, `GET /connection`, hands
/// the frontend the endpoint and token for outside clients. It is `admin`
/// even to read, since it carries the MCP token.
pub fn router() -> Router<AppState> {
    Router::new().route("/connection", get(connection_route))
}

async fn connection_route(AxumState(state): AxumState<AppState>) -> Response {
    match state.session_port.get() {
        // `no-store` also keeps the token out of compression (`crate::compression`).
        Some(port) => (
            [(header::CACHE_CONTROL, "no-store")],
            Json(connection_info(&state, port)),
        )
            .into_response(),
        None => crate::error::ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "the session listener isn't open yet",
        )
        .into_response(),
    }
}

/// What an outside client (Claude Code in a terminal Yarvis didn't start,
/// another editor) is pointed at by hand. Yarvis-launched sessions are
/// configured through their `.mcp.json`.
pub fn connection_info(state: &AppState, port: u16) -> Value {
    json!({
        "url": format!("http://127.0.0.1:{port}/mcp"),
        "token": state.session_tokens.mcp,
    })
}

/// `/mcp`, outside the device-token wall. Like attention ingest it takes its
/// own scoped token, so a session can call its tools without holding a
/// device token.
pub fn endpoint_router() -> Router<AppState> {
    endpoint_router_with(Backends::live())
}

/// [`endpoint_router`] with its workspace actions supplied, for tests.
pub fn endpoint_router_with(backends: Backends) -> Router<AppState> {
    let config = StreamableHttpServerConfig::default()
        // Stateless: no session ids, and every request gets a fresh handler,
        // so two clients that both start at id 1 can't collide.
        .with_legacy_session_mode(false)
        // Streamed rather than one JSON body, so the reply's headers go out at
        // once: Claude Code gives up on an HTTP tool call whose first byte
        // takes over a minute, and `ask_user` waits far longer than that.
        .with_json_response(false)
        // A page can resolve a name it controls to 127.0.0.1 and reach a
        // loopback port, so the Host must name loopback itself. Everything
        // Yarvis hands out addresses `127.0.0.1`; a client that typed
        // `localhost` sends that name whichever family it resolved.
        .with_allowed_hosts(["127.0.0.1", "localhost"]);
    let handler = YarvisMcp { backends };
    let service = StreamableHttpService::new(
        move || Ok(handler.clone()),
        Arc::new(NeverSessionManager::default()),
        config,
    );
    Router::new().route(
        "/",
        post(move |state: AxumState<AppState>, request: Request| {
            let service = service.clone();
            async move { serve(state, request, service).await }
        })
        // No server-initiated stream and no sessions to end: the spec's
        // answer to both is 405, which clients read as "POST-only server".
        .get(method_not_allowed)
        .delete(method_not_allowed),
    )
}

type McpService = StreamableHttpService<YarvisMcp, NeverSessionManager>;

async fn serve(
    AxumState(state): AxumState<AppState>,
    mut request: Request,
    service: McpService,
) -> Response {
    if let Err(response) = authorize(&state, &request) {
        return response;
    }
    if state.db.pool().is_err() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "database not configured" })),
        )
            .into_response();
    }
    let headers = request.headers();
    let workspace_header = headers
        .get(WORKSPACE_HEADER)
        .and_then(|v| v.to_str().ok())
        .filter(|v| is_uuid_shaped(v));
    let origin = question_origin(headers, &state.session_tokens.signing_key);
    let client_name = client_name(headers);
    let proven_terminal =
        origin.session_key.is_some() && origin.workspace_id.as_deref() == workspace_header;
    // The step comes from the verified session key alone: nothing the
    // session sends says which step it is on.
    let factory_step = match (&origin.session_key, state.db.pool()) {
        (Some(key), Ok(db)) => match bound_step(db, key).await {
            Ok(step) => step,
            Err(e) => {
                tracing::warn!("[mcp] couldn't read the caller's factory step: {e}");
                None
            }
        },
        _ => None,
    };
    // A terminal of a run in flight keeps its tool limits between steps. Both
    // the verified session key's workspace and the header's count, since
    // this only hides tools.
    let factory_run_private = match state.db.pool() {
        Ok(db) => {
            let ids: Vec<Uuid> = origin
                .session_key
                .as_deref()
                .and_then(session_key_workspace)
                .into_iter()
                .chain(workspace_header.and_then(|v| Uuid::parse_str(v).ok()))
                .collect();
            match in_flight_run_workspace(db, &ids).await {
                Ok(private) => private,
                Err(e) => {
                    tracing::warn!("[mcp] couldn't read the caller's factory run: {e}");
                    // Unknown counts as a public repo's run, the stricter case.
                    (!ids.is_empty()).then_some(false)
                }
            }
        }
        Err(_) => None,
    };
    let workspace_id = workspace_header.and_then(|v| Uuid::parse_str(v).ok());
    // Unknown counts as a container build's: it only hides tools.
    let code_in_container = match (workspace_id, state.db.pool()) {
        (None, _) => false,
        (Some(id), Ok(db)) => workspaces::code_in_container(db, id)
            .await
            .unwrap_or_else(|e| {
                tracing::warn!("[mcp] couldn't read the caller's workspace: {e}");
                true
            }),
        (Some(_), Err(e)) => {
            tracing::warn!("[mcp] couldn't read the caller's workspace: {e}");
            true
        }
    };
    let caller = Caller {
        workspace_id,
        code_in_container,
        client_name,
        origin,
        proven_terminal,
        factory_step,
        factory_run_private,
        state,
    };
    request.extensions_mut().insert(caller);
    match service.oneshot(request).await {
        Ok(response) => response.map(Body::new),
        Err(never) => match never {},
    }
}

/// Only the endpoint's own token: a device token or another scoped token is
/// refused like no token at all.
#[allow(clippy::result_large_err)]
fn authorize(state: &AppState, request: &Request) -> Result<(), Response> {
    let presented = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    match presented {
        Some(token) if same_secret(token.as_bytes(), state.session_tokens.mcp.as_bytes()) => Ok(()),
        _ => Err((
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"))],
            "Unauthorized",
        )
            .into_response()),
    }
}

fn same_secret(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

async fn method_not_allowed(AxumState(state): AxumState<AppState>, request: Request) -> Response {
    if let Err(response) = authorize(&state, &request) {
        return response;
    }
    (
        StatusCode::METHOD_NOT_ALLOWED,
        [(header::ALLOW, HeaderValue::from_static("POST"))],
        Json(json!({
            "jsonrpc": "2.0",
            "error": {
                "code": -32000,
                "message": "Method not allowed: this MCP endpoint accepts POST only",
            },
            "id": null,
        })),
    )
        .into_response()
}
