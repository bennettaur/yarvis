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
    #[allow(dead_code)]
    inner: Arc<Mutex<Inner>>,
}

#[derive(Default)]
struct Inner {
    #[allow(dead_code)]
    pending: HashMap<String, oneshot::Sender<bool>>,
    #[allow(dead_code)]
    predecided: HashMap<String, bool>,
}

impl ToolApprovals {
    /// Waits for the user's answer. False (deny) on timeout or when `cancel`
    /// fires, so a tool never holds the turn forever.
    pub async fn wait(
        &self,
        _tool_call_id: &str,
        _cancel: &CancellationToken,
        _timeout: Duration,
    ) -> bool {
        unimplemented!("mcp: ToolApprovals::wait")
    }

    /// Records the answer. True when a call was waiting; otherwise the
    /// answer is kept for a `wait` that is about to start.
    pub fn resolve(&self, _tool_call_id: &str, _approved: bool) -> bool {
        unimplemented!("mcp: ToolApprovals::resolve")
    }
}
