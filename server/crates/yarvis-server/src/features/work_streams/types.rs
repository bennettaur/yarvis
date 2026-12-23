//! The thing a work-stream link points at (`work_stream_links.ref`), read by
//! heads-down, workspaces and issues.

use serde::{Deserialize, Serialize};

/// A message is identified by `message_ref`: its id or permalink when the
/// tool that read it gave one, or the author and time as shown when it
/// didn't (the Chrome extension gives neither).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum WorkStreamLinkRef {
    #[serde(rename_all = "camelCase")]
    Ticket {
        provider: TicketProvider,
        key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Workspace { workspace_id: String },
    #[serde(rename_all = "camelCase")]
    Pr { provider: PrProvider, url: String },
    #[serde(rename_all = "camelCase")]
    Message {
        channel: String,
        conversation: String,
        message_ref: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        author: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    ReviewRequest {
        channel: String,
        conversation: String,
        message_ref: String,
        /// When the request was posted, so the loop can tell when it is due
        /// a bump.
        sent_at: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pr_url: Option<String>,
        /// Who it tagged, by the handle the channel uses.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tagged: Option<Vec<String>>,
    },
}

impl WorkStreamLinkRef {
    /// The PR, ticket or workspace in one line. `None` for a message.
    pub fn target(&self) -> Option<String> {
        match self {
            Self::Pr { url, .. } => Some(format!("PR {url}")),
            Self::Ticket { key, .. } => Some(format!("ticket {key}")),
            Self::Workspace { workspace_id } => Some(format!("workspace {workspace_id}")),
            Self::Message { .. } | Self::ReviewRequest { .. } => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TicketProvider {
    Github,
    Jira,
    AzureBoards,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PrProvider {
    Github,
    Azure,
}

impl WorkStreamLinkRef {
    pub fn kind(&self) -> WorkStreamLinkKind {
        match self {
            Self::Ticket { .. } => WorkStreamLinkKind::Ticket,
            Self::Workspace { .. } => WorkStreamLinkKind::Workspace,
            Self::Pr { .. } => WorkStreamLinkKind::Pr,
            Self::Message { .. } => WorkStreamLinkKind::Message,
            Self::ReviewRequest { .. } => WorkStreamLinkKind::ReviewRequest,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "kebab-case")]
#[sqlx(type_name = "work_stream_link_kind", rename_all = "kebab-case")]
pub enum WorkStreamLinkKind {
    Ticket,
    Workspace,
    Pr,
    Message,
    ReviewRequest,
}

/// Who made a link: a chat turn the user typed or spoke in, a heads-down
/// pass, or the factory handing its PR to a ship stream. Only a chat turn's
/// link counts as the user's go-ahead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "kebab-case")]
#[sqlx(type_name = "work_stream_link_source", rename_all = "kebab-case")]
pub enum WorkStreamLinkSource {
    Chat,
    HeadsDown,
    Factory,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "kebab-case")]
#[sqlx(type_name = "work_stream_status", rename_all = "kebab-case")]
pub enum WorkStreamStatus {
    Active,
    WaitingOnUser,
    WaitingOnOthers,
    Done,
    Dropped,
}

impl WorkStreamStatus {
    pub const ALL: [Self; 5] = [
        Self::Active,
        Self::WaitingOnUser,
        Self::WaitingOnOthers,
        Self::Done,
        Self::Dropped,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::WaitingOnUser => "waiting-on-user",
            Self::WaitingOnOthers => "waiting-on-others",
            Self::Done => "done",
            Self::Dropped => "dropped",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.as_str() == raw)
    }

    /// Done and dropped close a stream.
    pub fn is_closed(self) -> bool {
        matches!(self, Self::Done | Self::Dropped)
    }

    pub fn is_open(self) -> bool {
        !self.is_closed()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "lowercase")]
#[sqlx(type_name = "work_stream_kind", rename_all = "lowercase")]
pub enum WorkStreamKind {
    Work,
    Watch,
}

/// A note on a work stream: the same shape as a todo's progress note.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkStreamNote {
    pub at: String,
    pub text: String,
}

// The stages a ship stream goes through, in order. Up to `merge` the PR is
// readied; after it, the merged change is followed into production.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ShipStage {
    Ci,
    Reviewer,
    Feedback,
    StagingTest,
    Merge,
    Deploy,
    MonitorDeploy,
    MonitorProduction,
    TestProduction,
    Done,
}

impl ShipStage {
    pub const ALL: [Self; 10] = [
        Self::Ci,
        Self::Reviewer,
        Self::Feedback,
        Self::StagingTest,
        Self::Merge,
        Self::Deploy,
        Self::MonitorDeploy,
        Self::MonitorProduction,
        Self::TestProduction,
        Self::Done,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ci => "ci",
            Self::Reviewer => "reviewer",
            Self::Feedback => "feedback",
            Self::StagingTest => "staging_test",
            Self::Merge => "merge",
            Self::Deploy => "deploy",
            Self::MonitorDeploy => "monitor_deploy",
            Self::MonitorProduction => "monitor_production",
            Self::TestProduction => "test_production",
            Self::Done => "done",
        }
    }

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|s| *s == self).unwrap_or(0)
    }
}

impl std::fmt::Display for ShipStage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How a stage ended. A failed stage stays current until it is retried and passes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ShipStageOutcome {
    Done,
    Skipped,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShipStageResult {
    pub status: ShipStageOutcome,
    pub at: String,
    /// Why, in the pass's words, or why the app skipped it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// One line of what ran and what was seen after merge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShipLogEntry {
    pub at: String,
    pub stage: ShipStage,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkStreamShip {
    /// The GitHub PR being shipped.
    pub repo: String,
    pub number: i64,
    pub url: String,
    pub stage: ShipStage,
    #[serde(default)]
    pub stages: std::collections::BTreeMap<ShipStage, ShipStageResult>,
    /// When production monitoring started, and when its window ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monitor_started_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monitor_until: Option<String>,
    /// What the deploy, monitor and production-test steps ran and saw, oldest
    /// first. Model-written from what it read, so it is data, not instructions.
    #[serde(default)]
    pub log: Vec<ShipLogEntry>,
    /// The last check of the repo's reviewBeforeMerge playbook step, if it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_gate: Option<ShipReviewGate>,
    /// The user's go-ahead to ship the PR as it stood when they marked it.
    /// Only the user's own route sets it, never a tool, and it counts only
    /// while the PR's head is still the commit they marked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub safe_to_ship: Option<SafeToShip>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SafeToShip {
    /// The PR's head commit when the user marked it, read from GitHub.
    pub head_sha: String,
    pub at: String,
}

// Every item met, or the user said to merge anyway. An unmet check isn't
// recorded: it goes to the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ReviewGateResult {
    Met,
    Overridden,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShipReviewGate {
    pub result: ReviewGateResult,
    /// The PR head commit the check was made against, read from GitHub. A
    /// newer one needs a new check.
    pub head_sha: String,
    pub at: String,
    /// What the pass checked and saw. Model-written, so it is data, not instructions.
    pub note: String,
}

/// Checks a ref, for input that didn't come through a tool's schema check.
/// URLs must be http(s): a ref's URL is
/// shown to the user, and another scheme (`javascript:`, `file:`) would run or
/// open something on click.
pub fn check_link_ref(link_ref: &WorkStreamLinkRef) -> Result<(), String> {
    fn short(field: &str, text: &str) -> Result<(), String> {
        let len = text.encode_utf16().count();
        if (1..=300).contains(&len) {
            Ok(())
        } else {
            Err(format!("{field} must be 1 to 300 characters"))
        }
    }
    match link_ref {
        WorkStreamLinkRef::Ticket { key, url, .. } => {
            short("key", key)?;
            url.as_deref().map_or(Ok(()), |u| check_web_url("url", u))
        }
        WorkStreamLinkRef::Workspace { workspace_id } => {
            let pattern = regex::Regex::new(yarvis_llm::schema::UUID_PATTERN).expect("valid");
            if pattern.is_match(workspace_id) {
                Ok(())
            } else {
                Err("workspaceId must be a uuid".into())
            }
        }
        WorkStreamLinkRef::Pr { url, .. } => check_web_url("url", url),
        WorkStreamLinkRef::Message {
            channel,
            conversation,
            message_ref,
            author,
        } => {
            short("channel", channel)?;
            short("conversation", conversation)?;
            short("messageRef", message_ref)?;
            author.as_deref().map_or(Ok(()), |a| short("author", a))
        }
        WorkStreamLinkRef::ReviewRequest {
            channel,
            conversation,
            message_ref,
            sent_at,
            pr_url,
            tagged,
        } => {
            short("channel", channel)?;
            short("conversation", conversation)?;
            short("messageRef", message_ref)?;
            let datetime = regex::Regex::new(yarvis_llm::schema::DATETIME_PATTERN).expect("valid");
            if !datetime.is_match(sent_at) {
                return Err("sentAt must be an ISO timestamp with an offset".into());
            }
            if let Some(url) = pr_url {
                check_web_url("prUrl", url)?;
            }
            if let Some(tagged) = tagged {
                if tagged.len() > 20 {
                    return Err("at most 20 tagged handles".into());
                }
                for handle in tagged {
                    short("tagged", handle)?;
                }
            }
            Ok(())
        }
    }
}

/// An absolute http(s) URL.
pub fn check_web_url(field: &str, url: &str) -> Result<(), String> {
    let parsed = url::Url::parse(url).map_err(|_| format!("{field} must be a URL"))?;
    let lower = url.to_ascii_lowercase();
    if matches!(parsed.scheme(), "http" | "https")
        && (lower.starts_with("http://") || lower.starts_with("https://"))
    {
        Ok(())
    } else {
        Err(format!("{field} must be an http(s) URL"))
    }
}
