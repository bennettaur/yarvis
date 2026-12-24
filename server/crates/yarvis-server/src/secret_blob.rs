//! The secrets blob: what it holds and who may write to it.
//!
//! Every Yarvis secret (API keys, the database URL, and the custom-provider,
//! MCP-server, embeddings-provider and harness credentials owned by their
//! modules) lives in a **single** item, stored as one JSON object. One item
//! rather than one per secret means the store authorizes access once instead of
//! prompting for each secret in turn, so every module that needs credential
//! storage nests its data under a key in this blob rather than opening its own
//! item.
//!
//! Which store holds the item is chosen by `[secrets] backend` in
//! `server.toml` ([`crate::secret_store`]). Nothing here or downstream depends
//! on the answer. The 1Password item's vault and title come from
//! `settings.json` and are read on every access, so a switch to another item is
//! honored at once.
//!
//! Clients can store and clear secrets and check presence, but never read
//! values back. The server reads values only for its own feature code and to
//! inject them into the sessions that need them.
//!
//! A read that fails is *not* an empty store. Every write here is a
//! read-modify-write of the shared blob, so treating an unreachable store as
//! empty (a locked 1Password, a dismissed Touch ID prompt, a locked vault)
//! would erase every other secret on the next save. Hence [`SecretBlob::read_root`]
//! is fallible and every caller refuses to write on an error.
//!
//! For the same reason, two writes must not overlap: each would save its own
//! copy of the blob, and the one that lands second drops the other's change.
//! Writers come from HTTP requests, `Core`'s token savers and startup
//! migrations, and from a desktop app running beside the server, since they
//! share the item. So every write holds [`SecretBlob::lock_for_write`]
//! from the read to the write, usually through [`SecretBlob::update_root`].
//!
//! Every call here blocks (a Keychain prompt, an `op` call of up to a minute,
//! the lock wait), so async callers run them on the blocking pool. For reads
//! that is [`SecretBlob::read_root_async`].
//!
//! Reads are cached for [`READ_CACHE_TTL`], because a 1Password read takes up
//! to a second and routes read the blob per request (voice reads it once per
//! spoken sentence). Concurrent reads of a cold cache share one store read,
//! and share its failure too, so a locked 1Password prompts once rather than
//! once per waiting request. A failure is then repeated for
//! [`FAILED_READ_TTL`], a few seconds, rather than the full TTL. Every write in
//! this process goes through [`write_root_to`], which invalidates every blob's
//! cached copy of that item, and [`SecretBlob::update_root`] then caches what
//! it wrote, so a read after this process's own write sees it. A write by
//! another process (a desktop app, or another server sharing the 1Password
//! item) can stay unseen for up to the TTL. A backend whose
//! [`SecretBackend::cacheable`] is false, the vault's, is read every time.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions, TryLockError as FileTryLockError};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{Map, Value};

use crate::config::SecretBackendKind;
use crate::secret_store::SecretBackend;
use crate::secret_store::keychain::KeychainBackend;
use crate::secret_store::onepassword::{ItemRef, OnePasswordBackend};
use crate::settings::SettingsStore;
use crate::vault::Vault;

/// The complete set of top-level secrets clients may write. Writes to any
/// other key are rejected so a client cannot store arbitrary data in the
/// secret store.
pub const SECRET_KEYS: &[&str] = &[
    "anthropic_api_key",
    "gemini_api_key",
    "cerebras_api_key",
    "huggingface_api_key",
    "github_token",
    "azure_devops_token",
    "jira_api_token",
    "google_client_secret",
    "parallel_api_key",
    "verify_agent_signing_key",
    "telegram_bot_token",
    "telegram_allowed_chat_ids",
    "telegram_otp_secret",
    // The factory's GitHub App private key (PEM). Only the server reads it,
    // to sign the app's JWTs; no session is ever given it or a write token.
    "factory_github_app_private_key",
    // What container builders' model calls carry. The bridge adds one on the
    // host, so neither is ever put in a container.
    "factory_anthropic_api_key",
    "factory_claude_oauth_token",
];

/// A backend and the name it goes by in an error the user reads.
#[derive(Clone)]
pub struct Store {
    pub label: &'static str,
    pub backend: Arc<dyn SecretBackend>,
}

impl Store {
    pub fn keychain() -> Self {
        Self {
            label: "the macOS Keychain",
            backend: Arc::new(KeychainBackend),
        }
    }

    pub fn onepassword(item: ItemRef) -> Self {
        Self {
            label: "1Password",
            backend: Arc::new(OnePasswordBackend::new(item)),
        }
    }

    /// The raw stored text, or `None` when nothing is stored.
    pub fn read_raw(&self) -> Result<Option<String>, String> {
        self.backend
            .read_root()
            .map_err(|e| format!("could not read secrets from {}: {e}", self.label))
    }
}

#[derive(Clone)]
enum Selection {
    /// `server.toml` names no backend, so `settings.json`'s `secretBackend`
    /// decides on every access, as it does for the desktop app.
    FromSettings,
    Keychain,
    /// The item named by `onePasswordVault`/`onePasswordItem` in settings.
    OnePassword,
    /// A store chosen by whoever built this blob: tests, and the vault.
    Fixed(Store),
}

/// The secrets blob, in whichever store the server is configured to use.
#[derive(Clone)]
pub struct SecretBlob {
    selection: Selection,
    settings: SettingsStore,
    cache: Arc<ReadCache>,
}

#[derive(Serialize)]
pub struct SecretStatus {
    key: String,
    present: bool,
}

impl SecretBlob {
    /// The blob in the store `kind` names, or the one `settings.json` names
    /// when `kind` is unset. With the vault, every access fails with
    /// [`crate::secret_store::SecretError::Locked`] until it is unlocked.
    pub fn from_config(
        kind: Option<SecretBackendKind>,
        settings: SettingsStore,
        vault: &Vault,
    ) -> Self {
        let selection = match kind {
            None => Selection::FromSettings,
            Some(SecretBackendKind::Keychain) => Selection::Keychain,
            Some(SecretBackendKind::OnePassword) => Selection::OnePassword,
            Some(SecretBackendKind::Vault) => Selection::Fixed(Store {
                label: "the server's vault",
                backend: vault.secret_backend(),
            }),
        };
        Self {
            selection,
            settings,
            cache: Arc::new(ReadCache::new(READ_CACHE_TTL, FAILED_READ_TTL)),
        }
    }

    /// The blob in `store`, whatever the config says.
    pub fn with_store(store: Store, settings: SettingsStore) -> Self {
        Self {
            selection: Selection::Fixed(store),
            settings,
            cache: Arc::new(ReadCache::new(READ_CACHE_TTL, FAILED_READ_TTL)),
        }
    }

    pub fn settings(&self) -> &SettingsStore {
        &self.settings
    }

    /// The store in use right now. Settings are read on every call, so a
    /// switch made since, here or by a desktop app sharing the file, is
    /// honored.
    ///
    /// A 1Password selection with no usable item is an error rather than a
    /// fallback to the Keychain: reading or writing somewhere else would leave
    /// the user looking at one store while their secrets went to another.
    pub fn active(&self) -> Result<Store, String> {
        let onepassword = || {
            self.settings
                .snapshot()
                .onepassword_item()
                .map(Store::onepassword)
                .map_err(|e| {
                    format!("the 1Password backend needs a vault and an item in Settings: {e}")
                })
        };
        match &self.selection {
            Selection::FromSettings if self.settings.snapshot().selects_onepassword() => {
                onepassword()
            }
            Selection::FromSettings | Selection::Keychain => Ok(Store::keychain()),
            Selection::OnePassword => onepassword(),
            Selection::Fixed(store) => Ok(store.clone()),
        }
    }

    /// The id `store`'s reads are cached under, or `None` when they aren't
    /// cached.
    fn cache_id(store: &Store) -> Option<String> {
        store.backend.cacheable().then(|| store.backend.item_id())
    }

    /// Drops a remembered failed read, so the next read goes to the store. For
    /// a caller retrying because the user asked it to, such as after unlocking
    /// 1Password.
    pub fn forget_failed_read(&self) {
        *self
            .cache
            .failure
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// [`Self::read_root`] on the blocking pool. Async callers use this rather
    /// than calling `read_root` or wrapping it themselves, since a cold read
    /// can wait on a 1Password prompt for up to a minute. A panic in the read
    /// resumes in the caller, as it would for a sync call.
    pub async fn read_root_async(&self) -> Result<Value, String> {
        let blob = self.clone();
        match tokio::task::spawn_blocking(move || blob.read_root()).await {
            Ok(read) => read,
            Err(e) if e.is_panic() => std::panic::resume_unwind(e.into_panic()),
            Err(e) => Err(format!("reading the secrets was cancelled: {e}")),
        }
    }

    /// Reads the entire secrets blob from the configured store, or from the
    /// cache when a read in the last [`READ_CACHE_TTL`] found it. Callers that
    /// need several values read once and pick fields from the result. Async
    /// callers use [`Self::read_root_async`].
    pub fn read_root(&self) -> Result<Value, String> {
        let store = self.active()?;
        let Some(item) = Self::cache_id(&store) else {
            return read_root_from(&store);
        };
        // One reader fills the cache while the others wait. A waiter then
        // takes the fill's result, failure included, instead of reading again.
        // Counted before the first lookup, so a fill that finishes between the
        // two still counts as one this reader waited on.
        let fills_before_waiting = self.cache.fills.load(Ordering::SeqCst);
        if let Some(read) = self.cache.lookup(&item, None) {
            return read;
        }
        let _filling = self
            .cache
            .fill
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(read) = self.cache.lookup(&item, Some(fills_before_waiting)) {
            return read;
        }
        let generation = write_generation(&item);
        let read = read_root_from(&store);
        self.cache.record(item, &read, generation);
        read
    }

    /// Waits for, and takes, the lock every write of the secrets blob holds:
    /// a mutex within this process plus `secrets.lock` beside `settings.json`,
    /// which the desktop app takes too. A writer that panicked left nothing
    /// half-written in the store, so a poisoned mutex is still safe to take.
    pub fn lock_for_write(&self) -> Result<WriteGuard, String> {
        let deadline = Instant::now() + LOCK_WAIT;
        let local = loop {
            match WRITE_LOCK.try_lock() {
                Ok(guard) => break guard,
                Err(TryLockError::Poisoned(poisoned)) => break poisoned.into_inner(),
                Err(TryLockError::WouldBlock) => wait_until(deadline)?,
            }
        };
        let file = lock_file(&self.settings.secrets_lock_path(), deadline)?;
        Ok(WriteGuard {
            _file: file,
            _local: local,
        })
    }

    /// Reads the blob, lets `edit` change it, and writes it back, holding the
    /// write lock throughout. `edit` returns whether it changed anything; when
    /// it didn't, nothing is written, which spares a 1Password user a prompt
    /// for a no-op. The store is looked up after the lock is taken, so a switch
    /// that finished while this write waited is honored.
    pub fn update_root(
        &self,
        edit: impl FnOnce(&mut Value) -> Result<bool, String>,
    ) -> Result<(), String> {
        let guard = self.lock_for_write()?;
        let store = self.active()?;
        let (root, written) = edit_root_locked(&guard, &store, edit)?;
        if written && let Some(item) = Self::cache_id(&store) {
            // No other writer in this process can run while the lock is held,
            // so `root` is what the store holds as of this generation.
            let generation = write_generation(&item);
            self.cache.put(item, &root, generation);
        }
        Ok(())
    }

    /// [`Self::update_root`] for a module that keeps its credentials in one
    /// subtree of the blob under `key`. `edit` always sees an object: a missing
    /// subtree, or one that isn't an object, reads as `{}`.
    pub fn update_subtree(
        &self,
        key: &str,
        edit: impl FnOnce(&mut Value) -> Result<bool, String>,
    ) -> Result<(), String> {
        self.update_root(|root| edit_subtree(root, key, edit))
    }

    pub fn set_secret(&self, key: &str, value: String) -> Result<(), String> {
        check_known(key)?;
        self.update_root(|root| {
            let obj = root.as_object_mut().expect("checked by update_root");
            obj.insert(key.to_string(), Value::String(value));
            Ok(true)
        })
    }

    pub fn get_secret_status(&self, key: &str) -> Result<bool, String> {
        check_known(key)?;
        Ok(secret_from_root(&self.read_root()?, key).is_some())
    }

    pub fn delete_secret(&self, key: &str) -> Result<(), String> {
        check_known(key)?;
        self.update_root(|root| {
            let obj = root.as_object_mut().expect("checked by update_root");
            Ok(obj.remove(key).is_some())
        })
    }

    /// Every key's presence from one read, so Settings loads with a single
    /// store access rather than one per secret.
    pub fn list_secret_status(&self) -> Result<Vec<SecretStatus>, String> {
        let root = self.read_root()?;
        Ok(SECRET_KEYS
            .iter()
            .map(|key| SecretStatus {
                key: (*key).to_string(),
                present: secret_from_root(&root, key).is_some(),
            })
            .collect())
    }

    /// Stores the GitHub token a device-flow sign-in received. Reached through
    /// `Core::save_github_token`, so it writes only `github_token` and checks
    /// the token instead of trusting the caller.
    pub fn store_github_token(&self, token: &str) -> Result<(), String> {
        validate_github_token(token)?;
        self.set_secret("github_token", token.to_string())
    }
}

fn check_known(key: &str) -> Result<(), String> {
    if SECRET_KEYS.contains(&key) {
        Ok(())
    } else {
        Err(format!("unknown secret key: {key}"))
    }
}

/// Parses a stored blob into the root object. A blob that isn't valid JSON
/// reads as empty, which is what a store holding something we didn't write
/// looks like. The alternative is a server that can neither read nor reset it.
fn parse_root(blob: Option<String>) -> Value {
    blob.and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_else(|| Value::Object(Map::new()))
}

/// Reads the entire secrets blob as a JSON object from `store`, returning an
/// empty object when nothing has been stored yet.
pub fn read_root_from(store: &Store) -> Result<Value, String> {
    store.read_raw().map(parse_root)
}

/// Persists the secrets blob to `store`, replacing that item's contents. Takes
/// the write guard so only a caller holding the lock can write. Invalidates
/// every blob's cached copy of the item, even when the write fails, since a
/// failed write may still have changed it.
pub fn write_root_to(_guard: &WriteGuard, store: &Store, root: &Value) -> Result<(), String> {
    let serialized = serde_json::to_string(root).map_err(|e| e.to_string())?;
    let written = store
        .backend
        .write_root(&serialized)
        .map_err(|e| format!("could not save secrets to {}: {e}", store.label));
    // After the write, not before: a read that starts in between would
    // otherwise cache the old blob under the new generation.
    *lock_generations()
        .entry(store.backend.item_id())
        .or_default() += 1;
    written
}

/// [`SecretBlob::update_root`] against `store`, for a caller that already holds
/// the write lock because it has more to do under it.
pub fn update_root_locked(
    guard: &WriteGuard,
    store: &Store,
    edit: impl FnOnce(&mut Value) -> Result<bool, String>,
) -> Result<(), String> {
    edit_root_locked(guard, store, edit).map(|_| ())
}

/// [`update_root_locked`], returning the blob as the store now holds it and
/// whether this call wrote it.
fn edit_root_locked(
    guard: &WriteGuard,
    store: &Store,
    edit: impl FnOnce(&mut Value) -> Result<bool, String>,
) -> Result<(Value, bool), String> {
    let mut root = read_root_from(store)?;
    if !root.is_object() {
        return Err("secrets store is not a JSON object".to_string());
    }
    let written = edit(&mut root)?;
    if written {
        write_root_to(guard, store, &root)?;
    }
    Ok((root, written))
}

/// [`SecretBlob::update_subtree`] against `store`, under a lock the caller holds.
pub fn update_subtree_locked(
    guard: &WriteGuard,
    store: &Store,
    key: &str,
    edit: impl FnOnce(&mut Value) -> Result<bool, String>,
) -> Result<(), String> {
    update_root_locked(guard, store, |root| edit_subtree(root, key, edit))
}

fn edit_subtree(
    root: &mut Value,
    key: &str,
    edit: impl FnOnce(&mut Value) -> Result<bool, String>,
) -> Result<bool, String> {
    let obj = root.as_object_mut().expect("checked by update_root");
    let mut subtree = obj
        .get(key)
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));
    if !edit(&mut subtree)? {
        return Ok(false);
    }
    obj.insert(key.to_string(), subtree);
    Ok(true)
}

/// Extracts a non-empty top-level secret from an already-read blob.
pub fn secret_from_root(root: &Value, key: &str) -> Option<String> {
    root.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// GitHub tokens are at most 255 printable ASCII characters.
fn validate_github_token(token: &str) -> Result<(), String> {
    if token.is_empty() || token.len() > 255 || !token.chars().all(|c| c.is_ascii_graphic()) {
        return Err("invalid github token".to_string());
    }
    Ok(())
}

/// How long [`SecretBlob::read_root`] serves a cached blob: long enough to
/// spare per-request 1Password reads, short enough that another process's
/// write shows up within a minute.
const READ_CACHE_TTL: Duration = Duration::from_secs(60);

/// How long a failed read is repeated rather than retried: long enough that
/// voice's per-sentence reads behind a locked 1Password don't each prompt,
/// short enough that unlocking it is noticed almost at once.
const FAILED_READ_TTL: Duration = Duration::from_secs(5);

/// How many times this process has written each store item, by
/// [`SecretBackend::item_id`]. A blob cached before the latest write to its
/// item is stale, whichever [`SecretBlob`] made the write.
static WRITE_GENERATIONS: Mutex<BTreeMap<String, u64>> = Mutex::new(BTreeMap::new());

fn lock_generations() -> MutexGuard<'static, BTreeMap<String, u64>> {
    WRITE_GENERATIONS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

fn write_generation(item: &str) -> u64 {
    lock_generations().get(item).copied().unwrap_or(0)
}

/// The last blob [`SecretBlob::read_root`] read, shared by a blob's clones.
/// Holds secret values, so it has no `Debug`.
struct ReadCache {
    ttl: Duration,
    failure_ttl: Duration,
    entry: Mutex<Option<CachedRoot>>,
    failure: Mutex<Option<FailedRead>>,
    /// Held while a reader fills the cache, so concurrent cold reads make one
    /// store read.
    fill: Mutex<()>,
    /// How many fills have finished, so a reader that waited on `fill` can
    /// tell whether one finished while it waited.
    fills: AtomicU64,
}

struct CachedRoot {
    /// The store item it was read from, so a switch of store misses.
    item: String,
    root: Value,
    read_at: Instant,
    generation: u64,
}

struct FailedRead {
    item: String,
    error: String,
    failed_at: Instant,
    generation: u64,
    /// The fill's number, counting from 1.
    fill: u64,
}

impl ReadCache {
    fn new(ttl: Duration, failure_ttl: Duration) -> Self {
        Self {
            ttl,
            failure_ttl,
            entry: Mutex::new(None),
            failure: Mutex::new(None),
            fill: Mutex::new(()),
            fills: AtomicU64::new(0),
        }
    }

    /// The cached answer for `item`, if any. A failure counts while it is
    /// recent, or, for a reader that queued on `fill` when
    /// `fills_before_waiting` fills had finished, when it came from a fill
    /// that finished while that reader waited.
    fn lookup(
        &self,
        item: &str,
        fills_before_waiting: Option<u64>,
    ) -> Option<Result<Value, String>> {
        if let Some(root) = self.get(item) {
            return Some(Ok(root));
        }
        let failure = self.failure.lock().unwrap_or_else(PoisonError::into_inner);
        failure
            .as_ref()
            .filter(|failed| {
                failed.item == item
                    && failed.generation == write_generation(item)
                    && (failed.failed_at.elapsed() < self.failure_ttl
                        || fills_before_waiting.is_some_and(|before| failed.fill > before))
            })
            .map(|failed| Err(failed.error.clone()))
    }

    /// The cached blob for `item`. An entry that has expired, been
    /// invalidated or belongs to another item is dropped, so its secrets
    /// don't stay in memory.
    fn get(&self, item: &str) -> Option<Value> {
        let mut entry = self.entry.lock().unwrap_or_else(PoisonError::into_inner);
        let fresh = entry.as_ref().is_some_and(|cached| {
            cached.item == item
                && cached.generation == write_generation(item)
                && cached.read_at.elapsed() < self.ttl
        });
        if !fresh {
            *entry = None;
        }
        entry.as_ref().map(|cached| cached.root.clone())
    }

    /// Records a fill's result: caches a blob, or remembers a failure.
    fn record(&self, item: String, read: &Result<Value, String>, generation: u64) {
        let fill = self.fills.fetch_add(1, Ordering::SeqCst) + 1;
        let mut failure = self.failure.lock().unwrap_or_else(PoisonError::into_inner);
        match read {
            Ok(root) => {
                *failure = None;
                drop(failure);
                self.put(item, root, generation);
            }
            Err(error) => {
                *failure = Some(FailedRead {
                    item,
                    error: error.clone(),
                    failed_at: Instant::now(),
                    generation,
                    fill,
                });
            }
        }
    }

    /// Caches `root`, read from `item` when its write generation was
    /// `generation`. A root read before a write that has since landed is
    /// dropped.
    fn put(&self, item: String, root: &Value, generation: u64) {
        if generation != write_generation(&item) {
            return;
        }
        *self.entry.lock().unwrap_or_else(PoisonError::into_inner) = Some(CachedRoot {
            item,
            root: root.clone(),
            read_at: Instant::now(),
            generation,
        });
    }
}

/// Serializes writers inside this process. Static rather than per
/// [`SecretBlob`] because every blob in a process shares one store item.
static WRITE_LOCK: Mutex<()> = Mutex::new(());

/// Proof that this caller holds the secrets write lock; dropping it releases
/// the lock.
pub struct WriteGuard {
    // Fields drop in order: the file lock is released before the mutex.
    _file: File,
    _local: MutexGuard<'static, ()>,
}

/// How long a writer waits for the lock. The slowest holder is a switch between
/// 1Password items, which makes several `op` calls of up to a minute each; past
/// that, the holder is stuck on an unanswered prompt and waiting longer only
/// hangs this request too.
const LOCK_WAIT: Duration = Duration::from_secs(180);
const LOCK_POLL: Duration = Duration::from_millis(50);

const LOCK_BUSY: &str =
    "another Yarvis process is still saving secrets; try again once it has finished";

/// Waits for an exclusive lock on `path`, which other processes take too. The
/// OS releases it when the file closes, so a process that crashes mid-write
/// doesn't leave the lock held.
fn lock_file(path: &Path, deadline: Instant) -> Result<File, String> {
    let mut options = OpenOptions::new();
    options.create(true).truncate(false).write(true);
    #[cfg(unix)]
    options.mode(0o600);
    let file = options
        .open(path)
        .map_err(|e| format!("could not open {}: {e}", path.display()))?;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(FileTryLockError::WouldBlock) => wait_until(deadline)?,
            Err(FileTryLockError::Error(e)) => {
                return Err(format!("could not lock {}: {e}", path.display()));
            }
        }
    }
}

fn wait_until(deadline: Instant) -> Result<(), String> {
    if Instant::now() >= deadline {
        return Err(LOCK_BUSY.to_string());
    }
    std::thread::sleep(LOCK_POLL);
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::secret_store::memory::MemoryBackend;
    use serde_json::json;

    pub(crate) fn memory(backend: Arc<MemoryBackend>) -> Store {
        Store {
            label: "the fake store",
            backend,
        }
    }

    pub(crate) fn blob_over(dir: &Path, backend: Arc<MemoryBackend>) -> SecretBlob {
        SecretBlob::with_store(
            memory(backend),
            SettingsStore::new(dir.join("settings.json")),
        )
    }

    fn with_cache_ttls(blob: SecretBlob, ttl: Duration, failure_ttl: Duration) -> SecretBlob {
        SecretBlob {
            cache: Arc::new(ReadCache::new(ttl, failure_ttl)),
            ..blob
        }
    }

    fn blob_on(dir: &Path, backend: Arc<dyn SecretBackend>) -> SecretBlob {
        SecretBlob::with_store(
            Store {
                label: "the test store",
                backend,
            },
            SettingsStore::new(dir.join("settings.json")),
        )
    }

    #[test]
    fn a_second_read_within_the_ttl_skips_the_store() {
        let dir = tempfile::tempdir().unwrap();
        let fake = MemoryBackend::holding(r#"{"github_token":"t"}"#);
        let blob = blob_over(dir.path(), fake.clone());
        assert_eq!(blob.read_root().unwrap()["github_token"], "t");
        assert_eq!(blob.clone().read_root().unwrap()["github_token"], "t");
        assert_eq!(fake.reads(), 1);
    }

    #[test]
    fn a_read_after_a_write_sees_it_without_another_store_read() {
        let dir = tempfile::tempdir().unwrap();
        let fake = MemoryBackend::holding(r#"{"github_token":"old"}"#);
        let blob = blob_over(dir.path(), fake.clone());
        blob.read_root().unwrap();
        blob.set_secret("github_token", "new".into()).unwrap();
        let reads_after_write = fake.reads();
        assert_eq!(blob.read_root().unwrap()["github_token"], "new");
        assert_eq!(fake.reads(), reads_after_write);
    }

    /// A write through any other handle on the same item, such as a second
    /// blob or a store migration, must not leave a stale copy behind.
    #[test]
    fn a_write_through_another_blob_invalidates_the_cache() {
        let dir = tempfile::tempdir().unwrap();
        let fake = MemoryBackend::holding(r#"{"github_token":"old"}"#);
        let reader = blob_over(dir.path(), fake.clone());
        let writer = blob_over(dir.path(), fake.clone());
        reader.read_root().unwrap();
        writer.set_secret("github_token", "new".into()).unwrap();
        assert_eq!(reader.read_root().unwrap()["github_token"], "new");
    }

    #[test]
    fn a_read_after_the_ttl_goes_back_to_the_store() {
        let dir = tempfile::tempdir().unwrap();
        let fake = MemoryBackend::holding(r#"{"github_token":"t"}"#);
        let blob = with_cache_ttls(
            blob_over(dir.path(), fake.clone()),
            Duration::ZERO,
            FAILED_READ_TTL,
        );
        blob.read_root().unwrap();
        blob.read_root().unwrap();
        assert_eq!(fake.reads(), 2);
    }

    /// Voice reads once per sentence, and each read of a locked 1Password
    /// would be another prompt.
    #[test]
    fn a_failed_read_is_repeated_briefly_unless_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        let fake = MemoryBackend::unreadable();
        let blob = blob_over(dir.path(), fake.clone());
        assert!(blob.read_root().is_err());
        fake.set_unreadable(false);
        assert!(blob.read_root().is_err());
        assert_eq!(fake.reads(), 1);
        blob.forget_failed_read();
        assert_eq!(blob.read_root().unwrap(), json!({}));
        assert_eq!(fake.reads(), 2);
    }

    #[test]
    fn a_failed_read_is_retried_once_its_ttl_passes() {
        let dir = tempfile::tempdir().unwrap();
        let fake = MemoryBackend::unreadable();
        let blob = with_cache_ttls(
            blob_over(dir.path(), fake.clone()),
            READ_CACHE_TTL,
            Duration::ZERO,
        );
        assert!(blob.read_root().is_err());
        fake.set_unreadable(false);
        assert_eq!(blob.read_root().unwrap(), json!({}));
        assert_eq!(fake.reads(), 2);
    }

    #[test]
    fn an_edit_that_writes_nothing_caches_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let fake = MemoryBackend::holding(r#"{"github_token":"t"}"#);
        let blob = blob_over(dir.path(), fake.clone());
        blob.update_root(|_| Ok(false)).unwrap();
        blob.read_root().unwrap();
        assert_eq!(fake.reads(), 2);
    }

    /// A failed write may still have changed the item, so it invalidates too.
    #[test]
    fn a_failed_write_invalidates_other_blobs_caches() {
        let dir = tempfile::tempdir().unwrap();
        let fake = MemoryBackend::read_only(r#"{"github_token":"t"}"#);
        let reader = blob_over(dir.path(), fake.clone());
        let writer = blob_over(dir.path(), fake.clone());
        reader.read_root().unwrap();
        assert!(writer.set_secret("github_token", "new".into()).is_err());
        let reads_after_write = fake.reads();
        reader.read_root().unwrap();
        assert_eq!(fake.reads(), reads_after_write + 1);
    }

    /// A second handle on one item, as each `Store::keychain()` is.
    struct NamedBackend {
        id: &'static str,
        inner: Arc<MemoryBackend>,
    }

    impl SecretBackend for NamedBackend {
        fn read_root(&self) -> Result<Option<String>, crate::secret_store::SecretError> {
            self.inner.read_root()
        }

        fn write_root(&self, blob: &str) -> Result<(), crate::secret_store::SecretError> {
            self.inner.write_root(blob)
        }

        fn item_id(&self) -> String {
            self.id.to_string()
        }
    }

    #[test]
    fn a_write_through_another_handle_on_the_item_invalidates_the_cache() {
        let dir = tempfile::tempdir().unwrap();
        let fake = MemoryBackend::holding(r#"{"github_token":"old"}"#);
        let handle = || {
            Arc::new(NamedBackend {
                id: "named:a_write_through_another_handle",
                inner: fake.clone(),
            })
        };
        let reader = blob_on(dir.path(), handle());
        let writer = blob_on(dir.path(), handle());
        reader.read_root().unwrap();
        writer.set_secret("github_token", "new".into()).unwrap();
        assert_eq!(reader.read_root().unwrap()["github_token"], "new");
    }

    /// Takes its snapshot of the store, then, on its first read only, waits
    /// for the test to release it.
    struct GatedBackend {
        inner: Arc<MemoryBackend>,
        armed: std::sync::atomic::AtomicBool,
        entered: Mutex<std::sync::mpsc::Sender<()>>,
        release: Mutex<std::sync::mpsc::Receiver<()>>,
    }

    impl SecretBackend for GatedBackend {
        fn read_root(&self) -> Result<Option<String>, crate::secret_store::SecretError> {
            let read = self.inner.read_root();
            if self.armed.swap(false, Ordering::SeqCst) {
                self.entered.lock().unwrap().send(()).unwrap();
                self.release.lock().unwrap().recv().unwrap();
            }
            read
        }

        fn write_root(&self, blob: &str) -> Result<(), crate::secret_store::SecretError> {
            self.inner.write_root(blob)
        }

        fn item_id(&self) -> String {
            self.inner.item_id()
        }
    }

    /// The race the write generation exists for: a read that saw the old blob
    /// and finishes after a write must not cache what it saw.
    #[test]
    fn a_read_overtaken_by_a_write_does_not_cache_the_old_blob() {
        let dir = tempfile::tempdir().unwrap();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let backend: Arc<dyn SecretBackend> = Arc::new(GatedBackend {
            inner: MemoryBackend::holding(r#"{"github_token":"old"}"#),
            armed: std::sync::atomic::AtomicBool::new(true),
            entered: Mutex::new(entered_tx),
            release: Mutex::new(release_rx),
        });
        let reader = blob_on(dir.path(), backend.clone());
        let writer = blob_on(dir.path(), backend);
        std::thread::scope(|scope| {
            let first = scope.spawn(|| reader.read_root());
            entered_rx.recv().unwrap();
            writer.set_secret("github_token", "new".into()).unwrap();
            release_tx.send(()).unwrap();
            assert_eq!(first.join().unwrap().unwrap()["github_token"], "old");
        });
        assert_eq!(reader.read_root().unwrap()["github_token"], "new");
    }

    /// A store slow enough that concurrent readers overlap, as `op` is.
    struct SlowBackend(Arc<MemoryBackend>);

    impl SecretBackend for SlowBackend {
        fn read_root(&self) -> Result<Option<String>, crate::secret_store::SecretError> {
            std::thread::sleep(Duration::from_millis(50));
            self.0.read_root()
        }

        fn write_root(&self, blob: &str) -> Result<(), crate::secret_store::SecretError> {
            self.0.write_root(blob)
        }

        fn item_id(&self) -> String {
            self.0.item_id()
        }
    }

    fn slow_blob_over(dir: &Path, fake: Arc<MemoryBackend>) -> SecretBlob {
        blob_on(dir, Arc::new(SlowBackend(fake)))
    }

    /// With the failure TTL at zero, only the shared fill keeps the waiters
    /// from each reading, and each prompting, again.
    #[test]
    fn waiters_behind_a_failed_fill_share_its_failure() {
        let dir = tempfile::tempdir().unwrap();
        let fake = MemoryBackend::unreadable();
        let blob = with_cache_ttls(
            slow_blob_over(dir.path(), fake.clone()),
            READ_CACHE_TTL,
            Duration::ZERO,
        );
        std::thread::scope(|scope| {
            for _ in 0..8 {
                let blob = &blob;
                scope.spawn(move || assert!(blob.read_root().is_err()));
            }
        });
        assert_eq!(fake.reads(), 1);
    }

    #[test]
    fn concurrent_cold_reads_share_one_store_read() {
        let dir = tempfile::tempdir().unwrap();
        let fake = MemoryBackend::holding(r#"{"github_token":"t"}"#);
        let blob = slow_blob_over(dir.path(), fake.clone());
        std::thread::scope(|scope| {
            for _ in 0..8 {
                let blob = &blob;
                scope.spawn(move || assert_eq!(blob.read_root().unwrap()["github_token"], "t"));
            }
        });
        assert_eq!(fake.reads(), 1);
    }

    #[tokio::test]
    async fn an_async_read_goes_through_the_cache() {
        let dir = tempfile::tempdir().unwrap();
        let fake = MemoryBackend::holding(r#"{"github_token":"old"}"#);
        let blob = blob_over(dir.path(), fake.clone());
        assert_eq!(blob.read_root_async().await.unwrap()["github_token"], "old");
        assert_eq!(blob.read_root().unwrap()["github_token"], "old");
        assert_eq!(fake.reads(), 1);
        blob.set_secret("github_token", "new".into()).unwrap();
        let reads_after_write = fake.reads();
        assert_eq!(blob.read_root_async().await.unwrap()["github_token"], "new");
        assert_eq!(fake.reads(), reads_after_write);
    }

    #[tokio::test]
    async fn a_failed_async_read_is_an_error_and_retried_after_its_ttl() {
        let dir = tempfile::tempdir().unwrap();
        let fake = MemoryBackend::unreadable();
        let blob = with_cache_ttls(
            blob_over(dir.path(), fake.clone()),
            READ_CACHE_TTL,
            Duration::ZERO,
        );
        let err = blob.read_root_async().await.unwrap_err();
        assert!(err.contains("the fake store"), "{err}");
        fake.set_unreadable(false);
        assert_eq!(blob.read_root_async().await.unwrap(), json!({}));
        assert_eq!(fake.reads(), 2);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_cold_async_reads_share_one_store_read() {
        let dir = tempfile::tempdir().unwrap();
        let fake = MemoryBackend::holding(r#"{"github_token":"t"}"#);
        let blob = slow_blob_over(dir.path(), fake.clone());
        let reads: Vec<_> = (0..8)
            .map(|_| {
                let blob = blob.clone();
                tokio::spawn(async move { blob.read_root_async().await })
            })
            .collect();
        for read in reads {
            assert_eq!(read.await.unwrap().unwrap()["github_token"], "t");
        }
        assert_eq!(fake.reads(), 1);
    }

    #[test]
    fn a_github_token_must_be_one_printable_word() {
        assert!(validate_github_token("gho_abc123").is_ok());
        assert!(validate_github_token("").is_err());
        assert!(validate_github_token("gho_abc\n123").is_err());
        assert!(validate_github_token("gho abc").is_err());
        assert!(validate_github_token(&"a".repeat(256)).is_err());
    }

    #[test]
    fn an_absent_or_unparseable_blob_reads_as_an_empty_object() {
        assert_eq!(parse_root(None), json!({}));
        assert_eq!(parse_root(Some("not json".to_string())), json!({}));
        assert_eq!(
            parse_root(Some(r#"{"github_token":"t"}"#.to_string())),
            json!({ "github_token": "t" })
        );
    }

    /// The invariant the fallible read exists for: a store that cannot be read
    /// must never let a write proceed, because every write is a
    /// read-modify-write of one shared blob and would save the caller's single
    /// key over everything else.
    #[test]
    fn a_failed_read_names_the_store_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let fake = MemoryBackend::unreadable();
        let blob = blob_over(dir.path(), fake.clone());
        let err = blob.read_root().unwrap_err();
        assert!(err.contains("the fake store"), "{err}");
        assert!(blob.set_secret("github_token", "t".into()).is_err());
        assert!(fake.writes().is_empty());
    }

    #[test]
    fn writing_one_key_preserves_every_other() {
        let dir = tempfile::tempdir().unwrap();
        let fake = MemoryBackend::holding(r#"{"mcpServers":{"a":{}},"github_token":"old"}"#);
        let blob = blob_over(dir.path(), fake);
        blob.set_secret("github_token", "new".into()).unwrap();
        assert_eq!(
            blob.read_root().unwrap(),
            json!({ "mcpServers": { "a": {} }, "github_token": "new" })
        );
    }

    #[test]
    fn an_unknown_key_is_refused_for_every_operation() {
        let dir = tempfile::tempdir().unwrap();
        let fake = MemoryBackend::empty();
        let blob = blob_over(dir.path(), fake.clone());
        assert!(blob.set_secret("mcpServers", "x".into()).is_err());
        assert!(blob.delete_secret("mcpServers").is_err());
        assert!(blob.get_secret_status("mcpServers").is_err());
        assert!(fake.writes().is_empty());
    }

    #[test]
    fn status_reports_presence_and_delete_removes() {
        let dir = tempfile::tempdir().unwrap();
        let blob = blob_over(
            dir.path(),
            MemoryBackend::holding(r#"{"github_token":"t","gemini_api_key":""}"#),
        );
        assert!(blob.get_secret_status("github_token").unwrap());
        assert!(!blob.get_secret_status("gemini_api_key").unwrap());
        let listed = blob.list_secret_status().unwrap();
        assert_eq!(listed.len(), SECRET_KEYS.len());
        blob.delete_secret("github_token").unwrap();
        assert!(!blob.get_secret_status("github_token").unwrap());
    }

    /// The race the write lock exists for: writers that each read the blob,
    /// add their own key and write it back must not drop each other's keys.
    #[test]
    fn concurrent_writers_keep_every_change() {
        let dir = tempfile::tempdir().unwrap();
        let blob = blob_over(dir.path(), MemoryBackend::empty());
        std::thread::scope(|scope| {
            for i in 0..16 {
                let blob = &blob;
                scope.spawn(move || {
                    blob.update_root(|root| {
                        // Widens the window between this writer's read and its write.
                        std::thread::sleep(Duration::from_millis(2));
                        root.as_object_mut()
                            .unwrap()
                            .insert(format!("key{i}"), json!(i));
                        Ok(true)
                    })
                    .unwrap();
                });
            }
        });
        assert_eq!(blob.read_root().unwrap().as_object().unwrap().len(), 16);
    }

    #[test]
    fn an_edit_that_changes_nothing_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let fake = MemoryBackend::holding(r#"{"github_token":"t"}"#);
        blob_over(dir.path(), fake.clone())
            .update_root(|_| Ok(false))
            .unwrap();
        assert!(fake.writes().is_empty());
    }

    /// Another process holding the lock file keeps this one out until it
    /// closes, and a writer gives up rather than waiting forever.
    #[test]
    fn the_lock_file_shuts_out_a_second_holder_until_released() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secrets.lock");
        let soon = || Instant::now() + Duration::from_millis(100);
        let held = lock_file(&path, soon()).unwrap();
        assert_eq!(lock_file(&path, soon()).unwrap_err(), LOCK_BUSY);
        drop(held);
        assert!(lock_file(&path, soon()).is_ok());
    }

    #[test]
    fn a_subtree_edit_keeps_sibling_keys() {
        let dir = tempfile::tempdir().unwrap();
        let blob = blob_over(
            dir.path(),
            MemoryBackend::holding(r#"{"github_token":"t","mcpServers":{"a":{}}}"#),
        );
        blob.update_subtree("mcpServers", |servers| {
            servers
                .as_object_mut()
                .unwrap()
                .insert("b".into(), json!({}));
            Ok(true)
        })
        .unwrap();
        assert_eq!(
            blob.read_root().unwrap(),
            json!({ "github_token": "t", "mcpServers": { "a": {}, "b": {} } })
        );
    }

    /// What keeps a desktop app beside the server from writing at the same
    /// time: the blob's lock takes `secrets.lock` beside `settings.json`.
    #[test]
    fn the_write_lock_holds_the_shared_lock_file() {
        let dir = tempfile::tempdir().unwrap();
        let blob = blob_over(dir.path(), MemoryBackend::empty());
        let path = blob.settings().secrets_lock_path();
        let soon = || Instant::now() + Duration::from_millis(100);
        let guard = blob.lock_for_write().unwrap();
        assert_eq!(lock_file(&path, soon()).unwrap_err(), LOCK_BUSY);
        drop(guard);
        assert!(lock_file(&path, soon()).is_ok());
    }

    #[test]
    fn a_subtree_edit_that_changes_nothing_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let fake = MemoryBackend::holding(r#"{"github_token":"t"}"#);
        blob_over(dir.path(), fake.clone())
            .update_subtree("mcpServers", |_| Ok(false))
            .unwrap();
        assert!(fake.writes().is_empty());
    }

    #[test]
    fn a_subtree_that_is_not_an_object_reads_as_empty() {
        let mut root = json!({ "mcpServers": "garbage" });
        edit_subtree(&mut root, "mcpServers", |servers| {
            assert_eq!(servers, &json!({}));
            Ok(true)
        })
        .unwrap();
        assert_eq!(root, json!({ "mcpServers": {} }));
    }

    /// A locked vault must read as an error, never as an empty blob a write
    /// would then replace.
    #[test]
    fn the_vault_backend_reads_through_the_vault_and_fails_while_locked() {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::new(dir.path());
        let created = Vault::init(dir.path(), false, "a vault passphrase").unwrap();
        let blob = SecretBlob::from_config(
            Some(SecretBackendKind::Vault),
            SettingsStore::new(dir.path().join("settings.json")),
            &vault,
        );
        assert_eq!(blob.active().unwrap().label, "the server's vault");
        let err = blob.read_root().unwrap_err();
        assert!(err.contains("locked"), "{err}");
        assert!(
            blob.set_secret("anthropic_api_key", "sk-test".into())
                .is_err()
        );

        vault.unlock_with_recovery(&created.recovery_key).unwrap();
        blob.set_secret("anthropic_api_key", "sk-test".into())
            .unwrap();
        assert_eq!(blob.read_root().unwrap()["anthropic_api_key"], "sk-test");
        vault.lock();
        assert!(blob.read_root().is_err());
    }

    /// With no backend in `server.toml`, the desktop app's choice in
    /// `settings.json` decides, so an existing 1Password install stays on it.
    #[test]
    fn an_unset_backend_follows_settings() {
        let dir = tempfile::tempdir().unwrap();
        let settings = SettingsStore::new(dir.path().join("settings.json"));
        let blob = SecretBlob::from_config(None, settings.clone(), &Vault::new(dir.path()));
        assert_eq!(blob.active().unwrap().label, "the macOS Keychain");
        std::fs::write(
            settings.path(),
            json!({ "secretBackend": "onepassword", "onePasswordVault": "Private", "onePasswordItem": "Yarvis" })
                .to_string(),
        )
        .unwrap();
        assert_eq!(blob.active().unwrap().label, "1Password");
        std::fs::write(
            settings.path(),
            json!({ "secretBackend": "onepassword" }).to_string(),
        )
        .unwrap();
        let err = blob.active().err().unwrap();
        assert!(err.contains("needs a vault and an item"), "{err}");
    }

    /// A server told to use 1Password must not quietly use the Keychain while
    /// the item is unset.
    #[test]
    fn onepassword_without_an_item_is_an_error_not_the_keychain() {
        let dir = tempfile::tempdir().unwrap();
        let blob = SecretBlob::from_config(
            Some(SecretBackendKind::OnePassword),
            SettingsStore::new(dir.path().join("settings.json")),
            &Vault::new(dir.path()),
        );
        let err = blob.read_root().unwrap_err();
        assert!(err.contains("needs a vault and an item"), "{err}");
    }
}
