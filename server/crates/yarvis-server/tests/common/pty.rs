//! For the PTY tests: a server on a real socket with PTY
//! sessions running `/bin/sh` (or the shell a test names), its own settings
//! file and secrets store, and a data dir in a temp folder.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::Value;
use tower::ServiceExt;
use yarvis_server::auth::{Scope, create_device};
use yarvis_server::config::{Config, SshAgentConfig};
use yarvis_server::pty::{PtyManager, PtyOptions};
use yarvis_server::secret_store::memory::MemoryBackend;
use yarvis_server::{AppState, app};

/// The session listener's port shells are given. Nothing listens there:
/// the tests only check what a shell is handed.
pub const SESSION_PORT: u16 = 8765;

pub struct Server {
    pub state: AppState,
    pub addr: std::net::SocketAddr,
    pub secrets: Arc<MemoryBackend>,
    pub dir: tempfile::TempDir,
}

/// What a test server differs in.
#[derive(Default)]
pub struct Setup {
    pub pty: PtyOptions,
    pub ssh_agent: SshAgentConfig,
    /// What the secrets store holds at the start. Empty when unset.
    pub secrets: Option<Arc<MemoryBackend>>,
    /// Turns on the free-space gate on new agent sessions, which tests
    /// otherwise skip so a full runner disk can't fail them.
    pub free_space_check: bool,
    /// A folder inside the temp dir to hold the data dir and `settings.json`,
    /// so a test can put a space in the settings file's path.
    pub data_dir_name: Option<&'static str>,
    /// An app database that never becomes ready, as while Postgres is down.
    pub no_db: bool,
}

pub async fn serve(options: PtyOptions) -> Server {
    serve_with(Setup {
        pty: options,
        ..Setup::default()
    })
    .await
}

pub async fn serve_with(setup: Setup) -> Server {
    let options = setup.pty;
    let dir = tempfile::tempdir().unwrap();
    let mut config = Config::default();
    config.server.data_dir = match setup.data_dir_name {
        Some(name) => {
            let data = dir.path().join(name);
            std::fs::create_dir_all(&data).unwrap();
            data
        }
        None => dir.path().to_path_buf(),
    };
    config.ssh_agent = setup.ssh_agent;
    let secrets = setup.secrets.unwrap_or_else(MemoryBackend::empty);
    let (store, db) = yarvis_server::store::testing::store_and_db().await;
    let mut state = yarvis_server::testing::state_with_secrets(config, store, secrets.clone());
    if setup.data_dir_name.is_some() {
        state.settings = yarvis_server::settings::SettingsStore::new(
            state.config.server.data_dir.join("settings.json"),
        );
    }
    // `pty_start_claude` reads whether the workspace is a factory build.
    state.db = if setup.no_db {
        yarvis_db::Db::unavailable()
    } else {
        db
    };
    let settings = state.settings.clone();
    let blob = state.secrets.clone();
    // As `main` does, so shells are given the session listener's port.
    state.session_port.set(SESSION_PORT);
    state.pty = PtyManager::new(
        settings,
        blob,
        state.events.clone(),
        state.config.ssh_agent.clone(),
        state.pty.session_access().clone(),
        PtyOptions {
            shell: options.shell.clone().or_else(|| Some("/bin/sh".into())),
            ..options
        },
    );
    state
        .pty
        .set_server_ssh_agent(yarvis_server::ssh_agent::socket_path(&state));
    state.pty.set_free_space_check(setup.free_space_check);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = app(state.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    Server {
        state,
        addr,
        secrets,
        dir,
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.state.pty.kill_all();
    }
}

impl Server {
    /// Writes the server's `settings.json`, which it re-reads on every use.
    pub fn write_settings(&self, settings: serde_json::Value) {
        std::fs::write(self.state.settings.path(), settings.to_string()).unwrap();
    }
}

pub async fn device(state: &AppState, scopes: &[Scope]) -> (String, String) {
    create_device(&state.store, "test", "token", scopes, None)
        .await
        .unwrap()
}

/// Everything the session has printed so far.
pub fn output_of(session: &yarvis_server::pty::session::Session) -> String {
    let attach = session.subscribe(u64::MAX, Some(0));
    session.detach(u64::MAX);
    String::from_utf8_lossy(&attach.catchup).into_owned()
}

/// Runs terminals on `/bin/sh`, so a test doesn't load the developer's own
/// shell setup.
pub fn use_plain_shell(state: &mut AppState) {
    state.pty = PtyManager::new(
        state.settings.clone(),
        state.secrets.clone(),
        state.events.clone(),
        state.config.ssh_agent.clone(),
        state.pty.session_access().clone(),
        PtyOptions {
            shell: Some("/bin/sh".into()),
            ..PtyOptions::default()
        },
    );
}

/// Opens the terminal in a review workspace PR's checkout, as a client does.
pub async fn open_review_terminal(state: &AppState, token: &str, args: Value) -> StatusCode {
    let request = Request::builder()
        .method("POST")
        .uri("/api/core/pty_start_review_shell")
        .header("host", "localhost")
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(args.to_string()))
        .unwrap();
    app(state.clone()).oneshot(request).await.unwrap().status()
}
