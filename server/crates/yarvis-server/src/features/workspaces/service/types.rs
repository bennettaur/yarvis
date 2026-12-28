//! The workspace rows, as Drizzle returned them, and the detail shapes the
//! routes and the other workspace modules read.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
use yarvis_db::Timestamp;

use crate::features::issues::service::IssueLink;
use crate::features::tasks::Task;
use crate::features::workspaces::decision_checks::DecisionCheck;
use crate::features::workspaces::prs::LinkedPr;
use crate::features::workspaces::tracker::RepoTracker;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "workspace_status", rename_all = "snake_case")]
pub enum WorkspaceStatus {
    Creating,
    Active,
    Archiving,
    Archived,
    Error,
}

impl WorkspaceStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Creating => "creating",
            Self::Active => "active",
            Self::Archiving => "archiving",
            Self::Archived => "archived",
            Self::Error => "error",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "workspace_repo_status", rename_all = "snake_case")]
pub enum WorkspaceRepoStatus {
    Pending,
    Provisioning,
    Ready,
    Removed,
    Error,
}

impl WorkspaceRepoStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Provisioning => "provisioning",
            Self::Ready => "ready",
            Self::Removed => "removed",
            Self::Error => "error",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "check_rollup", rename_all = "snake_case")]
pub enum CheckRollup {
    Success,
    Failure,
    Pending,
    None,
}

/// A registered repo: one primary clone that workspaces cut worktrees from.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct Repo {
    pub id: Uuid,
    pub name: String,
    pub owner: String,
    pub repo: String,
    pub clone_url: String,
    pub default_branch: Option<String>,
    pub primary_clone_path: String,
    pub setup_script: Option<String>,
    pub run_script: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub pull_issues: bool,
    #[sqlx(json(nullable))]
    pub tracker: Option<RepoTracker>,
    /// Trimmed prompts by playbook key; see `playbooks.rs`.
    pub playbooks: Value,
    /// Verification report sections its PRs run when none are picked; `None`
    /// for the app's defaults.
    #[sqlx(json(nullable))]
    pub verification_checks: Option<Vec<String>>,
    /// How factory builds reach GitHub: `user` (the user's own login) or
    /// `app` (the yarvis GitHub App).
    pub github_identity: String,
    /// Whether approving a factory PR on this repo needs a hardware security
    /// key's signature.
    pub require_signed_approval: bool,
    /// The least isolation a factory build on this repo gets, whatever its
    /// line says: `host`, `locked` or `container`. `None` for no floor.
    pub min_builder_isolation: Option<String>,
    /// Whether the repo builds and tests on Linux, which `container` needs.
    pub container_builds: bool,
    /// Files and folders, from the repo's root, whose changes a person always
    /// looks at before a factory PR ships.
    pub protected_paths: Vec<String>,
    /// `KEY=op://…` and `KEY=value` lines, made into an env file on request;
    /// see `env_template.rs`. What a reference points to is never here.
    pub env_template: Option<String>,
    /// Where the filled file goes in a worktree. `None` is `.env`.
    pub env_path: Option<String>,
    /// Minutes until a filled file is removed. `None` keeps it until archive.
    pub env_ttl_minutes: Option<i32>,
    /// Questions for the decision model to answer about a PR; see
    /// `decision_checks.rs`.
    #[sqlx(json)]
    pub decision_checks: Vec<DecisionCheck>,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct Workspace {
    pub id: Uuid,
    pub name: String,
    pub slug: String,
    pub status: WorkspaceStatus,
    pub root_path: String,
    pub summary: Option<String>,
    pub merged_pr_url: Option<String>,
    pub error: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub archived_at: Option<Timestamp>,
    /// What the workspace's first agent session should work on, held until
    /// that session is launched. Provisioning writes it to the brief file and
    /// launches the agent itself, so the kick-off survives the UI navigating
    /// away. Server-side only: no route sends it.
    #[sqlx(rename = "pending_issue_prompt")]
    pub pending_brief: Option<String>,
    /// The harness the brief's session runs; `None` is the default.
    pub pending_harness: Option<String>,
    /// Claude Code tools this workspace's sessions start without, written
    /// into its settings as `permissions.deny`. Server-side only.
    #[serde(skip)]
    #[sqlx(default)]
    pub denied_tools: Vec<String>,
    /// A shaping run's workspace, whose sessions get the web fetch hooks.
    #[serde(skip)]
    #[sqlx(default)]
    pub shaping: bool,
    /// A container-built factory run's workspace: the code lives in the
    /// run's container, and there is no checkout on the host to open.
    #[sqlx(default)]
    pub code_in_container: bool,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceRepo {
    pub id: Uuid,
    pub workspace_id: Uuid,
    pub repo_id: Uuid,
    pub status: WorkspaceRepoStatus,
    pub branch: String,
    pub base_branch: String,
    pub worktree_path: String,
    pub setup_log: Option<String>,
    pub setup_exit_code: Option<i32>,
    pub error: Option<String>,
    pub created_at: Timestamp,
    /// The user picked an existing branch rather than having one cut.
    pub existing_branch: bool,
    pub prs_polled_at: Option<Timestamp>,
    pub prs_poll_error: Option<String>,
}

/// The poller's cache of one PR linked to a workspace repo.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceRepoPr {
    pub id: Uuid,
    pub workspace_repo_id: Uuid,
    pub pr_number: i32,
    pub pr_url: Option<String>,
    pub pr_state: Option<String>,
    pub is_draft: Option<bool>,
    pub mergeable: Option<String>,
    pub check_rollup: CheckRollup,
    pub checks: Option<Value>,
    pub last_polled_at: Option<Timestamp>,
    pub last_error: Option<String>,
    pub updated_at: Timestamp,
    pub review_decision: Option<String>,
    pub head_sha: Option<String>,
    pub head_branch: Option<String>,
    /// The user unlinked it; a later search of its branch won't add it back.
    pub dismissed: bool,
}

impl LinkedPr for WorkspaceRepoPr {
    fn pr_number(&self) -> i32 {
        self.pr_number
    }
    fn pr_state(&self) -> Option<&str> {
        self.pr_state.as_deref()
    }
    fn head_branch(&self) -> Option<&str> {
        self.head_branch.as_deref()
    }
    fn dismissed(&self) -> bool {
        self.dismissed
    }
}

/// A worktree `add_extra_worktree` added beside a repo's own.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceExtraWorktree {
    pub id: Uuid,
    pub workspace_repo_id: Uuid,
    pub branch: String,
    pub worktree_path: String,
    pub created_at: Timestamp,
}

/// The env file Yarvis filled in from 1Password in a repo's worktree.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceEnvFile {
    #[serde(skip)]
    pub workspace_repo_id: Uuid,
    pub path: String,
    /// On the file's first line, to tell it from a file the user wrote.
    #[serde(skip)]
    pub marker: Uuid,
    pub written_at: Timestamp,
    /// When it is removed. `None` keeps it until archive.
    pub expires_at: Option<Timestamp>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceRepoDetail {
    #[serde(flatten)]
    pub row: WorkspaceRepo,
    pub repo: Repo,
    /// The repo's main PR (see `prs.rs`), for what needs one.
    pub pr: Option<WorkspaceRepoPr>,
    /// Every PR linked to the repo, the main one first, the unlinked ones left out.
    pub prs: Vec<WorkspaceRepoPr>,
    /// Worktrees added beside this one (`add_extra_worktree`).
    pub extra_worktrees: Vec<WorkspaceExtraWorktree>,
    pub env_file: Option<WorkspaceEnvFile>,
}

impl std::ops::Deref for WorkspaceRepoDetail {
    type Target = WorkspaceRepo;
    fn deref(&self) -> &WorkspaceRepo {
        &self.row
    }
}

impl WorkspaceRepoDetail {
    /// The worktree's folder name inside the workspace.
    pub fn folder(&self) -> &str {
        std::path::Path::new(&self.row.worktree_path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceDetail {
    #[serde(flatten)]
    pub workspace: Workspace,
    pub repos: Vec<WorkspaceRepoDetail>,
    /// The PR number the title shows (see `prs::title_pr_number`).
    pub main_pr_number: Option<i32>,
    pub tasks: Vec<Task>,
    /// GitHub, JIRA and Azure Boards issues linked to this workspace.
    pub issues: Vec<IssueLink>,
}

impl std::ops::Deref for WorkspaceDetail {
    type Target = Workspace;
    fn deref(&self) -> &Workspace {
        &self.workspace
    }
}

/// The slice of a workspace repo's PR cache the list rows render.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceSummaryPr {
    pub repo_name: String,
    pub pr_number: i32,
    pub pr_state: Option<String>,
    pub is_draft: Option<bool>,
    pub mergeable: Option<String>,
    pub check_rollup: CheckRollup,
    pub review_decision: Option<String>,
}

/// The factory run a workspace was made for, as the list names it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceFactoryRun {
    pub id: Uuid,
    /// The run's ticket title. An issue's is text from outside Yarvis.
    pub title: String,
    /// The issue's number; `None` for a ticket written in Yarvis.
    pub source_number: Option<i32>,
}

/// A workspace list row: everything on the workspace except the pending
/// kick-off brief and harness. The brief holds a whole ticket body and is
/// wanted only by the one workspace being opened, and this list is polled for
/// every workspace at once.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceSummary {
    pub id: Uuid,
    pub name: String,
    pub slug: String,
    pub status: WorkspaceStatus,
    pub root_path: String,
    pub summary: Option<String>,
    pub merged_pr_url: Option<String>,
    pub error: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub archived_at: Option<Timestamp>,
    /// Names of the repos in this workspace, for grouping in the sidebar.
    pub repo_names: Vec<String>,
    /// Cached PR state per repo that has one. Repos with no PR are left out.
    pub prs: Vec<WorkspaceSummaryPr>,
    /// The PR number the title shows (see `prs::title_pr_number`). Unlike
    /// `prs`, it is kept after the worktrees are removed.
    pub main_pr_number: Option<i32>,
    /// The last time the user opened the workspace or its agent session wrote
    /// to its transcript, falling back to when it was created. `None` for an
    /// archived workspace, and unless the list was asked `with_activity`.
    pub last_active_at: Option<Timestamp>,
    /// See [`Workspace::code_in_container`].
    pub code_in_container: bool,
    /// The factory run that plans or builds a ticket in this workspace.
    pub factory_run: Option<WorkspaceFactoryRun>,
}

/// A workspace the PR view can link back to, keyed by a cached PR match.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceForPr {
    pub id: Uuid,
    pub name: String,
    pub slug: String,
    pub status: WorkspaceStatus,
    /// The workspace's repo the PR is on, for anchoring a review comment there.
    pub workspace_repo_id: Uuid,
}
