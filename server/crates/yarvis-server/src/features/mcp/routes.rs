//! MCP server and tool registry routes, and the OAuth callback.

use std::sync::atomic::Ordering;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use yarvis_llm::url_safety::{OutboundUrlOptions, validate_outbound_url};

use super::service::{
    AuthorizeError, McpServerInput, McpServerUpdate, RefreshResult, ServerChangeError, Transport,
    begin_authorization, complete_authorization, create_mcp_server, delete_mcp_server,
    get_mcp_server, list_mcp_servers, oauth_provider_for, refresh_server, revoke_authorization,
    update_mcp_server,
};
use super::trust::{McpServerView, set_server_trust, view, with_trust};
use super::{done_page, oauth_error_code};
use crate::AppState;
use crate::custom_providers::validate_header_name;
use crate::error::{ApiError, ApiResult};
use crate::features::agent_tools::registry::sync_builtins;
use crate::features::agent_tools::store::{
    ConsentChange, ConsentOutcome, ManagedTool, RatedTool, RegistryHit, RegistryTool, SeenTool,
    ToolApproval, ToolSettings, get_managed_tool, list_managed_tools, search_registry_in,
    set_tool_settings, set_tools_consent, set_tools_risk,
};
use crate::features::chat::tool_family::ToolPolicy;
use crate::features::memory::embedder::choose_embedder;
use crate::features::{MAX_CALLBACK_QUERY, Patch, json_body};

const MAX_URL_LEN: usize = 2048;
const MAX_SCOPE_LEN: usize = 512;
const MAX_SEARCH_LIMIT: i64 = 50;
const MAX_CONSENT_TOOLS: usize = 1000;

/// `/api/sidecar/api/mcp`.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/servers", get(list_route).post(create_route))
        .route(
            "/servers/{id}",
            get(get_route).patch(patch_route).delete(delete_route),
        )
        .route("/servers/{id}/trust", put(trust_route))
        .route("/servers/{id}/refresh", post(refresh_route))
        .route("/servers/{id}/status", get(status_route))
        .route("/servers/{id}/authorize", post(authorize_route))
        .route("/servers/{id}/oauth/disconnect", post(disconnect_route))
        .route("/tools", get(list_tools_route))
        .route("/tools/search", post(search_tools_route))
        .route("/tools/consent", put(tools_consent_route))
        .route("/tools/risk", put(tools_risk_route))
        .route("/tools/{id}", get(tool_route).patch(tool_settings_route))
}

fn bad(message: impl Into<String>) -> ApiError {
    ApiError::bad_request(message)
}

fn check_url(raw: String) -> Result<String, ApiError> {
    if raw.chars().count() > MAX_URL_LEN {
        return Err(bad(format!("url must be at most {MAX_URL_LEN} characters")));
    }
    validate_outbound_url(&raw, OutboundUrlOptions::default()).map_err(|e| bad(e.to_string()))?;
    Ok(raw)
}

fn check_command(raw: String) -> Result<String, ApiError> {
    if raw.is_empty() {
        return Err(bad("command must not be empty"));
    }
    Ok(raw)
}

fn check_name(raw: String) -> Result<String, ApiError> {
    if raw.is_empty() {
        return Err(bad("name must not be empty"));
    }
    Ok(raw)
}

fn check_header_names(names: Vec<String>) -> Result<Vec<String>, ApiError> {
    for name in &names {
        validate_header_name(name).map_err(bad)?;
    }
    Ok(names)
}

/// An OAuth scope list (RFC 6749 section 3.3): space-separated tokens of
/// the printable ASCII the grammar allows, so a scope can't carry a newline
/// or a quote into the authorization request. Stored as given.
fn check_scope(raw: String) -> Result<String, ApiError> {
    let is_token_char =
        |c: char| c == '\x21' || ('\x23'..='\x5b').contains(&c) || ('\x5d'..='\x7e').contains(&c);
    let trimmed = raw.trim();
    let valid = raw.chars().count() <= MAX_SCOPE_LEN
        && !trimmed.is_empty()
        && trimmed
            .split(' ')
            .all(|token| !token.is_empty() && token.chars().all(is_token_char));
    if !valid {
        return Err(bad("scope must be space-separated printable ASCII tokens"));
    }
    Ok(raw)
}

fn nullable<T>(
    value: Patch<T>,
    check: impl FnOnce(T) -> Result<T, ApiError>,
) -> Result<Option<Option<T>>, ApiError> {
    match value.into_option() {
        Some(Some(v)) => Ok(Some(Some(check(v)?))),
        other => Ok(other),
    }
}

/// `url` and `command` are nullable, not just optional: the form sends both
/// and nulls the one its transport doesn't use.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateBody {
    name: String,
    transport: Transport,
    #[serde(default)]
    url: Patch<String>,
    #[serde(default)]
    command: Patch<String>,
    #[serde(default)]
    args: Patch<Vec<String>>,
    #[serde(default)]
    header_names: Patch<Vec<String>>,
    #[serde(default)]
    oauth: Patch<bool>,
    #[serde(default)]
    oauth_scope: Patch<String>,
    #[serde(default)]
    enabled: Patch<bool>,
}

fn create_input(body: CreateBody) -> Result<McpServerInput, ApiError> {
    let input = McpServerInput {
        name: check_name(body.name)?,
        transport: body.transport,
        url: nullable(body.url, check_url)?.flatten(),
        command: nullable(body.command, check_command)?.flatten(),
        args: body.args.non_null("args")?.unwrap_or_default(),
        header_names: check_header_names(
            body.header_names
                .non_null("headerNames")?
                .unwrap_or_default(),
        )?,
        oauth: body.oauth.non_null("oauth")?.unwrap_or(false),
        oauth_scope: nullable(body.oauth_scope, check_scope)?.flatten(),
        enabled: body.enabled.non_null("enabled")?.unwrap_or(true),
    };
    if input.transport == Transport::Http && input.url.is_none() {
        return Err(bad("http transport requires a url"));
    }
    if input.transport == Transport::Stdio && input.command.is_none() {
        return Err(bad("stdio transport requires a command"));
    }
    if input.oauth && input.transport != Transport::Http {
        return Err(bad("oauth is only available for the http transport"));
    }
    Ok(input)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateBody {
    #[serde(default)]
    name: Patch<String>,
    #[serde(default)]
    transport: Patch<Transport>,
    #[serde(default)]
    url: Patch<String>,
    #[serde(default)]
    command: Patch<String>,
    #[serde(default)]
    args: Patch<Vec<String>>,
    #[serde(default)]
    header_names: Patch<Vec<String>>,
    #[serde(default)]
    oauth: Patch<bool>,
    #[serde(default)]
    oauth_scope: Patch<String>,
    #[serde(default)]
    enabled: Patch<bool>,
}

fn update_input(body: UpdateBody) -> Result<McpServerUpdate, ApiError> {
    Ok(McpServerUpdate {
        name: body.name.non_null("name")?.map(check_name).transpose()?,
        transport: body.transport.non_null("transport")?,
        url: nullable(body.url, check_url)?,
        command: nullable(body.command, check_command)?,
        args: body.args.non_null("args")?,
        header_names: body
            .header_names
            .non_null("headerNames")?
            .map(check_header_names)
            .transpose()?,
        oauth: body.oauth.non_null("oauth")?,
        oauth_scope: nullable(body.oauth_scope, check_scope)?,
        enabled: body.enabled.non_null("enabled")?,
    })
}

async fn list_route(State(state): State<AppState>) -> ApiResult<Json<Vec<McpServerView>>> {
    let servers = list_mcp_servers(&state).await?;
    Ok(Json(with_trust(&state, servers).await))
}

async fn get_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<McpServerView>> {
    let server = get_mcp_server(&state, &id)
        .await?
        .ok_or_else(ApiError::not_found)?;
    Ok(Json(view(&state, server).await))
}

async fn create_route(State(state): State<AppState>, body: Bytes) -> ApiResult<Response> {
    let input = create_input(json_body(&body)?)?;
    let row = create_mcp_server(&state, input).await?;
    Ok((StatusCode::CREATED, Json(view(&state, row).await)).into_response())
}

async fn patch_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<Json<McpServerView>> {
    let patch = update_input(json_body(&body)?)?;
    let row = update_mcp_server(&state, &id, patch)
        .await
        .map_err(server_change_error)?
        .ok_or_else(ApiError::not_found)?;
    Ok(Json(view(&state, row).await))
}

fn server_change_error(error: ServerChangeError) -> ApiError {
    match error {
        ServerChangeError::Settings(e) => ApiError::from(e),
        ServerChangeError::Db(e) => ApiError::from(e),
        ServerChangeError::DbUnavailable(e) => ApiError::from(e),
        ServerChangeError::Secrets(_) => ApiError::internal(error),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TrustBody {
    trusted: bool,
    #[serde(default)]
    endpoint_hash: Option<String>,
}

async fn trust_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<Json<McpServerView>> {
    let body: TrustBody = json_body(&body)?;
    set_server_trust(&state, &id, body.trusted, body.endpoint_hash.as_deref())
        .await?
        .map(Json)
        .ok_or_else(ApiError::not_found)
}

async fn delete_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    let deleted = delete_mcp_server(&state, &id)
        .await
        .map_err(server_change_error)?;
    if deleted {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found())
    }
}

async fn refresh_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<RefreshResult>> {
    refresh_server(&state, &id)
        .await?
        .map(Json)
        .ok_or_else(ApiError::not_found)
}

async fn status_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let (connected, tool_count) = state.mcp.status(&id);
    let oauth = match get_mcp_server(&state, &id).await? {
        Some(server) => oauth_provider_for(&state, &server)
            .await
            .map_err(ApiError::internal)?
            .map(|provider| provider.status()),
        None => None,
    };
    Ok(Json(json!({
        "connected": connected,
        "toolCount": tool_count,
        "oauth": oauth,
    })))
}

const NOT_AN_OAUTH_SERVER: &str = "not found, or not an oauth server";

async fn authorize_route(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match begin_authorization(&state, &id).await {
        Ok(Some(url)) => Json(json!({ "authorizationUrl": url })).into_response(),
        Ok(None) => ApiError::new(StatusCode::NOT_FOUND, NOT_AN_OAUTH_SERVER).into_response(),
        Err(AuthorizeError::Settings(e)) => ApiError::from(e).into_response(),
        Err(AuthorizeError::Flow(message)) => {
            ApiError::new(StatusCode::BAD_GATEWAY, message).into_response()
        }
    }
}

async fn disconnect_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    if revoke_authorization(&state, &id)
        .await
        .map_err(ApiError::internal)?
    {
        Ok(Json(json!({ "ok": true })))
    } else {
        Err(ApiError::new(StatusCode::NOT_FOUND, NOT_AN_OAUTH_SERVER))
    }
}

/// The Tool Manager and search both need the built-ins in the registry.
/// Seeded here once per process, so the registry is right even when the
/// startup sync hasn't run. An unchanged resync makes no embedding calls.
async fn ensure_builtins(state: &AppState) -> ApiResult<()> {
    let synced = state.mcp.builtins_synced();
    if synced.load(Ordering::Acquire) {
        return Ok(());
    }
    sync_builtins(state).await.map_err(ApiError::internal)?;
    synced.store(true, Ordering::Release);
    Ok(())
}

async fn list_tools_route(State(state): State<AppState>) -> ApiResult<Json<Vec<ManagedTool>>> {
    let db = state.db.pool()?;
    ensure_builtins(&state).await?;
    Ok(Json(list_managed_tools(db).await?))
}

/// One tool with its server, for a prompt that shows how the tool is rated.
#[derive(Serialize)]
struct ToolWithServer {
    #[serde(flatten)]
    tool: ManagedTool,
    server: Option<McpServerView>,
}

async fn tool_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<ToolWithServer>> {
    let tool = get_managed_tool(state.db.pool()?, &id)
        .await?
        .ok_or_else(ApiError::not_found)?;
    let server = match &tool.tool.server_id {
        Some(server_id) => match get_mcp_server(&state, server_id).await? {
            Some(server) => Some(view(&state, server).await),
            None => None,
        },
        None => None,
    };
    Ok(Json(ToolWithServer { tool, server }))
}

fn check_tools<'a>(mut ids: impl ExactSizeIterator<Item = &'a str>) -> ApiResult<()> {
    if !(1..=MAX_CONSENT_TOOLS).contains(&ids.len()) {
        return Err(bad(format!("give between 1 and {MAX_CONSENT_TOOLS} tools")));
    }
    if ids.any(|id| !id.starts_with("mcp:")) {
        return Err(bad("only an MCP tool has consent or a risk to set"));
    }
    Ok(())
}

#[derive(Deserialize)]
struct RiskBody {
    tools: Vec<RatedTool>,
}

/// Saves the ratings the user confirmed or changed. It never answers a call
/// that is waiting for approval.
async fn tools_risk_route(
    State(state): State<AppState>,
    body: Bytes,
) -> ApiResult<Json<ConsentOutcome>> {
    let body: RiskBody = json_body(&body)?;
    check_tools(body.tools.iter().map(|t| t.seen.id.as_str()))?;
    Ok(Json(set_tools_risk(state.db.pool()?, &body.tools).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConsentBody {
    /// The tools the user picked, as they saw them. Never a filter: a tool that
    /// appeared since would be allowed unseen.
    tools: Vec<SeenTool>,
    #[serde(default)]
    chat: Option<ToolApproval>,
    #[serde(default)]
    heads_down: Option<bool>,
}

async fn tools_consent_route(
    State(state): State<AppState>,
    body: Bytes,
) -> ApiResult<Json<ConsentOutcome>> {
    let body: ConsentBody = json_body(&body)?;
    if body.chat.is_none() && body.heads_down.is_none() {
        return Err(bad("provide chat, headsDown, or both"));
    }
    check_tools(body.tools.iter().map(|t| t.id.as_str()))?;
    let change = ConsentChange {
        chat: body.chat,
        heads_down: body.heads_down,
    };
    Ok(Json(
        set_tools_consent(state.db.pool()?, &body.tools, change).await?,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToolSettingsBody {
    #[serde(default)]
    policy: Option<ToolPolicy>,
    #[serde(default)]
    approval: Option<ToolApproval>,
    /// Whether heads-down mode may call it without asking.
    #[serde(default)]
    heads_down: Option<bool>,
}

async fn tool_settings_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<Json<RegistryTool>> {
    let body: ToolSettingsBody = json_body(&body)?;
    if body.policy.is_none() && body.approval.is_none() && body.heads_down.is_none() {
        return Err(bad("provide policy, approval or headsDown"));
    }
    // Standing consent is only for MCP tools. Whether a built-in asks follows
    // from how the turn was composed, so no row may say one is auto-approved.
    if (body.approval.is_some() || body.heads_down.is_some()) && !id.starts_with("mcp:") {
        return Err(bad("approval can only be set on an MCP tool"));
    }
    let settings = ToolSettings {
        policy: body.policy,
        approval: body.approval,
        heads_down: body.heads_down,
    };
    set_tool_settings(state.db.pool()?, &id, settings)
        .await?
        .map(Json)
        .ok_or_else(ApiError::not_found)
}

#[derive(Deserialize)]
struct SearchBody {
    query: String,
    #[serde(default)]
    limit: Option<i64>,
}

async fn search_tools_route(
    State(state): State<AppState>,
    body: Bytes,
) -> ApiResult<Json<Vec<RegistryHit>>> {
    let body: SearchBody = json_body(&body)?;
    if body.query.is_empty() {
        return Err(bad("query must not be empty"));
    }
    if body
        .limit
        .is_some_and(|limit| !(1..=MAX_SEARCH_LIMIT).contains(&limit))
    {
        return Err(bad(format!(
            "limit must be between 1 and {MAX_SEARCH_LIMIT}"
        )));
    }
    let db = state.db.pool()?;
    ensure_builtins(&state).await?;
    let embedder = choose_embedder(&state).await.map_err(ApiError::internal)?;
    let hits = search_registry_in(db, &embedder, &body.query, body.limit)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(hits))
}

/// Where an MCP authorization server sends the browser back. It sits outside
/// the device-token wall, since a browser redirect can't carry the token.
/// The single-use `state` is what protects it: the flow it names was started
/// here, and an unknown or reused value is refused.
pub async fn callback_route(State(state): State<AppState>, uri: Uri) -> Response {
    let raw = uri.query().unwrap_or_default();
    if raw.len() > MAX_CALLBACK_QUERY {
        return done_page(StatusCode::BAD_REQUEST, "Invalid authorization response.");
    }
    let query: Vec<(String, String)> = url::form_urlencoded::parse(raw.as_bytes())
        .into_owned()
        .collect();
    let get = |key: &str| {
        query
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
            .filter(|v| !v.is_empty())
    };
    if let Some(err) = get("error") {
        // Only the error code, and only when it looks like one: this page is
        // served on the server's own origin, so free text from the query
        // would let anyone put words on it.
        return done_page(
            StatusCode::BAD_REQUEST,
            &format!("Authorization failed{}.", oauth_error_code(err)),
        );
    }
    let (Some(code), Some(csrf)) = (get("code"), get("state")) else {
        return done_page(StatusCode::BAD_REQUEST, "Invalid authorization response.");
    };
    if state.db.pool().is_err() {
        return done_page(
            StatusCode::SERVICE_UNAVAILABLE,
            "Yarvis can't reach its database. Try again shortly.",
        );
    }
    match complete_authorization(&state, code, csrf, get("iss")).await {
        Ok(name) => done_page(
            StatusCode::OK,
            &format!("{name} connected. You can close this tab."),
        ),
        Err(message) => done_page(StatusCode::BAD_REQUEST, &message),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scope_is_space_separated_printable_tokens() {
        assert!(check_scope("api:read offline_access".into()).is_ok());
        assert!(check_scope(" api:read ".into()).is_ok());
        assert!(check_scope(r#"api:read "injected""#.into()).is_err());
        assert!(check_scope("api:read\noffline".into()).is_err());
        assert!(check_scope("a\\b".into()).is_err());
        assert!(check_scope("a  b".into()).is_err());
        assert!(check_scope("x".repeat(513)).is_err());
    }
}
