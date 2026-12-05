use std::sync::Arc;

use super::hub::HeadsDownHub;
use super::wake::Handles;

/// The pass stream's hub and the handles that wake or stop the loop.
#[derive(Clone, Default)]
pub struct State {
    pub hub: HeadsDownHub,
    handles: Arc<Handles>,
}

impl State {
    pub(super) fn handles(&self) -> &Handles {
        &self.handles
    }
}
