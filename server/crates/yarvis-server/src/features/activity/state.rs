//! Live agent activity for the Agent Field page: what Claude Code sessions and
//! Yarvis's own agents are doing, as it happens. Process-local and never
//! stored, like the attention hub: an event nobody is watching is dropped,
//! since the page only draws the present. What each session is doing now is
//! kept beside it, in [`SessionBoard`].

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use tokio::sync::broadcast;
use uuid::Uuid;

use super::sessions::SessionBoard;

/// How many events a stream may fall behind before it skips the oldest, so a
/// stalled reader costs bounded memory.
pub const MAX_STREAM_QUEUE: usize = 512;

/// Longest label the page's log shows; anything longer is cut.
const MAX_LABEL: usize = 64;

/// How much of a text is searched for secrets before it is cut to a label.
const MAX_LABEL_SOURCE: usize = 4096;

/// How long a workspace's name is reused before it is looked up again, so a
/// rename shows up.
const NAME_TTL: Duration = Duration::from_secs(60);

/// Which kind of agent did it; the page draws each with its own sprite.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ActivityOrigin {
    Claude,
    Yarvis,
}

/// The event kinds the Agent Field page draws and scores.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityType {
    Prompt,
    Tool,
    Read,
    Edit,
    Bash,
    Search,
    Spawn,
    SubagentDone,
    Done,
    Error,
    Notify,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ActivityEvent {
    pub origin: ActivityOrigin,
    #[serde(rename = "type")]
    pub kind: ActivityType,
    /// The agent it came from; the page gives each source its own node.
    pub source: String,
    /// A short description for the page's log, e.g. a tool name and its target.
    pub label: String,
}

/// One line, secret-shaped values masked, and short enough for the log.
pub fn clip_label(text: &str) -> String {
    let end = text
        .char_indices()
        .nth(MAX_LABEL_SOURCE)
        .map_or(text.len(), |(at, _)| at);
    let redacted = yarvis_llm::error::redact_secrets(&text[..end]);
    let line = redacted.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() > MAX_LABEL {
        let mut cut: String = line.chars().take(MAX_LABEL - 1).collect();
        cut.push('…');
        cut
    } else {
        line
    }
}

/// Fans activity events out to every open stream. AppState holds one as
/// `activity`.
#[derive(Clone)]
pub struct ActivityHub {
    tx: broadcast::Sender<ActivityEvent>,
    /// Workspace names for the ingest route. A busy session posts several
    /// events a second, and the name only labels a node.
    names: Arc<Mutex<HashMap<Uuid, (String, Instant)>>>,
    pub sessions: SessionBoard,
}

impl Default for ActivityHub {
    fn default() -> Self {
        Self {
            tx: broadcast::channel(MAX_STREAM_QUEUE).0,
            names: Arc::default(),
            sessions: SessionBoard::default(),
        }
    }
}

impl ActivityHub {
    /// Sends an event to every open stream. Never fails: with nobody
    /// listening the event is dropped.
    pub fn publish(&self, event: ActivityEvent) {
        let _ = self.tx.send(event);
    }

    /// A stream of events published from now on. Dropping it unsubscribes.
    pub fn subscribe(&self) -> broadcast::Receiver<ActivityEvent> {
        self.tx.subscribe()
    }

    /// True while any page is watching. Publishers check it before building
    /// an event, so activity costs nothing while the page is closed.
    pub fn has_subscribers(&self) -> bool {
        self.tx.receiver_count() > 0
    }

    /// Reports a step of Yarvis's own work, at no cost while nobody watches.
    pub fn report_yarvis(&self, source: &str, kind: ActivityType, label: &str) {
        if !self.has_subscribers() {
            return;
        }
        self.publish(ActivityEvent {
            origin: ActivityOrigin::Yarvis,
            kind,
            source: clip_label(source),
            label: clip_label(label),
        });
    }

    pub(super) fn cached_name(&self, workspace_id: Uuid) -> Option<String> {
        let names = self.names.lock().expect("activity names lock");
        names
            .get(&workspace_id)
            .filter(|(_, at)| at.elapsed() < NAME_TTL)
            .map(|(name, _)| name.clone())
    }

    pub(super) fn remember_name(&self, workspace_id: Uuid, name: String) {
        let mut names = self.names.lock().expect("activity names lock");
        names.retain(|_, (_, at)| at.elapsed() < NAME_TTL);
        names.insert(workspace_id, (name, Instant::now()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_log_to_one_short_line() {
        assert_eq!(clip_label("a\n  b"), "a b");
        let long = clip_label(&"x".repeat(200));
        assert_eq!(long.chars().count(), 64);
        assert!(long.ends_with('…'));
    }

    #[test]
    fn masks_a_secret_shaped_value_in_a_command() {
        assert!(
            !clip_label("curl -H 'Authorization: Bearer sk-ant-api03-abcdefghijklmnopqrstuvwxyz'")
                .contains("abcdefghijklmnopqrstuvwxyz")
        );
    }

    #[test]
    fn still_reaches_the_other_pages_when_one_has_gone() {
        let hub = ActivityHub::default();
        let gone = hub.subscribe();
        let mut seen = hub.subscribe();
        drop(gone);
        hub.report_yarvis("chat", ActivityType::Done, "turn complete");
        assert_eq!(
            seen.try_recv().unwrap(),
            ActivityEvent {
                origin: ActivityOrigin::Yarvis,
                kind: ActivityType::Done,
                source: "chat".into(),
                label: "turn complete".into(),
            }
        );
    }

    #[test]
    fn serializes_as_the_page_reads_it() {
        let event = ActivityEvent {
            origin: ActivityOrigin::Claude,
            kind: ActivityType::SubagentDone,
            source: "ws".into(),
            label: "subagent done".into(),
        };
        assert_eq!(
            serde_json::to_value(&event).unwrap(),
            serde_json::json!({ "origin": "claude", "type": "subagent_done", "source": "ws", "label": "subagent done" })
        );
    }
}
