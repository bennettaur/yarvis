//! Background runs per review PR (clone, refresh, setup) and the progress each
//! one streams, on the shared [`RunRegistry`]: a late viewer gets the recent
//! history replayed, any number can follow, and a slow one never holds up the
//! run. A finished run stays followable for a while so a view opened just after
//! a clone failed can still read why.
//!
//! History is bounded in size, not only in events: log output is coalesced into
//! chunks of at most [`LOG_CHUNK_CHARS`], so [`HISTORY_EVENTS`] of them hold
//! about a million characters per PR however chatty a setup script is. That is
//! the live tail; the setup log stored on the row is a separate, smaller tail
//! (`SETUP_LOG_CAP`) that outlives the run.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::features::lib::run_registry::{RunRegistry, RunRegistryOptions};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ReviewRunPhase {
    Clone,
    Refresh,
    Setup,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ReviewProgressEvent {
    Start {
        phase: ReviewRunPhase,
    },
    Log {
        text: String,
    },
    Done {
        phase: ReviewRunPhase,
        status: String,
        error: Option<String>,
    },
}

const LOG_CHUNK_CHARS: usize = 4096;
const HISTORY_EVENTS: usize = 256;
/// How long log output may sit in the buffer before it is sent anyway.
const LOG_FLUSH: Duration = Duration::from_millis(100);

/// A run in flight, as [`Progress`] tracks it.
struct LiveRun {
    serial: u64,
    done: CancellationToken,
    /// Whether it moves the PR's checkout: a clone or refresh, not a setup or test run.
    is_sync: bool,
}

type LiveRuns = HashMap<String, LiveRun>;

/// The review runs of one process. Cheap to clone: clones share the runs.
#[derive(Clone)]
pub struct Progress {
    registry: RunRegistry<ReviewProgressEvent>,
    /// Cancelled when each live run finishes; what [`Progress::when_idle`]
    /// waits on. Keyed by PR, with the run's serial so a finishing run never
    /// removes the token of the run after it.
    live: Arc<Mutex<LiveRuns>>,
    next_serial: Arc<AtomicU64>,
}

impl Default for Progress {
    fn default() -> Self {
        Self {
            registry: RunRegistry::new(RunRegistryOptions {
                history_cap: HISTORY_EVENTS,
                follower_queue_cap: 1000,
                keep_finished: Duration::from_secs(10 * 60),
                one_run_per_key: true,
            }),
            live: Arc::default(),
            next_serial: Arc::default(),
        }
    }
}

/// A claimed run: what its producer emits to, and how it ends. Clones share
/// the run, so a log callback can hold one while the producer holds another.
#[derive(Clone)]
pub struct RunHandle {
    key: String,
    progress: Progress,
    serial: u64,
    done: CancellationToken,
    buffer: Arc<Mutex<LogBuffer>>,
}

#[derive(Default)]
struct LogBuffer {
    text: String,
    flush_pending: bool,
}

impl RunHandle {
    pub fn emit(&self, event: ReviewProgressEvent) {
        let ReviewProgressEvent::Log { text } = event else {
            self.flush();
            self.progress.registry.emit(&self.key, event);
            return;
        };
        let start_timer = {
            let mut buffer = self.lock_buffer();
            buffer.text.push_str(&text);
            if buffer.text.len() >= LOG_CHUNK_CHARS {
                false
            } else if buffer.flush_pending {
                return;
            } else {
                buffer.flush_pending = true;
                true
            }
        };
        if !start_timer {
            self.flush();
            return;
        }
        let run = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(LOG_FLUSH).await;
            run.flush();
        });
    }

    /// A log line; a newline is added.
    pub fn log(&self, text: impl Into<String>) {
        let mut text = text.into();
        text.push('\n');
        self.emit(ReviewProgressEvent::Log { text });
    }

    /// Flushes any buffered log output and ends the run. Safe to call twice.
    pub fn finish(&self) {
        self.flush();
        self.progress.registry.finish(&self.key);
        {
            let mut live = self.progress.lock_live();
            if live
                .get(&self.key)
                .is_some_and(|run| run.serial == self.serial)
            {
                live.remove(&self.key);
            }
        }
        self.done.cancel();
    }

    fn flush(&self) {
        let text = {
            let mut buffer = self.lock_buffer();
            buffer.flush_pending = false;
            std::mem::take(&mut buffer.text)
        };
        for chunk in chunks(&text, LOG_CHUNK_CHARS) {
            self.progress.registry.emit(
                &self.key,
                ReviewProgressEvent::Log {
                    text: chunk.to_string(),
                },
            );
        }
    }

    fn lock_buffer(&self) -> std::sync::MutexGuard<'_, LogBuffer> {
        self.buffer.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// `text` in pieces of at most `max` bytes, cut on character boundaries.
fn chunks(text: &str, max: usize) -> impl Iterator<Item = &str> {
    let mut rest = text;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let mut cut = rest.len().min(max);
        while !rest.is_char_boundary(cut) {
            cut -= 1;
        }
        let (chunk, tail) = rest.split_at(cut);
        rest = tail;
        Some(chunk)
    })
}

impl Progress {
    fn lock_live(&self) -> std::sync::MutexGuard<'_, LiveRuns> {
        self.live.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Claims the run for `key`, or `None` when one is already in flight. The
    /// check and the claim are one step, so of two requests racing for the
    /// same PR exactly one gets the handle, which is what lets a caller claim
    /// first and only then write the state that says a run is under way.
    pub fn claim_run(&self, key: &str) -> Option<RunHandle> {
        self.claim(key, false)
    }

    fn claim(&self, key: &str, is_sync: bool) -> Option<RunHandle> {
        self.registry.start(key).ok()?;
        let done = CancellationToken::new();
        let serial = self.next_serial.fetch_add(1, Ordering::Relaxed);
        self.lock_live().insert(
            key.to_string(),
            LiveRun {
                serial,
                done: done.clone(),
                is_sync,
            },
        );
        Some(RunHandle {
            key: key.to_string(),
            progress: self.clone(),
            serial,
            done,
            buffer: Arc::default(),
        })
    }

    /// Claims the clone or refresh run for `key` and runs `work` on it in the background.
    /// False, starting nothing, when a run is already in flight. `work`
    /// reports its own outcome as a `done` event; the run ends when it
    /// returns, or panics.
    pub fn start_sync<F, Fut>(&self, key: &str, work: F) -> bool
    where
        F: FnOnce(RunHandle) -> Fut,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let Some(run) = self.claim(key, true) else {
            return false;
        };
        let task = tokio::spawn(work(run.clone()));
        let key = key.to_string();
        tokio::spawn(async move {
            if let Err(e) = task.await {
                tracing::error!("[review-workspaces] run {key} failed: {e}");
            }
            run.finish();
        });
        true
    }

    pub fn is_running(&self, key: &str) -> bool {
        self.registry.is_live(key)
    }

    /// Whether the run in flight for `key` is a clone or refresh, which
    /// checks out by force.
    pub fn is_syncing(&self, key: &str) -> bool {
        self.lock_live().get(key).is_some_and(|run| run.is_sync)
    }

    /// Resolves when the run in flight for `key`, if any, has finished.
    pub async fn when_idle(&self, key: &str) {
        let token = self.lock_live().get(key).map(|run| run.done.clone());
        if let Some(token) = token {
            token.cancelled().await;
        }
    }

    /// Forgets a PR's finished run, once the PR itself is gone.
    pub fn forget_runs(&self, key: &str) {
        self.registry.forget(key);
    }

    /// The latest run for `key` replayed, then the rest of it if it is still
    /// going. `None` when there is no run to show. Dropping the receiver stops
    /// following without disturbing the run.
    pub fn follow(&self, key: &str) -> Option<mpsc::Receiver<ReviewProgressEvent>> {
        self.registry.follow(key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn collect(mut rx: mpsc::Receiver<ReviewProgressEvent>) -> Vec<ReviewProgressEvent> {
        let mut seen = Vec::new();
        while let Some(event) = rx.recv().await {
            seen.push(event);
        }
        seen
    }

    fn log(text: &str) -> ReviewProgressEvent {
        ReviewProgressEvent::Log { text: text.into() }
    }

    fn start(phase: ReviewRunPhase) -> ReviewProgressEvent {
        ReviewProgressEvent::Start { phase }
    }

    #[tokio::test]
    async fn coalesces_log_output_and_flushes_it_before_the_next_event() {
        let progress = Progress::default();
        let run = progress.claim_run("pr").unwrap();
        let rx = progress.follow("pr").unwrap();
        run.emit(log("one "));
        run.emit(log("two"));
        run.emit(start(ReviewRunPhase::Setup));
        run.finish();
        assert_eq!(
            collect(rx).await,
            vec![log("one two"), start(ReviewRunPhase::Setup)]
        );
    }

    #[tokio::test]
    async fn cuts_long_output_into_chunks() {
        let progress = Progress::default();
        let run = progress.claim_run("pr").unwrap();
        let rx = progress.follow("pr").unwrap();
        run.emit(log(&"x".repeat(LOG_CHUNK_CHARS * 2 + 10)));
        run.finish();
        let sizes: Vec<usize> = collect(rx)
            .await
            .into_iter()
            .map(|e| match e {
                ReviewProgressEvent::Log { text } => text.len(),
                _ => 0,
            })
            .collect();
        assert_eq!(sizes, vec![LOG_CHUNK_CHARS, LOG_CHUNK_CHARS, 10]);
    }

    #[tokio::test]
    async fn sends_a_short_log_on_its_own_after_a_moment() {
        let progress = Progress::default();
        let run = progress.claim_run("pr").unwrap();
        let mut rx = progress.follow("pr").unwrap();
        run.emit(log("quiet"));
        assert_eq!(rx.recv().await, Some(log("quiet")));
        run.finish();
    }

    #[tokio::test]
    async fn claims_one_run_per_key_and_waits_for_it() {
        let progress = Progress::default();
        let run = progress.claim_run("pr").unwrap();
        assert!(progress.claim_run("pr").is_none());
        assert!(progress.is_running("pr"));
        let idle = {
            let progress = progress.clone();
            tokio::spawn(async move { progress.when_idle("pr").await })
        };
        run.finish();
        idle.await.unwrap();
        assert!(!progress.is_running("pr"));
        // The finished run stays followable, then is forgotten on request.
        assert!(progress.follow("pr").is_some());
        progress.forget_runs("pr");
        assert!(progress.follow("pr").is_none());
        assert!(progress.claim_run("pr").is_some());
    }

    #[tokio::test]
    async fn start_sync_ends_the_run_when_the_work_returns() {
        let progress = Progress::default();
        assert!(progress.start_sync("pr", |run| async move {
            run.emit(start(ReviewRunPhase::Clone));
        }));
        progress.when_idle("pr").await;
        let events = collect(progress.follow("pr").unwrap()).await;
        assert_eq!(events, vec![start(ReviewRunPhase::Clone)]);
        assert!(!progress.is_running("pr"));
    }
}
