//! Per-repo locks, provisioning and archivals in progress, and the pieces of
//! the workspace flow a test swaps out: where workspaces live, the git runner,
//! how a kick-off session starts and how a linked issue is closed.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use uuid::Uuid;
use yarvis_git::GitRunner;

use super::service::{ArchiveHandle, IssueCloser, ProvisionRun, SessionStarter};
use super::ticket_draft::TicketFilings;
use crate::features::lib::keyed_lock::KeyedLock;

#[derive(Clone)]
pub struct State {
    inner: Arc<Inner>,
}

struct Inner {
    root: PathBuf,
    git: Arc<dyn GitRunner>,
    starter: Option<SessionStarter>,
    issue_closer: Option<IssueCloser>,
    /// Serializes mutations to a repo's primary clone across concurrent
    /// workspaces, keyed by repo id.
    repo_locks: KeyedLock,
    /// Provisioning runs in flight, by workspace id.
    provisioning: Mutex<HashMap<Uuid, Arc<ProvisionRun>>>,
    /// Teardowns in flight, by workspace id, so a second request joins the
    /// running archive instead of racing it over the same worktrees.
    archivals: Mutex<HashMap<Uuid, ArchiveHandle>>,
    /// The `op` program env templates are filled with; `None` is the
    /// installed one.
    op_bin: Option<PathBuf>,
    ticket_filings: TicketFilings,
    /// Held while a teardown is started, by workspace id, so two requests
    /// can't both find none running.
    archive_starts: KeyedLock,
}

impl Default for State {
    fn default() -> Self {
        Self::with_root(default_root())
    }
}

/// `YARVIS_WORKSPACES_ROOT`, else `~/dev/yarvis-workspaces`.
fn default_root() -> PathBuf {
    if let Some(root) = std::env::var_os("YARVIS_WORKSPACES_ROOT") {
        return PathBuf::from(root);
    }
    let home = std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from);
    home.join("dev").join("yarvis-workspaces")
}

impl State {
    /// Workspaces under `root`, with the hardened git runner and the core's
    /// session launcher.
    pub fn with_root(root: impl Into<PathBuf>) -> Self {
        Self::build(
            root.into(),
            Arc::new(yarvis_git::default_git_runner().clone()),
            None,
            None,
            None,
        )
    }

    fn build(
        root: PathBuf,
        git: Arc<dyn GitRunner>,
        starter: Option<SessionStarter>,
        issue_closer: Option<IssueCloser>,
        op_bin: Option<PathBuf>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                root,
                git,
                starter,
                issue_closer,
                repo_locks: KeyedLock::new(),
                provisioning: Mutex::default(),
                archivals: Mutex::default(),
                op_bin,
                ticket_filings: TicketFilings::default(),
                archive_starts: KeyedLock::new(),
            }),
        }
    }

    /// The same state with every git command going to `git`. For tests.
    pub fn with_git(&self, git: Arc<dyn GitRunner>) -> Self {
        Self::build(
            self.inner.root.clone(),
            git,
            self.inner.starter.clone(),
            self.inner.issue_closer.clone(),
            self.inner.op_bin.clone(),
        )
    }

    /// The same state with kick-off sessions started by `starter` instead of
    /// the core. For tests.
    pub fn with_starter(
        &self,
        starter: impl Fn(
            crate::features::core::SpawnAgentSession,
        ) -> BoxFuture<'static, Result<(), String>>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        Self::build(
            self.inner.root.clone(),
            self.inner.git.clone(),
            Some(Arc::new(starter)),
            self.inner.issue_closer.clone(),
            self.inner.op_bin.clone(),
        )
    }

    /// The same state with linked issues closed by `closer` instead of their
    /// trackers. For tests.
    pub fn with_issue_closer(&self, closer: IssueCloser) -> Self {
        Self::build(
            self.inner.root.clone(),
            self.inner.git.clone(),
            self.inner.starter.clone(),
            Some(closer),
            self.inner.op_bin.clone(),
        )
    }

    /// The same state with env templates filled by the program at `op_bin`
    /// instead of the installed 1Password CLI. For tests.
    pub fn with_op_bin(&self, op_bin: impl Into<PathBuf>) -> Self {
        Self::build(
            self.inner.root.clone(),
            self.inner.git.clone(),
            self.inner.starter.clone(),
            self.inner.issue_closer.clone(),
            Some(op_bin.into()),
        )
    }

    pub(crate) fn op_bin(&self) -> Option<PathBuf> {
        self.inner.op_bin.clone()
    }

    /// Where workspaces and the primary clones (`.repos/`) live.
    pub fn root(&self) -> &Path {
        &self.inner.root
    }

    pub fn git(&self) -> &dyn GitRunner {
        self.inner.git.as_ref()
    }

    pub fn git_arc(&self) -> Arc<dyn GitRunner> {
        self.inner.git.clone()
    }

    pub(crate) fn starter(&self) -> Option<&SessionStarter> {
        self.inner.starter.as_ref()
    }

    pub(crate) fn issue_closer(&self) -> Option<&IssueCloser> {
        self.inner.issue_closer.as_ref()
    }

    pub fn repo_locks(&self) -> &KeyedLock {
        &self.inner.repo_locks
    }

    pub(crate) fn ticket_filings(&self) -> &TicketFilings {
        &self.inner.ticket_filings
    }

    pub(crate) fn provisioning(
        &self,
    ) -> std::sync::MutexGuard<'_, HashMap<Uuid, Arc<ProvisionRun>>> {
        self.inner
            .provisioning
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Whether a provisioning run is in flight for the workspace.
    pub fn is_provisioning(&self, workspace_id: Uuid) -> bool {
        self.provisioning().contains_key(&workspace_id)
    }

    pub(crate) fn archive_starts(&self) -> &KeyedLock {
        &self.inner.archive_starts
    }

    pub(crate) fn archivals(&self) -> std::sync::MutexGuard<'_, HashMap<Uuid, ArchiveHandle>> {
        self.inner
            .archivals
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }
}
