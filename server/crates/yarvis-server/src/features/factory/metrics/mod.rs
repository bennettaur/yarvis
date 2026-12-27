//! Per-run numbers for comparing builder isolation modes: outcome, fix
//! rounds, time, tokens and friction, one row per ended run.
//!
//! Runs end in many places (a failure, a cancel, a merge, a hand-off), so the
//! engine's tick records every ended run without a row instead of each of
//! them calling in. A run with several tickets has one row that adds them
//! up. The row is never updated: an ended run doesn't change, and one the user
//! reopens by queueing a ticket again loses its row until it ends again.

pub mod transcript;

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_db::Timestamp;

use crate::AppState;
use crate::features::cc::cc_project_dir_for;
use transcript::{Tally, session_files, tally_files};

/// Runs recorded per tick. Each can read several transcripts of up to
/// [`transcript::MAX_FILE_BYTES`], so a backlog is worked through over several ticks.
const RUNS_PER_TICK: i64 = 5;

/// Transcripts are read only for runs that ended this recently, so the first
/// tick after an upgrade doesn't parse months of old sessions. An older run
/// gets its row with the transcript counts null.
const TRANSCRIPT_DAYS: i32 = 7;

/// A run is recorded only once it has been over for this long, so its
/// sessions have finished writing their transcripts.
const SETTLE_SECONDS: i32 = 120;

/// The most sessions read per run. A build has one session, plus one per
/// restart; more than this is a session id table something else filled.
const MAX_SESSIONS: i64 = 50;

/// How long one run's transcript read may take before its counts are
/// recorded as null, so a slow disk can't stall the tick.
const READ_TIMEOUT: Duration = Duration::from_secs(20);

/// A run's metrics row, as the run page shows it.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct RunMetrics {
    pub builder_isolation: Option<String>,
    pub outcome: String,
    pub outcome_reason: Option<String>,
    pub reviewer_fix_rounds: i32,
    pub ci_fix_rounds: Option<i32>,
    pub build_seconds: Option<i32>,
    pub first_commit_seconds: Option<i32>,
    pub merge_seconds: Option<i32>,
    pub input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub cache_read_tokens: Option<i64>,
    pub cache_write_tokens: Option<i64>,
    pub transcripts: i32,
    pub sandbox_denials: Option<i32>,
    pub missing_tool_commands: Option<i32>,
    pub bell_items: i32,
}

pub async fn get_run_metrics(db: &PgPool, run_id: Uuid) -> sqlx::Result<Option<RunMetrics>> {
    sqlx::query_as(
        "SELECT builder_isolation, outcome, outcome_reason, reviewer_fix_rounds, ci_fix_rounds,
                build_seconds, first_commit_seconds, merge_seconds, input_tokens,
                output_tokens, cache_read_tokens, cache_write_tokens, transcripts,
                sandbox_denials, missing_tool_commands, bell_items
         FROM factory_run_metrics WHERE run_id = $1",
    )
    .bind(run_id)
    .fetch_optional(db)
    .await
}

/// Records metrics for ended runs that have none yet. Returns how many it
/// wrote. One run's failure is logged and doesn't stop the rest.
pub async fn record_ended_runs(state: &AppState, db: &PgPool) -> Result<usize, String> {
    let ended: Vec<Uuid> = sqlx::query_scalar(
        "SELECT f.id FROM factory_runs f
         WHERE f.finished_at < now() - make_interval(secs => $2)
           AND NOT EXISTS (SELECT 1 FROM factory_run_metrics m WHERE m.run_id = f.id)
         ORDER BY f.finished_at
         LIMIT $1",
    )
    .bind(RUNS_PER_TICK)
    .bind(f64::from(SETTLE_SECONDS))
    .fetch_all(db)
    .await
    .map_err(|e| e.to_string())?;
    let mut recorded = 0;
    for run_id in ended {
        match record_run(db, &state.claude_home, run_id).await {
            Ok(true) => recorded += 1,
            Ok(false) => {}
            Err(e) => tracing::warn!("[factory] couldn't record run {run_id}'s metrics: {e}"),
        }
    }
    Ok(recorded)
}

/// What the database says about an ended run.
#[derive(sqlx::FromRow)]
struct Ended {
    status: String,
    error: Option<String>,
    finished_at: Timestamp,
    builder_isolation: Option<String>,
    github_identity: Option<String>,
    /// Its build workspaces' folders, one per ticket that got one.
    workspace_roots: Vec<String>,
    /// When the first build step started, as Unix seconds.
    build_started: Option<f64>,
    build_seconds: Option<f64>,
    merge_seconds: Option<f64>,
    reviewer_fix_rounds: i64,
    ci_fix_rounds: i64,
    bell_items: i64,
    /// Ended within `TRANSCRIPT_DAYS`.
    recent: bool,
}

/// Records one run's metrics. False when it isn't ended or already has a
/// row, which a second instance's tick may have just written.
pub async fn record_run(db: &PgPool, claude_home: &Path, run_id: Uuid) -> sqlx::Result<bool> {
    let Some(ended) = read_ended(db, run_id).await? else {
        return Ok(false);
    };
    if !ended.recent {
        return insert(db, run_id, &ended, &Tally::default()).await;
    }
    let session_ids: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT s.claude_session_id FROM workspace_agent_sessions s
         JOIN factory_tickets t ON t.workspace_id = s.workspace_id WHERE t.run_id = $1
         ORDER BY s.claude_session_id
         LIMIT $2",
    )
    .bind(run_id)
    .bind(MAX_SESSIONS)
    .fetch_all(db)
    .await?;
    let projects = claude_home.join("projects");
    let roots = ended.workspace_roots.clone();
    let read = tokio::task::spawn_blocking(move || {
        tally_files(&transcript_files(&projects, &roots, &session_ids))
    });
    // A read that times out keeps running on the blocking pool until it ends,
    // which the file and line caps bound.
    let tally = match tokio::time::timeout(READ_TIMEOUT, read).await {
        Ok(Ok(tally)) => tally,
        Ok(Err(e)) => {
            tracing::warn!("[factory] run {run_id}'s transcript read failed: {e}");
            Tally::default()
        }
        Err(_) => {
            tracing::warn!("[factory] run {run_id}'s transcript read timed out");
            Tally::default()
        }
    };
    insert(db, run_id, &ended, &tally).await
}

async fn read_ended(db: &PgPool, run_id: Uuid) -> sqlx::Result<Option<Ended>> {
    sqlx::query_as(
        "SELECT f.status, f.error, f.finished_at, t.builder_isolation, t.github_identity,
                ARRAY(SELECT w.root_path FROM factory_tickets a
                      JOIN workspaces w ON w.id = a.workspace_id
                      WHERE a.run_id = f.id AND w.root_path IS NOT NULL
                      ORDER BY a.position) AS workspace_roots,
                extract(epoch FROM b.started)::float8 AS build_started,
                b.seconds AS build_seconds,
                CASE WHEN f.status = 'merged'
                     THEN extract(epoch FROM (
                         SELECT max(m.status_changed_at) FROM factory_tickets m
                         WHERE m.run_id = f.id AND m.status = 'merged') - b.started)::float8 END
                    AS merge_seconds,
                (SELECT count(*) FROM factory_events e
                 WHERE e.run_id = f.id AND e.kind = 'pr_sent_back') AS reviewer_fix_rounds,
                (SELECT count(*) FROM factory_requests r
                 WHERE r.run_id = f.id AND r.purpose = 'app_checks_failed'
                   AND r.choice = $2) AS ci_fix_rounds,
                (SELECT count(*) FROM factory_requests r
                 WHERE r.run_id = f.id AND r.body_source = 'builder') AS bell_items,
                f.finished_at > now() - make_interval(days => $3) AS recent
         FROM factory_runs f
         JOIN factory_tickets t ON t.run_id = f.id AND t.position = 0
         LEFT JOIN LATERAL (
             SELECT min(s.created_at) AS started,
                    sum(extract(epoch FROM COALESCE(s.finished_at, f.finished_at)
                                           - s.created_at))::float8 AS seconds
             FROM factory_steps s WHERE s.run_id = f.id AND s.kind = 'build'
         ) b ON true
         WHERE f.id = $1 AND f.finished_at IS NOT NULL",
    )
    .bind(run_id)
    .bind(super::requests::FIX_AGAIN_OPTION)
    .bind(TRANSCRIPT_DAYS)
    .fetch_optional(db)
    .await
}

/// Every transcript file of the build workspaces' sessions. Claude Code
/// names a project folder after the real path it started in, which can
/// differ from the stored one by a symlink, so both are tried.
fn transcript_files(projects: &Path, roots: &[String], session_ids: &[String]) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for root in roots {
        dirs.push(cc_project_dir_for(root));
        if let Ok(real) = std::fs::canonicalize(root)
            && let Some(real) = real.to_str()
        {
            let real = cc_project_dir_for(real);
            if !dirs.contains(&real) {
                dirs.push(real);
            }
        }
    }
    let mut files = Vec::new();
    // A session id comes from a hook any process in the terminal could call,
    // so only a real UUID reaches a path.
    for id in session_ids.iter().filter_map(|id| Uuid::parse_str(id).ok()) {
        for dir in &dirs {
            let found = session_files(projects, dir, id);
            if !found.is_empty() {
                files.extend(found);
                break;
            }
        }
    }
    files
}

fn seconds(value: Option<f64>) -> Option<i32> {
    value.map(|s| s.round().clamp(0.0, f64::from(i32::MAX)) as i32)
}

/// Writes the row, unless the run was reopened since `ended` was read: a
/// ticket queued again takes the run's old numbers back. Locking the run
/// makes this wait for a retry under way.
async fn insert(db: &PgPool, run_id: Uuid, ended: &Ended, tally: &Tally) -> sqlx::Result<bool> {
    let read = tally.complete();
    let first_commit_seconds = match (tally.first_commit_at, ended.build_started) {
        (Some(at), Some(started)) => seconds(Some(at.timestamp_millis() as f64 / 1000.0 - started)),
        _ => None,
    };
    let ci_fix_rounds =
        (ended.github_identity.as_deref() == Some("app")).then_some(ended.ci_fix_rounds as i32);
    let rows = sqlx::query(
        "INSERT INTO factory_run_metrics
            (run_id, builder_isolation, outcome, outcome_reason, reviewer_fix_rounds,
             ci_fix_rounds, build_seconds, first_commit_seconds, merge_seconds, input_tokens,
             output_tokens, cache_read_tokens, cache_write_tokens, transcripts,
             sandbox_denials, missing_tool_commands, bell_items)
         SELECT f.id, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17
         FROM factory_runs f WHERE f.id = $1 AND f.finished_at = $18 FOR SHARE
         ON CONFLICT (run_id) DO NOTHING",
    )
    .bind(run_id)
    .bind(&ended.builder_isolation)
    .bind(&ended.status)
    .bind(&ended.error)
    .bind(ended.reviewer_fix_rounds as i32)
    .bind(ci_fix_rounds)
    .bind(seconds(ended.build_seconds))
    .bind(first_commit_seconds)
    .bind(seconds(ended.merge_seconds))
    .bind(read.then_some(tally.usage.input))
    .bind(read.then_some(tally.usage.output))
    .bind(read.then_some(tally.usage.cache_read))
    .bind(read.then_some(tally.usage.cache_write))
    .bind(tally.transcripts)
    .bind(read.then_some(tally.sandbox_denials))
    .bind(read.then_some(tally.missing_tool_commands))
    .bind(ended.bell_items as i32)
    .bind(ended.finished_at)
    .execute(db)
    .await?
    .rows_affected();
    Ok(rows == 1)
}
