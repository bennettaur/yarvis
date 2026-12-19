//! The app as tests build it: settings, the secrets blob, the secrets lock,
//! the data folder and the workspaces root all live in a fresh temp folder, and secrets in
//! memory. A test that writes a secret or a setting through a state built any
//! other way writes the user's real `~/.yarvis` and Keychain item.

use std::path::PathBuf;
use std::sync::Arc;

use crate::AppState;
use crate::config::Config;
use crate::pty::{PtyManager, PtyOptions};
use crate::secret_blob::{SecretBlob, Store as SecretStore};
use crate::secret_store::memory::MemoryBackend;
use crate::settings::SettingsStore;
use crate::store::Store;
use crate::vault::Vault;

/// `config`'s data folder is kept when a test set its own, and otherwise
/// moved to the temp folder.
pub fn state(config: Config, store: Store) -> AppState {
    state_with_secrets(config, store, MemoryBackend::empty())
}

/// [`state`], with secrets starting from `secrets`.
pub fn state_with_secrets(
    mut config: Config,
    store: Store,
    secrets: Arc<MemoryBackend>,
) -> AppState {
    let dir = temp_dir();
    if config.server.data_dir == Config::default().server.data_dir {
        config.server.data_dir = dir.join("data");
    }
    let settings = SettingsStore::new(dir.join("settings.json"));
    let blob = SecretBlob::with_store(
        SecretStore {
            label: "memory",
            backend: secrets,
        },
        settings.clone(),
    );
    let vault = Vault::new(&config.server.data_dir);
    let mut state = AppState::with_stores(config, store, settings, blob, vault);
    // The default root is the user's real workspaces folder.
    state.workspaces = crate::features::workspaces::State::with_root(dir.join("workspaces"));
    // The default is the user's real routines folder.
    state.heads_down.routines =
        crate::features::heads_down::routines::Routines::with_dir(dir.join("routines"));
    // The default is the user's real specialists folder.
    state.agents = crate::features::agents::State::with_dir(dir.join("agents"));
    state.pty = PtyManager::new(
        state.settings.clone(),
        state.secrets.clone(),
        state.events.clone(),
        state.config.ssh_agent.clone(),
        state.pty.session_access().clone(),
        PtyOptions {
            free_space_check: false,
            ..state.pty.options().clone()
        },
    );
    state
        .pty
        .set_server_ssh_agent(crate::ssh_agent::configured_socket(&state.config));
    state
}

/// Kept for the life of the test process: the state is cloned into tasks
/// that outlive any one owner.
fn temp_dir() -> PathBuf {
    tempfile::Builder::new()
        .prefix("yarvis-test-")
        .tempdir()
        .expect("couldn't make a temp folder for the test's settings")
        .keep()
}
