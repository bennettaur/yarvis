//! The native-messaging host Chrome launches for the Yarvis extension, run as
//! `yarvis-server browser-host`.
//!
//! The extension talks to this process over stdio, and this process talks to
//! every running Yarvis server over its loopback HTTP API: for each one it
//! long-polls `/browser/next` for a command, hands it to the extension, and
//! posts the extension's answer back to the server that asked. Keeping the
//! network half here means the extension needs no host permission for
//! localhost and never sees a server's port or token: both come from the
//! discovery files each server writes on launch. The side panel's chat goes
//! the other way through the same process (see `chat`), and so do the pages
//! the user viewed, when they turned that on.
//!
//! Stdout is the channel to Chrome, so nothing else may write to it.

pub mod chat;
pub mod frames;
pub mod instances;

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

use self::chat::{chat_request, relay_chat};
use self::frames::{FrameDecoder, FrameError, encode_frame};
use self::instances::{Instance, owned_by_me, read_trusted_entry};
use super::bridge::BrowserProfile;
use super::discovery::{alive, instances_dir};
use crate::instance::PRIMARY;

const RETRY: Duration = Duration::from_secs(3);
const RESCAN: Duration = Duration::from_secs(3);
const WAIT_FOR_PROFILE: Duration = Duration::from_millis(250);

/// A reply that never comes (the tab hung) must not hold its route forever.
const PENDING_TTL: Duration = Duration::from_secs(60);

/// Shorter than the extension waits for a reply, so it never resends a batch
/// that is still being posted.
const HISTORY_TIMEOUT: Duration = Duration::from_secs(20);

/// Runs the host on this process's stdio until Chrome closes stdin. Returns
/// the exit code.
pub async fn run() -> i32 {
    run_with(
        tokio::io::stdin(),
        tokio::io::stdout(),
        instances_dir(),
        instances::my_uid(),
    )
    .await
}

/// [`run`] on any streams, reading discovery files from `dir` and trusting
/// only those owned by `uid`.
pub async fn run_with<R, W>(mut stdin: R, stdout: W, dir: PathBuf, uid: u32) -> i32
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let host = Host::new(stdout, dir, uid);
    let scanning = tokio::spawn({
        let host = host.clone();
        async move {
            loop {
                host.rescan();
                tokio::time::sleep(RESCAN).await;
            }
        }
    });
    let mut decoder = FrameDecoder::default();
    let mut buffer = vec![0u8; 64 * 1024];
    let code = loop {
        // Chrome closes stdin when the extension disconnects or the browser quits.
        let read = match stdin.read(&mut buffer).await {
            Ok(0) | Err(_) => break 0,
            Ok(read) => read,
        };
        match decoder.push(&buffer[..read]) {
            Ok(messages) => messages.into_iter().for_each(|m| host.handle(m)),
            // A corrupt frame leaves the stream unrecoverable; end and let the
            // extension reconnect.
            Err(_) => break 1,
        }
    };
    scanning.abort();
    host.stop_all();
    code
}

struct Poller {
    instance: Instance,
    connected: bool,
    stop: CancellationToken,
}

#[derive(Default)]
struct State {
    /// Keyed by file name, so a restarted instance replaces its old poller.
    pollers: BTreeMap<String, Poller>,
    /// Which server each command came from, so the answer goes back to it.
    pending: HashMap<String, (Instance, Instant)>,
    /// Side-panel chat operations in flight, so closing the panel can stop a turn.
    chat_aborts: HashMap<String, CancellationToken>,
    last_status: String,
}

#[derive(Clone)]
struct Host {
    state: Arc<Mutex<State>>,
    /// Who this Chrome profile is. Nothing is polled until the extension says.
    profile: Arc<watch::Sender<Option<BrowserProfile>>>,
    out: mpsc::UnboundedSender<Vec<u8>>,
    http: reqwest::Client,
    dir: PathBuf,
    uid: u32,
}

impl Host {
    fn new<W: AsyncWrite + Unpin + Send + 'static>(mut stdout: W, dir: PathBuf, uid: u32) -> Self {
        let (out, mut frames) = mpsc::unbounded_channel::<Vec<u8>>();
        // One writer, so frames from the pollers and the chat relays never interleave.
        tokio::spawn(async move {
            while let Some(frame) = frames.recv().await {
                if stdout.write_all(&frame).await.is_err() || stdout.flush().await.is_err() {
                    return;
                }
            }
        });
        yarvis_llm::http::ensure_crypto_provider();
        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("the HTTP client builds");
        Self {
            state: Arc::default(),
            profile: Arc::new(watch::channel(None).0),
            out,
            http,
            dir,
            uid,
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn send(&self, message: &Value) -> Result<(), FrameError> {
        let frame = encode_frame(message)?;
        let _ = self.out.send(frame);
        Ok(())
    }

    fn report_status(&self, state: &mut State) {
        let instances: Vec<Value> = state
            .pollers
            .values()
            .map(|p| {
                json!({ "name": p.instance.name, "port": p.instance.port, "connected": p.connected })
            })
            .collect();
        let message = json!({ "type": "status", "instances": instances });
        let serialized = message.to_string();
        if serialized == state.last_status {
            return;
        }
        state.last_status = serialized;
        let _ = self.send(&message);
    }

    fn set_connected(&self, file: &str, stop: &CancellationToken, connected: bool) {
        let mut state = self.lock();
        let Some(poller) = state.pollers.get_mut(file) else {
            return;
        };
        // A poller replaced by a newer one for the same file says nothing.
        if poller.stop.is_cancelled() || stop.is_cancelled() || poller.connected == connected {
            return;
        }
        poller.connected = connected;
        self.report_status(&mut state);
    }

    fn handle(&self, message: Value) {
        let kind = message.get("type").and_then(Value::as_str);
        if kind == Some("hello") {
            if let (Some(id), Some(name)) = (
                message.get("profileId").and_then(Value::as_str),
                message.get("name").and_then(Value::as_str),
            ) {
                let next = BrowserProfile {
                    id: id.into(),
                    name: name.into(),
                };
                // A held poll still carries the old name for up to its whole
                // hold, so a change wakes every poller to re-announce it.
                self.profile.send_if_modified(|current| {
                    let changed = current.as_ref() != Some(&next);
                    *current = Some(next);
                    changed
                });
            }
            // A popup opened after the last change still needs the current picture.
            let mut state = self.lock();
            state.last_status.clear();
            self.report_status(&mut state);
            return;
        }
        let Some(id) = message
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_string)
        else {
            return;
        };
        match kind {
            Some("chat") => {
                let host = self.clone();
                tokio::spawn(async move { host.handle_chat(id, message).await });
            }
            Some("history") => {
                let host = self.clone();
                tokio::spawn(async move { host.send_history(id, message).await });
            }
            Some("chat_cancel") => {
                if let Some(cancel) = self.lock().chat_aborts.get(&id) {
                    cancel.cancel();
                }
            }
            _ => {
                let Some((instance, _)) = self.lock().pending.remove(&id) else {
                    return;
                };
                let host = self.clone();
                // A server that restarted mid-command has already timed the tool out.
                tokio::spawn(async move { host.post(&instance, &message).await });
            }
        }
    }

    async fn post(&self, instance: &Instance, message: &Value) {
        let _ = self
            .http
            .post(format!("http://127.0.0.1:{}/browser/result", instance.port))
            .bearer_auth(&instance.token)
            .json(message)
            .send()
            .await;
    }

    /// Passes viewed pages to the primary instance and tells the extension
    /// whether they were stored, so it knows whether to send them again. No other
    /// instance gets them: one started to test a branch can have a database of
    /// its own, where the user wouldn't think to look for their history.
    async fn send_history(&self, id: String, message: Value) {
        let instance = self
            .lock()
            .pollers
            .values()
            .find(|p| p.connected && p.instance.name == PRIMARY)
            .map(|p| p.instance.clone());
        let profile = self.profile.borrow().clone();
        let stored = match (instance, profile) {
            (Some(instance), Some(profile)) => self
                .http
                .post(format!(
                    "http://127.0.0.1:{}/browser/history",
                    instance.port
                ))
                .bearer_auth(&instance.token)
                .json(&json!({ "profile": profile, "visits": message.get("visits") }))
                .timeout(HISTORY_TIMEOUT)
                .send()
                .await
                .is_ok_and(|r| r.status().is_success()),
            _ => false,
        };
        let _ = self.send(&json!({ "type": "history_reply", "id": id, "ok": stored }));
    }

    /// The named instance, or the only one connected when the panel didn't say.
    fn chat_instance(&self, name: Option<&str>) -> Option<Instance> {
        let state = self.lock();
        let connected: Vec<&Instance> = state
            .pollers
            .values()
            .filter(|p| p.connected)
            .map(|p| &p.instance)
            .collect();
        match name.filter(|n| !n.is_empty()) {
            Some(name) => connected.into_iter().find(|i| i.name == name).cloned(),
            None if connected.len() == 1 => Some(connected[0].clone()),
            None => None,
        }
    }

    fn reply(&self, id: &str, fields: Value) -> Result<(), FrameError> {
        let mut message = json!({ "type": "chat_reply", "id": id });
        if let (Some(target), Value::Object(fields)) = (message.as_object_mut(), fields) {
            target.extend(fields);
        }
        self.send(&message)
    }

    async fn handle_chat(&self, id: String, message: Value) {
        let Some(request) = chat_request(&message) else {
            let _ = self.reply(&id, json!({ "ok": false, "error": "Not a chat request." }));
            return;
        };
        let named = message.get("instance").and_then(Value::as_str);
        let Some(instance) = self.chat_instance(named) else {
            let error = match named.filter(|n| !n.is_empty()) {
                Some(name) => format!("Yarvis \"{name}\" isn't connected."),
                None => "Pick which Yarvis to talk to.".to_string(),
            };
            let _ = self.reply(&id, json!({ "ok": false, "error": error }));
            return;
        };
        let cancel = CancellationToken::new();
        self.lock().chat_aborts.insert(id.clone(), cancel.clone());
        let relayed = relay_chat(
            &self.http,
            &instance,
            &request,
            // Over Chrome's 1 MiB cap the event is dropped; the reply still
            // reaches the panel.
            |event| {
                let _ = self.send(&json!({ "type": "chat_event", "id": id, "event": event }));
            },
            &cancel,
        )
        .await;
        match relayed {
            Ok(reply) => {
                let fields = serde_json::to_value(&reply).unwrap_or_default();
                if self.reply(&id, fields).is_err() {
                    let _ = self.reply(
                        &id,
                        json!({ "ok": false, "error": "That reply is too large to show here." }),
                    );
                }
            }
            Err(error) if !cancel.is_cancelled() => {
                let error = format!("Couldn't reach Yarvis: {error}");
                let _ = self.reply(&id, json!({ "ok": false, "error": error }));
            }
            Err(_) => {}
        }
        self.lock().chat_aborts.remove(&id);
    }

    fn rescan(&self) {
        let mut files = Vec::new();
        // A folder someone else can write into could hold their file; read
        // nothing from it.
        if let Ok(meta) = std::fs::metadata(&self.dir)
            && owned_by_me(
                std::os::unix::fs::MetadataExt::uid(&meta),
                std::os::unix::fs::MetadataExt::mode(&meta),
                self.uid,
            )
            && let Ok(entries) = std::fs::read_dir(&self.dir)
        {
            files = entries
                .flatten()
                .filter_map(|e| e.file_name().into_string().ok())
                .filter(|name| name.ends_with(".json"))
                .collect();
        }

        let mut seen = Vec::new();
        let mut state = self.lock();
        for file in files {
            // Half-written or not ours: the next scan will see it whole.
            let Ok(Some(instance)) = read_trusted_entry(&self.dir.join(&file), self.uid) else {
                continue;
            };
            if !alive(instance.pid) {
                continue;
            }
            seen.push(file.clone());
            if let Some(current) = state.pollers.get(&file)
                && current.instance.port == instance.port
                && current.instance.token == instance.token
            {
                continue;
            }
            let stop = CancellationToken::new();
            let poller = Poller {
                instance: instance.clone(),
                connected: false,
                stop: stop.clone(),
            };
            if let Some(old) = state.pollers.insert(file.clone(), poller) {
                old.stop.cancel();
            }
            let host = self.clone();
            tokio::spawn(async move { host.poll(file, instance, stop).await });
        }
        state.pollers.retain(|file, poller| {
            let keep = seen.contains(file);
            if !keep {
                poller.stop.cancel();
            }
            keep
        });
        state
            .pending
            .retain(|_, (_, at)| at.elapsed() <= PENDING_TTL);
        self.report_status(&mut state);
    }

    fn stop_all(&self) {
        for poller in self.lock().pollers.values() {
            poller.stop.cancel();
        }
    }

    /// Sleeps for `wait` unless the poller is stopped first. False once stopped.
    async fn pause(stop: &CancellationToken, wait: Duration) -> bool {
        tokio::select! {
            _ = stop.cancelled() => false,
            _ = tokio::time::sleep(wait) => true,
        }
    }

    async fn poll(&self, file: String, instance: Instance, stop: CancellationToken) {
        let base = format!("http://127.0.0.1:{}/browser", instance.port);
        let mut profile_changes = self.profile.subscribe();
        let mut connected = false;
        while !stop.is_cancelled() {
            let Some(profile) = profile_changes.borrow_and_update().clone() else {
                if !Self::pause(&stop, WAIT_FOR_PROFILE).await {
                    return;
                }
                continue;
            };
            // A long poll answers only when it has a command or its hold runs
            // out, so a quick ping is what shows the instance as connected
            // straight away.
            if !connected {
                let ping = self
                    .http
                    .get(format!("{base}/ping"))
                    .bearer_auth(&instance.token)
                    .send()
                    .await;
                connected = ping.is_ok_and(|r| r.status().is_success());
                self.set_connected(&file, &stop, connected);
                if !connected {
                    if !Self::pause(&stop, RETRY).await {
                        return;
                    }
                    continue;
                }
            }
            let query = url::form_urlencoded::Serializer::new(String::new())
                .append_pair("profile", &profile.id)
                .append_pair("name", &profile.name)
                .finish();
            let request = self
                .http
                .get(format!("{base}/next?{query}"))
                .bearer_auth(&instance.token)
                .send();
            let response = tokio::select! {
                _ = stop.cancelled() => return,
                // A rename goes straight round; the server gives back any
                // command it had already handed over.
                _ = profile_changes.changed() => continue,
                response = request => response,
            };
            let Ok(response) = response else {
                connected = false;
                self.set_connected(&file, &stop, false);
                if !Self::pause(&stop, RETRY).await {
                    return;
                }
                continue;
            };
            let status = response.status().as_u16();
            connected = status == 200 || status == 204;
            self.set_connected(&file, &stop, connected);
            if status == 200 {
                let Ok(item) = response.json::<Value>().await else {
                    continue;
                };
                self.hand_over(&instance, item).await;
            } else if !connected && !Self::pause(&stop, RETRY).await {
                // 409: another host is polling as this same profile. Back off
                // so the two don't take the poll from each other in a tight loop.
                return;
            }
        }
    }

    /// Passes a command to the extension, remembering which server it came from.
    async fn hand_over(&self, instance: &Instance, item: Value) {
        let Some(id) = item.get("id").and_then(Value::as_str).map(str::to_string) else {
            return;
        };
        self.lock()
            .pending
            .insert(id.clone(), (instance.clone(), Instant::now()));
        let mut message = json!({ "type": "command", "instance": instance.name });
        if let (Some(target), Value::Object(fields)) = (message.as_object_mut(), item) {
            target.extend(fields);
        }
        if let Err(error) = self.send(&message) {
            // Say so now rather than leave the tool to wait out its timeout.
            self.lock().pending.remove(&id);
            let failed = json!({ "id": id, "ok": false, "error": error.to_string() });
            self.post(instance, &failed).await;
        }
    }
}
