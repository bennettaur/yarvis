//! Live updates from heads-down mode for the Heads down page: what a pass is
//! doing as it does it, and when something changes that the page shows.
//! Per process, like the sidecar's; the database holds the record, and a page
//! that missed an update re-reads it.
//! Ported from `sidecar/src/headsDown/hub.ts`.

use std::sync::Arc;

use serde::Serialize;
use tokio::sync::broadcast;

use crate::features::chat::agent::AgentEvent;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(
    tag = "type",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum HeadsDownStreamEvent {
    PassStarted {
        pass_id: String,
    },
    PassEvent {
        pass_id: String,
        event: AgentEvent,
    },
    /// The provider failed the pass on a bad moment, and it tries again at `retry_at`.
    PassRetrying {
        pass_id: String,
        retry_at: String,
    },
    PassFinished {
        pass_id: String,
        sleep_minutes: i64,
        next_pass_at: String,
    },
    /// A question or answer, a message, or the run starting or stopping.
    Changed,
    Ping,
}

/// Events a page may fall behind by. Past it the oldest are dropped, so a
/// stalled page can't grow the queue without limit.
const STREAM_BUFFER: usize = 500;

#[derive(Clone)]
pub struct HeadsDownHub {
    tx: broadcast::Sender<Arc<HeadsDownStreamEvent>>,
}

impl Default for HeadsDownHub {
    fn default() -> Self {
        Self {
            tx: broadcast::channel(STREAM_BUFFER).0,
        }
    }
}

impl HeadsDownHub {
    /// Fans an event out to every open stream. Never fails: with no page
    /// open, nobody hears it.
    pub fn publish(&self, event: HeadsDownStreamEvent) {
        let _ = self.tx.send(Arc::new(event));
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Arc<HeadsDownStreamEvent>> {
        self.tx.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn writes_events_as_the_sidecar_did() {
        let finished = HeadsDownStreamEvent::PassFinished {
            pass_id: "p".into(),
            sleep_minutes: 5,
            next_pass_at: "t".into(),
        };
        assert_eq!(
            serde_json::to_value(&finished).unwrap(),
            json!({ "type": "pass-finished", "passId": "p", "sleepMinutes": 5, "nextPassAt": "t" })
        );
        assert_eq!(
            serde_json::to_value(HeadsDownStreamEvent::Changed).unwrap(),
            json!({ "type": "changed" })
        );
    }
}
