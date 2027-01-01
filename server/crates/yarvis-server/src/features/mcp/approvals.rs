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

/// Tool calls waiting for an answer, keyed by approval id. The wrapper makes a
/// new id for every request, so a late or repeated answer can't reach another
/// call: some providers use the same tool call id again.
#[derive(Clone, Default)]
pub struct ToolApprovals {
    waiting: Arc<Mutex<HashMap<String, Waiting>>>,
}

struct Waiting {
    /// `None` once answered.
    answer: Option<oneshot::Sender<bool>>,
    /// `None` once `wait` has taken it.
    answered: Option<oneshot::Receiver<bool>>,
}

impl Waiting {
    fn new() -> Self {
        let (tx, rx) = oneshot::channel();
        Self {
            answer: Some(tx),
            answered: Some(rx),
        }
    }
}

/// Forgets the call when `wait` returns by any path, so a timed-out or
/// cancelled one can't be answered.
struct WaitingGuard<'a> {
    approvals: &'a ToolApprovals,
    approval_id: &'a str,
}

impl Drop for WaitingGuard<'_> {
    fn drop(&mut self) {
        self.approvals.lock().remove(self.approval_id);
    }
}

impl ToolApprovals {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Waiting>> {
        // The map stays consistent through a panic elsewhere: every write is
        // a single step.
        self.waiting.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Lets `approval_id` be answered. Called before the user is asked, since
    /// their answer can arrive before `wait` starts.
    pub fn expect(&self, approval_id: &str) {
        self.lock().insert(approval_id.to_string(), Waiting::new());
    }

    /// Waits for the user's answer to a call `expect` was told about. False
    /// (deny) on timeout or when `cancel` fires, so a tool never holds the
    /// turn forever.
    pub async fn wait(
        &self,
        approval_id: &str,
        cancel: &CancellationToken,
        timeout: Duration,
    ) -> bool {
        let answered = self
            .lock()
            .get_mut(approval_id)
            .and_then(|waiting| waiting.answered.take());
        let Some(answered) = answered else {
            return false;
        };
        let _guard = WaitingGuard {
            approvals: self,
            approval_id,
        };
        tokio::select! {
            decided = answered => decided.unwrap_or(false),
            _ = cancel.cancelled() => false,
            _ = tokio::time::sleep(timeout) => {
                tracing::warn!(
                    "[approvals] nobody answered {approval_id} within {}s, so it counts as denied",
                    timeout.as_secs()
                );
                false
            }
        }
    }

    /// Records the answer. False when the call isn't waiting for one: it was
    /// already answered, it timed out or its turn ended.
    pub fn resolve(&self, approval_id: &str, approved: bool) -> bool {
        let answer = self
            .lock()
            .get_mut(approval_id)
            .and_then(|waiting| waiting.answer.take());
        let delivered = answer.is_some_and(|answer| answer.send(approved).is_ok());
        if !delivered {
            tracing::warn!("[approvals] {approval_id:?} was answered but isn't waiting");
        }
        delivered
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LONG: Duration = Duration::from_secs(5);

    #[tokio::test]
    async fn resolves_a_waiting_approval() {
        let approvals = ToolApprovals::default();
        let cancel = CancellationToken::new();
        approvals.expect("a1");
        let (approved, delivered) = tokio::join!(approvals.wait("a1", &cancel, LONG), async {
            approvals.resolve("a1", true)
        });
        assert!(delivered);
        assert!(approved);
    }

    #[tokio::test]
    async fn keeps_an_answer_that_arrives_before_the_wait_starts() {
        let approvals = ToolApprovals::default();
        approvals.expect("a2");
        assert!(approvals.resolve("a2", true));
        assert!(approvals.wait("a2", &CancellationToken::new(), LONG).await);
    }

    #[tokio::test]
    async fn an_answer_to_a_call_that_isnt_waiting_is_dropped() {
        let approvals = ToolApprovals::default();
        let cancel = CancellationToken::new();
        assert!(!approvals.resolve("a3", true));
        approvals.expect("a3");
        assert!(approvals.resolve("a3", false));
        assert!(!approvals.resolve("a3", true), "the first answer stands");
        assert!(!approvals.wait("a3", &cancel, LONG).await);
        assert!(!approvals.resolve("a3", true));
        assert!(approvals.lock().is_empty());
    }

    #[tokio::test]
    async fn denies_on_timeout() {
        let approvals = ToolApprovals::default();
        let cancel = CancellationToken::new();
        approvals.expect("a4");
        assert!(
            !approvals
                .wait("a4", &cancel, Duration::from_millis(10))
                .await
        );
        assert!(!approvals.resolve("a4", true));
        assert!(approvals.lock().is_empty());
    }

    #[tokio::test]
    async fn denies_when_the_request_is_aborted() {
        let approvals = ToolApprovals::default();
        let cancel = CancellationToken::new();
        cancel.cancel();
        approvals.expect("a5");
        assert!(!approvals.wait("a5", &cancel, LONG).await);
        assert!(approvals.lock().is_empty());
    }
}
