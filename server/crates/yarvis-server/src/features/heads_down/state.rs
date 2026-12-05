use std::sync::Arc;

use super::hub::HeadsDownHub;
use super::routines::Routines;
use super::wake::Handles;

/// The pass stream's hub, the handles that wake or stop the loop, and the
/// routine catalogue the page, the chat tools and the passes share.
#[derive(Clone, Default)]
pub struct State {
    pub hub: HeadsDownHub,
    pub routines: Routines,
    handles: Arc<Handles>,
}

impl State {
    pub(super) fn handles(&self) -> &Handles {
        &self.handles
    }
}
