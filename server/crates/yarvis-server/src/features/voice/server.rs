//! Starts and stops the local mlx-audio speech server, and downloads the
//! models it serves, so voice works without a terminal kept open beside the
//! app.
//!
//! The server runs through `uvx` from pinned package specs rather than the
//! repo's `pyproject.toml`, because a packaged app has no repo checkout to run
//! `uv sync` in. Their versions come from `uv.lock`. It is started by
//! `assets/voice/speech_server.py`, embedded for the same reason, which refuses
//! requests from other sites' web pages.
//!
//! Only the instance that started a server stops it. Any other mlx-audio
//! server on the port shows up as `external`: one another Yarvis instance
//! started (named in `owner`), or one the user runs by hand or with launchd.
//! It is used, but a second one is not started on the same port. Anything else
//! answering on the port is `occupied` and not used at all. Who started which
//! server is kept on disk beside settings.json, keyed by instance, with the
//! process's start time, so the next server process of the same instance
//! adopts a server a crash left running instead of stranding it, and a reused
//! pid is never adopted.
//!
//! `autostart.rs` starts it with Yarvis and restarts it after a crash, for a
//! user who turned that on.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::sync::Notify;
use yarvis_llm::catalog::ProviderModelInput;
use yarvis_llm::error::LineRedactor;
use yarvis_llm::registry::{CUSTOM_PROVIDER_PREFIX, CustomProviderApiKind};

use super::autostart::{AutoStart, Crash, Generation, RestartTiming};
use super::processes::{
    ChildEvent, ChildSink, ExitInfo, SpawnFn, SpawnRequest, kill_group, spawn_child,
    spawn_error_message, speech_child_env,
};
use super::speech::assert_model_id;
use super::turn_detector::{settings_dir, split_lines, write_script};
use crate::features::custom_providers::{
    CustomProviderInput, create_custom_provider, list_custom_providers,
};
use crate::settings::{SectionError, SectionUpdate, SettingsStore};

/// Exact versions, so a new release of these isn't installed untested. `uvx`
/// still picks the versions of what they depend on. They match `uv.lock`, which
/// `scripts/speechPackages.test.ts` checks. After changing mlx-audio's, check that
/// a running server still answers 403 to a request with another site's Origin:
/// `speech_server.py` relies on how mlx-audio builds its app.
const SERVER_PACKAGES: [&str; 2] = ["mlx-audio[server]==0.6.9", "misaki[en]==0.9.4"];
const DOWNLOAD_PACKAGE: &str = "huggingface_hub==1.27.0";

/// The script that starts mlx-audio, shipped inside the binary.
const SPEECH_SERVER_SCRIPT: &str = include_str!("../../../assets/voice/speech_server.py");

pub const DEFAULT_SPEECH_SERVER_PORT: u16 = 8000;

/// Lines of the server's output kept for the status view.
const LOG_TAIL_LINES: usize = 200;

/// How long one readiness probe waits; the server answers instantly once it
/// is up.
const PROBE_TIMEOUT: Duration = Duration::from_millis(1500);

/// How long a port's listener is remembered, so a status poll doesn't run
/// lsof each time.
const LISTENER_CACHE: Duration = Duration::from_secs(10);

/// How long Stop waits for the port to go quiet before reporting.
const STOP_WAIT: Duration = Duration::from_secs(5);

/// How long a record update waits for another instance's, and when a lock
/// counts as left by a crash.
const RECORD_LOCK_WAIT: Duration = Duration::from_secs(1);
const RECORD_LOCK_STALE: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LocalModelKind {
    Stt,
    Tts,
}

impl LocalModelKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Stt => "stt",
            Self::Tts => "tts",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct LocalSpeechModel {
    pub id: &'static str,
    pub kind: LocalModelKind,
    /// Speaks in the voice of a reference clip.
    pub cloning: bool,
    pub note: &'static str,
}

/// Models verified on Apple Silicon through mlx-audio (see
/// docs/voice-server.md).
pub const LOCAL_SPEECH_MODELS: [LocalSpeechModel; 4] = [
    LocalSpeechModel {
        id: "mlx-community/Soprano-1.1-80M-bf16",
        kind: LocalModelKind::Tts,
        cloning: false,
        note: "Small, needs no extra setup. Start here.",
    },
    LocalSpeechModel {
        id: "mlx-community/Kokoro-82M-bf16",
        kind: LocalModelKind::Tts,
        cloning: false,
        note: "Nicer voice. Set Voice to af_heart. Needs the espeak-ng fix in the docs.",
    },
    LocalSpeechModel {
        id: "mlx-community/MOSS-TTS-Nano-100M",
        kind: LocalModelKind::Tts,
        cloning: true,
        note: "Clones a voice from a 5–10 second clip.",
    },
    LocalSpeechModel {
        id: "mlx-community/whisper-large-v3-turbo-asr-fp16",
        kind: LocalModelKind::Stt,
        cloning: false,
        note: "Speech to text.",
    },
];

const SETTINGS_KEY: &str = "speechServer";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SpeechServerSettings {
    pub port: u16,
    /// Start the server with Yarvis and restart it after a crash.
    pub auto_start: bool,
}

fn settings_from(stored: &Map<String, Value>) -> SpeechServerSettings {
    let port = stored
        .get("port")
        .and_then(Value::as_u64)
        .and_then(|p| u16::try_from(p).ok())
        .unwrap_or(DEFAULT_SPEECH_SERVER_PORT);
    let auto_start = stored
        .get("autoStart")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    SpeechServerSettings { port, auto_start }
}

pub async fn get_speech_server_settings(
    settings: &SettingsStore,
) -> Result<SpeechServerSettings, SectionError> {
    let stored = settings
        .read_section_async::<Map<String, Value>>(SETTINGS_KEY)
        .await?
        .unwrap_or_default();
    Ok(settings_from(&stored))
}

/// Saves the given fields, keeping any other key a newer build stored beside
/// them.
pub async fn save_speech_server_settings(
    settings: &SettingsStore,
    port: Option<u16>,
    auto_start: Option<bool>,
) -> Result<SpeechServerSettings, SectionError> {
    settings
        .with_section_async::<Map<String, Value>, _, _>(SETTINGS_KEY, move |current| {
            let mut next = current.unwrap_or_default();
            if let Some(port) = port {
                next.insert("port".into(), port.into());
            }
            if let Some(auto_start) = auto_start {
                next.insert("autoStart".into(), auto_start.into());
            }
            let saved = settings_from(&next);
            (SectionUpdate::Save(next), saved)
        })
        .await
}

/// `occupied` is a port something other than mlx-audio answers on: it is
/// neither used nor offered as a speech provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SpeechServerState {
    Stopped,
    Starting,
    Running,
    External,
    Occupied,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeechServerStatus {
    pub state: SpeechServerState,
    /// The Yarvis instance that started an `external` server, or `None` when
    /// Yarvis didn't.
    pub owner: Option<String>,
    pub port: u16,
    pub base_url: String,
    /// Output from the server this instance started, newest last.
    pub log: Vec<String>,
    pub error: Option<String>,
    pub auto_start: bool,
    /// Why a server set to start automatically isn't running.
    pub notice: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DownloadState {
    Absent,
    Downloading,
    Downloaded,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ModelState {
    pub state: DownloadState,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct LocalModelStatus {
    #[serde(flatten)]
    pub model: LocalSpeechModel,
    #[serde(flatten)]
    pub status: ModelState,
}

pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// What the manager needs from the outside world, swapped out by tests.
pub struct SpeechServerDeps {
    pub spawn: SpawnFn,
    /// True when something answers the OpenAI model list on the port.
    pub probe: Arc<dyn Fn(u16) -> BoxFuture<bool> + Send + Sync>,
    /// Hugging Face hub cache folder that downloads land in.
    pub hub_cache_dir: Arc<dyn Fn() -> PathBuf + Send + Sync>,
    /// When `pid` started, as `ps` reports it, or `None` when no such process
    /// runs. Compared with the time recorded at spawn, so a reused pid isn't
    /// adopted.
    pub process_start_time: Arc<dyn Fn(u32) -> BoxFuture<io::Result<Option<String>>> + Send + Sync>,
    /// Command line of the process listening on the port, or `None` when none
    /// is found.
    pub listener_command: Arc<dyn Fn(u16) -> BoxFuture<Option<String>> + Send + Sync>,
    /// Stops a server's process group.
    pub kill: Arc<dyn Fn(u32) + Send + Sync>,
    /// This app instance's name, which keys the record of the server it
    /// started.
    pub instance: String,
    /// Where every instance records the server it started.
    pub record_file: PathBuf,
    pub timing: RestartTiming,
}

pub fn record_file(settings: &SettingsStore) -> PathBuf {
    settings_dir(settings).join("speech-server.json")
}

fn probe_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(PROBE_TIMEOUT)
            .build()
            .expect("a plain HTTP client builds")
    })
}

pub fn default_deps(settings: &SettingsStore, instance: &str) -> SpeechServerDeps {
    SpeechServerDeps {
        spawn: Arc::new(spawn_child),
        probe: Arc::new(|port| {
            Box::pin(async move {
                let url = format!("http://127.0.0.1:{port}/v1/models");
                match probe_client().get(url).send().await {
                    Ok(response) => {
                        let ok = response.status().is_success();
                        let _ = response.bytes().await;
                        ok
                    }
                    Err(_) => false,
                }
            })
        }),
        hub_cache_dir: Arc::new(hub_cache_dir),
        process_start_time: Arc::new(|pid| {
            Box::pin(async move {
                let pid = i32::try_from(pid).map_err(io::Error::other)?;
                yarvis_agent_cli::process::process_start_time(pid).await
            })
        }),
        listener_command: Arc::new(|port| {
            Box::pin(async move {
                let pids = command_output(
                    "lsof",
                    &["-nP", &format!("-iTCP:{port}"), "-sTCP:LISTEN", "-t"],
                )
                .await?;
                let pid = pids.lines().next()?.to_string();
                command_output("/bin/ps", &["-o", "command=", "-p", &pid]).await
            })
        }),
        kill: Arc::new(kill_group),
        instance: instance.to_string(),
        record_file: record_file(settings),
        timing: RestartTiming::default(),
    }
}

fn hub_cache_dir() -> PathBuf {
    if let Ok(cache) = std::env::var("HF_HUB_CACHE") {
        return PathBuf::from(cache);
    }
    let home = std::env::var("HF_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            let cache = std::env::var("XDG_CACHE_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|_| {
                    std::env::var("HOME")
                        .map(PathBuf::from)
                        .unwrap_or_default()
                        .join(".cache")
                });
            cache.join("huggingface")
        });
    home.join("hub")
}

/// A command's trimmed stdout, or `None` when it fails or prints nothing.
async fn command_output(program: &str, args: &[&str]) -> Option<String> {
    let output = tokio::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .ok()?;
    let out = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (output.status.success() && !out.is_empty()).then_some(out)
}

/// True when a listener's command line is mlx-audio's server, run directly or
/// through `speech_server.py`. That is in a `voice` folder both in the repo and
/// where it is written out, under a name with a hash in it.
fn is_mlx_audio(command: Option<&str>) -> bool {
    command.is_some_and(|c| c.contains("mlx_audio.server") || c.contains("/voice/speech_server."))
}

/// The `uvx` arguments that run `script` where mlx-audio is installed.
fn server_args(script: &Path, port: u16) -> Vec<String> {
    let mut args = vec!["--python".to_string(), "3.12".into()];
    for (i, spec) in SERVER_PACKAGES.iter().enumerate() {
        args.push(if i == 0 { "--from" } else { "--with" }.into());
        args.push((*spec).into());
    }
    args.extend([
        "python".into(),
        script.to_string_lossy().into_owned(),
        // Loopback only: the server has no authentication.
        "--host".into(),
        "127.0.0.1".into(),
        "--port".into(),
        port.to_string(),
        // Narrows mlx-audio's CORS headers, which name every origin by default.
        // speech_server.py is what refuses requests.
        "--allowed-origins".into(),
        format!("http://127.0.0.1:{port}"),
    ]);
    args
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerRecord {
    pub pid: u32,
    pub port: u16,
    /// The process's start time as `ps -o lstart=` prints it, compared as an
    /// opaque string so a pid reused by another process isn't mistaken for
    /// it. `None` when `ps` couldn't be asked at spawn.
    pub started_at: Option<String>,
}

pub(super) type ServerRecords = BTreeMap<String, ServerRecord>;

/// Rows that don't have the record's shape are dropped, so one bad entry
/// doesn't hide the rest.
pub(super) fn read_records(file: &Path) -> ServerRecords {
    let Ok(text) = std::fs::read_to_string(file) else {
        return ServerRecords::new();
    };
    let Ok(Value::Object(rows)) = serde_json::from_str::<Value>(&text) else {
        return ServerRecords::new();
    };
    rows.into_iter()
        .filter(|(_, row)| row.get("startedAt").is_some())
        .filter_map(|(instance, row)| {
            serde_json::from_value::<ServerRecord>(row)
                .ok()
                .map(|r| (instance, r))
        })
        .collect()
}

/// Written to a temp file and renamed, like settings.json beside it, so
/// another instance never reads half a file and writes back an empty list.
fn write_records(file: &Path, records: &ServerRecords) -> io::Result<()> {
    if records.is_empty() {
        return match std::fs::remove_file(file) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    if let Some(dir) = file.parent() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
    }
    let temp = PathBuf::from(format!("{}.{}.tmp", file.display(), std::process::id()));
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temp)?;
    out.write_all(serde_json::to_string(records)?.as_bytes())?;
    drop(out);
    std::fs::rename(&temp, file)
}

/// Runs `update` holding a lock file beside the record, so two instances
/// updating at once can't each read the old list and drop the other's entry.
///
/// Two instances that both find the same lock stale within a few
/// milliseconds can both take it over; that needs a crash first, and costs
/// one entry at most. A holder's own lock can't go stale under it: the update
/// takes milliseconds.
fn with_record_lock(file: &Path, update: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    let lock = PathBuf::from(format!("{}.lock", file.display()));
    if let Some(dir) = lock.parent() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
    }
    let deadline = Instant::now() + RECORD_LOCK_WAIT;
    loop {
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&lock)
        {
            Ok(_) => break,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
        // symlink_metadata, not metadata: a lock path that is a dangling link
        // must still age out rather than look forever like a lock released a
        // moment ago.
        let age = std::fs::symlink_metadata(&lock)
            .and_then(|m| m.modified())
            .ok()
            .map(|modified| {
                SystemTime::now()
                    .duration_since(modified)
                    .unwrap_or_default()
            });
        if age.is_some_and(|age| age > RECORD_LOCK_STALE) {
            let _ = std::fs::remove_file(&lock);
            continue;
        }
        if Instant::now() > deadline {
            return Err(io::Error::other(
                "another instance is updating the speech server record",
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let result = update();
    let _ = std::fs::remove_file(&lock);
    result
}

/// Sets or clears one instance's record. Blocking, and short: the lock wait
/// is bounded by [`RECORD_LOCK_WAIT`].
fn set_record(file: &Path, instance: &str, record: Option<ServerRecord>) {
    let result = with_record_lock(file, || {
        let mut records = read_records(file);
        records.remove(instance);
        if let Some(record) = record {
            records.insert(instance.to_string(), record);
        }
        write_records(file, &records)
    });
    if let Err(e) = result {
        tracing::warn!("[voice] could not update the speech server record: {e}");
    }
}

/// A clean exit, or SIGTERM. `uvx` reports the signal that ended the server
/// it runs as exit code 128 plus the signal.
fn ended_on_purpose(info: &ExitInfo) -> bool {
    info.signal == Some(libc::SIGTERM)
        || matches!(info.code, Some(code) if code == 0 || code == 128 + libc::SIGTERM)
}

/// A downloadable model is a plain Hub `namespace/name`: no Ollama tag,
/// nothing else.
pub fn assert_hub_model_id(model: &str) -> Result<&str, String> {
    assert_model_id(model).map_err(|e| e.to_string())?;
    let shaped = model.split_once('/').is_some_and(|(namespace, name)| {
        !namespace.is_empty()
            && !name.is_empty()
            && !namespace.contains(':')
            && !name.contains([':', '/'])
    });
    if !shaped {
        return Err(format!("not a Hugging Face model id: {model}"));
    }
    Ok(model)
}

pub(super) struct OwnedChild {
    id: u64,
    pid: Option<u32>,
    started: Instant,
}

/// A model download's progress bar ends its updates with \r and may not print a
/// \n for minutes.
const LINE_ENDS: [char; 2] = ['\n', '\r'];

#[derive(Default)]
pub(super) struct Inner {
    pub(super) child: Option<OwnedChild>,
    pub(super) next_id: u64,
    log: Vec<String>,
    redactor: LineRedactor,
    pub(super) error: Option<String>,
    port: u16,
    pub(super) auto: AutoStart,
    /// A child Stop dropped before the spawn answered with its pid, for the
    /// launch to kill.
    stopped_unspawned: Option<u64>,
    /// A server an earlier process of this instance started, once this one
    /// has adopted it.
    pub(super) adopted_pid: Option<u32>,
    listener_cache: Option<(u16, Option<String>, Instant)>,
    downloads: HashMap<String, ModelState>,
}

impl Inner {
    fn child_is(&self, id: u64) -> bool {
        self.child.as_ref().is_some_and(|c| c.id == id)
    }

    fn append(&mut self, id: u64, lines: Vec<String>) {
        // A stopped server can still print after the next one started.
        // `next_id` is the id of the last one started.
        if self.next_id != id {
            return;
        }
        let shown = lines.iter().filter(|l| !l.is_empty());
        self.log.extend(shown.map(|l| self.redactor.redact(l)));
        let extra = self.log.len().saturating_sub(LOG_TAIL_LINES);
        self.log.drain(..extra);
    }
}

pub struct LocalSpeechServer {
    pub(super) settings: SettingsStore,
    pub(super) deps: Arc<SpeechServerDeps>,
    inner: Arc<Mutex<Inner>>,
    /// Tells the supervisor in `autostart.rs` that `Inner::auto` changed.
    pub(super) wake: Arc<Notify>,
    /// Held for the whole of a start, so two overlapping requests spawn one
    /// server.
    starting: tokio::sync::Mutex<()>,
}

fn lock(inner: &Mutex<Inner>) -> std::sync::MutexGuard<'_, Inner> {
    inner.lock().unwrap_or_else(|e| e.into_inner())
}

impl LocalSpeechServer {
    pub fn new(settings: SettingsStore, deps: SpeechServerDeps) -> Self {
        Self {
            settings,
            deps: Arc::new(deps),
            inner: Arc::new(Mutex::new(Inner {
                port: DEFAULT_SPEECH_SERVER_PORT,
                ..Inner::default()
            })),
            wake: Arc::new(Notify::new()),
            starting: tokio::sync::Mutex::new(()),
        }
    }

    pub(super) fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        lock(&self.inner)
    }

    async fn set_record(&self, record: Option<ServerRecord>) {
        set_record_for(&self.deps, &self.deps.instance, record).await;
    }

    /// Whether a record still names the process it was written for. It also
    /// tidies: a record is dropped once its process is gone or its pid
    /// belongs to a newer process, whichever instance wrote it. A record that
    /// can't be checked, because `ps` failed now or at spawn, is kept but not
    /// trusted.
    async fn is_recorded_process(&self, instance: &str, record: &ServerRecord) -> bool {
        let started = match (self.deps.process_start_time)(record.pid).await {
            Ok(started) => started,
            Err(e) => {
                tracing::warn!("[voice] could not check speech server {}: {e}", record.pid);
                return false;
            }
        };
        match (&started, &record.started_at) {
            (Some(_), None) => false,
            (Some(now), Some(then)) if now == then => true,
            _ => {
                set_record_for(&self.deps, instance, None).await;
                false
            }
        }
    }

    /// A server an earlier process of this instance started that is still
    /// running.
    pub(super) async fn adopted(&self) -> Option<ServerRecord> {
        if self.lock().child.is_some() {
            return None;
        }
        let record = read_records(&self.deps.record_file).remove(&self.deps.instance);
        let adopted = match record {
            Some(record) if self.is_recorded_process(&self.deps.instance, &record).await => {
                Some(record)
            }
            _ => None,
        };
        self.lock().adopted_pid = adopted.as_ref().map(|r| r.pid);
        adopted
    }

    /// The other instance whose live server listens on the port, if there is
    /// one.
    pub(super) async fn owner_of(&self, port: u16) -> Option<String> {
        for (instance, record) in read_records(&self.deps.record_file) {
            if instance == self.deps.instance || record.port != port {
                continue;
            }
            if self.is_recorded_process(&instance, &record).await {
                return Some(instance);
            }
        }
        None
    }

    /// The listener's command line, remembered briefly; it doesn't change
    /// between polls.
    async fn listener_command(&self, port: u16) -> Option<String> {
        if let Some((cached_port, command, at)) = &self.lock().listener_cache
            && *cached_port == port
            && at.elapsed() < LISTENER_CACHE
        {
            return command.clone();
        }
        let command = (self.deps.listener_command)(port).await;
        self.lock().listener_cache = Some((port, command.clone(), Instant::now()));
        command
    }

    pub async fn status(&self) -> Result<SpeechServerStatus, SectionError> {
        let settings = get_speech_server_settings(&self.settings).await?;
        let adopted = self.adopted().await;
        let (owned, child_port) = {
            let inner = self.lock();
            (
                inner.child.is_some(),
                inner.child.as_ref().map(|_| inner.port),
            )
        };
        let port = match (child_port, &adopted) {
            (Some(port), _) => port,
            (None, Some(record)) => record.port,
            (None, None) => settings.port,
        };
        let owned = owned || adopted.is_some();
        let answering = (self.deps.probe)(port).await;
        let mut owner = None;
        let state = if owned {
            if answering {
                SpeechServerState::Running
            } else {
                SpeechServerState::Starting
            }
        } else if answering {
            owner = self.owner_of(port).await;
            // Anything can answer a model list on a common port like 8000, so
            // an unclaimed listener must be mlx-audio itself before it is used.
            if owner.is_some() || is_mlx_audio(self.listener_command(port).await.as_deref()) {
                SpeechServerState::External
            } else {
                SpeechServerState::Occupied
            }
        } else if self.lock().auto.is_starting() {
            SpeechServerState::Starting
        } else if self.lock().error.is_some() {
            SpeechServerState::Failed
        } else {
            SpeechServerState::Stopped
        };
        let inner = self.lock();
        let not_running = matches!(
            state,
            SpeechServerState::Stopped | SpeechServerState::Failed
        );
        let notice = if settings.auto_start && not_running {
            inner.auto.notice()
        } else {
            None
        };
        Ok(SpeechServerStatus {
            state,
            owner,
            port,
            base_url: format!("http://127.0.0.1:{port}/v1"),
            log: inner.log.clone(),
            error: inner.error.clone(),
            auto_start: settings.auto_start,
            notice,
        })
    }

    /// Starts the server because the user asked, which also undoes a Stop.
    pub async fn start(&self) -> Result<SpeechServerStatus, SectionError> {
        self.lock().auto.user_started();
        self.wake.notify_one();
        self.launch(None).await?;
        self.status().await
    }

    /// Spawns the server unless this instance has one or something already
    /// answers on the port. A Stop pressed meanwhile wins. `asked` is set for
    /// a start the user didn't press, which is dropped when Start, Stop or
    /// turning the setting off came after it.
    pub(super) async fn launch(&self, asked: Option<Generation>) -> Result<(), SectionError> {
        let _starting = self.starting.lock().await;
        if self.lock().child.is_some() || self.adopted().await.is_some() {
            return Ok(());
        }
        let port = get_speech_server_settings(&self.settings).await?.port;
        // Something already serves the port: another instance's server, or
        // one the user runs themselves. Starting a second would only fail to
        // bind.
        if (self.deps.probe)(port).await {
            return Ok(());
        }

        // Marked as ours before the spawn, so a uvx that fails fast can't
        // exit before its events are recognised.
        let id = {
            let mut inner = self.lock();
            let outdated = asked.is_some_and(|asked| asked != inner.auto.generation());
            if inner.auto.stopped_by_user || outdated {
                return Ok(());
            }
            inner.port = port;
            inner.log.clear();
            inner.redactor = LineRedactor::default();
            inner.error = None;
            inner.auto.launched();
            inner.next_id += 1;
            let id = inner.next_id;
            inner.child = Some(OwnedChild {
                id,
                pid: None,
                started: Instant::now(),
            });
            id
        };
        let cwd = settings_dir(&self.settings);
        let spawned = write_script(&cwd, "speech_server", SPEECH_SERVER_SCRIPT)
            // Not the original kind: NotFound would be reported as uv missing.
            .map_err(|e| io::Error::other(format!("write the speech server script: {e}")))
            .and_then(|script| {
                let request = SpawnRequest {
                    program: "uvx".into(),
                    args: server_args(&script, port),
                    env: speech_child_env(),
                    cwd,
                    keep_stdin: false,
                };
                (self.deps.spawn)(request, self.server_sink(id))
            });
        match spawned {
            Ok(Some(pid)) => {
                let stopped = {
                    let mut inner = self.lock();
                    if let Some(child) = inner.child.as_mut().filter(|c| c.id == id) {
                        child.pid = Some(pid);
                    }
                    inner.stopped_unspawned.take_if(|c| *c == id).is_some()
                };
                if stopped {
                    (self.deps.kill)(pid);
                }
                self.record(id, pid, port).await;
            }
            Ok(None) => {}
            Err(e) => {
                let mut inner = self.lock();
                inner.error = Some(spawn_error_message(
                    e.kind() == io::ErrorKind::NotFound,
                    &format!("spawn uvx: {e}"),
                ));
                if inner.child_is(id) {
                    inner.child = None;
                }
            }
        }
        Ok(())
    }

    async fn record(&self, id: u64, pid: u32, port: u16) {
        let started_at = match (self.deps.process_start_time)(pid).await {
            Ok(started) => started,
            Err(e) => {
                tracing::warn!("[voice] could not read the speech server's start time: {e}");
                None
            }
        };
        // It may already have exited, and its exit handler cleared the record.
        if self.lock().child_is(id) {
            self.set_record(Some(ServerRecord {
                pid,
                port,
                started_at,
            }))
            .await;
        }
    }

    fn server_sink(&self, id: u64) -> ChildSink {
        let inner = Arc::downgrade(&self.inner);
        let deps = self.deps.clone();
        let wake = self.wake.clone();
        let partial_out = Mutex::new(String::new());
        let partial_err = Mutex::new(String::new());
        Arc::new(move |event| {
            let Some(inner) = inner.upgrade() else { return };
            match event {
                ChildEvent::Stdout(chunk) => {
                    let lines = split_lines(&partial_out, &chunk, &LINE_ENDS);
                    lock(&inner).append(id, lines);
                }
                ChildEvent::Stderr(chunk) => {
                    let lines = split_lines(&partial_err, &chunk, &LINE_ENDS);
                    lock(&inner).append(id, lines);
                }
                ChildEvent::Error { not_found, message } => {
                    let mut inner = lock(&inner);
                    inner.error = Some(spawn_error_message(not_found, &message));
                    if inner.child_is(id) {
                        inner.child = None;
                    }
                }
                ChildEvent::Exit(info) => {
                    {
                        let mut inner = lock(&inner);
                        if !inner.child_is(id) {
                            return;
                        }
                        let uptime = inner.child.take().map(|c| c.started.elapsed());
                        if !ended_on_purpose(&info) {
                            let error = format!(
                                "the speech server exited ({}); see its log",
                                info.describe()
                            );
                            inner.error = Some(error.clone());
                            inner.auto.crashed(Crash {
                                id,
                                error,
                                uptime: uptime.unwrap_or_default(),
                            });
                        }
                    }
                    // Synchronous, as the exit must clear the record before a
                    // new start can write one.
                    set_record(&deps.record_file, &deps.instance, None);
                    wake.notify_one();
                }
                ChildEvent::Close(_) => {
                    for partial in [&partial_out, &partial_err] {
                        let lines = split_lines(partial, b"\n", &LINE_ENDS);
                        lock(&inner).append(id, lines);
                    }
                }
            }
        })
    }

    /// Stops the server this instance started, and keeps it stopped until the
    /// user starts it or Yarvis restarts. Anyone else's is left running.
    pub async fn stop(&self) -> Result<SpeechServerStatus, SectionError> {
        self.lock().auto.user_stopped();
        self.wake.notify_one();
        let adopted = self.adopted().await;
        let (pid, port) = {
            let mut inner = self.lock();
            let pid = inner
                .child
                .as_ref()
                .and_then(|c| c.pid)
                .or(adopted.as_ref().map(|r| r.pid));
            let port = adopted.as_ref().map_or(inner.port, |r| r.port);
            if let Some(child) = inner.child.take()
                && child.pid.is_none()
            {
                inner.stopped_unspawned = Some(child.id);
            }
            inner.adopted_pid = None;
            inner.error = None;
            (pid, port)
        };
        if let Some(pid) = pid {
            (self.deps.kill)(pid);
        }
        self.set_record(None).await;
        // Uvicorn keeps answering for a moment after SIGTERM, and with no
        // child left that reads as a server started elsewhere.
        if pid.is_some() {
            let deadline = Instant::now() + STOP_WAIT;
            while Instant::now() < deadline && (self.deps.probe)(port).await {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
        self.status().await
    }

    /// The process to kill when the server exits: one this instance started
    /// or adopted.
    pub(super) fn kill_at_exit(&self) {
        if let Ok(inner) = self.inner.try_lock()
            && let Some(pid) = inner
                .child
                .as_ref()
                .and_then(|c| c.pid)
                .or(inner.adopted_pid)
        {
            (self.deps.kill)(pid);
        }
    }

    /// A snapshot, not just the model's folder: a cancelled download leaves
    /// the folder behind. One cut off partway has a snapshot already, but its
    /// unfinished files are still named `.incomplete`.
    fn is_downloaded(&self, model: &str) -> bool {
        let folder =
            (self.deps.hub_cache_dir)().join(format!("models--{}", model.replacen('/', "--", 1)));
        let has_snapshot = std::fs::read_dir(folder.join("snapshots"))
            .is_ok_and(|mut entries| entries.next().is_some());
        let unfinished = std::fs::read_dir(folder.join("blobs")).is_ok_and(|entries| {
            entries
                .flatten()
                .any(|e| e.path().extension().is_some_and(|x| x == "incomplete"))
        });
        has_snapshot && !unfinished
    }

    pub(super) fn model_state(&self, model: &str) -> ModelState {
        let tracked = self.lock().downloads.get(model).cloned();
        if let Some(tracked) = &tracked
            && tracked.state == DownloadState::Downloading
        {
            return tracked.clone();
        }
        if self.is_downloaded(model) {
            return ModelState {
                state: DownloadState::Downloaded,
                error: None,
            };
        }
        tracked.unwrap_or(ModelState {
            state: DownloadState::Absent,
            error: None,
        })
    }

    pub fn models(&self) -> Vec<LocalModelStatus> {
        LOCAL_SPEECH_MODELS
            .iter()
            .map(|model| LocalModelStatus {
                model: model.clone(),
                status: self.model_state(model.id),
            })
            .collect()
    }

    /// Fetches a model into the Hugging Face cache, so its first use doesn't
    /// stall on a download that looks like a hung request. Answers at once;
    /// the state moves to `downloaded` or `failed` when the child exits.
    pub fn download(&self, model: &str) -> Result<ModelState, String> {
        assert_hub_model_id(model)?;
        {
            let mut inner = self.lock();
            if inner
                .downloads
                .get(model)
                .is_some_and(|d| d.state == DownloadState::Downloading)
            {
                drop(inner);
                return Ok(self.model_state(model));
            }
            inner.downloads.insert(
                model.to_string(),
                ModelState {
                    state: DownloadState::Downloading,
                    error: None,
                },
            );
        }
        let request = SpawnRequest {
            program: "uvx".into(),
            args: ["--from", DOWNLOAD_PACKAGE, "hf", "download", model]
                .map(String::from)
                .to_vec(),
            env: speech_child_env(),
            cwd: settings_dir(&self.settings),
            keep_stdin: false,
        };
        let sink = self.download_sink(model.to_string());
        if let Err(e) = (self.deps.spawn)(request, sink) {
            self.lock().downloads.insert(
                model.to_string(),
                ModelState {
                    state: DownloadState::Failed,
                    error: Some(spawn_error_message(
                        e.kind() == io::ErrorKind::NotFound,
                        &e.to_string(),
                    )),
                },
            );
        }
        Ok(self.model_state(model))
    }

    fn download_sink(&self, model: String) -> ChildSink {
        let inner = Arc::downgrade(&self.inner);
        let wake = self.wake.clone();
        let stderr = Mutex::new(String::new());
        Arc::new(move |event| {
            let Some(inner) = inner.upgrade() else { return };
            let failed = |error: String| ModelState {
                state: DownloadState::Failed,
                error: Some(error),
            };
            match event {
                ChildEvent::Stderr(chunk) => {
                    let mut tail = stderr.lock().unwrap_or_else(|e| e.into_inner());
                    tail.push_str(&String::from_utf8_lossy(&chunk));
                    let excess = tail.chars().count().saturating_sub(2000);
                    if excess > 0 {
                        *tail = tail.chars().skip(excess).collect();
                    }
                }
                ChildEvent::Error { message, .. } => {
                    lock(&inner)
                        .downloads
                        .insert(model.clone(), failed(message));
                }
                ChildEvent::Exit(info) => {
                    let state = if info.code == Some(0) {
                        ModelState {
                            state: DownloadState::Downloaded,
                            error: None,
                        }
                    } else {
                        let tail = stderr.lock().unwrap_or_else(|e| e.into_inner());
                        let last = tail.trim().rsplit('\n').next().unwrap_or("").to_string();
                        failed(if last.is_empty() {
                            let code = info.code.map_or("null".to_string(), |c| c.to_string());
                            format!("download exited with code {code}")
                        } else {
                            last
                        })
                    };
                    let mut inner = lock(&inner);
                    let downloaded = state.state == DownloadState::Downloaded;
                    inner.downloads.insert(model.clone(), state);
                    if downloaded && inner.auto.model_downloaded() {
                        wake.notify_one();
                    }
                }
                ChildEvent::Stdout(_) | ChildEvent::Close(_) => {}
            }
        })
    }

    /// Makes sure a custom provider points at the server and that its
    /// catalogue tags the verified models, so they appear in the speech
    /// pickers. Returns the provider id (`custom:<id>`). An existing provider
    /// on the same URL is reused rather than duplicated. `port` is the one a
    /// status check just found mlx-audio on.
    pub async fn ensure_provider(&self, port: u16) -> Result<String, SectionError> {
        let base_url = format!("http://127.0.0.1:{port}/v1");
        let existing = list_custom_providers(&self.settings)
            .await?
            .into_iter()
            .find(|row| row.base_url.trim_end_matches('/') == base_url);
        let row = match existing {
            Some(row) => row,
            None => {
                create_custom_provider(
                    &self.settings,
                    CustomProviderInput {
                        name: "Local speech".into(),
                        base_url,
                        api_kind: CustomProviderApiKind::Openai,
                        models: Vec::new(),
                        header_names: Vec::new(),
                    },
                )
                .await?
            }
        };
        let provider_id = format!("{CUSTOM_PROVIDER_PREFIX}{}", row.id);
        for (sort_order, model) in LOCAL_SPEECH_MODELS.iter().enumerate() {
            crate::features::llm::save_catalog_model(
                &self.settings,
                ProviderModelInput {
                    provider_id: provider_id.clone(),
                    model_id: model.id.into(),
                    capabilities: vec![model.kind.as_str().into()],
                    enabled: None,
                    sort_order: Some(sort_order as i64),
                    compact_at_tokens: None,
                },
            )
            .await?;
        }
        Ok(provider_id)
    }
}

/// Runs the blocking record update off the async workers.
async fn set_record_for(
    deps: &Arc<SpeechServerDeps>,
    instance: &str,
    record: Option<ServerRecord>,
) {
    let file = deps.record_file.clone();
    let instance = instance.to_string();
    let _ = tokio::task::spawn_blocking(move || set_record(&file, &instance, record)).await;
}

#[cfg(test)]
mod tests {
    //! The route cases are in `tests/app/voice.rs`.

    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    #[derive(Clone)]
    struct Spawned {
        program: String,
        args: Vec<String>,
        cwd: PathBuf,
        sink: ChildSink,
    }

    struct Env {
        dir: tempfile::TempDir,
        settings: SettingsStore,
    }

    fn env() -> Env {
        let dir = tempfile::tempdir().unwrap();
        let settings = SettingsStore::new(dir.path().join("settings.json"));
        Env { dir, settings }
    }

    type Spawns = Arc<Mutex<Vec<Spawned>>>;

    fn ready<T: Send + 'static>(value: T) -> BoxFuture<T> {
        Box::pin(async move { value })
    }

    impl Env {
        fn hub(&self) -> PathBuf {
            self.dir.path().join("hub")
        }

        fn deps(&self, pid: Option<u32>) -> (SpeechServerDeps, Spawns) {
            let spawned: Spawns = Arc::default();
            let hub = self.hub();
            let deps = SpeechServerDeps {
                spawn: {
                    let spawned = spawned.clone();
                    Arc::new(move |request: SpawnRequest, sink| {
                        spawned.lock().unwrap().push(Spawned {
                            program: request.program,
                            args: request.args,
                            cwd: request.cwd,
                            sink,
                        });
                        Ok(pid)
                    })
                },
                probe: Arc::new(|_| ready(false)),
                hub_cache_dir: Arc::new(move || hub.clone()),
                process_start_time: Arc::new(|_| ready(Ok(None))),
                listener_command: Arc::new(|_| ready(None)),
                kill: Arc::new(|_| {}),
                instance: "main".into(),
                record_file: record_file(&self.settings),
                timing: RestartTiming::default(),
            };
            (deps, spawned)
        }

        fn manager(
            &self,
            customize: impl FnOnce(&mut SpeechServerDeps),
        ) -> (LocalSpeechServer, Spawns) {
            let (mut deps, spawned) = self.deps(None);
            customize(&mut deps);
            (LocalSpeechServer::new(self.settings.clone(), deps), spawned)
        }

        /// Starts a server as `instance` whose process is `pid`, started at
        /// `started_at`.
        async fn started_by(&self, instance: &str, pid: u32, started_at: Option<&str>) {
            let (mut deps, _) = self.deps(Some(pid));
            let started_at = started_at.map(String::from);
            deps.process_start_time = Arc::new(move |_| ready(Ok(started_at.clone())));
            deps.instance = instance.into();
            LocalSpeechServer::new(self.settings.clone(), deps)
                .start()
                .await
                .unwrap();
        }

        fn records(&self) -> ServerRecords {
            read_records(&self.dir.path().join("speech-server.json"))
        }

        fn lock(&self) -> PathBuf {
            self.dir.path().join("speech-server.json.lock")
        }
    }

    // Pids that are not running: the kill is a fake either way.
    const PID: u32 = 2_147_483_000;
    const STARTED: &str = "Mon Nov  2 09:00:00 2026";

    #[tokio::test]
    async fn starts_mlx_audio_on_loopback_through_uvx() {
        let env = env();
        let (server, spawned) = env.manager(|_| {});
        assert_eq!(
            server.start().await.unwrap().state,
            SpeechServerState::Starting
        );
        let first = spawned.lock().unwrap()[0].clone();
        assert_eq!(first.program, "uvx");
        assert_eq!(first.cwd, env.dir.path());
        let args = first.args;
        let packages: Vec<_> = args
            .windows(2)
            .filter(|w| w[0] == "--from" || w[0] == "--with")
            .map(|w| w[1].as_str())
            .collect();
        assert_eq!(packages, SERVER_PACKAGES);
        let after = |flag: &str| &args[args.iter().position(|a| a == flag).unwrap() + 1];
        let script = Path::new(after("python"));
        assert!(script.starts_with(env.dir.path()));
        assert_eq!(
            std::fs::read_to_string(script).unwrap(),
            SPEECH_SERVER_SCRIPT
        );
        assert!(is_mlx_audio(Some(&format!("python {}", script.display()))));
        assert_eq!(after("--host"), "127.0.0.1");
        assert_eq!(after("--allowed-origins"), "http://127.0.0.1:8000");
    }

    #[tokio::test]
    async fn says_why_when_the_script_cant_be_written() {
        let env = env();
        std::fs::write(env.dir.path().join("voice"), "not a folder").unwrap();
        let (server, spawned) = env.manager(|_| {});
        let status = server.start().await.unwrap();
        assert_eq!(status.state, SpeechServerState::Failed);
        let error = status.error.unwrap();
        assert!(error.contains("write the speech server script"), "{error}");
        assert!(spawned.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn spawns_one_server_for_overlapping_start_requests() {
        let env = env();
        let (server, spawned) = env.manager(|_| {});
        let (a, b) = tokio::join!(server.start(), server.start());
        a.unwrap();
        b.unwrap();
        assert_eq!(spawned.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn adopts_a_server_an_earlier_process_of_the_same_instance_started_so_it_can_still_be_stopped()
     {
        let env = env();
        env.started_by("main", PID, Some(STARTED)).await;

        let alive = Arc::new(AtomicBool::new(true));
        let (server, spawned) = env.manager(|deps| {
            let a = alive.clone();
            deps.probe = Arc::new(move |_| ready(a.load(Ordering::SeqCst)));
            let a = alive.clone();
            deps.process_start_time = Arc::new(move |pid| {
                let live = a.load(Ordering::SeqCst) && pid == PID;
                ready(Ok(live.then(|| STARTED.to_string())))
            });
            let a = alive.clone();
            deps.kill = Arc::new(move |_| a.store(false, Ordering::SeqCst));
        });
        assert_eq!(
            server.status().await.unwrap().state,
            SpeechServerState::Running
        );
        assert_eq!(
            server.start().await.unwrap().state,
            SpeechServerState::Running
        );
        assert!(spawned.lock().unwrap().is_empty());
        assert_eq!(
            server.stop().await.unwrap().state,
            SpeechServerState::Stopped
        );
    }

    #[tokio::test]
    async fn shows_another_instances_server_as_theirs_and_leaves_it_running_on_stop() {
        let env = env();
        env.started_by("work", PID, Some(STARTED)).await;
        let kills: Arc<Mutex<Vec<u32>>> = Arc::default();
        let (server, _) = env.manager(|deps| {
            deps.probe = Arc::new(|_| ready(true));
            deps.process_start_time = Arc::new(|_| ready(Ok(Some(STARTED.into()))));
            let kills = kills.clone();
            deps.kill = Arc::new(move |pid| kills.lock().unwrap().push(pid));
        });
        let status = server.status().await.unwrap();
        assert_eq!(status.state, SpeechServerState::External);
        assert_eq!(status.owner.as_deref(), Some("work"));
        assert_eq!(
            server.stop().await.unwrap().state,
            SpeechServerState::External
        );
        assert!(kills.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn keeps_a_record_it_couldnt_time_at_spawn_without_trusting_it_until_the_process_is_gone()
    {
        let env = env();
        env.started_by("main", PID, None).await;
        let alive = Arc::new(AtomicBool::new(true));
        let (server, _) = env.manager(|deps| {
            let a = alive.clone();
            deps.process_start_time =
                Arc::new(move |_| ready(Ok(a.load(Ordering::SeqCst).then(|| STARTED.to_string()))));
        });
        assert_eq!(
            server.status().await.unwrap().state,
            SpeechServerState::Stopped
        );
        assert_eq!(env.records().keys().collect::<Vec<_>>(), ["main"]);

        alive.store(false, Ordering::SeqCst);
        server.status().await.unwrap();
        assert!(env.records().is_empty());
    }

    #[tokio::test]
    async fn reports_a_server_that_exits_while_its_pid_is_being_recorded() {
        let env = env();
        let (mut deps, spawned) = env.deps(Some(PID));
        let s = spawned.clone();
        deps.process_start_time = Arc::new(move |_| {
            let sink = s.lock().unwrap()[0].sink.clone();
            sink(ChildEvent::Exit(ExitInfo::code(1)));
            ready(Ok(Some(STARTED.into())))
        });
        let server = LocalSpeechServer::new(env.settings.clone(), deps);
        assert_eq!(
            server.start().await.unwrap().state,
            SpeechServerState::Failed
        );
        assert!(env.records().is_empty());
    }

    // record lock

    fn work() -> ServerRecord {
        ServerRecord {
            pid: 123,
            port: 9000,
            started_at: Some("Mon Nov  2 08:00:00 2026".into()),
        }
    }

    fn write_work(env: &Env) {
        let records = ServerRecords::from([("work".to_string(), work())]);
        write_records(&env.dir.path().join("speech-server.json"), &records).unwrap();
    }

    fn age(path: &Path) {
        let old = SystemTime::now() - Duration::from_secs(60);
        let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        let secs = old
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs() as libc::time_t;
        let times = [
            libc::timespec {
                tv_sec: secs,
                tv_nsec: 0,
            },
            libc::timespec {
                tv_sec: secs,
                tv_nsec: 0,
            },
        ];
        // SAFETY: a valid C string and two timespecs; doesn't follow links.
        let rc = unsafe {
            libc::utimensat(
                libc::AT_FDCWD,
                c.as_ptr(),
                times.as_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        assert_eq!(rc, 0);
    }

    #[tokio::test]
    async fn waits_for_another_instances_update_instead_of_writing_over_it() {
        let env = env();
        write_work(&env);
        std::fs::write(env.lock(), "").unwrap();
        // Another instance holds the lock briefly, then lets go.
        let lock = env.lock();
        let other = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            std::fs::remove_file(lock).unwrap();
        });
        env.started_by("main", PID, Some(STARTED)).await;
        other.join().unwrap();
        assert_eq!(env.records().keys().collect::<Vec<_>>(), ["main", "work"]);
        assert!(!env.lock().exists());
    }

    #[tokio::test]
    async fn takes_over_a_lock_a_crashed_instance_left_behind() {
        let env = env();
        std::fs::write(env.lock(), "").unwrap();
        age(&env.lock());
        env.started_by("main", PID, Some(STARTED)).await;
        assert_eq!(env.records().keys().collect::<Vec<_>>(), ["main"]);
        assert!(!env.lock().exists());
    }

    #[tokio::test]
    async fn doesnt_spin_on_a_lock_that_is_a_dangling_link_and_takes_it_over_once_stale() {
        let env = env();
        std::os::unix::fs::symlink(env.dir.path().join("nowhere"), env.lock()).unwrap();
        let started = Instant::now();
        env.started_by("main", PID, Some(STARTED)).await;
        assert!(started.elapsed() < Duration::from_secs(3));
        assert!(env.records().is_empty());

        age(&env.lock());
        env.started_by("main", PID, Some(STARTED)).await;
        assert_eq!(env.records().keys().collect::<Vec<_>>(), ["main"]);
    }

    #[tokio::test]
    async fn gives_up_leaving_the_file_and_the_other_instances_lock_alone_when_the_lock_stays_held()
    {
        let env = env();
        write_work(&env);
        std::fs::write(env.lock(), "").unwrap();
        env.started_by("main", PID, Some(STARTED)).await;
        assert_eq!(env.records().keys().collect::<Vec<_>>(), ["work"]);
        assert!(env.lock().exists());
    }

    #[tokio::test]
    async fn does_not_adopt_a_process_that_reused_the_recorded_pid() {
        let env = env();
        env.started_by("main", PID, Some(STARTED)).await;
        let (server, spawned) = env.manager(|deps| {
            deps.process_start_time =
                Arc::new(|_| ready(Ok(Some("Tue Nov  3 10:00:00 2026".into()))));
        });
        assert_eq!(
            server.status().await.unwrap().state,
            SpeechServerState::Stopped
        );
        server.start().await.unwrap();
        assert_eq!(spawned.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn uses_an_mlx_audio_server_already_on_the_port_rather_than_starting_a_second_one() {
        let env = env();
        let (server, spawned) = env.manager(|deps| {
            deps.probe = Arc::new(|_| ready(true));
            deps.listener_command = Arc::new(|_| {
                ready(Some(
                    "python server/crates/yarvis-server/assets/voice/speech_server.py --port 8000"
                        .into(),
                ))
            });
        });
        let status = server.start().await.unwrap();
        assert_eq!(status.state, SpeechServerState::External);
        assert_eq!(status.owner, None);
        assert!(spawned.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn refuses_a_port_some_other_program_answers_on() {
        let env = env();
        let (server, spawned) = env.manager(|deps| {
            deps.probe = Arc::new(|_| ready(true));
            deps.listener_command = Arc::new(|_| {
                ready(Some(
                    "python /src/other/speech_server.py --port 8000".into(),
                ))
            });
        });
        assert_eq!(
            server.start().await.unwrap().state,
            SpeechServerState::Occupied
        );
        assert!(spawned.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn reports_a_crash_with_the_servers_own_output_kept() {
        let env = env();
        let (server, spawned) = env.manager(|_| {});
        server.start().await.unwrap();
        let sink = spawned.lock().unwrap()[0].sink.clone();
        sink(ChildEvent::Stderr(b"ImportError: no module\n".to_vec()));
        sink(ChildEvent::Exit(ExitInfo::code(1)));
        let status = server.status().await.unwrap();
        assert_eq!(status.state, SpeechServerState::Failed);
        assert!(status.log.contains(&"ImportError: no module".to_string()));
    }

    #[tokio::test]
    async fn keeps_a_private_key_printed_line_by_line_out_of_the_log() {
        let env = env();
        let (server, spawned) = env.manager(|_| {});
        server.start().await.unwrap();
        let sink = spawned.lock().unwrap()[0].sink.clone();
        // A chunk can end anywhere, the BEGIN line included.
        sink(ChildEvent::Stderr(b"-----BEGIN PRI".to_vec()));
        sink(ChildEvent::Stderr(
            b"VATE KEY-----\nMIIEvQIBADAN\n".to_vec(),
        ));
        sink(ChildEvent::Stderr(
            b"Ab==\n-----END PRIVATE KEY-----\nready".to_vec(),
        ));
        sink(ChildEvent::Close(ExitInfo::code(0)));
        assert_eq!(
            server.status().await.unwrap().log,
            [
                "[redacted-token]",
                "[redacted-token]",
                "[redacted-token]",
                "[redacted-token]",
                "ready"
            ]
        );
    }

    #[tokio::test]
    async fn leaves_a_stopped_servers_late_output_out_of_the_next_ones_log() {
        let env = env();
        let (server, spawned) = env.manager(|_| {});
        server.start().await.unwrap();
        let old = spawned.lock().unwrap()[0].sink.clone();
        old(ChildEvent::Stderr(
            b"-----BEGIN PRIVATE KEY-----\nshutting".to_vec(),
        ));
        server.stop().await.unwrap();
        old(ChildEvent::Exit(ExitInfo::code(0)));
        server.start().await.unwrap();
        let new = spawned.lock().unwrap()[1].sink.clone();
        new(ChildEvent::Stderr(
            b"loading 1%\rloading 2%\rready\r".to_vec(),
        ));
        old(ChildEvent::Close(ExitInfo::code(0)));
        assert_eq!(
            server.status().await.unwrap().log,
            ["loading 1%", "loading 2%", "ready"]
        );
    }

    #[tokio::test]
    async fn keeps_only_the_newest_lines_of_the_log() {
        let env = env();
        let (server, spawned) = env.manager(|_| {});
        server.start().await.unwrap();
        let sink = spawned.lock().unwrap()[0].sink.clone();
        for i in 1..=LOG_TAIL_LINES + 50 {
            sink(ChildEvent::Stderr(format!("line {i}\n").into_bytes()));
        }
        let log = server.status().await.unwrap().log;
        assert_eq!(log.len(), LOG_TAIL_LINES);
        assert_eq!(log[0], "line 51");
    }

    #[tokio::test]
    async fn keeps_stdout_and_stderr_lines_apart_when_they_arrive_in_pieces() {
        let env = env();
        let (server, spawned) = env.manager(|_| {});
        server.start().await.unwrap();
        let sink = spawned.lock().unwrap()[0].sink.clone();
        sink(ChildEvent::Stdout(b"load".to_vec()));
        sink(ChildEvent::Stderr(b"-----BEGIN PRI".to_vec()));
        sink(ChildEvent::Stdout(b"ing 1%".to_vec()));
        sink(ChildEvent::Stderr(b"VATE KEY-----\n".to_vec()));
        sink(ChildEvent::Close(ExitInfo::code(0)));
        assert_eq!(
            server.status().await.unwrap().log,
            ["[redacted-token]", "loading 1%"]
        );
    }

    #[tokio::test]
    async fn says_to_install_uv_when_uvx_is_missing() {
        let env = env();
        let (server, spawned) = env.manager(|_| {});
        server.start().await.unwrap();
        let sink = spawned.lock().unwrap()[0].sink.clone();
        sink(ChildEvent::Error {
            not_found: true,
            message: "spawn uvx ENOENT".into(),
        });
        assert!(
            server
                .status()
                .await
                .unwrap()
                .error
                .unwrap()
                .contains("brew install uv")
        );
    }

    fn model_state(server: &LocalSpeechServer, id: &str) -> DownloadState {
        server
            .models()
            .into_iter()
            .find(|m| m.model.id == id)
            .unwrap()
            .status
            .state
    }

    #[tokio::test]
    async fn marks_a_model_downloaded_when_the_hub_cache_holds_it() {
        let env = env();
        std::fs::create_dir_all(
            env.hub()
                .join("models--mlx-community--Soprano-1.1-80M-bf16/snapshots/abc"),
        )
        .unwrap();
        let (server, _) = env.manager(|_| {});
        assert_eq!(
            model_state(&server, "mlx-community/Soprano-1.1-80M-bf16"),
            DownloadState::Downloaded
        );
    }

    #[tokio::test]
    async fn does_not_count_a_model_whose_download_left_only_an_empty_folder() {
        let env = env();
        std::fs::create_dir_all(env.hub().join("models--mlx-community--Kokoro-82M-bf16")).unwrap();
        let (server, _) = env.manager(|_| {});
        assert_eq!(
            model_state(&server, "mlx-community/Kokoro-82M-bf16"),
            DownloadState::Absent
        );
    }

    #[tokio::test]
    async fn tracks_a_download_until_the_child_exits() {
        let env = env();
        let (server, spawned) = env.manager(|_| {});
        assert_eq!(
            server
                .download("mlx-community/Kokoro-82M-bf16")
                .unwrap()
                .state,
            DownloadState::Downloading
        );
        let child = spawned.lock().unwrap()[0].clone();
        assert_eq!(child.cwd, env.dir.path());
        assert_eq!(
            child.args,
            [
                "--from",
                DOWNLOAD_PACKAGE,
                "hf",
                "download",
                "mlx-community/Kokoro-82M-bf16"
            ]
        );
        (child.sink)(ChildEvent::Exit(ExitInfo::code(1)));
        assert_eq!(
            model_state(&server, "mlx-community/Kokoro-82M-bf16"),
            DownloadState::Failed
        );
    }

    #[tokio::test]
    async fn registers_one_provider_for_the_server_however_often_it_is_asked() {
        let env = env();
        let (server, _) = env.manager(|_| {});
        let first = server.ensure_provider(8000).await.unwrap();
        let second = server.ensure_provider(8000).await.unwrap();
        assert_eq!(second, first);
        assert_eq!(list_custom_providers(&env.settings).await.unwrap().len(), 1);
    }

    // assertHubModelId

    #[test]
    fn accepts_a_namespace_name_id() {
        assert_eq!(
            assert_hub_model_id("mlx-community/Kokoro-82M-bf16"),
            Ok("mlx-community/Kokoro-82M-bf16")
        );
    }

    #[test]
    fn refuses_a_tagged_or_flag_shaped_id() {
        assert!(assert_hub_model_id("whisper:latest").is_err());
        assert!(assert_hub_model_id("--token").is_err());
    }
}
