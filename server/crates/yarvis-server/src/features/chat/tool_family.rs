//! The contract between `chat::builtin_tools` and every module that ships
//! agent tools. A module's `tools.rs` builds one `ToolFamily` from `ToolDeps`.
//!
//! Each tool carries its own `Confirm` and `scheduled_task_ok`, so a module
//! adds tools without editing a shared list. `chat::destructive_tools`
//! derives the confirmation sets from the families, and a test pins those
//! sets to fixed lists of tool names.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::Value;
use uuid::Uuid;
use yarvis_llm::generate::Tool;

use crate::AppState;
use crate::features::web::usage::WebUse;

/// Everything a family's factory may read. One per turn. Built inert for the
/// registry's metadata read (`ToolDeps::for_metadata`), so a factory must not
/// touch the database or a provider until a tool's `execute` runs.
#[derive(Clone)]
pub struct ToolDeps {
    /// Database, settings, secrets, hubs.
    pub state: AppState,
    /// The chat session the turn belongs to.
    pub session_id: String,
    /// Collects a `request_attention` call for the caller to act on.
    pub attention: Arc<Mutex<AttentionState>>,
    /// Whether sessions this turn starts should be remotely controllable.
    /// Also changes the wording of two workspace tool descriptions.
    pub remote_control: bool,
    /// Which third-party content this turn has read, for its approvals.
    pub untrusted_reads: Arc<UntrustedReads>,
    /// Whether the user can answer a question from the attention bell. False
    /// on Telegram, in a heads-down pass and in a delegated run: the question
    /// tools are left out there, so a pass keeps its own `ask_user`.
    pub at_the_app: bool,
    /// A turn nobody watches (a heads-down pass); what it records is its own.
    pub unattended: bool,
    /// A specialist run, from a Jobs-tab job or a delegation.
    pub specialist_run: bool,
    /// What a task scheduled from this turn inherits. `None` off a chat turn.
    pub scheduled_task: Option<ScheduledTaskTurnContext>,
    /// What the turn or run did on the web and in the user's browser.
    pub web: Arc<WebUse>,
    /// Every registered repo that is, or shares an owner and name with, a repo
    /// some line's feeder reads. The issue tools ask before a chat call on
    /// one. Read once per turn, since a confirm check can't reach the database.
    pub feeder_repos: Arc<HashSet<Uuid>>,
}

impl ToolDeps {
    /// Deps for reading names, descriptions and schemas only. `remote_control`
    /// is false and `at_the_app` true, so every family is present.
    pub fn for_metadata(state: &AppState) -> Self {
        Self {
            state: state.clone(),
            session_id: String::new(),
            attention: Arc::default(),
            remote_control: false,
            untrusted_reads: Arc::default(),
            at_the_app: true,
            unattended: false,
            specialist_run: false,
            scheduled_task: None,
            web: Arc::default(),
            feeder_repos: Arc::default(),
        }
    }

    /// Who an artifact this turn writes is attributed to.
    pub fn artifact_writer(&self) -> ArtifactWriter {
        if self.unattended {
            ArtifactWriter::HeadsDown
        } else if self.specialist_run {
            ArtifactWriter::Specialist
        } else {
            ArtifactWriter::Chat
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct AttentionState {
    pub requested: bool,
    pub reason: Option<String>,
    /// How many items `raise_attention` has put in the bell this turn.
    pub raised: u32,
}

/// Atomics, because the tools that read third-party text set these flags
/// while the approval wrapper reads them.
#[derive(Debug, Default)]
pub struct UntrustedReads {
    pub has_read_web_page: AtomicBool,
    /// An artifact marked untrusted, such as one a heads-down pass wrote.
    pub has_read_untrusted_artifact: AtomicBool,
    /// A workspace session's reply, which it may have written from what it read.
    pub has_read_session_reply: AtomicBool,
    /// Page titles from the browsing history, which the pages wrote.
    pub has_read_browsing_history: AtomicBool,
    /// Text from the user's own tabs. Only the browsing history asks because
    /// of it, so moving around a site like Slack doesn't ask at every step.
    pub has_read_browser_page: AtomicBool,
    /// The message itself quotes a page (side panel). Set when the turn starts.
    pub message_quotes_page: AtomicBool,
    /// The message is what people said in a meeting.
    pub message_is_meeting: bool,
}

impl UntrustedReads {
    pub fn new(message_quotes_page: bool) -> Self {
        let reads = Self::default();
        reads
            .message_quotes_page
            .store(message_quotes_page, Ordering::Relaxed);
        reads
    }

    /// Whether the turn's next request may come from something it read rather
    /// than from the user.
    pub fn any(&self) -> bool {
        self.has_read_browsing_history.load(Ordering::Relaxed)
            || self.any_besides_browsing_history()
    }

    /// [`any`](Self::any) without the browsing history, so a second search of
    /// it in one turn doesn't ask because of the first.
    pub fn any_besides_browsing_history(&self) -> bool {
        self.has_read_web_page.load(Ordering::Relaxed)
            || self.has_read_untrusted_artifact.load(Ordering::Relaxed)
            || self.has_read_session_reply.load(Ordering::Relaxed)
            || self.message_quotes_page.load(Ordering::Relaxed)
    }
}

#[derive(Debug, Clone)]
pub struct ScheduledTaskTurnContext {
    pub provider: Option<String>,
    pub model: Option<String>,
    /// 0 when this isn't a scheduled task's turn.
    pub attempt: u32,
    /// Becomes the parent of any task this turn schedules.
    pub scheduled_task_id: Option<String>,
    pub origin: ScheduledTaskOrigin,
}

/// Where a scheduled task came from (`chat_scheduled_tasks.origin`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ScheduledTaskOrigin {
    Chat,
    HeadsDown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ArtifactWriter {
    Chat,
    HeadsDown,
    Specialist,
}

/// The registry policy a family's tools are seeded with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolPolicy {
    /// In every turn's context.
    Always,
    /// Reached through `search_tools` and `mount_tools`.
    Search,
    Disabled,
}

/// When a built-in asks the user before it runs, on top of how the turn was
/// composed.
#[derive(Clone)]
pub enum Confirm {
    /// Never asks (most tools).
    Never,
    /// Asks on every turn, typed or spoken: it reaches people outside this
    /// machine and can't be taken back. A family can also pick it for one kind
    /// of turn, as memory does for what was said in a meeting.
    Always,
    /// Asks on a spoken turn, a scheduled-task turn, or once the turn has
    /// read untrusted content.
    Destructive,
    /// [`Confirm::Destructive`], and on a typed turn it also asks when `when`
    /// holds for the call's arguments. Used for `send_workspace_slash_command`
    /// (anything but a bare `/compact`), `start_pr_verification_report`
    /// (`confirmed`, `model` or `effort` given), `start_pr_guided_review`
    /// (`regenerate`), `delegate` (`browser`), and `create_repo_issue` and `update_repo_issue` (a repo
    /// some line's feeder reads).
    DestructiveOr(ConfirmWhen),
    /// Asks when `when` holds. Used for `update_artifact`, `read_web_page`,
    /// `search_browsing_history` and [`Confirm::after_browsing_history`], whose
    /// conditions read `spoken` and `reads` themselves.
    When(ConfirmWhen),
}

impl Confirm {
    /// Asks once the turn has read the browsing history, for a tool whose text
    /// would outlive that history or be read outside the chat. Only a turn at
    /// the app can read it, so other surfaces never ask.
    pub fn after_browsing_history(deps: &ToolDeps) -> Self {
        if !deps.at_the_app {
            return Self::Never;
        }
        Self::When(Arc::new(|input| {
            input
                .reads
                .has_read_browsing_history
                .load(Ordering::Relaxed)
        }))
    }
}

/// Decided at call time, so it can read the turn's `UntrustedReads` and
/// arguments.
pub type ConfirmWhen = Arc<dyn Fn(&ConfirmInput<'_>) -> bool + Send + Sync>;

pub struct ConfirmInput<'a> {
    pub args: &'a Value,
    /// Whether the user didn't proof-read the turn: spoken, a scheduled
    /// task's, or from the browser side panel.
    pub spoken: bool,
    pub reads: &'a UntrustedReads,
    /// Whether the user typed this URL in the conversation.
    pub is_user_given_url: &'a (dyn Fn(&str) -> bool + Send + Sync),
}

/// One built-in, with the metadata the registry and the approval wrapper need.
#[derive(Clone)]
pub struct FamilyTool {
    pub tool: Arc<dyn Tool>,
    pub confirm: Confirm,
    /// Offered on a scheduled task's turn: reads, reports and schedules only,
    /// never writes.
    pub scheduled_task_ok: bool,
}

impl FamilyTool {
    pub fn plain(tool: Arc<dyn Tool>) -> Self {
        Self {
            tool,
            confirm: Confirm::Never,
            scheduled_task_ok: false,
        }
    }
}

/// What a module's `tools(deps)` returns.
#[derive(Clone)]
pub struct ToolFamily {
    /// The family key (`tasks`, `githubIssues`, `prReview`, ...).
    /// The registry seeds policy by it, so it stays camelCase, as stored rows
    /// already name it.
    pub name: &'static str,
    /// The policy a new registry row gets. An existing row keeps the user's choice.
    pub policy: ToolPolicy,
    pub tools: Vec<FamilyTool>,
}

impl ToolFamily {
    pub fn empty(name: &'static str, policy: ToolPolicy) -> Self {
        Self {
            name,
            policy,
            tools: Vec::new(),
        }
    }
}
