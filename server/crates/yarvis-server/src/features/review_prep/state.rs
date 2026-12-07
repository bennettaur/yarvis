use std::sync::Arc;

use super::deps::PrepHooks;
use super::service::Prep;
use super::updates::Updates;

/// The prep lock and queue, the PR-update alerts in flight, and a test's hooks.
#[derive(Clone, Default)]
pub struct State {
    pub prep: Prep,
    pub updates: Updates,
    /// A test's provider and settings; `None` uses the real ones.
    pub hooks: Option<Arc<dyn PrepHooks>>,
}

impl State {
    /// The same state with `hooks` in place of the real provider and
    /// settings. For tests.
    pub fn with_hooks(mut self, hooks: Arc<dyn PrepHooks>) -> Self {
        self.hooks = Some(hooks);
        self
    }
}
