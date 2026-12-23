//! The app as tests build it: settings, the secrets blob, the secrets lock,
//! the data folder and the workspaces root all live in a fresh temp folder, and secrets in
//! memory. A test that writes a secret or a setting through a state built any
//! other way writes the user's real `~/.yarvis` and Keychain item.

use std::path::PathBuf;
use std::sync::Arc;

use crate::AppState;
use crate::config::Config;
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
    // A runner's free disk space says nothing about the code under test.
    state.pty.set_free_space_check(false);
    // The default is the real caffeinate, which would keep the test machine
    // awake; a test that needs one gives it a fake.
    state.keep_awake = crate::features::keep_awake::State::with_program(None);
    // The default is the real CLI, which would publish the test machine.
    state.telegram.tailscale =
        crate::features::telegram::tailscale::Tailscale::with_candidates(Vec::new());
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
