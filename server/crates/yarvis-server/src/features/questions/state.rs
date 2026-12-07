//! Tool calls blocked on an answer, by question id.
//!
//! Process-local, like the attention hub's fan-out: the instance that served
//! `ask_user` holds the call, and a reply that lands on another instance is
//! still read from the database when the wait ends. The database holds the
//! answers; this only wakes waiters early.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tokio::sync::Notify;
use uuid::Uuid;

#[derive(Clone, Default)]
pub struct State {
    waiters: Arc<Mutex<HashMap<Uuid, Waiters>>>,
}

struct Waiters {
    notify: Arc<Notify>,
    count: usize,
}

/// One registered wait. Dropping it deregisters, so a call that ends early
/// (timeout, cancelled turn, closed connection) leaves nothing behind.
pub struct Waiter {
    state: State,
    id: Uuid,
    notify: Arc<Notify>,
}

impl Waiter {
    pub fn notify(&self) -> &Notify {
        &self.notify
    }
}

impl Drop for Waiter {
    fn drop(&mut self) {
        let mut waiters = self.state.waiters.lock().expect("questions lock");
        if let Some(entry) = waiters.get_mut(&self.id)
            && Arc::ptr_eq(&entry.notify, &self.notify)
        {
            entry.count -= 1;
            if entry.count == 0 {
                waiters.remove(&self.id);
            }
        }
    }
}

impl State {
    /// Registers a wait on question `id`.
    pub fn register(&self, id: Uuid) -> Waiter {
        let mut waiters = self.waiters.lock().expect("questions lock");
        let entry = waiters.entry(id).or_insert_with(|| Waiters {
            notify: Arc::new(Notify::new()),
            count: 0,
        });
        entry.count += 1;
        Waiter {
            state: self.clone(),
            id,
            notify: entry.notify.clone(),
        }
    }

    /// Wakes every call waiting on question `id`.
    pub fn wake(&self, id: Uuid) {
        let entry = self.waiters.lock().expect("questions lock").remove(&id);
        if let Some(entry) = entry {
            entry.notify.notify_waiters();
        }
    }

    /// Whether any call is still waiting on question `id`.
    pub fn has_waiter(&self, id: Uuid) -> bool {
        self.waiters
            .lock()
            .expect("questions lock")
            .contains_key(&id)
    }
}
