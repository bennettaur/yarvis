//! The factory's rows: runs and their events. A run's status changes here
//! together with its live step's (`steps.rs`), in one transaction.

use std::collections::HashMap;

use serde::Serialize;
use sqlx::types::Json;
use sqlx::{PgConnection, PgExecutor, PgPool};
use uuid::Uuid;
use yarvis_db::Timestamp;

use super::requests::{cancel_open_requests, request_dedupe_key};
use super::steps::{FactoryStep, StepStatus, end_live_step, start_build_step, steps_for_runs};
use crate::factory_lines::{
    FactoryLine, InFlight, InFlightMode, MAX_FACTORY_IN_FLIGHT, MAX_LINE_IN_FLIGHT,
    WARN_MAX_IN_FLIGHT,
};
use crate::features::attention::raise::resolve_raised_attention;
use crate::features::attention::service::AttentionSource;

/// A run, with its repo's name for display.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FactoryRun {
    pub id: Uuid,
    pub repo_id: Uuid,
    pub repo_owner: String,
    pub repo_name: String,
    /// Only `github_issue` today.
    pub source_kind: String,
    pub source_number: i32,
    pub source_title: String,
    /// Left out of the API: the list doesn't show it, and it can be long.
    #[serde(skip)]
    pub source_body: String,
    pub source_url: String,
    /// The line it was queued on. `None` only for runs queued before lines.
    pub line_id: Option<String>,
    /// The line as it was when the run was queued, which the build follows.
    /// Read with [`FactoryRun::line`].
    #[serde(skip)]
    pub line_config: Option<serde_json::Value>,
    /// The snapshot's name, so a run still shows its line after the line is
    /// renamed or deleted.
    pub line_name: Option<String>,
    /// A run moves forward only: `queued` to `building`, then `pr_open` or
    /// `failed`. `cancelled` can come from either of the first two.
    pub status: String,
    pub priority: i32,
    pub position: f64,
    pub workspace_id: Option<Uuid>,
    pub pr_number: Option<i32>,
    pub pr_url: Option<String>,
    pub error: Option<String>,
    pub created_at: Timestamp,
    pub started_at: Option<Timestamp>,
    pub finished_at: Option<Timestamp>,
    pub updated_at: Timestamp,
    /// Filled by [`list_runs`]; empty elsewhere.
    #[sqlx(skip)]
    pub steps: Vec<FactoryStep>,
}

impl FactoryRun {
    /// The line snapshot, or `None` for a run queued before lines or one whose
    /// snapshot no longer parses.
    pub fn line(&self) -> Option<FactoryLine> {
        serde_json::from_value(self.line_config.clone()?).ok()
    }
}

#[derive(Debug, Clone, PartialEq, sqlx::FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FactoryEvent {
    pub id: Uuid,
    pub run_id: Uuid,
    pub kind: String,
    pub detail: Option<String>,
    pub created_at: Timestamp,
}

macro_rules! select_run {
    ($rest:literal) => {
        concat!(
            "SELECT f.*, r.owner AS repo_owner, r.repo AS repo_name,
                    f.line_config->>'name' AS line_name
             FROM factory_runs f JOIN repos r ON r.id = f.repo_id ",
            $rest
        )
    };
}

/// A ticket to queue, copied from the tracker at the moment it is queued.
pub struct NewRun<'a> {
    pub repo_id: Uuid,
    pub source_kind: &'a str,
    pub source_number: i32,
    pub source_title: &'a str,
    pub source_body: &'a str,
    pub source_url: &'a str,
    pub priority: i32,
    pub line: &'a FactoryLine,
    /// What GitHub said about the repo's visibility; `None` when unknown.
    pub repo_private: Option<bool>,
}

/// Queues a ticket at the back of the queue. `None` when the ticket already
/// has a run that is queued or building.
pub async fn enqueue(db: &PgPool, run: &NewRun<'_>) -> sqlx::Result<Option<FactoryRun>> {
    let id: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO factory_runs
            (repo_id, source_kind, source_number, source_title, source_body,
             source_url, priority, line_id, line_config, repo_private, position)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10,
            (SELECT COALESCE(MAX(position), 0) + 1 FROM factory_runs))
         ON CONFLICT (repo_id, source_kind, source_number)
            WHERE status IN ('queued', 'building')
         DO NOTHING
         RETURNING id",
    )
    .bind(run.repo_id)
    .bind(run.source_kind)
    .bind(run.source_number)
    .bind(run.source_title)
    .bind(run.source_body)
    .bind(run.source_url)
    .bind(run.priority)
    .bind(&run.line.id)
    .bind(Json(run.line))
    .bind(run.repo_private)
    .fetch_optional(db)
    .await?;
    let Some(id) = id else {
        return Ok(None);
    };
    record_event(db, id, "queued", None).await?;
    get_run(db, id).await
}

pub async fn get_run(db: &PgPool, id: Uuid) -> sqlx::Result<Option<FactoryRun>> {
    sqlx::query_as(select_run!("WHERE f.id = $1"))
        .bind(id)
        .fetch_optional(db)
        .await
}

/// Live runs in the order they run (building first, then the queue in
/// `claim_next`'s order), then the most recent finished ones.
pub async fn list_runs(db: &PgPool, finished_limit: i64) -> sqlx::Result<Vec<FactoryRun>> {
    let mut live: Vec<FactoryRun> = sqlx::query_as(select_run!(
        "WHERE f.status IN ('building', 'queued')
         ORDER BY f.status = 'queued', f.priority DESC, f.position, f.id"
    ))
    .fetch_all(db)
    .await?;
    let finished: Vec<FactoryRun> = sqlx::query_as(select_run!(
        "WHERE f.status NOT IN ('building', 'queued')
         ORDER BY f.updated_at DESC LIMIT $1"
    ))
    .bind(finished_limit)
    .fetch_all(db)
    .await?;
    live.extend(finished);
    let ids: Vec<Uuid> = live.iter().map(|r| r.id).collect();
    let mut steps: HashMap<Uuid, Vec<FactoryStep>> = HashMap::new();
    for step in steps_for_runs(db, &ids).await? {
        steps.entry(step.run_id).or_default().push(step);
    }
    for run in &mut live {
        run.steps = steps.remove(&run.id).unwrap_or_default();
    }
    Ok(live)
}

pub async fn list_events(db: &PgPool, run_id: Uuid) -> sqlx::Result<Vec<FactoryEvent>> {
    sqlx::query_as("SELECT * FROM factory_events WHERE run_id = $1 ORDER BY created_at, id")
        .bind(run_id)
        .fetch_all(db)
        .await
}

pub async fn record_event<'e>(
    db: impl PgExecutor<'e>,
    run_id: Uuid,
    kind: &str,
    detail: Option<&str>,
) -> sqlx::Result<()> {
    sqlx::query("INSERT INTO factory_events (run_id, kind, detail) VALUES ($1, $2, $3)")
        .bind(run_id)
        .bind(kind)
        .bind(detail)
        .execute(db)
        .await?;
    Ok(())
}

/// Serializes claims across every server sharing the database, so two of
/// them can't both see a free slot and start a build each past the limit.
const CLAIM_LOCK_KEY: i64 = 0x0066_6163_746f_7279; // "factory" in ASCII

/// A run queued before lines existed is held to one building at a time, the
/// factory's limit before lines.
const PRE_LINES_RULE: InFlight = InFlight {
    limit: 1,
    mode: InFlightMode::Hold,
};

/// How many runs of a queued run's line may build at once. The rule comes
/// from, in order: the line as saved now, so raising a limit frees the queue
/// behind it; the run's snapshot, for a line since deleted; and
/// [`PRE_LINES_RULE`] for a run queued before lines. `hold` allows the line's
/// limit and `warn` allows [`WARN_MAX_IN_FLIGHT`]. The limit is clamped here
/// because a hand-edited settings.json never passed `validate_shape`.
fn admission_cap(
    lines: &[FactoryLine],
    line_id: Option<&str>,
    snapshot: Option<&serde_json::Value>,
) -> u32 {
    let rule = match line_id {
        None => PRE_LINES_RULE,
        Some(line_id) => match lines.iter().find(|l| l.id == line_id) {
            Some(line) => line.in_flight,
            None => snapshot
                .and_then(|s| serde_json::from_value::<FactoryLine>(s.clone()).ok())
                .map_or(PRE_LINES_RULE, |line| line.in_flight),
        },
    };
    match rule.mode {
        InFlightMode::Hold => rule.limit.clamp(1, MAX_LINE_IN_FLIGHT),
        InFlightMode::Warn => WARN_MAX_IN_FLIGHT,
    }
}

/// Takes the first queued run its line admits and marks it building, or
/// `None` when nothing queued may start. Runs are considered highest
/// priority first, then by position, across every line; a run whose line is
/// full ([`admission_cap`]) is passed over for the next. Nothing starts while
/// [`MAX_FACTORY_IN_FLIGHT`] runs are building.
pub async fn claim_next(db: &PgPool, lines: &[FactoryLine]) -> sqlx::Result<Option<FactoryRun>> {
    let mut tx = db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(CLAIM_LOCK_KEY)
        .execute(&mut *tx)
        .await?;
    // Keyed by line id; `None` counts runs queued before lines existed.
    let building: HashMap<Option<String>, i64> = sqlx::query_as::<_, (Option<String>, i64)>(
        "SELECT line_id, COUNT(*) FROM factory_runs WHERE status = 'building' GROUP BY line_id",
    )
    .fetch_all(&mut *tx)
    .await?
    .into_iter()
    .collect();
    if building.values().sum::<i64>() >= i64::from(MAX_FACTORY_IN_FLIGHT) {
        return Ok(None);
    }
    let queued: Vec<(Uuid, Option<String>, Option<serde_json::Value>)> = sqlx::query_as(
        "SELECT id, line_id, line_config FROM factory_runs WHERE status = 'queued'
         ORDER BY priority DESC, position, id",
    )
    .fetch_all(&mut *tx)
    .await?;
    for (id, line_id, snapshot) in queued {
        let cap = admission_cap(lines, line_id.as_deref(), snapshot.as_ref());
        let in_flight = building.get(&line_id).copied().unwrap_or(0);
        if in_flight >= i64::from(cap) {
            continue;
        }
        // Guarded on status: a cancel doesn't take the claim lock, so the run
        // may have been cancelled since it was read.
        let claimed = sqlx::query(
            "UPDATE factory_runs
             SET status = 'building', started_at = now(), updated_at = now()
             WHERE id = $1 AND status = 'queued'",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?
        .rows_affected()
            == 1;
        if claimed {
            tx.commit().await?;
            return get_run(db, id).await;
        }
    }
    Ok(None)
}

/// Records the workspace a building run got and starts its build step,
/// bound to the workspace's agent terminal. False when the run was cancelled
/// while the workspace was being created.
pub async fn set_workspace(db: &PgPool, id: Uuid, workspace_id: Uuid) -> sqlx::Result<bool> {
    let mut tx = db.begin().await?;
    let rows = sqlx::query(
        "UPDATE factory_runs SET workspace_id = $2, updated_at = now()
         WHERE id = $1 AND status = 'building'",
    )
    .bind(id)
    .bind(workspace_id)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if rows != 1 {
        return Ok(false);
    }
    start_build_step(&mut tx, id, workspace_id).await?;
    tx.commit().await?;
    Ok(true)
}

/// Moves a building run to `status`, ending its live step the same way and
/// cancelling its open requests. False when the run had already moved on.
/// Returns the cancelled requests so their bells can be cleared after commit.
async fn end_building_run(
    conn: &mut PgConnection,
    id: Uuid,
    status: &str,
    step_status: StepStatus,
    step_summary: Option<&str>,
) -> sqlx::Result<Option<Vec<Uuid>>> {
    let rows = sqlx::query(
        "UPDATE factory_runs SET status = $2, finished_at = now(), updated_at = now()
         WHERE id = $1 AND status = 'building'",
    )
    .bind(id)
    .bind(status)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    if rows != 1 {
        return Ok(None);
    }
    end_live_step(&mut *conn, id, step_status, step_summary).await?;
    Ok(Some(cancel_open_requests(conn, id).await?))
}

/// Clears the bells of requests a run's end cancelled. Logged rather than
/// returned: the requests are already closed, which is what matters.
pub async fn clear_request_bells(db: &PgPool, ids: &[Uuid]) {
    for id in ids {
        if let Err(e) =
            resolve_raised_attention(db, &request_dedupe_key(*id), AttentionSource::System).await
        {
            tracing::warn!("[factory] couldn't clear the bell for request {id}: {e}");
        }
    }
}

/// Ends a building run as failed, with its live step. False when it had
/// already moved on.
pub async fn fail_run(db: &PgPool, id: Uuid, error: &str) -> sqlx::Result<bool> {
    let mut tx = db.begin().await?;
    let Some(cancelled) = fail_run_in(&mut tx, id, error).await? else {
        return Ok(false);
    };
    tx.commit().await?;
    clear_request_bells(db, &cancelled).await;
    Ok(true)
}

/// [`fail_run`] inside the caller's transaction. Returns the requests it
/// cancelled, for [`clear_request_bells`] after commit, or `None` when the
/// run had already moved on.
pub async fn fail_run_in(
    conn: &mut PgConnection,
    id: Uuid,
    error: &str,
) -> sqlx::Result<Option<Vec<Uuid>>> {
    let Some(cancelled) =
        end_building_run(conn, id, "failed", StepStatus::Failed, Some(error)).await?
    else {
        return Ok(None);
    };
    sqlx::query("UPDATE factory_runs SET error = $2 WHERE id = $1")
        .bind(id)
        .bind(error)
        .execute(&mut *conn)
        .await?;
    record_event(&mut *conn, id, "failed", Some(error)).await?;
    Ok(Some(cancelled))
}

/// Ends a building run with its PR, and its live step as done. `summary` is
/// the app's note for a step whose session never reported. False when the
/// run had already moved on.
pub async fn finish_with_pr(
    db: &PgPool,
    id: Uuid,
    pr_number: i32,
    pr_url: Option<&str>,
    summary: Option<&str>,
) -> sqlx::Result<bool> {
    let mut tx = db.begin().await?;
    let Some(cancelled) = finish_with_pr_in(&mut tx, id, pr_number, pr_url, summary).await? else {
        return Ok(false);
    };
    tx.commit().await?;
    clear_request_bells(db, &cancelled).await;
    Ok(true)
}

/// [`finish_with_pr`] inside the caller's transaction, returning what
/// [`fail_run_in`] does.
pub async fn finish_with_pr_in(
    conn: &mut PgConnection,
    id: Uuid,
    pr_number: i32,
    pr_url: Option<&str>,
    summary: Option<&str>,
) -> sqlx::Result<Option<Vec<Uuid>>> {
    let Some(cancelled) = end_building_run(conn, id, "pr_open", StepStatus::Done, summary).await?
    else {
        return Ok(None);
    };
    sqlx::query("UPDATE factory_runs SET pr_number = $2, pr_url = $3 WHERE id = $1")
        .bind(id)
        .bind(pr_number)
        .bind(pr_url)
        .execute(&mut *conn)
        .await?;
    record_event(&mut *conn, id, "pr_open", pr_url).await?;
    Ok(Some(cancelled))
}

/// A run `cancel_run` cancelled.
pub struct Cancelled {
    /// The workspace of a run that was building, whose session the caller
    /// stops. The workspace itself stays, for the user to look at or archive.
    pub workspace_id: Option<Uuid>,
}

/// Cancels a queued or building run. `None` when the run had already
/// finished.
pub async fn cancel_run(db: &PgPool, id: Uuid) -> sqlx::Result<Option<Cancelled>> {
    let mut tx = db.begin().await?;
    let cancelled: Option<Option<Uuid>> = sqlx::query_scalar(
        "UPDATE factory_runs
         SET status = 'cancelled', finished_at = now(), updated_at = now()
         WHERE id = $1 AND status IN ('queued', 'building')
         RETURNING workspace_id",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(workspace_id) = cancelled else {
        return Ok(None);
    };
    end_live_step(&mut tx, id, StepStatus::Cancelled, None).await?;
    let requests = cancel_open_requests(&mut tx, id).await?;
    record_event(&mut *tx, id, "cancelled", None).await?;
    tx.commit().await?;
    clear_request_bells(db, &requests).await;
    Ok(Some(Cancelled { workspace_id }))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Up,
    Down,
}

/// Swaps a queued run with its neighbour in the same priority. False when
/// the run isn't queued or is already at that end.
pub async fn move_run(db: &PgPool, id: Uuid, direction: Direction) -> sqlx::Result<bool> {
    let mut tx = db.begin().await?;
    let me: Option<(i32, f64)> = sqlx::query_as(
        "SELECT priority, position FROM factory_runs
         WHERE id = $1 AND status = 'queued' FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((priority, position)) = me else {
        return Ok(false);
    };
    let neighbour_sql = match direction {
        Direction::Up => {
            "SELECT id, position FROM factory_runs
             WHERE status = 'queued' AND priority = $1 AND position < $2
             ORDER BY position DESC LIMIT 1 FOR UPDATE"
        }
        Direction::Down => {
            "SELECT id, position FROM factory_runs
             WHERE status = 'queued' AND priority = $1 AND position > $2
             ORDER BY position LIMIT 1 FOR UPDATE"
        }
    };
    let neighbour: Option<(Uuid, f64)> = sqlx::query_as(neighbour_sql)
        .bind(priority)
        .bind(position)
        .fetch_optional(&mut *tx)
        .await?;
    let Some((other, other_position)) = neighbour else {
        return Ok(false);
    };
    for (run, new_position) in [(id, other_position), (other, position)] {
        sqlx::query("UPDATE factory_runs SET position = $2, updated_at = now() WHERE id = $1")
            .bind(run)
            .bind(new_position)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(true)
}

/// What the engine needs to know about a building run's workspace.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct BuildProgress {
    pub run_id: Uuid,
    pub workspace_id: Option<Uuid>,
    pub workspace_status: Option<String>,
    pub workspace_error: Option<String>,
    pub pr_number: Option<i32>,
    pub pr_url: Option<String>,
    /// When the build step last started running, else when the run started.
    pub started_at: Option<Timestamp>,
    /// The live step's status: running, waiting (held for the user), or
    /// `None` before the workspace exists.
    pub step_status: Option<StepStatus>,
    /// Turns the session ended without reporting since it last reported or
    /// was answered.
    pub unreported_turns: i32,
}

/// Every building run, with its workspace's status, its live step and the
/// lowest-numbered PR linked to it for the run's repo. A PR the user dismissed doesn't count.
pub async fn building_progress(db: &PgPool) -> sqlx::Result<Vec<BuildProgress>> {
    sqlx::query_as(
        "SELECT f.id AS run_id, f.workspace_id,
                w.status::text AS workspace_status, w.error AS workspace_error,
                pr.pr_number, pr.pr_url,
                COALESCE(s.running_since, f.started_at) AS started_at,
                s.status AS step_status,
                COALESCE(s.unreported_turns, 0) AS unreported_turns
         FROM factory_runs f
         LEFT JOIN workspaces w ON w.id = f.workspace_id
         LEFT JOIN factory_steps s
            ON s.run_id = f.id AND s.status IN ('running', 'waiting')
         LEFT JOIN LATERAL (
            SELECT p.pr_number, p.pr_url
            FROM workspace_repo_pr p
            JOIN workspace_repos wr ON wr.id = p.workspace_repo_id
            WHERE wr.workspace_id = f.workspace_id
              AND wr.repo_id = f.repo_id
              AND NOT p.dismissed
            ORDER BY p.pr_number
            LIMIT 1
         ) pr ON true
         WHERE f.status = 'building'",
    )
    .fetch_all(db)
    .await
}
