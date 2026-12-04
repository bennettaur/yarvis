//! What the server does once it is listening: the work that runs before and
//! after the app's migrations, in the order the sidecar ran it, and how far
//! it has got.

use std::sync::Arc;

use tokio::sync::watch;

/// How far startup has got. AppState holds one as `readiness`, and
/// `/api/sidecar/health` reports it.
#[derive(Clone)]
pub struct Readiness {
    tx: Arc<watch::Sender<Phase>>,
}

impl Default for Readiness {
    fn default() -> Self {
        Self {
            tx: Arc::new(watch::Sender::new(Phase::Migrating)),
        }
    }
}

impl Readiness {
    pub fn set(&self, phase: Phase) {
        self.tx.send_replace(phase);
    }

    pub fn phase(&self) -> Phase {
        self.tx.borrow().clone()
    }

    /// Wakes on every change, for a caller that waits for `Ready`.
    pub fn subscribe(&self) -> watch::Receiver<Phase> {
        self.tx.subscribe()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    Migrating,
    Ready,
    /// The text is redacted before it is set.
    Error(String),
}
