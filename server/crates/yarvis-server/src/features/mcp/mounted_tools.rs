//! Tools a chat session mounted with `mount_tools`, per session, until they
//! expire. AppState holds one as `mounted_tools`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const MOUNT_TTL: Duration = Duration::from_secs(30 * 60);

#[derive(Clone, Default)]
pub struct MountedTools {
    #[allow(dead_code)]
    inner: Arc<Mutex<HashMap<String, HashMap<String, Instant>>>>,
}

impl MountedTools {
    pub fn mount(&self, _session_id: &str, _ids: &[String]) {
        unimplemented!("mcp: MountedTools::mount")
    }

    pub fn unmount(&self, _session_id: &str, _ids: &[String]) {
        unimplemented!("mcp: MountedTools::unmount")
    }

    pub fn unmount_all(&self, _session_id: &str) {
        unimplemented!("mcp: MountedTools::unmount_all")
    }

    /// Unexpired ids for the session, pruning expired ones.
    pub fn active(&self, _session_id: &str) -> Vec<String> {
        unimplemented!("mcp: MountedTools::active")
    }
}
