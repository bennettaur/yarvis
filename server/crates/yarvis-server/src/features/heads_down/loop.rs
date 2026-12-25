//! The heads-down loop: while a run is active, run a pass, sleep for as long
//! as the pass decided, and repeat. Its own worker rather than a scheduled
//! job, because a pass can take many minutes and the job scheduler runs its
//! jobs one after another.
//!
//! A database lease keeps two instances sharing one database from running
//! passes at once. The loop is started only on the instance that runs
//! background workers, like the poller.

use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use chrono::{DateTime, Local, TimeZone, Utc};
use futures_util::future::BoxFuture;
use serde_json::Value;
use sqlx::PgPool;
use tokio::sync::broadcast::error::RecvError;
use tokio::task::AbortHandle;

use super::config::{HeadsDownConfig, heads_down_config_or_default, start_of_local_day};
use super::control::{PASS_LEASE_NAME, stop_heads_down};
use super::decision_memory::save_due_decisions;
use super::hub::HeadsDownStreamEvent;
use super::pass::{PassOptions, PassResult, run_pass};
use super::service::{
    HeadsDownRun, StopAtChange, get_active_run, ms_until_stop, pass_limit_reached, start_run,
};
use crate::AppState;
use crate::features::attention::hub::HubMessage;
use crate::features::jobs::store::{FinishJob, FinishStatus, claim_job, finish_job};
use crate::features::scheduled_tasks::service::list_pending_wakes;

/// How much longer than a pass's timeout its lease is held, so a crashed
/// pass's lease just expires.
const LEASE_MARGIN: Duration = Duration::from_secs(5 * 60);

/// How often the loop looks again when there is no run, or another instance
/// holds the lease.
pub const IDLE_CHECK: Duration = Duration::from_secs(60);

pub type RunPass = Arc<
    dyn Fn(HeadsDownRun, Duration) -> BoxFuture<'static, Result<PassResult, String>> + Send + Sync,
>;

/// When the loop looks next. A real timer outside tests; a test records the
/// delays instead and drives the loop with [`HeadsDownLoop::cycle`].
#[derive(Clone)]
pub enum Timer {
    Real,
    Recorded(Arc<Mutex<Vec<Duration>>>),
}

/// What the loop runs on, replaceable so a test can drive it without a model
/// or real timers.
#[derive(Clone)]
pub struct LoopDeps {
    pub state: AppState,
    pub db: PgPool,
    /// Its `Duration` is how long the pass may run; the loop's lease is
    /// sized from it.
    pub run_pass: RunPass,
    pub timer: Timer,
    /// In place of the stored settings, for tests.
    pub config: Option<HeadsDownConfig>,
}

impl LoopDeps {
    async fn config(&self) -> HeadsDownConfig {
        match &self.config {
            Some(config) => config.clone(),
            // A settings file that won't parse mustn't stop the loop.
            None => heads_down_config_or_default(&self.state.settings).await,
        }
    }

    async fn min_sleep(&self) -> Duration {
        minutes(self.config().await.min_sleep_minutes)
    }
}

fn minutes(n: i64) -> Duration {
    Duration::from_secs(n.max(0) as u64 * 60)
}

/// How long until the next midnight in `now`'s time zone, when the daily pass
/// count starts over.
pub fn until_next_day<Tz: TimeZone>(now: &DateTime<Tz>) -> Duration {
    let next = start_of_local_day(&(now.clone() + chrono::Duration::days(1)));
    (next - now.with_timezone(&Utc))
        .to_std()
        .unwrap_or_default()
}

#[derive(Default)]
struct Flags {
    stopped: bool,
    running: bool,
    wake_requested: bool,
    timer: Option<AbortHandle>,
    /// When the loop means to look again: what the last pass chose, or now
    /// when woken. The timer may be set sooner, for a stop time; kept apart
    /// so moving or clearing that stop time can go back to this.
    sleep_until: Option<DateTime<Utc>>,
    /// When the timer fires, so a wake for later can tell whether the timer
    /// already fires as soon (for a stop time, say) and leave it.
    timer_at: Option<tokio::time::Instant>,
    /// When something outside the loop (a workspace's attention, a merge)
    /// last woke it, or will: such wakes come at most once per shortest
    /// sleep, so a busy workspace can't run a pass every minute.
    event_wake_at: Option<tokio::time::Instant>,
    /// A merge wake put off to the end of that window, until a pass starts
    /// after it. A cycle's own sleep replaces the timer set for it, so a
    /// cycle that ends before a pass has seen the merge sleeps no later.
    deferred_wake: Option<tokio::time::Instant>,
}

/// What an outside event does when one already woke the loop within the
/// shortest sleep.
#[derive(Clone, Copy, PartialEq, Eq)]
enum WhenThrottled {
    Drop,
    /// Wake at the end of that window instead.
    Defer,
}

struct Inner {
    deps: LoopDeps,
    flags: Mutex<Flags>,
    me: Weak<Inner>,
}

#[derive(Clone)]
pub struct HeadsDownLoop {
    inner: Arc<Inner>,
}

impl HeadsDownLoop {
    pub fn new(deps: LoopDeps) -> Self {
        Self {
            inner: Arc::new_cyclic(|me| Inner {
                deps,
                flags: Mutex::default(),
                me: me.clone(),
            }),
        }
    }

    pub fn stop(&self) {
        let mut flags = self.inner.flags();
        flags.stopped = true;
        if let Some(timer) = flags.timer.take() {
            timer.abort();
        }
    }

    pub fn wake(&self) {
        self.inner.wake();
    }

    /// Re-reads the run's stop time and sleeps no later than it, without
    /// running a pass.
    pub async fn reschedule(&self) {
        self.inner.reschedule().await;
    }

    /// Wakes the loop for a workspace raising attention, unless something
    /// outside the loop already woke it within the shortest sleep. Nothing
    /// without a run.
    pub async fn wake_for_attention(&self) {
        self.inner.wake_for_event(WhenThrottled::Drop).await;
    }

    /// Wakes the loop for a ship stream's PR merging, so its deploy stages
    /// start without waiting out the sleep. Shares attention's one wake per
    /// shortest sleep, but a merge inside that window wakes the loop when it
    /// ends instead of being dropped: no later event would bring it back.
    /// Nothing without a run.
    pub async fn wake_for_merge(&self) {
        self.inner.wake_for_event(WhenThrottled::Defer).await;
    }

    /// Runs one cycle now and returns when it is done, for tests.
    pub async fn cycle(&self) {
        self.inner.cycle().await;
    }
}

impl Inner {
    fn flags(&self) -> std::sync::MutexGuard<'_, Flags> {
        self.flags.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn set_timer(&self, delay: Duration) {
        self.set_timer_firing_at(delay, tokio::time::Instant::now() + delay);
    }

    /// Sets the timer for `delay`, recording `fires_at` as when that is, so
    /// a wake for the same moment can see it is already set.
    fn set_timer_firing_at(&self, delay: Duration, fires_at: tokio::time::Instant) {
        let mut flags = self.flags();
        if let Some(timer) = flags.timer.take() {
            timer.abort();
        }
        if flags.stopped {
            return;
        }
        flags.timer_at = Some(fires_at);
        match &self.deps.timer {
            Timer::Recorded(delays) => delays.lock().unwrap().push(delay),
            Timer::Real => {
                let me = self.me.clone();
                let task = tokio::spawn(async move {
                    tokio::time::sleep(delay).await;
                    if let Some(me) = me.upgrade() {
                        // Detached from this handle, so the cycle's own
                        // set_timer can't abort the cycle it runs in.
                        tokio::spawn(async move { me.cycle().await });
                    }
                });
                flags.timer = Some(task.abort_handle());
            }
        }
    }

    /// Sleeps `delay`, or until the run's stop time when that comes first.
    fn schedule(&self, delay: Duration, until_stop: Option<Duration>) {
        self.flags().sleep_until = chrono::Duration::from_std(delay)
            .ok()
            .map(|d| Utc::now() + d);
        self.set_timer(until_stop.map_or(delay, |stop| delay.min(stop)));
    }

    fn wake(&self) {
        let mut flags = self.flags();
        if flags.running {
            flags.wake_requested = true;
            return;
        }
        drop(flags);
        self.schedule(Duration::ZERO, None);
    }

    /// Wakes the loop at `at`, unless its timer fires as soon. A cycle in
    /// flight sets its own timer when it ends, no later than
    /// [`Flags::deferred_wake`].
    fn wake_at(&self, at: tokio::time::Instant) {
        let mut flags = self.flags();
        if flags.running || flags.timer_at.is_some_and(|timer_at| timer_at <= at) {
            return;
        }
        // Also brings `sleep_until` forward, so a reschedule for a stop time
        // keeps this wake.
        let left = at.saturating_duration_since(tokio::time::Instant::now());
        if let Ok(offset) = chrono::Duration::from_std(left) {
            let wall = Utc::now() + offset;
            flags.sleep_until = Some(flags.sleep_until.map_or(wall, |until| until.min(wall)));
        }
        drop(flags);
        self.set_timer_firing_at(left, at);
    }

    /// When an outside event may wake the loop, recording that wake: now
    /// when the last one was a shortest sleep ago or more. Inside that
    /// window it is the window's end, or `None` for [`WhenThrottled::Drop`].
    fn claim_event_wake(
        &self,
        min_sleep: Duration,
        when_throttled: WhenThrottled,
    ) -> Option<tokio::time::Instant> {
        let now = tokio::time::Instant::now();
        let mut flags = self.flags();
        let at = match flags.event_wake_at {
            // A wake already put off to then covers this event too.
            Some(pending) if pending > now => pending,
            Some(last) if now < last + min_sleep => last + min_sleep,
            _ => now,
        };
        if at > now {
            if when_throttled == WhenThrottled::Drop {
                return None;
            }
            flags.deferred_wake = Some(at);
        }
        flags.event_wake_at = Some(at);
        Some(at)
    }

    async fn wake_for_event(&self, when_throttled: WhenThrottled) {
        match get_active_run(&self.deps.db).await {
            Ok(Some(_)) => {}
            Ok(None) => return,
            Err(e) => {
                tracing::error!("[heads-down] event wake failed: {e}");
                return;
            }
        }
        let min_sleep = self.deps.min_sleep().await;
        match self.claim_event_wake(min_sleep, when_throttled) {
            Some(at) if at <= tokio::time::Instant::now() => self.wake(),
            Some(at) => self.wake_at(at),
            None => {}
        }
    }

    async fn reschedule(&self) {
        // A cycle in flight reads the stop time again when it ends.
        if self.busy() {
            return;
        }
        match get_active_run(&self.deps.db).await {
            Ok(run) => {
                let until_stop = ms_until_stop(run.as_ref(), Utc::now()).map(Duration::from_millis);
                // Checked again: a cycle may have started while the run was read.
                if self.busy() {
                    return;
                }
                let sleep_left = self
                    .flags()
                    .sleep_until
                    .and_then(|at| (at - Utc::now()).to_std().ok())
                    .unwrap_or_default();
                self.set_timer(until_stop.map_or(sleep_left, |stop| sleep_left.min(stop)));
            }
            Err(e) => tracing::error!("[heads-down] rescheduling failed: {e}"),
        }
    }

    fn busy(&self) -> bool {
        let flags = self.flags();
        flags.running || flags.stopped
    }

    async fn cycle(&self) {
        {
            let mut flags = self.flags();
            if flags.stopped {
                return;
            }
            if flags.running {
                flags.wake_requested = true;
                return;
            }
            flags.running = true;
            flags.wake_requested = false;
        }
        // Beside the cycle, so a slow embeddings provider doesn't hold up a pass.
        let state = self.deps.state.clone();
        tokio::spawn(async move { save_due_decisions(&state).await });
        let (next, until_stop) = match self.cycle_inner().await {
            Ok(times) => times,
            Err(e) => {
                tracing::error!("[heads-down] loop cycle failed: {e}");
                (IDLE_CHECK, None)
            }
        };
        self.flags().running = false;
        self.schedule(next, until_stop);
    }

    /// One look: start a run if always-on wants one, stop a run past its
    /// stop time, or run a pass. Returns how long to sleep and how long until
    /// the run's stop time.
    async fn cycle_inner(&self) -> Result<(Duration, Option<Duration>), String> {
        let deps = &self.deps;
        let db = &deps.db;
        let mut next = IDLE_CHECK;
        // The run before the settings: Stop turns always-on off before it
        // stops the run, so a cycle that finds no run then reads always-on
        // as off.
        let mut run = get_active_run(db).await.map_err(|e| e.to_string())?;
        let config = deps.config().await;
        if run.is_none() && config.always_on {
            run = Some(
                start_run(db, None, StopAtChange::Keep)
                    .await
                    .map_err(|e| e.to_string())?,
            );
            deps.state
                .heads_down
                .hub
                .publish(HeadsDownStreamEvent::Changed);
        }
        let mut ran_pass = false;
        if let Some(run) = run {
            if ms_until_stop(Some(&run), Utc::now()) == Some(0) {
                stop_heads_down(&deps.state, db)
                    .await
                    .map_err(|e| e.to_string())?;
            } else if run.paused_at.is_none() {
                let now = Local::now();
                if pass_limit_reached(db, &config, &now)
                    .await
                    .map_err(|e| e.to_string())?
                {
                    // A wake or message can't start a pass before the count
                    // starts over.
                    next = until_next_day(&now) + Duration::from_secs(1);
                } else {
                    // Read once, so the lease and the pass agree even if the
                    // setting changes mid-pass.
                    let timeout = minutes(config.pass_timeout_minutes);
                    let claimed = claim_job(db, PASS_LEASE_NAME, timeout + LEASE_MARGIN)
                        .await
                        .map_err(|e| e.to_string())?;
                    if claimed.is_some() {
                        ran_pass = true;
                        // The pass sees every merge so far.
                        self.flags().deferred_wake = None;
                        let outcome = (deps.run_pass)(run, timeout).await;
                        let status = match &outcome {
                            Ok(result) => {
                                next = minutes(result.sleep_minutes);
                                FinishStatus::Ok
                            }
                            Err(e) => {
                                tracing::error!("[heads-down] pass failed: {e}");
                                FinishStatus::Error
                            }
                        };
                        finish_job(
                            db,
                            PASS_LEASE_NAME,
                            FinishJob {
                                status,
                                error: None,
                                cursor: None,
                            },
                        )
                        .await
                        .map_err(|e| e.to_string())?;
                    }
                }
            }
        }
        // Woken during the pass: something changed that the pass may not
        // have seen.
        if self.flags().wake_requested {
            next = next.min(deps.min_sleep().await);
        }
        // A merge put off while this cycle ran, or before a cycle that ran no
        // pass. One whose time came during a pass that started before it
        // wakes the loop now; one that came while no pass could run is
        // dropped rather than spinning the loop.
        let deferred = self.flags().deferred_wake;
        if let Some(at) = deferred {
            let left = at.saturating_duration_since(tokio::time::Instant::now());
            if left.is_zero() && !ran_pass {
                self.flags().deferred_wake = None;
            } else {
                next = next.min(left);
            }
        }
        // A wake-up a pass scheduled ends the sleep early. Only after a pass,
        // so one that is due but can't run yet (another instance holds the
        // lease) doesn't spin the loop, and never sooner than the shortest
        // sleep, so a pass can't keep the loop running every minute with
        // wake-ups.
        if ran_pass
            && let Some(wake) = list_pending_wakes(db)
                .await
                .map_err(|e| e.to_string())?
                .first()
        {
            let until_wake = (wake.due_at - Utc::now()).to_std().unwrap_or_default();
            next = next.min(until_wake.max(deps.min_sleep().await));
        }
        // Read again: the stop time may have changed while the pass ran.
        let run = get_active_run(db).await.map_err(|e| e.to_string())?;
        let until_stop = ms_until_stop(run.as_ref(), Utc::now()).map(Duration::from_millis);
        Ok((next, until_stop))
    }
}

/// Starts the loop on this instance, with the real pass and timers, and
/// wakes it for a first look. The caller runs it only on the instance that
/// runs background workers.
pub fn start(state: &AppState) {
    let Ok(db) = state.db.pool().cloned() else {
        return;
    };
    let pass_state = state.clone();
    let pass_db = db.clone();
    let run_pass: RunPass = Arc::new(move |run, timeout| {
        let (state, db) = (pass_state.clone(), pass_db.clone());
        Box::pin(async move {
            run_pass(
                &state,
                &db,
                &run,
                PassOptions {
                    timeout: Some(timeout),
                    ..Default::default()
                },
            )
            .await
        })
    });
    let heads_down = HeadsDownLoop::new(LoopDeps {
        state: state.clone(),
        db,
        run_pass,
        timer: Timer::Real,
        config: None,
    });
    let waker = heads_down.clone();
    state
        .heads_down
        .set_wake_handler(Some(Arc::new(move || waker.wake())));
    let rescheduler = heads_down.clone();
    state
        .heads_down
        .set_reschedule_handler(Some(Arc::new(move || {
            let loop_ = rescheduler.clone();
            tokio::spawn(async move { loop_.reschedule().await });
        })));
    let merge_waker = heads_down.clone();
    state
        .heads_down
        .set_merge_wake_handler(Some(Arc::new(move || {
            let loop_ = merge_waker.clone();
            tokio::spawn(async move { loop_.wake_for_merge().await });
        })));
    tokio::spawn(wake_on_attention(state.clone(), heads_down.clone()));
    heads_down.wake();
}

/// A workspace session raising attention (waiting on permission, finished)
/// is worth a look, but no more often than the shortest sleep. Only a
/// workspace's own items count: heads-down mode's questions go to the bell
/// too, and a pass asking one mustn't wake the loop it is part of.
async fn wake_on_attention(state: AppState, heads_down: HeadsDownLoop) {
    let mut items = state.attention.subscribe(&state).await;
    loop {
        let frame = match items.recv().await {
            Ok(HubMessage::Frame(frame)) => frame,
            Ok(_) | Err(RecvError::Lagged(_)) => continue,
            Err(RecvError::Closed) => return,
        };
        if is_pending_workspace_item(&frame) {
            heads_down.wake_for_attention().await;
        }
    }
}

/// Whether an attention stream frame is a pending item a workspace raised.
fn is_pending_workspace_item(frame: &str) -> bool {
    let Ok(value) = serde_json::from_str::<Value>(frame) else {
        return false;
    };
    let item = &value["item"];
    item["workspaceId"].is_string() && item["status"] == "pending"
}

#[cfg(test)]
mod tests {
    use chrono::FixedOffset;

    use super::*;

    #[test]
    fn counts_the_time_to_the_next_local_midnight() {
        let now = DateTime::parse_from_rfc3339("2026-10-19T22:30:00-04:00").unwrap();
        assert_eq!(until_next_day(&now), Duration::from_secs(90 * 60));
        let _: &DateTime<FixedOffset> = &now;
    }

    #[test]
    fn wakes_only_for_a_pending_item_a_workspace_raised() {
        assert!(is_pending_workspace_item(
            r#"{"type":"item","item":{"workspaceId":"w","status":"pending"}}"#
        ));
        assert!(!is_pending_workspace_item(
            r#"{"type":"item","item":{"workspaceId":null,"status":"pending"}}"#
        ));
        assert!(!is_pending_workspace_item(
            r#"{"type":"item","item":{"workspaceId":"w","status":"resolved"}}"#
        ));
    }
}
