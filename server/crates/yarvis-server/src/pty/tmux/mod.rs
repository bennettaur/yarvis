//! The terminals of an agent team's split-pane teammates.
//!
//! With `teammateMode` set to `tmux`, Claude Code runs each teammate in a pane
//! of a tmux server of its own, on the socket `claude-swarm-<lead's pid>`.
//! Yarvis attaches there as one more tmux client, only while someone is
//! viewing a teammate, and serves each pane over `/api/pty/{id}`.
//!
//! It must not change how teammates start or run, or what the user's own tmux
//! client shows. So it attaches with flags that leave other clients' sizes and
//! the session's environment alone, and never starts a server. Once attached,
//! it sends only what `protocol::Command` can build. The only other tmux
//! commands it runs are the attach itself and a fixed `list-panes`.

mod client;
mod protocol;

use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use tokio::process::Command as Process;
use tokio::time::timeout;
use uuid::Uuid;

use super::session::{Attach, Limits, lock};
use client::{Pane, TmuxClient};
use protocol::{PANE_FORMAT, SESSION_TARGET, WINDOW_TARGET, parse_number};
pub use protocol::{PaneId, PaneInfo};

/// Session ids that name a teammate's terminal. No shell ever starts under one.
pub const TEAMMATE_PREFIX: &str = "ws-teammate:";

/// How long tmux gets to answer. It answers at once unless its server hangs
/// or is suspended, and then a request would hold its connection for good.
const TMUX_WAIT: Duration = Duration::from_secs(10);

/// Why a terminal couldn't be opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenError {
    /// Retrying won't help. The client is shown why.
    Refused(String),
    /// Trying again may work.
    Failed(String),
}

impl OpenError {
    fn pane_closed() -> Self {
        Self::Refused("that teammate's terminal has closed".into())
    }

    fn lost() -> Self {
        Self::Failed("lost the connection to the team's tmux server".into())
    }
}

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
    tmux: Arc<TmuxClient>,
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

    /// Types into the pane. Only a viewer's own socket may.
    pub(in crate::pty) async fn input(&self, data: Vec<u8>) {
        self.tmux.input(&self.pane, data).await;
    }
}

/// The teams' tmux servers and Yarvis's clients of them.
pub struct Teams {
    /// The `PATH` to look tmux up on. `None` means yarvis-server's own.
    path: Option<String>,
    /// `TMUX_TMPDIR` for tmux. `None` means yarvis-server's own.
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
        self.tmux_tmpdir()
            .unwrap_or_else(|| "/tmp".into())
            .join(format!("tmux-{uid}"))
            .join(socket_name(lead_pid))
            .exists()
    }

    fn tmux_tmpdir(&self) -> Option<PathBuf> {
        self.tmux_tmpdir
            .clone()
            .or_else(|| std::env::var_os("TMUX_TMPDIR").map(PathBuf::from))
    }

    /// The panes of this lead's team. Empty when tmux refuses to list them,
    /// as it does once the team's server has gone. Fails with `NotFound` when
    /// tmux isn't installed where yarvis-server looks.
    pub async fn panes(&self, lead_pid: u32) -> io::Result<Vec<PaneInfo>> {
        list_panes(self.listing(lead_pid)).await
    }

    /// Opens a pane for viewing, attaching to the team's server when nobody
    /// else is. The caller has checked that `lead_pid` is one of Yarvis's own
    /// sessions.
    pub async fn open(&self, lead_pid: u32, pane: PaneId) -> Result<Viewer, OpenError> {
        if !self.has_socket(lead_pid) {
            return Err(OpenError::pane_closed());
        }
        let client = self.client(lead_pid).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => OpenError::Refused("tmux isn't installed".into()),
            _ => OpenError::Failed(format!("couldn't run tmux: {e}")),
        })?;
        let pane = timeout(TMUX_WAIT, client.open(pane))
            .await
            .map_err(|_| OpenError::Failed("the team's tmux server isn't answering".into()))??;
        Ok(Viewer { tmux: client, pane })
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
        let client = TmuxClient::start(tmux, self.listing(lead_pid), self.limits)?;
        clients.insert(lead_pid, Arc::downgrade(&client));
        Ok(client)
    }

    fn listing(&self, lead_pid: u32) -> Process {
        let mut tmux = self.tmux(lead_pid);
        tmux.args(["list-panes", "-s", "-t", WINDOW_TARGET, "-F", PANE_FORMAT]);
        tmux
    }

    /// tmux aimed at one team's server. `-L` rather than a path, so tmux
    /// checks that the socket's folder belongs to this user. `-N` never starts
    /// a server, and `-u` keeps text UTF-8 whatever yarvis-server's locale.
    ///
    /// A tmux client sends its whole environment to the server it attaches
    /// to, so it gets none of this process's, which can hold the database's
    /// URL.
    fn tmux(&self, lead_pid: u32) -> Process {
        let mut tmux = Process::new("tmux");
        tmux.args(["-u", "-N", "-L", &socket_name(lead_pid)])
            .env_clear()
            .env("TERM", "xterm-256color");
        let path = self.path.clone().map(Into::into);
        for (name, value) in [
            ("PATH", path.or_else(|| std::env::var_os("PATH"))),
            ("HOME", std::env::var_os("HOME")),
            ("TMUX_TMPDIR", self.tmux_tmpdir().map(Into::into)),
        ] {
            if let Some(value) = value {
                tmux.env(name, value);
            }
        }
        tmux
    }
}

/// Runs a [`Teams::listing`].
async fn list_panes(mut listing: Process) -> io::Result<Vec<PaneInfo>> {
    let output = timeout(TMUX_WAIT, listing.kill_on_drop(true).output())
        .await
        .map_err(|_| io::ErrorKind::TimedOut)??;
    let refusal = String::from_utf8_lossy(&output.stderr);
    // A team that finished leaves its socket behind, so this one is expected.
    if !output.status.success() && !refusal.starts_with("no server running") {
        tracing::warn!("[teammates] tmux wouldn't list panes: {}", refusal.trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(PaneInfo::parse)
        .filter(|pane| !pane.dead)
        .collect())
}

fn socket_name(lead_pid: u32) -> String {
    format!("claude-swarm-{lead_pid}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tmux client hands its environment to the team's server, and this
    /// process's can hold the database's URL.
    #[tokio::test]
    async fn tmux_gets_none_of_this_processs_environment_and_starts_no_server() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let tmux = dir.path().join("tmux");
        std::fs::write(
            &tmux,
            // Names only, so a failure doesn't print anyone's secrets.
            "#!/bin/sh\n{ echo \"args $*\"; /usr/bin/env | /usr/bin/cut -d= -f1; } > \"$0.log\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&tmux, std::fs::Permissions::from_mode(0o755)).unwrap();
        let limits = Limits {
            scrollback_cap: 4096,
            client_queue: 64,
        };
        let path = dir.path().display().to_string();
        let teams = Teams::new(Some(path), Some(dir.path().into()), limits);
        teams.panes(412).await.unwrap();

        let log = std::fs::read_to_string(dir.path().join("tmux.log")).unwrap();
        assert!(log.starts_with("args -u -N -L claude-swarm-412 "), "{log}");
        assert!(log.contains("\nTMUX_TMPDIR\n"), "{log}");
        // Cargo sets this for every test it runs.
        assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());
        assert!(!log.contains("CARGO_MANIFEST_DIR"), "{log}");
    }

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
