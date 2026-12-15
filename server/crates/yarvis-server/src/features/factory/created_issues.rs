//! The issues Yarvis's own issue tools open or edit, and where each call
//! came from.
//!
//! An issue opened or edited through `create_repo_issue` or
//! `update_repo_issue` carries the user's login on GitHub whoever asked, so a
//! feeder trusting "written by the user" would also take one a heads-down
//! pass or a specialist wrote. These records are how the feeder tells them
//! apart ([`untrusted_origin`], [`untrusted_edit`], [`pending_create_before`]).
//! Issues opened or edited outside Yarvis's tools, such as by a session's own
//! `gh`, aren't here and pass as the user's.
//!
//! Rows are keyed by registered repo id, so a repo renamed or transferred on
//! GitHub keeps its record.

use std::sync::Arc;

use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

use crate::AppState;
use crate::features::chat::tool_family::{ToolDeps, UntrustedReads};
use crate::features::factory::lines::current_lines;

/// Where the call that opened or edited an issue came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IssueOrigin {
    /// A chat turn the user confirmed the call on, or one that had read
    /// nothing untrusted.
    Chat,
    /// A tool that always asks the user first (`file_yarvis_issue`).
    Confirmed,
    /// A chat turn that had read something untrusted, where the call ran
    /// without the user confirming it.
    ChatUnconfirmed,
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
            Self::ChatUnconfirmed => "chat-unconfirmed",
            Self::Pass => "pass",
            Self::Specialist => "specialist",
            Self::ScheduledTask => "scheduled-task",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "chat" => Self::Chat,
            "confirmed" => Self::Confirmed,
            "chat-unconfirmed" => Self::ChatUnconfirmed,
            "pass" => Self::Pass,
            "specialist" => Self::Specialist,
            "scheduled-task" => Self::ScheduledTask,
            _ => return None,
        })
    }

    /// Whether the user saw the call that opened or edited the issue.
    pub fn trusted(self) -> bool {
        matches!(self, Self::Chat | Self::Confirmed)
    }

    /// How the Factory page says who opened or edited an issue it passed over.
    pub fn described(self) -> &'static str {
        match self {
            Self::Chat => "you, in a chat",
            Self::Confirmed => "you, after confirming",
            Self::ChatUnconfirmed => "a chat turn you didn't confirm",
            Self::Pass => "a heads-down pass",
            Self::Specialist => "a specialist",
            Self::ScheduledTask => "a scheduled task",
        }
    }
}

/// An origin read back from a row. One this build doesn't know counts as the
/// least trusted.
fn stored(raw: &str) -> IssueOrigin {
    IssueOrigin::parse(raw).unwrap_or(IssueOrigin::Pass)
}

/// For a row two calls wrote: the less trusted origin wins, so a row only
/// ever moves toward distrust. `$table` is the table.
macro_rules! least_trusted {
    ($table:literal) => {
        concat!(
            "CASE WHEN (CASE EXCLUDED.origin WHEN 'chat' THEN 0 WHEN 'confirmed' THEN 0 \
                        WHEN 'chat-unconfirmed' THEN 1 ELSE 2 END) \
                   > (CASE ",
            $table,
            ".origin WHEN 'chat' THEN 0 WHEN 'confirmed' THEN 0 \
                        WHEN 'chat-unconfirmed' THEN 1 ELSE 2 END) \
             THEN EXCLUDED.origin ELSE ",
            $table,
            ".origin END"
        )
    };
}

/// The turn an issue tool belongs to. Resolved per call, since what the turn
/// has read changes as it goes.
#[derive(Clone)]
pub struct CallOrigin {
    base: IssueOrigin,
    reads: Arc<UntrustedReads>,
}

impl CallOrigin {
    pub fn of(deps: &ToolDeps) -> Self {
        let base = if deps.unattended {
            IssueOrigin::Pass
        } else if deps.specialist_run {
            IssueOrigin::Specialist
        } else if deps
            .scheduled_task
            .as_ref()
            .is_some_and(|t| t.scheduled_task_id.is_some())
        {
            IssueOrigin::ScheduledTask
        } else {
            IssueOrigin::Chat
        };
        Self {
            base,
            reads: deps.untrusted_reads.clone(),
        }
    }

    /// Where this call came from. `confirmed` says the user approved this
    /// very call.
    pub fn resolve(&self, confirmed: bool) -> IssueOrigin {
        match self.base {
            IssueOrigin::Chat if !confirmed && self.reads.any() => IssueOrigin::ChatUnconfirmed,
            base => base,
        }
    }
}

/// Whether some line's feeder reads `repo_id`. The issue tools ask before
/// every chat call on such a repo, so a call that ran there was confirmed.
pub fn is_feeder_repo(state: &AppState, repo_id: Uuid) -> bool {
    current_lines(state)
        .iter()
        .any(|l| l.feeder.as_ref().is_some_and(|f| f.repo == repo_id))
}

/// Records an untrusted create before the GitHub call, with no number yet.
/// `None` for a trusted origin, which needs no hold.
pub async fn record_pending_create(
    db: &PgPool,
    repo_id: Uuid,
    origin: IssueOrigin,
) -> sqlx::Result<Option<i64>> {
    if origin.trusted() {
        return Ok(None);
    }
    sqlx::query_scalar(
        "INSERT INTO factory_created_issues (repo_id, origin) VALUES ($1, $2) RETURNING id",
    )
    .bind(repo_id)
    .bind(origin.as_str())
    .fetch_one(db)
    .await
    .map(Some)
}

/// Records the number of an issue a Yarvis tool opened, replacing its
/// pending row. Two records of one issue keep the least-trusted origin.
pub async fn record_created_issue(
    db: &PgPool,
    repo_id: Uuid,
    number: i64,
    origin: IssueOrigin,
    pending: Option<i64>,
) -> sqlx::Result<()> {
    let number = i32::try_from(number).map_err(|e| sqlx::Error::Protocol(e.to_string()))?;
    let mut tx = db.begin().await?;
    sqlx::query(concat!(
        "INSERT INTO factory_created_issues (repo_id, number, origin) VALUES ($1, $2, $3)
         ON CONFLICT (repo_id, number) WHERE number IS NOT NULL
         DO UPDATE SET origin = ",
        least_trusted!("factory_created_issues")
    ))
    .bind(repo_id)
    .bind(number)
    .bind(origin.as_str())
    .execute(&mut *tx)
    .await?;
    if let Some(id) = pending {
        sqlx::query("DELETE FROM factory_created_issues WHERE id = $1 AND number IS NULL")
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await
}

/// The untrusted origin of an issue a Yarvis tool opened, or `None` when the
/// user saw the call or no Yarvis tool opened it.
pub async fn untrusted_origin(
    db: &PgPool,
    repo_id: Uuid,
    number: i64,
) -> sqlx::Result<Option<IssueOrigin>> {
    let Ok(number) = i32::try_from(number) else {
        return Ok(None);
    };
    let origin: Option<String> = sqlx::query_scalar(
        "SELECT origin FROM factory_created_issues WHERE repo_id = $1 AND number = $2",
    )
    .bind(repo_id)
    .bind(number)
    .fetch_optional(db)
    .await?;
    Ok(origin.map(|o| stored(&o)).filter(|o| !o.trusted()))
}

/// Whether an untrusted create on `repo_id` that never got its number back
/// started before an issue opened at `opened_at`, recently enough that the
/// issue could be the one it made. An hour is long past any GitHub timeout. The minute of slack covers GitHub's clock
/// running behind ours.
pub async fn pending_create_before(
    db: &PgPool,
    repo_id: Uuid,
    opened_at: DateTime<Utc>,
) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM factory_created_issues
                        WHERE repo_id = $1 AND number IS NULL
                          AND created_at - interval '1 minute' <= $2
                          AND created_at > now() - interval '1 hour')",
    )
    .bind(repo_id)
    .bind(opened_at)
    .fetch_one(db)
    .await
}

/// Records an edit an untrusted call is about to make. The caller makes the
/// edit only once this succeeded, so no untrusted edit goes unrecorded. A
/// trusted origin records nothing.
pub async fn record_untrusted_edit(
    db: &PgPool,
    repo_id: Uuid,
    number: i64,
    origin: IssueOrigin,
) -> sqlx::Result<()> {
    if origin.trusted() {
        return Ok(());
    }
    let number = i32::try_from(number).map_err(|e| sqlx::Error::Protocol(e.to_string()))?;
    sqlx::query(concat!(
        "INSERT INTO factory_issue_edits (repo_id, number, origin) VALUES ($1, $2, $3)
         ON CONFLICT (repo_id, number)
         DO UPDATE SET edited_at = now(), origin = ",
        least_trusted!("factory_issue_edits")
    ))
    .bind(repo_id)
    .bind(number)
    .bind(origin.as_str())
    .execute(db)
    .await
    .map(|_| ())
}

/// The least-trusted origin that edited the issue through Yarvis's tools
/// without the user watching, or `None` when no such edit is recorded.
pub async fn untrusted_edit(
    db: &PgPool,
    repo_id: Uuid,
    number: i64,
) -> sqlx::Result<Option<IssueOrigin>> {
    let Ok(number) = i32::try_from(number) else {
        return Ok(None);
    };
    let origin: Option<String> = sqlx::query_scalar(
        "SELECT origin FROM factory_issue_edits WHERE repo_id = $1 AND number = $2",
    )
    .bind(repo_id)
    .bind(number)
    .fetch_optional(db)
    .await?;
    Ok(origin.map(|o| stored(&o)))
}

/// The registered repos with this GitHub owner and name, for a tool that
/// writes to a fixed repo rather than one picked by id.
pub async fn repo_ids_named(db: &PgPool, owner: &str, repo: &str) -> sqlx::Result<Vec<Uuid>> {
    sqlx::query_scalar(
        "SELECT id FROM repos WHERE lower(owner) = lower($1) AND lower(repo) = lower($2)",
    )
    .bind(owner)
    .bind(repo)
    .fetch_all(db)
    .await
}
