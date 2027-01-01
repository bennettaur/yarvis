//! Setup consent: what the prompt shows, and running the script on a yes.

use std::path::PathBuf;

use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_git::exec::{OutputSource, SETUP_LOG_CAP, keep_tail, run_setup_script};
use yarvis_llm::error::LineRedactor;

use super::lifecycle::PR_COLUMNS;
use super::sync::clone_lock;
use super::{
    ReviewDeps, ReviewResult, ReviewWorkspaceError, ReviewWorkspacePr, WORKTREE_READY,
    assert_worktree_in_workspace, get_review_pr, require_active_workspace, review_clone_path,
    safe_message,
};
use crate::AppState;
use crate::features::review_workspaces::progress::{
    ReviewProgressEvent, ReviewRunPhase, RunHandle,
};
use crate::features::review_workspaces::setup_guard::{restore_git_state, snapshot_git_state};

/// Allowlisted variables a review's setup script doesn't get, on top of the
/// provider secrets every spawned command is denied. The SSH agent would let a
/// PR's own code authenticate as the user to any host their keys open. Named
/// in the consent prompt, so the user knows a script needing them will fail.
pub const SETUP_WITHHELD_ENV: [&str; 4] = [
    "SSH_AUTH_SOCK",
    "SSH_AGENT_PID",
    "GIT_SSH",
    "GIT_SSH_COMMAND",
];

/// Said in the consent prompt: agreeing runs the PR's code, and only
/// what runs after setup gets a sandbox.
pub const SETUP_SANDBOX_NOTES: &str = "Agreeing runs this pull request's code on your machine as you. The setup script runs without \
     a sandbox, with no provider secrets or SSH agent. Mutation testing and repo verification later run theirs in a \
     macOS sandbox (loopback-only network, writes only to a scratch copy, no reads of your \
     credentials); that is a second line of defence, not a reason to run code you don't trust.";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupInfo {
    pub script: Option<String>,
    pub author: Option<String>,
    pub branch: Option<String>,
    /// The commit the script would run against; sent back with the answer.
    pub head_sha: Option<String>,
    /// Environment variables the script will not be given.
    pub withheld_env: &'static [&'static str],
    /// What runs sandboxed and what doesn't, for the consent prompt to say plainly.
    pub sandbox_notes: &'static str,
    pub consent: Option<String>,
    /// The head commit `consent` was given for; consent for another head no
    /// longer applies.
    pub consent_head_sha: Option<String>,
    pub status: Option<String>,
    pub log: Option<String>,
}

/// What the consent prompt shows: who wrote the PR, its branch and commit,
/// and the exact script.
pub async fn review_setup_info(
    state: &AppState,
    workspace_id: Uuid,
    pr_id: Uuid,
    deps: &dyn ReviewDeps,
) -> ReviewResult<SetupInfo> {
    let pr = get_review_pr(state.db.pool()?, workspace_id, pr_id).await?;
    Ok(SetupInfo {
        script: deps.setup_script_for(&pr.pr_ref).await?,
        author: pr.author,
        branch: pr.head_ref,
        head_sha: pr.head_sha,
        withheld_env: &SETUP_WITHHELD_ENV,
        sandbox_notes: SETUP_SANDBOX_NOTES,
        consent: pr.setup_consent,
        consent_head_sha: pr.setup_head_sha,
        status: pr.setup_status,
        log: pr.setup_log,
    })
}

/// The user's answer to the consent prompt, with the script and head they
/// were shown.
#[derive(Debug, Clone)]
pub struct SetupAnswer {
    pub grant: bool,
    pub script: Option<String>,
    pub head_sha: Option<String>,
}

/// Records consent for the PR's head. `status` is left as it is when `None`,
/// and the log is cleared when `clear_log` is set.
async fn record_consent(
    db: &PgPool,
    id: Uuid,
    consent: &str,
    head_sha: Option<&str>,
    status: Option<&str>,
    clear_log: bool,
) -> ReviewResult<ReviewWorkspacePr> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "UPDATE review_workspace_prs SET setup_consent = $2, setup_head_sha = $3, \
         setup_status = COALESCE($4, setup_status), \
         setup_log = CASE WHEN $5 THEN NULL ELSE setup_log END \
         WHERE id = $1 RETURNING {PR_COLUMNS}"
    )))
    .bind(id)
    .bind(consent)
    .bind(head_sha)
    .bind(status)
    .bind(clear_log)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| ReviewWorkspaceError::not_found("pull request not found"))
}

/// Records the user's answer and, on a yes, runs the setup script in the PR's
/// worktree in the background (output on the PR's progress stream).
///
/// Nothing runs unless the script and head commit in the answer still match:
/// consent is to *that* script against *that* code. An edit to the registered
/// repo's setup, or a push a refresh picked up, between the prompt and the
/// answer is refused rather than run on the strength of a yes to something
/// else.
pub async fn answer_review_setup(
    state: &AppState,
    workspace_id: Uuid,
    pr_id: Uuid,
    answer: SetupAnswer,
    deps: &dyn ReviewDeps,
) -> ReviewResult<ReviewWorkspacePr> {
    let db = state.db.pool()?;
    require_active_workspace(db, workspace_id).await?;
    let pr = get_review_pr(db, workspace_id, pr_id).await?;
    if !answer.grant {
        return record_consent(db, pr.id, "declined", pr.head_sha.as_deref(), None, false).await;
    }

    if pr.worktree_status != WORKTREE_READY {
        return Err(ReviewWorkspaceError::conflict(format!(
            "the checkout is {}, not ready",
            pr.worktree_status
        )));
    }
    if answer.head_sha.is_none() || answer.head_sha != pr.head_sha {
        return Err(ReviewWorkspaceError::conflict(
            "the pull request has moved since setup was offered; review it again",
        ));
    }
    let script = deps.setup_script_for(&pr.pr_ref).await?;
    if answer.script != script {
        return Err(ReviewWorkspaceError::conflict(
            "the setup script changed since it was shown; review it again",
        ));
    }
    let Some(script) = script else {
        return record_consent(
            db,
            pr.id,
            "granted",
            pr.head_sha.as_deref(),
            Some("skipped"),
            false,
        )
        .await;
    };

    // Claimed before anything is written, so a request that loses the race to
    // a sync (or another yes) is refused without leaving `running` on the row.
    let Some(run) = state
        .review_workspaces
        .progress
        .claim_run(&pr.id.to_string())
    else {
        return Err(ReviewWorkspaceError::conflict(
            "this pull request is still being updated",
        ));
    };
    let row = match record_consent(
        db,
        pr.id,
        "granted",
        pr.head_sha.as_deref(),
        Some("running"),
        true,
    )
    .await
    {
        Ok(row) => row,
        Err(e) => {
            run.finish();
            return Err(e);
        }
    };
    let state = state.clone();
    tokio::spawn(async move { run_setup(&state, &pr, &script, run).await });
    Ok(row)
}

/// A line this long is sent on without its end: the PR's code decides what is
/// printed, and could otherwise fill memory with one endless line.
const MAX_PENDING_LINE: usize = 64 * 1024;

/// How much of an endless line is held back so as not to cut a secret in two.
const MAX_HELD_WORD: usize = 4 * 1024;

/// The script's output on its way to the progress stream and the row, which
/// keeps its tail. It is redacted a line at a time, since a secret can arrive
/// split across two reads.
struct SetupOutput<'a> {
    run: &'a RunHandle,
    redactor: LineRedactor,
    /// The unfinished lines. One each, since the other output can interrupt a
    /// line halfway through a secret.
    stdout: String,
    stderr: String,
    tail: String,
}

impl<'a> SetupOutput<'a> {
    fn new(run: &'a RunHandle) -> Self {
        Self {
            run,
            redactor: LineRedactor::default(),
            stdout: String::new(),
            stderr: String::new(),
            tail: String::new(),
        }
    }

    fn pending(&mut self, source: OutputSource) -> &mut String {
        match source {
            OutputSource::Stdout => &mut self.stdout,
            OutputSource::Stderr => &mut self.stderr,
        }
    }

    fn push(&mut self, source: OutputSource, text: &str) {
        let pending = self.pending(source);
        // Postgres refuses a NUL, which would leave the run marked running.
        // It goes before the redaction, which it would hide a secret from.
        pending.push_str(&text.replace('\0', ""));
        // A carriage return ends a line too, or a progress bar would show
        // only once it is done.
        if let Some(end) = pending.rfind(['\n', '\r']) {
            let rest = pending.split_off(end + 1);
            let lines = std::mem::replace(pending, rest);
            self.send_redacted(&lines);
        }
        let pending = self.pending(source);
        if pending.len() >= MAX_PENDING_LINE {
            let cut = pending
                .char_indices()
                .rfind(|(_, c)| !c.is_alphanumeric() && !"_-.+/=".contains(*c))
                .map(|(at, c)| at + c.len_utf8())
                .filter(|cut| pending.len() - cut <= MAX_HELD_WORD)
                .unwrap_or(pending.len());
            let rest = pending.split_off(cut);
            let line = std::mem::replace(pending, rest);
            self.send_redacted(&line);
        }
    }

    fn send_redacted(&mut self, lines: &str) {
        let mut redacted = String::with_capacity(lines.len());
        for line in lines.split_inclusive(['\n', '\r']) {
            let body = line.trim_end_matches(['\n', '\r']);
            // The redactor counts the lines of a private key, and the second
            // half of a CRLF isn't one.
            if !body.is_empty() {
                redacted.push_str(&self.redactor.redact(body));
            }
            redacted.push_str(&line[body.len()..]);
        }
        self.send(redacted);
    }

    /// Adds a line of Yarvis's own.
    fn note(&mut self, text: &str) {
        self.flush();
        if !self.tail.is_empty() && !self.tail.ends_with('\n') {
            self.send("\n".to_string());
        }
        self.send(format!("{text}\n"));
    }

    fn flush(&mut self) {
        for source in [OutputSource::Stdout, OutputSource::Stderr] {
            let line = std::mem::take(self.pending(source));
            if !line.is_empty() {
                self.send_redacted(&line);
            }
        }
    }

    fn send(&mut self, text: String) {
        self.tail.push_str(&text);
        keep_tail(&mut self.tail, SETUP_LOG_CAP);
        self.run.emit(ReviewProgressEvent::Log { text });
    }

    /// The end of the output, for the row.
    fn finish(mut self) -> String {
        self.flush();
        self.tail
    }
}

async fn run_setup(state: &AppState, pr: &ReviewWorkspacePr, script: &str, run: RunHandle) {
    run.emit(ReviewProgressEvent::Start {
        phase: ReviewRunPhase::Setup,
    });
    let mut output = SetupOutput::new(&run);
    let (status, error) = match run_script(state, pr, script, &mut output).await {
        Ok(0) => ("succeeded", None),
        Ok(code) => ("failed", Some(format!("setup script exited {code}"))),
        Err(message) => ("failed", Some(message)),
    };
    // The row has nowhere else to keep why it failed.
    if let Some(reason) = &error {
        output.note(reason);
    }
    let log_tail = output.finish();
    run.emit(ReviewProgressEvent::Done {
        phase: ReviewRunPhase::Setup,
        status: status.into(),
        error,
    });
    let recorded = match state.db.pool() {
        Ok(db) => sqlx::query(
            "UPDATE review_workspace_prs SET setup_status = $2, setup_log = $3 WHERE id = $1",
        )
        .bind(pr.id)
        .bind(status)
        .bind(&log_tail)
        .execute(db)
        .await
        .map(|_| ())
        .map_err(|e| e.to_string()),
        Err(e) => Err(e.to_string()),
    };
    if let Err(e) = recorded {
        tracing::error!("[review-workspaces] failed to record setup: {e}");
    }
    run.finish();
}

/// Runs the script with the clone's git state snapshotted around it, and puts
/// back what the script changed. Returns the exit code.
async fn run_script(
    state: &AppState,
    pr: &ReviewWorkspacePr,
    script: &str,
    output: &mut SetupOutput<'_>,
) -> Result<i32, String> {
    let root = state.workspaces.root();
    assert_worktree_in_workspace(root, pr).map_err(|e| safe_message(&e))?;
    let clone_path = review_clone_path(root, &pr.pr_ref).map_err(|e| safe_message(&e))?;
    let worktree = PathBuf::from(&pr.worktree_path);
    let snapshot = snapshot_git_state(&clone_path, &worktree).map_err(|e| safe_message(&e))?;
    let mut on_chunk = |source, text: &str| output.push(source, text);
    // The scrubbed environment minus the SSH agent: no provider secrets, no
    // git credentials, no way to borrow the user's keys.
    let result = run_setup_script(
        worktree,
        script,
        &mut on_chunk,
        SETUP_WITHHELD_ENV.iter().map(|s| s.to_string()).collect(),
    )
    .await;
    let restored = {
        let _guard = clone_lock(state, &clone_path).await;
        restore_git_state(&snapshot)
    };
    match restored {
        Ok(paths) if !paths.is_empty() => {
            let names: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
            output.note(&format!(
                "Put back git files the setup script changed: {}",
                names.join(", ")
            ));
        }
        Ok(_) => {}
        Err(e) => {
            tracing::error!("[review-workspaces] could not restore git state: {e}");
            return Err(safe_message(&e));
        }
    }
    let result = result.map_err(|e| safe_message(&e))?;
    Ok(result.exit_code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::review_workspaces::progress::Progress;
    use OutputSource::{Stderr, Stdout};

    const TOKEN: &str = "ghp_a1B2a1B2a1B2a1B2a1B2a1B2a1B2a1B2a1B2";

    fn kept(feed: impl FnOnce(&mut SetupOutput<'_>)) -> String {
        let run = Progress::default().claim_run("pr").unwrap();
        let mut output = SetupOutput::new(&run);
        feed(&mut output);
        output.finish()
    }

    #[tokio::test]
    async fn redacts_a_private_key_however_its_lines_arrive() {
        let line = "MIIEvQIBADANBgkq".repeat(4);
        let text =
            format!("-----BEGIN PRIVATE KEY-----\n{line}\n{line}\n-----END PRIVATE KEY-----\nok\n");
        let log = kept(|output| {
            for piece in text.as_bytes().chunks(7) {
                output.push(Stdout, std::str::from_utf8(piece).unwrap());
            }
        });
        assert!(!log.contains("MIIEvQIB"), "{log}");
        assert!(log.ends_with("ok\n"), "{log}");
    }

    #[tokio::test]
    async fn keeps_an_unfinished_last_line_and_puts_a_note_on_its_own() {
        let log = kept(|output| {
            output.push(Stdout, "10%\r20%\r\nno newline\0");
            output.note("setup script exited 1");
        });
        assert_eq!(log, "10%\r20%\r\nno newline\nsetup script exited 1\n");
    }

    #[tokio::test]
    async fn sends_an_endless_line_on_and_keeps_only_the_end_of_the_output() {
        let log = kept(|output| {
            output.push(Stdout, &"é ".repeat(MAX_PENDING_LINE));
            assert!(output.stdout.is_empty());
            output.push(Stdout, "end");
        });
        assert!(log.len() <= SETUP_LOG_CAP, "{}", log.len());
        assert!(log.ends_with("é end"));
    }

    #[tokio::test]
    async fn redacts_a_token_the_other_output_interrupts() {
        let (start, end) = TOKEN.split_at(12);
        let log = kept(|output| {
            output.push(Stdout, &format!("using {start}"));
            output.push(Stderr, "warning: old lockfile\n");
            output.push(Stdout, &format!("{end}\n"));
        });
        assert!(!log.contains(end), "{log}");
        assert!(log.contains("warning: old lockfile\n"), "{log}");
    }

    #[tokio::test]
    async fn redacts_a_token_with_nuls_or_across_the_cut_in_an_endless_line() {
        let spaced: String = TOKEN.chars().flat_map(|c| [c, '\0']).collect();
        let (start, end) = TOKEN.split_at(12);
        let log = kept(|output| {
            output.push(Stdout, &format!("{spaced}\n"));
            output.push(
                Stdout,
                &format!("{}{start}", "x ".repeat(MAX_PENDING_LINE / 2)),
            );
            output.push(Stdout, &format!("{end}\n"));
        });
        assert!(!log.contains(end), "{}", &log[log.len() - 200..]);
    }

    #[tokio::test]
    async fn redacts_all_of_a_long_key_with_crlf_line_ends() {
        let line = "MIIEvQIBADANBgkq".repeat(4);
        let log = kept(|output| {
            output.push(Stdout, "-----BEGIN PRIVATE KEY-----\r\n");
            output.push(Stdout, &format!("{line}\r\n").repeat(200));
        });
        assert!(!log.contains("MIIEvQIB"), "{log}");
    }
}
