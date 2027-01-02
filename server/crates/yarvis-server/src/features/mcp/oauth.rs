//! The MCP authorization flow (OAuth 2.1 + PKCE) for HTTP servers, on rmcp's
//! `AuthorizationManager`.
//!
//! Two stores, split by lifetime:
//!
//! - Durable: the registered client, the authorization server it was
//!   registered with, and the issued tokens. They are written to the secret
//!   store through `Core::save_mcp_oauth`, which can write only one server's
//!   `oauth` subtree. Tokens refresh on the authorization server's schedule,
//!   so the write has to work without a restart.
//! - In flight: the PKCE verifier, the CSRF `state` and the URL the user has
//!   to visit. One authorization completes inside one server run, so these
//!   stay in memory and a restart means starting over.
//!
//! Nothing here opens a browser. The authorization URL is captured and the
//! route that started the flow hands it to the frontend.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use futures_util::future::BoxFuture;
use rmcp::transport::auth::{
    AuthorizationMetadata, OAuthTokenResponse, StoredAuthorizationState, StoredCredentials,
};
use rmcp::transport::{
    AuthError, CredentialStore, OAuthHttpClient, OAuthHttpClientError, OAuthHttpClientFuture,
    OAuthHttpRedirectPolicy, OAuthHttpRequest, StateStore,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;
use yarvis_llm::url_safety::{OutboundUrlOptions, validate_outbound_url};

use crate::AppState;
use crate::features::core::Core;

/// The name Yarvis registers under with an authorization server.
pub const CLIENT_NAME: &str = "Yarvis";

/// Where an authorization server sends the browser back, on the server's
/// own origin.
pub const CALLBACK_PATH: &str = "/api/oauth/mcp/callback";

/// How long an unfinished flow lives, and how many can wait at once.
const STATE_TTL: Duration = Duration::from_secs(5 * 60);
const MAX_PENDING_STATES: usize = 64;

/// What an OAuth response body may be. Discovery documents, registration and
/// token responses are all small JSON.
const MAX_BODY_BYTES: usize = 1024 * 1024;
const MAX_REDIRECTS: usize = 5;
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);

/// The redirect URI flows register. On a server reached from other machines
/// it is the server's public origin, so a browser anywhere can finish the
/// flow. Otherwise it is the loopback port, which only this machine reaches.
pub fn oauth_redirect_uri(public_origin: Option<&str>, port: u16) -> String {
    match public_origin {
        Some(origin) => format!("{origin}{CALLBACK_PATH}"),
        None => format!("http://127.0.0.1:{port}{CALLBACK_PATH}"),
    }
}

pub fn redirect_uri(state: &AppState) -> String {
    oauth_redirect_uri(
        state.config.auth.public_origin().as_deref(),
        state.config.server.bind.port(),
    )
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// One server's OAuth bundle as the secret store keeps it, plus
/// `tokensReceivedAt` so expiry can be checked. A bundle stored without it
/// refreshes on its first 401 instead.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpOAuthCredentials {
    /// The MCP server the sign-in was made for. Missing on a bundle stored
    /// before it was recorded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub redirect_uri: Option<String>,
    /// The scopes the registration was made with. Like `redirect_uri`, a
    /// registration is only usable while this matches what we would ask for
    /// now: a token issued for too few scopes is refused per request, not at
    /// authorization time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// The issuer of the authorization server the client was registered with.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authorization_server_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_endpoint: Option<String>,
    /// The authorization server that issued `tokens`: its issuer, or its token
    /// endpoint when it names none. rmcp sends the refresh token nowhere else.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issuer: Option<String>,
    /// The raw token response.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens_received_at: Option<u64>,
}

impl McpOAuthCredentials {
    /// Reads a stored bundle, keeping only fields of the right type rather
    /// than trusting the whole value or rejecting it.
    pub fn from_stored(value: &Value) -> Option<Self> {
        let object = value.as_object()?;
        let text = |key: &str| object.get(key)?.as_str().map(str::to_string);
        Some(Self {
            server_url: text("serverUrl"),
            client_id: text("clientId"),
            client_secret: text("clientSecret"),
            redirect_uri: text("redirectUri"),
            scope: text("scope"),
            authorization_server_url: text("authorizationServerUrl"),
            token_endpoint: text("tokenEndpoint"),
            issuer: text("issuer"),
            tokens: object.get("tokens").filter(|t| t.is_object()).cloned(),
            tokens_received_at: object.get("tokensReceivedAt").and_then(Value::as_u64),
        })
    }

    fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Whether the client was registered with another authorization server
    /// than the one `metadata` describes. Issuers decide where both are known,
    /// since a server can move its token endpoint, and otherwise the token
    /// endpoints do. A bundle that names neither keeps its client.
    pub fn registered_elsewhere(&self, metadata: &AuthorizationMetadata) -> bool {
        match (&self.authorization_server_url, &metadata.issuer) {
            (Some(known), Some(current)) => known != current,
            _ => self
                .token_endpoint
                .as_ref()
                .is_some_and(|known| *known != metadata.token_endpoint),
        }
    }

    fn drop_tokens(&mut self) {
        self.tokens = None;
        self.tokens_received_at = None;
        self.issuer = None;
    }
}

/// Saves (or with `None` forgets) one server's OAuth bundle. Production
/// writes through `Core::save_mcp_oauth`; tests record what was written.
pub trait OAuthWriter: Send + Sync {
    fn save<'a>(
        &'a self,
        server_id: &'a str,
        oauth: Option<Value>,
    ) -> BoxFuture<'a, Result<(), String>>;
}

/// The writer that reaches the secret store, scoped by the core to one
/// server's `oauth` subtree.
pub struct CoreOAuthWriter(pub Core);

impl OAuthWriter for CoreOAuthWriter {
    fn save<'a>(
        &'a self,
        server_id: &'a str,
        oauth: Option<Value>,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            self.0
                .save_mcp_oauth(server_id, oauth)
                .await
                .map_err(|e| e.to_string())
        })
    }
}

/// Which half of the stored credentials to drop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Invalidate {
    All,
    Client,
    Tokens,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct McpOAuthStatus {
    /// Whether a client is registered with the authorization server.
    pub registered: bool,
    /// Whether an access token is held.
    pub authorized: bool,
    /// The scopes the authorization server granted, when it said.
    pub scope: Option<String>,
}

/// The client half of the bundle, for configuring a manager.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientInformation {
    pub client_id: String,
    pub client_secret: Option<String>,
}

#[derive(Default)]
struct ProviderState {
    credentials: McpOAuthCredentials,
    discovered_scope: Option<String>,
    authorization_url: Option<String>,
    /// The authorization server's metadata, found once per provider so a
    /// reconnect doesn't repeat discovery.
    metadata: Option<AuthorizationMetadata>,
}

/// One server's OAuth bookkeeping. Cached for the life of the process: an
/// authorization spans two HTTP requests, the one that starts it and the
/// browser's callback.
pub struct McpOAuthProvider {
    server_id: String,
    server_url: String,
    redirect_uri: String,
    scope: Option<String>,
    writer: Arc<dyn OAuthWriter>,
    state: Mutex<ProviderState>,
}

impl McpOAuthProvider {
    pub fn new(
        server_id: &str,
        server_url: &str,
        redirect_uri: &str,
        scope: Option<String>,
        seed: Option<McpOAuthCredentials>,
        writer: Arc<dyn OAuthWriter>,
    ) -> Self {
        let mut credentials = seed.unwrap_or_default();
        // A registration is bound to the redirect URI it was made with. One
        // made on another port or origin can't receive our callback, so it and
        // its tokens are dropped and the next flow registers again.
        if credentials.client_id.is_some()
            && credentials.redirect_uri.as_deref() != Some(redirect_uri)
        {
            credentials = McpOAuthCredentials::default();
        }
        // A token request in flight while the server's URL changed can store
        // the old server's tokens afterwards. They mustn't go to the new one.
        if credentials
            .server_url
            .as_deref()
            .is_some_and(|known| known != server_url)
        {
            credentials = McpOAuthCredentials::default();
        }
        Self {
            server_id: server_id.to_string(),
            server_url: server_url.to_string(),
            redirect_uri: redirect_uri.to_string(),
            scope,
            writer,
            state: Mutex::new(ProviderState {
                credentials,
                ..ProviderState::default()
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ProviderState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn server_id(&self) -> &str {
        &self.server_id
    }

    pub fn redirect_url(&self) -> &str {
        &self.redirect_uri
    }

    /// The scopes configured for this server, or failing that the ones the
    /// server advertises. `None` means asking for nothing.
    pub fn effective_scope(&self) -> Option<String> {
        self.scope
            .clone()
            .or_else(|| self.lock().discovered_scope.clone())
    }

    /// Whether a discovery round trip would tell us anything we don't have.
    pub fn needs_scope_discovery(&self) -> bool {
        self.scope.is_none() && self.lock().discovered_scope.is_none()
    }

    /// Adopts scopes read from the server's protected-resource metadata. A
    /// registration made before they were known asked for the wrong thing,
    /// so it and its token are dropped and the flow starts over.
    pub fn set_discovered_scope(&self, scope: Option<String>) {
        let Some(scope) = scope.filter(|s| !s.is_empty()) else {
            return;
        };
        let effective = self.scope.clone().unwrap_or_else(|| scope.clone());
        let mut state = self.lock();
        if state.discovered_scope.as_deref() == Some(scope.as_str()) {
            return;
        }
        state.discovered_scope = Some(scope);
        if state.credentials.client_id.is_some()
            && state.credentials.scope.as_deref() != Some(effective.as_str())
        {
            state.credentials = McpOAuthCredentials::default();
        }
    }

    /// What dynamic registration sends. rmcp builds the real request; this
    /// is the same shape, for tests and the status view.
    pub fn client_metadata(&self) -> Value {
        let mut metadata = json!({
            "client_name": CLIENT_NAME,
            "redirect_uris": [self.redirect_uri],
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            // A native app can't keep a client secret, so Yarvis registers as
            // a public client and relies on PKCE.
            "token_endpoint_auth_method": "none",
        });
        if let Some(scope) = self.effective_scope() {
            metadata["scope"] = Value::String(scope);
        }
        metadata
    }

    pub fn client_information(&self) -> Option<ClientInformation> {
        let state = self.lock();
        let client_id = state.credentials.client_id.clone()?;
        Some(ClientInformation {
            client_id,
            client_secret: state
                .credentials
                .client_secret
                .clone()
                .filter(|s| !s.is_empty()),
        })
    }

    /// Records a registration with the redirect URI and scopes it was made
    /// with, so a later change to either is noticed.
    pub async fn save_client_information(&self, client_id: String, client_secret: Option<String>) {
        let effective = self.effective_scope();
        let snapshot = {
            let mut state = self.lock();
            let c = &mut state.credentials;
            // Tokens belong to the client they were issued to.
            if c.client_id.as_deref() != Some(client_id.as_str()) {
                c.drop_tokens();
            }
            c.client_id = Some(client_id);
            c.client_secret = client_secret;
            c.redirect_uri = Some(self.redirect_uri.clone());
            c.scope = effective;
            c.clone()
        };
        self.persist(snapshot).await;
    }

    pub async fn save_authorization_server(&self, url: Option<String>, token_endpoint: String) {
        let snapshot = {
            let mut state = self.lock();
            let c = &mut state.credentials;
            c.authorization_server_url = url;
            c.token_endpoint = Some(token_endpoint);
            c.clone()
        };
        self.persist(snapshot).await;
    }

    pub fn tokens(&self) -> Option<Value> {
        self.lock().credentials.tokens.clone()
    }

    pub async fn save_tokens(&self, tokens: Value, received_at: Option<u64>) {
        let snapshot = {
            let mut state = self.lock();
            state.credentials.tokens = Some(tokens);
            state.credentials.issuer = None;
            state.credentials.tokens_received_at = received_at;
            state.authorization_url = None;
            state.credentials.clone()
        };
        self.persist(snapshot).await;
    }

    pub async fn invalidate_credentials(&self, what: Invalidate) {
        let snapshot = {
            let mut state = self.lock();
            let c = &mut state.credentials;
            match what {
                Invalidate::All => *c = McpOAuthCredentials::default(),
                Invalidate::Client => {
                    c.client_id = None;
                    c.client_secret = None;
                }
                Invalidate::Tokens => c.drop_tokens(),
            }
            c.clone()
        };
        self.persist(snapshot).await;
    }

    pub fn set_authorization_url(&self, url: String) {
        self.lock().authorization_url = Some(url);
    }

    /// The URL the last flow needs the user to open. Reading it doesn't clear
    /// it: the user may close the tab before consenting and need it again.
    pub fn authorization_url(&self) -> Option<String> {
        self.lock().authorization_url.clone()
    }

    pub fn metadata(&self) -> Option<AuthorizationMetadata> {
        self.lock().metadata.clone()
    }

    pub fn set_metadata(&self, metadata: AuthorizationMetadata) {
        self.lock().metadata = Some(metadata);
    }

    pub fn status(&self) -> McpOAuthStatus {
        let state = self.lock();
        let tokens = state.credentials.tokens.as_ref();
        McpOAuthStatus {
            registered: state.credentials.client_id.is_some(),
            authorized: tokens
                .and_then(|t| t.get("access_token"))
                .and_then(Value::as_str)
                .is_some_and(|t| !t.is_empty()),
            scope: tokens
                .and_then(|t| t.get("scope"))
                .and_then(Value::as_str)
                .map(str::to_string),
        }
    }

    pub fn credentials(&self) -> McpOAuthCredentials {
        self.lock().credentials.clone()
    }

    /// Forgets everything, here and in the secret store.
    pub async fn clear(&self) {
        {
            let mut state = self.lock();
            state.credentials = McpOAuthCredentials::default();
            state.authorization_url = None;
        }
        self.persist(McpOAuthCredentials::default()).await;
    }

    /// A failed write only warns: authorization still works for this run,
    /// it just won't survive a restart.
    async fn persist(&self, mut credentials: McpOAuthCredentials) {
        // A bundle holding only the URL is empty, so it is forgotten.
        credentials.server_url = None;
        let value = if credentials.is_empty() {
            None
        } else {
            credentials.server_url = Some(self.server_url.clone());
            match serde_json::to_value(&credentials) {
                Ok(value) => Some(value),
                Err(e) => {
                    tracing::warn!(
                        "[mcp] OAuth bundle for {} won't serialize: {e}",
                        self.server_id
                    );
                    return;
                }
            }
        };
        if let Err(e) = self.writer.save(&self.server_id, value).await {
            tracing::warn!(
                "[mcp] could not persist OAuth credentials for {}: {e}",
                self.server_id
            );
        }
    }
}

/// rmcp's view of a provider's tokens. Every save, from a code exchange or a
/// refresh, goes through the provider to the narrow writer.
pub struct ProviderCredentialStore(pub Arc<McpOAuthProvider>);

#[async_trait::async_trait]
impl CredentialStore for ProviderCredentialStore {
    async fn load(&self) -> Result<Option<StoredCredentials>, AuthError> {
        let c = self.0.credentials();
        let Some(client_id) = c.client_id else {
            return Ok(None);
        };
        // A token response that no longer parses is treated as no token, so
        // the server's 401 starts a fresh authorization instead of failing.
        let tokens = c.tokens.and_then(|value| {
            serde_json::from_value::<OAuthTokenResponse>(value)
                .map_err(|e| {
                    tracing::warn!(
                        "[mcp] stored tokens for {} unreadable: {e}",
                        self.0.server_id
                    )
                })
                .ok()
        });
        let granted = c
            .scope
            .map(|s| s.split_whitespace().map(str::to_string).collect())
            .unwrap_or_default();
        // Sign-ins saved before the issuer was recorded have only the token
        // endpoint, and rmcp won't refresh tokens that name no server.
        let issuer = c.issuer.or(c.token_endpoint);
        Ok(Some(
            StoredCredentials::new(client_id, tokens, granted, c.tokens_received_at)
                .with_issuer(issuer),
        ))
    }

    async fn save(&self, credentials: StoredCredentials) -> Result<(), AuthError> {
        let tokens = credentials
            .token_response
            .map(|t| serde_json::to_value(t).map_err(|e| AuthError::InternalError(e.to_string())))
            .transpose()?;
        let provider = &self.0;
        let snapshot = {
            let mut state = provider.lock();
            state.credentials.client_id = Some(credentials.client_id);
            if tokens.is_some() {
                state.authorization_url = None;
            }
            state.credentials.tokens = tokens;
            state.credentials.issuer = credentials.issuer;
            state.credentials.tokens_received_at =
                credentials.token_received_at.or_else(|| Some(now_secs()));
            state.credentials.clone()
        };
        provider.persist(snapshot).await;
        Ok(())
    }

    async fn clear(&self) -> Result<(), AuthError> {
        self.0.invalidate_credentials(Invalidate::All).await;
        Ok(())
    }
}

struct PendingState {
    server_id: String,
    issued_at: Instant,
    /// The callback took it. Kept until rmcp deletes it after the exchange.
    consumed: bool,
    stored: StoredAuthorizationState,
}

/// The flows waiting on a browser, shared by every server so a callback can
/// find which server its `state` belongs to.
#[derive(Default)]
pub struct PendingStates {
    by_csrf: Mutex<HashMap<String, PendingState>>,
}

impl PendingStates {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, PendingState>> {
        self.by_csrf.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn remember(&self, csrf: &str, server_id: &str, stored: StoredAuthorizationState) {
        let mut map = self.lock();
        map.retain(|_, entry| entry.issued_at.elapsed() <= STATE_TTL);
        while map.len() >= MAX_PENDING_STATES {
            let Some(oldest) = map
                .iter()
                .min_by_key(|(_, entry)| entry.issued_at)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            map.remove(&oldest);
        }
        map.insert(
            csrf.to_string(),
            PendingState {
                server_id: server_id.to_string(),
                issued_at: Instant::now(),
                consumed: false,
                stored,
            },
        );
    }

    /// The server a callback's `state` belongs to, once. `None` when it is
    /// unknown, expired or already used.
    pub fn consume(&self, csrf: &str) -> Option<String> {
        let mut map = self.lock();
        let entry = map.get_mut(csrf)?;
        if entry.consumed || entry.issued_at.elapsed() > STATE_TTL {
            map.remove(csrf);
            return None;
        }
        entry.consumed = true;
        Some(entry.server_id.clone())
    }

    fn load(&self, csrf: &str) -> Option<StoredAuthorizationState> {
        self.lock()
            .get(csrf)
            .filter(|entry| entry.issued_at.elapsed() <= STATE_TTL)
            .map(|entry| entry.stored.clone())
    }

    fn delete(&self, csrf: &str) {
        self.lock().remove(csrf);
    }

    pub fn forget_server(&self, server_id: &str) {
        self.lock().retain(|_, entry| entry.server_id != server_id);
    }
}

/// rmcp's PKCE and CSRF storage for one server's flows.
pub struct ServerStateStore {
    pub server_id: String,
    pub pending: Arc<PendingStates>,
}

#[async_trait::async_trait]
impl StateStore for ServerStateStore {
    async fn save(&self, csrf: &str, state: StoredAuthorizationState) -> Result<(), AuthError> {
        self.pending.remember(csrf, &self.server_id, state);
        Ok(())
    }

    async fn load(&self, csrf: &str) -> Result<Option<StoredAuthorizationState>, AuthError> {
        Ok(self.pending.load(csrf))
    }

    async fn delete(&self, csrf: &str) -> Result<(), AuthError> {
        self.pending.delete(csrf);
        Ok(())
    }
}

/// The static outbound check for anything not on the MCP server's own
/// origin. That origin was checked when the server was saved, and every tool
/// call goes to it.
///
/// OAuth is why this is needed: the authorization server, its registration
/// and token endpoints are all named by documents the MCP server serves, so
/// none of them passed the check made when the server was configured.
///
/// Only the static half of the guard runs, not the DNS-resolving half. MCP
/// servers are often on a VPN, where names resolve into CGNAT or
/// unique-local space, and refusing those would refuse the servers this
/// feature exists for.
pub fn check_off_server(url: &Url, server_origin: &url::Origin) -> Result<(), String> {
    if &url.origin() == server_origin {
        return Ok(());
    }
    validate_outbound_url(url.as_str(), OutboundUrlOptions::default())
        .map(|_| ())
        .map_err(|e| format!("refused {}: {e}", url.origin().ascii_serialization()))
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct GuardError(String);

/// Every OAuth request rmcp makes, with the off-server check on the request
/// and on each redirect hop.
pub struct GuardedOAuthHttp {
    server_origin: url::Origin,
    follow: reqwest::Client,
    stop: reqwest::Client,
}

impl GuardedOAuthHttp {
    pub fn new(server_url: &Url) -> Result<Self, String> {
        yarvis_llm::http::ensure_crypto_provider();
        let origin = server_url.origin();
        let hop_origin = origin.clone();
        let follow_policy = reqwest::redirect::Policy::custom(move |attempt| {
            if let Err(e) = check_off_server(attempt.url(), &hop_origin) {
                attempt.error(GuardError(e))
            } else if attempt.previous().len() > MAX_REDIRECTS {
                attempt.error(GuardError("too many redirects".into()))
            } else {
                attempt.follow()
            }
        });
        let build = |policy| {
            reqwest::Client::builder()
                .timeout(HTTP_TIMEOUT)
                .redirect(policy)
                .build()
                .map_err(|e| e.to_string())
        };
        Ok(Self {
            server_origin: origin,
            follow: build(follow_policy)?,
            stop: build(reqwest::redirect::Policy::none())?,
        })
    }

    /// A GET for a small JSON document, through the same checks. `None` for
    /// anything but a 2xx JSON body.
    pub async fn get_json(&self, url: &Url) -> Option<Value> {
        check_off_server(url, &self.server_origin).ok()?;
        let response = self
            .follow
            .get(url.clone())
            .header("accept", "application/json")
            .send()
            .await
            .ok()?;
        if !response.status().is_success() {
            return None;
        }
        let body = read_capped(response).await.ok()?;
        serde_json::from_slice(&body).ok()
    }
}

async fn read_capped(response: reqwest::Response) -> Result<Vec<u8>, OAuthHttpClientError> {
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        if chunk.len() > MAX_BODY_BYTES - body.len() {
            return Err(Box::new(GuardError("OAuth response body too large".into())));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

impl OAuthHttpClient for GuardedOAuthHttp {
    fn execute(&self, request: OAuthHttpRequest) -> OAuthHttpClientFuture<'_> {
        Box::pin(async move {
            let OAuthHttpRequest {
                request,
                redirect_policy,
                ..
            } = request;
            let request = reqwest::Request::try_from(request)?;
            check_off_server(request.url(), &self.server_origin).map_err(GuardError)?;
            let client = match redirect_policy {
                OAuthHttpRedirectPolicy::Follow => &self.follow,
                // Not following is the safe reading of a policy we don't know.
                _ => &self.stop,
            };
            let response = client.execute(request).await?;
            let mut out = oauth2::http::Response::builder()
                .status(response.status())
                .version(response.version());
            for (name, value) in response.headers() {
                out = out.header(name, value);
            }
            Ok(out.body(read_capped(response).await?)?)
        })
    }
}

/// Asks the server which scopes its protected resource uses, so a flow can
/// request them without the user knowing their names.
///
/// A token issued for no scopes is still a valid token. The authorization
/// succeeds and the server only refuses later, per request, as an error
/// inside an otherwise-200 response. Asking up front avoids that.
///
/// Two candidates, per RFC 9728: the path-scoped document, then the
/// origin-wide one. `None` when neither answers, so the caller proceeds
/// unscoped: some servers need no scopes.
pub async fn discover_protected_resource_scopes(
    server_url: &Url,
    http: &GuardedOAuthHttp,
) -> Option<String> {
    let path = server_url.path().trim_end_matches('/');
    let candidates = [
        format!("/.well-known/oauth-protected-resource{path}"),
        "/.well-known/oauth-protected-resource".to_string(),
    ];
    for candidate in candidates {
        let Ok(url) = server_url.join(&candidate) else {
            continue;
        };
        let Some(body) = http.get_json(&url).await else {
            continue;
        };
        let Some(supported) = body.get("scopes_supported").and_then(Value::as_array) else {
            continue;
        };
        let scopes: Vec<&str> = supported
            .iter()
            .filter_map(Value::as_str)
            .filter(|s| !s.is_empty())
            .collect();
        if !scopes.is_empty() {
            return Some(scopes.join(" "));
        }
    }
    None
}

/// One provider per server, plus the flows waiting on a browser.
#[derive(Default)]
pub struct OAuthProviders {
    /// Keyed by server id, with the `url|redirect|scope` the provider was
    /// built for: a change to any of them rebuilds it.
    by_server: Mutex<HashMap<String, (String, Arc<McpOAuthProvider>)>>,
    pub pending: Arc<PendingStates>,
    /// The manager that issued each server's pending authorization URL. Its
    /// metadata and client are what the code exchange needs.
    flows: Mutex<HashMap<String, rmcp::transport::AuthorizationManager>>,
}

impl OAuthProviders {
    fn key(server_url: &str, redirect_uri: &str, scope: Option<&str>) -> String {
        format!("{server_url}|{redirect_uri}|{}", scope.unwrap_or(""))
    }

    /// The cached provider, when it was built for this URL, redirect and scope.
    pub fn cached(
        &self,
        server_id: &str,
        server_url: &str,
        redirect_uri: &str,
        scope: Option<&str>,
    ) -> Option<Arc<McpOAuthProvider>> {
        let key = Self::key(server_url, redirect_uri, scope);
        let map = self.by_server.lock().unwrap_or_else(|e| e.into_inner());
        map.get(server_id)
            .filter(|(k, _)| *k == key)
            .map(|(_, p)| p.clone())
    }

    /// Caches `provider`, unless another request cached one for the same key
    /// first. Returns the one in the cache.
    pub fn insert(&self, provider: McpOAuthProvider) -> Arc<McpOAuthProvider> {
        let key = Self::key(
            &provider.server_url,
            &provider.redirect_uri,
            provider.scope.as_deref(),
        );
        let mut map = self.by_server.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((k, existing)) = map.get(&provider.server_id)
            && *k == key
        {
            return existing.clone();
        }
        let provider = Arc::new(provider);
        map.insert(provider.server_id.clone(), (key, provider.clone()));
        provider
    }

    pub fn set_flow(&self, server_id: &str, manager: rmcp::transport::AuthorizationManager) {
        self.flows
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(server_id.to_string(), manager);
    }

    pub fn take_flow(&self, server_id: &str) -> Option<rmcp::transport::AuthorizationManager> {
        self.flows
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(server_id)
    }

    /// Drops a server's provider, flow and pending states, as when the
    /// server is deleted.
    pub fn forget(&self, server_id: &str) {
        self.by_server
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(server_id);
        self.take_flow(server_id);
        self.pending.forget_server(server_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "https://mcp.example.com/mcp";
    const REDIRECT: &str = "http://127.0.0.1:5000/api/oauth/mcp/callback";

    /// Records every bundle written, as the secret store would hold it.
    #[derive(Default)]
    pub(crate) struct Recorder(pub Mutex<Vec<(String, Option<Value>)>>);

    impl OAuthWriter for Recorder {
        fn save<'a>(
            &'a self,
            server_id: &'a str,
            oauth: Option<Value>,
        ) -> BoxFuture<'a, Result<(), String>> {
            self.0.lock().unwrap().push((server_id.to_string(), oauth));
            Box::pin(async { Ok(()) })
        }
    }

    fn writer() -> Arc<Recorder> {
        Arc::new(Recorder::default())
    }

    fn provider(scope: Option<&str>, seed: Option<McpOAuthCredentials>) -> McpOAuthProvider {
        McpOAuthProvider::new(
            "s1",
            URL,
            REDIRECT,
            scope.map(str::to_string),
            seed,
            writer(),
        )
    }

    fn seeded(scope: Option<&str>) -> McpOAuthCredentials {
        McpOAuthCredentials {
            client_id: Some("cl_1".into()),
            redirect_uri: Some(REDIRECT.into()),
            scope: scope.map(str::to_string),
            tokens: Some(json!({"access_token": "at", "token_type": "Bearer"})),
            ..Default::default()
        }
    }

    fn access_token(p: &McpOAuthProvider) -> Option<String> {
        p.tokens()?
            .get("access_token")?
            .as_str()
            .map(str::to_string)
    }

    mod provider {
        use super::*;

        #[test]
        fn registers_as_a_public_client_on_the_current_redirect_uri() {
            let p = provider(Some("api:read"), None);
            let metadata = p.client_metadata();
            assert_eq!(metadata["redirect_uris"], json!([REDIRECT]));
            assert_eq!(metadata["token_endpoint_auth_method"], "none");
            assert_eq!(metadata["scope"], "api:read");
            assert!(
                metadata["grant_types"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("refresh_token"))
            );
        }

        #[test]
        fn omits_scope_entirely_when_none_is_configured() {
            assert!(
                provider(None, None)
                    .client_metadata()
                    .get("scope")
                    .is_none()
            );
        }

        #[test]
        fn reuses_a_registration_made_on_the_same_redirect_uri() {
            let p = provider(None, Some(seeded(None)));
            assert_eq!(p.client_information().unwrap().client_id, "cl_1");
            assert_eq!(access_token(&p).as_deref(), Some("at"));
        }

        #[test]
        fn discards_a_registration_made_on_a_different_port_tokens_included() {
            let mut seed = seeded(None);
            seed.redirect_uri = Some("http://127.0.0.1:4999/api/oauth/mcp/callback".into());
            let p = provider(None, Some(seed));
            assert!(p.client_information().is_none());
            assert!(p.tokens().is_none());
        }

        #[tokio::test]
        async fn records_the_registrations_redirect_uri_when_saving_client_information() {
            let w = writer();
            let p = McpOAuthProvider::new("s1", URL, REDIRECT, None, None, w.clone());
            p.save_client_information("cl_2".into(), None).await;
            assert_eq!(p.client_information().unwrap().client_id, "cl_2");
            assert!(p.status().registered);
            let saved = w.0.lock().unwrap().last().cloned().unwrap();
            assert_eq!(saved.0, "s1");
            assert_eq!(saved.1.unwrap()["redirectUri"], REDIRECT);
        }

        #[tokio::test]
        async fn a_new_registration_drops_the_old_clients_tokens_and_their_issuer() {
            let mut seed = seeded(None);
            seed.issuer = Some("https://as.example.com".into());
            let p = provider(None, Some(seed));
            p.invalidate_credentials(Invalidate::Client).await;
            p.save_client_information("cl_2".into(), None).await;
            assert!(p.tokens().is_none());
            assert_eq!(p.credentials().issuer, None);
        }

        #[test]
        fn captures_the_authorization_url_instead_of_opening_a_browser() {
            let p = provider(None, None);
            assert!(p.authorization_url().is_none());
            p.set_authorization_url("https://as.example.com/authorize?client_id=cl".into());
            assert_eq!(
                p.authorization_url().as_deref(),
                Some("https://as.example.com/authorize?client_id=cl")
            );
        }

        #[tokio::test]
        async fn clears_the_pending_authorization_url_once_tokens_arrive() {
            let p = provider(None, None);
            p.set_authorization_url("https://as.example.com/authorize".into());
            p.save_tokens(json!({"access_token": "at", "token_type": "Bearer"}), None)
                .await;
            assert!(p.authorization_url().is_none());
            assert!(p.status().authorized);
        }

        #[tokio::test]
        async fn drops_only_the_requested_half_when_credentials_are_invalidated() {
            let mut seed = seeded(None);
            seed.issuer = Some("https://as.example.com".into());
            let p = provider(None, Some(seed));
            p.invalidate_credentials(Invalidate::Tokens).await;
            assert!(p.tokens().is_none());
            assert_eq!(p.credentials().issuer, None);
            assert_eq!(p.client_information().unwrap().client_id, "cl_1");

            p.invalidate_credentials(Invalidate::All).await;
            assert!(p.client_information().is_none());
        }

        #[tokio::test]
        async fn forgets_everything_when_cleared() {
            let w = writer();
            let p = McpOAuthProvider::new("s1", URL, REDIRECT, None, Some(seeded(None)), w.clone());
            p.clear().await;
            assert_eq!(
                p.status(),
                McpOAuthStatus {
                    registered: false,
                    authorized: false,
                    scope: None
                }
            );
            // An empty bundle is a delete, not an empty object.
            assert_eq!(*w.0.lock().unwrap(), [("s1".to_string(), None)]);
        }
    }

    mod discovered_scopes_on_the_provider {
        use super::*;

        #[test]
        fn asks_for_the_discovered_scopes_when_none_are_configured() {
            let p = provider(None, None);
            assert!(p.needs_scope_discovery());
            p.set_discovered_scope(Some("api:read tools:execute".into()));
            assert_eq!(p.client_metadata()["scope"], "api:read tools:execute");
            assert!(!p.needs_scope_discovery());
        }

        #[test]
        fn lets_a_configured_scope_win_and_skips_discovery_entirely() {
            let p = provider(Some("api:read"), None);
            assert!(!p.needs_scope_discovery());
            p.set_discovered_scope(Some("api:read api:write tools:execute".into()));
            assert_eq!(p.client_metadata()["scope"], "api:read");
        }

        #[test]
        fn discards_a_registration_made_before_the_scopes_were_known() {
            // Registering with no scope yields a token the server accepts at
            // authorization time and then refuses on every request.
            let p = provider(None, Some(seeded(None)));
            assert!(p.client_information().is_some());
            p.set_discovered_scope(Some("api:read".into()));
            assert!(p.client_information().is_none());
            assert!(p.tokens().is_none());
        }

        #[test]
        fn keeps_a_registration_that_already_asked_for_those_scopes() {
            let p = provider(None, Some(seeded(Some("api:read"))));
            p.set_discovered_scope(Some("api:read".into()));
            assert_eq!(p.client_information().unwrap().client_id, "cl_1");
            assert_eq!(access_token(&p).as_deref(), Some("at"));
        }

        #[test]
        fn keeps_a_registration_when_discovery_turns_up_nothing() {
            // Discovery failing must not look like a scope change.
            let p = provider(None, Some(seeded(Some("api:read"))));
            p.set_discovered_scope(None);
            assert_eq!(p.client_information().unwrap().client_id, "cl_1");
            assert_eq!(access_token(&p).as_deref(), Some("at"));
        }

        #[tokio::test]
        async fn records_the_scopes_it_registered_with() {
            let p = provider(None, None);
            p.set_discovered_scope(Some("api:read".into()));
            p.save_client_information("cl_2".into(), None).await;
            p.set_discovered_scope(Some("api:read".into()));
            assert_eq!(p.client_information().unwrap().client_id, "cl_2");
        }
    }

    mod authorization_state {
        use super::*;
        use oauth2::{CsrfToken, PkceCodeVerifier};

        fn stored() -> StoredAuthorizationState {
            StoredAuthorizationState::new(
                &PkceCodeVerifier::new("v".repeat(43)),
                &CsrfToken::new("csrf".into()),
            )
        }

        #[test]
        fn resolves_a_saved_state_back_to_its_server_once() {
            let pending = PendingStates::default();
            pending.remember("st", "s-state", stored());
            assert_eq!(pending.consume("st").as_deref(), Some("s-state"));
            assert_eq!(pending.consume("st"), None);
        }

        #[test]
        fn refuses_a_state_it_never_issued() {
            assert_eq!(PendingStates::default().consume("not-a-real-state"), None);
        }

        #[test]
        fn keeps_at_most_the_newest_pending_states() {
            let pending = PendingStates::default();
            for i in 0..=MAX_PENDING_STATES {
                pending.remember(&format!("st{i}"), "s", stored());
            }
            assert_eq!(pending.consume("st0"), None);
            assert!(
                pending
                    .consume(&format!("st{MAX_PENDING_STATES}"))
                    .is_some()
            );
        }

        #[test]
        fn forgetting_a_server_drops_its_states() {
            let pending = PendingStates::default();
            pending.remember("a", "s1", stored());
            pending.remember("b", "s2", stored());
            pending.forget_server("s1");
            assert_eq!(pending.consume("a"), None);
            assert_eq!(pending.consume("b").as_deref(), Some("s2"));
        }
    }

    mod providers {
        use super::*;

        fn build(redirect: &str, scope: Option<&str>) -> McpOAuthProvider {
            McpOAuthProvider::new(
                "s1",
                URL,
                redirect,
                scope.map(str::to_string),
                None,
                writer(),
            )
        }

        #[test]
        fn caches_one_provider_per_server_so_a_flow_spans_both_requests() {
            let providers = OAuthProviders::default();
            let first = providers.insert(build(REDIRECT, None));
            let cached = providers.cached("s1", URL, REDIRECT, None).unwrap();
            assert!(Arc::ptr_eq(&first, &cached));
            providers.forget("s1");
            assert!(providers.cached("s1", URL, REDIRECT, None).is_none());
        }

        #[test]
        fn rebuilds_when_the_servers_url_changes() {
            let providers = OAuthProviders::default();
            providers.insert(build(REDIRECT, None));
            let moved = providers.cached("s1", "https://other.example.com/mcp", REDIRECT, None);
            assert!(moved.is_none());
        }

        #[test]
        fn rebuilds_when_the_redirect_uri_changes() {
            let providers = OAuthProviders::default();
            providers.insert(build(REDIRECT, None));
            let other = "http://127.0.0.1:5001/api/oauth/mcp/callback";
            assert!(providers.cached("s1", URL, other, None).is_none());
            let second = providers.insert(build(other, None));
            assert_eq!(second.redirect_url(), other);
        }

        #[test]
        fn rebuilds_when_the_requested_scope_changes() {
            let providers = OAuthProviders::default();
            providers.insert(build(REDIRECT, None));
            assert!(
                providers
                    .cached("s1", URL, REDIRECT, Some("api:read"))
                    .is_none()
            );
            let second = providers.insert(build(REDIRECT, Some("api:read")));
            assert_eq!(second.client_metadata()["scope"], "api:read");
        }
    }

    mod redirect {
        use super::*;

        #[test]
        fn points_at_the_servers_own_loopback_port() {
            assert_eq!(
                oauth_redirect_uri(None, 61234),
                "http://127.0.0.1:61234/api/oauth/mcp/callback"
            );
        }

        #[test]
        fn points_at_the_servers_origin_when_it_is_reached_from_other_machines() {
            assert_eq!(
                oauth_redirect_uri(Some("https://mini.example.ts.net"), 61234),
                "https://mini.example.ts.net/api/oauth/mcp/callback"
            );
        }
    }

    mod stored_bundle {
        use super::*;

        #[test]
        fn parses_the_oauth_subtree() {
            let c = McpOAuthCredentials::from_stored(&json!({
                "clientId": "cl_1",
                "redirectUri": "http://127.0.0.1:5000/oauth/mcp/callback",
                "authorizationServerUrl": "https://as.example.com",
                "tokenEndpoint": "https://as.example.com/token",
                "tokens": {"access_token": "at", "token_type": "Bearer"},
            }))
            .unwrap();
            assert_eq!(c.client_id.as_deref(), Some("cl_1"));
            assert_eq!(
                c.redirect_uri.as_deref(),
                Some("http://127.0.0.1:5000/oauth/mcp/callback")
            );
            assert_eq!(
                c.tokens,
                Some(json!({"access_token": "at", "token_type": "Bearer"}))
            );
        }

        #[test]
        fn drops_a_non_object_one() {
            assert!(McpOAuthCredentials::from_stored(&json!("nope")).is_none());
        }

        #[test]
        fn drops_non_string_oauth_fields_rather_than_trusting_them() {
            let c = McpOAuthCredentials::from_stored(
                &json!({"clientId": 42, "tokens": ["not", "an", "object"]}),
            )
            .unwrap();
            assert!(c.client_id.is_none());
            assert!(c.tokens.is_none());
        }

        #[test]
        fn round_trips_through_the_stored_shape() {
            let mut c = seeded(Some("api:read"));
            c.issuer = Some("https://as.example.com".into());
            let value = serde_json::to_value(&c).unwrap();
            assert_eq!(McpOAuthCredentials::from_stored(&value).unwrap(), c);
        }
    }

    #[tokio::test]
    async fn a_token_save_from_rmcp_reaches_the_writer() {
        let w = writer();
        let p = Arc::new(McpOAuthProvider::new(
            "s1",
            URL,
            REDIRECT,
            None,
            Some(seeded(None)),
            w.clone(),
        ));
        p.set_authorization_url("https://as.example.com/authorize".into());
        let store = ProviderCredentialStore(p.clone());
        let mut loaded = store.load().await.unwrap().unwrap();
        assert_eq!(loaded.client_id, "cl_1");
        assert!(loaded.token_response.is_some());

        loaded.token_received_at = Some(42);
        store.save(loaded).await.unwrap();
        assert!(p.authorization_url().is_none());
        let saved = w.0.lock().unwrap().last().cloned().unwrap().1.unwrap();
        assert_eq!(saved["clientId"], "cl_1");
        assert_eq!(saved["tokens"]["access_token"], "at");
        assert_eq!(saved["tokensReceivedAt"], 42);
    }

    mod guard {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        use axum::Router;
        use axum::response::Redirect;
        use axum::routing::get;

        use super::*;

        /// A loopback server with `/doc` (JSON), and `/away` redirecting to
        /// `target`. Returns its base URL.
        async fn serve(target: String) -> Url {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let app = Router::new()
                .route("/doc", get(|| async { axum::Json(json!({"ok": true})) }))
                .route("/home", get(|| async { Redirect::temporary("/doc") }))
                .route(
                    "/away",
                    get(move || async move { Redirect::temporary(&target) }),
                );
            tokio::spawn(async move { axum::serve(listener, app).await });
            Url::parse(&base).unwrap()
        }

        /// A second loopback server that counts the requests it gets.
        async fn counter() -> (String, Arc<AtomicUsize>) {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/doc", listener.local_addr().unwrap());
            let hits = Arc::new(AtomicUsize::new(0));
            let seen = hits.clone();
            let app = Router::new().route(
                "/doc",
                get(move || {
                    seen.fetch_add(1, Ordering::SeqCst);
                    async { axum::Json(json!({"ok": true})) }
                }),
            );
            tokio::spawn(async move { axum::serve(listener, app).await });
            (url, hits)
        }

        #[test]
        fn the_servers_own_origin_passes_even_on_loopback() {
            let server = Url::parse("http://127.0.0.1:4000/mcp").unwrap();
            let own = Url::parse("http://127.0.0.1:4000/.well-known/x").unwrap();
            assert!(check_off_server(&own, &server.origin()).is_ok());
        }

        #[test]
        fn anywhere_else_gets_the_outbound_check() {
            let server = Url::parse("https://mcp.example.com/mcp").unwrap();
            for url in [
                "http://169.254.169.254/latest/meta-data",
                "http://127.0.0.1:4000/token",
                "http://10.0.0.1/register",
                "file:///etc/passwd",
            ] {
                let url = Url::parse(url).unwrap();
                assert!(check_off_server(&url, &server.origin()).is_err(), "{url}");
            }
            let elsewhere = Url::parse("https://auth.example.com/token").unwrap();
            assert!(check_off_server(&elsewhere, &server.origin()).is_ok());
        }

        #[tokio::test]
        async fn follows_a_redirect_that_stays_on_the_server() {
            let base = serve(String::new()).await;
            let http = GuardedOAuthHttp::new(&base).unwrap();
            let got = http.get_json(&base.join("/home").unwrap()).await;
            assert_eq!(got, Some(json!({"ok": true})));
        }

        /// A discovery document's redirect is a hop rmcp never checked, so
        /// the guard runs on it and the refused host is never contacted.
        #[tokio::test]
        async fn refuses_a_redirect_hop_off_the_server() {
            let (elsewhere, hits) = counter().await;
            let base = serve(elsewhere).await;
            let http = GuardedOAuthHttp::new(&base).unwrap();
            assert_eq!(http.get_json(&base.join("/away").unwrap()).await, None);
            assert_eq!(hits.load(Ordering::SeqCst), 0);
        }

        #[tokio::test]
        async fn refuses_a_redirect_to_the_metadata_address() {
            let base = serve("http://169.254.169.254/latest/meta-data".into()).await;
            let http = GuardedOAuthHttp::new(&base).unwrap();
            assert_eq!(http.get_json(&base.join("/away").unwrap()).await, None);
        }
    }
}
