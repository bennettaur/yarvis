//! Who may call which feature route. Every route under `/api/sidecar/api`
//! (and `/api/sidecar/health`) goes through [`native_guard`]: it checks the
//! path, asks the device for the scope [`SCOPE_RULES`] names, puts the device
//! in the request's extensions, and ends a response still streaming when its
//! device is revoked.
//!
//! `GET`/`HEAD` need `read` and other methods `chat`, except for the routes
//! in [`SCOPE_RULES`]: those that change what the server or its agents may do
//! need `admin`, and those that answer an approval need `approve`.
//!
//! The routes keep the `/api/sidecar/api` prefix so existing clients, the
//! native apps included, keep working.

use axum::body::Body;
use axum::extract::{FromRequestParts, Request, State};
use axum::http::request::Parts;
use axum::http::{Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use tokio::sync::broadcast;

use crate::AppState;
use crate::auth::{Admin, Approve, Authed, Chat, DeviceContext, Read, Scope, Terminal};
use crate::error::ApiError;

/// Which methods a [`SCOPE_RULES`] entry covers.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Methods {
    /// Anything but `GET` and `HEAD`.
    Writes,
    All,
}

/// Feature routes that need more than the default scope, matched by path
/// segment (`*` is any one segment) on the path and everything below it. The
/// first match wins, so the narrow exceptions come before their prefixes.
///
/// `terminal`: saving a file into a worktree, which is raw shell access by
/// another name (a planted hook runs as the server's user), and filling a
/// worktree's env file from 1Password, which a chat bot's token mustn't reach. Starting workspaces and driving their agent sessions is `chat`,
/// since that is what a chat device is for.
///
/// `admin`: routes that change what the server or its agents may do: MCP
/// servers (a stdio server is a command the server runs), LLM providers and
/// model choices, the settings sections the features own, credentials (the
/// GitHub sign-in stores a token), standing consent for tools, scheduled job
/// and specialist definitions, and registered repos with their setup scripts.
/// The MCP endpoint's connection info carries the MCP token, so even reading
/// it is `admin`. So is the Google consent URL: its `state` lets whoever holds
/// it connect their own Google account through the unauthenticated callback.
///
/// `approve`: answers to tool approvals, permission prompts and agent
/// questions, signed approvals of pull requests, a merge past a branch's
/// rules, marking a PR safe to ship, and the grant that lets a PR's setup
/// script run.
const SCOPE_RULES: &[(&str, Methods, Scope)] = &[
    ("/api/mcp-endpoint/connection", Methods::All, Scope::Admin),
    ("/api/mcp/tools/search", Methods::Writes, Scope::Chat),
    ("/api/jobs/agent-jobs/*/run", Methods::Writes, Scope::Chat),
    (
        "/api/workspaces/*/repos/*/file",
        Methods::Writes,
        Scope::Terminal,
    ),
    (
        "/api/workspaces/*/repos/*/env",
        Methods::Writes,
        Scope::Terminal,
    ),
    ("/api/chat/approvals", Methods::Writes, Scope::Approve),
    (
        "/api/attention/permissions",
        Methods::Writes,
        Scope::Approve,
    ),
    ("/api/questions", Methods::Writes, Scope::Approve),
    ("/api/heads-down/questions", Methods::Writes, Scope::Approve),
    // Answering a factory request is answering an agent's question.
    ("/api/factory/requests", Methods::Writes, Scope::Approve),
    ("/api/signed-approvals", Methods::Writes, Scope::Approve),
    (
        "/api/github/pr/*/*/*/merge-bypass",
        Methods::Writes,
        Scope::Approve,
    ),
    // The mark lets heads-down mode merge the PR and have its session deploy it, without asking.
    (
        "/api/work-streams/*/safe-to-ship",
        Methods::Writes,
        Scope::Approve,
    ),
    (
        "/api/review-workspaces/*/prs/*/setup",
        Methods::Writes,
        Scope::Approve,
    ),
    ("/api/custom-providers", Methods::Writes, Scope::Admin),
    ("/api/model-catalog", Methods::Writes, Scope::Admin),
    ("/api/complexity-models", Methods::Writes, Scope::Admin),
    ("/api/decision-model", Methods::Writes, Scope::Admin),
    ("/api/pr-models", Methods::Writes, Scope::Admin),
    (
        "/api/mutation-testing-config",
        Methods::Writes,
        Scope::Admin,
    ),
    ("/api/mcp", Methods::Writes, Scope::Admin),
    ("/api/github/config", Methods::Writes, Scope::Admin),
    ("/api/github-auth", Methods::Writes, Scope::Admin),
    ("/api/calendar/disconnect", Methods::Writes, Scope::Admin),
    ("/api/calendar/auth-url", Methods::All, Scope::Admin),
    (
        "/api/memory/embeddings/config",
        Methods::Writes,
        Scope::Admin,
    ),
    ("/api/chat/config", Methods::Writes, Scope::Admin),
    ("/api/wip/config", Methods::Writes, Scope::Admin),
    ("/api/factory/config", Methods::Writes, Scope::Admin),
    // A build's output is the repo's own build log.
    (
        "/api/factory/containers/base/output",
        Methods::All,
        Scope::Admin,
    ),
    (
        "/api/factory/containers/repos/*/output",
        Methods::All,
        Scope::Admin,
    ),
    // A rebuild runs the repo's container setup script and spends minutes of CPU.
    ("/api/factory/containers", Methods::Writes, Scope::Admin),
    // Spends the user's GitHub token on a lookup only the line editor needs.
    ("/api/factory/github-user-id", Methods::All, Scope::Admin),
    ("/api/offload/config", Methods::Writes, Scope::Admin),
    ("/api/voice/config", Methods::Writes, Scope::Admin),
    ("/api/voice/server", Methods::Writes, Scope::Admin),
    ("/api/jobs/config", Methods::Writes, Scope::Admin),
    ("/api/jobs/agent-jobs", Methods::Writes, Scope::Admin),
    (
        "/api/revert-investigations/settings",
        Methods::Writes,
        Scope::Admin,
    ),
    (
        "/api/verification-reports/settings",
        Methods::Writes,
        Scope::Admin,
    ),
    ("/api/heads-down/config", Methods::Writes, Scope::Admin),
    ("/api/review-prep/config", Methods::Writes, Scope::Admin),
    (
        "/api/heads-down/allowed-tools",
        Methods::Writes,
        Scope::Admin,
    ),
    ("/api/heads-down/routines", Methods::Writes, Scope::Admin),
    ("/api/keep-awake/config", Methods::Writes, Scope::Admin),
    ("/api/browser-history", Methods::Writes, Scope::Admin),
    ("/api/specialists", Methods::Writes, Scope::Admin),
    // Accepting a suggested specialist writes its file.
    ("/api/improvements", Methods::Writes, Scope::Admin),
    // Repo playbooks reach unattended factory builders unfenced, so writes stay admin.
    ("/api/repos", Methods::Writes, Scope::Admin),
    // Accepting a plan registers repos with their playbooks and approves criteria.
    (
        "/api/factory/shaping/*/accept",
        Methods::Writes,
        Scope::Admin,
    ),
    // Deletes build folders. Only caches of finished workspaces, but still
    // the one route that removes files in bulk.
    ("/api/workspaces/disk", Methods::Writes, Scope::Admin),
];

/// The scope a request to `path` (no query) needs.
fn required_scope(method: &Method, path: &str) -> Scope {
    let read = matches!(*method, Method::GET | Method::HEAD);
    let rule = SCOPE_RULES.iter().find(|(pattern, methods, _)| {
        (*methods == Methods::All || !read) && path_matches(pattern, path)
    });
    match rule {
        Some((_, _, scope)) => *scope,
        None if read => Scope::Read,
        None => Scope::Chat,
    }
}

/// Whether `path` is `pattern` or below it, segment by segment.
fn path_matches(pattern: &str, path: &str) -> bool {
    let mut segments = path.split('/');
    pattern.split('/').all(|want| {
        segments
            .next()
            .is_some_and(|got| want == "*" || want == got)
    })
}

/// The path the scope rules match for `uri`: `/api/sidecar` dropped and each
/// segment decoded, since the router decodes the path before routing
/// (`/api/%77orkspaces` reaches `/api/workspaces`). `None` for a path clients
/// may not reach: only `/health` and the paths under `/api/` are served, and
/// dot segments and encoded slashes or backslashes are refused, so every path
/// is matched against [`SCOPE_RULES`] the way it will be routed.
fn api_path(uri: &Uri) -> Option<String> {
    let rest = uri.path().strip_prefix("/api/sidecar")?;
    let allowed = rest == "/health" || rest.starts_with("/api/");
    if !allowed || rest.contains("//") {
        return None;
    }
    decoded_path(rest)
}

/// The device-token and scope check in front of every feature route
/// (`crate::features`): it refuses a path clients may not reach, asks the
/// device for the scope the route needs, and ends a response still streaming
/// when its device is revoked.
/// Handlers read the device from the request's `DeviceContext` extension. No
/// feature route serves a WebSocket; one that does needs the first-message
/// authentication [`crate::auth::authenticate_ws`] does.
pub async fn native_guard(
    State(state): State<AppState>,
    request: Request,
    next: axum::middleware::Next,
) -> Response {
    let (mut parts, body) = request.into_parts();
    // Nesting strips `/api/sidecar/api` from `parts.uri`; the rules match the
    // whole path.
    let uri = parts
        .extensions
        .get::<axum::extract::OriginalUri>()
        .map_or_else(|| parts.uri.clone(), |original| original.0.clone());
    let Some(path) = api_path(&uri) else {
        return ApiError::not_found().into_response();
    };
    // Subscribed before the token is checked, so a revocation that lands in
    // between still ends the response.
    let revoked = state.auth.subscribe_revocations();
    let scope = required_scope(&parts.method, &path);
    let device = match authorize(&mut parts, &state, scope).await {
        Ok(device) => device,
        Err(e) => return e.into_response(),
    };
    let device_id = device.device_id.clone();
    parts.extensions.insert(device);
    let mut response = next.run(Request::from_parts(parts, body)).await;
    demote_downstream_unauthorized(response.status_mut(), &path);
    // A body of known size was produced in full before `next.run` returned,
    // so there is nothing left to cut off, and keeping it whole keeps its
    // `Content-Length`.
    if axum::body::HttpBody::size_hint(response.body())
        .exact()
        .is_some()
    {
        return response;
    }
    let (parts, body) = response.into_parts();
    let body = body
        .into_data_stream()
        .take_until(until_revoked(revoked, device_id));
    Response::from_parts(parts, Body::from_stream(body))
}

/// Turns a 401 from behind the device check into a 502, keeping the body and
/// its explanation. The device was already accepted by then, so the 401 is
/// about something downstream (GitHub rejecting its token, say). Clients sign
/// out on any 401, so passing it through would lock the user out of everything.
fn demote_downstream_unauthorized(status: &mut StatusCode, path: &str) {
    if *status == StatusCode::UNAUTHORIZED {
        tracing::warn!("feature route {path:?} answered 401; reporting 502");
        *status = StatusCode::BAD_GATEWAY;
    }
}

async fn authorize(
    parts: &mut Parts,
    state: &AppState,
    scope: Scope,
) -> Result<DeviceContext, ApiError> {
    Ok(match scope {
        Scope::Read => {
            Authed::<Read>::from_request_parts(parts, state)
                .await?
                .device
        }
        Scope::Chat => {
            Authed::<Chat>::from_request_parts(parts, state)
                .await?
                .device
        }
        Scope::Terminal => {
            Authed::<Terminal>::from_request_parts(parts, state)
                .await?
                .device
        }
        Scope::Approve => {
            Authed::<Approve>::from_request_parts(parts, state)
                .await?
                .device
        }
        Scope::Admin => {
            Authed::<Admin>::from_request_parts(parts, state)
                .await?
                .device
        }
    })
}

/// Resolves once `device_id` is revoked. A lagged receiver may have missed the
/// revocation, so it resolves then too.
async fn until_revoked(mut revoked: broadcast::Receiver<String>, device_id: String) {
    loop {
        match revoked.recv().await {
            Ok(id) if id == device_id => return,
            Ok(_) => {}
            Err(broadcast::error::RecvError::Lagged(_)) => return,
            Err(broadcast::error::RecvError::Closed) => std::future::pending().await,
        }
    }
}

/// `path` with each segment percent-decoded, or `None` for an encoding that
/// isn't valid UTF-8, a dot segment, or a separator hidden inside a segment.
fn decoded_path(path: &str) -> Option<String> {
    let segments = path
        .split('/')
        .map(|segment| {
            let decoded = percent_decode(segment)?;
            let hidden_separator = decoded.contains('/') || decoded.contains('\\');
            (!hidden_separator && decoded != "." && decoded != "..").then_some(decoded)
        })
        .collect::<Option<Vec<_>>>()?;
    Some(segments.join("/"))
}

fn percent_decode(segment: &str) -> Option<String> {
    let bytes = segment.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_downstream_401_becomes_a_502() {
        let demoted = |mut status: StatusCode| {
            demote_downstream_unauthorized(&mut status, "/api/github/viewer");
            status
        };
        assert_eq!(demoted(StatusCode::UNAUTHORIZED), StatusCode::BAD_GATEWAY);
        for kept in [StatusCode::OK, StatusCode::FORBIDDEN, StatusCode::NOT_FOUND] {
            assert_eq!(demoted(kept), kept);
        }
    }

    fn path(uri: &str) -> Option<String> {
        api_path(&uri.parse().unwrap())
    }

    #[test]
    fn the_prefix_and_query_are_dropped() {
        assert_eq!(
            path("/api/sidecar/api/status").as_deref(),
            Some("/api/status")
        );
        assert_eq!(
            path("/api/sidecar/api/chat/threads?limit=5").as_deref(),
            Some("/api/chat/threads")
        );
        assert_eq!(path("/api/sidecar/health").as_deref(), Some("/health"));
    }

    /// Those routes take their own scoped tokens and are served on the
    /// session listener only.
    #[test]
    fn routes_outside_the_device_wall_are_not_guarded_paths() {
        for uri in [
            "/api/sidecar/mcp",
            "/api/sidecar/ingest/permission",
            "/api/sidecar/browser/next",
            "/api/sidecar/oauth/google/callback",
            "/api/sidecar/healthz",
            "/api/sidecar/",
            "/api/sidecar",
        ] {
            assert_eq!(path(uri), None, "{uri}");
        }
    }

    #[test]
    fn dot_segments_cannot_climb_out_of_the_api() {
        for uri in [
            "/api/sidecar/api/../mcp",
            "/api/sidecar/api/%2e%2e/mcp",
            "/api/sidecar/api/%2E%2e/ingest",
            "/api/sidecar/api/./status",
            "/api/sidecar/api/..\\mcp",
        ] {
            assert_eq!(path(uri), None, "{uri}");
        }
    }

    #[test]
    fn encoded_separators_and_empty_segments_are_refused() {
        for uri in [
            "/api/sidecar/api/x%2f..%2fmcp",
            "/api/sidecar/api/x%2F..",
            "/api/sidecar/api/x%5c..%5cmcp",
            "/api/sidecar/api//mcp",
        ] {
            assert_eq!(path(uri), None, "{uri}");
        }
    }

    #[test]
    fn reads_and_writes_get_the_default_scopes() {
        assert_eq!(
            required_scope(&Method::GET, "/api/chat/threads"),
            Scope::Read
        );
        assert_eq!(
            required_scope(&Method::HEAD, "/api/chat/threads"),
            Scope::Read
        );
        assert_eq!(required_scope(&Method::POST, "/api/chat"), Scope::Chat);
        assert_eq!(required_scope(&Method::DELETE, "/api/todos/1"), Scope::Chat);
        assert_eq!(required_scope(&Method::GET, "/health"), Scope::Read);
    }

    /// A stdio MCP server is a command the server runs, and the GitHub
    /// sign-in stores a token, so neither is a chat device's to change.
    #[test]
    fn routes_that_change_what_the_server_may_do_need_admin() {
        for (method, path) in [
            (Method::POST, "/api/mcp/servers"),
            (Method::PATCH, "/api/mcp/servers/abc"),
            (Method::PATCH, "/api/mcp/tools/abc"),
            (Method::POST, "/api/custom-providers"),
            (Method::PUT, "/api/model-catalog"),
            (Method::POST, "/api/github-auth/device"),
            (Method::PUT, "/api/github/config"),
            (Method::POST, "/api/repos"),
            (Method::POST, "/api/factory/shaping/abc/accept"),
            (Method::POST, "/api/jobs/agent-jobs"),
            (Method::PUT, "/api/heads-down/allowed-tools/x"),
            (Method::POST, "/api/voice/server/start"),
            (Method::GET, "/api/mcp-endpoint/connection"),
            (Method::GET, "/api/calendar/auth-url"),
            (Method::PUT, "/api/revert-investigations/settings"),
            (Method::PUT, "/api/verification-reports/settings"),
            (Method::PATCH, "/api/review-prep/config"),
            (Method::PUT, "/api/factory/config"),
        ] {
            assert_eq!(
                required_scope(&method, path),
                Scope::Admin,
                "{method} {path}"
            );
        }
        // Reading these stays `read`.
        assert_eq!(
            required_scope(&Method::GET, "/api/mcp/servers"),
            Scope::Read
        );
        assert_eq!(required_scope(&Method::GET, "/api/repos"), Scope::Read);
        // Starting and dismissing an investigation stay `chat`.
        assert_eq!(
            required_scope(&Method::POST, "/api/revert-investigations/x/start"),
            Scope::Chat
        );
    }

    #[test]
    fn answering_an_approval_needs_approve() {
        for path in [
            "/api/chat/approvals/call-1",
            "/api/attention/permissions/p1",
            "/api/questions/q1/answer",
            "/api/heads-down/questions/q1/dismiss",
            "/api/factory/requests/r1/answer",
            "/api/review-workspaces/w1/prs/p1/setup",
            "/api/github/pr/o/r/7/merge-bypass",
            "/api/work-streams/s1/safe-to-ship",
        ] {
            assert_eq!(
                required_scope(&Method::POST, path),
                Scope::Approve,
                "{path}"
            );
        }
    }

    /// The narrow exceptions sit before the prefixes they carve out of.
    #[test]
    fn exceptions_inside_admin_prefixes_stay_chat() {
        assert_eq!(
            required_scope(&Method::POST, "/api/mcp/tools/search"),
            Scope::Chat
        );
        assert_eq!(
            required_scope(&Method::POST, "/api/jobs/agent-jobs/j1/run"),
            Scope::Chat
        );
        assert_eq!(
            required_scope(&Method::PUT, "/api/jobs/agent-jobs/j1"),
            Scope::Admin
        );
        // A prefix only matches whole segments.
        assert_eq!(required_scope(&Method::POST, "/api/mcpx"), Scope::Chat);
    }

    /// Saving into a worktree is a shell by another name; the rest of the
    /// workspace routes, starting one and driving its agent included, are what
    /// a chat device is for.
    #[test]
    fn only_writing_a_worktree_file_needs_terminal() {
        for method in [Method::POST, Method::DELETE] {
            assert_eq!(
                required_scope(&method, "/api/workspaces/w1/repos/r1/env"),
                Scope::Terminal
            );
        }
        assert_eq!(
            required_scope(&Method::PUT, "/api/workspaces/w1/repos/r1/file"),
            Scope::Terminal
        );
        assert_eq!(
            required_scope(&Method::GET, "/api/workspaces/w1/repos/r1/file"),
            Scope::Read
        );
        for (method, path) in [
            (Method::POST, "/api/workspaces"),
            (Method::POST, "/api/workspaces/w1/provision"),
            (Method::POST, "/api/workspaces/w1/repos/r1/stack/merge"),
            (Method::POST, "/api/workspaces/w1/review-comments"),
            (Method::POST, "/api/workspaces/w1/archive"),
            (Method::POST, "/api/review-workspaces/w1/claude-session"),
            (
                Method::POST,
                "/api/review-workspaces/w1/prs/p1/prevention/start",
            ),
            (Method::POST, "/api/pr/resolve-conflicts"),
            (Method::POST, "/api/issues/github/start-work"),
            (Method::POST, "/api/heads-down/messages"),
            (Method::DELETE, "/api/heads-down/messages/m1"),
        ] {
            assert_eq!(required_scope(&method, path), Scope::Chat, "{path}");
        }
    }

    /// The router decodes the path before routing, so an encoded
    /// letter must not slip a request past its rule.
    #[test]
    fn rules_match_the_decoded_path() {
        assert_eq!(
            decoded_path("/api/%77orkspaces/w1/repos/r1/file").as_deref(),
            Some("/api/workspaces/w1/repos/r1/file")
        );
        assert_eq!(
            decoded_path("/api/%6dcp/servers").as_deref(),
            Some("/api/mcp/servers")
        );
        // Bad encodings, hidden separators and dot segments are refused.
        for bad in [
            "/api/x%zz",
            "/api/x%e2",
            "/api/a%2fb",
            "/api/a%5Cb",
            "/api/%2e%2e/x",
            "/api/./x",
        ] {
            assert_eq!(decoded_path(bad), None, "{bad}");
        }
    }

    /// A rule holds only if the route it names sits behind `native_guard`.
    /// This sends every rule's path, and a path under it, to the mounted app
    /// from a device holding every scope but the one the rule asks for. A path
    /// no route serves answers 404 before the guard runs; anything other than
    /// 403 or 404 means a route answered without the guard. Each rule must be
    /// refused at least once, so none passes on 404s alone.
    #[tokio::test]
    async fn every_scope_rule_holds_on_the_mounted_app() {
        use axum::http::header::{AUTHORIZATION, HOST};
        use tower::ServiceExt;

        let store = crate::store::testing::store().await;
        let state = crate::testing::state(crate::config::Config::default(), store.clone());
        for (pattern, methods, scope) in SCOPE_RULES {
            let others: Vec<Scope> = Scope::ALL.into_iter().filter(|s| s != scope).collect();
            let (_, token) = crate::auth::create_device(&store, "scoped", "token", &others, None)
                .await
                .unwrap();
            let base = pattern.replace('*', "x");
            let methods: &[Method] = match methods {
                Methods::All => &[Method::GET, Method::POST],
                Methods::Writes => &[Method::POST, Method::PUT, Method::PATCH, Method::DELETE],
            };
            let mut refused = 0;
            // `/api/mcp` is a prefix only; its routes sit a level down.
            let deeper = if base == "/api/mcp" {
                "/api/mcp/servers".to_string()
            } else {
                format!("{base}/x")
            };
            for path in [base.clone(), deeper] {
                for method in methods {
                    let request = Request::builder()
                        .method(method.clone())
                        .uri(format!("/api/sidecar{path}"))
                        .header(HOST, "localhost")
                        .header("content-type", "application/json")
                        .header(AUTHORIZATION, format!("Bearer {token}"))
                        .body(Body::from("{}"))
                        .unwrap();
                    let status = crate::app(state.clone())
                        .oneshot(request)
                        .await
                        .unwrap()
                        .status();
                    assert!(
                        matches!(status, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
                        "{method} {path} without {} answered {status}",
                        scope.as_str()
                    );
                    refused += usize::from(status == StatusCode::FORBIDDEN);
                }
            }
            assert!(refused > 0, "no route under {pattern} was refused");
        }
    }

    /// A feature route that answers 401 because a provider refused its token
    /// must not reach the client as a 401, which every client reads as "sign
    /// in again".
    #[tokio::test]
    async fn a_feature_route_401_reaches_the_client_as_a_502_with_its_body() {
        use axum::http::header::AUTHORIZATION;
        use tower::ServiceExt;

        let store = crate::store::testing::store().await;
        let state = crate::testing::state(crate::config::Config::default(), store.clone());
        let features = axum::Router::new()
            .route(
                "/github/viewer",
                axum::routing::get(|| async {
                    (
                        StatusCode::UNAUTHORIZED,
                        axum::Json(serde_json::json!({
                            "error": "GitHub rejected the token.",
                            "reason": "unauthorized",
                        })),
                    )
                }),
            )
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                native_guard,
            ));
        let app = axum::Router::new()
            .nest("/api/sidecar/api", features)
            .with_state(state);
        let (_, token) =
            crate::auth::create_device(&store, "reader", "token", &[Scope::Read], None)
                .await
                .unwrap();
        let send = |bearer: String| {
            let request = Request::builder()
                .uri("/api/sidecar/api/github/viewer")
                .header(AUTHORIZATION, format!("Bearer {bearer}"))
                .body(Body::empty())
                .unwrap();
            app.clone().oneshot(request)
        };

        let response = send(token).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["reason"], "unauthorized");
        assert_eq!(body["error"], "GitHub rejected the token.");

        // A token the server doesn't know is still this device's 401.
        let response = send("not-a-token".into()).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn allowing_tools_needs_admin() {
        for (method, path) in [
            (Method::PUT, "/api/mcp/tools/consent"),
            (Method::PUT, "/api/mcp/tools/risk"),
            (Method::PUT, "/api/mcp/servers/s/trust"),
            (Method::PATCH, "/api/mcp/tools/mcp:s:t"),
        ] {
            assert_eq!(required_scope(&method, path), Scope::Admin);
        }
    }

    #[test]
    fn looking_up_a_github_user_id_needs_admin() {
        assert_eq!(
            required_scope(&Method::GET, "/api/factory/github-user-id"),
            Scope::Admin
        );
        assert_eq!(
            required_scope(&Method::GET, "/api/factory/feed-skips"),
            Scope::Read
        );
    }
}
