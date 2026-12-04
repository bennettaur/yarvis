//! A lock per key: work under one key runs one at a time, in the order it
//! asked, while different keys run freely. Ported from `lib/keyedLock.ts`.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};

use tokio::sync::OwnedMutexGuard;

type Locks = Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>;

/// An entry is dropped when its last holder and waiter are gone, so the map
/// holds only keys in use. A failed or panicked run releases its key like a
/// finished one, since the guard is released on drop.
#[derive(Clone, Default)]
pub struct KeyedLock {
    locks: Locks,
}

/// Holds one key until dropped.
pub struct KeyedLockGuard {
    guard: Option<OwnedMutexGuard<()>>,
    key: String,
    locks: Locks,
}

impl KeyedLock {
    pub fn new() -> Self {
        Self::default()
    }

    /// Waits for `key`, first come first served (tokio's mutex is fair).
    pub async fn lock(&self, key: &str) -> KeyedLockGuard {
        let entry = self
            .locks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(key.to_string())
            .or_default()
            .clone();
        KeyedLockGuard {
            guard: Some(entry.lock_owned().await),
            key: key.to_string(),
            locks: self.locks.clone(),
        }
    }

    /// Runs `work` while holding `key`.
    pub async fn run<T>(&self, key: &str, work: impl Future<Output = T>) -> T {
        let _guard = self.lock(key).await;
        work.await
    }

    /// How many keys have a holder or a waiter. For tests.
    pub fn len(&self) -> usize {
        self.locks.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl Drop for KeyedLockGuard {
    fn drop(&mut self) {
        // Released before the count check, so this guard's own reference to
        // the entry is gone by then.
        self.guard.take();
        let mut locks = self.locks.lock().unwrap_or_else(|e| e.into_inner());
        // Only the map's own reference left: nobody holds or waits on the key.
        // Waiters clone the entry under this same map lock, so none can
        // appear between the check and the removal.
        if locks
            .get(&self.key)
            .is_some_and(|entry| Arc::strong_count(entry) == 1)
        {
            locks.remove(&self.key);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[tokio::test]
    async fn runs_work_under_one_key_in_order_and_other_keys_alongside() {
        let lock = KeyedLock::new();
        let order = Arc::new(Mutex::new(Vec::<String>::new()));
        let step = |name: &'static str, ms: u64| {
            let order = order.clone();
            async move {
                order.lock().unwrap().push(format!("{name} start"));
                tokio::time::sleep(Duration::from_millis(ms)).await;
                order.lock().unwrap().push(format!("{name} end"));
                name
            }
        };
        let results = tokio::join!(
            lock.run("a", step("a1", 20)),
            lock.run("a", step("a2", 1)),
            lock.run("b", step("b1", 1)),
        );
        assert_eq!(results, ("a1", "a2", "b1"));
        let order = order.lock().unwrap().clone();
        let at = |s: &str| order.iter().position(|o| o == s).unwrap();
        assert!(at("a2 start") > at("a1 end"));
        assert!(at("b1 end") < at("a1 end"));
        assert!(lock.is_empty());
    }

    #[tokio::test]
    async fn keeps_going_after_a_failure() {
        let lock = KeyedLock::new();
        let failed: Result<(), &str> = lock.run("a", async { Err("boom") }).await;
        assert_eq!(failed, Err("boom"));
        assert_eq!(lock.run("a", async { "next" }).await, "next");
    }

    #[tokio::test]
    async fn keeps_going_after_a_panic() {
        let lock = KeyedLock::new();
        let held = lock.clone();
        let panicked = tokio::spawn(async move {
            held.run("a", async { panic!("boom") }).await;
        })
        .await;
        assert!(panicked.is_err());
        assert_eq!(lock.run("a", async { "next" }).await, "next");
        assert!(lock.is_empty());
    }

    #[tokio::test]
    async fn keeps_an_entry_while_someone_waits_on_it() {
        let lock = KeyedLock::new();
        let first = lock.lock("a").await;
        let waiter = {
            let lock = lock.clone();
            tokio::spawn(async move { lock.run("a", async { "second" }).await })
        };
        tokio::task::yield_now().await;
        drop(first);
        assert_eq!(waiter.await.unwrap(), "second");
        assert!(lock.is_empty());
    }
}
