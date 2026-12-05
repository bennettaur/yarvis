//! A least-recently-used cache with a size budget, for review reads. Every key
//! names commits by sha, so an entry never goes stale: a refresh reads under
//! new keys and the old entries age out.
//!
//! A value still being computed is cached as a cell its readers wait on, so
//! concurrent requests for the same thing (the file list opening while the
//! sync that computes it is still running) share one git process. A failed
//! load is dropped rather than kept, so a failure is retried next time.
//! Ported from `sidecar/src/reviewWorkspaces/cache.ts`.

use std::any::Any;
use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::sync::{Arc, Mutex};

use tokio::sync::OnceCell;

type Value = Arc<dyn Any + Send + Sync>;

struct Entry {
    cell: Arc<OnceCell<Value>>,
    /// Known once the value is loaded; until then the entry holds no budget.
    size: Option<usize>,
    /// When it was last read, for least-recently-used order.
    tick: u64,
}

#[derive(Default)]
struct Inner {
    entries: HashMap<String, Entry>,
    /// Keys by last read, oldest first.
    order: BTreeMap<u64, String>,
    used: usize,
    next_tick: u64,
}

impl Inner {
    fn touch(&mut self, key: &str) {
        let tick = self.next_tick;
        self.next_tick += 1;
        if let Some(entry) = self.entries.get_mut(key) {
            self.order.remove(&entry.tick);
            entry.tick = tick;
            self.order.insert(tick, key.to_string());
        }
    }

    fn remove(&mut self, key: &str) {
        if let Some(entry) = self.entries.remove(key) {
            self.order.remove(&entry.tick);
            self.used -= entry.size.unwrap_or(0);
        }
    }

    /// Evicts least recently used loaded entries, other than `keep`, until
    /// within `budget`.
    fn evict_for(&mut self, keep: &str, budget: usize) {
        let candidates: Vec<String> = self.order.values().cloned().collect();
        for key in candidates {
            if self.used <= budget {
                return;
            }
            let loaded = self.entries.get(&key).is_some_and(|e| e.size.is_some());
            if key != keep && loaded {
                self.remove(&key);
            }
        }
    }
}

/// Cheap to clone: clones share the entries.
#[derive(Clone)]
pub struct ShaCache {
    inner: Arc<Mutex<Inner>>,
    budget: usize,
}

impl ShaCache {
    pub fn new(budget: usize) -> Self {
        Self {
            inner: Arc::default(),
            budget,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The cached value for `key`, or `load()`'s, sized by `size_of` once it
    /// loads. A value bigger than the whole budget is returned but not kept,
    /// and evicts nothing.
    pub async fn get<T, E, F, Fut>(
        &self,
        key: &str,
        load: F,
        size_of: impl FnOnce(&T) -> usize,
    ) -> Result<Arc<T>, E>
    where
        T: Send + Sync + 'static,
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<T, E>>,
    {
        let cell = {
            let mut inner = self.lock();
            if inner.entries.contains_key(key) {
                inner.touch(key);
            } else {
                let tick = inner.next_tick;
                inner.next_tick += 1;
                inner.order.insert(tick, key.to_string());
                inner.entries.insert(
                    key.to_string(),
                    Entry {
                        cell: Arc::new(OnceCell::new()),
                        size: None,
                        tick,
                    },
                );
            }
            inner.entries[key].cell.clone()
        };

        let mut loaded_here: Option<Arc<T>> = None;
        let result = cell
            .get_or_try_init(|| async {
                let value = Arc::new(load().await?);
                loaded_here = Some(value.clone());
                Ok::<Value, E>(value)
            })
            .await;

        let value = match result {
            Ok(value) => value.clone(),
            Err(e) => {
                let mut inner = self.lock();
                if inner
                    .entries
                    .get(key)
                    .is_some_and(|entry| Arc::ptr_eq(&entry.cell, &cell))
                {
                    inner.remove(key);
                }
                return Err(e);
            }
        };

        if let Some(loaded) = &loaded_here {
            let size = size_of(loaded);
            let mut inner = self.lock();
            let ours = inner
                .entries
                .get(key)
                .is_some_and(|entry| Arc::ptr_eq(&entry.cell, &cell));
            if ours {
                if size > self.budget {
                    inner.remove(key);
                } else {
                    inner.used += size;
                    if let Some(entry) = inner.entries.get_mut(key) {
                        entry.size = Some(size);
                    }
                    inner.evict_for(key, self.budget);
                }
            }
        }

        // Every kind of read has its own key prefix, so one key never holds two types.
        Ok(value
            .downcast::<T>()
            .unwrap_or_else(|_| panic!("review cache key {key} reused for another type")))
    }

    /// Whether `key` is cached, loaded or in flight.
    pub fn has(&self, key: &str) -> bool {
        self.lock().entries.contains_key(key)
    }
}

/// A rough size for a list of strings: their characters plus per-entry overhead.
pub fn strings_size<S: AsRef<str>>(values: impl IntoIterator<Item = S>) -> usize {
    values.into_iter().map(|v| v.as_ref().len() + 32).sum()
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use super::*;

    #[allow(clippy::ptr_arg)] // `ShaCache::get` hands the sizer a `&T`, here `&String`.
    fn size(s: &String) -> usize {
        s.len()
    }

    async fn value(cache: &ShaCache, key: &str, v: &str) -> String {
        let v = v.to_string();
        cache
            .get(key, || async move { Ok::<_, Infallible>(v) }, size)
            .await
            .unwrap()
            .as_ref()
            .clone()
    }

    #[tokio::test]
    async fn shares_one_load_between_concurrent_requests() {
        let cache = ShaCache::new(100);
        let loads = AtomicUsize::new(0);
        let load = || async {
            loads.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(5)).await;
            Ok::<_, Infallible>("value".to_string())
        };
        let (a, b) = tokio::join!(cache.get("k", load, size), cache.get("k", load, size));
        assert_eq!(*a.unwrap(), "value");
        assert_eq!(*b.unwrap(), "value");
        assert_eq!(loads.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn drops_a_rejected_load_so_the_next_request_retries() {
        let cache = ShaCache::new(100);
        let failed = cache
            .get("k", || async { Err::<String, _>("boom") }, size)
            .await;
        assert_eq!(failed.unwrap_err(), "boom");
        assert!(!cache.has("k"));
        assert_eq!(value(&cache, "k", "ok").await, "ok");
    }

    #[tokio::test]
    async fn evicts_the_least_recently_used_entries_to_stay_within_budget() {
        let cache = ShaCache::new(10);
        value(&cache, "a", "aaaa").await;
        value(&cache, "b", "bbbb").await;
        // Reading `a` makes `b` the least recently used.
        assert_eq!(value(&cache, "a", "unused").await, "aaaa");
        value(&cache, "c", "cccc").await;
        assert!(cache.has("a"));
        assert!(!cache.has("b"));
        assert!(cache.has("c"));
    }

    #[tokio::test]
    async fn returns_but_doesnt_keep_a_value_bigger_than_the_budget_and_evicts_nothing_for_it() {
        let cache = ShaCache::new(10);
        value(&cache, "a", "aaaa").await;
        assert_eq!(value(&cache, "huge", &"x".repeat(50)).await.len(), 50);
        assert!(!cache.has("huge"));
        assert!(cache.has("a"));
    }
}
