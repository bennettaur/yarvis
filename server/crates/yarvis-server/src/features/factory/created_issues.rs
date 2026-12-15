//! The issues Yarvis's own issue tools open or edit, and where each call
//! came from.
//!
//! An issue opened or edited through `create_repo_issue` or
//! `update_repo_issue` carries the user's login on GitHub whoever asked, so a
//! feeder trusting "written by the user" would also take one a heads-down
//! pass or a specialist wrote. These records are how the feeder tells them
//! apart ([`untrusted_origin`], [`untrusted_edit`]). Issues opened or edited
//! outside Yarvis's tools, such as by a session's own `gh`, aren't here and
//! pass as the user's.

use sqlx::PgPool;

use crate::features::chat::tool_family::ToolDeps;

/// Where the call that opened an issue came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IssueOrigin {
    /// A chat turn the user was there for.
    Chat,
    /// A tool that always asks the user first (`file_yarvis_issue`).
    Confirmed,
    /// A heads-down pass, which nobody watches.
    Pass,
    /// A specialist, from a job or a delegation.
    Specialist,
    /// A scheduled task's turn, run later with nobody there.
    ScheduledTask,
}

impl IssueOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Confirmed => "confirmed",
            Self::Pass => "pass",
            Self::Specialist => "specialist",
            Self::ScheduledTask => "scheduled-task",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "chat" => Self::Chat,
            "confirmed" => Self::Confirmed,
            "pass" => Self::Pass,
            "specialist" => Self::Specialist,
            "scheduled-task" => Self::ScheduledTask,
            _ => return None,
        })
    }

    /// Where a tool call from the turn `deps` belongs to came from.
    pub fn of(deps: &ToolDeps) -> Self {
        if deps.unattended {
            Self::Pass
        } else if deps.specialist_run {
            Self::Specialist
        } else if deps
            .scheduled_task
            .as_ref()
            .is_some_and(|t| t.scheduled_task_id.is_some())
        {
            Self::ScheduledTask
        } else {
            Self::Chat
        }
    }

    /// Whether the user saw the call that opened or edited the issue.
    pub fn trusted(self) -> bool {
        matches!(self, Self::Chat | Self::Confirmed)
    }

    /// How the Factory page says who opened an issue it passed over.
    pub fn described(self) -> &'static str {
        match self {
            Self::Chat => "you, in a chat",
            Self::Confirmed => "you, after confirming",
            Self::Pass => "a heads-down pass",
            Self::Specialist => "a specialist",
            Self::ScheduledTask => "a scheduled task",
        }
    }
}

/// Records an issue a Yarvis tool opened. Logged rather than returned: the
/// issue exists either way, and the tool's caller should hear that it did.
pub async fn record_created_issue(
    db: &PgPool,
    owner: &str,
    repo: &str,
    number: i64,
    origin: IssueOrigin,
) {
    let Ok(number) = i32::try_from(number) else {
        tracing::warn!("[factory] issue number {number} on {owner}/{repo} is out of range");
        return;
    };
    let recorded = sqlx::query(
        "INSERT INTO factory_created_issues (repo, number, origin) VALUES ($1, $2, $3)
         ON CONFLICT (repo, number) DO NOTHING",
    )
    .bind(repo_key(owner, repo))
    .bind(number)
    .bind(origin.as_str())
    .execute(db)
    .await;
    if let Err(e) = recorded {
        tracing::warn!(
            "[factory] couldn't record that {owner}/{repo}#{number} was opened by {}: {e}",
            origin.as_str()
        );
    }
}

/// The untrusted origin of an issue a Yarvis tool opened, or `None` when the
/// user saw the call or no Yarvis tool opened it.
pub async fn untrusted_origin(
    db: &PgPool,
    owner: &str,
    repo: &str,
    number: i64,
) -> sqlx::Result<Option<IssueOrigin>> {
    let Ok(number) = i32::try_from(number) else {
        return Ok(None);
    };
    let origin: Option<String> = sqlx::query_scalar(
        "SELECT origin FROM factory_created_issues WHERE repo = $1 AND number = $2",
    )
    .bind(repo_key(owner, repo))
    .bind(number)
    .fetch_optional(db)
    .await?;
    // An origin this build doesn't know counts against the issue.
    Ok(origin.map(|o| IssueOrigin::parse(&o).unwrap_or(IssueOrigin::Pass)))
        .map(|o| o.filter(|o| !o.trusted()))
}

/// Records an edit an unwatched turn is about to make. The caller makes the
/// edit only once this succeeded, so no untrusted edit goes unrecorded. A
/// trusted origin records nothing.
pub async fn record_untrusted_edit(
    db: &PgPool,
    owner: &str,
    repo: &str,
    number: i64,
    origin: IssueOrigin,
) -> sqlx::Result<()> {
    if origin.trusted() {
        return Ok(());
    }
    let number = i32::try_from(number).map_err(|e| sqlx::Error::Protocol(e.to_string()))?;
    sqlx::query(
        "INSERT INTO factory_issue_edits (repo, number, origin) VALUES ($1, $2, $3)
         ON CONFLICT (repo, number) DO UPDATE SET origin = $3, edited_at = now()",
    )
    .bind(repo_key(owner, repo))
    .bind(number)
    .bind(origin.as_str())
    .execute(db)
    .await
    .map(|_| ())
}

/// Who last edited the issue through Yarvis's tools without the user
/// watching, or `None` when no such edit is recorded.
pub async fn untrusted_edit(
    db: &PgPool,
    owner: &str,
    repo: &str,
    number: i64,
) -> sqlx::Result<Option<IssueOrigin>> {
    let Ok(number) = i32::try_from(number) else {
        return Ok(None);
    };
    let origin: Option<String> = sqlx::query_scalar(
        "SELECT origin FROM factory_issue_edits WHERE repo = $1 AND number = $2",
    )
    .bind(repo_key(owner, repo))
    .bind(number)
    .fetch_optional(db)
    .await?;
    Ok(origin.map(|o| IssueOrigin::parse(&o).unwrap_or(IssueOrigin::Pass)))
}

/// GitHub's owner and repo names are case-insensitive.
fn repo_key(owner: &str, repo: &str) -> String {
    format!("{owner}/{repo}").to_lowercase()
}
