//! Tests for review prep.
//!
//! The provider, settings and verification runs are faked; git is real,
//! against the local `file://` remote the review workspace tests use. The
//! fake `claude` holds each run open until the test writes `release` into its
//! folder, then answers with the section's part of [`report`].

mod archive;
mod routes;
mod service;
mod tools;
mod updates;

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::sync::{Notify, Semaphore};
use uuid::Uuid;
use yarvis_git::{GitFuture, GitRunOptions, GitRunResult, GitRunner};
use yarvis_server::features::agent_runs::service::RunDeps;
use yarvis_server::features::core::HarnessRunEnv;
use yarvis_server::features::pr::models::{
    RunChoice, SecondOpinionConfig, VerificationModel, VerificationRunConfig,
};
use yarvis_server::features::pr::tickets::{LinkedTickets, TicketedPr};
use yarvis_server::features::pr::types::{PrDetail, PrRef};
use yarvis_server::features::review_prep::State as PrepState;
use yarvis_server::features::review_prep::config::ReviewPrepConfig;
use yarvis_server::features::review_prep::deps::{PrepHooks, ReviewPrepDeps};
use yarvis_server::features::review_prep::service::ReviewPrepRow;
use yarvis_server::features::review_prep::size_tier::SizeTierThresholds;
use yarvis_server::features::review_workspaces::State as ReviewState;
use yarvis_server::features::review_workspaces::fake_agents::{
    print_agent_answer, write_agent_answers,
};
use yarvis_server::features::review_workspaces::git::{
    GitCredentials, ReviewGit, ReviewGitOptions, review_git,
};
use yarvis_server::features::review_workspaces::kickoff::{
    KickoffOptions, KickoffResult, KickoffTiming, kick_off_verification,
};
use yarvis_server::features::review_workspaces::service::{PrMeta, ReviewDeps, ReviewResult};
use yarvis_server::features::review_workspaces::verification::run::VerificationDeps;
use yarvis_server::features::review_workspaces::verification::{REPORT_SECTIONS, ReportSection};
use yarvis_server::features::workspaces::State as WorkspacesState;

use crate::common::features::Api;
use crate::review_workspaces_core::fixture::TestRemote;
use crate::review_workspaces_core::kickoff::fake_claude;

pub(crate) fn github(number: i64) -> PrRef {
    PrRef::Github {
        owner: "o".into(),
        repo: "r".into(),
        number,
    }
}

fn report() -> Value {
    let pass = json!({ "status": "pass", "findings": [] });
    json!({
        "summary": "A small change.",
        "mustRead": [{ "path": "src/a.ts", "reason": "The change.", "lines": null, "flags": [] }],
        "changeMap": { "intent": "A small change.", "themes": [] },
        "claims": { "items": [], "gaps": [] },
        "risk": { "level": "low", "clientImpact": "None.", "mitigations": [], "concerns": [] },
        "tests": {
            "status": "issues",
            "findings": [{
                "title": "No test", "detail": "Nothing covers it.", "severity": "medium",
                "path": null, "line": null,
            }],
        },
        "complexity": pass,
        "performance": pass,
        "comments": pass,
        "malice": pass,
        "security": pass,
        "rollout": pass,
        "externalServices": pass,
        "observability": pass,
        "quality": pass,
        "bugs": pass,
        "improvements": pass,
        "approach": { "rating": "no-simpler", "reason": "Fits.", "alternative": "" },
        "secondOpinion": { "status": "pass", "findings": [], "verdicts": [] },
        "flow": { "title": "Flow", "explanation": "How it runs.", "nodes": [], "edges": [] },
    })
}

fn all_on_haiku() -> VerificationRunConfig {
    let haiku = RunChoice {
        model: Some(VerificationModel::Haiku),
        effort: None,
    };
    VerificationRunConfig {
        sections: REPORT_SECTIONS
            .iter()
            .map(|s| (section_name(*s), haiku))
            .collect(),
        // Off, so a test's checks aren't followed by one more run.
        second_opinion: SecondOpinionConfig {
            enabled: false,
            harness: None,
        },
        ..VerificationRunConfig::default()
    }
}

/// Thresholds no PR meets, so a test runs the default checks whatever the test remote's size.
pub(crate) const EVERY_PR_NORMAL: SizeTierThresholds = SizeTierThresholds {
    small_max_lines: -1,
    small_max_files: -1,
    big_min_lines: i64::MAX,
    big_min_files: i64::MAX,
};

/// The provider and git, against the local test remote.
pub(crate) struct FakeReview {
    remote_url: String,
    /// What `git status` answers in a checkout; `None` runs the real one.
    pub(crate) git_status: Arc<Mutex<Option<String>>>,
    /// What `git rev-parse HEAD` answers in a checkout; `None` runs the real one.
    pub(crate) git_head: Arc<Mutex<Option<String>>>,
    /// Holds the next faked `git status` until the test lets it go.
    pub(crate) git_status_hold: Arc<Mutex<Option<GitHold>>>,
    /// While true, every checkout waits before it fetches.
    checkouts_held: tokio::sync::watch::Sender<bool>,
}

/// A git command the test holds: `reached` once it runs, then waiting on `go`.
#[derive(Clone, Default)]
pub(crate) struct GitHold {
    pub(crate) reached: Arc<Notify>,
    pub(crate) go: Arc<Notify>,
}

/// Real git, except `status` and `rev-parse` when the test set what they answer.
struct FakeStatus {
    inner: Arc<dyn GitRunner>,
    status: Arc<Mutex<Option<String>>>,
    head: Arc<Mutex<Option<String>>>,
    status_hold: Arc<Mutex<Option<GitHold>>>,
}

impl GitRunner for FakeStatus {
    fn run(&self, args: Vec<String>, opts: GitRunOptions) -> GitFuture<'_> {
        let hold = match args.first().map(String::as_str) {
            Some("status") => self.status_hold.lock().unwrap().take(),
            _ => None,
        };
        let answer = match args.first().map(String::as_str) {
            Some("status") => self.status.lock().unwrap().clone(),
            Some("rev-parse") => self.head.lock().unwrap().clone(),
            _ => None,
        };
        match answer {
            Some(stdout) => Box::pin(async move {
                if let Some(hold) = hold {
                    hold.reached.notify_one();
                    hold.go.notified().await;
                }
                Ok(GitRunResult {
                    stdout,
                    stderr: String::new(),
                    exit_code: 0,
                })
            }),
            None => self.inner.run(args, opts),
        }
    }
}

#[async_trait]
impl ReviewDeps for FakeReview {
    async fn load_pr(&self, _pr_ref: &PrRef) -> ReviewResult<PrMeta> {
        Ok(PrMeta {
            title: "Feature work".into(),
            author: "octocat".into(),
            head_ref: "feature".into(),
            base_ref: "main".into(),
            from_fork: true,
        })
    }

    async fn remote_url_for(&self, _pr_ref: &PrRef) -> ReviewResult<String> {
        // Only a closed channel errors, and the sender lives as long as `self`.
        let _ = self
            .checkouts_held
            .subscribe()
            .wait_for(|held| !*held)
            .await;
        Ok(self.remote_url.clone())
    }

    async fn credentials_for(&self, _pr_ref: &PrRef) -> Option<GitCredentials> {
        None
    }

    async fn setup_script_for(&self, _pr_ref: &PrRef) -> ReviewResult<Option<String>> {
        Ok(Some("bun install".into()))
    }

    fn git(&self, _options: &ReviewGitOptions) -> ReviewGit {
        let mut git = review_git(&ReviewGitOptions {
            allow_file_protocol: true,
            ..ReviewGitOptions::default()
        });
        git.local = Arc::new(FakeStatus {
            inner: git.local.clone(),
            status: self.git_status.clone(),
            head: self.git_head.clone(),
            status_hold: self.git_status_hold.clone(),
        });
        git
    }

    async fn end_claude_session(&self, _workspace_id: Uuid) -> Result<(), String> {
        Ok(())
    }
}

pub(crate) struct FakeVerification {
    pub(crate) program: Mutex<String>,
    /// Its own, so a fake a test leaves running can't hold another test's slot.
    slots: Arc<Semaphore>,
    pub(crate) settings: Mutex<VerificationRunConfig>,
}

#[async_trait]
impl VerificationDeps for FakeVerification {
    async fn load_detail(&self, _pr_ref: &PrRef) -> Result<PrDetail, String> {
        serde_json::from_value(json!({
            "number": 1, "title": "Feature work", "body": "", "state": "open", "draft": false,
            "author": "octocat", "baseRef": "main", "headRef": "feature", "fromFork": true,
            "headSha": "", "additions": 0, "deletions": 0, "mergeable": "UNKNOWN",
            "hasConflicts": false, "mergeMethods": [], "autoMergeEnabled": false,
            "canEnableAutoMerge": false, "canDisableAutoMerge": false, "checks": [],
            "reviewThreads": [], "reviewers": [],
        }))
        .map_err(|e| e.to_string())
    }

    async fn load_tickets(
        &self,
        _pr_ref: &PrRef,
        _pr: &TicketedPr,
        _named: &[String],
    ) -> Result<LinkedTickets, String> {
        Ok(LinkedTickets {
            tickets: Vec::new(),
            notes: Vec::new(),
        })
    }

    async fn settings(&self) -> Result<VerificationRunConfig, String> {
        Ok(self.settings.lock().unwrap().clone())
    }

    async fn harness_run_env(&self, _harness: &str) -> Result<HarnessRunEnv, String> {
        Err("no harnesses in tests".into())
    }

    fn run_deps(&self) -> RunDeps {
        RunDeps {
            program: Some(self.program.lock().unwrap().clone()),
            instance: Some("test".into()),
            slots: Some(self.slots.clone()),
            ..RunDeps::default()
        }
    }
}

fn section_name(section: ReportSection) -> String {
    serde_json::to_value(section)
        .unwrap()
        .as_str()
        .unwrap()
        .to_string()
}

/// The provider and settings review prep reads, set per test.
pub(crate) struct FakeHooks {
    pub(crate) stack: Mutex<Vec<PrRef>>,
    pub(crate) max_concurrent: AtomicUsize,
    pub(crate) max_ready: AtomicUsize,
    pub(crate) size_tiers: Mutex<SizeTierThresholds>,
    /// `None` answers that the provider can't be asked.
    pub(crate) not_needing_review: Mutex<Option<HashSet<String>>>,
    pub(crate) done: Mutex<Option<HashSet<String>>>,
    pub(crate) done_asked: Mutex<Vec<Vec<String>>>,
    pub(crate) merged_or_closed: Mutex<Option<HashSet<String>>>,
    pub(crate) merged_or_closed_asked: Mutex<Vec<Vec<String>>>,
    pub(crate) unregistered: AtomicBool,
    /// A PR whose registration lookup fails.
    pub(crate) lookup_fails_for: Mutex<Option<i64>>,
    /// The PRs whose prep is waiting on its checks.
    pub(crate) joined: Mutex<Vec<PrRef>>,
}

impl Default for FakeHooks {
    fn default() -> Self {
        Self {
            stack: Mutex::default(),
            max_concurrent: AtomicUsize::new(2),
            max_ready: AtomicUsize::new(5),
            size_tiers: Mutex::new(EVERY_PR_NORMAL),
            not_needing_review: Mutex::new(Some(HashSet::new())),
            done: Mutex::new(Some(HashSet::new())),
            done_asked: Mutex::default(),
            merged_or_closed: Mutex::new(Some(HashSet::new())),
            merged_or_closed_asked: Mutex::default(),
            unregistered: AtomicBool::new(false),
            lookup_fails_for: Mutex::default(),
            joined: Mutex::default(),
        }
    }
}

fn number_of(pr: &PrRef) -> i64 {
    match pr {
        PrRef::Github { number, .. } => *number,
        PrRef::Azure { pr_id, .. } => *pr_id,
    }
}

#[async_trait]
impl PrepHooks for FakeHooks {
    async fn load_stack(&self, pr: &PrRef) -> Result<Vec<PrRef>, String> {
        let stack = self.stack.lock().unwrap().clone();
        Ok(if stack.iter().any(|layer| layer.key() == pr.key()) {
            stack
        } else {
            vec![pr.clone()]
        })
    }

    async fn prep_config(&self) -> ReviewPrepConfig {
        ReviewPrepConfig {
            max_concurrent_verifications: self.max_concurrent.load(Ordering::SeqCst),
            max_ready: self.max_ready.load(Ordering::SeqCst),
        }
    }

    async fn size_tiers(&self) -> SizeTierThresholds {
        *self.size_tiers.lock().unwrap()
    }

    async fn not_needing_review(&self, _refs: &[PrRef]) -> Result<Option<HashSet<String>>, String> {
        Ok(self.not_needing_review.lock().unwrap().clone())
    }

    async fn done_prs(&self, refs: &[PrRef]) -> Result<Option<HashSet<String>>, String> {
        self.done_asked
            .lock()
            .unwrap()
            .push(refs.iter().map(PrRef::key).collect());
        Ok(self.done.lock().unwrap().clone())
    }

    async fn merged_or_closed_prs(
        &self,
        refs: &[PrRef],
    ) -> Result<Option<HashSet<String>>, String> {
        self.merged_or_closed_asked
            .lock()
            .unwrap()
            .push(refs.iter().map(PrRef::key).collect());
        Ok(self.merged_or_closed.lock().unwrap().clone())
    }

    async fn is_registered(&self, pr: &PrRef) -> Result<bool, String> {
        if *self.lookup_fails_for.lock().unwrap() == Some(number_of(pr)) {
            return Err("lookup failed".into());
        }
        Ok(!self.unregistered.load(Ordering::SeqCst))
    }

    fn checks_joined(&self, pr: &PrRef, _run_ids: &[Uuid]) {
        self.joined.lock().unwrap().push(pr.clone());
    }
}

pub(crate) struct PrepEnv {
    pub(crate) api: Api,
    root_dir: tempfile::TempDir,
    pub(crate) remote: TestRemote,
    pub(crate) fake: tempfile::TempDir,
    pub(crate) verification: Arc<FakeVerification>,
    pub(crate) hooks: Arc<FakeHooks>,
    pub(crate) review: Arc<FakeReview>,
    pub(crate) failing_program: String,
}

impl PrepEnv {
    pub(crate) async fn new() -> Self {
        let mut api = Api::new().await;
        let root = tempfile::Builder::new()
            .prefix("yarvis-prep-root-")
            .tempdir()
            .unwrap();
        let remote = TestRemote::new();
        let fake = tempfile::Builder::new()
            .prefix("yarvis-prep-fake-")
            .tempdir()
            .unwrap();
        write_agent_answers(fake.path(), &report()).unwrap();
        let dir = fake.path().display().to_string();
        let hold =
            format!("while [ -d \"{dir}\" ] && [ ! -f \"{dir}/release\" ]; do sleep 0.02; done");
        let program = fake_claude(
            fake.path(),
            "claude",
            // The second opinion takes a while, so a test sees whether it was waited for.
            &format!(
                "input=$(cat)\n{hold}\ncase \"$*\" in *second-opinion*) sleep 1;; esac\n{}",
                print_agent_answer(fake.path())
            ),
        );
        let failing_program = fake_claude(
            fake.path(),
            "claude-fails",
            &format!("cat > /dev/null\n{hold}\necho \"agent blew up\" >&2\nexit 1"),
        );
        let verification = Arc::new(FakeVerification {
            program: Mutex::new(program),
            slots: Arc::new(Semaphore::new(12)),
            settings: Mutex::new(all_on_haiku()),
        });
        let hooks = Arc::new(FakeHooks::default());
        let review = Arc::new(FakeReview {
            remote_url: remote.url.clone(),
            git_status: Arc::default(),
            git_head: Arc::default(),
            git_status_hold: Arc::default(),
            checkouts_held: tokio::sync::watch::Sender::new(false),
        });
        api.state.workspaces = WorkspacesState::with_root(root.path());
        api.state.review_workspaces = ReviewState::default()
            .with_review_deps(review.clone())
            .with_verification_deps(verification.clone())
            .with_kickoff_timing(KickoffTiming {
                poll: Duration::from_millis(25),
                ..KickoffTiming::default()
            });
        api.state.review_prep = PrepState::default().with_hooks(hooks.clone());
        // The kickoff checks the repo is registered itself.
        sqlx::query(
            "INSERT INTO repos (name, owner, repo, clone_url, primary_clone_path) \
             VALUES ('r', 'o', 'r', 'https://github.com/o/r.git', '/nonexistent')",
        )
        .execute(api.db())
        .await
        .unwrap();
        Self {
            api,
            root_dir: root,
            remote,
            fake,
            verification,
            hooks,
            review,
            failing_program,
        }
    }

    pub(crate) fn deps(&self) -> ReviewPrepDeps {
        ReviewPrepDeps::for_state(&self.api.state)
    }

    pub(crate) fn root(&self) -> &std::path::Path {
        self.root_dir.path()
    }

    pub(crate) fn db(&self) -> &sqlx::PgPool {
        self.api.db()
    }

    /// Resolves once `pr`'s prep is waiting on the checks, so a release can't end them before it joins.
    pub(crate) async fn until_checks_joined(&self, pr: &PrRef) {
        self.until(
            &format!("{}'s prep to join its checks", pr.key()),
            || async {
                self.hooks
                    .joined
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|p| p.key() == pr.key())
            },
        )
        .await;
    }

    /// Lets every held fake run answer.
    pub(crate) fn release(&self) {
        std::fs::write(self.fake.path().join("release"), "").unwrap();
    }

    /// Holds every checkout from here until [`Self::release_checkouts`], so
    /// what a test reads can't change under it while one fails in the background.
    pub(crate) fn hold_checkouts(&self) {
        self.review.checkouts_held.send_replace(true);
    }

    pub(crate) fn release_checkouts(&self) {
        self.review.checkouts_held.send_replace(false);
    }

    /// Every prep, alert and kickoff this process started has ended.
    pub(crate) async fn settled(&self) {
        let state = &self.api.state;
        state.review_prep.prep.settled().await;
        state.review_prep.updates.settled().await;
        state.review_workspaces.kickoffs.settled().await;
    }

    pub(crate) async fn until<F, Fut>(&self, what: &str, mut check: F)
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = bool>,
    {
        for _ in 0..400 {
            if check().await {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("timed out waiting for {what}");
    }

    pub(crate) async fn prep_of(&self, pr: &PrRef) -> Option<ReviewPrepRow> {
        sqlx::query_as("SELECT * FROM review_preps WHERE ref_key = $1")
            .bind(pr.key())
            .fetch_optional(self.db())
            .await
            .unwrap()
    }

    pub(crate) async fn state_of(&self, pr: &PrRef) -> Option<String> {
        self.prep_of(pr).await.map(|p| p.state)
    }

    /// Every attention item, oldest first, as its row (snake_case keys).
    pub(crate) async fn attention(&self) -> Vec<Value> {
        self.items("TRUE").await
    }

    /// Review prep's own items; the confirmed kickoff a test starts the checks with rings its own bell.
    pub(crate) async fn prep_items(&self) -> Vec<Value> {
        self.items("session_key LIKE 'raise:system:review-prep:%'")
            .await
    }

    async fn items(&self, filter: &str) -> Vec<Value> {
        let rows: Vec<(Value,)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT to_jsonb(a) FROM attention_items a WHERE {filter} ORDER BY created_at, id"
        )))
        .fetch_all(self.db())
        .await
        .unwrap();
        rows.into_iter().map(|(v,)| v).collect()
    }

    pub(crate) async fn count(&self, table: &str) -> i64 {
        let (n,): (i64,) =
            sqlx::query_as(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
                .fetch_one(self.db())
                .await
                .unwrap();
        n
    }

    /// PR 1 checked out, with the checks started (confirmed) and held open by the fake.
    pub(crate) async fn held_checks(&self, sections: Option<Vec<ReportSection>>) {
        let state = &self.api.state;
        let pr = github(1);
        kick_off_verification(
            state,
            &pr,
            KickoffOptions {
                sections: sections.clone(),
                ..KickoffOptions::default()
            },
        )
        .await
        .unwrap();
        self.until("the checkout", || async {
            self.attention()
                .await
                .iter()
                .any(|a| a["title"].as_str().is_some_and(|t| t.contains("go-ahead")))
        })
        .await;
        sqlx::query("DELETE FROM attention_items")
            .execute(self.db())
            .await
            .unwrap();
        let started = kick_off_verification(
            state,
            &pr,
            KickoffOptions {
                confirmed: true,
                sections,
                ..KickoffOptions::default()
            },
        )
        .await
        .unwrap();
        assert!(
            matches!(started, KickoffResult::Started(_)),
            "expected started, got {started:?}"
        );
    }
}

impl Drop for PrepEnv {
    fn drop(&mut self) {
        // Ends any fake still holding a run open.
        let _ = std::fs::write(self.fake.path().join("release"), "");
    }
}
