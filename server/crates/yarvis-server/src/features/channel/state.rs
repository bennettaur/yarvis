//! Messages between the Yarvis agent and the Claude Code sessions it
//! launched, carried over Claude Code's channel feature instead of typed into
//! the PTY. Ported from `sidecar/src/channel/hub.ts`.
//!
//! Each session runs a small relay (`yarvis-server channel-relay`) as a stdio
//! MCP server. The relay long-polls `/ingest/channel/next` for messages
//! addressed to its terminal and hands each one to Claude Code as a channel
//! event, which arrives in the session as its own turn. The session answers
//! through the relay's `reply` tool, which posts to `/ingest/channel/reply`
//! and lands here for the agent to read back.
//!
//! Held in memory on purpose. A message is only useful to a session that is
//! running now, and a reply is read back within the conversation that asked
//! for it, so neither needs to outlive the server.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, SecondsFormat};
use serde::Serialize;
use tokio::sync::oneshot;
use uuid::Uuid;

/// How long one long-poll is held open before it returns empty.
pub const POLL_HOLD: Duration = Duration::from_secs(25);

/// A relay counts as live this long after its last poll ended. A live relay
/// polls again at once, so a longer gap means it died, and a message queued
/// for it would be reported delivered to nobody.
const LIVE_GRACE_MS: i64 = 5_000;

/// A queued message older than this is dropped rather than handed to
/// whichever relay polls next.
const QUEUED_TTL_MS: i64 = 15_000;

/// Bounds what one session can pile up between polls.
const MAX_QUEUED: usize = 20;

/// Replies kept per session; the oldest drop first.
const MAX_REPLIES: usize = 50;

/// Sent message ids remembered per session, so a reply can be matched to one.
const MAX_SENT_IDS: usize = 50;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelMessage {
    pub id: String,
    pub text: String,
    pub sent_at: String,
    #[serde(skip)]
    sent_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelReply {
    pub message_id: String,
    pub text: String,
    pub at: String,
}

/// Who is polling: one relay process. A relay only polls once it has checked
/// that its Claude Code listens to the channel, so a listener can always
/// deliver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayIdentity {
    /// Random per relay process; the first live one owns the terminal's channel.
    pub relay_id: String,
    /// The relay's parent, which is the Claude Code process that started it.
    pub pid: u32,
}

struct Waiter {
    id: u64,
    tx: oneshot::Sender<Vec<ChannelMessage>>,
}

#[derive(Default)]
struct SessionChannel {
    owner: Option<RelayIdentity>,
    queue: Vec<ChannelMessage>,
    /// The owner's poll that is waiting right now, if one is.
    waiter: Option<Waiter>,
    last_poll_ms: i64,
    sent_ids: VecDeque<String>,
    replies: VecDeque<ChannelReply>,
}

type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

#[derive(Default)]
struct Sessions {
    channels: HashMap<String, SessionChannel>,
    next_waiter_id: u64,
}

/// Per session key: the relay that owns it, its queue and the replies.
#[derive(Clone)]
pub struct ChannelHub {
    sessions: Arc<Mutex<Sessions>>,
    /// Milliseconds since the epoch; a test passes a clock it moves.
    now: Clock,
}

impl Default for ChannelHub {
    fn default() -> Self {
        Self::with_clock(|| chrono::Utc::now().timestamp_millis())
    }
}

/// One relay's long-poll. Awaiting [`Poll::wait`] takes what arrives within
/// [`POLL_HOLD`]; dropping it, as a request that ends does, frees the
/// terminal for the next poll without swallowing a send.
pub struct Poll {
    ready: Vec<ChannelMessage>,
    waiting: Option<(oneshot::Receiver<Vec<ChannelMessage>>, WaiterGuard)>,
}

struct WaiterGuard {
    hub: ChannelHub,
    key: String,
    id: u64,
}

impl Drop for WaiterGuard {
    fn drop(&mut self) {
        let now = (self.hub.now)();
        let mut sessions = self.hub.lock();
        if let Some(channel) = sessions.channels.get_mut(&self.key) {
            if channel.waiter.as_ref().is_some_and(|w| w.id == self.id) {
                channel.waiter = None;
            }
            channel.last_poll_ms = now;
        }
    }
}

impl Poll {
    /// What is queued, or whatever arrives within [`POLL_HOLD`].
    pub async fn wait(self) -> Vec<ChannelMessage> {
        let Some((rx, guard)) = self.waiting else {
            return self.ready;
        };
        let messages = tokio::time::timeout(POLL_HOLD, rx)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        drop(guard);
        messages
    }

    /// Ends the poll now, as an aborted request does: what was already queued
    /// comes back, nothing is waited for.
    pub fn cancel(self) -> Vec<ChannelMessage> {
        self.ready
    }
}

impl ChannelHub {
    pub fn with_clock(now: impl Fn() -> i64 + Send + Sync + 'static) -> Self {
        Self {
            sessions: Arc::default(),
            now: Arc::new(now),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Sessions> {
        self.sessions.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn timestamp(ms: i64) -> String {
        DateTime::from_timestamp_millis(ms)
            .unwrap_or_default()
            .to_rfc3339_opts(SecondsFormat::Millis, true)
    }

    fn is_live(channel: &SessionChannel, now: i64) -> bool {
        channel.waiter.is_some() || now - channel.last_poll_ms < LIVE_GRACE_MS
    }

    fn live_owner(channel: &SessionChannel, now: i64) -> Option<&RelayIdentity> {
        channel
            .owner
            .as_ref()
            .filter(|_| Self::is_live(channel, now))
    }

    /// The relay that owns this terminal's channel, while it is live.
    pub fn listener(&self, session_key: &str) -> Option<RelayIdentity> {
        let now = (self.now)();
        let sessions = self.lock();
        sessions
            .channels
            .get(session_key)
            .and_then(|c| Self::live_owner(c, now))
            .cloned()
    }

    /// Queues `text` for the session's relay. `None` when no relay is live or
    /// its queue is full, so the caller can fall back to typing into the PTY
    /// instead of leaving the message where nothing will read it.
    pub fn send(&self, session_key: &str, text: &str) -> Option<ChannelMessage> {
        let now = (self.now)();
        let mut sessions = self.lock();
        let channel = sessions.channels.get_mut(session_key)?;
        Self::live_owner(channel, now)?;
        if channel.waiter.is_none() && channel.queue.len() >= MAX_QUEUED {
            return None;
        }
        let message = ChannelMessage {
            id: Uuid::new_v4().to_string(),
            text: text.to_string(),
            sent_at: Self::timestamp(now),
            sent_ms: now,
        };
        channel.sent_ids.push_back(message.id.clone());
        if channel.sent_ids.len() > MAX_SENT_IDS {
            channel.sent_ids.pop_front();
        }
        match channel.waiter.take() {
            // A poll whose request already ended can't take it; queue it then.
            Some(waiter) => {
                if let Err(unsent) = waiter.tx.send(vec![message.clone()]) {
                    channel.queue.extend(unsent);
                }
            }
            None => channel.queue.push(message.clone()),
        }
        Some(message)
    }

    /// The relay's long-poll. `None` when another relay owns the channel and
    /// is still live, so a second Claude Code started from the same terminal
    /// (a nested `claude -p`, say) can't take the session's messages.
    pub fn next(&self, session_key: &str, relay: &RelayIdentity) -> Option<Poll> {
        let now = (self.now)();
        let mut sessions = self.lock();
        sessions.next_waiter_id += 1;
        let id = sessions.next_waiter_id;
        let channel = sessions
            .channels
            .entry(session_key.to_string())
            .or_default();
        if channel.owner.as_ref().map(|o| &o.relay_id) != Some(&relay.relay_id) {
            if channel.owner.is_some() && Self::is_live(channel, now) {
                return None;
            }
            // A new owner is a new Claude Code; what was queued was meant for the last one.
            channel.queue.clear();
        }
        channel.owner = Some(relay.clone());
        channel.last_poll_ms = now;
        if let Some(previous) = channel.waiter.take() {
            let _ = previous.tx.send(Vec::new());
        }

        let fresh: Vec<ChannelMessage> = std::mem::take(&mut channel.queue)
            .into_iter()
            .filter(|m| now - m.sent_ms < QUEUED_TTL_MS)
            .collect();
        if !fresh.is_empty() {
            return Some(Poll {
                ready: fresh,
                waiting: None,
            });
        }
        let (tx, rx) = oneshot::channel();
        channel.waiter = Some(Waiter { id, tx });
        drop(sessions);
        Some(Poll {
            ready: Vec::new(),
            waiting: Some((
                rx,
                WaiterGuard {
                    hub: self.clone(),
                    key: session_key.to_string(),
                    id,
                },
            )),
        })
    }

    /// Records what the session answered. Refused unless it comes from the
    /// relay that owns the channel and names a message this hub sent to that
    /// terminal.
    pub fn record_reply(
        &self,
        session_key: &str,
        relay_id: &str,
        message_id: &str,
        text: &str,
    ) -> bool {
        let now = (self.now)();
        let mut sessions = self.lock();
        let Some(channel) = sessions.channels.get_mut(session_key) else {
            return false;
        };
        let owned = channel
            .owner
            .as_ref()
            .is_some_and(|o| o.relay_id == relay_id);
        if !owned || !channel.sent_ids.iter().any(|id| id == message_id) {
            return false;
        }
        channel.replies.push_back(ChannelReply {
            message_id: message_id.to_string(),
            text: text.to_string(),
            at: Self::timestamp(now),
        });
        if channel.replies.len() > MAX_REPLIES {
            channel.replies.pop_front();
        }
        true
    }

    /// Replies from the session, oldest first, optionally only those to one
    /// message.
    pub fn replies(&self, session_key: &str, message_id: Option<&str>) -> Vec<ChannelReply> {
        let sessions = self.lock();
        sessions
            .channels
            .get(session_key)
            .map(|c| {
                c.replies
                    .iter()
                    .filter(|r| message_id.is_none_or(|id| r.message_id == id))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Drops everything held for a terminal, e.g. when its workspace is archived.
    pub fn forget(&self, session_key: &str) {
        let removed = self.lock().channels.remove(session_key);
        if let Some(waiter) = removed.and_then(|c| c.waiter) {
            let _ = waiter.tx.send(Vec::new());
        }
    }
}
