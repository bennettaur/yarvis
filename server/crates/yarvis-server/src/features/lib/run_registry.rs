//! Background runs in flight in this process, with what it takes for any
//! number of viewers to follow one: recent history for whoever joins late,
//! then the live events after that. A run finishes whether or not anyone is
//! watching; a viewer closing its stream only stops following. Ported from
//! `lib/runRegistry.ts`.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Copy)]
pub struct RunRegistryOptions {
    /// How many events a run keeps for replay. A late viewer gets the tail,
    /// enough to see what the run is doing now, rather than a long run's
    /// whole transcript.
    pub history_cap: usize,
    /// How many undelivered events one viewer may fall behind by before it
    /// is dropped. A viewer whose stream stalled would otherwise queue every
    /// event for the rest of the run.
    pub follower_queue_cap: usize,
    /// How long a finished run stays followable (its history replayed, then
    /// the stream ends), for callers with nowhere else to read a finished run
    /// from. Zero forgets it at once.
    pub keep_finished: Duration,
    /// Refuse to start a run under a key that already has one in flight.
    pub one_run_per_key: bool,
}

#[derive(Debug, thiserror::Error)]
#[error("a run is already in progress for {0}")]
pub struct RunAlreadyActive(pub String);

struct Run<E> {
    history: VecDeque<E>,
    followers: Vec<mpsc::Sender<E>>,
    cancel: CancellationToken,
    /// `None` while live.
    finished_at: Option<Instant>,
}

/// Cheap to clone: clones share the runs.
pub struct RunRegistry<E> {
    runs: Arc<Mutex<HashMap<String, Run<E>>>>,
    options: RunRegistryOptions,
}

impl<E> Clone for RunRegistry<E> {
    fn clone(&self) -> Self {
        Self {
            runs: self.runs.clone(),
            options: self.options,
        }
    }
}

impl<E: Clone + Send + 'static> RunRegistry<E> {
    pub fn new(options: RunRegistryOptions) -> Self {
        Self {
            runs: Arc::default(),
            options,
        }
    }

    /// Locks the runs after dropping finished ones whose keep time is up.
    /// Expiry is checked on access rather than by a timer per run.
    fn runs(&self) -> std::sync::MutexGuard<'_, HashMap<String, Run<E>>> {
        let mut runs = self.runs.lock().unwrap_or_else(|e| e.into_inner());
        let keep = self.options.keep_finished;
        runs.retain(|_, run| run.finished_at.is_none_or(|at| at.elapsed() < keep));
        runs
    }

    /// Registers a run under `key`. Cancelling the returned token is how the
    /// run is asked to stop.
    pub fn start(&self, key: &str) -> Result<CancellationToken, RunAlreadyActive> {
        let mut runs = self.runs();
        if self.options.one_run_per_key
            && runs.get(key).is_some_and(|run| run.finished_at.is_none())
        {
            return Err(RunAlreadyActive(key.to_string()));
        }
        let cancel = CancellationToken::new();
        runs.insert(
            key.to_string(),
            Run {
                history: VecDeque::new(),
                followers: Vec::new(),
                cancel: cancel.clone(),
                finished_at: None,
            },
        );
        Ok(cancel)
    }

    pub fn is_live(&self, key: &str) -> bool {
        self.runs()
            .get(key)
            .is_some_and(|run| run.finished_at.is_none())
    }

    /// Every key with a run in flight.
    pub fn live_keys(&self) -> Vec<String> {
        self.runs()
            .iter()
            .filter(|(_, run)| run.finished_at.is_none())
            .map(|(key, _)| key.clone())
            .collect()
    }

    /// The run's retained events, oldest first.
    pub fn history(&self, key: &str) -> Vec<E> {
        self.runs()
            .get(key)
            .map(|run| run.history.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Records an event and hands it to every viewer. Recording and handing
    /// out happen under one lock, which is what lets [`RunRegistry::follow`]
    /// join between events without missing one or seeing it twice.
    pub fn emit(&self, key: &str, event: E) {
        let mut runs = self.runs();
        let Some(run) = runs.get_mut(key).filter(|run| run.finished_at.is_none()) else {
            return;
        };
        run.history.push_back(event.clone());
        if run.history.len() > self.options.history_cap {
            run.history.pop_front();
        }
        // A full queue is a viewer too far behind, and a closed one has gone:
        // either way it stops being served. Dropping its sender ends its
        // stream once it has read what is queued.
        run.followers
            .retain(|follower| follower.try_send(event.clone()).is_ok());
    }

    /// Ends a run: its viewers' streams end once they have drained, and it
    /// stops being live.
    pub fn finish(&self, key: &str) {
        let mut runs = self.runs();
        let Some(run) = runs.get_mut(key).filter(|run| run.finished_at.is_none()) else {
            return;
        };
        run.finished_at = Some(Instant::now());
        run.followers.clear();
        if self.options.keep_finished.is_zero() {
            runs.remove(key);
        }
    }

    /// Drops a finished run's history now, rather than when `keep_finished`
    /// runs out.
    pub fn forget(&self, key: &str) {
        let mut runs = self.runs();
        if runs.get(key).is_some_and(|run| run.finished_at.is_some()) {
            runs.remove(key);
        }
    }

    /// Asks a live run to stop. False when there is no such run here.
    pub fn cancel(&self, key: &str) -> bool {
        let runs = self.runs();
        match runs.get(key).filter(|run| run.finished_at.is_none()) {
            Some(run) => {
                run.cancel.cancel();
                true
            }
            None => false,
        }
    }

    /// A stream of the run's history, then its events until it ends or the
    /// viewer falls too far behind. `None` when there is no such run here.
    /// Dropping the receiver stops following without touching the run.
    pub fn follow(&self, key: &str) -> Option<mpsc::Receiver<E>> {
        let mut runs = self.runs();
        let run = runs.get_mut(key)?;
        // Room for the whole replay plus the live backlog a viewer may have.
        let (tx, rx) = mpsc::channel(run.history.len() + self.options.follower_queue_cap.max(1));
        for event in &run.history {
            // Can't fail: the channel has room for every replayed event.
            let _ = tx.try_send(event.clone());
        }
        if run.finished_at.is_none() {
            run.followers.push(tx);
        }
        Some(rx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Event = &'static str;

    fn registry() -> RunRegistry<Event> {
        with(|_| {})
    }

    fn with(change: impl FnOnce(&mut RunRegistryOptions)) -> RunRegistry<Event> {
        let mut options = RunRegistryOptions {
            history_cap: 100,
            follower_queue_cap: 100,
            keep_finished: Duration::ZERO,
            one_run_per_key: false,
        };
        change(&mut options);
        RunRegistry::new(options)
    }

    async fn collect(mut rx: mpsc::Receiver<Event>) -> Vec<Event> {
        let mut seen = Vec::new();
        while let Some(event) = rx.recv().await {
            seen.push(event);
        }
        seen
    }

    fn drain_now(rx: &mut mpsc::Receiver<Event>) -> Vec<Event> {
        let mut seen = Vec::new();
        while let Ok(event) = rx.try_recv() {
            seen.push(event);
        }
        seen
    }

    // forget

    #[tokio::test]
    async fn drops_a_finished_runs_history_and_leaves_a_live_one_alone() {
        let runs = with(|o| o.keep_finished = Duration::from_secs(60));
        runs.start("done").unwrap();
        runs.emit("done", "one");
        runs.finish("done");
        runs.start("live").unwrap();
        runs.forget("done");
        runs.forget("live");
        assert!(runs.follow("done").is_none());
        assert!(runs.is_live("live"));
    }

    // following a run

    #[tokio::test]
    async fn replays_what_happened_before_the_viewer_joined_then_streams_the_rest() {
        let runs = registry();
        runs.start("run").unwrap();
        runs.emit("run", "one");
        runs.emit("run", "two");

        let viewer = runs.follow("run").unwrap();
        runs.emit("run", "three");
        runs.finish("run");

        assert_eq!(collect(viewer).await, vec!["one", "two", "three"]);
    }

    #[tokio::test]
    async fn serves_every_viewer_the_same_stream() {
        let runs = registry();
        runs.start("run").unwrap();
        let early = runs.follow("run").unwrap();
        runs.emit("run", "one");
        let late = runs.follow("run").unwrap();
        runs.emit("run", "two");
        runs.finish("run");

        assert_eq!(collect(early).await, vec!["one", "two"]);
        assert_eq!(collect(late).await, vec!["one", "two"]);
    }

    #[tokio::test]
    async fn keeps_a_slow_viewers_events_in_order_without_holding_up_the_others() {
        let runs = registry();
        runs.start("run").unwrap();
        let slow = runs.follow("run").unwrap();
        let mut fast = runs.follow("run").unwrap();
        runs.emit("run", "one");
        runs.emit("run", "two");
        assert_eq!(drain_now(&mut fast), vec!["one", "two"]);
        runs.finish("run");
        assert_eq!(collect(slow).await, vec!["one", "two"]);
    }

    #[tokio::test]
    async fn stops_serving_a_viewer_whose_stream_closed_without_ending_the_run() {
        let runs = registry();
        runs.start("run").unwrap();
        let mut viewer = runs.follow("run").unwrap();
        runs.emit("run", "one");
        assert_eq!(drain_now(&mut viewer), vec!["one"]);
        drop(viewer);
        runs.emit("run", "two");

        assert!(runs.is_live("run"));
        assert!(runs.runs().get("run").unwrap().followers.is_empty());
    }

    #[tokio::test]
    async fn drops_a_viewer_that_falls_too_far_behind_and_keeps_serving_the_rest() {
        let runs = with(|o| o.follower_queue_cap = 2);
        runs.start("run").unwrap();
        let mut stuck = runs.follow("run").unwrap();
        let mut fine = runs.follow("run").unwrap();
        let mut seen = Vec::new();
        // The viewer that keeps up drains between events.
        for event in ["a", "b", "c", "d"] {
            runs.emit("run", event);
            seen.extend(drain_now(&mut fine));
        }
        assert_eq!(seen, vec!["a", "b", "c", "d"]);
        // The stuck viewer was dropped once its queue filled: it reads what it
        // had queued, then its stream ends while the run goes on.
        assert_eq!(drain_now(&mut stuck), vec!["a", "b"]);
        assert!(stuck.recv().await.is_none());
        assert!(runs.is_live("run"));
        runs.finish("run");
        assert!(fine.recv().await.is_none());
    }

    #[tokio::test]
    async fn answers_none_for_a_run_it_doesnt_know() {
        assert!(registry().follow("missing").is_none());
    }

    #[test]
    fn replays_only_the_tail_of_a_long_run() {
        let runs = with(|o| o.history_cap = 3);
        runs.start("run").unwrap();
        for event in ["1", "2", "3", "4", "5"] {
            runs.emit("run", event);
        }
        assert_eq!(runs.history("run"), vec!["3", "4", "5"]);
    }

    #[tokio::test]
    async fn a_late_viewer_of_a_long_run_gets_the_whole_retained_tail() {
        let runs = with(|o| {
            o.history_cap = 10;
            o.follower_queue_cap = 2;
        });
        runs.start("run").unwrap();
        for event in ["1", "2", "3", "4", "5"] {
            runs.emit("run", event);
        }
        let viewer = runs.follow("run").unwrap();
        runs.emit("run", "6");
        runs.finish("run");
        assert_eq!(collect(viewer).await, vec!["1", "2", "3", "4", "5", "6"]);
    }

    // a finished run

    #[tokio::test]
    async fn is_forgotten_at_once_by_default() {
        let runs = registry();
        runs.start("run").unwrap();
        runs.emit("run", "one");
        runs.finish("run");
        assert!(!runs.is_live("run"));
        assert!(runs.follow("run").is_none());
    }

    #[tokio::test]
    async fn stays_replayable_for_a_while_when_asked_to() {
        let runs = with(|o| o.keep_finished = Duration::from_secs(60));
        runs.start("run").unwrap();
        runs.emit("run", "one");
        runs.finish("run");
        let viewer = runs.follow("run").unwrap();
        assert_eq!(collect(viewer).await, vec!["one"]);
        assert!(!runs.is_live("run"));
    }

    #[tokio::test]
    async fn is_forgotten_once_its_keep_time_is_up() {
        let runs = with(|o| o.keep_finished = Duration::from_millis(20));
        runs.start("run").unwrap();
        runs.finish("run");
        assert!(runs.follow("run").is_some());
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(runs.follow("run").is_none());
    }

    // starting a run

    #[test]
    fn refuses_a_second_run_under_the_same_key_when_asked_to() {
        let runs = with(|o| o.one_run_per_key = true);
        runs.start("key").unwrap();
        assert!(matches!(runs.start("key"), Err(RunAlreadyActive(_))));
        runs.finish("key");
        assert!(runs.start("key").is_ok());
    }

    #[test]
    fn lists_what_is_in_flight() {
        let runs = registry();
        runs.start("a").unwrap();
        runs.start("b").unwrap();
        runs.finish("a");
        assert_eq!(runs.live_keys(), vec!["b".to_string()]);
    }

    // cancelling a run

    #[test]
    fn cancels_the_token_the_run_was_started_with() {
        let runs = registry();
        let token = runs.start("run").unwrap();
        assert!(runs.cancel("run"));
        assert!(token.is_cancelled());
    }

    #[test]
    fn has_nothing_to_cancel_once_the_run_has_finished() {
        let runs = with(|o| o.keep_finished = Duration::from_secs(60));
        runs.start("run").unwrap();
        runs.finish("run");
        assert!(!runs.cancel("run"));
    }
}
