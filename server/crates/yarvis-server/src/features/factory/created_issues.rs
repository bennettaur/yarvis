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
//! Rows carry the registered repo id and, when known, GitHub's id for the
//! repo. Lookups match every registered row with the same owner and name
//! ([`SameRepo`]), and GitHub's id, so neither a repo registered twice nor a
//! rename splits the record.

use std::collections::HashSet;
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
    /// The factory, filing a ticket it is already building.
    Factory,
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
            Self::Factory => "factory",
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
            "factory" => Self::Factory,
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
            Self::Factory => "the factory",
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

/// How far an origin is from the user: 0 for one they saw, 2 for nobody.
fn distrust_rank(origin: IssueOrigin) -> u8 {
    match origin {
        IssueOrigin::Chat | IssueOrigin::Confirmed => 0,
        IssueOrigin::ChatUnconfirmed => 1,
        _ => 2,
    }
}

/// The least trusted of several records of one issue.
fn least_trusted_of(origins: Vec<String>) -> Option<IssueOrigin> {
    origins
        .iter()
        .map(|o| stored(o))
        .max_by_key(|o| distrust_rank(*o))
}

/// The turn an issue tool belongs to. Resolved per call, since what the turn
/// has read changes as it goes.
#[derive(Clone)]
pub struct CallOrigin {
    base: IssueOrigin,
    reads: Arc<UntrustedReads>,
    feeder_repos: Arc<HashSet<Uuid>>,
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
            feeder_repos: deps.feeder_repos.clone(),
        }
    }

    /// Whether the issue tools' confirm check asks about a call on `repo_id`
    /// this turn: the check and this read the same snapshot.
    pub fn asks_on(&self, repo_id: Uuid) -> bool {
        self.feeder_repos.contains(&repo_id)
    }

    /// Where this call came from. `asked` says the tool's confirm check asked
    /// the user before it ran; `fed` that the repo is one a feeder reads. A
    /// chat call on a fed repo that wasn't asked counts as unconfirmed: the
    /// turn may have read a GitHub issue, which `reads` doesn't track.
    pub fn resolve(&self, asked: bool, fed: bool) -> IssueOrigin {
        match self.base {
            IssueOrigin::Chat if fed && !asked => IssueOrigin::ChatUnconfirmed,
            IssueOrigin::Chat if !asked && self.reads.any() => IssueOrigin::ChatUnconfirmed,
            base => base,
        }
    }
}

/// One repo as the records can name it: every registered row with its owner
/// and name, and GitHub's id for it when known. A row registered twice, or
/// renamed on GitHub since a record was written, still matches.
#[derive(Debug, Clone, Default)]
pub struct SameRepo {
    pub ids: Vec<Uuid>,
    pub github_id: Option<i64>,
}

/// The registered repos that share `repo_id`'s owner and name, itself
/// included, with GitHub's id for it when the caller knows it.
pub async fn same_repo(
    db: &PgPool,
    repo_id: Uuid,
    github_id: Option<i64>,
) -> sqlx::Result<SameRepo> {
    let mut ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT other.id FROM repos this JOIN repos other
           ON lower(other.owner) = lower(this.owner) AND lower(other.repo) = lower(this.repo)
         WHERE this.id = $1",
    )
    .bind(repo_id)
    .fetch_all(db)
    .await?;
    if !ids.contains(&repo_id) {
        ids.push(repo_id);
    }
    Ok(SameRepo { ids, github_id })
}

/// Every registered repo a line's feeder reads, under any of its registered
/// rows. A database error leaves only the feeders' own ids, and is logged.
pub async fn feeder_repo_aliases(state: &AppState) -> HashSet<Uuid> {
    let fed: Vec<Uuid> = current_lines(state)
        .iter()
        .filter_map(|l| l.feeder.as_ref().map(|f| f.repo))
        .collect();
    let mut all: HashSet<Uuid> = fed.iter().copied().collect();
    let Ok(db) = state.db.pool() else {
        return all;
    };
    for repo in fed {
        match same_repo(db, repo, None).await {
            Ok(same) => all.extend(same.ids),
            Err(e) => {
                tracing::warn!("[factory] couldn't read the repos named like a feeder's: {e}")
            }
        }
    }
    all
}

/// Whether some line's feeder reads `repo_id`, under any registered row.
pub async fn is_feeder_repo(state: &AppState, repo_id: Uuid) -> bool {
    feeder_repo_aliases(state).await.contains(&repo_id)
}

/// Records an untrusted create before the GitHub call, with no number yet
/// and the title asked for. `None` for a trusted origin, which needs no hold.
pub async fn record_pending_create(
    db: &PgPool,
    repo_id: Uuid,
    github_id: Option<i64>,
    origin: IssueOrigin,
    title: &str,
) -> sqlx::Result<Option<i64>> {
    if origin.trusted() {
        return Ok(None);
    }
    sqlx::query_scalar(
        "INSERT INTO factory_created_issues (repo_id, github_repo_id, origin, title)
         VALUES ($1, $2, $3, $4) RETURNING id",
    )
    .bind(repo_id)
    .bind(github_id)
    .bind(origin.as_str())
    .bind(title)
    .fetch_one(db)
    .await
    .map(Some)
}

/// When a pending create was written, to look for the issue it may have made.
pub async fn pending_created_at(db: &PgPool, pending: i64) -> sqlx::Result<Option<DateTime<Utc>>> {
    sqlx::query_scalar("SELECT created_at FROM factory_created_issues WHERE id = $1")
        .bind(pending)
        .fetch_optional(db)
        .await
}

/// Records the number of an issue a Yarvis tool opened, replacing its
/// pending row. Two records of one issue keep the least-trusted origin.
pub async fn record_created_issue(
    db: &PgPool,
    repo_id: Uuid,
    github_id: Option<i64>,
    number: i64,
    origin: IssueOrigin,
    pending: Option<i64>,
) -> sqlx::Result<()> {
    let number = i32::try_from(number).map_err(|e| sqlx::Error::Protocol(e.to_string()))?;
    let mut tx = db.begin().await?;
    sqlx::query(concat!(
        "INSERT INTO factory_created_issues (repo_id, github_repo_id, number, origin)
         VALUES ($1, $2, $3, $4)
         ON CONFLICT (repo_id, number) WHERE number IS NOT NULL
         DO UPDATE SET github_repo_id = COALESCE(EXCLUDED.github_repo_id,
                                                 factory_created_issues.github_repo_id),
                       origin = ",
        least_trusted!("factory_created_issues")
    ))
    .bind(repo_id)
    .bind(github_id)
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
    repo: &SameRepo,
    number: i64,
) -> sqlx::Result<Option<IssueOrigin>> {
    let Ok(number) = i32::try_from(number) else {
        return Ok(None);
    };
    let origins: Vec<String> = sqlx::query_scalar(
        "SELECT origin FROM factory_created_issues
         WHERE number = $2 AND (repo_id = ANY($1) OR github_repo_id = $3)",
    )
    .bind(&repo.ids)
    .bind(number)
    .bind(repo.github_id)
    .fetch_all(db)
    .await?;
    Ok(least_trusted_of(origins).filter(|o| !o.trusted()))
}

/// Whether an untrusted create on the repo that never got its number back
/// could have made an issue titled `title`, opened at `opened_at`. One with
/// the same title holds until it is resolved or cleared after a week; any
/// other issue is held for an hour, long past any GitHub timeout, in case the
/// title was changed since. The minute of slack covers GitHub's clock running
/// behind ours.
pub async fn pending_create_hold(
    db: &PgPool,
    repo: &SameRepo,
    title: &str,
    opened_at: DateTime<Utc>,
) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM factory_created_issues
                        WHERE (repo_id = ANY($1) OR github_repo_id = $2) AND number IS NULL
                          AND created_at - interval '1 minute' <= $3
                          AND (lower(btrim(title)) = lower(btrim($4))
                               OR created_at > now() - interval '1 hour'))",
    )
    .bind(&repo.ids)
    .bind(repo.github_id)
    .bind(opened_at)
    .bind(title)
    .fetch_one(db)
    .await
}

/// Clears pending creates that never resolved, a week after they started.
pub async fn clear_old_pending_creates(db: &PgPool) -> sqlx::Result<()> {
    sqlx::query(
        "DELETE FROM factory_created_issues
         WHERE number IS NULL AND created_at < now() - interval '7 days'",
    )
    .execute(db)
    .await
    .map(|_| ())
}

/// Records an edit an untrusted call is about to make. The caller makes the
/// edit only once this succeeded, so no untrusted edit goes unrecorded. A
/// trusted origin records nothing.
pub async fn record_untrusted_edit(
    db: &PgPool,
    repo_id: Uuid,
    github_id: Option<i64>,
    number: i64,
    origin: IssueOrigin,
) -> sqlx::Result<()> {
    if origin.trusted() {
        return Ok(());
    }
    let number = i32::try_from(number).map_err(|e| sqlx::Error::Protocol(e.to_string()))?;
    sqlx::query(concat!(
        "INSERT INTO factory_issue_edits (repo_id, github_repo_id, number, origin)
         VALUES ($1, $2, $3, $4)
         ON CONFLICT (repo_id, number)
         DO UPDATE SET edited_at = now(),
                       github_repo_id = COALESCE(EXCLUDED.github_repo_id,
                                                 factory_issue_edits.github_repo_id),
                       origin = ",
        least_trusted!("factory_issue_edits")
    ))
    .bind(repo_id)
    .bind(github_id)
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
    repo: &SameRepo,
    number: i64,
) -> sqlx::Result<Option<IssueOrigin>> {
    let Ok(number) = i32::try_from(number) else {
        return Ok(None);
    };
    let origins: Vec<String> = sqlx::query_scalar(
        "SELECT origin FROM factory_issue_edits
         WHERE number = $2 AND (repo_id = ANY($1) OR github_repo_id = $3)",
    )
    .bind(&repo.ids)
    .bind(number)
    .bind(repo.github_id)
    .fetch_all(db)
    .await?;
    Ok(least_trusted_of(origins))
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
