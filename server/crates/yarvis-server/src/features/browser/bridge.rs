//! The link between the agent and the Chrome extension.
//!
//! An extension cannot listen on a socket, so the direction is reversed: the
//! extension (through its native-messaging host, `yarvis-server browser-host`)
//! holds a long poll open against `/browser/next`, and a tool that wants
//! something from the browser queues a command here and waits for the answer
//! to come back on `/browser/result`. Nothing is stored: a command that nobody
//! collects times out, and a page's text lives only as long as the tool call
//! that asked for it.
//!
//! Each Chrome profile running the extension polls under its own id and a name
//! the user gives it ("work", "personal"), so a tool can say which browser it
//! means. Every profile gets its own queue.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::oneshot;

use super::listen::Listeners;

/// A command for the extension, as `extension/` reads it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum BrowserCommand {
    ListTabs,
    ReadPage {
        #[serde(skip_serializing_if = "Option::is_none")]
        tab_id: Option<i64>,
        max_chars: i64,
    },
    ListElements {
        #[serde(skip_serializing_if = "Option::is_none")]
        tab_id: Option<i64>,
        max_elements: i64,
        #[serde(skip_serializing_if = "Option::is_none")]
        selector: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
    Inspect {
        #[serde(skip_serializing_if = "Option::is_none")]
        tab_id: Option<i64>,
        selector: String,
        limit: i64,
    },
    Click {
        #[serde(skip_serializing_if = "Option::is_none")]
        tab_id: Option<i64>,
        #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
        reference: Option<i64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        selector: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        index: Option<i64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        mode: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        wait_ms: Option<i64>,
    },
    Scroll {
        #[serde(skip_serializing_if = "Option::is_none")]
        tab_id: Option<i64>,
        #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
        reference: Option<i64>,
        direction: String,
    },
    Navigate {
        #[serde(skip_serializing_if = "Option::is_none")]
        tab_id: Option<i64>,
        url: String,
    },
}

impl BrowserCommand {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::ListTabs => "list_tabs",
            Self::ReadPage { .. } => "read_page",
            Self::ListElements { .. } => "list_elements",
            Self::Inspect { .. } => "inspect",
            Self::Click { .. } => "click",
            Self::Scroll { .. } => "scroll",
            Self::Navigate { .. } => "navigate",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct QueuedCommand {
    pub id: String,
    pub command: BrowserCommand,
}

/// A Chrome profile as it identifies itself when it polls.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserProfile {
    /// Random and stable per profile; the name can change, this can't.
    pub id: String,
    pub name: String,
}

/// What a poll resolves to. `Superseded` is distinct from an idle expiry
/// (`Idle`) so two hosts polling as the same profile don't tight-loop
/// displacing each other: the displaced one is told, and backs off.
#[derive(Debug, Clone, PartialEq)]
pub enum PollResult {
    Command(QueuedCommand),
    Idle,
    Superseded,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommandResult {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl CommandResult {
    pub fn failed(error: impl Into<String>) -> Self {
        Self {
            ok: false,
            data: None,
            error: Some(error.into()),
        }
    }
}

/// How long a poll is held open before it answers "nothing yet".
pub const POLL_HOLD: Duration = Duration::from_secs(25);

/// How recently a profile must have polled to count as connected. A poll is
/// re-issued as soon as one answers, so a gap this long means the browser or
/// the host is gone, and failing fast beats making the agent wait out a
/// timeout.
const CONNECTED_WITHIN: Duration = Duration::from_secs(35);

/// How long a tool waits for the page to answer before giving up.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

pub const NOT_CONNECTED: &str = "No browser is connected to Yarvis. The Yarvis Chrome extension must be installed and Chrome running — see extension/README.md.";

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum BridgeError {
    #[error("{NOT_CONNECTED}")]
    NotConnected,
    #[error("{0}")]
    Profile(String),
}

struct Waiter {
    seq: u64,
    tx: oneshot::Sender<PollResult>,
}

struct Channel {
    profile: BrowserProfile,
    last_poll_at: Option<Instant>,
    queue: VecDeque<QueuedCommand>,
    waiter: Option<Waiter>,
}

impl Channel {
    fn is_live(&self) -> bool {
        self.last_poll_at
            .is_some_and(|at| at.elapsed() < CONNECTED_WITHIN)
    }
}

#[derive(Default)]
struct Inner {
    /// In first-poll order, so a listing groups profiles the same way each time.
    channels: Vec<Channel>,
    inflight: HashMap<String, (String, oneshot::Sender<CommandResult>)>,
    next_seq: u64,
}

impl Inner {
    fn channel(&mut self, profile_id: &str) -> Option<&mut Channel> {
        self.channels
            .iter_mut()
            .find(|c| c.profile.id == profile_id)
    }
}

/// The browser bridge this server serves. Its token is `session_tokens.browser`.
#[derive(Clone, Default)]
pub struct BrowserBridge {
    inner: Arc<Mutex<Inner>>,
    /// Tool calls a side-panel turn asked the panel about. Only these can be
    /// answered on `/browser/chat/approvals/:id`, so the browser token can't
    /// decide an approval the in-app chat is waiting on.
    panel_approvals: Arc<Mutex<HashSet<String>>>,
    /// The side panel's audio captures in progress.
    pub(super) listeners: Listeners,
}

impl BrowserBridge {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        // Every write is a single insert, remove or push, so the state stays
        // whole through a panic elsewhere.
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The profiles that have polled recently enough to answer a command.
    pub fn profiles(&self) -> Vec<BrowserProfile> {
        self.lock()
            .channels
            .iter()
            .filter(|c| c.is_live())
            .map(|c| c.profile.clone())
            .collect()
    }

    pub fn connected(&self) -> bool {
        !self.profiles().is_empty()
    }

    /// Queues a command for one profile and resolves with what it answered.
    /// `profile` is a name or id, needed only when more than one profile is
    /// connected.
    pub async fn request(
        &self,
        command: BrowserCommand,
        profile: Option<&str>,
        timeout: Duration,
    ) -> Result<CommandResult, BridgeError> {
        let id = uuid::Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel();
        {
            let mut inner = self.lock();
            let profile_id = pick(&inner.channels, profile)?;
            inner.inflight.insert(id.clone(), (profile_id.clone(), tx));
            let channel = inner.channel(&profile_id).expect("picked from the list");
            let item = QueuedCommand {
                id: id.clone(),
                command,
            };
            // A poll that has just gone away hands the command back.
            let unsent = match channel.waiter.take() {
                Some(waiter) => match waiter.tx.send(PollResult::Command(item)) {
                    Ok(()) => None,
                    Err(PollResult::Command(back)) => Some(back),
                    Err(_) => None,
                },
                None => Some(item),
            };
            if let Some(item) = unsent {
                channel.queue.push_back(item);
            }
        }
        // Dropping the call (the turn was cancelled) withdraws the command too.
        let _guard = RequestGuard {
            bridge: self,
            id: &id,
        };
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(result)) => Ok(result),
            _ => Ok(CommandResult::failed("The browser did not answer in time.")),
        }
    }

    /// A profile's poll: the next command for it, or `Idle` after `hold`. A
    /// newer poll from the same profile supersedes an older one (a restarted
    /// host would otherwise leave a dead waiter swallowing the next command).
    /// Dropping the future (the client went away) ends the poll, and a
    /// command already handed to it goes back to the front of the queue.
    pub async fn next(&self, profile: BrowserProfile, hold: Duration) -> PollResult {
        let profile_id = profile.id.clone();
        let (seq, rx) = {
            let mut inner = self.lock();
            inner.next_seq += 1;
            let seq = inner.next_seq;
            let channel = match inner
                .channels
                .iter()
                .position(|c| c.profile.id == profile.id)
            {
                Some(at) => {
                    let channel = &mut inner.channels[at];
                    // The user can rename a profile at any time; the id stays put.
                    channel.profile.name = profile.name;
                    channel
                }
                None => {
                    inner.channels.push(Channel {
                        profile,
                        last_poll_at: None,
                        queue: VecDeque::new(),
                        waiter: None,
                    });
                    inner.channels.last_mut().expect("just pushed")
                }
            };
            channel.last_poll_at = Some(Instant::now());
            if let Some(old) = channel.waiter.take() {
                let _ = old.tx.send(PollResult::Superseded);
            }
            if let Some(ready) = channel.queue.pop_front() {
                return PollResult::Command(ready);
            }
            let (tx, rx) = oneshot::channel();
            channel.waiter = Some(Waiter { seq, tx });
            (seq, rx)
        };
        let mut guard = PollGuard {
            bridge: self,
            profile_id,
            seq,
            rx: Some(rx),
        };
        let rx = guard.rx.as_mut().expect("set above");
        let result = match tokio::time::timeout(hold, rx).await {
            Ok(got) => got.unwrap_or(PollResult::Idle),
            Err(_) => guard.settle(),
        };
        guard.rx = None;
        guard.finish();
        result
    }

    /// Delivers an answer. False when nothing is waiting on it (a late or
    /// unknown id).
    pub fn complete(&self, id: &str, result: CommandResult) -> bool {
        let Some((_, tx)) = self.lock().inflight.remove(id) else {
            return false;
        };
        tx.send(result).is_ok()
    }

    /// Records that a panel turn asked about `tool_call_id`.
    pub fn panel_asked(&self, tool_call_id: &str) {
        self.panel_set().insert(tool_call_id.to_string());
    }

    pub fn panel_has(&self, tool_call_id: &str) -> bool {
        self.panel_set().contains(tool_call_id)
    }

    /// Takes `tool_call_id` out of the panel's set. True when a panel turn
    /// had asked about it.
    pub fn take_panel_approval(&self, tool_call_id: &str) -> bool {
        self.panel_set().remove(tool_call_id)
    }

    fn panel_set(&self) -> MutexGuard<'_, HashSet<String>> {
        self.panel_approvals
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }
}

struct RequestGuard<'a> {
    bridge: &'a BrowserBridge,
    id: &'a str,
}

impl Drop for RequestGuard<'_> {
    fn drop(&mut self) {
        let mut inner = self.bridge.lock();
        let Some((profile_id, _)) = inner.inflight.remove(self.id) else {
            return;
        };
        if let Some(channel) = inner.channel(&profile_id) {
            channel.queue.retain(|q| q.id != self.id);
        }
    }
}

struct PollGuard<'a> {
    bridge: &'a BrowserBridge,
    profile_id: String,
    seq: u64,
    rx: Option<oneshot::Receiver<PollResult>>,
}

impl PollGuard<'_> {
    /// The hold ran out. A request may have handed this poll a command just
    /// as it did, under the lock; if so that command is the answer.
    fn settle(&mut self) -> PollResult {
        let mut inner = self.bridge.lock();
        let Some(channel) = inner.channel(&self.profile_id) else {
            return PollResult::Idle;
        };
        if channel.waiter.as_ref().is_some_and(|w| w.seq == self.seq) {
            channel.waiter = None;
            return PollResult::Idle;
        }
        self.rx
            .as_mut()
            .and_then(|rx| rx.try_recv().ok())
            .unwrap_or(PollResult::Idle)
    }

    fn finish(&mut self) {
        let mut inner = self.bridge.lock();
        if let Some(channel) = inner.channel(&self.profile_id) {
            channel.last_poll_at = Some(Instant::now());
        }
    }
}

impl Drop for PollGuard<'_> {
    fn drop(&mut self) {
        let Some(mut rx) = self.rx.take() else {
            return;
        };
        // The poll was dropped mid-hold: clear its waiter, and give back a
        // command that reached it but can no longer be written out.
        let mut inner = self.bridge.lock();
        let Some(channel) = inner.channel(&self.profile_id) else {
            return;
        };
        if channel.waiter.as_ref().is_some_and(|w| w.seq == self.seq) {
            channel.waiter = None;
        } else if let Ok(PollResult::Command(item)) = rx.try_recv() {
            channel.queue.push_front(item);
        }
        channel.last_poll_at = Some(Instant::now());
    }
}

/// The id of the live profile `wanted` names, or the only live one.
fn pick(channels: &[Channel], wanted: Option<&str>) -> Result<String, BridgeError> {
    let live: Vec<&Channel> = channels.iter().filter(|c| c.is_live()).collect();
    if live.is_empty() {
        return Err(BridgeError::NotConnected);
    }
    let names = live
        .iter()
        .map(|c| c.profile.name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let Some(wanted) = wanted else {
        if let [only] = live.as_slice() {
            return Ok(only.profile.id.clone());
        }
        return Err(BridgeError::Profile(format!(
            "Several Chrome profiles are connected ({names}). Say which one with the profile argument."
        )));
    };
    let key = wanted.trim().to_lowercase();
    let matches: Vec<&&Channel> = live
        .iter()
        .filter(|c| c.profile.id == wanted || c.profile.name.to_lowercase() == key)
        .collect();
    match matches.as_slice() {
        [only] => Ok(only.profile.id.clone()),
        [] => Err(BridgeError::Profile(format!(
            "No connected Chrome profile is called \"{wanted}\". Connected: {names}."
        ))),
        _ => Err(BridgeError::Profile(format!(
            "More than one connected Chrome profile is called \"{wanted}\". Rename one in the Yarvis extension's popup."
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn work() -> BrowserProfile {
        BrowserProfile {
            id: "id-work".into(),
            name: "work".into(),
        }
    }

    fn home() -> BrowserProfile {
        BrowserProfile {
            id: "id-home".into(),
            name: "Personal".into(),
        }
    }

    const MS: Duration = Duration::from_millis(1);

    fn collected(poll: PollResult) -> QueuedCommand {
        match poll {
            PollResult::Command(item) => item,
            other => panic!("expected a command, got {other:?}"),
        }
    }

    fn command_type(poll: PollResult) -> Option<&'static str> {
        match poll {
            PollResult::Command(item) => Some(item.command.kind()),
            _ => None,
        }
    }

    fn ok(data: Value) -> CommandResult {
        CommandResult {
            ok: true,
            data: Some(data),
            error: None,
        }
    }

    /// Waits until the poll has registered as the profile's waiter.
    async fn until_waiting(bridge: &BrowserBridge, profile_id: &str) {
        for _ in 0..1000 {
            if bridge
                .lock()
                .channel(profile_id)
                .is_some_and(|c| c.waiter.is_some())
            {
                return;
            }
            tokio::task::yield_now().await;
            tokio::time::sleep(MS).await;
        }
        panic!("the poll never started");
    }

    #[tokio::test]
    async fn refuses_a_request_while_no_profile_has_polled() {
        let bridge = BrowserBridge::default();
        assert_eq!(
            bridge
                .request(BrowserCommand::ListTabs, None, REQUEST_TIMEOUT)
                .await,
            Err(BridgeError::NotConnected)
        );
    }

    #[tokio::test]
    async fn hands_a_queued_command_to_a_polling_profile_and_returns_its_answer() {
        let bridge = BrowserBridge::default();
        let poll = tokio::spawn({
            let bridge = bridge.clone();
            async move { bridge.next(work(), 1000 * MS).await }
        });
        until_waiting(&bridge, "id-work").await;
        let answer = tokio::spawn({
            let bridge = bridge.clone();
            async move {
                bridge
                    .request(BrowserCommand::ListTabs, None, REQUEST_TIMEOUT)
                    .await
            }
        });
        let item = collected(poll.await.unwrap());
        assert_eq!(item.command, BrowserCommand::ListTabs);
        assert!(bridge.complete(&item.id, ok(serde_json::json!([]))));
        assert_eq!(answer.await.unwrap(), Ok(ok(serde_json::json!([]))));
    }

    #[tokio::test]
    async fn holds_a_command_for_the_next_poll_when_none_is_waiting() {
        let bridge = BrowserBridge::default();
        bridge.next(work(), MS).await;
        let answer = tokio::spawn({
            let bridge = bridge.clone();
            async move {
                let command = BrowserCommand::ReadPage {
                    tab_id: None,
                    max_chars: 500,
                };
                bridge.request(command, None, REQUEST_TIMEOUT).await
            }
        });
        let item = collected(bridge.next(work(), 1000 * MS).await);
        assert_eq!(item.command.kind(), "read_page");
        bridge.complete(&item.id, CommandResult::failed("nope"));
        assert_eq!(answer.await.unwrap(), Ok(CommandResult::failed("nope")));
    }

    #[tokio::test]
    async fn times_out_a_command_nobody_answers_and_ignores_the_late_reply() {
        let bridge = BrowserBridge::default();
        bridge.next(work(), MS).await;
        let answer = tokio::spawn({
            let bridge = bridge.clone();
            async move {
                bridge
                    .request(BrowserCommand::ListTabs, None, 20 * MS)
                    .await
            }
        });
        let item = collected(bridge.next(work(), 1000 * MS).await);
        assert_eq!(
            answer.await.unwrap(),
            Ok(CommandResult::failed("The browser did not answer in time."))
        );
        assert!(!bridge.complete(&item.id, ok(Value::Null)));
    }

    #[tokio::test]
    async fn drops_a_timed_out_command_that_was_never_collected() {
        let bridge = BrowserBridge::default();
        bridge.next(work(), MS).await;
        let answer = bridge
            .request(BrowserCommand::ListTabs, None, 10 * MS)
            .await
            .unwrap();
        assert!(!answer.ok);
        assert_eq!(bridge.next(work(), 20 * MS).await, PollResult::Idle);
    }

    #[tokio::test]
    async fn serves_queued_commands_in_order() {
        let bridge = BrowserBridge::default();
        bridge.next(work(), MS).await;
        for command in [
            BrowserCommand::ListTabs,
            BrowserCommand::ReadPage {
                tab_id: None,
                max_chars: 500,
            },
        ] {
            let bridge = bridge.clone();
            tokio::spawn(async move { bridge.request(command, None, REQUEST_TIMEOUT).await });
            tokio::time::sleep(5 * MS).await;
        }
        assert_eq!(
            command_type(bridge.next(work(), 20 * MS).await),
            Some("list_tabs")
        );
        assert_eq!(
            command_type(bridge.next(work(), 20 * MS).await),
            Some("read_page")
        );
    }

    #[tokio::test]
    async fn lets_a_newer_poll_from_the_same_profile_supersede_an_older_one() {
        let bridge = BrowserBridge::default();
        let first = tokio::spawn({
            let bridge = bridge.clone();
            async move { bridge.next(work(), 1000 * MS).await }
        });
        until_waiting(&bridge, "id-work").await;
        let second = tokio::spawn({
            let bridge = bridge.clone();
            async move { bridge.next(work(), 1000 * MS).await }
        });
        assert_eq!(first.await.unwrap(), PollResult::Superseded);
        until_waiting(&bridge, "id-work").await;

        let answer = tokio::spawn({
            let bridge = bridge.clone();
            async move {
                bridge
                    .request(BrowserCommand::ListTabs, None, REQUEST_TIMEOUT)
                    .await
            }
        });
        let item = collected(second.await.unwrap());
        bridge.complete(&item.id, ok(serde_json::json!(1)));
        assert_eq!(answer.await.unwrap(), Ok(ok(serde_json::json!(1))));
    }

    #[tokio::test]
    async fn ends_a_poll_early_when_the_client_goes_away() {
        let bridge = BrowserBridge::default();
        let poll = tokio::spawn({
            let bridge = bridge.clone();
            async move { bridge.next(work(), 10_000 * MS).await }
        });
        until_waiting(&bridge, "id-work").await;
        poll.abort();
        let _ = poll.await;
        assert!(bridge.lock().channel("id-work").unwrap().waiter.is_none());
    }

    #[tokio::test]
    async fn gives_back_a_command_whose_poll_went_away_before_it_was_written() {
        let bridge = BrowserBridge::default();
        let (rx, guard_bridge) = {
            bridge.next(work(), MS).await;
            let (tx, rx) = oneshot::channel();
            let mut inner = bridge.lock();
            inner.channel("id-work").unwrap().waiter = Some(Waiter { seq: 99, tx });
            drop(inner);
            (rx, bridge.clone())
        };
        let request = tokio::spawn({
            let bridge = bridge.clone();
            async move {
                bridge
                    .request(BrowserCommand::ListTabs, None, REQUEST_TIMEOUT)
                    .await
            }
        });
        tokio::time::sleep(5 * MS).await;
        drop(PollGuard {
            bridge: &guard_bridge,
            profile_id: "id-work".into(),
            seq: 99,
            rx: Some(rx),
        });
        assert_eq!(
            command_type(bridge.next(work(), 20 * MS).await),
            Some("list_tabs")
        );
        request.abort();
    }

    mod with_several_chrome_profiles {
        use super::*;

        #[tokio::test]
        async fn keeps_each_profiles_polls_apart() {
            let bridge = BrowserBridge::default();
            let work_poll = tokio::spawn({
                let bridge = bridge.clone();
                async move { bridge.next(work(), 1000 * MS).await }
            });
            until_waiting(&bridge, "id-work").await;
            // Neither supersedes the other.
            assert_eq!(bridge.next(home(), 30 * MS).await, PollResult::Idle);

            let answer = tokio::spawn({
                let bridge = bridge.clone();
                async move {
                    bridge
                        .request(BrowserCommand::ListTabs, Some("work"), REQUEST_TIMEOUT)
                        .await
                }
            });
            let item = collected(work_poll.await.unwrap());
            bridge.complete(&item.id, ok(serde_json::json!("from work")));
            assert_eq!(
                answer.await.unwrap(),
                Ok(ok(serde_json::json!("from work")))
            );
        }

        #[tokio::test]
        async fn asks_which_profile_when_none_is_named() {
            let bridge = BrowserBridge::default();
            bridge.next(work(), MS).await;
            bridge.next(home(), MS).await;
            let error = bridge
                .request(BrowserCommand::ListTabs, None, REQUEST_TIMEOUT)
                .await
                .unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("Several Chrome profiles are connected (work, Personal)")
            );
        }

        #[tokio::test]
        async fn finds_a_profile_by_name_ignoring_case_or_by_id() {
            let bridge = BrowserBridge::default();
            bridge.next(work(), MS).await;
            bridge.next(home(), MS).await;

            let by_name = tokio::spawn({
                let bridge = bridge.clone();
                async move {
                    bridge
                        .request(BrowserCommand::ListTabs, Some("personal"), REQUEST_TIMEOUT)
                        .await
                }
            });
            assert_eq!(
                command_type(bridge.next(home(), 200 * MS).await),
                Some("list_tabs")
            );
            let by_id = tokio::spawn({
                let bridge = bridge.clone();
                async move {
                    bridge
                        .request(BrowserCommand::ListTabs, Some("id-work"), REQUEST_TIMEOUT)
                        .await
                }
            });
            assert_eq!(
                command_type(bridge.next(work(), 200 * MS).await),
                Some("list_tabs")
            );
            by_name.abort();
            by_id.abort();
        }

        #[tokio::test]
        async fn names_the_connected_profiles_when_the_one_asked_for_isnt_there() {
            let bridge = BrowserBridge::default();
            bridge.next(work(), MS).await;
            let error = bridge
                .request(BrowserCommand::ListTabs, Some("school"), REQUEST_TIMEOUT)
                .await
                .unwrap_err();
            assert_eq!(
                error.to_string(),
                "No connected Chrome profile is called \"school\". Connected: work."
            );
        }

        #[tokio::test]
        async fn follows_a_rename_since_the_id_is_what_identifies_the_profile() {
            let bridge = BrowserBridge::default();
            bridge.next(work(), MS).await;
            bridge
                .next(
                    BrowserProfile {
                        id: "id-work".into(),
                        name: "office".into(),
                    },
                    MS,
                )
                .await;
            assert_eq!(
                bridge.profiles(),
                vec![BrowserProfile {
                    id: "id-work".into(),
                    name: "office".into()
                }]
            );
        }
    }
}
