use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use super::cache::ShaCache;
use super::claude_session::ReviewClaudeDeps;
use super::drafts::DraftPoster;
use super::evidence_routes::EvidenceSource;
use super::kickoff::{KickoffTiming, Kickoffs};
use super::mutation_testing::MutationState;
use super::progress::Progress;
use super::queue::Queues;
use super::service::ReviewDeps;
use super::session_review::SessionReviews;
use super::verification::run::VerificationDeps;
use crate::features::lib::keyed_lock::KeyedLock;

/// Review reads, keyed by sha. 64 MB holds the changed-file lists, trees and
/// open files of a good few large PRs; past that the least recently read go.
const CACHE_BUDGET: usize = 64 * 1024 * 1024;

/// How often a checkout has begun or ended in each worktree, so a run can tell whether the files
/// it read stayed as they were.
#[derive(Clone, Default)]
pub struct Checkouts(Arc<Mutex<HashMap<String, u64>>>);

impl Checkouts {
    pub fn count(&self, worktree: &str) -> u64 {
        let counts = self.0.lock().unwrap_or_else(|e| e.into_inner());
        counts.get(worktree).copied().unwrap_or_default()
    }

    pub fn add(&self, worktree: &str) {
        let mut counts = self.0.lock().unwrap_or_else(|e| e.into_inner());
        *counts.entry(worktree.to_string()).or_default() += 1;
    }
}

/// Progress and mutation-run registries, verification queues, the SHA cache and per-workspace locks.
#[derive(Clone)]
pub struct State {
    /// Clone, refresh and setup runs per review PR.
    pub progress: Progress,
    pub cache: ShaCache,
    /// Starting a workspace's Ask Claude session, starting a refresh or a
    /// resumed clone, and removing what the session reads take this, keyed by
    /// workspace, so a start can't land between a removal ending the session
    /// and deleting the checkout, and no clone or refresh starts on a PR
    /// being removed.
    pub workspace_lock: KeyedLock,
    /// Serializes what changes a review clone's refs, config or worktree
    /// list: clone, fetch, registering a worktree, and restoring the config
    /// after setup. Checkouts and reads don't hold it, so one PR's slow
    /// checkout never queues another PR's fetch behind it.
    pub clone_lock: KeyedLock,
    pub checkouts: Checkouts,
    /// One PR's drafts change one writer at a time, so a sync can't delete or
    /// rewrite a draft the reviewer is answering, and two clicks can't post
    /// the same drafts twice. Each write also re-checks the row's status,
    /// which covers a second app instance on the same database except for two
    /// posts at once.
    pub draft_lock: KeyedLock,
    /// A test's provider, remote and git; `None` uses the real ones
    /// (`service::review_deps`).
    pub review_deps: Option<Arc<dyn ReviewDeps>>,
    /// A test's Ask Claude spawn and kill; `None` goes to the core.
    pub claude_deps: Option<Arc<dyn ReviewClaudeDeps>>,
    /// A test's provider for posting drafts; `None` posts to GitHub or Azure.
    pub draft_poster: Option<Arc<dyn DraftPoster>>,
    /// Mutation-testing passes in flight, and a test's fakes for them.
    pub mutation: MutationState,
    /// A test's provider detail, tickets, settings and harness for
    /// verification runs; `None` uses the real ones.
    pub verification_deps: Option<Arc<dyn VerificationDeps>>,
    /// Background waits for checkouts the assistant asked to verify.
    pub kickoffs: Kickoffs,
    pub kickoff_timing: KickoffTiming,
    /// Verification queues this server runs or ran.
    pub queues: Queues,
    /// Reviews coding sessions asked for before opening a PR.
    pub session_reviews: SessionReviews,
    /// A test's provider for a PR's evidence and upstack layers; `None` reads
    /// the real one.
    pub evidence_source: Option<EvidenceSource>,
    /// Where verification and re-review runs make their context folders;
    /// `None` is the system temp folder. Tests give each server its own, so
    /// one test never sees another's folders.
    pub context_root: Option<std::path::PathBuf>,
}

impl State {
    /// The folder run context folders are made in.
    pub fn context_root(&self) -> std::path::PathBuf {
        self.context_root.clone().unwrap_or_else(std::env::temp_dir)
    }

    /// The same state with `deps` in place of the real provider, remote and
    /// git. For tests.
    pub fn with_review_deps(mut self, deps: Arc<dyn ReviewDeps>) -> Self {
        self.review_deps = Some(deps);
        self
    }

    /// The same state with Ask Claude sessions spawned and killed by `deps`
    /// instead of the core. For tests.
    pub fn with_claude_deps(mut self, deps: Arc<dyn ReviewClaudeDeps>) -> Self {
        self.claude_deps = Some(deps);
        self
    }

    /// The same state with accepted drafts sent to `poster`. For tests.
    pub fn with_draft_poster(mut self, poster: Arc<dyn DraftPoster>) -> Self {
        self.draft_poster = Some(poster);
        self
    }

    /// The same state with checkouts polled and waited for on `timing`. For
    /// tests.
    pub fn with_kickoff_timing(mut self, timing: KickoffTiming) -> Self {
        self.kickoff_timing = timing;
        self
    }

    /// The same state with verification runs reading through `deps`. For
    /// tests.
    pub fn with_verification_deps(mut self, deps: Arc<dyn VerificationDeps>) -> Self {
        self.verification_deps = Some(deps);
        self
    }
}

impl Default for State {
    fn default() -> Self {
        Self {
            progress: Progress::default(),
            cache: ShaCache::new(CACHE_BUDGET),
            workspace_lock: KeyedLock::new(),
            clone_lock: KeyedLock::new(),
            checkouts: Checkouts::default(),
            draft_lock: KeyedLock::new(),
            review_deps: None,
            claude_deps: None,
            draft_poster: None,
            mutation: MutationState::default(),
            verification_deps: None,
            kickoffs: Kickoffs::default(),
            kickoff_timing: KickoffTiming::default(),
            queues: Queues::default(),
            session_reviews: SessionReviews::default(),
            evidence_source: None,
            context_root: None,
        }
    }
}
