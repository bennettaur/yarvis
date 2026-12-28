//! The registry of Claude Code sessions running in each workspace, fed by the
//! SessionStart/SessionEnd hooks `claude_settings` installs. It answers which
//! sessions are attached to a workspace right now, and which process is the
//! agent in a given PTY, which is what lets a send prove Claude is the one
//! reading the prompt.

use std::collections::{HashMap, HashSet};

use hmac::{Hmac, KeyInit, Mac};
use serde::Serialize;
use sha2::Sha256;
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_db::Timestamp;

use crate::AppState;
use crate::harness::BUILTIN_HARNESS_ID;

// A row's `end_reason` is either the reason Claude Code's SessionEnd hook sent
// or one of Yarvis's own below. Only Claude's `other` leaves it resumable.

/// A session whose process exited without a SessionEnd.
pub const PROCESS_GONE_END_REASON: &str = "process-gone";
/// Yarvis stopped the workspace's agent tab itself.
pub const STOPPED_END_REASON: &str = "stopped";
/// Every session of a workspace being archived.
pub const ARCHIVED_END_REASON: &str = "archived";
/// A session Yarvis relaunched with `--resume`.
const RESUMED_END_REASON: &str = "resumed";
/// A session whose relaunch the core refused.
const RESUME_FAILED_END_REASON: &str = "resume-failed";

/// The SessionEnd reason Claude Code reports when a signal ends it, which is
/// what the app quitting does: closing the PTY sends SIGHUP. `/exit`, Ctrl+C
/// or Ctrl+D report `prompt_input_exit` instead. A session ended this way was
/// cut off rather than finished, so it stays resumable, and Yarvis's own stop,
/// close and archive overwrite it.
///
/// As SQL: "still open, or only cut off by a signal", so it can be resumed.
macro_rules! unfinished {
    () => {
        "(ended_at IS NULL OR end_reason = 'other')"
    };
}

/// Claude Code session ids are UUIDs, and only that shape is ever resumed:
/// the id goes on Claude's command line, and one starting with `-` would be
/// read as a flag.
fn is_claude_session_uuid(id: &str) -> bool {
    let groups: Vec<&str> = id.split('-').collect();
    groups.len() == 5
        && groups
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(g, len)| g.len() == len && g.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// True when `token` is the core's signature of `harness_id` for PTY
/// `session_key` (`pty::env::harness_token`). The harness decides what a
/// restart relaunches the session with, so it is taken only from the core: a
/// process in the terminal holds this token for the harness it was launched
/// with and can't mint one for another.
pub fn harness_token_matches(
    signing_key: &str,
    session_key: &str,
    harness_id: &str,
    token: &str,
) -> bool {
    let Some(signature) = decode_hex_64(token) else {
        return false;
    };
    let mut mac = Hmac::<Sha256>::new_from_slice(signing_key.as_bytes())
        .expect("HMAC accepts a key of any length");
    mac.update(format!("harness:{session_key}:{harness_id}").as_bytes());
    mac.verify_slice(&signature).is_ok()
}

/// 32 bytes from 64 lowercase hex characters, or `None` for anything else.
fn decode_hex_64(token: &str) -> Option<Vec<u8>> {
    if token.len() != 64
        || !token
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    (0..64)
        .step_by(2)
        .map(|i| u8::from_str_radix(&token[i..i + 2], 16).ok())
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentSessionStart {
    pub workspace_id: Uuid,
    pub session_key: String,
    pub claude_session_id: String,
    pub pid: i32,
    /// Whether the process holds the PTY's foreground. An agent team's
    /// split-pane teammate has the lead's environment, so it registers under
    /// the lead's PTY while running in a tmux pane. `None` means unknown.
    pub in_foreground: Option<bool>,
    /// The harness the PTY was launched with; `None` means unknown.
    pub harness: Option<String>,
    pub source: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentSessionEnd {
    pub session_key: String,
    pub claude_session_id: String,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveAgentSession {
    pub session_key: String,
    pub claude_session_id: String,
    pub pid: i32,
    pub source: Option<String>,
    pub started_at: Timestamp,
    /// The earliest-registered session still running in the workspace.
    pub primary: bool,
}

/// Records a session start. A resume arrives with a session id already on
/// file, so it reopens that row with the new pid rather than adding a second
/// one, and keeps `first_seen_at` so the session stays primary if it was.
pub async fn record_agent_session_start(
    db: &PgPool,
    start: &AgentSessionStart,
) -> sqlx::Result<()> {
    // A session that died without a SessionEnd looks like the lead of one that
    // starts outside the foreground, so close it first.
    if start.in_foreground == Some(false) {
        close_dead_sessions_in_terminal(db, &start.session_key).await?;
    }
    // `harness` is left as first registered. A re-registration may come
    // without one (the empty value needs no signature), and taking that would
    // let a process in the terminal choose the built-in agent for the
    // session's next relaunch.
    sqlx::query(
        "INSERT INTO workspace_agent_sessions
            (workspace_id, session_key, claude_session_id, pid, harness, source, in_foreground)
         VALUES ($1, $2, $3, $4, $5, $6, $7)
         ON CONFLICT (session_key, claude_session_id) DO UPDATE SET
            pid = EXCLUDED.pid,
            in_foreground = EXCLUDED.in_foreground,
            source = EXCLUDED.source,
            started_at = now(),
            ended_at = NULL,
            end_reason = NULL",
    )
    .bind(start.workspace_id)
    .bind(&start.session_key)
    .bind(&start.claude_session_id)
    .bind(start.pid)
    .bind(&start.harness)
    .bind(&start.source)
    .bind(start.in_foreground)
    .execute(db)
    .await?;
    Ok(())
}

async fn close_dead_sessions_in_terminal(db: &PgPool, session_key: &str) -> sqlx::Result<()> {
    let open: Vec<(Uuid, i32)> = sqlx::query_as(
        "SELECT id, pid FROM workspace_agent_sessions
         WHERE session_key = $1 AND ended_at IS NULL",
    )
    .bind(session_key)
    .fetch_all(db)
    .await?;
    for (id, pid) in open {
        if pid_is_alive(pid) {
            continue;
        }
        // The pid match leaves a session that has just registered again alone.
        sqlx::query(
            "UPDATE workspace_agent_sessions SET ended_at = now(), end_reason = $3
             WHERE id = $1 AND pid = $2 AND ended_at IS NULL",
        )
        .bind(id)
        .bind(pid)
        .bind(PROCESS_GONE_END_REASON)
        .execute(db)
        .await?;
    }
    Ok(())
}

pub async fn record_agent_session_end(db: &PgPool, end: &AgentSessionEnd) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE workspace_agent_sessions SET ended_at = now(), end_reason = $3
         WHERE session_key = $1 AND claude_session_id = $2 AND ended_at IS NULL",
    )
    .bind(&end.session_key)
    .bind(&end.claude_session_id)
    .bind(&end.reason)
    .execute(db)
    .await?;
    Ok(())
}

/// Marks a workspace's unfinished sessions ended, so nothing resumes them on
/// the next start. Covers every PTY in the workspace, or only `session_key`
/// when given. That includes one already cut off by a signal: killing the PTY
/// is what sent it, and its SessionEnd can land before this does.
pub async fn end_workspace_agent_sessions(
    db: &PgPool,
    workspace_id: Uuid,
    reason: &str,
    session_key: Option<&str>,
) -> sqlx::Result<()> {
    sqlx::query(concat!(
        "UPDATE workspace_agent_sessions SET ended_at = now(), end_reason = $2
         WHERE workspace_id = $1 AND ",
        unfinished!(),
        " AND ($3::text IS NULL OR session_key = $3)"
    ))
    .bind(workspace_id)
    .bind(reason)
    .bind(session_key)
    .execute(db)
    .await?;
    Ok(())
}

/// Permission to resume one Claude Code session. Built only by
/// [`find_resumable`] from a session row its SessionStart hook verified. The
/// fields are private to this module, so nothing else can make one.
pub struct ResumeGrant {
    workspace_id: String,
    root_path: String,
    workspace_name: String,
    claude_session_id: String,
    /// The stored harness id. A row from before harnesses is the built-in agent.
    harness: String,
    pid: i32,
}

impl ResumeGrant {
    pub fn workspace_id(&self) -> &str {
        &self.workspace_id
    }

    pub fn root_path(&self) -> &str {
        &self.root_path
    }

    pub fn workspace_name(&self) -> &str {
        &self.workspace_name
    }

    pub fn claude_session_id(&self) -> &str {
        &self.claude_session_id
    }

    pub fn harness(&self) -> &str {
        &self.harness
    }

    /// What [`record_resume_attempt`] needs once the grant has been spent.
    pub fn attempt(&self) -> ResumeAttempt {
        ResumeAttempt {
            workspace_id: self.workspace_id.clone(),
            claude_session_id: self.claude_session_id.clone(),
            pid: self.pid,
        }
    }
}

/// The row a resume was tried for. Grants nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResumeAttempt {
    pub workspace_id: String,
    pub claude_session_id: String,
    pub pid: i32,
}

#[derive(sqlx::FromRow)]
struct ResumeRow {
    workspace_id: Uuid,
    workspace_name: String,
    root_path: String,
    pending_issue_prompt: Option<String>,
    claude_session_id: String,
    pid: i32,
    harness: Option<String>,
    in_foreground: Option<bool>,
    /// Whether a session outside the tab's foreground started after this one
    /// ended.
    superseded: bool,
    unfinished: bool,
}

/// The agent-tab sessions to resume after a restart. See
/// [`find_resumable_with`].
pub async fn find_resumable(state: &AppState) -> Result<Vec<ResumeGrant>, sqlx::Error> {
    let db = state.db.pool().map_err(|_| sqlx::Error::PoolClosed)?;
    find_resumable_with(db, pid_is_alive).await
}

/// For each active workspace, the most recently started session in its
/// `ws-claude:` tab, when it is unfinished and its process is gone. A session
/// the user exited or Yarvis stopped is finished, and an archived workspace is
/// skipped. A live pid means only the server restarted and the session is
/// still running. A workspace still owed its kick-off prompt is left out,
/// since the kick-off starts its session.
///
/// The session must be known to have run in the tab's foreground. One outside
/// it, such as an agent team's teammate in a tmux pane, is passed over for the
/// lead. The lead was still running when its teammates started, so a session
/// that had already ended by then isn't their lead and stays ended. When it
/// isn't known where the newest one ran, nothing is resumed: it could be a
/// teammate, or have replaced the one before it.
///
/// Must run before anything calls [`reap_and_list_agent_sessions`], which
/// closes these same rows as `process-gone`.
pub async fn find_resumable_with(
    db: &PgPool,
    is_alive: impl Fn(i32) -> bool,
) -> Result<Vec<ResumeGrant>, sqlx::Error> {
    let rows: Vec<ResumeRow> = sqlx::query_as(concat!(
        "SELECT s.workspace_id, w.name AS workspace_name, w.root_path,
                w.pending_issue_prompt, s.claude_session_id, s.pid, s.harness,
                s.in_foreground,
                EXISTS (
                    SELECT 1 FROM workspace_agent_sessions later
                    WHERE later.session_key = s.session_key
                      AND later.in_foreground IS FALSE
                      AND later.started_at > s.ended_at
                ) AS superseded,
                ",
        unfinished!(),
        " AS unfinished
         FROM workspace_agent_sessions s
         JOIN workspaces w ON w.id = s.workspace_id
         WHERE w.status = 'active'
           -- A container build's session comes back through the factory's tick.
           AND NOT w.code_in_container
           AND s.session_key = 'ws-claude:' || s.workspace_id::text
           AND s.in_foreground IS NOT FALSE
         ORDER BY s.started_at DESC"
    ))
    .fetch_all(db)
    .await?;

    let mut seen = HashSet::new();
    let mut grants = Vec::new();
    for r in rows {
        // Only the newest session counts: an older one left open doesn't come
        // back after the user moved on to a later session that ended.
        if !seen.insert(r.workspace_id) {
            continue;
        }
        if !r.unfinished || r.pending_issue_prompt.is_some() || is_alive(r.pid) {
            continue;
        }
        if r.in_foreground != Some(true) || r.superseded {
            continue;
        }
        if !is_claude_session_uuid(&r.claude_session_id) {
            continue;
        }
        grants.push(ResumeGrant {
            workspace_id: r.workspace_id.to_string(),
            root_path: r.root_path,
            workspace_name: r.workspace_name,
            claude_session_id: r.claude_session_id,
            harness: r.harness.unwrap_or_else(|| BUILTIN_HARNESS_ID.to_string()),
            pid: r.pid,
        });
    }
    Ok(grants)
}

/// Closes a session once Yarvis has tried to relaunch it, whether or not the
/// core took the launch, so each cut-off session gets one attempt rather than
/// one on every restart. A resumed Claude registers again under the same
/// session id, which reopens the row with its new pid; the pid match keeps
/// this from closing it if that registration lands first.
pub async fn record_resume_attempt(
    db: &PgPool,
    attempt: &ResumeAttempt,
    launched: bool,
) -> sqlx::Result<()> {
    let Ok(workspace_id) = Uuid::parse_str(&attempt.workspace_id) else {
        return Ok(());
    };
    let reason = if launched {
        RESUMED_END_REASON
    } else {
        RESUME_FAILED_END_REASON
    };
    sqlx::query(concat!(
        "UPDATE workspace_agent_sessions SET ended_at = now(), end_reason = $4
         WHERE workspace_id = $1 AND session_key = 'ws-claude:' || $1::text
           AND claude_session_id = $2 AND pid = $3 AND ",
        unfinished!()
    ))
    .bind(workspace_id)
    .bind(&attempt.claude_session_id)
    .bind(attempt.pid)
    .bind(reason)
    .execute(db)
    .await?;
    Ok(())
}

/// True when a process with this pid exists. EPERM still means a process
/// exists, just one owned by another user (a recycled pid can be).
pub fn pid_is_alive(pid: i32) -> bool {
    if pid <= 0 {
        // kill(0) and kill(-n) signal process groups, not one process.
        return false;
    }
    // SAFETY: signal 0 only checks that the process exists.
    if unsafe { libc::kill(pid, 0) } == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[derive(sqlx::FromRow)]
struct OpenRow {
    id: Uuid,
    workspace_id: Uuid,
    session_key: String,
    claude_session_id: String,
    pid: i32,
    source: Option<String>,
    started_at: Timestamp,
}

/// The sessions running in each of `workspace_ids`, earliest-registered
/// first. Also writes: a row whose process has gone is closed here rather than
/// returned, because a killed or crashed Claude never fires SessionEnd. Every
/// id asked about gets an entry, empty when nothing is running there.
pub async fn reap_and_list_agent_sessions(
    db: &PgPool,
    workspace_ids: &[Uuid],
    is_alive: impl Fn(i32) -> bool,
) -> sqlx::Result<HashMap<Uuid, Vec<LiveAgentSession>>> {
    let mut by_workspace: HashMap<Uuid, Vec<LiveAgentSession>> =
        workspace_ids.iter().map(|id| (*id, Vec::new())).collect();
    if workspace_ids.is_empty() {
        return Ok(by_workspace);
    }
    let rows: Vec<OpenRow> = sqlx::query_as(
        "SELECT id, workspace_id, session_key, claude_session_id, pid, source, started_at
         FROM workspace_agent_sessions
         WHERE workspace_id = ANY($1) AND ended_at IS NULL
         ORDER BY first_seen_at ASC",
    )
    .bind(workspace_ids)
    .fetch_all(db)
    .await?;

    let gone: Vec<Uuid> = rows
        .iter()
        .filter(|r| !is_alive(r.pid))
        .map(|r| r.id)
        .collect();
    if !gone.is_empty() {
        sqlx::query(
            "UPDATE workspace_agent_sessions SET ended_at = now(), end_reason = $2
             WHERE id = ANY($1)",
        )
        .bind(&gone)
        .bind(PROCESS_GONE_END_REASON)
        .execute(db)
        .await?;
    }

    for r in rows {
        if gone.contains(&r.id) {
            continue;
        }
        if let Some(sessions) = by_workspace.get_mut(&r.workspace_id) {
            let primary = sessions.is_empty();
            sessions.push(LiveAgentSession {
                session_key: r.session_key,
                claude_session_id: r.claude_session_id,
                pid: r.pid,
                source: r.source,
                started_at: r.started_at,
                primary,
            });
        }
    }
    Ok(by_workspace)
}
