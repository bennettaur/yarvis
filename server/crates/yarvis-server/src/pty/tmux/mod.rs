//! The terminals of an agent team's split-pane teammates.
//!
//! With `teammateMode` set to `tmux`, Claude Code runs each teammate in a pane
//! of a tmux server of its own, on the socket `claude-swarm-<lead's pid>`.
//! Yarvis attaches there as one more tmux client, only while someone is
//! viewing a teammate, and serves each pane over `/api/pty/{id}`.
//!
//! It must not change how teammates start or run, or what the user's own tmux
//! client shows. So it attaches with flags that leave other clients' sizes and
//! the session's environment alone, never starts a server, and sends only
//! what `protocol::Command` can build.

mod client;
mod protocol;

use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Weak};

use tokio::process::Command as Process;
use uuid::Uuid;

use super::session::{Attach, Limits, lock};
use client::{PANE_CLOSED, Pane, TmuxClient};
use protocol::{PANE_FORMAT, SESSION_TARGET, WINDOW_TARGET, parse_number};
pub use protocol::{PaneId, PaneInfo};

/// Session ids that name a teammate's terminal. No shell ever starts under one.
pub const TEAMMATE_PREFIX: &str = "ws-teammate:";

/// `ws-teammate:<workspaceId>/<lead's pid>/<pane number>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TeammateId {
    pub workspace: Uuid,
    pub lead_pid: u32,
    pub pane: PaneId,
}

impl TeammateId {
    pub fn parse(id: &str) -> Option<Self> {
        let mut parts = id.strip_prefix(TEAMMATE_PREFIX)?.split('/');
        let parsed = Self {
            workspace: Uuid::parse_str(parts.next()?).ok()?,
            lead_pid: parse_number(parts.next()?)?,
            pane: PaneId(parse_number(parts.next()?)?),
        };
        parts.next().is_none().then_some(parsed)
    }
}

impl std::fmt::Display for TeammateId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{TEAMMATE_PREFIX}{}/{}/{}",
            self.workspace, self.lead_pid, self.pane.0
        )
    }
}

/// Someone viewing a teammate's terminal. The tmux client leaves when the last
/// viewer does.
#[derive(Clone)]
pub struct Viewer {
    client: Arc<TmuxClient>,
    pane: Arc<Pane>,
}

impl Viewer {
    pub fn subscribe(&self, client: u64, from: Option<u64>) -> Attach {
        self.pane.subscribe(client, from)
    }

    pub fn unsubscribe(&self, client: u64) {
        self.pane.unsubscribe(client);
    }

    pub fn exit_code(&self) -> Option<u32> {
        self.pane.exit_code()
    }

    pub async fn input(&self, data: Vec<u8>) {
        self.client.input(&self.pane, data).await;
    }
}

/// The teams' tmux servers and Yarvis's clients of them.
pub struct Teams {
    /// The `PATH` to look tmux up on. `None` means the server's own.
    path: Option<String>,
    /// `TMUX_TMPDIR` for tmux. `None` means the server's own.
    tmux_tmpdir: Option<PathBuf>,
    limits: Limits,
    /// By the lead's pid.
    clients: Mutex<HashMap<u32, Weak<TmuxClient>>>,
}

impl Teams {
    pub(super) fn new(path: Option<String>, tmux_tmpdir: Option<PathBuf>, limits: Limits) -> Self {
        Self {
            path,
            tmux_tmpdir,
            limits,
            clients: Mutex::new(HashMap::new()),
        }
    }

    /// Whether a team's tmux socket exists for this lead, so a workspace with
    /// no team costs a file lookup rather than a process.
    pub fn has_socket(&self, lead_pid: u32) -> bool {
        // SAFETY: getuid only returns a number.
        let uid = unsafe { libc::getuid() };
        self.tmux_tmpdir
            .clone()
            .or_else(|| std::env::var_os("TMUX_TMPDIR").map(PathBuf::from))
            .unwrap_or_else(|| "/tmp".into())
            .join(format!("tmux-{uid}"))
            .join(socket_name(lead_pid))
            .exists()
    }

    /// The panes of this lead's team. Empty when its server has gone. Fails
    /// with `NotFound` when tmux isn't installed where the server looks.
    pub async fn panes(&self, lead_pid: u32) -> io::Result<Vec<PaneInfo>> {
        let output = self
            .tmux(lead_pid)
            .args(["list-panes", "-s", "-t", WINDOW_TARGET, "-F", PANE_FORMAT])
            .kill_on_drop(true)
            .output()
            .await?;
        Ok(String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(PaneInfo::parse)
            .filter(|pane| !pane.dead)
            .collect())
    }

    /// Opens a pane for viewing, attaching to the team's server when nobody
    /// else is. The caller has checked that `lead_pid` is one of Yarvis's own
    /// sessions.
    pub async fn open(&self, lead_pid: u32, pane: PaneId) -> Result<Viewer, String> {
        if !self.has_socket(lead_pid) {
            return Err(PANE_CLOSED.into());
        }
        let client = self
            .client(lead_pid)
            .map_err(|e| format!("couldn't run tmux: {e}"))?;
        let pane = client.open(pane).await?;
        Ok(Viewer { client, pane })
    }

    fn client(&self, lead_pid: u32) -> io::Result<Arc<TmuxClient>> {
        let mut clients = lock(&self.clients);
        clients.retain(|_, client| client.strong_count() > 0);
        if let Some(client) = clients
            .get(&lead_pid)
            .and_then(Weak::upgrade)
            .filter(|client| !client.is_closed())
        {
            return Ok(client);
        }
        let mut tmux = self.tmux(lead_pid);
        // `ignore-size`: never resize what another client is showing.
        // `-E`: don't copy this process's environment into the session, where
        // the next teammate would start with it.
        tmux.args(["-C", "attach-session", "-E", "-f", "ignore-size"])
            .args(["-t", SESSION_TARGET]);
        let client = TmuxClient::start(tmux, self.limits)?;
        clients.insert(lead_pid, Arc::downgrade(&client));
        Ok(client)
    }

    /// tmux aimed at one team's server. `-L` rather than a path, so tmux
    /// checks that the socket's folder belongs to this user. `-N` never starts
    /// a server, and `-u` keeps text UTF-8 whatever the server's locale.
    fn tmux(&self, lead_pid: u32) -> Process {
        let mut tmux = Process::new("tmux");
        tmux.args(["-u", "-N", "-L", &socket_name(lead_pid)])
            .env_remove("TMUX")
            .env_remove("TMUX_PANE");
        if let Some(path) = &self.path {
            tmux.env("PATH", path);
        }
        if let Some(dir) = &self.tmux_tmpdir {
            tmux.env("TMUX_TMPDIR", dir);
        }
        tmux
    }
}

fn socket_name(lead_pid: u32) -> String {
    format!("claude-swarm-{lead_pid}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_teammate_id_reads_back_and_refuses_anything_else() {
        let id = TeammateId {
            workspace: Uuid::from_u128(7),
            lead_pid: 412,
            pane: PaneId(3),
        };
        assert_eq!(TeammateId::parse(&id.to_string()), Some(id));
        let workspace = Uuid::from_u128(7);
        for bad in [
            format!("ws-teammate:{workspace}/412"),
            format!("ws-teammate:{workspace}/412/3/4"),
            format!("ws-teammate:{workspace}/../3"),
            format!("ws-teammate:{workspace}/412/%3"),
            "ws-teammate:nope/412/3".into(),
            format!("ws-claude:{workspace}"),
        ] {
            assert_eq!(TeammateId::parse(&bad), None, "{bad}");
        }
    }
}
