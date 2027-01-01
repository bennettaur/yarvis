//! MCP server CRUD, and connecting
//! a server to fill the tool registry from it.
//!
//! The server rows live in `settings.json` under `mcpServers`, keyed by id.
//! Their credentials (headers, environment, OAuth) are in the secret store
//! under the same id. The tool registry (`agent_tools`) stays in Postgres,
//! since it holds embeddings.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::sync::Arc;

use rmcp::transport::AuthorizationManager;
use rmcp::transport::auth::OAuthClientConfig;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;
use yarvis_llm::error::redact_secrets;

use super::connection_manager::{ConnectError, ConnectFailure, McpTransport};
use super::oauth::{
    CLIENT_NAME, GuardedOAuthHttp, Invalidate, McpOAuthCredentials, McpOAuthProvider,
    ProviderCredentialStore, ServerStateStore, discover_protected_resource_scopes, redirect_uri,
};
use super::trust::{endpoint_hash, forget_server_trust};
use crate::AppState;
use crate::features::agent_tools::risk::refine_in_background;
use crate::features::agent_tools::store::{
    SyncScope, ToolDescriptor, ToolSource, delete_server_tools, sync_tool_set,
};
use crate::features::chat::tool_family::ToolPolicy;
use crate::features::memory::embedder::choose_embedder;
use crate::settings::{SectionError, SectionUpdate};

const SETTINGS_KEY: &str = "mcpServers";
/// How much of a failure's cause the user is shown.
const CAUSE_CHARS: usize = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Transport {
    Http,
    Stdio,
}

fn enabled_by_default() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerRow {
    pub id: String,
    pub name: String,
    pub transport: Transport,
    pub url: Option<String>,
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub header_names: Vec<String>,
    #[serde(default)]
    pub oauth: bool,
    pub oauth_scope: Option<String>,
    #[serde(default = "enabled_by_default")]
    pub enabled: bool,
    pub created_at: String,
    pub updated_at: String,
}

/// A validated create request.
#[derive(Debug, Clone)]
pub struct McpServerInput {
    pub name: String,
    pub transport: Transport,
    pub url: Option<String>,
    pub command: Option<String>,
    pub args: Vec<String>,
    pub header_names: Vec<String>,
    pub oauth: bool,
    pub oauth_scope: Option<String>,
    pub enabled: bool,
}

/// A validated patch. For a nullable field, `Some(None)` clears it.
#[derive(Debug, Clone, Default)]
pub struct McpServerUpdate {
    pub name: Option<String>,
    pub transport: Option<Transport>,
    pub url: Option<Option<String>>,
    pub command: Option<Option<String>>,
    pub args: Option<Vec<String>>,
    pub header_names: Option<Vec<String>>,
    pub oauth: Option<bool>,
    pub oauth_scope: Option<Option<String>>,
    pub enabled: Option<bool>,
}

impl McpServerUpdate {
    /// The part that decides what the server's entry connects to.
    fn apply_endpoint(&self, row: &mut McpServerRow) {
        if let Some(v) = self.transport {
            row.transport = v;
        }
        if let Some(v) = &self.url {
            row.url = v.clone();
        }
        if let Some(v) = &self.command {
            row.command = v.clone();
        }
        if let Some(v) = &self.args {
            row.args = v.clone();
        }
    }
}

type Section = BTreeMap<String, McpServerRow>;

/// What `new Date().toISOString()` gives.
fn now_iso() -> String {
    yarvis_db::Timestamp::now().to_js_string()
}

/// Close to `localeCompare`: case doesn't decide the order unless it is the
/// only difference.
fn name_order(a: &str, b: &str) -> Ordering {
    a.to_lowercase()
        .cmp(&b.to_lowercase())
        .then_with(|| a.cmp(b))
}

pub async fn list_mcp_servers(state: &AppState) -> Result<Vec<McpServerRow>, SectionError> {
    let section: Section = state
        .settings
        .read_section_async(SETTINGS_KEY)
        .await?
        .unwrap_or_default();
    let mut rows: Vec<McpServerRow> = section.into_values().collect();
    rows.sort_by(|a, b| name_order(&a.name, &b.name));
    Ok(rows)
}

pub async fn get_mcp_server(
    state: &AppState,
    id: &str,
) -> Result<Option<McpServerRow>, SectionError> {
    let section: Option<Section> = state.settings.read_section_async(SETTINGS_KEY).await?;
    Ok(section.and_then(|mut s| s.remove(id)))
}

pub async fn create_mcp_server(
    state: &AppState,
    input: McpServerInput,
) -> Result<McpServerRow, SectionError> {
    let now = now_iso();
    let row = McpServerRow {
        id: uuid::Uuid::new_v4().to_string(),
        name: input.name,
        transport: input.transport,
        url: input.url,
        command: input.command,
        args: input.args,
        header_names: input.header_names,
        oauth: input.oauth,
        oauth_scope: input.oauth_scope,
        enabled: input.enabled,
        created_at: now.clone(),
        updated_at: now,
    };
    let saved = row.clone();
    state
        .settings
        .with_section_async(SETTINGS_KEY, move |current: Option<Section>| {
            let mut section = current.unwrap_or_default();
            section.insert(saved.id.clone(), saved);
            (SectionUpdate::Save(section), ())
        })
        .await?;
    Ok(row)
}

/// Pointing a server at another address or command takes away the user's trust
/// in it and drops its connection, so no call goes to the old one under trust
/// given to the new one. It also forgets the OAuth sign-in, so the old server's
/// token isn't sent to the new one.
pub async fn update_mcp_server(
    state: &AppState,
    id: &str,
    patch: McpServerUpdate,
) -> Result<Option<McpServerRow>, ServerChangeError> {
    let Some(before) = get_mcp_server(state, id).await? else {
        return Ok(None);
    };
    let mut after = before.clone();
    patch.apply_endpoint(&mut after);
    let moved = endpoint_hash(&after) != endpoint_hash(&before);
    if moved {
        // Before the change, so a failure never leaves the new address with
        // the old one's trust or sign-in.
        forget_server_trust(state.db.pool()?, id).await?;
    }
    if moved && [before.transport, after.transport].contains(&Transport::Http) {
        // Even with OAuth off, since turning it on again reads what is stored.
        state
            .mcp
            .oauth_writer(state)
            .save(id, None)
            .await
            .map_err(ServerChangeError::Secrets)?;
        state.mcp.oauth().forget(id);
    }
    let row_id = id.to_string();
    let updated = state
        .settings
        .with_section_async(SETTINGS_KEY, move |current: Option<Section>| {
            let mut section = current.unwrap_or_default();
            let Some(row) = section.get_mut(&row_id) else {
                return (SectionUpdate::Keep, None);
            };
            patch.apply_endpoint(row);
            if let Some(v) = patch.name {
                row.name = v;
            }
            if let Some(v) = patch.header_names {
                row.header_names = v;
            }
            if let Some(v) = patch.oauth {
                row.oauth = v;
            }
            if let Some(v) = patch.oauth_scope {
                row.oauth_scope = v;
            }
            if let Some(v) = patch.enabled {
                row.enabled = v;
            }
            row.updated_at = now_iso();
            let updated = row.clone();
            (SectionUpdate::Save(section), Some(updated))
        })
        .await?;
    if moved {
        // Again, for a sign-in started at the old address in between.
        state.mcp.oauth().forget(id);
        state.mcp.disconnect(id).await;
    }
    Ok(updated)
}

/// Why changing or deleting a server failed.
#[derive(Debug, thiserror::Error)]
pub enum ServerChangeError {
    #[error(transparent)]
    Settings(#[from] SectionError),
    #[error(transparent)]
    Db(#[from] sqlx::Error),
    #[error(transparent)]
    DbUnavailable(#[from] yarvis_db::DbError),
    #[error("could not forget the server's sign-in: {0}")]
    Secrets(String),
}

/// Deletes a server, its connection, its OAuth state and its registry rows.
/// The secret store entry is cleared by the frontend's own call.
///
/// The rows go before the settings entry: if deleting them fails, the server
/// is still there and the whole delete can be retried, instead of leaving
/// rows with no server to clean them up against.
pub async fn delete_mcp_server(state: &AppState, id: &str) -> Result<bool, ServerChangeError> {
    if get_mcp_server(state, id).await?.is_none() {
        return Ok(false);
    }
    state.mcp.disconnect(id).await;
    state.mcp.oauth().forget(id);
    delete_server_tools(state.db.pool()?, id).await?;
    let id = id.to_string();
    let removed = state
        .settings
        .with_section_async(SETTINGS_KEY, move |current: Option<Section>| {
            let mut section = current.unwrap_or_default();
            if section.remove(&id).is_none() {
                return (SectionUpdate::Keep, false);
            }
            (SectionUpdate::Save(section), true)
        })
        .await?;
    Ok(removed)
}

/// One server's credentials from the secret store.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct McpServerSecrets {
    pub headers: BTreeMap<String, String>,
    pub env: BTreeMap<String, String>,
    pub oauth: Option<McpOAuthCredentials>,
}

fn string_map(value: Option<&Value>) -> BTreeMap<String, String> {
    value
        .and_then(Value::as_object)
        .map(|object| {
            object
                .iter()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                .collect()
        })
        .unwrap_or_default()
}

/// Reads `mcpServers.<id>` from the secret store's root. A value of the
/// wrong type is dropped rather than trusted.
pub fn server_secrets(root: &Value, server_id: &str) -> McpServerSecrets {
    let entry = root
        .get("mcpServers")
        .and_then(|servers| servers.get(server_id));
    McpServerSecrets {
        headers: string_map(entry.and_then(|e| e.get("headers"))),
        env: string_map(entry.and_then(|e| e.get("env"))),
        oauth: entry
            .and_then(|e| e.get("oauth"))
            .and_then(McpOAuthCredentials::from_stored),
    }
}

/// A failed read is an error, never an empty set of credentials.
async fn read_server_secrets(
    state: &AppState,
    server_id: &str,
) -> Result<McpServerSecrets, String> {
    let root = state
        .secrets
        .read_root_async()
        .await
        .map_err(|e| format!("could not read the server's credentials: {e}"))?;
    Ok(server_secrets(&root, server_id))
}

fn scope_of(server: &McpServerRow) -> Option<String> {
    server
        .oauth_scope
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// The server's OAuth provider, or `None` for a server that doesn't use
/// OAuth. Built once per server, URL and redirect URI, seeded from the secret
/// store.
pub async fn oauth_provider_for(
    state: &AppState,
    server: &McpServerRow,
) -> Result<Option<Arc<McpOAuthProvider>>, String> {
    if !server.oauth || server.transport != Transport::Http {
        return Ok(None);
    }
    let url = server.url.as_deref().unwrap_or_default();
    let redirect = redirect_uri(state);
    let scope = scope_of(server);
    let providers = state.mcp.oauth();
    if let Some(provider) = providers.cached(&server.id, url, &redirect, scope.as_deref()) {
        return Ok(Some(provider));
    }
    let seed = read_server_secrets(state, &server.id).await?.oauth;
    let provider = McpOAuthProvider::new(
        &server.id,
        url,
        &redirect,
        scope,
        seed,
        state.mcp.oauth_writer(state),
    );
    Ok(Some(providers.insert(provider)))
}

/// What a refresh tells the frontend.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RefreshResult {
    pub connected: bool,
    pub tool_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The server answered 401 and OAuth isn't finished. `authorization_url`
    /// is where the user consents. It is absent only when discovery failed
    /// before a URL could be built.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needs_authorization: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authorization_url: Option<String>,
}

impl RefreshResult {
    fn failed(error: String) -> Self {
        Self {
            error: Some(error),
            ..Self::default()
        }
    }
}

/// The failure as the user sees it: the message, the HTTP status when there
/// was one, and the start of the cause.
///
/// The cause is shown because a protocol complaint puts what was actually
/// wrong there. It is a configured server's complaint, not provider account
/// data, so it belongs in front of the user who has to fix that server.
pub fn connection_error(failure: &ConnectFailure) -> String {
    let mut base = redact_secrets(&failure.message);
    if let Some(status) = failure.status {
        base.push_str(&format!(" (status {status})"));
    }
    match &failure.cause {
        Some(cause) => {
            let cause: String = redact_secrets(cause).chars().take(CAUSE_CHARS).collect();
            format!("{base}: {cause}")
        }
        None => base,
    }
}

/// A manager wired to the guarded HTTP client, the provider's credentials
/// and the shared flow states.
async fn new_manager(
    state: &AppState,
    provider: &Arc<McpOAuthProvider>,
    server_url: &Url,
) -> Result<AuthorizationManager, String> {
    let http = Arc::new(GuardedOAuthHttp::new(server_url)?);
    let mut manager = AuthorizationManager::new_with_oauth_http_client(server_url.as_str(), http)
        .await
        .map_err(|e| e.to_string())?;
    manager.set_credential_store(ProviderCredentialStore(provider.clone()));
    manager.set_state_store(ServerStateStore {
        server_id: provider.server_id().to_string(),
        pending: state.mcp.oauth().pending.clone(),
    });
    Ok(manager)
}

fn client_config(provider: &McpOAuthProvider) -> Option<OAuthClientConfig> {
    let client = provider.client_information()?;
    let mut config = OAuthClientConfig::new(client.client_id, provider.redirect_url());
    if let Some(secret) = client.client_secret {
        config = config.with_client_secret(secret);
    }
    Some(config)
}

/// The manager a connect authenticates with, when the provider holds a
/// client and tokens. Without them the connect goes out unauthenticated, and
/// the server's 401 starts a flow.
async fn connect_manager(
    state: &AppState,
    provider: &Arc<McpOAuthProvider>,
    server_url: &Url,
) -> Result<Option<AuthorizationManager>, String> {
    let Some(config) = client_config(provider) else {
        return Ok(None);
    };
    if provider.tokens().is_none() {
        return Ok(None);
    }
    let mut manager = new_manager(state, provider, server_url).await?;
    let metadata = match provider.metadata() {
        Some(metadata) => metadata,
        None => {
            let found = manager
                .resolve_metadata()
                .await
                .map_err(|e| e.to_string())?
                .metadata;
            provider.set_metadata(found.clone());
            found
        }
    };
    manager.set_metadata(metadata);
    manager
        .configure_client(config)
        .map_err(|e| e.to_string())?;
    Ok(Some(manager))
}

/// Discovery, registration when there is no client yet, and the URL the
/// user has to open. Run when the server answered 401.
async fn start_authorization(
    state: &AppState,
    provider: &Arc<McpOAuthProvider>,
    server_url: &Url,
    challenge: Option<&str>,
) -> Result<String, String> {
    let mut manager = new_manager(state, provider, server_url).await?;
    let metadata = manager
        .resolve_metadata_from_challenge(challenge)
        .await
        .map_err(|e| e.to_string())?
        .metadata;
    manager.set_metadata(metadata.clone());
    provider.set_metadata(metadata.clone());
    let known = provider.credentials();
    if known.registered_elsewhere(&metadata) {
        // The new authorization server doesn't know this client, and mustn't
        // get its secret.
        provider.invalidate_credentials(Invalidate::Client).await;
    }
    if known.token_endpoint.as_deref() != Some(metadata.token_endpoint.as_str())
        || known.authorization_server_url != metadata.issuer
    {
        provider
            .save_authorization_server(metadata.issuer.clone(), metadata.token_endpoint.clone())
            .await;
    }

    let scopes: Vec<String> = match provider.effective_scope() {
        Some(scope) => scope.split_whitespace().map(str::to_string).collect(),
        None => manager.select_initial_scopes(&[]).await,
    };
    let scope_refs: Vec<&str> = scopes.iter().map(String::as_str).collect();

    match client_config(provider) {
        Some(config) => manager
            .configure_client(config)
            .map_err(|e| e.to_string())?,
        None => {
            let registered = manager
                .register_client(CLIENT_NAME, provider.redirect_url(), &scope_refs)
                .await
                .map_err(|e| e.to_string())?;
            provider
                .save_client_information(
                    registered.client_id.clone(),
                    registered.client_secret.clone(),
                )
                .await;
            manager
                .configure_client(registered)
                .map_err(|e| e.to_string())?;
        }
    }

    // This flow replaces any earlier one, whose callback would otherwise send
    // its code to this flow's authorization server.
    state
        .mcp
        .oauth()
        .pending
        .forget_server(provider.server_id());
    let url = manager
        .get_authorization_url(&scope_refs)
        .await
        .map_err(|e| e.to_string())?;
    provider.set_authorization_url(url.clone());
    state.mcp.oauth().set_flow(provider.server_id(), manager);
    Ok(url)
}

/// Connects (or reconnects) to a server, lists its tools and reconciles them
/// into the registry. New and changed tools are embedded and default to
/// `search`; tools the server dropped are removed. A disabled server is
/// disconnected and its tools are kept, so their policy survives a toggle.
/// `None` when the id is unknown.
///
/// For an OAuth server without a usable token this is also how a flow
/// starts: the connect gets a 401, and the authorization URL built from it
/// comes back for the frontend to open.
pub async fn refresh_server(
    state: &AppState,
    server_id: &str,
) -> Result<Option<RefreshResult>, SectionError> {
    let Some(server) = get_mcp_server(state, server_id).await? else {
        return Ok(None);
    };
    if !server.enabled {
        state.mcp.disconnect(server_id).await;
        return Ok(Some(RefreshResult::default()));
    }
    Ok(Some(connect_and_sync(state, &server).await))
}

async fn connect_and_sync(state: &AppState, server: &McpServerRow) -> RefreshResult {
    let _connecting = state.mcp.lock_connecting(&server.id).await;
    let secrets = match read_server_secrets(state, &server.id).await {
        Ok(secrets) => secrets,
        Err(e) => return RefreshResult::failed(e),
    };
    let provider = match oauth_provider_for(state, server).await {
        Ok(provider) => provider,
        Err(e) => return RefreshResult::failed(e),
    };
    let transport = match build_transport(state, server, secrets, provider.as_ref()).await {
        Ok(transport) => transport,
        Err(e) => return RefreshResult::failed(e),
    };

    match state.mcp.connect(&server.id, &server.name, transport).await {
        Ok(listed) => match sync_server_tools(state, &server.id, listed).await {
            Ok(tool_count) => {
                // The user may have removed it, turned it off or pointed it
                // elsewhere while it connected.
                let current = get_mcp_server(state, &server.id).await;
                let unchanged =
                    |row: &McpServerRow| row.enabled && endpoint_hash(row) == endpoint_hash(server);
                if !matches!(current, Ok(Some(row)) if unchanged(&row)) {
                    state.mcp.disconnect(&server.id).await;
                    return RefreshResult::failed(
                        "the server was removed, turned off or changed while it connected".into(),
                    );
                }
                state.mcp.offer(&server.id, endpoint_hash(server));
                refine_in_background(state, &server.id);
                RefreshResult {
                    connected: true,
                    tool_count,
                    ..RefreshResult::default()
                }
            }
            Err(e) => {
                tracing::error!(
                    "[mcp] syncing tools of {} ({}) failed: {e}",
                    server.name,
                    server.id
                );
                // Its tools were never offered, so don't show it as connected.
                state.mcp.disconnect(&server.id).await;
                RefreshResult::failed(redact_secrets(&e))
            }
        },
        Err(ConnectError::AuthRequired { challenge }) => match &provider {
            Some(provider) => authorize_after_401(state, server, provider, challenge).await,
            None => RefreshResult::failed(
                "the server requires authorization; turn on OAuth for it".into(),
            ),
        },
        Err(ConnectError::Failed(failure)) => {
            // The log keeps the whole chain; the result is trimmed for the UI.
            tracing::error!(
                "[mcp] connecting to {} ({}) failed: {}",
                server.name,
                server.id,
                failure.describe()
            );
            RefreshResult::failed(connection_error(&failure))
        }
    }
}

async fn authorize_after_401(
    state: &AppState,
    server: &McpServerRow,
    provider: &Arc<McpOAuthProvider>,
    challenge: Option<String>,
) -> RefreshResult {
    tracing::warn!("[mcp] {} ({}) needs authorization", server.name, server.id);
    // A token the server refused, even after a refresh, is no use to keep.
    if provider.tokens().is_some() {
        provider.invalidate_credentials(Invalidate::Tokens).await;
    }
    let url = server.url.as_deref().and_then(|u| Url::parse(u).ok());
    let started = match url {
        Some(url) => start_authorization(state, provider, &url, challenge.as_deref()).await,
        None => Err("the server has no url".to_string()),
    };
    match started {
        Ok(url) => RefreshResult {
            needs_authorization: Some(true),
            authorization_url: Some(url),
            ..RefreshResult::default()
        },
        Err(e) => {
            tracing::warn!("[mcp] starting authorization for {} failed: {e}", server.id);
            RefreshResult {
                needs_authorization: Some(true),
                error: Some(redact_secrets(&e)),
                ..RefreshResult::default()
            }
        }
    }
}

async fn build_transport(
    state: &AppState,
    server: &McpServerRow,
    secrets: McpServerSecrets,
    provider: Option<&Arc<McpOAuthProvider>>,
) -> Result<McpTransport, String> {
    match server.transport {
        Transport::Stdio => {
            let command = server
                .command
                .clone()
                .ok_or("stdio MCP server requires a command")?;
            Ok(McpTransport::Stdio {
                command,
                args: server.args.clone(),
                env: secrets.env,
            })
        }
        Transport::Http => {
            let url = server.url.clone().ok_or("http MCP server requires a url")?;
            // The same check a saved URL got, in case the file was edited.
            let parsed = yarvis_llm::url_safety::validate_outbound_url(
                &url,
                yarvis_llm::url_safety::OutboundUrlOptions::default(),
            )
            .map_err(|e| e.to_string())?;
            let auth = match provider {
                Some(provider) => {
                    // Learn the server's scopes before a 401 turns into an
                    // authorization, so the token we get is one it accepts.
                    if provider.needs_scope_discovery() {
                        let http = GuardedOAuthHttp::new(&parsed)?;
                        provider.set_discovered_scope(
                            discover_protected_resource_scopes(&parsed, &http).await,
                        );
                    }
                    connect_manager(state, provider, &parsed).await?
                }
                None => None,
            };
            Ok(McpTransport::Http {
                url,
                headers: secrets.headers,
                auth: auth.map(Box::new),
            })
        }
    }
}

async fn sync_server_tools(
    state: &AppState,
    server_id: &str,
    listed: Vec<super::connection_manager::ToolDescriptor>,
) -> Result<usize, String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let embedder = choose_embedder(state).await.map_err(|e| e.to_string())?;
    let descriptors: Vec<ToolDescriptor> =
        listed.iter().map(|d| d.for_registry(server_id)).collect();
    let scope = SyncScope {
        source: ToolSource::Mcp,
        server_id: Some(server_id.to_string()),
        default_policy: ToolPolicy::Search,
    };
    sync_tool_set(db, &embedder, &descriptors, &scope)
        .await
        .map_err(|e| e.to_string())?;
    Ok(descriptors.len())
}

#[derive(Debug, thiserror::Error)]
pub enum AuthorizeError {
    #[error(transparent)]
    Settings(#[from] SectionError),
    #[error("{0}")]
    Flow(String),
}

/// Starts (or restarts) an authorization and returns the URL the user must
/// open. `None` when the server is unknown or doesn't use OAuth.
///
/// A flow already waiting on the user is handed back as is, since the PKCE
/// verifier the callback needs belongs to that one URL. Otherwise any token
/// is dropped first: the user pressed Authorize, and a token that still
/// works would just connect and leave no URL to return.
pub async fn begin_authorization(
    state: &AppState,
    server_id: &str,
) -> Result<Option<String>, AuthorizeError> {
    let Some(server) = get_mcp_server(state, server_id).await? else {
        return Ok(None);
    };
    let Some(provider) = oauth_provider_for(state, &server)
        .await
        .map_err(AuthorizeError::Flow)?
    else {
        return Ok(None);
    };
    // A disabled server is never connected to, so the 401 that starts a flow
    // would never come.
    if !server.enabled {
        return Err(AuthorizeError::Flow(
            "enable the server before authorizing it".into(),
        ));
    }
    if let Some(url) = provider.authorization_url() {
        return Ok(Some(url));
    }
    provider.invalidate_credentials(Invalidate::Tokens).await;
    let result = connect_and_sync(state, &server).await;
    match result
        .authorization_url
        .or_else(|| provider.authorization_url())
    {
        Some(url) => Ok(Some(url)),
        None => Err(AuthorizeError::Flow(result.error.unwrap_or_else(|| {
            "the server did not ask for authorization".into()
        }))),
    }
}

/// Finishes an authorization: exchanges the callback's code for tokens, then
/// connects and syncs the server so its tools are ready without another
/// press of Connect. Returns the server's name.
///
/// `state` ties the callback to a server. It was issued here for one flow
/// and is single use, so an unknown value is a forgery or a stale tab, and
/// both are refused the same way.
pub async fn complete_authorization(
    state: &AppState,
    code: &str,
    csrf: &str,
    issuer: Option<&str>,
) -> Result<String, String> {
    let oauth = state.mcp.oauth();
    let server_id = oauth
        .pending
        .consume(csrf)
        .ok_or("unknown or expired authorization request")?;
    let server = get_mcp_server(state, &server_id)
        .await
        .map_err(|e| e.to_string())?
        .filter(|s| s.url.is_some())
        .ok_or("the server this authorization belongs to is gone")?;
    oauth_provider_for(state, &server)
        .await?
        .ok_or("this server no longer uses OAuth")?;
    let manager = oauth
        .take_flow(&server_id)
        .ok_or("this authorization is no longer in progress; start it again")?;
    manager
        .exchange_code_for_token_with_issuer(code, csrf, issuer)
        .await
        .map_err(|e| format!("the authorization server did not issue a token: {e}"))?;
    let result = refresh_server(state, &server_id)
        .await
        .map_err(|e| e.to_string())?;
    if let Some(error) = result.and_then(|r| r.error) {
        tracing::warn!("[mcp] {server_id} authorized but did not connect: {error}");
    }
    Ok(server.name)
}

/// Forgets a server's tokens and client registration and drops its
/// connection. `false` when the server is unknown or doesn't use OAuth.
pub async fn revoke_authorization(state: &AppState, server_id: &str) -> Result<bool, String> {
    let Some(server) = get_mcp_server(state, server_id)
        .await
        .map_err(|e| e.to_string())?
    else {
        return Ok(false);
    };
    let Some(provider) = oauth_provider_for(state, &server).await? else {
        return Ok(false);
    };
    state.mcp.disconnect(server_id).await;
    state.mcp.oauth().take_flow(server_id);
    provider.clear().await;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    mod connection_error {
        use super::*;

        fn failure(message: &str, cause: Option<&str>) -> ConnectFailure {
            ConnectFailure {
                message: message.into(),
                status: None,
                cause: cause.map(str::to_string),
            }
        }

        #[test]
        fn carries_the_cause_which_is_where_the_useful_half_lives() {
            let f = failure(
                "Failed to parse server response",
                Some("tools.0.inputSchema.type: expected 'object', received undefined"),
            );
            assert_eq!(
                connection_error(&f),
                "Failed to parse server response: tools.0.inputSchema.type: expected 'object', received undefined"
            );
        }

        #[test]
        fn is_just_the_message_when_there_is_no_cause() {
            assert_eq!(
                connection_error(&failure("fetch failed", None)),
                "fetch failed"
            );
        }

        #[test]
        fn keeps_the_http_status() {
            let f = ConnectFailure {
                status: Some(403),
                ..failure("Forbidden", None)
            };
            assert_eq!(connection_error(&f), "Forbidden (status 403)");
        }

        #[test]
        fn redacts_credentials_that_a_server_echoed_back_into_its_complaint() {
            let f = failure(
                "bad response",
                Some("rejected authorization: Bearer sk-ant-abcdef0123456789xyz"),
            );
            let message = connection_error(&f);
            assert!(!message.contains("sk-ant-abcdef0123456789xyz"));
            assert_eq!(
                message,
                "bad response: rejected authorization: Bearer [redacted]"
            );
        }

        #[test]
        fn redacts_a_bare_token_that_isnt_behind_an_authorization_header() {
            let f = failure(
                "bad response",
                Some("unknown key ghp_abcdefghij0123456789 in payload"),
            );
            assert_eq!(
                connection_error(&f),
                "bad response: unknown key [redacted-token] in payload"
            );
        }

        #[test]
        fn bounds_a_cause_long_enough_to_swamp_the_ui() {
            let long = "x".repeat(1000);
            let f = failure("bad response", Some(&long));
            assert_eq!(connection_error(&f).len(), "bad response: ".len() + 300);
        }

        #[test]
        fn survives_an_error_with_no_source() {
            let e = std::io::Error::other("plain string");
            assert_eq!(
                connection_error(&ConnectFailure::from_error(&e)),
                "plain string"
            );
        }
    }

    mod mcp_secrets_parsing {
        use super::*;

        #[test]
        fn parses_headers_and_env_keyed_by_server_id() {
            let root = json!({"mcpServers": {"s1": {
                "headers": {"X-Api-Key": "secret"}, "env": {"TOKEN": "t"},
            }}});
            let s = server_secrets(&root, "s1");
            assert_eq!(
                s.headers,
                BTreeMap::from([("X-Api-Key".into(), "secret".into())])
            );
            assert_eq!(s.env, BTreeMap::from([("TOKEN".into(), "t".into())]));
        }

        #[test]
        fn defaults_to_nothing_when_unset() {
            assert_eq!(
                server_secrets(&json!({}), "s1"),
                McpServerSecrets::default()
            );
        }

        #[test]
        fn drops_non_string_header_and_env_values() {
            let root = json!({"mcpServers": {"s1": {
                "headers": {"good": "ok", "bad": 5}, "env": {"also": "fine", "num": 1},
            }}});
            let s = server_secrets(&root, "s1");
            assert_eq!(s.headers, BTreeMap::from([("good".into(), "ok".into())]));
            assert_eq!(s.env, BTreeMap::from([("also".into(), "fine".into())]));
        }

        #[test]
        fn tolerates_a_missing_env_or_headers_field() {
            let root = json!({"mcpServers": {"s1": {"headers": {"a": "b"}}}});
            let s = server_secrets(&root, "s1");
            assert_eq!(s.headers, BTreeMap::from([("a".into(), "b".into())]));
            assert!(s.env.is_empty());
        }

        #[test]
        fn leaves_oauth_unset_when_absent_and_drops_a_non_object_one() {
            let root = json!({"mcpServers": {"s1": {"headers": {}}, "s2": {"oauth": "nope"}}});
            assert!(server_secrets(&root, "s1").oauth.is_none());
            assert!(server_secrets(&root, "s2").oauth.is_none());
        }

        #[test]
        fn reads_the_oauth_subtree() {
            let root = json!({"mcpServers": {"s1": {"oauth": {"clientId": "cl_1"}}}});
            assert_eq!(
                server_secrets(&root, "s1")
                    .oauth
                    .unwrap()
                    .client_id
                    .as_deref(),
                Some("cl_1")
            );
        }
    }

    /// Refreshes through rmcp against a fake authorization server, with the
    /// bundle read from and written to the secret store.
    mod token_refresh {
        use std::sync::Mutex;

        use axum::extract::{Path, State};
        use axum::http::{HeaderMap, StatusCode, header};
        use axum::routing::{get, post};
        use axum::{Form, Json, Router};
        use rmcp::transport::AuthError;

        use super::*;
        use crate::config::Config;
        use crate::secret_store::memory::MemoryBackend;
        use crate::store::Store;

        /// What the MCP server publishes, and the refresh tokens each token
        /// endpoint was sent.
        #[derive(Default)]
        struct Fake {
            base: String,
            /// The authorization server's name and its token endpoint's path.
            /// `None` publishes no metadata, so rmcp guesses `/token`.
            published: Option<(&'static str, &'static str)>,
            sent: Vec<(String, String)>,
            /// The `Authorization` header of each request to `/mcp`.
            authorization: Vec<Option<String>>,
        }

        type Shared = Arc<Mutex<Fake>>;

        fn issuer(fake: &Fake, name: &str) -> String {
            format!("{}/{name}", fake.base)
        }

        async fn resource(State(fake): State<Shared>) -> Result<Json<Value>, StatusCode> {
            let fake = fake.lock().unwrap();
            let (name, _) = fake.published.ok_or(StatusCode::NOT_FOUND)?;
            Ok(Json(json!({
                "resource": format!("{}/mcp", fake.base),
                "authorization_servers": [issuer(&fake, name)],
            })))
        }

        async fn metadata(
            State(fake): State<Shared>,
            Path(asked): Path<String>,
        ) -> Result<Json<Value>, StatusCode> {
            let fake = fake.lock().unwrap();
            let (name, token) = fake
                .published
                .filter(|(name, _)| *name == asked)
                .ok_or(StatusCode::NOT_FOUND)?;
            Ok(Json(json!({
                "issuer": issuer(&fake, name),
                "authorization_endpoint": format!("{}/{name}/authorize", fake.base),
                "token_endpoint": format!("{}/{token}", fake.base),
                "registration_endpoint": format!("{}/{name}/register", fake.base),
                "response_types_supported": ["code"],
            })))
        }

        async fn register(Path(name): Path<String>, Json(asked): Json<Value>) -> Json<Value> {
            Json(json!({
                "client_id": format!("cl-{name}"),
                "redirect_uris": asked["redirect_uris"],
            }))
        }

        /// The MCP endpoint: records what it was sent, then fails the connect.
        async fn mcp(State(fake): State<Shared>, headers: HeaderMap) -> StatusCode {
            let sent = headers
                .get(header::AUTHORIZATION)
                .map(|v| v.to_str().unwrap().to_string());
            fake.lock().unwrap().authorization.push(sent);
            StatusCode::INTERNAL_SERVER_ERROR
        }

        /// Issues tokens that have already expired, so each use refreshes.
        async fn token(
            State(fake): State<Shared>,
            Path(endpoint): Path<String>,
            Form(form): Form<BTreeMap<String, String>>,
        ) -> Json<Value> {
            let mut fake = fake.lock().unwrap();
            fake.sent.push((endpoint, form["refresh_token"].clone()));
            let n = fake.sent.len();
            Json(json!({
                "access_token": format!("at-{n}"),
                "refresh_token": format!("rt-{n}"),
                "token_type": "Bearer",
                "expires_in": 0,
            }))
        }

        struct Env {
            fake: Shared,
            state: AppState,
            server: McpServerRow,
        }

        async fn start_fake(published: Option<(&'static str, &'static str)>) -> Shared {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let fake = Arc::new(Mutex::new(Fake {
                base,
                published,
                ..Fake::default()
            }));
            let app = Router::new()
                .route("/.well-known/oauth-protected-resource/mcp", get(resource))
                .route(
                    "/.well-known/oauth-authorization-server/{name}",
                    get(metadata),
                )
                .route("/{name}/register", post(register))
                .route("/mcp", post(mcp))
                .route("/{endpoint}", post(token))
                .with_state(fake.clone());
            tokio::spawn(async move { axum::serve(listener, app).await });
            fake
        }

        /// A sign-in whose access token expired, stored with `oauth` added.
        async fn env(
            published: Option<(&'static str, &'static str)>,
            oauth: impl FnOnce(&str) -> Value,
        ) -> Env {
            let fake = start_fake(published).await;
            let base = fake.lock().unwrap().base.clone();
            let config = Config::default();
            let mut bundle = json!({
                "clientId": "cl_1",
                "redirectUri": crate::features::mcp::oauth::oauth_redirect_uri(
                    None,
                    config.server.bind.port(),
                ),
                "tokens": {
                    "access_token": "at-0",
                    "refresh_token": "rt-0",
                    "token_type": "Bearer",
                    "expires_in": 60,
                },
                "tokensReceivedAt": 1,
            });
            for (key, value) in oauth(&base).as_object().unwrap() {
                bundle[key] = value.clone();
            }
            let secrets = json!({"mcpServers": {"s1": {"oauth": bundle}}});
            let store = Store::connect_lazy("postgres://localhost/unused", "yarvis_server");
            let state = crate::testing::state_with_secrets(
                config,
                store.unwrap(),
                MemoryBackend::holding(&secrets.to_string()),
            );
            let server = serde_json::from_value(json!({
                "id": "s1",
                "name": "locker",
                "transport": "http",
                "url": format!("{base}/mcp"),
                "oauth": true,
                "createdAt": "",
                "updatedAt": "",
            }))
            .unwrap();
            Env {
                fake,
                state,
                server,
            }
        }

        impl Env {
            /// The token a connect would send, as after a restart: the
            /// provider is read from the secret store again.
            async fn access_token(&self) -> Result<String, AuthError> {
                self.state.mcp.oauth().forget("s1");
                let provider = self.provider().await;
                let url = Url::parse(self.server.url.as_deref().unwrap()).unwrap();
                connect_manager(&self.state, &provider, &url)
                    .await
                    .unwrap()
                    .expect("the bundle holds a client and tokens")
                    .get_access_token()
                    .await
            }

            fn publish(&self, name: &'static str, token: &'static str) {
                self.fake.lock().unwrap().published = Some((name, token));
            }

            fn sent(&self) -> Vec<(String, String)> {
                self.fake.lock().unwrap().sent.clone()
            }

            async fn stored(&self) -> McpOAuthCredentials {
                let secrets = read_server_secrets(&self.state, "s1").await.unwrap();
                secrets.oauth.unwrap()
            }

            async fn stored_issuer(&self) -> Option<String> {
                self.stored().await.issuer
            }

            async fn provider(&self) -> Arc<McpOAuthProvider> {
                oauth_provider_for(&self.state, &self.server)
                    .await
                    .unwrap()
                    .unwrap()
            }

            /// Starts a sign-in and returns the client id its page is opened with.
            async fn start_sign_in(&self) -> String {
                let provider = self.provider().await;
                let started = authorize_after_401(&self.state, &self.server, &provider, None).await;
                let url = started.authorization_url.as_deref().map(Url::parse);
                let Some(Ok(url)) = url else {
                    panic!("{started:?}");
                };
                let (_, id) = url.query_pairs().find(|(k, _)| k == "client_id").unwrap();
                id.into_owned()
            }

            /// The `state` of the sign-in waiting on the browser.
            async fn pending_csrf(&self) -> String {
                let url = self.provider().await.authorization_url().unwrap();
                let url = Url::parse(&url).unwrap();
                let (_, csrf) = url.query_pairs().find(|(k, _)| k == "state").unwrap();
                csrf.into_owned()
            }

            /// Points the server at a second fake, which it returns.
            async fn move_to_another_server(&mut self) -> Shared {
                let second = start_fake(None).await;
                let url = format!("{}/mcp", second.lock().unwrap().base);
                let patch = McpServerUpdate {
                    url: Some(Some(url)),
                    ..McpServerUpdate::default()
                };
                self.server = update_mcp_server(&self.state, "s1", patch)
                    .await
                    .unwrap()
                    .unwrap();
                second
            }

            /// Connects as `connect_and_sync` does, without its URL check,
            /// which refuses loopback. The fake always fails the connect.
            async fn connect(&self) {
                let url = self.server.url.clone().unwrap();
                let parsed = Url::parse(&url).unwrap();
                let auth = connect_manager(&self.state, &self.provider().await, &parsed)
                    .await
                    .unwrap();
                let transport = McpTransport::Http {
                    url,
                    headers: BTreeMap::new(),
                    auth: auth.map(Box::new),
                };
                let connected = self.state.mcp.connect("s1", "locker", transport).await;
                assert!(connected.is_err());
            }

            async fn assert_refused(&self) {
                let refused = self.access_token().await;
                assert!(
                    matches!(refused, Err(AuthError::AuthorizationRequired)),
                    "{refused:?}"
                );
            }
        }

        fn sent(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
            pairs
                .iter()
                .map(|(endpoint, token)| (endpoint.to_string(), token.to_string()))
                .collect()
        }

        #[tokio::test]
        async fn an_expired_token_refreshes() {
            let env = env(Some(("a", "token-a")), |base| {
                json!({"issuer": format!("{base}/a"), "tokenEndpoint": format!("{base}/token-a")})
            })
            .await;
            assert_eq!(env.access_token().await.unwrap(), "at-1");
            assert_eq!(env.sent(), sent(&[("token-a", "rt-0")]));
        }

        #[tokio::test]
        async fn a_second_refresh_works_after_the_first_was_saved_and_read_back() {
            let env = env(Some(("a", "token-a")), |base| {
                json!({"issuer": format!("{base}/a"), "tokenEndpoint": format!("{base}/token-a")})
            })
            .await;
            env.access_token().await.unwrap();
            assert_eq!(env.access_token().await.unwrap(), "at-2");
            assert_eq!(
                env.sent(),
                sent(&[("token-a", "rt-0"), ("token-a", "rt-1")])
            );
        }

        /// The fallback to the token endpoint is used once: after it, the
        /// issuer decides, so the endpoint alone no longer lets a refresh by.
        #[tokio::test]
        async fn a_sign_in_saved_without_an_issuer_refreshes_and_records_it() {
            let env = env(
                Some(("a", "token-a")),
                |base| json!({"tokenEndpoint": format!("{base}/token-a")}),
            )
            .await;
            assert_eq!(env.access_token().await.unwrap(), "at-1");
            let base = env.fake.lock().unwrap().base.clone();
            assert_eq!(env.stored_issuer().await, Some(format!("{base}/a")));

            env.publish("b", "token-a");
            env.assert_refused().await;
            assert_eq!(env.sent(), sent(&[("token-a", "rt-0")]));
        }

        #[tokio::test]
        async fn a_server_that_names_no_issuer_is_recorded_by_its_token_endpoint() {
            let env = env(
                None,
                |base| json!({"tokenEndpoint": format!("{base}/token")}),
            )
            .await;
            assert_eq!(env.access_token().await.unwrap(), "at-1");
            let base = env.fake.lock().unwrap().base.clone();
            assert_eq!(env.stored_issuer().await, Some(format!("{base}/token")));
            assert_eq!(env.access_token().await.unwrap(), "at-2");
        }

        #[tokio::test]
        async fn a_refresh_token_isnt_sent_to_another_issuer() {
            let env = env(Some(("b", "token-b")), |base| {
                json!({"issuer": format!("{base}/a"), "tokenEndpoint": format!("{base}/token-a")})
            })
            .await;
            env.assert_refused().await;
            assert_eq!(env.sent(), []);
        }

        #[tokio::test]
        async fn without_an_issuer_a_refresh_token_isnt_sent_to_another_endpoint() {
            let env = env(
                Some(("a", "token-b")),
                |base| json!({"tokenEndpoint": format!("{base}/token-a")}),
            )
            .await;
            env.assert_refused().await;
            assert_eq!(env.sent(), []);
        }

        /// Starting a sign-in stores the new server's endpoint before there
        /// are new tokens, so the old ones have to be gone by then.
        #[tokio::test]
        async fn a_sign_in_left_halfway_doesnt_tie_old_tokens_to_the_new_server() {
            let env = env(
                Some(("a", "token-a")),
                |base| json!({"clientSecret": "cs-a", "tokenEndpoint": format!("{base}/token-a")}),
            )
            .await;
            env.publish("b", "token-b");
            assert_eq!(env.start_sign_in().await, "cl-b");

            let stored = env.stored().await;
            assert!(stored.token_endpoint.unwrap().ends_with("/token-b"));
            assert_eq!(stored.tokens, None);
            assert_eq!(stored.client_id.as_deref(), Some("cl-b"));
            assert_eq!(stored.client_secret, None);
            assert_eq!(env.sent(), []);
        }

        #[tokio::test]
        async fn another_issuer_gets_its_own_client_even_at_the_same_token_endpoint() {
            let env = env(Some(("b", "token-a")), |base| {
                json!({
                    "authorizationServerUrl": format!("{base}/a"),
                    "tokenEndpoint": format!("{base}/token-a"),
                })
            })
            .await;
            assert_eq!(env.start_sign_in().await, "cl-b");
            let base = env.fake.lock().unwrap().base.clone();
            assert_eq!(
                env.stored().await.authorization_server_url,
                Some(format!("{base}/b"))
            );
        }

        #[tokio::test]
        async fn the_client_is_kept_when_its_issuer_moves_its_token_endpoint() {
            let env = env(Some(("a", "token-moved")), |base| {
                json!({
                    "clientSecret": "cs-a",
                    "authorizationServerUrl": format!("{base}/a"),
                    "tokenEndpoint": format!("{base}/token-a"),
                })
            })
            .await;
            assert_eq!(env.start_sign_in().await, "cl_1");
            let stored = env.stored().await;
            assert_eq!(stored.client_secret.as_deref(), Some("cs-a"));
            assert!(stored.token_endpoint.unwrap().ends_with("/token-moved"));
        }

        #[tokio::test]
        async fn the_client_is_kept_when_only_its_token_endpoint_was_recorded() {
            let env = env(
                Some(("a", "token-a")),
                |base| json!({"tokenEndpoint": format!("{base}/token-a")}),
            )
            .await;
            assert_eq!(env.start_sign_in().await, "cl_1");
            let base = env.fake.lock().unwrap().base.clone();
            assert_eq!(
                env.stored().await.authorization_server_url,
                Some(format!("{base}/a"))
            );
        }

        /// A server that names no issuer must not stay recorded under the last
        /// one's, or that one's return would look like no change.
        #[tokio::test]
        async fn going_back_to_an_issuer_after_a_server_with_none_registers_again() {
            let env = env(Some(("a", "token-a")), |base| {
                json!({
                    "authorizationServerUrl": format!("{base}/a"),
                    "tokenEndpoint": format!("{base}/token-a"),
                })
            })
            .await;
            let provider = env.provider().await;
            provider
                .save_authorization_server(None, "https://as.example.com/token".into())
                .await;
            assert_eq!(env.start_sign_in().await, "cl-a");
        }

        /// A saved server with an unexpired token, which one connect has sent it.
        async fn signed_in() -> Env {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs();
            let mut env = env(Some(("a", "token-a")), |base| {
                json!({
                    "issuer": format!("{base}/a"),
                    "tokenEndpoint": format!("{base}/token-a"),
                    "tokensReceivedAt": now,
                })
            })
            .await;
            (_, env.state.db) = crate::store::testing::store_and_db().await;
            let section = Section::from([("s1".to_string(), env.server.clone())]);
            env.state
                .settings
                .with_section_async(SETTINGS_KEY, move |_: Option<Section>| {
                    (SectionUpdate::Save(section), ())
                })
                .await
                .unwrap();
            env.connect().await;
            assert_eq!(
                env.fake.lock().unwrap().authorization,
                [Some("Bearer at-0".to_string())]
            );
            env
        }

        #[tokio::test]
        async fn a_server_moved_to_a_new_url_isnt_sent_the_old_ones_token() {
            let mut env = signed_in().await;
            let second = env.move_to_another_server().await;
            let secrets = read_server_secrets(&env.state, "s1").await.unwrap();
            assert_eq!(secrets.oauth, None);
            env.connect().await;
            assert_eq!(second.lock().unwrap().authorization, [None]);
        }

        /// As when a code exchange or refresh was waiting on the old server.
        #[tokio::test]
        async fn a_token_the_old_server_issues_after_the_move_isnt_sent_to_the_new_one() {
            let mut env = signed_in().await;
            let old = env.provider().await;
            let (tokens, received_at) =
                (old.tokens().unwrap(), old.credentials().tokens_received_at);
            let second = env.move_to_another_server().await;
            old.save_tokens(tokens, received_at).await;
            env.connect().await;
            assert_eq!(second.lock().unwrap().authorization, [None]);
        }

        /// Checks that the browser tab holding `csrf` can no longer finish its sign-in.
        async fn assert_cant_finish(env: &Env, csrf: &str) {
            let finished = complete_authorization(&env.state, "code", csrf, None).await;
            assert_eq!(
                finished.unwrap_err(),
                "unknown or expired authorization request"
            );
        }

        #[tokio::test]
        async fn a_sign_in_started_before_the_move_cant_be_finished_after_it() {
            let mut env = signed_in().await;
            env.start_sign_in().await;
            let csrf = env.pending_csrf().await;
            env.move_to_another_server().await;
            assert_cant_finish(&env, &csrf).await;
        }

        #[tokio::test]
        async fn a_code_from_the_old_authorization_server_isnt_sent_to_the_new_one() {
            let env = signed_in().await;
            env.start_sign_in().await;
            let csrf = env.pending_csrf().await;
            env.publish("b", "token-b");
            assert_eq!(env.start_sign_in().await, "cl-b");
            assert_cant_finish(&env, &csrf).await;
        }

        #[tokio::test]
        async fn a_sign_in_that_names_no_server_isnt_refreshed() {
            let env = env(Some(("a", "token-a")), |_| json!({})).await;
            env.assert_refused().await;
            assert_eq!(env.sent(), []);
        }
    }

    #[test]
    fn names_sort_without_regard_to_case() {
        let mut names = vec!["zeta", "Beta", "alpha"];
        names.sort_by(|a, b| name_order(a, b));
        assert_eq!(names, ["alpha", "Beta", "zeta"]);
    }
}
