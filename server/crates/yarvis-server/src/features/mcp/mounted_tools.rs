//! Tools a chat session mounted with `mount_tools`, per session, until they
//! expire. AppState holds one as `mounted_tools`. In memory, so a restart
//! clears every session's working set.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// A tool that goes unused this long leaves the model's context.
pub const MOUNT_TTL: Duration = Duration::from_secs(30 * 60);

#[derive(Default)]
struct Mounts {
    /// Registry ids (`builtin:<name>` or `mcp:<serverId>:<toolName>`) by
    /// session, with when each was mounted or last used.
    sessions: HashMap<String, HashMap<String, Instant>>,
    /// Sessions whose tools don't expire.
    held: HashSet<String>,
}

#[derive(Clone, Default)]
pub struct MountedTools {
    inner: Arc<Mutex<Mounts>>,
}

/// Keeps a session's tools mounted until it is dropped, which unmounts them all.
pub struct HeldMounts {
    mounted: MountedTools,
    session_id: String,
}

impl Drop for HeldMounts {
    fn drop(&mut self) {
        let mut mounts = self.mounted.lock();
        mounts.held.remove(&self.session_id);
        mounts.sessions.remove(&self.session_id);
    }
}

impl MountedTools {
    fn lock(&self) -> MutexGuard<'_, Mounts> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// For a run with an end of its own, such as a heads-down pass, which can
    /// outlast [`MOUNT_TTL`] between uses of a tool.
    pub fn hold(&self, session_id: &str) -> HeldMounts {
        self.lock().held.insert(session_id.to_string());
        HeldMounts {
            mounted: self.clone(),
            session_id: session_id.to_string(),
        }
    }

    pub fn mount(&self, session_id: &str, ids: &[String]) {
        self.mount_at(session_id, ids, Instant::now());
    }

    pub(super) fn mount_at(&self, session_id: &str, ids: &[String], now: Instant) {
        let mut mounts = self.lock();
        let bucket = mounts.sessions.entry(session_id.to_string()).or_default();
        for id in ids {
            bucket.insert(id.clone(), now);
        }
    }

    /// Restarts a mounted tool's timer. Nothing for a tool that isn't mounted.
    pub fn refresh(&self, session_id: &str, id: &str) {
        if let Some(at) = self
            .lock()
            .sessions
            .get_mut(session_id)
            .and_then(|bucket| bucket.get_mut(id))
        {
            *at = Instant::now();
        }
    }

    pub fn unmount(&self, session_id: &str, ids: &[String]) {
        let mut mounts = self.lock();
        let Some(bucket) = mounts.sessions.get_mut(session_id) else {
            return;
        };
        for id in ids {
            bucket.remove(id);
        }
        if bucket.is_empty() {
            mounts.sessions.remove(session_id);
        }
    }

    pub fn unmount_all(&self, session_id: &str) {
        self.lock().sessions.remove(session_id);
    }

    /// Unexpired ids for the session, pruning expired ones.
    pub fn active(&self, session_id: &str) -> Vec<String> {
        self.active_at(session_id, Instant::now())
    }

    /// [`active`](Self::active) as of `now`.
    pub fn active_at(&self, session_id: &str, now: Instant) -> Vec<String> {
        let mut mounts = self.lock();
        let held = mounts.held.contains(session_id);
        let Some(bucket) = mounts.sessions.get_mut(session_id) else {
            return Vec::new();
        };
        if !held {
            bucket.retain(|_, at| now.saturating_duration_since(*at) <= MOUNT_TTL);
        }
        let ids: Vec<String> = bucket.keys().cloned().collect();
        if bucket.is_empty() {
            mounts.sessions.remove(session_id);
        }
        ids
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn sorted(mut v: Vec<String>) -> Vec<String> {
        v.sort();
        v
    }

    #[test]
    fn mounts_and_lists_active_tool_ids() {
        let mounted = MountedTools::default();
        mounted.mount("s1", &ids(&["mcp:a:x", "builtin:remember"]));
        assert_eq!(
            sorted(mounted.active("s1")),
            ids(&["builtin:remember", "mcp:a:x"])
        );
    }

    #[test]
    fn unmounts_specific_ids() {
        let mounted = MountedTools::default();
        mounted.mount("s2", &ids(&["a", "b"]));
        mounted.unmount("s2", &ids(&["a"]));
        assert_eq!(mounted.active("s2"), ids(&["b"]));
    }

    #[test]
    fn unmounts_everything_with_unmount_all() {
        let mounted = MountedTools::default();
        mounted.mount("s3", &ids(&["a", "b"]));
        mounted.unmount_all("s3");
        assert!(mounted.active("s3").is_empty());
    }

    #[test]
    fn expires_entries_past_the_ttl() {
        let mounted = MountedTools::default();
        let start = Instant::now();
        mounted.mount_at("s4", &ids(&["a"]), start);
        assert_eq!(mounted.active_at("s4", start), ids(&["a"]));
        assert!(
            mounted
                .active_at("s4", start + MOUNT_TTL + Duration::from_millis(1))
                .is_empty()
        );
    }

    #[test]
    fn keeps_a_held_sessions_tools_past_the_ttl_until_the_hold_ends() {
        let mounted = MountedTools::default();
        let start = Instant::now();
        let held = mounted.hold("s5");
        mounted.mount_at("s5", &ids(&["a"]), start);
        let later = start + MOUNT_TTL * 8;
        assert_eq!(mounted.active_at("s5", later), ids(&["a"]));

        // Unmounting is the model's to do; it doesn't end the hold.
        mounted.unmount_all("s5");
        mounted.mount_at("s5", &ids(&["b"]), start);
        assert_eq!(mounted.active_at("s5", later), ids(&["b"]));

        drop(held);
        assert!(mounted.active_at("s5", start).is_empty());
        mounted.mount_at("s5", &ids(&["c"]), start);
        assert!(mounted.active_at("s5", later).is_empty());
    }
}
