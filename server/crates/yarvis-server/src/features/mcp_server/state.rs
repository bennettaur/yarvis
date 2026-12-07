use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Most long `ask_user` waits held at once, overall and for one session. Each
/// holds a connection, and an agent looping on `wait_for_answer` could
/// otherwise open them until the server runs out. Past either cap a call takes
/// the short wait.
pub const MAX_LONG_WAITS: usize = 32;
pub const MAX_LONG_WAITS_PER_SESSION: usize = 4;

/// The long `ask_user` waits running now.
#[derive(Clone, Default)]
pub struct State {
    long_waits: Arc<Mutex<LongWaits>>,
}

#[derive(Default)]
struct LongWaits {
    /// By asking session; sessionless clients share "".
    by_session: HashMap<String, usize>,
    total: usize,
}

impl State {
    fn waits(&self) -> std::sync::MutexGuard<'_, LongWaits> {
        self.long_waits.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A slot for one long wait by `session`, or `None` past either cap. The
    /// slot frees when the permit drops.
    pub fn try_long_wait(&self, session: &str) -> Option<LongWaitPermit> {
        let mut waits = self.waits();
        let held = waits.by_session.get(session).copied().unwrap_or(0);
        if waits.total >= MAX_LONG_WAITS || held >= MAX_LONG_WAITS_PER_SESSION {
            return None;
        }
        waits.total += 1;
        waits.by_session.insert(session.to_string(), held + 1);
        Some(LongWaitPermit {
            state: self.clone(),
            session: session.to_string(),
        })
    }
}

pub struct LongWaitPermit {
    state: State,
    session: String,
}

impl Drop for LongWaitPermit {
    fn drop(&mut self) {
        let mut waits = self.state.waits();
        waits.total -= 1;
        let left = waits.by_session.get(&self.session).copied().unwrap_or(1) - 1;
        if left > 0 {
            waits.by_session.insert(self.session.clone(), left);
        } else {
            waits.by_session.remove(&self.session);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caps_long_waits_per_session_and_frees_a_slot_when_one_ends() {
        let state = State::default();
        let held: Vec<_> = (0..MAX_LONG_WAITS_PER_SESSION)
            .map(|_| state.try_long_wait("ws:a").unwrap())
            .collect();
        assert!(state.try_long_wait("ws:a").is_none());
        // Another session still gets one.
        assert!(state.try_long_wait("ws:b").is_some());
        drop(held);
        assert!(state.try_long_wait("ws:a").is_some());
        assert!(state.waits().by_session.is_empty());
    }

    #[test]
    fn caps_long_waits_overall() {
        let state = State::default();
        let held: Vec<_> = (0..MAX_LONG_WAITS)
            .map(|i| state.try_long_wait(&format!("s{i}")).unwrap())
            .collect();
        assert!(state.try_long_wait("another").is_none());
        drop(held);
        assert_eq!(state.waits().total, 0);
    }
}
