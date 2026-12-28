//! An agent team's split-pane teammates in a workspace: which tmux panes they
//! run in, their names, and what each is doing.

use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::path::Path;

use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use super::agent_sessions::pid_is_alive;
use crate::AppState;
use crate::features::activity::clip_label;
use crate::features::activity::sessions::WorkKind;
use crate::pty::PtyManager;
use crate::pty::tmux::{OpenError, PaneInfo, TeammateId, Viewer};

/// A field is `None` when nothing has reported it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Teammate {
    /// Its terminal, at `/api/pty/{id}`.
    pub id: String,
    pub name: Option<String>,
    /// The terminal its lead runs in.
    pub lead_session_key: String,
    pub claude_session_id: Option<String>,
    pub cols: u16,
    pub rows: u16,
    /// Someone has it scrolled back in their own tmux window. Until they leave
    /// that, typing here does nothing.
    pub scrolled_in_tmux: bool,
    pub work: Option<WorkKind>,
    pub last_action: Option<String>,
    pub model: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Teammates {
    pub teammates: Vec<Teammate>,
    /// A team is running, but this server can't find tmux to show it with.
    pub tmux_missing: bool,
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct RunningSession {
    session_key: String,
    claude_session_id: String,
    pid: i32,
    /// Whether it held its terminal's foreground as it registered. `None` when
    /// that couldn't be told.
    in_foreground: Option<bool>,
}

impl RunningSession {
    /// A split-pane teammate registers under its lead's terminal without
    /// holding its foreground. A session that couldn't be told apart may lead.
    fn may_lead(&self) -> bool {
        self.in_foreground != Some(false)
    }

    /// Its pid if it may lead. A session that died without saying so keeps its
    /// row, and its pid can come to belong to another process, so one its
    /// terminal knows isn't in front doesn't count.
    fn lead_pid(&self, pty: &PtyManager) -> Option<u32> {
        let lead = self.may_lead() && pty.in_foreground(&self.session_key, self.pid) != Some(false);
        u32::try_from(self.pid).ok().filter(|_| lead)
    }
}

/// The workspace's running sessions. A container build's pids belong to its
/// VM, so they say nothing about this machine.
async fn running_sessions(db: &PgPool, workspace: Uuid) -> sqlx::Result<Vec<RunningSession>> {
    let rows: Vec<RunningSession> = sqlx::query_as(
        "SELECT s.session_key, s.claude_session_id, s.pid, s.in_foreground
         FROM workspace_agent_sessions s JOIN workspaces w ON w.id = s.workspace_id
         WHERE w.id = $1 AND w.status = 'active' AND NOT w.code_in_container
           AND s.ended_at IS NULL
         ORDER BY s.first_seen_at",
    )
    .bind(workspace)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().filter(|r| pid_is_alive(r.pid)).collect())
}

pub async fn list_teammates(
    state: &AppState,
    db: &PgPool,
    workspace: Uuid,
) -> sqlx::Result<Teammates> {
    let teams = state.pty.teams();
    let sessions = running_sessions(db, workspace).await?;
    let mut found = Teammates::default();
    let mut seen = HashSet::new();
    for lead in &sessions {
        let Some(lead_pid) = lead.lead_pid(&state.pty) else {
            continue;
        };
        if !teams.has_socket(lead_pid) || !seen.insert(lead_pid) {
            continue;
        }
        let panes = match teams.panes(lead_pid).await {
            Ok(panes) => panes,
            Err(e) => {
                found.tmux_missing |= e.kind() == ErrorKind::NotFound;
                tracing::warn!("[teammates] couldn't list a team's tmux panes: {e}");
                continue;
            }
        };
        let names = teammate_names(&state.claude_home, &lead.claude_session_id).await;
        let in_team: Vec<&RunningSession> = sessions
            .iter()
            .filter(|s| s.session_key == lead.session_key && !s.may_lead())
            .collect();
        let ttys = terminals_of(in_team.iter().map(|s| s.pid)).await;
        found.teammates.extend(panes.into_iter().map(|pane| {
            let session = in_team
                .iter()
                .find(|s| ttys.get(&s.pid).is_some_and(|tty| *tty == pane.tty));
            let id = TeammateId {
                workspace,
                lead_pid,
                pane: pane.id,
            };
            describe(state, id, lead, pane, session.copied(), &names)
        }));
    }
    Ok(found)
}

fn describe(
    state: &AppState,
    id: TeammateId,
    lead: &RunningSession,
    pane: PaneInfo,
    session: Option<&RunningSession>,
    names: &HashMap<String, String>,
) -> Teammate {
    let reported = session.and_then(|s| {
        state
            .activity
            .sessions
            .snapshot(&s.session_key, &s.claude_session_id)
    });
    let name = names
        .get(&pane.id.to_string())
        .map_or(pane.title.as_str(), String::as_str);
    Teammate {
        id: id.to_string(),
        name: Some(clip_label(name)).filter(|name| !name.is_empty()),
        lead_session_key: lead.session_key.clone(),
        claude_session_id: session.map(|s| s.claude_session_id.clone()),
        cols: pane.size.cols,
        rows: pane.size.rows,
        scrolled_in_tmux: pane.in_mode,
        work: reported.as_ref().and_then(|s| s.work),
        model: reported
            .as_ref()
            .and_then(|s| s.model.clone().or_else(|| s.start_model.clone())),
        last_action: reported.and_then(|s| s.last_action),
    }
}

/// Opens a teammate's terminal for a viewer. The lead has to be a session this
/// workspace is running, so an id can't point Yarvis at another tmux server.
pub async fn open(state: &AppState, id: TeammateId) -> Result<Viewer, OpenError> {
    let db = state
        .db
        .pool()
        .map_err(|_| OpenError::Failed("the database isn't ready yet".into()))?;
    let is_lead = running_sessions(db, id.workspace)
        .await
        .map_err(|e| OpenError::Failed(format!("couldn't look the team up: {e}")))?
        .iter()
        .any(|s| s.lead_pid(&state.pty) == Some(id.lead_pid));
    if !is_lead {
        return Err(OpenError::Refused("that team has ended".into()));
    }
    state.pty.teams().open(id.lead_pid, id.pane).await
}

#[derive(Deserialize)]
struct TeamFile {
    #[serde(default)]
    members: Vec<serde_json::Value>,
}

/// Teammates' names by pane (`%1`), from Claude Code's team file. Its fields
/// aren't documented, so anything unexpected gives no name rather than an
/// error, and the pane's title stands in.
async fn teammate_names(claude_home: &Path, lead_session: &str) -> HashMap<String, String> {
    let Some(short) = lead_session
        .get(..8)
        .filter(|s| s.bytes().all(|b| b.is_ascii_hexdigit()))
    else {
        return HashMap::new();
    };
    let path = claude_home
        .join("teams")
        .join(format!("session-{short}"))
        .join("config.json");
    let Ok(text) = tokio::fs::read(path).await else {
        return HashMap::new();
    };
    let Ok(team) = serde_json::from_slice::<TeamFile>(&text) else {
        return HashMap::new();
    };
    team.members
        .iter()
        .filter_map(|m| {
            let text = |key: &str| m.get(key)?.as_str().map(str::to_string);
            Some((text("tmuxPaneId")?, text("name")?))
        })
        .collect()
}

/// The terminal device each process runs in, such as `/dev/ttys012`, which is
/// how tmux names a pane's.
async fn terminals_of(pids: impl Iterator<Item = i32>) -> HashMap<i32, String> {
    let pids: Vec<String> = pids.map(|pid| pid.to_string()).collect();
    if pids.is_empty() {
        return HashMap::new();
    }
    let output = tokio::process::Command::new("ps")
        .args(["-o", "pid=,tty=", "-p", &pids.join(",")])
        .kill_on_drop(true)
        .output()
        .await;
    match output {
        Ok(output) => parse_terminals(&String::from_utf8_lossy(&output.stdout)),
        Err(e) => {
            tracing::warn!("[teammates] couldn't look up teammates' terminals: {e}");
            HashMap::new()
        }
    }
}

fn parse_terminals(ps: &str) -> HashMap<i32, String> {
    ps.lines()
        .filter_map(|line| {
            let (pid, tty) = line.trim().split_once(char::is_whitespace)?;
            Some((pid.parse().ok()?, format!("/dev/{}", tty.trim())))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_terminals_as_macos_and_linux_print_them() {
        let ttys = parse_terminals("  412 ttys012 \n 9 pts/3\n77 ??\n\n");
        assert_eq!(ttys[&412], "/dev/ttys012");
        assert_eq!(ttys[&9], "/dev/pts/3");
        // No terminal matches no pane.
        assert_eq!(ttys[&77], "/dev/??");
    }

    #[tokio::test]
    async fn names_come_from_the_leads_team_file_when_it_can_be_read() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("teams/session-0b6a3f1e");
        std::fs::create_dir_all(&dir).unwrap();
        let lead = "0b6a3f1e-9c1d-4e55-8a5b-2f3c4d5e6f70";
        assert!(teammate_names(home.path(), lead).await.is_empty());
        let file = dir.join("config.json");
        std::fs::write(
            &file,
            r#"{"members": [{"name": "team-lead", "tmuxPaneId": "leader"},
                {"name": "tests", "tmuxPaneId": "%1"}, {"name": 4}, "odd"]}"#,
        )
        .unwrap();
        assert_eq!(teammate_names(home.path(), lead).await["%1"], "tests");
        std::fs::write(&file, "[]").unwrap();
        assert!(teammate_names(home.path(), lead).await.is_empty());
        assert!(teammate_names(home.path(), "../../etc").await.is_empty());
    }
}
