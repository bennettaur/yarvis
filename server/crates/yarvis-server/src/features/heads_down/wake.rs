//! The loop's handles, kept on [`State`] so the chat tools, routes and
//! control functions can reach the loop and the pass in flight without
//! holding either. Every handle is a no-op on an instance that isn't running
//! the loop, which picks a change up when its sleep ends.

use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};

use super::State;

pub type Handler = Arc<dyn Fn() + Send + Sync>;
pub type StopTimeHandler = Arc<dyn Fn(Option<DateTime<Utc>>) + Send + Sync>;

#[derive(Default)]
pub(super) struct Handles {
    wake: Mutex<Option<Handler>>,
    merge_wake: Mutex<Option<Handler>>,
    reschedule: Mutex<Option<Handler>>,
    abort_pass: Mutex<Option<Handler>>,
    pass_stop_time: Mutex<Option<StopTimeHandler>>,
}

fn take<T: Clone>(slot: &Mutex<Option<T>>) -> Option<T> {
    slot.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn set<T>(slot: &Mutex<Option<T>>, value: Option<T>) {
    *slot.lock().unwrap_or_else(|e| e.into_inner()) = value;
}

impl State {
    /// Wakes the loop for a pass now, rather than when its sleep ends: the
    /// user started a run, sent a message or answered.
    pub fn wake(&self) {
        if let Some(h) = take(&self.handles().wake) {
            h();
        }
    }

    /// Wakes the loop because a ship stream's PR merged, at most once per
    /// shortest sleep like a workspace's attention, but delayed to the end of
    /// that window rather than dropped.
    pub fn wake_for_merge(&self) {
        if let Some(h) = take(&self.handles().merge_wake) {
            h();
        }
    }

    /// Has the loop re-read the run's stop time without running a pass, so a
    /// stop time set while it sleeps still stops the run on time.
    pub fn reschedule(&self) {
        if let Some(h) = take(&self.handles().reschedule) {
            h();
        }
    }

    /// Stops the pass in flight, for when the user turns heads-down mode off:
    /// it must not go on acting for the rest of a pass that could last many
    /// minutes.
    pub fn abort_pass(&self) {
        if let Some(h) = take(&self.handles().abort_pass) {
            h();
        }
    }

    /// Moves the stop time of the pass in flight, so a stop time set, moved or
    /// cleared while it runs takes effect before it ends.
    pub fn update_pass_stop_time(&self, stop_at: Option<DateTime<Utc>>) {
        if let Some(h) = take(&self.handles().pass_stop_time) {
            h(stop_at);
        }
    }

    /// Set by the loop when it starts, and cleared when it stops.
    pub fn set_wake_handler(&self, handler: Option<Handler>) {
        set(&self.handles().wake, handler);
    }

    pub fn set_merge_wake_handler(&self, handler: Option<Handler>) {
        set(&self.handles().merge_wake, handler);
    }

    pub fn set_reschedule_handler(&self, handler: Option<Handler>) {
        set(&self.handles().reschedule, handler);
    }

    /// Set by a pass with its abort while it runs, and cleared when it ends.
    pub fn set_pass_abort(&self, handler: Option<Handler>) {
        set(&self.handles().abort_pass, handler);
    }

    pub fn set_pass_stop_time_handler(&self, handler: Option<StopTimeHandler>) {
        set(&self.handles().pass_stop_time, handler);
    }
}
