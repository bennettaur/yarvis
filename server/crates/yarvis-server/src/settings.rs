//! User-editable settings the server owns.
//!
//! Non-secret preferences, persisted in `~/.yarvis/settings.json` (or
//! `YARVIS_SETTINGS_PATH`) and written with an atomic rename. Secrets belong in
//! the secrets blob ([`crate::secret_blob`]); the fields here are values the
//! server itself reads or enforces.
//!
//! The document also holds sections: top-level keys owned by one module each
//! (`customProviders`, `mcpServers`, `voiceConfig`, `chatConfig`, ...). A
//! module reads and writes its own through [`SettingsStore::read_section`] and
//! [`SettingsStore::with_section`]. A save rewrites the whole document and
//! carries every key it didn't change across, so the server's fields and every
//! section survive each other's writes.
//!
//! A section is decoded into the caller's type, and a module defines a struct
//! for its own section. That struct must keep the keys it doesn't model, since
//! an older or newer build may have written them, so it carries
//! `#[serde(flatten)] extra: serde_json::Map<String, Value>` (and so does each
//! struct nested inside it).
//!
//! Writes are strict:
//! - A section that doesn't fit the type is an error on read, and
//!   [`SettingsStore::with_section`] then writes nothing rather than replace
//!   what's there.
//! - A file that isn't a JSON object reads as empty, but every write, the
//!   server's setters included, refuses it with an error naming the file.
//! - A section write can't touch a key the server's [`Settings`] owns.
//!
//! [`crate::features::settings`] writes `structuralSettingsMigrated` and the
//! sections it copies from Postgres through this store, in one
//! [`SettingsStore::with_document`] save.
//!
//! The file can be shared with a desktop app running beside the server, so
//! nothing is cached: every read goes to disk, and every setter re-reads the
//! file before merging in its one field rather than writing from a snapshot.
//! That narrows, but doesn't close, the window. There is no file lock, so two
//! processes saving at nearly the same moment can still clobber each other.
//!
//! Older desktop builds kept a handful of these fields (`azure_devops_org_url`
//! to `telegram_otp_window_minutes`) in the Keychain's secrets blob. [`SettingsStore::migrate_keychain_settings`]
//! moves any it finds there once, then never touches the Keychain for this
//! again (`keychain_settings_migrated`).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::agent_policy::{self, non_blank};
use crate::config::SecretBackendKind;
use crate::disk;
use crate::factory_lines::{self, FactoryLine};
use crate::harness::{self, AgentHarness};
use crate::secret_blob::{self, SecretBlob, Store, WriteGuard};
use crate::secret_store::onepassword::{self, ItemRef};

/// The persisted settings document. Every field is optional and absent means
/// "use the built-in default", so a file written by an older build stays
/// readable and an unset field never has to encode a default that then drifts
/// from the one in code.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    /// Cap on live PTY sessions; see [`agent_policy::resolve_max_sessions`].
    pub max_pty_sessions: Option<usize>,
    /// Display name for a workspace's agent tab.
    pub agent_name: Option<String>,
    /// Base command a workspace's agent session is launched from; see
    /// [`agent_policy::resolve_agent_command`].
    pub agent_command: Option<String>,
    /// Agent harnesses beyond the built-in one; see [`crate::harness`].
    #[serde(default, deserialize_with = "harness::deserialize_lenient")]
    pub agent_harnesses: Option<Vec<AgentHarness>>,
    /// Id of the harness a launch gets when it names none. Unset means the
    /// built-in one.
    #[serde(default, deserialize_with = "harness::deserialize_default_lenient")]
    pub default_agent_harness: Option<String>,
    /// Azure DevOps organization base URL for the PR dashboard.
    pub azure_devops_org_url: Option<String>,
    /// Atlassian Cloud site base URL for the Issues dashboard.
    pub jira_base_url: Option<String>,
    /// Atlassian account email paired with the JIRA API token.
    pub jira_email: Option<String>,
    /// Google Cloud OAuth client id for the calendar integration. Desktop-app
    /// OAuth client ids aren't confidential; only the paired client secret is,
    /// which stays in the secrets blob.
    pub google_client_id: Option<String>,
    /// Re-auth window, in minutes, for the Telegram bot's OTP gate. Only the
    /// window lives here. The chat-id allowlist stays in the secrets blob,
    /// because OTP is off by default and the allowlist is then the bot's only
    /// access-control check.
    pub telegram_otp_window_minutes: Option<u32>,
    /// Which store the desktop app reads the secrets blob from. The server
    /// takes its backend from `server.toml` instead, and only writes this so a
    /// desktop app sharing the file agrees with it.
    pub secret_backend: Option<String>,
    /// 1Password vault holding the secrets item, read while the backend is
    /// 1Password.
    pub one_password_vault: Option<String>,
    /// Title of the 1Password item holding the secrets blob.
    pub one_password_item: Option<String>,
    /// The UI's colour theme. Only the UI reads it, and it maps a name it
    /// doesn't know to its default (`lib/theme.ts`), so it's stored as text.
    pub color_theme: Option<String>,
    /// Font size every terminal renders at. The UI clamps it on read
    /// (`lib/terminalFont.ts`), so a hand edit can't push it out of bounds.
    pub terminal_font_size: Option<u32>,
    /// Whether the top bar animates while the attention bell has something
    /// pending. Unset means on; only `false` turns it off.
    pub attention_animation: Option<bool>,
    /// Slash commands, beyond [`agent_policy::DEFAULT_ALLOWED_SLASH_COMMANDS`],
    /// that the assistant may send to a workspace's agent session. Names only,
    /// without the leading `/`. Kept here rather than in a section because no
    /// route or tool writes these, so the assistant can't widen its own
    /// allowlist.
    pub allowed_slash_commands: Option<Vec<String>>,
    /// Whether the assistant may message workspace sessions over a Claude Code
    /// channel. Experimental, so unset means off. Kept
    /// here for the same reason as `allowed_slash_commands`.
    pub channel_messaging: Option<bool>,
    /// Whether the assistant may run programs it writes (`run_code`).
    /// Experimental, so unset means off. Kept here for the same reason as
    /// `allowed_slash_commands`.
    pub code_mode: Option<bool>,
    /// Free space, in GB, below which the attention bell warns; see
    /// [`crate::disk`]. Zero turns the warning off.
    pub disk_warning_free_gb: Option<u64>,
    /// Free space, in GB, below which no new agent session starts. Zero turns
    /// the check off.
    pub disk_critical_free_gb: Option<u64>,
    /// Folder every workspace terminal and agent session gets as
    /// `CARGO_TARGET_DIR`, so worktrees share one Cargo build folder instead of
    /// a `target/` each. Unset (the default) leaves Cargo alone.
    pub shared_cargo_target_dir: Option<String>,
    /// The factory's lines. They decide what the factory builds unattended
    /// and with which harness, so, like `allowed_slash_commands`, only the
    /// admin `set_factory_lines` core command writes them: no feature route
    /// or agent tool can, so neither the assistant nor a factory session can
    /// change what runs unattended.
    #[serde(default, deserialize_with = "factory_lines::deserialize_lenient")]
    pub factory_lines: Option<Vec<FactoryLine>>,
    /// Runs building across every line past which the Factory page warns.
    /// Kept beside `factory_lines` for the same reason.
    pub factory_in_flight_warning: Option<u32>,
    /// The client ID of the GitHub App the factory pushes, opens PRs and
    /// merges as on repos set to the `app` identity. Not secret; its private
    /// key is the secrets blob's `factory_github_app_private_key`. Kept here
    /// beside `factory_lines` so no feature route or agent tool can point the
    /// factory at another app.
    pub factory_github_app_client_id: Option<String>,
    /// Set once the Keychain migration has run, so steady-state startup never
    /// re-reads the Keychain to look for values that can no longer be there.
    keychain_settings_migrated: Option<bool>,
}

impl Settings {
    /// Whether `secretBackend` names 1Password. Anything else, including
    /// unset or a value this build doesn't know, means the Keychain.
    pub fn selects_onepassword(&self) -> bool {
        self.secret_backend.as_deref() == Some("onepassword")
    }

    /// The 1Password item `onePasswordVault`/`onePasswordItem` name.
    pub fn onepassword_item(&self) -> Result<ItemRef, String> {
        ItemRef::new(
            self.one_password_vault.as_deref().unwrap_or_default(),
            self.one_password_item.as_deref().unwrap_or_default(),
        )
    }
}

/// A store [`SettingsStore::set_secret_backend`] can move between.
#[derive(PartialEq)]
enum Target {
    Keychain,
    OnePassword(ItemRef),
}

impl Target {
    fn store(&self) -> Store {
        match self {
            Self::Keychain => Store::keychain(),
            Self::OnePassword(item) => Store::onepassword(item.clone()),
        }
    }
}

/// Keychain keys older builds used for the non-secret fields above. Kept only for
/// the one-time migration; they are not in [`secret_blob::SECRET_KEYS`], so
/// nothing can write them back.
const LEGACY_SETTING_KEYS: &[&str] = &[
    "azure_devops_org_url",
    "jira_base_url",
    "jira_email",
    "google_client_id",
    "telegram_otp_window_minutes",
];

const DEFAULT_TELEGRAM_OTP_WINDOW_MINUTES: u32 = 120;

/// The settings file, and the in-process lock that serializes its setters.
#[derive(Clone)]
pub struct SettingsStore {
    path: Arc<PathBuf>,
    write: Arc<Mutex<()>>,
}

impl SettingsStore {
    /// A store over `path`. Does no I/O: the file is read on every access.
    pub fn new(path: PathBuf) -> Self {
        Self {
            path: Arc::new(path),
            write: Arc::new(Mutex::new(())),
        }
    }

    /// `YARVIS_SETTINGS_PATH`, else `~/.yarvis/settings.json`. The desktop
    /// app's move of a file an earlier release kept elsewhere
    /// (`src-tauri/src/legacy_settings.rs`) resolves the same way.
    pub fn default_path() -> PathBuf {
        settings_path_from(
            std::env::var_os("YARVIS_SETTINGS_PATH"),
            std::env::var_os("HOME"),
        )
    }

    /// Creates the settings file's directory with private (0700) permissions.
    /// Called once at startup; a failure is logged, and the first save reports
    /// its own error.
    pub fn ensure_dir(&self) {
        let Some(dir) = self.path.parent() else {
            return;
        };
        if let Err(e) = std::fs::create_dir_all(dir) {
            tracing::warn!("couldn't create {}: {e}", dir.display());
            return;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Err(e) = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)) {
                tracing::warn!("couldn't set {} to 0700: {e}", dir.display());
            }
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Where the secrets write lock lives: beside `settings.json`, which every
    /// process sharing the secrets item also shares.
    pub fn secrets_lock_path(&self) -> PathBuf {
        self.path.with_file_name("secrets.lock")
    }

    /// The settings as they are on disk. A malformed or missing file reads
    /// as defaults rather than failing: a fresh install gets the built-in
    /// defaults, and a concurrent writer's temp file is never read half-written
    /// because it only replaces the file by rename.
    pub fn snapshot(&self) -> Settings {
        read_from_disk(&self.path)
    }

    /// What clients get back: the stored settings plus the defaults an unset
    /// field falls back to. `configured` is the backend `server.toml` sets,
    /// which tells the client which store is really in use.
    pub fn view(&self, configured: Option<SecretBackendKind>) -> SettingsView {
        SettingsView::new(self.snapshot(), configured)
    }

    /// Re-reads the file, lets `edit` change it, and saves, under the
    /// in-process write lock. `edit` runs only after validation by the caller.
    fn update(&self, edit: impl FnOnce(&mut Settings)) -> Result<(), String> {
        let _guard = self.lock();
        let mut settings = read_from_disk(&self.path);
        edit(&mut settings);
        save(&self.path, &settings)
    }

    /// The in-process write lock. It guards no data, so a caller that panicked
    /// while holding it left nothing half-changed, and poisoning is ignored
    /// rather than failing every later write.
    fn lock(&self) -> MutexGuard<'_, ()> {
        self.write.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the file can be read as a document. A missing file counts,
    /// since that is just nothing saved yet; one that exists but can't be read
    /// or parsed as a JSON object doesn't. Reads treat such a file as empty,
    /// and every write refuses it rather than replace what the user may still
    /// be able to fix.
    pub fn settings_are_readable(&self) -> bool {
        load_document(&self.path).is_ok()
    }

    /// Point-in-time read of section `key`, outside the write lock. Absent or
    /// `null` reads as `None`, and so does every section of a file that can't
    /// be parsed. A section that doesn't fit `T` is
    /// [`SectionError::Mismatch`]. Nothing is logged here, since some sections
    /// are read on every chat turn: the caller decides whether a mismatch
    /// means "use the defaults" or an error, and logs it once.
    ///
    /// Blocking file I/O: async code calls [`Self::read_section_async`].
    pub fn read_section<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>, SectionError> {
        decode_section(key, read_document(&self.path).remove(key))
    }

    /// Reads section `key`, hands it to `mutate`, and applies the
    /// [`SectionUpdate`] it returns, leaving every other key in the document as
    /// it is on disk. Returns `mutate`'s result, so a caller can hand back what
    /// it saved without a second read.
    ///
    /// Holds the same lock as the server's own setters from the read to the
    /// write, so no write in this process lands in between. Nothing is written,
    /// and `mutate` isn't called, when the stored section doesn't fit `T` or
    /// the file isn't a JSON object: writing would replace data this build
    /// can't read. A key that is one of the server's own [`Settings`] fields
    /// is refused, since those go through setters that validate them.
    ///
    /// Blocking file I/O: async code calls [`Self::with_section_async`].
    pub fn with_section<T, R>(
        &self,
        key: &str,
        mutate: impl FnOnce(Option<T>) -> (SectionUpdate<T>, R),
    ) -> Result<R, SectionError>
    where
        T: Serialize + DeserializeOwned,
    {
        if is_server_field(key) {
            return Err(SectionError::ServerField(key.to_string()));
        }
        let _guard = self.lock();
        let mut document = load_document(&self.path)?;
        // Taken out of the document, which is what makes `Remove` delete it.
        let current = decode_section(key, document.remove(key))?;
        let (update, result) = mutate(current);
        match update {
            SectionUpdate::Keep => return Ok(result),
            SectionUpdate::Save(next) => {
                let next = serde_json::to_value(next).map_err(|error| SectionError::Encode {
                    key: key.to_string(),
                    error,
                })?;
                document.insert(key.to_string(), next);
            }
            SectionUpdate::Remove => {}
        }
        write_document(&self.path, &document).map_err(SectionError::Io)?;
        Ok(result)
    }

    /// [`Self::read_section`] on the blocking pool. A section read is a small
    /// file read, but the handlers that call it run on the async workers.
    pub async fn read_section_async<T>(&self, key: &str) -> Result<Option<T>, SectionError>
    where
        T: DeserializeOwned + Send + 'static,
    {
        let (store, key) = (self.clone(), key.to_string());
        tokio::task::spawn_blocking(move || store.read_section(&key))
            .await
            .map_err(SectionError::TaskFailed)?
    }

    /// [`Self::with_section`] on the blocking pool. Besides the file I/O, it
    /// waits on a `std` mutex, which must never block an async worker.
    pub async fn with_section_async<T, R, F>(&self, key: &str, mutate: F) -> Result<R, SectionError>
    where
        T: Serialize + DeserializeOwned + Send + 'static,
        R: Send + 'static,
        F: FnOnce(Option<T>) -> (SectionUpdate<T>, R) + Send + 'static,
    {
        let (store, key) = (self.clone(), key.to_string());
        tokio::task::spawn_blocking(move || store.with_section(&key, mutate))
            .await
            .map_err(SectionError::TaskFailed)?
    }

    /// Edits the whole document in one locked read and one atomic write, for
    /// a change that spans several sections and must land all at once. No
    /// server-field guard: only this crate's own startup work uses it.
    /// Refuses a file that isn't a JSON object, like [`Self::with_section`].
    pub(crate) fn with_document<R>(
        &self,
        edit: impl FnOnce(&mut Map<String, Value>) -> R,
    ) -> Result<R, SectionError> {
        let _guard = self.lock();
        let mut document = load_document(&self.path)?;
        let result = edit(&mut document);
        write_document(&self.path, &document).map_err(SectionError::Io)?;
        Ok(result)
    }

    /// Stores the live-PTY-session cap, or clears it back to the default with
    /// `None`. Rejects a value outside what the session launcher enforces rather
    /// than storing one and echoing back a cap that isn't the one in force.
    pub fn set_max_pty_sessions(&self, value: Option<usize>) -> Result<(), String> {
        match value {
            Some(0) => return Err("the session cap must be at least 1".to_string()),
            Some(n) if n > agent_policy::MAX_CONFIGURABLE_SESSIONS => {
                return Err(format!(
                    "the session cap can be at most {}",
                    agent_policy::MAX_CONFIGURABLE_SESSIONS
                ));
            }
            _ => {}
        }
        self.update(|s| s.max_pty_sessions = value)
    }

    /// Stores the agent's display name and launch command. Both are written on
    /// every call, so a `None` or blank value clears that field back to its
    /// default.
    ///
    /// Control characters are rejected. The command is typed into an
    /// interactive shell as a single launch line, so a newline would submit
    /// whatever follows it as a second command, and 0x03/0x15 would do the
    /// same through the line editor. The file is hand-editable, so the
    /// session launcher re-checks on read
    /// ([`agent_policy::resolve_agent_command`]); rejecting here gives the user an error instead
    /// of silent mangling.
    pub fn set_agent(&self, name: Option<String>, command: Option<String>) -> Result<(), String> {
        let name = non_blank(name);
        let command = non_blank(command);
        if name
            .iter()
            .chain(command.iter())
            .any(|s| s.chars().any(char::is_control))
        {
            return Err(
                "the agent name and command must not contain control characters".to_string(),
            );
        }
        self.update(|s| {
            s.agent_name = name;
            s.agent_command = command;
        })
    }

    /// Replaces the stored harness list and default. Rejected as a whole when
    /// any entry is invalid (see [`harness::validate`]), so a save never keeps
    /// half of what the user submitted. Clears the stored values of any secret
    /// variable the save drops, and saves nothing if that fails.
    pub fn set_agent_harnesses(
        &self,
        secrets: &SecretBlob,
        harnesses: Vec<AgentHarness>,
        default_id: Option<String>,
    ) -> Result<(), String> {
        // The secrets lock is held from reading the old list until the new one
        // is saved. `set_agent_harness_secret` checks the list under the same
        // lock, so it can't store a value for a variable this save drops.
        // Validated first, so a bad submission isn't held up behind another
        // save.
        harness::validate(&harnesses, non_blank(default_id.clone()).as_deref())?;
        let guard = secrets.lock_for_write()?;
        self.set_agent_harnesses_in(&guard, &secrets.active()?, harnesses, default_id)
    }

    /// [`Self::set_agent_harnesses`] against `store`, under a lock the caller holds.
    fn set_agent_harnesses_in(
        &self,
        guard: &WriteGuard,
        store: &Store,
        harnesses: Vec<AgentHarness>,
        default_id: Option<String>,
    ) -> Result<(), String> {
        let default_id = non_blank(default_id);
        harness::validate(&harnesses, default_id.as_deref())?;
        let before = self.snapshot().agent_harnesses.unwrap_or_default();
        let dropped = harness::dropped_secrets(&before, &harnesses);
        // Cleared before the list is saved: once it no longer declares them, no
        // later save would see them as dropped, and a harness reusing the id
        // and variable would inherit a key meant for the old one. Only when
        // something was dropped, so an ordinary save never prompts.
        if !dropped.is_empty() {
            secret_blob::update_subtree_locked(
                guard,
                store,
                harness::SECRET_ENV_SUBTREE,
                |subtree| Ok(harness::prune_secrets(subtree, &dropped)),
            )
            .map_err(|e| {
                format!("the removed secret values could not be cleared, so nothing was saved: {e}")
            })?;
        }
        self.update(|s| {
            s.agent_harnesses = (!harnesses.is_empty()).then_some(harnesses);
            s.default_agent_harness = default_id.filter(|id| id != harness::BUILTIN_HARNESS_ID);
        })
    }

    /// Which declared harness secrets are stored, in one secret-store read.
    /// Values are never returned: clients write secrets and never read them.
    pub fn list_agent_harness_secret_status(
        &self,
        secrets: &SecretBlob,
    ) -> Result<Vec<HarnessSecretStatus>, String> {
        let harnesses = self.snapshot().agent_harnesses.unwrap_or_default();
        if harnesses.iter().all(|h| h.secret_env.is_empty()) {
            return Ok(Vec::new());
        }
        let root = secrets.read_root()?;
        let stored = root.get(harness::SECRET_ENV_SUBTREE);
        Ok(harnesses
            .iter()
            .flat_map(|harness| {
                harness
                    .secret_env
                    .iter()
                    .map(move |key| HarnessSecretStatus {
                        harness_id: harness.id.clone(),
                        key: key.clone(),
                        present: stored
                            .and_then(|s| s.get(&harness.id))
                            .and_then(|values| values.get(key))
                            .and_then(Value::as_str)
                            .is_some_and(|v| !v.is_empty()),
                    })
            })
            .collect())
    }

    /// Stores, or with `None` removes, one secret variable's value for a
    /// harness. Only a variable the saved harness declares in `secretEnv` can
    /// be written, so a client can't use this to put arbitrary data in the
    /// secret store. Removing works for any name, so a variable dropped from a
    /// harness can still have its old value cleared.
    pub fn set_agent_harness_secret(
        &self,
        secrets: &SecretBlob,
        harness_id: &str,
        key: &str,
        value: Option<String>,
    ) -> Result<(), String> {
        secrets.update_subtree(harness::SECRET_ENV_SUBTREE, |subtree| {
            // Checked under the secrets lock, against the file: a harness save
            // that drops this variable prunes under the same lock, so the two
            // can't interleave and leave a value behind.
            let declared = || {
                self.snapshot()
                    .agent_harnesses
                    .unwrap_or_default()
                    .iter()
                    .any(|h| h.id == harness_id && h.secret_env.iter().any(|k| k == key))
            };
            write_harness_secret(subtree, harness_id, key, value, declared)
        })
    }

    /// Stores the user's extra allowed slash commands, or clears them with an
    /// empty list. Names are stored lower-case without a leading `/`, and one
    /// that isn't shaped like a command name is rejected rather than dropped,
    /// so the user sees why it didn't save.
    pub fn set_allowed_slash_commands(&self, commands: Vec<String>) -> Result<(), String> {
        let mut names: Vec<String> = Vec::new();
        for raw in commands {
            let name = agent_policy::normalize_slash_command_name(&raw);
            if name.is_empty() {
                continue;
            }
            if !agent_policy::is_valid_slash_command_name(&name) {
                return Err(format!("\"{}\" is not a slash command name", raw.trim()));
            }
            if agent_policy::is_refused_slash_command(&name) {
                return Err(format!(
                    "/{name} changes what the session may do, so it can't be allowed"
                ));
            }
            if !names.contains(&name) {
                names.push(name);
            }
        }
        self.update(|s| s.allowed_slash_commands = (!names.is_empty()).then_some(names))
    }

    /// Stores a plain-text field, or clears it back to unset on a blank value.
    /// Shared by the integration and appearance settings, none of which need
    /// more than trimming, since none is typed into a shell.
    pub fn set_text_field(&self, field: TextField, value: Option<String>) -> Result<(), String> {
        let value = non_blank(value);
        self.update(|s| *field.slot(s) = value)
    }

    /// Stores the Telegram OTP re-auth window, or clears it back to the
    /// default with `None`.
    pub fn set_telegram_otp_window_minutes(&self, value: Option<u32>) -> Result<(), String> {
        if value == Some(0) {
            return Err("the OTP window must be at least 1 minute".to_string());
        }
        self.update(|s| s.telegram_otp_window_minutes = value)
    }

    /// Turns channel messaging on, or clears it back to the default (off).
    pub fn set_channel_messaging(&self, enabled: bool) -> Result<(), String> {
        self.update(|s| s.channel_messaging = enabled.then_some(true))
    }

    /// Turns code mode on, or clears it back to the default (off).
    pub fn set_code_mode(&self, enabled: bool) -> Result<(), String> {
        self.update(|s| s.code_mode = enabled.then_some(true))
    }

    /// Stores the free-space thresholds, in GB; `None` clears one back to its
    /// default. See [`disk::validate_thresholds`] for what is refused.
    pub fn set_disk_thresholds(
        &self,
        warning_gb: Option<u64>,
        critical_gb: Option<u64>,
    ) -> Result<(), String> {
        disk::validate_thresholds(warning_gb, critical_gb)?;
        self.update(|s| {
            s.disk_warning_free_gb = warning_gb;
            s.disk_critical_free_gb = critical_gb;
        })
    }

    /// Stores the shared Cargo build folder, or clears it (back to each
    /// worktree building its own) with `None` or a blank value. It is put in
    /// a shell's environment as is, so it must be an absolute path on one line.
    pub fn set_shared_cargo_target_dir(&self, value: Option<String>) -> Result<(), String> {
        let value = non_blank(value);
        if let Some(dir) = &value {
            if dir.chars().any(char::is_control) {
                return Err("the shared Cargo folder must not contain control characters".into());
            }
            if !Path::new(dir).is_absolute() {
                return Err("the shared Cargo folder must be an absolute path".into());
            }
        }
        self.update(|s| s.shared_cargo_target_dir = value)
    }

    /// Replaces the factory's lines, or clears them with an empty list. The
    /// whole list is refused when any line is invalid, including one naming a
    /// harness the assistant may not start: a line's builder runs with nobody
    /// watching. The caller checks the repos against the database first.
    pub fn set_factory_lines(&self, mut lines: Vec<FactoryLine>) -> Result<(), String> {
        factory_lines::validate_shape(&mut lines)?;
        let settings = self.snapshot();
        let stored = settings.agent_harnesses.clone().unwrap_or_default();
        for line in &lines {
            let builtin = harness::builtin(
                agent_policy::resolve_agent_name(settings.agent_name.clone()),
                agent_policy::resolve_agent_command(
                    agent_policy::agent_command_env(),
                    settings.agent_command.clone(),
                ),
            );
            harness::check_assistant_may_launch(
                builtin,
                &stored,
                settings.default_agent_harness.as_deref(),
                Some(&line.harness),
                false,
            )
            .map_err(|e| format!("line \"{}\": {e}", line.id))?;
        }
        self.update(|s| s.factory_lines = (!lines.is_empty()).then_some(lines))
    }

    /// Stores the factory-wide in-flight warning, or clears it with `None`.
    pub fn set_factory_in_flight_warning(&self, value: Option<u32>) -> Result<(), String> {
        if value == Some(0) {
            return Err("the warning threshold must be at least 1".to_string());
        }
        self.update(|s| s.factory_in_flight_warning = value)
    }

    /// Stores whether the top bar's attention animation runs, or clears it
    /// back to the default (on) with `None`.
    pub fn set_attention_animation(&self, value: Option<bool>) -> Result<(), String> {
        self.update(|s| s.attention_animation = value)
    }

    /// Stores the terminal font size, or clears it back to the default with
    /// `None`. Zero can only be a bug, never a choice.
    pub fn set_terminal_font_size(&self, value: Option<u32>) -> Result<(), String> {
        if value == Some(0) {
            return Err("the terminal font size must be at least 1".to_string());
        }
        self.update(|s| s.terminal_font_size = value)
    }

    /// Points the server at a different secret store, carrying the existing
    /// secrets across.
    ///
    /// When `server.toml` names a backend, that file decides the kind of
    /// store, so `backend` must name it. A switch between kinds is an edit to
    /// that file and a restart, and what can change here is which 1Password
    /// item a 1Password server reads. The first item such a server is given is
    /// filled from the Keychain, where the desktop app kept the secrets. When
    /// `server.toml` names none, `settings.json` decides, and this switches
    /// between the Keychain and 1Password the way the desktop app does.
    ///
    /// The order is the whole of the safety: reach the new store, copy the
    /// blob into it, and only then persist the selection. Reversed, a store
    /// that turns out to be unreachable leaves the server pointing at nothing.
    /// The old copy is left in place, so a user who mistypes a vault has
    /// somewhere to switch back to.
    pub fn set_secret_backend(
        &self,
        secrets: &SecretBlob,
        configured: Option<SecretBackendKind>,
        backend: &str,
        vault: Option<String>,
        item: Option<String>,
    ) -> Result<Copied, BackendSwitchError> {
        self.set_secret_backend_with(
            secrets,
            configured,
            backend,
            vault,
            item,
            Target::store,
            onepassword::probe,
        )
    }

    /// [`Self::set_secret_backend`] with the stores it opens and the 1Password
    /// probe passed in, so tests can run a switch that copies without the
    /// Keychain or `op`.
    #[allow(clippy::too_many_arguments)]
    fn set_secret_backend_with(
        &self,
        secrets: &SecretBlob,
        configured: Option<SecretBackendKind>,
        backend: &str,
        vault: Option<String>,
        item: Option<String>,
        open: impl Fn(&Target) -> Store,
        probe: impl Fn(&ItemRef) -> Result<(), String>,
    ) -> Result<Copied, BackendSwitchError> {
        let requested = match backend {
            "keychain" => SecretBackendKind::Keychain,
            "onepassword" => SecretBackendKind::OnePassword,
            "vault" => SecretBackendKind::Vault,
            other => {
                return Err(BackendSwitchError::Invalid(format!(
                    "unknown secret backend: {other}"
                )));
            }
        };
        match configured {
            Some(kind) if kind != requested => return Err(BackendSwitchError::NotConfigured),
            Some(SecretBackendKind::Keychain | SecretBackendKind::Vault) => {
                return Ok(Copied::Unchanged);
            }
            None if requested == SecretBackendKind::Vault => {
                return Err(BackendSwitchError::NotConfigured);
            }
            _ => {}
        }
        let vault = non_blank(vault);
        let item = non_blank(item);
        let target = match requested {
            SecretBackendKind::OnePassword => Target::OnePassword(
                ItemRef::new(
                    vault.as_deref().unwrap_or_default(),
                    item.as_deref().unwrap_or_default(),
                )
                .map_err(BackendSwitchError::Invalid)?,
            ),
            _ => Target::Keychain,
        };
        // Held until the new selection is saved: a write that landed in the
        // old store after the copy would be left behind there.
        let guard = secrets
            .lock_for_write()
            .map_err(BackendSwitchError::Failed)?;
        let settings = self.snapshot();
        // A 1Password server reads the item settings name whatever
        // `secretBackend` says; otherwise `secretBackend` decides. With no
        // usable item, the store being left is the Keychain.
        let reads_item = configured.is_some() || settings.selects_onepassword();
        let current = match settings.onepassword_item() {
            Ok(item) if reads_item => Target::OnePassword(item),
            _ => Target::Keychain,
        };
        // Re-saving the same selection is not a switch: reporting it as a copy
        // that found nothing would tell a user with a full store it was empty.
        let copied = if current == target {
            Copied::Unchanged
        } else {
            if let Target::OnePassword(item) = &target {
                probe(item).map_err(BackendSwitchError::Failed)?;
            }
            copy_secrets(&guard, &open(&current), &open(&target))
                .map_err(BackendSwitchError::Failed)?
        };
        self.update(|s| {
            s.secret_backend =
                matches!(target, Target::OnePassword(_)).then(|| "onepassword".into());
            // Kept when switching back to the Keychain, so returning to
            // 1Password doesn't mean retyping the vault and item.
            if vault.is_some() {
                s.one_password_vault = vault;
            }
            if item.is_some() {
                s.one_password_item = item;
            }
        })
        .map_err(BackendSwitchError::Failed)?;
        Ok(copied)
    }

    /// The one-time move of legacy non-secret values out of the Keychain.
    /// Pinned to the Keychain rather than the configured store: it is about
    /// values a past build wrote there. Skips the Keychain entirely once the
    /// flag is set, so steady-state startup costs no Keychain access. The
    /// settings file is saved (with the flag set, even if nothing was found)
    /// before the Keychain is touched, so a disk failure leaves the values in
    /// place and the migration retried next start, rather than losing them.
    pub fn migrate_keychain_settings(&self, secrets: &SecretBlob, keychain: &Store) {
        if self.snapshot().keychain_settings_migrated == Some(true) {
            return;
        }
        let guard = match secrets.lock_for_write() {
            Ok(guard) => guard,
            Err(e) => {
                tracing::warn!("skipping the Keychain settings migration: {e}");
                return;
            }
        };
        let root = match secret_blob::read_root_from(keychain) {
            Ok(root) => root,
            Err(e) => {
                tracing::warn!("skipping the Keychain settings migration: {e}");
                return;
            }
        };
        let mut migrated = Vec::new();
        if let Err(e) = self.update(|s| {
            migrated = apply_legacy_migration(s, &root);
            s.keychain_settings_migrated = Some(true);
        }) {
            tracing::warn!("couldn't save the settings migrated from the Keychain: {e}");
            return;
        }
        if migrated.is_empty() {
            return;
        }
        let mut new_root = root;
        if let Some(obj) = new_root.as_object_mut() {
            for key in &migrated {
                obj.remove(*key);
            }
        }
        if let Err(e) = secret_blob::write_root_to(&guard, keychain, &new_root) {
            tracing::warn!(
                "migrated settings saved, but couldn't clear them from the Keychain: {e}"
            );
        }
    }
}

/// The plain-text settings [`SettingsStore::set_text_field`] can write.
#[derive(Clone, Copy, Debug)]
pub enum TextField {
    AzureDevopsOrgUrl,
    JiraBaseUrl,
    JiraEmail,
    GoogleClientId,
    ColorTheme,
    FactoryGithubAppClientId,
}

impl TextField {
    fn slot(self, s: &mut Settings) -> &mut Option<String> {
        match self {
            Self::AzureDevopsOrgUrl => &mut s.azure_devops_org_url,
            Self::JiraBaseUrl => &mut s.jira_base_url,
            Self::JiraEmail => &mut s.jira_email,
            Self::GoogleClientId => &mut s.google_client_id,
            Self::ColorTheme => &mut s.color_theme,
            Self::FactoryGithubAppClientId => &mut s.factory_github_app_client_id,
        }
    }
}

/// Why a backend switch was refused.
#[derive(Debug)]
pub enum BackendSwitchError {
    /// The request asked for a kind other than the one `server.toml` names.
    NotConfigured,
    /// The request itself is malformed.
    Invalid(String),
    /// The new item couldn't be reached, read or written, or the selection
    /// couldn't be saved.
    Failed(String),
}

impl std::fmt::Display for BackendSwitchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotConfigured => f.write_str(
                "the secret backend is set in server.toml ([secrets] backend); change it there and restart the server",
            ),
            Self::Invalid(e) | Self::Failed(e) => f.write_str(e),
        }
    }
}

/// What [`SettingsStore::with_section`]'s closure does with the section.
#[derive(Debug)]
pub enum SectionUpdate<T> {
    /// Write nothing, e.g. when the request failed validation.
    Keep,
    /// Replace the section with this value.
    Save(T),
    /// Remove the section's key from the document.
    Remove,
}

/// Why a section couldn't be read or written. The messages name the key and
/// the kind of problem, never the section's contents: serde's own message
/// quotes the offending value, so it is only reachable as the source.
#[derive(Debug, thiserror::Error)]
pub enum SectionError {
    /// The stored section doesn't fit the caller's type. Nothing was written.
    #[error("the {key} section of settings.json isn't in the expected shape ({:?} error)", .error.classify())]
    Mismatch {
        key: String,
        #[source]
        error: serde_json::Error,
    },
    /// The file exists but isn't a JSON object. Nothing was written.
    #[error("{} isn't a JSON object; fix or remove it", .0.display())]
    Unreadable(PathBuf),
    /// The key is one of the server's own [`Settings`] fields.
    #[error("{0} is a server setting, not a section")]
    ServerField(String),
    /// The file couldn't be read or written.
    #[error("couldn't read or write settings.json: {0}")]
    Io(#[source] std::io::Error),
    /// The new section couldn't be turned into JSON.
    #[error("couldn't encode the {key} section ({:?} error)", .error.classify())]
    Encode {
        key: String,
        #[source]
        error: serde_json::Error,
    },
    /// The blocking task running the read or write panicked or was cancelled.
    #[error("the settings task failed")]
    TaskFailed(#[source] tokio::task::JoinError),
}

fn decode_section<T: DeserializeOwned>(
    key: &str,
    value: Option<Value>,
) -> Result<Option<T>, SectionError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(value) => {
            serde_json::from_value(value)
                .map(Some)
                .map_err(|error| SectionError::Mismatch {
                    key: key.to_string(),
                    error,
                })
        }
    }
}

/// The top-level keys [`Settings`] owns. Written out rather than derived from
/// the struct, so the guard can't fail open; a unit test keeps it in step.
const SERVER_FIELDS: &[&str] = &[
    "maxPtySessions",
    "agentName",
    "agentCommand",
    "agentHarnesses",
    "defaultAgentHarness",
    "azureDevopsOrgUrl",
    "jiraBaseUrl",
    "jiraEmail",
    "googleClientId",
    "factoryGithubAppClientId",
    "telegramOtpWindowMinutes",
    "secretBackend",
    "onePasswordVault",
    "onePasswordItem",
    "colorTheme",
    "terminalFontSize",
    "attentionAnimation",
    "allowedSlashCommands",
    "channelMessaging",
    "codeMode",
    "diskWarningFreeGb",
    "diskCriticalFreeGb",
    "sharedCargoTargetDir",
    "factoryLines",
    "factoryInFlightWarning",
    "keychainSettingsMigrated",
];

fn is_server_field(key: &str) -> bool {
    SERVER_FIELDS.contains(&key)
}

/// `YARVIS_SETTINGS_PATH` if set and non-empty, else `~/.yarvis/settings.json`.
fn settings_path_from(
    settings_path: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
) -> PathBuf {
    if let Some(path) = settings_path.filter(|p| !p.is_empty()) {
        return PathBuf::from(path);
    }
    home.map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".yarvis")
        .join("settings.json")
}

fn read_from_disk(path: &Path) -> Settings {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<Settings>(&s).ok())
        .unwrap_or_default()
}

/// The whole document, sections included, for a read. A file that can't be
/// read or isn't a JSON object reads as empty.
fn read_document(path: &Path) -> Map<String, Value> {
    load_document(path).unwrap_or_default()
}

/// The whole document, for a write. A missing file is an empty document. One
/// that exists but isn't a JSON object is refused, so no save replaces a file
/// the user may still be able to fix.
fn load_document(path: &Path) -> Result<Map<String, Value>, SectionError> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
            return Err(SectionError::Unreadable(path.to_path_buf()));
        }
        Err(e) => return Err(SectionError::Io(e)),
    };
    match serde_json::from_str(&raw) {
        Ok(Value::Object(document)) => Ok(document),
        _ => Err(SectionError::Unreadable(path.to_path_buf())),
    }
}

/// Persists `settings`, reporting failure to the caller: every write is one
/// the user asked for and is told about.
///
/// The sections aren't modeled by [`Settings`], so the save overlays the
/// server's fields onto the document on disk rather than replacing it.
/// Every server field is written, `None` as `null`, so clearing one overwrites
/// the value on disk instead of leaving it behind.
fn save(path: &Path, settings: &Settings) -> Result<(), String> {
    let Value::Object(fields) = serde_json::to_value(settings).map_err(|e| e.to_string())? else {
        return Err("settings did not serialize to an object".to_string());
    };
    let mut document = load_document(path).map_err(|e| e.to_string())?;
    document.extend(fields);
    write_document(path, &document).map_err(|e| e.to_string())
}

/// Writes the whole document atomically (temp file, then rename), so a crash
/// mid-write can't leave settings.json truncated.
///
/// The temp file's name is unique to this write and it is created fresh
/// (`O_EXCL`, which never follows a symlink), so two processes saving at once
/// never write into the same file, and nothing planted or left over at that
/// name is reused.
fn write_document(path: &Path, document: &Map<String, Value>) -> std::io::Result<()> {
    let json = serde_json::to_string_pretty(document).map_err(std::io::Error::other)?;
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty());
    let file_name = path
        .file_name()
        .ok_or_else(|| std::io::Error::other("the settings path names no file"))?;
    let mut tmp_name = std::ffi::OsString::from(".");
    tmp_name.push(file_name);
    tmp_name.push(format!(
        ".{}.{:016x}.tmp",
        std::process::id(),
        rand::random::<u64>()
    ));
    let tmp = dir.map_or_else(|| PathBuf::from(&tmp_name), |d| d.join(&tmp_name));
    if let Some(dir) = dir {
        std::fs::create_dir_all(dir)?;
        // `create_dir_all` leaves an existing directory's mode alone, so a
        // folder an older build or another tool made too open is tightened
        // on every save. The file can hold a JIRA email.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    let written =
        write_new_private_file(&tmp, json.as_bytes()).and_then(|()| std::fs::rename(&tmp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

fn write_new_private_file(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options.open(path)?;
    file.write_all(contents)
}

/// Sets `field` to `value` unless it's already populated, reporting whether it
/// applied the change so the caller knows which Keychain keys to clear.
fn set_if_unset<T>(field: &mut Option<T>, value: T) -> bool {
    if field.is_some() {
        return false;
    }
    *field = Some(value);
    true
}

/// Copies any of [`LEGACY_SETTING_KEYS`] present in `root` into `settings`,
/// never overwriting a field the user already set. Returns the keys to remove
/// from the Keychain.
fn apply_legacy_migration(settings: &mut Settings, root: &Value) -> Vec<&'static str> {
    let mut migrated = Vec::new();
    for &key in LEGACY_SETTING_KEYS {
        let Some(value) = secret_blob::secret_from_root(root, key) else {
            continue;
        };
        let applied = match key {
            "azure_devops_org_url" => set_if_unset(&mut settings.azure_devops_org_url, value),
            "jira_base_url" => set_if_unset(&mut settings.jira_base_url, value),
            "jira_email" => set_if_unset(&mut settings.jira_email, value),
            "google_client_id" => set_if_unset(&mut settings.google_client_id, value),
            "telegram_otp_window_minutes" => match value.parse::<u32>() {
                // 0 isn't valid; treat it as malformed rather than migrating a
                // value the live setter would reject. Either way it is removed
                // so it isn't read again on every start.
                Ok(0) | Err(_) => true,
                Ok(minutes) => set_if_unset(&mut settings.telegram_otp_window_minutes, minutes),
            },
            _ => unreachable!("LEGACY_SETTING_KEYS and this match must stay in lockstep"),
        };
        if applied {
            migrated.push(key);
        }
    }
    migrated
}

/// What a backend switch did with the secrets, so the caller can say so.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Copied {
    /// The selection was already what was asked for, so nothing moved.
    Unchanged,
    /// The secrets were carried into the new store.
    Secrets,
    /// The old store held nothing to carry.
    NothingToCopy,
    /// The new store already held secrets and was left exactly as it was.
    TargetAlreadyHadSecrets,
}

/// Copies the secrets blob from `from` into `to`, unless `to` is already
/// occupied: its contents are something the user put there, and overwriting
/// them would lose whatever exists only in that copy.
///
/// Occupancy is judged on the *raw* stored text: unparseable text reads as an
/// empty object, so a 1Password note the user wrote by hand would otherwise
/// look empty and be overwritten.
fn copy_secrets(guard: &WriteGuard, from: &Store, to: &Store) -> Result<Copied, String> {
    let occupied = to.read_raw()?.is_some_and(|raw| !raw.trim().is_empty());
    if occupied {
        return Ok(Copied::TargetAlreadyHadSecrets);
    }
    let source = secret_blob::read_root_from(from)?;
    if source.as_object().is_none_or(|o| o.is_empty()) {
        return Ok(Copied::NothingToCopy);
    }
    secret_blob::write_root_to(guard, to, &source)?;
    Ok(Copied::Secrets)
}

/// The edit [`SettingsStore::set_agent_harness_secret`] makes to the
/// harness-secrets subtree. `declared` is called only for a non-empty value.
/// Returns whether anything changed.
fn write_harness_secret(
    subtree: &mut Value,
    harness_id: &str,
    key: &str,
    value: Option<String>,
    declared: impl FnOnce() -> bool,
) -> Result<bool, String> {
    let obj = subtree
        .as_object_mut()
        .expect("update_subtree passes an object");
    match value.filter(|v| !v.is_empty()) {
        Some(value) => {
            if !declared() {
                return Err(format!(
                    "harness \"{harness_id}\" declares no secret variable {key}; save the harness first"
                ));
            }
            let values = obj
                .entry(harness_id.to_string())
                .or_insert_with(|| Value::Object(serde_json::Map::new()));
            if !values.is_object() {
                *values = Value::Object(serde_json::Map::new());
            }
            values
                .as_object_mut()
                .expect("made an object above")
                .insert(key.to_string(), Value::String(value));
            Ok(true)
        }
        None => {
            let Some(values) = obj.get_mut(harness_id).and_then(Value::as_object_mut) else {
                return Ok(false);
            };
            let removed = values.remove(key).is_some();
            if values.is_empty() {
                obj.remove(harness_id);
            }
            Ok(removed)
        }
    }
}

/// Whether each secret variable a harness declares has a value stored.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessSecretStatus {
    harness_id: String,
    key: String,
    present: bool,
}

/// The stored settings plus the defaults an unset field falls back to, so the
/// UI can show what "unset" means without repeating constants that then drift
/// from the ones the server enforces.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsView {
    #[serde(flatten)]
    settings: Settings,
    default_max_pty_sessions: usize,
    max_configurable_pty_sessions: usize,
    default_agent_name: &'static str,
    default_agent_command: &'static str,
    /// True while the agent-command env override is set. It outranks the
    /// stored command, so the UI says which one is in force.
    agent_command_overridden_by_env: bool,
    default_telegram_otp_window_minutes: u32,
    default_allowed_slash_commands: &'static [&'static str],
    default_disk_warning_free_gb: u64,
    default_disk_critical_free_gb: u64,
    /// The backend `server.toml` sets, or `None` when `secretBackend` decides.
    /// When set, it is the store in use and the only one a switch accepts.
    configured_secret_backend: Option<SecretBackendKind>,
}

impl SettingsView {
    fn new(settings: Settings, configured_secret_backend: Option<SecretBackendKind>) -> Self {
        Self {
            settings,
            configured_secret_backend,
            default_max_pty_sessions: agent_policy::DEFAULT_MAX_SESSIONS,
            max_configurable_pty_sessions: agent_policy::MAX_CONFIGURABLE_SESSIONS,
            default_agent_name: agent_policy::DEFAULT_AGENT_NAME,
            default_agent_command: agent_policy::DEFAULT_AGENT_COMMAND,
            agent_command_overridden_by_env: agent_policy::agent_command_env().is_some(),
            default_telegram_otp_window_minutes: DEFAULT_TELEGRAM_OTP_WINDOW_MINUTES,
            default_allowed_slash_commands: agent_policy::DEFAULT_ALLOWED_SLASH_COMMANDS,
            default_disk_warning_free_gb: disk::DEFAULT_WARNING_FREE_GB,
            default_disk_critical_free_gb: disk::DEFAULT_CRITICAL_FREE_GB,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::HarnessKind;
    use crate::secret_blob::tests::memory;
    use crate::secret_store::memory::MemoryBackend;
    use serde_json::json;

    fn temp_store() -> (tempfile::TempDir, SettingsStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = SettingsStore::new(dir.path().join("settings.json"));
        (dir, store)
    }

    fn read_document(store: &SettingsStore) -> Value {
        serde_json::from_str(&std::fs::read_to_string(store.path()).unwrap()).unwrap()
    }

    #[test]
    fn disk_settings_round_trip_and_bad_values_are_rejected() {
        let (_dir, store) = temp_store();
        store.set_disk_thresholds(Some(80), Some(20)).unwrap();
        let s = store.snapshot();
        assert_eq!(
            (s.disk_warning_free_gb, s.disk_critical_free_gb),
            (Some(80), Some(20))
        );
        assert!(store.set_disk_thresholds(Some(10), Some(20)).is_err());
        assert_eq!(store.snapshot().disk_critical_free_gb, Some(20));
        store.set_disk_thresholds(None, None).unwrap();
        assert_eq!(store.snapshot().disk_warning_free_gb, None);

        store
            .set_shared_cargo_target_dir(Some(" /shared/target ".into()))
            .unwrap();
        assert_eq!(
            store.snapshot().shared_cargo_target_dir.as_deref(),
            Some("/shared/target")
        );
        assert!(
            store
                .set_shared_cargo_target_dir(Some("relative/target".into()))
                .is_err()
        );
        assert!(
            store
                .set_shared_cargo_target_dir(Some("/a\nexport X=1".into()))
                .is_err()
        );
        store
            .set_shared_cargo_target_dir(Some("  ".into()))
            .unwrap();
        assert_eq!(store.snapshot().shared_cargo_target_dir, None);
    }

    /// Fails when a field is added to [`Settings`] without being added to the
    /// section guard, or when one stops being serialized.
    #[test]
    fn the_server_field_list_matches_the_settings_struct() {
        let Value::Object(fields) = serde_json::to_value(Settings::default()).unwrap() else {
            panic!("Settings serializes to an object");
        };
        let mut serialized: Vec<&str> = fields.keys().map(String::as_str).collect();
        let mut listed = SERVER_FIELDS.to_vec();
        serialized.sort_unstable();
        listed.sort_unstable();
        assert_eq!(serialized, listed);
    }

    /// The rest of the settings cases are in `tests/app/settings.rs`. An empty
    /// variable falls back to `~/.yarvis`.
    #[test]
    fn resolves_the_override_path() {
        assert_eq!(
            settings_path_from(Some("/tmp/x/settings.json".into()), Some("/home/me".into())),
            Path::new("/tmp/x/settings.json")
        );
        assert_eq!(
            settings_path_from(Some("".into()), Some("/home/me".into())),
            Path::new("/home/me/.yarvis/settings.json")
        );
    }

    #[test]
    fn the_secrets_lock_sits_beside_the_settings_file() {
        let store = SettingsStore::new("/home/me/.yarvis/settings.json".into());
        assert_eq!(
            store.secrets_lock_path(),
            Path::new("/home/me/.yarvis/secrets.lock")
        );
    }

    #[test]
    fn a_stored_cap_survives_and_clearing_it_does_too() {
        let (_dir, store) = temp_store();
        store.set_max_pty_sessions(Some(120)).unwrap();
        assert_eq!(store.snapshot().max_pty_sessions, Some(120));
        store.set_max_pty_sessions(None).unwrap();
        assert_eq!(store.snapshot().max_pty_sessions, None);
    }

    #[test]
    fn a_malformed_file_reads_as_defaults() {
        let (_dir, store) = temp_store();
        std::fs::write(store.path(), "not json").unwrap();
        assert_eq!(store.snapshot().max_pty_sessions, None);
    }

    #[test]
    fn a_cap_out_of_range_is_rejected_and_nothing_is_stored() {
        let (_dir, store) = temp_store();
        assert!(store.set_max_pty_sessions(Some(0)).is_err());
        assert!(
            store
                .set_max_pty_sessions(Some(agent_policy::MAX_CONFIGURABLE_SESSIONS + 1))
                .is_err()
        );
        assert!(!store.path().exists());
        store
            .set_max_pty_sessions(Some(agent_policy::MAX_CONFIGURABLE_SESSIONS))
            .unwrap();
    }

    /// A write from another process between two of this one's saves must
    /// survive, since nothing is cached.
    #[test]
    fn a_setter_keeps_what_another_process_wrote_since() {
        let (_dir, store) = temp_store();
        store.set_max_pty_sessions(Some(5)).unwrap();
        std::fs::write(
            store.path(),
            json!({ "maxPtySessions": 5, "jiraEmail": "me@example.com" }).to_string(),
        )
        .unwrap();
        store.set_terminal_font_size(Some(14)).unwrap();
        let doc = read_document(&store);
        assert_eq!(doc["jiraEmail"], "me@example.com");
        assert_eq!(doc["terminalFontSize"], 14);
    }

    #[test]
    fn the_view_carries_the_keys_the_frontend_reads() {
        let json = serde_json::to_value(SettingsView::new(Settings::default(), None)).unwrap();
        assert!(json["maxPtySessions"].is_null());
        assert_eq!(
            json["defaultMaxPtySessions"],
            agent_policy::DEFAULT_MAX_SESSIONS
        );
        assert_eq!(
            json["maxConfigurablePtySessions"],
            agent_policy::MAX_CONFIGURABLE_SESSIONS
        );
        assert_eq!(json["defaultAgentName"], agent_policy::DEFAULT_AGENT_NAME);
        assert_eq!(
            json["defaultAgentCommand"],
            agent_policy::DEFAULT_AGENT_COMMAND
        );
        assert!(json["agentCommandOverriddenByEnv"].is_boolean());
        assert_eq!(json["defaultTelegramOtpWindowMinutes"], 120);
        for key in [
            "agentName",
            "agentCommand",
            "azureDevopsOrgUrl",
            "telegramOtpWindowMinutes",
            "secretBackend",
            "onePasswordVault",
            "onePasswordItem",
            "colorTheme",
            "terminalFontSize",
            "attentionAnimation",
            "allowedSlashCommands",
            "channelMessaging",
            "codeMode",
            "factoryLines",
            "factoryInFlightWarning",
            "configuredSecretBackend",
        ] {
            assert!(json[key].is_null(), "{key}");
        }
        assert_eq!(json["defaultAllowedSlashCommands"][0], "compact");
    }

    #[test]
    fn the_view_names_the_backend_server_toml_sets() {
        let (_dir, store) = temp_store();
        let json = serde_json::to_value(store.view(Some(SecretBackendKind::Vault))).unwrap();
        assert_eq!(json["configuredSecretBackend"], "vault");
    }

    #[test]
    fn allowed_slash_commands_are_normalized_and_deduplicated() {
        let (_dir, store) = temp_store();
        store
            .set_allowed_slash_commands(vec![
                "/Do-Code-Review".to_string(),
                " ".to_string(),
                "do-code-review".to_string(),
                "code-review-team-core:do-code-review".to_string(),
            ])
            .unwrap();
        assert_eq!(
            store.snapshot().allowed_slash_commands,
            Some(vec![
                "do-code-review".to_string(),
                "code-review-team-core:do-code-review".to_string(),
            ])
        );
        store.set_allowed_slash_commands(vec![]).unwrap();
        assert_eq!(store.snapshot().allowed_slash_commands, None);
    }

    #[test]
    fn a_slash_command_with_arguments_or_that_widens_the_session_is_rejected() {
        let (_dir, store) = temp_store();
        for bad in ["compact focus on tests", "review\n/login", "/permissions"] {
            assert!(store.set_allowed_slash_commands(vec![bad.into()]).is_err());
        }
        assert_eq!(store.snapshot().allowed_slash_commands, None);
    }

    #[test]
    fn a_blank_agent_field_clears_back_to_the_default() {
        let (_dir, store) = temp_store();
        store
            .set_agent(Some("Codex".into()), Some("codex --yolo".into()))
            .unwrap();
        assert_eq!(
            store.snapshot().agent_command.as_deref(),
            Some("codex --yolo")
        );
        store.set_agent(Some("   ".into()), None).unwrap();
        assert_eq!(store.snapshot().agent_name, None);
        assert_eq!(store.snapshot().agent_command, None);
    }

    #[test]
    fn a_control_character_in_the_agent_command_is_rejected() {
        let (_dir, store) = temp_store();
        for payload in [
            "claude\nrm -rf /",
            "claude\u{3}rm -rf /",
            "claude\u{15}rm -rf /",
        ] {
            assert!(store.set_agent(None, Some(payload.into())).is_err());
            assert_eq!(store.snapshot().agent_command, None);
        }
    }

    fn harness(id: &str, secret_env: &[&str]) -> AgentHarness {
        AgentHarness {
            id: id.to_string(),
            name: id.to_string(),
            kind: HarnessKind::Custom,
            command: "cloudbox run".to_string(),
            secret_env: secret_env.iter().map(|k| k.to_string()).collect(),
            ..AgentHarness::default()
        }
    }

    fn blob(store: &SettingsStore, backend: Arc<MemoryBackend>) -> SecretBlob {
        SecretBlob::with_store(memory(backend), store.clone())
    }

    fn harness_ids(store: &SettingsStore) -> Option<Vec<String>> {
        store
            .snapshot()
            .agent_harnesses
            .map(|list| list.into_iter().map(|h| h.id).collect())
    }

    #[test]
    fn a_harness_list_and_default_survive_and_the_built_in_is_stored_as_absent() {
        let (_dir, store) = temp_store();
        let secrets = blob(&store, MemoryBackend::empty());
        store
            .set_agent_harnesses(&secrets, vec![harness("box", &[])], Some("box".into()))
            .unwrap();
        assert_eq!(harness_ids(&store), Some(vec!["box".to_string()]));
        assert_eq!(
            store.snapshot().default_agent_harness.as_deref(),
            Some("box")
        );

        store
            .set_agent_harnesses(&secrets, vec![], Some("claude".into()))
            .unwrap();
        assert_eq!(store.snapshot().agent_harnesses, None);
        assert_eq!(store.snapshot().default_agent_harness, None);
        let raw = std::fs::read_to_string(store.path()).unwrap();
        assert!(!raw.contains(r#""claude""#), "{raw}");
    }

    #[test]
    fn an_invalid_harness_list_is_rejected_and_nothing_is_stored() {
        let (_dir, store) = temp_store();
        let secrets = blob(&store, MemoryBackend::empty());
        store
            .set_agent_harnesses(&secrets, vec![harness("box", &[])], None)
            .unwrap();
        for (list, default_id) in [
            (vec![harness("Not An Id", &[])], None),
            (vec![harness("box", &[]), harness("box", &[])], None),
            (vec![harness("box", &[])], Some("missing".to_string())),
        ] {
            assert!(
                store
                    .set_agent_harnesses(&secrets, list, default_id)
                    .is_err()
            );
            assert_eq!(harness_ids(&store), Some(vec!["box".to_string()]));
        }
    }

    /// A harness that reused the id and variable would otherwise be launched
    /// with a value stored for the one it replaced.
    #[test]
    fn a_dropped_secret_variable_loses_its_stored_value() {
        let (_dir, store) = temp_store();
        store
            .set_agent_harnesses(
                &blob(&store, MemoryBackend::empty()),
                vec![harness("box", &["TOKEN", "KEEP"])],
                None,
            )
            .unwrap();
        let held = MemoryBackend::holding(
            r#"{"agent_harness_env":{"box":{"TOKEN":"t","KEEP":"k"}},"github_token":"g"}"#,
        );
        store
            .set_agent_harnesses(
                &blob(&store, held.clone()),
                vec![harness("box", &["KEEP"])],
                None,
            )
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&held.contents().unwrap()).unwrap(),
            json!({ "agent_harness_env": { "box": { "KEEP": "k" } }, "github_token": "g" })
        );
    }

    /// Saving the list first would leave a value no later save can see as
    /// dropped, so a failed clear must stop the save.
    #[test]
    fn a_save_whose_dropped_secrets_cannot_be_cleared_stores_nothing() {
        let (_dir, store) = temp_store();
        store
            .set_agent_harnesses(
                &blob(&store, MemoryBackend::empty()),
                vec![harness("box", &["TOKEN"])],
                None,
            )
            .unwrap();
        let unreadable = blob(&store, MemoryBackend::unreadable());
        assert!(
            store
                .set_agent_harnesses(&unreadable, vec![], None)
                .is_err()
        );
        assert_eq!(harness_ids(&store), Some(vec!["box".to_string()]));
    }

    #[test]
    fn a_harness_secret_is_written_only_for_a_declared_variable() {
        let (_dir, store) = temp_store();
        let backend = MemoryBackend::empty();
        let secrets = blob(&store, backend.clone());
        assert!(
            store
                .set_agent_harness_secret(&secrets, "box", "TOKEN", Some("t".into()))
                .is_err()
        );
        assert!(backend.writes().is_empty());
        store
            .set_agent_harnesses(&secrets, vec![harness("box", &["TOKEN"])], None)
            .unwrap();
        store
            .set_agent_harness_secret(&secrets, "box", "TOKEN", Some("t".into()))
            .unwrap();
        let status = store.list_agent_harness_secret_status(&secrets).unwrap();
        assert_eq!(
            serde_json::to_value(status).unwrap(),
            json!([{ "harnessId": "box", "key": "TOKEN", "present": true }])
        );
    }

    #[test]
    fn removing_a_harness_secret_works_for_any_name_and_drops_an_emptied_entry() {
        let mut subtree = json!({ "box": { "OLD": "o", "TOKEN": "t" } });
        let not_checked = || unreachable!("removal must not need a declared variable");
        assert_eq!(
            write_harness_secret(&mut subtree, "box", "OLD", None, not_checked),
            Ok(true)
        );
        assert_eq!(
            write_harness_secret(
                &mut subtree,
                "box",
                "TOKEN",
                Some(String::new()),
                not_checked
            ),
            Ok(true)
        );
        assert_eq!(subtree, json!({}));
        assert_eq!(
            write_harness_secret(&mut subtree, "box", "TOKEN", None, not_checked),
            Ok(false)
        );
    }

    #[test]
    fn a_blank_text_setting_clears_back_to_unset() {
        let (_dir, store) = temp_store();
        store
            .set_text_field(
                TextField::AzureDevopsOrgUrl,
                Some("https://dev.azure.com/acme".into()),
            )
            .unwrap();
        assert_eq!(
            store.snapshot().azure_devops_org_url.as_deref(),
            Some("https://dev.azure.com/acme")
        );
        store
            .set_text_field(TextField::AzureDevopsOrgUrl, Some("   ".into()))
            .unwrap();
        assert_eq!(store.snapshot().azure_devops_org_url, None);
    }

    /// Each field the Settings screen saves lands in its own key and is read
    /// back by the server.
    #[test]
    fn the_jira_and_google_fields_are_stored_and_reach_the_sidecar() {
        let (_dir, store) = temp_store();
        store
            .set_text_field(
                TextField::JiraBaseUrl,
                Some(" https://acme.atlassian.net ".into()),
            )
            .unwrap();
        store
            .set_text_field(
                TextField::GoogleClientId,
                Some("123.apps.googleusercontent.com".into()),
            )
            .unwrap();
        let doc = read_document(&store);
        assert_eq!(doc["jiraBaseUrl"], "https://acme.atlassian.net");
        assert_eq!(doc["googleClientId"], "123.apps.googleusercontent.com");
        let settings = store.snapshot();
        assert_eq!(
            settings.jira_base_url.as_deref(),
            Some("https://acme.atlassian.net")
        );
        assert_eq!(
            settings.google_client_id.as_deref(),
            Some("123.apps.googleusercontent.com")
        );

        store.set_text_field(TextField::JiraBaseUrl, None).unwrap();
        store
            .set_text_field(TextField::GoogleClientId, Some("".into()))
            .unwrap();
        let settings = store.snapshot();
        assert_eq!(settings.jira_base_url, None);
        assert_eq!(settings.google_client_id, None);
    }

    #[cfg(unix)]
    #[test]
    fn the_settings_folder_is_created_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let yarvis = dir.path().join("home").join(".yarvis");
        let store = SettingsStore::new(yarvis.join("settings.json"));
        store.ensure_dir();
        let mode = std::fs::metadata(&yarvis).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        // A folder another tool made too open is tightened.
        std::fs::set_permissions(&yarvis, std::fs::Permissions::from_mode(0o755)).unwrap();
        store.ensure_dir();
        let mode = std::fs::metadata(&yarvis).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    #[test]
    fn small_settings_round_trip_and_zero_is_rejected() {
        let (_dir, store) = temp_store();
        store.set_channel_messaging(true).unwrap();
        assert_eq!(store.snapshot().channel_messaging, Some(true));
        store.set_channel_messaging(false).unwrap();
        assert_eq!(store.snapshot().channel_messaging, None);
        store.set_code_mode(true).unwrap();
        assert_eq!(store.snapshot().code_mode, Some(true));
        store.set_code_mode(false).unwrap();
        assert_eq!(store.snapshot().code_mode, None);

        store
            .set_text_field(TextField::ColorTheme, Some("palenight".into()))
            .unwrap();
        store.set_terminal_font_size(Some(18)).unwrap();
        store.set_attention_animation(Some(false)).unwrap();
        store.set_telegram_otp_window_minutes(Some(45)).unwrap();
        let s = store.snapshot();
        assert_eq!(s.color_theme.as_deref(), Some("palenight"));
        assert_eq!(s.terminal_font_size, Some(18));
        assert_eq!(s.attention_animation, Some(false));
        assert_eq!(s.telegram_otp_window_minutes, Some(45));

        assert!(store.set_terminal_font_size(Some(0)).is_err());
        assert!(store.set_telegram_otp_window_minutes(Some(0)).is_err());
        assert_eq!(store.snapshot().terminal_font_size, Some(18));
    }

    #[test]
    fn legacy_keychain_values_are_migrated_and_secrets_stay() {
        let mut settings = Settings::default();
        let root = json!({
            "anthropic_api_key": "sk-ant-should-stay",
            "telegram_allowed_chat_ids": "123,456",
            "azure_devops_org_url": "https://dev.azure.com/acme",
            "jira_base_url": "https://acme.atlassian.net",
            "jira_email": "dev@acme.com",
            "google_client_id": "abc.apps.googleusercontent.com",
            "telegram_otp_window_minutes": "45",
        });
        let migrated = apply_legacy_migration(&mut settings, &root);
        assert_eq!(settings.jira_email.as_deref(), Some("dev@acme.com"));
        assert_eq!(settings.telegram_otp_window_minutes, Some(45));
        assert_eq!(migrated.len(), 5);
        assert!(!migrated.contains(&"telegram_allowed_chat_ids"));
    }

    #[test]
    fn migration_never_overwrites_and_discards_a_bad_otp_window() {
        let mut settings = Settings {
            jira_base_url: Some("https://mine.atlassian.net".into()),
            ..Settings::default()
        };
        let root = json!({
            "jira_base_url": "https://legacy.atlassian.net",
            "telegram_otp_window_minutes": "0",
        });
        let migrated = apply_legacy_migration(&mut settings, &root);
        assert_eq!(
            settings.jira_base_url.as_deref(),
            Some("https://mine.atlassian.net")
        );
        assert_eq!(settings.telegram_otp_window_minutes, None);
        assert_eq!(migrated, vec!["telegram_otp_window_minutes"]);
    }

    #[test]
    fn the_migration_moves_values_out_of_the_keychain_once() {
        let (_dir, store) = temp_store();
        let keychain_fake =
            MemoryBackend::holding(r#"{"jira_email":"dev@acme.com","github_token":"g"}"#);
        let keychain = memory(keychain_fake.clone());
        let secrets = SecretBlob::with_store(keychain.clone(), store.clone());
        store.migrate_keychain_settings(&secrets, &keychain);
        assert_eq!(store.snapshot().jira_email.as_deref(), Some("dev@acme.com"));
        assert_eq!(
            serde_json::from_str::<Value>(&keychain_fake.contents().unwrap()).unwrap(),
            json!({ "github_token": "g" })
        );
        store.migrate_keychain_settings(&secrets, &keychain);
        assert_eq!(
            keychain_fake.writes().len(),
            1,
            "a second start reads nothing"
        );
    }

    /// A Keychain that can't be read leaves the flag unset, so the next start
    /// tries again.
    #[test]
    fn an_unreadable_keychain_skips_the_migration_until_next_time() {
        let (_dir, store) = temp_store();
        let keychain = memory(MemoryBackend::unreadable());
        let secrets = SecretBlob::with_store(keychain.clone(), store.clone());
        store.migrate_keychain_settings(&secrets, &keychain);
        assert_eq!(store.snapshot().keychain_settings_migrated, None);
        assert!(!store.path().exists());
    }

    /// The settings are saved before the Keychain is touched, so a failed
    /// clear leaves the values in both places rather than in neither.
    #[test]
    fn a_keychain_that_cannot_be_cleared_still_keeps_the_migrated_values() {
        let (_dir, store) = temp_store();
        let held = r#"{"jira_email":"dev@acme.com"}"#;
        let fake = MemoryBackend::read_only(held);
        let keychain = memory(fake.clone());
        let secrets = SecretBlob::with_store(keychain.clone(), store.clone());
        store.migrate_keychain_settings(&secrets, &keychain);
        assert_eq!(store.snapshot().jira_email.as_deref(), Some("dev@acme.com"));
        assert_eq!(store.snapshot().keychain_settings_migrated, Some(true));
        assert_eq!(fake.contents().as_deref(), Some(held));
    }

    /// Sections owned by other modules live in this same file, so a save must
    /// carry them across, and a cleared field must not keep its value.
    #[test]
    fn a_save_keeps_the_sidecar_sections_and_clears_what_it_clears() {
        let (_dir, store) = temp_store();
        let providers = json!({ "litellm": { "baseUrl": "http://localhost:4000" } });
        std::fs::write(
            store.path(),
            json!({ "maxPtySessions": 5, "jiraEmail": "me@example.com", "customProviders": providers })
                .to_string(),
        )
        .unwrap();
        store.set_max_pty_sessions(Some(10)).unwrap();
        store.set_text_field(TextField::JiraEmail, None).unwrap();
        let doc = read_document(&store);
        assert_eq!(doc["customProviders"], providers);
        assert_eq!(doc["maxPtySessions"], 10);
        assert!(doc["jiraEmail"].is_null(), "{doc}");
    }

    fn guard(store: &SettingsStore) -> WriteGuard {
        SecretBlob::with_store(memory(MemoryBackend::empty()), store.clone())
            .lock_for_write()
            .unwrap()
    }

    #[test]
    fn an_empty_target_receives_the_source_blob() {
        let (_dir, store) = temp_store();
        let target = MemoryBackend::empty();
        let copied = copy_secrets(
            &guard(&store),
            &memory(MemoryBackend::holding(r#"{"github_token":"t"}"#)),
            &memory(target.clone()),
        )
        .unwrap();
        assert_eq!(copied, Copied::Secrets);
        assert_eq!(target.contents().unwrap(), r#"{"github_token":"t"}"#);
    }

    #[test]
    fn nothing_is_copied_from_an_empty_source() {
        let (_dir, store) = temp_store();
        let target = MemoryBackend::empty();
        let copied = copy_secrets(
            &guard(&store),
            &memory(MemoryBackend::empty()),
            &memory(target.clone()),
        )
        .unwrap();
        assert_eq!(copied, Copied::NothingToCopy);
        assert!(target.writes().is_empty());
    }

    /// Occupancy is judged on the raw text, so a hand-written note that isn't
    /// JSON is left alone too.
    #[test]
    fn an_occupied_target_is_left_alone() {
        let (_dir, store) = temp_store();
        for held in [r#"{"github_token":"theirs"}"#, "my recovery codes"] {
            let target = MemoryBackend::holding(held);
            let copied = copy_secrets(
                &guard(&store),
                &memory(MemoryBackend::holding(r#"{"github_token":"ours"}"#)),
                &memory(target.clone()),
            )
            .unwrap();
            assert_eq!(copied, Copied::TargetAlreadyHadSecrets);
            assert!(target.writes().is_empty());
        }
    }

    #[test]
    fn an_unreachable_or_unwritable_target_is_reported() {
        let (_dir, store) = temp_store();
        let source = || memory(MemoryBackend::holding(r#"{"github_token":"t"}"#));
        let err = copy_secrets(
            &guard(&store),
            &source(),
            &memory(MemoryBackend::unreadable()),
        )
        .unwrap_err();
        assert!(err.contains("the fake store"), "{err}");
        assert!(
            copy_secrets(
                &guard(&store),
                &source(),
                &memory(MemoryBackend::unwritable())
            )
            .is_err()
        );
    }

    #[test]
    fn a_backend_other_than_the_configured_one_is_refused() {
        let (_dir, store) = temp_store();
        let secrets = blob(&store, MemoryBackend::empty());
        let err = store
            .set_secret_backend(
                &secrets,
                Some(SecretBackendKind::Keychain),
                "onepassword",
                None,
                None,
            )
            .unwrap_err();
        assert!(matches!(err, BackendSwitchError::NotConfigured));
        assert!(err.to_string().contains("server.toml"));
        assert!(matches!(
            store.set_secret_backend(
                &secrets,
                Some(SecretBackendKind::Keychain),
                "nope",
                None,
                None
            ),
            Err(BackendSwitchError::Invalid(_))
        ));
        assert_eq!(
            store
                .set_secret_backend(
                    &secrets,
                    Some(SecretBackendKind::Keychain),
                    "keychain",
                    None,
                    None
                )
                .unwrap(),
            Copied::Unchanged
        );
        assert!(!store.path().exists(), "a no-op switch saves nothing");
    }

    #[test]
    fn a_onepassword_switch_needs_a_vault_and_an_item() {
        let (_dir, store) = temp_store();
        let secrets = blob(&store, MemoryBackend::empty());
        let err = store
            .set_secret_backend(
                &secrets,
                Some(SecretBackendKind::OnePassword),
                "onepassword",
                Some("Private".into()),
                None,
            )
            .unwrap_err();
        assert!(matches!(err, BackendSwitchError::Invalid(_)), "{err}");
    }

    /// With no backend in `server.toml`, the switch follows the desktop app's
    /// rules: `settings.json` holds the choice, and the vault can't be picked.
    #[test]
    fn with_no_configured_backend_settings_hold_the_choice() {
        let (_dir, store) = temp_store();
        let secrets = blob(&store, MemoryBackend::empty());
        assert!(matches!(
            store.set_secret_backend(&secrets, None, "vault", None, None),
            Err(BackendSwitchError::NotConfigured)
        ));
        std::fs::write(
            store.path(),
            json!({ "secretBackend": "onepassword", "onePasswordVault": "Private", "onePasswordItem": "Yarvis" })
                .to_string(),
        )
        .unwrap();
        let copied = store
            .set_secret_backend(
                &secrets,
                None,
                "onepassword",
                Some("Private".into()),
                Some("Yarvis".into()),
            )
            .unwrap();
        assert_eq!(copied, Copied::Unchanged);
        assert!(store.snapshot().selects_onepassword());
    }

    /// A server whose `server.toml` picks 1Password, given its first item:
    /// the secrets the desktop app kept in the Keychain are copied in before
    /// the item is saved, so the switch doesn't leave the user with no keys.
    #[test]
    fn the_first_onepassword_item_is_filled_from_the_keychain() {
        let (_dir, store) = temp_store();
        let secrets = blob(&store, MemoryBackend::empty());
        let keychain = MemoryBackend::holding(r#"{"github_token":"gho_kept"}"#);
        let item = MemoryBackend::empty();
        let probed = std::sync::Mutex::new(Vec::new());
        let copied = store
            .set_secret_backend_with(
                &secrets,
                Some(SecretBackendKind::OnePassword),
                "onepassword",
                Some("Private".into()),
                Some("Yarvis".into()),
                |target| match target {
                    Target::Keychain => memory(keychain.clone()),
                    Target::OnePassword(_) => memory(item.clone()),
                },
                |item| {
                    probed.lock().unwrap().push(item.clone());
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(copied, Copied::Secrets);
        assert_eq!(
            item.contents().as_deref(),
            Some(r#"{"github_token":"gho_kept"}"#)
        );
        assert_eq!(
            *probed.lock().unwrap(),
            vec![ItemRef::new("Private", "Yarvis").unwrap()]
        );
        // The Keychain copy stays, so a mistyped item can be switched back from.
        assert!(keychain.writes().is_empty());
        let settings = store.snapshot();
        assert_eq!(settings.one_password_vault.as_deref(), Some("Private"));
        assert_eq!(settings.one_password_item.as_deref(), Some("Yarvis"));
        assert!(settings.selects_onepassword());
    }

    /// A vault that can't be reached stops the switch before anything is
    /// copied or saved.
    #[test]
    fn a_failed_probe_copies_and_saves_nothing() {
        let (_dir, store) = temp_store();
        let secrets = blob(&store, MemoryBackend::empty());
        let item = MemoryBackend::empty();
        let err = store
            .set_secret_backend_with(
                &secrets,
                Some(SecretBackendKind::OnePassword),
                "onepassword",
                Some("Privat".into()),
                Some("Yarvis".into()),
                |target| match target {
                    Target::Keychain => memory(MemoryBackend::holding(r#"{"github_token":"t"}"#)),
                    Target::OnePassword(_) => memory(item.clone()),
                },
                |_| Err("1Password has no vault named 'Privat'".into()),
            )
            .unwrap_err();
        assert!(err.to_string().contains("Privat"), "{err}");
        assert!(item.writes().is_empty());
        assert!(!store.path().exists());
    }

    /// Re-saving the item already in use touches no store at all, so no `op`
    /// call is made.
    #[test]
    fn re_saving_the_same_item_is_unchanged() {
        let (_dir, store) = temp_store();
        std::fs::write(
            store.path(),
            json!({ "onePasswordVault": "Private", "onePasswordItem": "Yarvis" }).to_string(),
        )
        .unwrap();
        let secrets = blob(&store, MemoryBackend::empty());
        let copied = store
            .set_secret_backend(
                &secrets,
                Some(SecretBackendKind::OnePassword),
                "onepassword",
                Some(" Private ".into()),
                Some("Yarvis".into()),
            )
            .unwrap();
        assert_eq!(copied, Copied::Unchanged);
    }
}
