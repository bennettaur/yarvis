//! Tools a chat session mounted with `mount_tools`, per session, until they
//! expire. AppState holds one as `mounted_tools`. In memory, so a restart
//! clears every session's working set.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// A forgotten tool leaves the model's context after this long.
pub const MOUNT_TTL: Duration = Duration::from_secs(30 * 60);

/// Registry ids (`builtin:<name>` or `mcp:<serverId>:<toolName>`) by session,
/// with when each was mounted.
#[derive(Clone, Default)]
pub struct MountedTools {
    inner: Arc<Mutex<HashMap<String, HashMap<String, Instant>>>>,
}

impl MountedTools {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, HashMap<String, Instant>>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn mount(&self, session_id: &str, ids: &[String]) {
        self.mount_at(session_id, ids, Instant::now());
    }

    fn mount_at(&self, session_id: &str, ids: &[String], now: Instant) {
        let mut sessions = self.lock();
        let bucket = sessions.entry(session_id.to_string()).or_default();
        for id in ids {
            bucket.insert(id.clone(), now);
        }
    }

    pub fn unmount(&self, session_id: &str, ids: &[String]) {
        let mut sessions = self.lock();
        let Some(bucket) = sessions.get_mut(session_id) else {
            return;
        };
        for id in ids {
            bucket.remove(id);
        }
        if bucket.is_empty() {
            sessions.remove(session_id);
        }
    }

    pub fn unmount_all(&self, session_id: &str) {
        self.lock().remove(session_id);
    }

    /// Unexpired ids for the session, pruning expired ones.
    pub fn active(&self, session_id: &str) -> Vec<String> {
        self.active_at(session_id, Instant::now())
    }

    fn active_at(&self, session_id: &str, now: Instant) -> Vec<String> {
        let mut sessions = self.lock();
        let Some(bucket) = sessions.get_mut(session_id) else {
            return Vec::new();
        };
        bucket.retain(|_, at| now.saturating_duration_since(*at) <= MOUNT_TTL);
        let ids: Vec<String> = bucket.keys().cloned().collect();
        if bucket.is_empty() {
            sessions.remove(session_id);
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
}
