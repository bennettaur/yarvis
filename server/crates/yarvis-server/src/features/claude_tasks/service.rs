//! Hands a self-contained piece of work (build a small website, write a
//! brief, draft a document) to a headless Claude Code run, without
//! provisioning a workspace. The run starts in a fresh, empty output folder
//! and leaves its files there; the user gets an attention item when it ends.
//!
//! It goes through `start_claude_run`, so it has the same lockdown as the
//! review runs: no settings files, no MCP servers, no network, and a spend
//! ceiling. On top of that it can only read and write inside its own folder.
//! The task text is the chat model's own words, which may have been composed
//! after reading a ticket or a web page, so the run gets nothing it could
//! publish with and nothing of the user's it could gather up and hand back.
//! Ported from `sidecar/src/claudeTasks/service.ts`.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use chrono::SecondsFormat;
use regex::Regex;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_agent_cli::AgentRunFinalStatus;
use yarvis_agent_cli::args::task_run_policy;
use yarvis_llm::error::redact_secrets;

use crate::AppState;
use crate::features::agent_runs::service::{
    AgentRunOutcome, ClaudeRunOptions, OutputSpec, RunDeps, get_agent_run_summary, spotlight,
    start_claude_run,
};
use crate::features::attention::nav_target::AttentionNavTarget;
use crate::features::attention::service::{
    AttentionCategory, AttentionKind, AttentionSource, NewAttention, create_attention,
};

pub const CLAUDE_TASK_RUN_KIND: &str = "claude-task";

pub const MAX_TITLE_CHARS: usize = 80;
pub const MAX_TASK_CHARS: usize = 20_000;
pub const MAX_MATERIAL_CHARS: usize = 100_000;

/// A task is a one-off piece of work, not a project: these cap a run that
/// loses its way.
const MAX_BUDGET_USD: f64 = 5.0;
const MAX_TURNS: u32 = 150;
pub const MAX_RUN_MINUTES: u64 = 30;

/// Each run can spend up to the budget above, so a looping turn can't start
/// them without bound.
pub const MAX_RUNNING_TASKS: i64 = 3;

/// Longest bell body; the full summary is one tool call away.
const MAX_BODY_CHARS: usize = 300;

/// What `get_claude_code_task` hands back, so one verbose run can't fill the
/// chat's context.
const MAX_SUMMARY_CHARS: usize = 4_000;
const MAX_LISTED_FILES: usize = 20;
const MAX_DESCRIPTION_CHARS: usize = 300;

const SYSTEM_PROMPT: &str = "The working directory starts empty: put everything you make there. \
You can only read and write inside it, you have no shell and no network access, \
so build with plain files: prefer a single HTML file with inline CSS and JavaScript \
for anything that should open in a browser, and Markdown for a document. \
Nobody can answer a question while you work: make reasonable choices and say what you assumed. \
When you are done, answer with a short summary of what you made and list every file the user \
should look at, by its path relative to the working directory.";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ClaudeTaskAnswer {
    /// What you made and anything you assumed, in a few sentences
    pub summary: String,
    /// The files the user should look at, most important first
    pub files: Vec<ClaudeTaskFile>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ClaudeTaskFile {
    /// Relative to the working directory
    pub path: String,
    pub description: String,
}

/// Kept on the run's row.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct ClaudeTaskMeta {
    pub title: String,
    /// The chat that started it, so the bell item can open it. `None` off a
    /// chat turn.
    pub chat_session_id: Option<String>,
    /// Started by a heads-down pass, whose chat is hidden: the bell opens the
    /// Heads down page.
    pub heads_down: bool,
}

pub struct StartClaudeTaskInput {
    pub title: String,
    pub task: String,
    /// Text someone else wrote that the task works from: fenced, so the run
    /// reads it as data.
    pub material: Option<String>,
    pub chat_session_id: Option<String>,
    pub heads_down: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartedClaudeTask {
    pub run_id: Uuid,
    pub output_dir: String,
}

/// Where task folders go: beside the workspaces, so they are somewhere the
/// user already looks.
pub fn claude_tasks_root(state: &AppState) -> PathBuf {
    state.workspaces.root().join(".claude-tasks")
}

/// Starts a task and returns once its run is registered. The run carries on
/// in the background; the attention item is raised when it ends.
pub async fn start_claude_task(
    state: &AppState,
    input: StartClaudeTaskInput,
    deps: RunDeps,
) -> Result<StartedClaudeTask, String> {
    let pool = state.db.pool().map_err(|e| e.to_string())?.clone();
    // Counted before starting rather than locked: two turns racing past the
    // check start one run too many, which the per-run budget still bounds.
    let running: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM agent_runs WHERE kind = $1 AND status = 'running'",
    )
    .bind(CLAUDE_TASK_RUN_KIND)
    .fetch_one(&pool)
    .await
    .map_err(|e| e.to_string())?;
    if running >= MAX_RUNNING_TASKS {
        return Err(format!(
            "{running} Claude Code tasks are already running; wait for one to finish"
        ));
    }

    let output_dir = claude_tasks_root(state).join(Uuid::new_v4().to_string());
    std::fs::create_dir_all(&output_dir).map_err(|e| e.to_string())?;
    let output_text = output_dir.to_string_lossy().into_owned();
    let meta = ClaudeTaskMeta {
        title: input.title,
        chat_session_id: input.chat_session_id,
        heads_down: input.heads_down,
    };
    let prompt = match input.material.as_deref() {
        Some(material) if !material.is_empty() => {
            format!("{}\n\n{}", input.task, spotlight("material", material))
        }
        _ => input.task,
    };
    let mut policy = task_run_policy(&output_text);
    policy.append_system_prompt = Some(SYSTEM_PROMPT.to_string());
    policy.max_budget_usd = Some(MAX_BUDGET_USD);
    policy.max_turns = Some(MAX_TURNS);
    let folder = output_dir.clone();
    let options = ClaudeRunOptions {
        kind: CLAUDE_TASK_RUN_KIND.to_string(),
        target_key: output_text.clone(),
        cwd: output_text.clone(),
        prompt,
        policy,
        output: Some(OutputSpec::of::<ClaudeTaskAnswer>()),
        finish_output: Some(Box::new(move |answer, _| {
            let mut answer: ClaudeTaskAnswer =
                serde_json::from_value(answer).map_err(|e| e.to_string())?;
            answer.files = files_in_folder(&folder, answer.files)?;
            serde_json::to_value(answer).map_err(|e| e.to_string())
        })),
        plugins: Vec::new(),
        timeout: Duration::from_secs(MAX_RUN_MINUTES * 60),
        meta: serde_json::to_value(&meta).map_err(|e| e.to_string())?,
    };
    let handle = match start_claude_run(state, options, deps).await {
        Ok(handle) => handle,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&output_dir);
            return Err(e);
        }
    };
    let run_id = handle.id;
    let dir = output_text.clone();
    tokio::spawn(async move {
        let reported = match handle.done.await {
            Ok(outcome) => notify_finished(&pool, run_id, &dir, &meta, &outcome)
                .await
                .map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        };
        if let Err(e) = reported {
            tracing::error!("[claude-tasks] could not report the end of {run_id}: {e}");
        }
    });
    Ok(StartedClaudeTask {
        run_id,
        output_dir: output_text,
    })
}

/// Keeps only the listed files that exist inside the folder. The list is the
/// model's claim, and its paths are shown to the user and opened from the
/// chat, so one naming a file outside the folder or one it never wrote is
/// dropped.
pub fn files_in_folder(
    output_dir: &Path,
    files: Vec<ClaudeTaskFile>,
) -> Result<Vec<ClaudeTaskFile>, String> {
    let root = std::fs::canonicalize(output_dir).map_err(|e| e.to_string())?;
    Ok(files
        .into_iter()
        .filter(|file| {
            let path = Path::new(&file.path);
            if path.is_absolute() {
                return false;
            }
            let target = root.join(path);
            if !std::fs::metadata(&target).is_ok_and(|m| m.is_file()) {
                return false;
            }
            // Component-wise, so `..notes.md` stays and `../x` leaves.
            std::fs::canonicalize(&target).is_ok_and(|real| real != root && real.starts_with(&root))
        })
        .collect())
}

fn truncate(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text.to_string(),
    }
}

/// The bell body. It is model text and is shown in the bell and as an OS
/// notification, so it is kept to one redacted line. The title is ours, so
/// injected text can't pose as an app alert.
fn notification_body(text: Option<&str>) -> Option<String> {
    let one_line = text
        .unwrap_or_default()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let one_line = redact_secrets(&one_line);
    (!one_line.is_empty()).then(|| truncate(&one_line, MAX_BODY_CHARS))
}

/// A build from before restricted mode refuses its flags ("error: unknown
/// option '--restricted'" on 2.1.x) and exits before answering; the user
/// needs to know to update. Only that exit is checked, since its stderr is
/// the CLI's own, while other errors can carry text the model wrote. Loose on
/// wording, so a rephrased CLI message still matches.
const EXITED_EARLY: &str = "Claude Code exited with code ";

static TOO_OLD_BUILD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(unknown|unrecognized) option\W+--(restricted|permission-prompts)([^\w-]|$)")
        .expect("valid regex")
});

fn explain_error(error: &str) -> String {
    if error.starts_with(EXITED_EARLY) && TOO_OLD_BUILD.is_match(error) {
        "This Claude Code build is too old for tasks, which need its restricted mode. Update Claude Code and try again.".to_string()
    } else {
        error.to_string()
    }
}

fn nav_target_for(meta: &ClaudeTaskMeta) -> AttentionNavTarget {
    if meta.heads_down {
        return AttentionNavTarget::HeadsDown;
    }
    AttentionNavTarget::Chat {
        session_id: meta.chat_session_id.clone(),
    }
}

async fn notify_finished(
    pool: &PgPool,
    run_id: Uuid,
    output_dir: &str,
    meta: &ClaudeTaskMeta,
    outcome: &AgentRunOutcome,
) -> sqlx::Result<()> {
    if outcome.status == AgentRunFinalStatus::Cancelled {
        return Ok(());
    }
    let succeeded = outcome.status == AgentRunFinalStatus::Succeeded;
    let (kind, title, body) = if succeeded {
        let summary = outcome
            .output
            .as_ref()
            .and_then(|o| o.get("summary"))
            .and_then(Value::as_str);
        (
            AttentionKind::Info,
            format!("Claude Code finished: {}", meta.title),
            notification_body(summary),
        )
    } else {
        let error = outcome.error.as_deref().map(explain_error);
        (
            AttentionKind::Error,
            format!("Claude Code task failed: {}", meta.title),
            notification_body(error.as_deref()),
        )
    };
    create_attention(
        pool,
        NewAttention {
            session_key: Some(format!("claude-task:{run_id}")),
            body,
            nav_target: Some(nav_target_for(meta).to_value()),
            payload: Some(json!({ "runId": run_id, "outputDir": output_dir })),
            ..NewAttention::new(
                AttentionSource::ChatAgent,
                kind,
                AttentionCategory::Build,
                title,
            )
        },
    )
    .await?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeTaskStatus {
    pub run_id: Uuid,
    pub title: String,
    pub output_dir: String,
    pub status: String,
    pub summary: Option<String>,
    pub files: Vec<ClaudeTaskFile>,
    pub error: Option<String>,
    pub cost_usd: Option<f64>,
    pub started_at: String,
    pub finished_at: Option<String>,
}

/// A task's state, or `None` when the id names no task (or a run of another
/// kind). Text the run wrote is cut down to what a chat turn should carry.
pub async fn get_claude_task(
    pool: &PgPool,
    run_id: Uuid,
) -> sqlx::Result<Option<ClaudeTaskStatus>> {
    let Some(row) = get_agent_run_summary(pool, run_id).await? else {
        return Ok(None);
    };
    if row.kind != CLAUDE_TASK_RUN_KIND {
        return Ok(None);
    }
    let meta: ClaudeTaskMeta = serde_json::from_value(row.meta).unwrap_or_default();
    let answer = row
        .result
        .and_then(|r| serde_json::from_value::<ClaudeTaskAnswer>(r).ok());
    let iso = |at: chrono::DateTime<chrono::Utc>| at.to_rfc3339_opts(SecondsFormat::Millis, true);
    Ok(Some(ClaudeTaskStatus {
        run_id: row.id,
        title: meta.title,
        output_dir: row.target_key,
        status: row.status,
        summary: answer
            .as_ref()
            .map(|a| truncate(&a.summary, MAX_SUMMARY_CHARS)),
        files: answer
            .map(|a| {
                a.files
                    .into_iter()
                    .take(MAX_LISTED_FILES)
                    .map(|file| ClaudeTaskFile {
                        path: file.path,
                        description: truncate(&file.description, MAX_DESCRIPTION_CHARS),
                    })
                    .collect()
            })
            .unwrap_or_default(),
        error: row
            .error
            .map(|e| truncate(&explain_error(&e), MAX_SUMMARY_CHARS)),
        cost_usd: row.cost_usd,
        started_at: iso(row.started_at),
        finished_at: row.finished_at.map(iso),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_a_too_old_build_only_from_an_early_exit() {
        let early =
            "Claude Code exited with code 1 before finishing: error: unknown option '--restricted'";
        assert!(explain_error(early).contains("too old"));
        let reworded = "Claude Code exited with code 1 before finishing: Error: Unrecognized option: --permission-prompts";
        assert!(explain_error(reworded).contains("too old"));
        assert_eq!(
            explain_error("unknown option '--restricted'"),
            "unknown option '--restricted'"
        );
        // A longer flag that starts the same is a different flag.
        let other =
            "Claude Code exited with code 1 before finishing: unknown option '--restricted-mode'";
        assert!(!explain_error(other).contains("too old"));
    }

    #[test]
    fn keeps_the_bell_body_to_one_short_redacted_line() {
        assert_eq!(notification_body(Some("  \n ")), None);
        let body = notification_body(Some(&format!("Done.\n{}", "x".repeat(400)))).unwrap();
        assert!(!body.contains('\n'));
        assert_eq!(body.chars().count(), 301);
        assert!(body.ends_with('…'));
    }
}
