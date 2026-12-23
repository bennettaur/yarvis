//! Which chats have a turn running in this server. Another server sharing the
//! database can't see them, so it can delete a chat this one is replying in;
//! the turn then fails to save its reply.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use uuid::Uuid;

/// Counts turns per chat, since two clients can each run one in the same chat.
#[derive(Clone, Default)]
pub struct RunningTurns {
    counts: Arc<Mutex<HashMap<Uuid, usize>>>,
}

impl RunningTurns {
    fn lock(&self) -> MutexGuard<'_, HashMap<Uuid, usize>> {
        // The map stays consistent through a panic elsewhere: every write is
        // a single insert, update or remove.
        self.counts.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Counts a turn as running until the guard is dropped.
    pub fn start(&self, session_id: Uuid) -> RunningTurn {
        *self.lock().entry(session_id).or_default() += 1;
        RunningTurn {
            turns: self.clone(),
            session_id,
        }
    }

    pub fn is_running(&self, session_id: Uuid) -> bool {
        self.lock().contains_key(&session_id)
    }
}

pub struct RunningTurn {
    turns: RunningTurns,
    session_id: Uuid,
}

impl Drop for RunningTurn {
    fn drop(&mut self) {
        let mut counts = self.turns.lock();
        if let Some(count) = counts.get_mut(&self.session_id) {
            *count -= 1;
            if *count == 0 {
                counts.remove(&self.session_id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chat_is_running_until_its_last_turn_ends() {
        let turns = RunningTurns::default();
        let (chat, other) = (Uuid::new_v4(), Uuid::new_v4());
        let first = turns.start(chat);
        let second = turns.start(chat);
        drop(first);
        assert!(turns.is_running(chat));
        assert!(!turns.is_running(other));
        drop(second);
        assert!(!turns.is_running(chat));
    }
}
