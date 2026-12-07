//! Tool calls waiting for the user to approve or deny them. AppState holds
//! one hub as `tool_approvals`; `AppState.approvals` is the server's own
//! approvals for core actions, a different thing.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

/// How long a call waits for the user before it counts as denied.
pub const APPROVAL_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// Waiting tool calls, keyed by the model's globally unique tool-call id.
/// A decision that lands before its waiter registers is kept in
/// `predecided`, since the approval event and the tool's execute race.
#[derive(Clone, Default)]
pub struct ToolApprovals {
    inner: Arc<Mutex<Inner>>,
}

#[derive(Default)]
struct Inner {
    pending: HashMap<String, oneshot::Sender<bool>>,
    predecided: HashMap<String, bool>,
}

/// Takes the waiter out of `pending` when `wait` returns by any path, so a
/// timed-out or cancelled call doesn't leave its sender behind.
struct PendingGuard<'a> {
    approvals: &'a ToolApprovals,
    tool_call_id: &'a str,
}

impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        self.approvals.lock().pending.remove(self.tool_call_id);
    }
}

impl ToolApprovals {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        // The map stays consistent through a panic elsewhere: every write is
        // a single insert or remove.
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Waits for the user's answer. False (deny) on timeout or when `cancel`
    /// fires, so a tool never holds the turn forever.
    pub async fn wait(
        &self,
        tool_call_id: &str,
        cancel: &CancellationToken,
        timeout: Duration,
    ) -> bool {
        let rx = {
            let mut inner = self.lock();
            if let Some(decided) = inner.predecided.remove(tool_call_id) {
                return decided;
            }
            let (tx, rx) = oneshot::channel();
            inner.pending.insert(tool_call_id.to_string(), tx);
            rx
        };
        let _guard = PendingGuard {
            approvals: self,
            tool_call_id,
        };
        tokio::select! {
            decided = rx => decided.unwrap_or(false),
            _ = cancel.cancelled() => false,
            _ = tokio::time::sleep(timeout) => false,
        }
    }

    /// Records the answer. True when a call was waiting; otherwise the
    /// answer is kept for a `wait` that is about to start.
    pub fn resolve(&self, tool_call_id: &str, approved: bool) -> bool {
        let mut inner = self.lock();
        match inner.pending.remove(tool_call_id) {
            Some(waiter) => {
                // A waiter that gave up between the lookup and the send
                // already counted the call as denied.
                let _ = waiter.send(approved);
                true
            }
            None => {
                inner.predecided.insert(tool_call_id.to_string(), approved);
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn resolves_a_waiting_approval() {
        let approvals = ToolApprovals::default();
        let cancel = CancellationToken::new();
        let waiting = {
            let approvals = approvals.clone();
            let cancel = cancel.clone();
            tokio::spawn(async move { approvals.wait("c1", &cancel, Duration::from_secs(1)).await })
        };
        // Lets the waiter register before the answer lands.
        while approvals.lock().pending.is_empty() {
            tokio::task::yield_now().await;
        }
        assert!(approvals.resolve("c1", true));
        assert!(waiting.await.unwrap());
    }

    #[tokio::test]
    async fn remembers_a_decision_that_arrives_before_the_waiter() {
        let approvals = ToolApprovals::default();
        assert!(!approvals.resolve("c2", true));
        let cancel = CancellationToken::new();
        assert!(approvals.wait("c2", &cancel, Duration::from_secs(1)).await);
    }

    #[tokio::test]
    async fn denies_on_timeout() {
        let approvals = ToolApprovals::default();
        let cancel = CancellationToken::new();
        assert!(
            !approvals
                .wait("c3", &cancel, Duration::from_millis(10))
                .await
        );
        assert!(approvals.lock().pending.is_empty());
    }

    #[tokio::test]
    async fn denies_when_the_request_is_aborted() {
        let approvals = ToolApprovals::default();
        let cancel = CancellationToken::new();
        cancel.cancel();
        assert!(!approvals.wait("c4", &cancel, Duration::from_secs(5)).await);
        assert!(approvals.lock().pending.is_empty());
    }
}
