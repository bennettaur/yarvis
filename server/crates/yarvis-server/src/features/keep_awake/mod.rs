//! Keeping the Mac the server runs on awake, so heads-down passes and agent
//! sessions keep going while nobody is at the keyboard. The server holds it
//! rather than a client, because the server is the machine that has to stay
//! awake (it may run headless under launchd), and every client then toggles
//! the same switch.
//!
//! It runs macOS's `caffeinate` with `-w` naming this process, so the
//! assertion ends with the server even when it is killed without warning. The
//! switch is kept in memory for the same reason: a restarted server starts
//! with it off rather than keeping a laptop up that nobody asked about since.

pub mod config;
mod routes;

pub use routes::router;

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use tokio::process::{Child, Command};
use tokio::sync::Mutex;
use tokio::sync::broadcast::error::RecvError;

use self::config::keep_awake_config_or_default;
use crate::AppState;
use crate::features::heads_down::hub::HeadsDownStreamEvent;
use crate::features::heads_down::service::get_active_run;

const CAFFEINATE: &str = "/usr/bin/caffeinate";

/// How often the watcher looks at heads-down mode for a change it wasn't told
/// about, such as a run another instance on the same database started.
const RECHECK: Duration = Duration::from_secs(60);

#[derive(Clone)]
pub struct State {
    /// The caffeinate to run. `None` on a machine without one, where the
    /// switch is refused.
    program: Option<PathBuf>,
    inner: Arc<Mutex<Inner>>,
}

#[derive(Default)]
struct Inner {
    /// The user's switch.
    on: bool,
    held: Option<Held>,
}

struct Held {
    child: Child,
    /// Whether it was started keeping the display on too.
    display: bool,
}

impl Held {
    /// Gone on its own (killed from outside, say), so it holds nothing.
    fn exited(&mut self) -> bool {
        !matches!(self.child.try_wait(), Ok(None))
    }
}

impl Default for State {
    fn default() -> Self {
        Self::with_program(cfg!(target_os = "macos").then(|| PathBuf::from(CAFFEINATE)))
    }
}

impl State {
    pub fn with_program(program: Option<PathBuf>) -> Self {
        Self {
            program,
            inner: Arc::default(),
        }
    }

    /// Whether this machine has a caffeinate to run.
    pub fn supported(&self) -> bool {
        self.program.is_some()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeepAwakeStatus {
    /// Whether this server can keep its machine awake at all.
    pub supported: bool,
    /// The user's switch. Not the same as `active`: heads-down mode can
    /// keep the machine awake with the switch off.
    pub on: bool,
    /// Heads-down mode is running and the settings ask to stay awake for it.
    pub for_heads_down: bool,
    /// Whether the machine is being kept awake right now, for either reason.
    pub active: bool,
}

/// Sets the user's switch and brings the assertion in line with it.
pub async fn set_switch(state: &AppState, on: bool) -> Result<KeepAwakeStatus, String> {
    apply(state, Some(on)).await
}

/// Brings the assertion in line with the switch, the settings and heads-down
/// mode, and says where it stands.
pub async fn reconcile(state: &AppState) -> Result<KeepAwakeStatus, String> {
    apply(state, None).await
}

async fn apply(state: &AppState, switch: Option<bool>) -> Result<KeepAwakeStatus, String> {
    let config = keep_awake_config_or_default(&state.settings).await;
    let for_heads_down = config.during_heads_down && heads_down_running(state).await;
    let keep = &state.keep_awake;
    // Held across the kill and the spawn, so the watcher and a request can't
    // both start one.
    let mut inner = keep.inner.lock().await;
    let was_on = inner.on;
    if let Some(on) = switch {
        inner.on = on;
    }
    let want = inner.on || for_heads_down;
    let display = config.keep_display_on;
    // One that exited, or that was started for the other display choice, is
    // replaced; caffeinate can't change its flags while it runs.
    let stale = inner
        .held
        .as_mut()
        .is_some_and(|held| !want || held.display != display || held.exited());
    if stale && let Some(mut held) = inner.held.take() {
        // One that already exited has nothing left to kill.
        let _ = held.child.kill().await;
    }
    if want
        && inner.held.is_none()
        && let Some(program) = &keep.program
    {
        match spawn(program, display) {
            Ok(child) => inner.held = Some(Held { child, display }),
            Err(e) => {
                // A switch that couldn't take effect stays as it was, rather
                // than claiming to be on and retrying behind the user's back.
                if switch.is_some() {
                    inner.on = was_on;
                }
                return Err(format!("couldn't start {}: {e}", program.display()));
            }
        }
    }
    Ok(KeepAwakeStatus {
        supported: keep.program.is_some(),
        on: inner.on,
        for_heads_down,
        active: inner.held.is_some(),
    })
}

fn spawn(program: &Path, display: bool) -> std::io::Result<Child> {
    let mut command = Command::new(program);
    // `-i` holds off idle sleep, `-d` display sleep, and `-w` lasts until
    // the named process exits.
    command.arg("-i");
    if display {
        command.arg("-d");
    }
    command
        .arg("-w")
        .arg(std::process::id().to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
}

/// Only the instance that runs passes counts heads-down mode: another one
/// sharing the database may be on another machine, which has no reason to
/// stay up for it.
async fn heads_down_running(state: &AppState) -> bool {
    if !state.instance.background_workers {
        return false;
    }
    let Ok(db) = state.db.pool() else {
        return false;
    };
    match get_active_run(db).await {
        Ok(run) => run.is_some_and(|r| r.paused_at.is_none()),
        Err(e) => {
            tracing::warn!("[keep-awake] couldn't read heads-down mode: {e}");
            false
        }
    }
}

/// Follows heads-down mode, so the machine stays awake while it runs (when
/// the settings ask) and may sleep again once it stops or pauses. Started on
/// the instance that runs the background workers, beside the loop.
pub fn start(state: &AppState) {
    let state = state.clone();
    tokio::spawn(async move {
        let mut events = state.heads_down.hub.subscribe();
        let mut tick = tokio::time::interval(RECHECK);
        loop {
            tokio::select! {
                _ = tick.tick() => {}
                event = events.recv() => match event {
                    Ok(event) if matches!(*event, HeadsDownStreamEvent::Changed) => {}
                    Ok(_) => continue,
                    // Missed events may include a start or stop, so look again.
                    Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => return,
                },
            }
            if let Err(e) = reconcile(&state).await {
                tracing::error!("[keep-awake] {e}");
            }
        }
    });
}
