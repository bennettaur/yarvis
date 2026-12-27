//! The Yarvis server. See `docs/client-server.md` for the design.

pub mod agent_policy;
pub mod approvals;
pub mod auth;
pub mod compression;
pub mod config;
pub mod core_api;
pub mod custom_providers;
pub mod database_url;
pub mod db_notify;
pub mod devices;
pub mod disk;
pub mod embeddings_secrets;
pub mod endpoints;
pub mod error;
pub mod events;
pub mod factory_lines;
pub mod features;
pub mod harness;
pub mod http_guard;
pub mod instance;
pub mod mcp;
pub mod pty;
pub mod rate_limit;
pub mod secret_blob;
pub mod secret_migration;
pub mod secret_store;
pub mod security_keys;
pub mod session_listener;
pub mod session_tokens;
pub mod settings;
pub mod socket_dir;
pub mod ssh_agent;
pub mod store;
pub mod testing;
pub mod vault;
pub mod web;

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::{FromRef, State};
use axum::routing::{get, post};

use crate::approvals::Approvals;
use crate::auth::account::Account;
use crate::auth::{Auth, Authed, DeviceContext, Read};
use crate::config::Config;
use crate::events::EventLog;
use crate::pty::{PtyManager, PtyOptions, SessionAccess};
use crate::rate_limit::RateLimiter;
use crate::secret_blob::SecretBlob;
use crate::session_tokens::SessionTokens;
use crate::settings::SettingsStore;
use crate::ssh_agent::SshAgent;
use crate::store::Store;
use crate::vault::Vault;

/// Enough for a person retyping a passphrase or code, few enough that a script
/// gets nowhere before the account lockout.
const AUTH_REQUESTS_PER_MINUTE: u32 = 30;

/// State every route can reach. Modules that need their own state add a
/// field here and build it in [`AppState::new`].
#[derive(Clone)]
pub struct AppState {
    pub config: Arc<Config>,
    pub store: Store,
    pub auth: Auth,
    pub events: EventLog,
    pub account: Account,
    pub approvals: Approvals,
    /// Shared by the routes that need no token.
    pub auth_limiter: RateLimiter,
    /// Locked until its passphrase or the recovery key opens it. Only used when
    /// `secrets.backend = "vault"`.
    pub vault: Vault,
    /// Runs only while the vault is unlocked, and never when
    /// `ssh_agent.enabled` is off.
    pub ssh_agent: SshAgent,
    pub settings: SettingsStore,
    pub secrets: SecretBlob,
    pub pty: PtyManager,
    /// The app data, in the `public` schema. Never ready until `main`
    /// connects and migrates it.
    pub db: yarvis_db::Db,
    /// The database URL and where it came from, for Settings to show. `main`
    /// fills it in; `AppState::new` only gets the store.
    pub database: Option<database_url::DatabaseUrl>,
    /// Changes to the app data, from any process. `main` starts it once `db`
    /// is migrated.
    pub db_notify: db_notify::DbNotify,
    /// Live attention updates for `/api/attention/stream`, fed by `db_notify`.
    pub attention: features::attention::AttentionHub,
    /// The Google client and the OAuth flows in progress.
    pub google: features::google::Google,
    /// Where Claude Code keeps its sessions, plans and history: `CLAUDE_HOME`,
    /// else `~/.claude`. A field rather than a lookup
    /// per request so a test can point it at a temp directory.
    pub claude_home: std::path::PathBuf,
    /// Which instance this is and whether it runs the machine's background
    /// work. Read once from the environment.
    pub instance: instance::Instance,
    pub session_tokens: Arc<SessionTokens>,
    /// Where the session listener serves `/ingest`, `/mcp` and `/browser`;
    /// none until `main` binds it.
    pub session_port: session_listener::SessionPort,
    /// Where the GitHub and Google clients send requests.
    pub endpoints: Arc<endpoints::ServiceEndpoints>,
    pub readiness: features::startup::Readiness,
    pub log_tail: features::logs::LogTail,
    pub tool_approvals: features::mcp::approvals::ToolApprovals,
    pub mounted_tools: features::mcp::mounted_tools::MountedTools,
    /// Chats with a turn running, which can't be deleted.
    pub running_turns: features::chat::running::RunningTurns,
    pub mcp: features::mcp::McpManager,
    pub questions: features::questions::State,
    pub attention_permissions: features::attention::permissions::PendingPermissions,
    pub activity: features::activity::ActivityHub,
    pub browser: features::browser::BrowserBridge,
    pub channel: features::channel::ChannelHub,
    pub agent_runs: features::agent_runs::State,
    pub workspaces: features::workspaces::State,
    pub review_workspaces: features::review_workspaces::State,
    pub review_prep: features::review_prep::State,
    pub pr: features::pr::State,
    pub digest: features::digest::State,
    pub heads_down: features::heads_down::State,
    /// The caffeinate this server runs to keep its machine awake, if any.
    pub keep_awake: features::keep_awake::State,
    pub artifacts: features::artifacts::ArtifactsHub,
    pub mcp_server: features::mcp_server::State,
    pub offload: features::offload::State,
    pub telegram: features::telegram::State,
    /// The GitHub, Azure and Boards caches and HTTP clients.
    pub forge: features::github::State,
    pub memory: features::memory::State,
    pub agents: features::agents::State,
    pub help: features::help::State,
    /// Where web searches go and how pages are fetched. A field so a test can
    /// point both at a fake server.
    pub web: features::web::State,
    /// The runner the factory's container runtime support starts programs with.
    pub factory_containers: features::factory::containers::State,
    /// The vendor roots a security key's attestation must chain to. A field so
    /// a test can register a key of its own making.
    pub security_key_roots: security_keys::Roots,
}

impl AppState {
    pub fn new(config: Config, store: Store) -> Self {
        // No I/O: settings and secrets are read on use.
        let settings = SettingsStore::new(SettingsStore::default_path());
        let vault = Vault::new(&config.server.data_dir);
        let secrets = SecretBlob::from_config(config.secrets.backend, settings.clone(), &vault);
        Self::with_stores(config, store, settings, secrets, vault)
    }

    /// The app over the given settings file and secrets blob. Every part that
    /// reads either, the PTY manager included, gets these.
    pub fn with_stores(
        config: Config,
        store: Store,
        settings: SettingsStore,
        secrets: SecretBlob,
        vault: Vault,
    ) -> Self {
        let events = EventLog::new(store.clone());
        let session_tokens = Arc::new(SessionTokens::new());
        let session_port = session_listener::SessionPort::default();
        let endpoints = Arc::new(endpoints::ServiceEndpoints::from_env());
        let pty = PtyManager::new(
            settings.clone(),
            secrets.clone(),
            events.clone(),
            config.ssh_agent.clone(),
            SessionAccess {
                tokens: session_tokens.clone(),
                port: session_port.clone(),
            },
            PtyOptions {
                path: config.server.spawn_path().map(str::to_string),
                ..PtyOptions::default()
            },
        );
        pty.set_server_ssh_agent(ssh_agent::configured_socket(&config));
        let instance = instance::Instance::from_env();
        Self {
            account: Account::new(store.clone()),
            approvals: Approvals::new(store.clone(), events.clone(), &instance.name),
            auth_limiter: RateLimiter::new(AUTH_REQUESTS_PER_MINUTE, Duration::from_secs(60)),
            vault,
            ssh_agent: SshAgent::default(),
            settings,
            secrets,
            pty,
            db: yarvis_db::Db::unavailable(),
            config: Arc::new(config),
            auth: Auth::new(store.clone()),
            events,
            store,
            database: None,
            db_notify: db_notify::DbNotify::new(&[
                features::alarms::CHANNEL,
                features::attention::hub::CHANNEL,
            ]),
            attention: features::attention::AttentionHub::default(),
            google: features::google::Google::new(endpoints.google.clone()),
            claude_home: features::cc::default_claude_home(),
            instance,
            session_tokens,
            session_port,
            endpoints: endpoints.clone(),
            readiness: Default::default(),
            log_tail: Default::default(),
            tool_approvals: Default::default(),
            mounted_tools: Default::default(),
            running_turns: Default::default(),
            mcp: Default::default(),
            questions: Default::default(),
            attention_permissions: Default::default(),
            activity: Default::default(),
            browser: Default::default(),
            channel: Default::default(),
            agent_runs: Default::default(),
            workspaces: Default::default(),
            review_workspaces: Default::default(),
            review_prep: Default::default(),
            pr: Default::default(),
            digest: Default::default(),
            heads_down: Default::default(),
            keep_awake: Default::default(),
            artifacts: Default::default(),
            mcp_server: Default::default(),
            offload: Default::default(),
            telegram: Default::default(),
            forge: features::github::State::new(endpoints.github.clone()),
            memory: Default::default(),
            agents: Default::default(),
            help: Default::default(),
            web: Default::default(),
            factory_containers: Default::default(),
            security_key_roots: Arc::new(security_keys::webauthn::AttestationRoots::pinned()),
        }
    }
}

/// Points the app's data at the database the server connected with.
pub fn connect_database(
    state: &mut AppState,
    database: database_url::DatabaseUrl,
) -> Result<(), String> {
    state.db = yarvis_db::Db::connect_lazy(&database.url).map_err(|e| e.to_string())?;
    state.database = Some(database);
    Ok(())
}

impl FromRef<AppState> for Auth {
    fn from_ref(state: &AppState) -> Self {
        state.auth.clone()
    }
}

/// The whole app. Each module contributes its routes here.
pub fn app(state: AppState) -> Router {
    Router::new()
        .route("/api/health", get(health))
        .route("/api/devices/me", get(me).delete(devices::revoke_self))
        .route("/api/events", get(events::ws))
        .merge(auth::routes::router(&state))
        .merge(devices::router())
        .merge(security_keys::router())
        .merge(approvals::router())
        .merge(vault::routes::router(&state))
        .merge(ssh_agent::router(&state))
        .route("/api/pty", get(pty::list_route))
        .route("/api/pty/{id}", get(pty::ws::ws))
        .route(
            "/api/voice/turn-detector/socket",
            get(features::voice::socket::turn_detector_socket),
        )
        .route(
            features::google::CALLBACK_PATH,
            get(features::google::callback_route),
        )
        .route(
            features::mcp::oauth::CALLBACK_PATH,
            get(features::mcp::routes::callback_route),
        )
        // Outside `native_guard`, which tells a stream by its unknown length.
        .nest(
            "/api/sidecar/api",
            features::router(&state).layer(compression::layer()),
        )
        // /api/sidecar/health, /api/sidecar/api/status, /api/sidecar/api/db/health
        .merge(features::startup::router(&state))
        .route("/api/core/{command}", post(core_api::command))
        .merge(web::fallback(state.config.server.web_dir.as_deref()).layer(compression::layer()))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            http_guard::guard,
        ))
        .with_state(state)
}

/// 503 until the database has been reached and migrated once, so a client
/// waiting for the server to start waits for that too. A later outage shows
/// as 503s on the routes that need the database, not here.
async fn health(
    State(state): State<AppState>,
) -> (axum::http::StatusCode, axum::Json<serde_json::Value>) {
    let (status, label, database) = if state.store.is_ready() {
        (axum::http::StatusCode::OK, "ok", "ok")
    } else {
        (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "starting",
            "unavailable",
        )
    };
    (
        status,
        axum::Json(serde_json::json!({
            "status": label,
            "service": "yarvis-server",
            "database": database,
        })),
    )
}

async fn me(Authed { device, .. }: Authed<Read>) -> axum::Json<DeviceContext> {
    axum::Json(device)
}
