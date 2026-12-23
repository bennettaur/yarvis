//! The agent backends a scheduled job can run on.
//!
//! Two: the in-app assistant (a specialist, or the default agent) and a
//! headless Claude Code process. They share one interface because the job
//! machinery (schedule, lease, run history) is the same either way; only
//! where the prompt goes and what comes back differ.
//!
//! Claude Code runs headless (`claude -p`) rather than in a PTY: a scheduled
//! run has nobody watching it, and its whole product is the text it answers
//! with, which a PTY session has no way to hand back.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use yarvis_agent_cli::claude_cli::{claude_program, validate_working_dir};
use yarvis_agent_cli::process::{StreamingLaunch, launch_streaming};

use super::agent_jobs::AgentJobTarget;
use crate::AppState;
use crate::features::agent_tools::registry::always_on_builtin_tool_names;
use crate::features::agents::catalog::{SpecialistDefinition, SpecialistKind, SpecialistSource};
use crate::features::agents::find_specialist;
use crate::features::agents::run::{RunSpecialist, run_specialist_definition};

pub struct AgentJobRunInput {
    pub state: AppState,
    pub target: AgentJobTarget,
    /// The job's configured instructions.
    pub prompt: String,
    /// Cancelled when the run's time is up.
    pub cancel: CancellationToken,
    /// How long the run may take; a runner with its own clock uses it too.
    pub timeout: Duration,
}

/// What the agent answered, or why the run failed. The caller redacts and
/// truncates either before storing it.
pub type AgentJobRunner =
    Arc<dyn Fn(AgentJobRunInput) -> BoxFuture<'static, Result<String, String>> + Send + Sync>;

#[derive(Clone)]
pub struct RunnerSet {
    pub yarvis: AgentJobRunner,
    pub claude_code: AgentJobRunner,
}

impl RunnerSet {
    pub fn for_target(&self, target: &AgentJobTarget) -> &AgentJobRunner {
        match target {
            AgentJobTarget::Yarvis { .. } => &self.yarvis,
            AgentJobTarget::ClaudeCode { .. } => &self.claude_code,
        }
    }
}

/// The runners a scheduler uses unless a test injects its own.
pub fn default_runners() -> RunnerSet {
    RunnerSet {
        yarvis: Arc::new(|input| Box::pin(run_yarvis_job(input))),
        claude_code: claude_code_runner(spawn_claude()),
    }
}

/// Steps the default agent gets; a written specialist sets its own.
const DEFAULT_AGENT_MAX_STEPS: u64 = 24;

/// The definition used when a job names no specialist: the assistant's
/// ordinary tool surface, so the job's prompt is the whole instruction.
///
/// The tools are the families a chat turn carries by default. Every
/// built-in would hand an unattended run a wider surface than any written
/// specialist asks for, and that many schemas measurably degrade which tool
/// the model picks. The specialist runner still drops delegation and
/// anything needing an explicit grant.
fn default_agent_definition(state: &AppState) -> SpecialistDefinition {
    SpecialistDefinition {
        name: "default agent".into(),
        description: "The assistant's default agent, running a scheduled job's prompt.".into(),
        kind: SpecialistKind::Task,
        prompt: "You are Yarvis's default agent, running a scheduled job on the user's behalf. Carry out the instructions below and report what you did and what you found.".into(),
        choices: Vec::new(),
        tools: always_on_builtin_tool_names(state),
        unattended: Vec::new(),
        provider: None,
        model: None,
        complexity_tier: None,
        effort: None,
        max_steps: DEFAULT_AGENT_MAX_STEPS,
        max_minutes: super::agent_jobs::RUN_TIMEOUT.as_secs() / 60,
        enabled: true,
        source: SpecialistSource::Builtin,
        path: String::new(),
        extends: None,
        added_tools: Vec::new(),
    }
}

async fn run_yarvis_job(input: AgentJobRunInput) -> Result<String, String> {
    let AgentJobTarget::Yarvis { specialist } = &input.target else {
        return Err("not a yarvis job".into());
    };
    let definition = match specialist {
        Some(name) => {
            let found = find_specialist(&input.state, name)
                .await
                .ok_or_else(|| format!("no specialist named \"{name}\""))?;
            if !found.enabled {
                return Err(format!("specialist \"{}\" is disabled", found.name));
            }
            found
        }
        None => default_agent_definition(&input.state),
    };
    let mut request = RunSpecialist::new(definition.name.clone(), input.prompt);
    request.cancel = Some(input.cancel);
    request.time_limit = Some(input.timeout);
    let run = run_specialist_definition(&input.state, &definition, request).await?;
    Ok(match run.research.and_then(|r| r.saved) {
        Some(saved) => format!("Saved as [{}]({})\n\n{}", saved.title, saved.link, run.text),
        None => run.text,
    })
}

/// Ceiling on how much of a headless run's output is kept in memory.
const MAX_CAPTURED_CHARS: usize = 200_000;

/// How much of a failed run's output travels in its error.
const MAX_ERROR_CHARS: usize = 2_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnedRun {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

pub struct ClaudeLaunch {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub cancel: CancellationToken,
    pub timeout: Duration,
}

/// Starts the process, so the runner is testable without Claude Code.
pub type ClaudeLauncher =
    Arc<dyn Fn(ClaudeLaunch) -> BoxFuture<'static, std::io::Result<SpawnedRun>> + Send + Sync>;

/// Runs the binary in its own process group with the built environment,
/// capturing stdout up to [`MAX_CAPTURED_CHARS`]. No shell: the prompt and
/// directory are user-supplied, and as argv nothing in them is ever read as
/// a command.
fn spawn_claude() -> ClaudeLauncher {
    Arc::new(|launch: ClaudeLaunch| {
        Box::pin(async move {
            let mut stdout = String::new();
            let mut captured = 0;
            let exit = launch_streaming(
                StreamingLaunch {
                    program: launch.program,
                    args: launch.args,
                    stdin: String::new(),
                    cwd: launch.cwd,
                    env: Vec::new(),
                    cancel: launch.cancel,
                    timeout: launch.timeout,
                },
                |_| {},
                |line| {
                    if captured >= MAX_CAPTURED_CHARS {
                        return;
                    }
                    if !stdout.is_empty() {
                        stdout.push('\n');
                    }
                    let room = MAX_CAPTURED_CHARS - captured;
                    let kept: String = line.chars().take(room).collect();
                    captured += kept.chars().count() + 1;
                    stdout.push_str(&kept);
                },
            )
            .await?;
            let stderr = if exit.timed_out || exit.aborted {
                format!(
                    "the run was stopped: it took longer than allowed\n{}",
                    exit.stderr
                )
            } else {
                exit.stderr
            };
            Ok(SpawnedRun {
                code: exit.code,
                stdout,
                stderr,
            })
        })
    })
}

/// What `--output-format json` reports about a finished headless run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeResult {
    pub text: String,
    pub is_error: bool,
    pub session_id: Option<String>,
}

/// Pulls the answer out of `--output-format json`.
///
/// Claude Code answers with an object holding `result`, `is_error` and the
/// session id. Anything else (a version that changed the shape, a wrapper
/// that printed something first) falls back to the raw text, so a run whose
/// output can't be parsed is still readable in the history.
pub fn parse_claude_output(stdout: &str) -> ClaudeResult {
    let trimmed = stdout.trim();
    if let Ok(Value::Object(body)) = serde_json::from_str::<Value>(trimmed)
        && let Some(Value::String(text)) = body.get("result")
    {
        return ClaudeResult {
            text: text.clone(),
            is_error: body.get("is_error") == Some(&Value::Bool(true)),
            session_id: body
                .get("session_id")
                .and_then(Value::as_str)
                .map(str::to_string),
        };
    }
    ClaudeResult {
        text: trimmed.to_string(),
        is_error: false,
        session_id: None,
    }
}

/// The program configured for Claude Code runs: the program part of the
/// `agentCommand` setting, else `claude`.
async fn configured_claude_program(state: &AppState) -> String {
    let configured = state
        .settings
        .read_section_async::<String>("agentCommand")
        .await
        .ok()
        .flatten();
    claude_program(configured.as_deref())
}

pub fn claude_code_runner(launch: ClaudeLauncher) -> AgentJobRunner {
    Arc::new(move |input: AgentJobRunInput| {
        let launch = launch.clone();
        Box::pin(async move {
            let AgentJobTarget::ClaudeCode {
                cwd,
                model,
                permission_mode,
            } = &input.target
            else {
                return Err("not a claude-code job".into());
            };
            let cwd = validate_working_dir(cwd)?;
            let program = configured_claude_program(&input.state).await;
            // The two rules the specialist runner holds for an in-app run hold
            // here too, and Claude Code has to be told. Without
            // `--strict-mcp-config` it loads the user's MCP servers plus any
            // `.mcp.json` in the directory the job names. The delegation tool
            // is delegation by another name: `Agent` since Claude Code renamed
            // it from `Task`, both denied so neither version keeps it.
            let mut args: Vec<String> = [
                "-p",
                &input.prompt,
                "--output-format",
                "json",
                "--strict-mcp-config",
                "--disallowed-tools",
                "Task",
                "Agent",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect();
            if let Some(model) = model {
                args.extend(["--model".into(), model.clone()]);
            }
            if let Some(mode) = permission_mode {
                args.extend(["--permission-mode".into(), mode.clone()]);
            }
            let run = launch(ClaudeLaunch {
                program,
                args,
                cwd,
                cancel: input.cancel,
                timeout: input.timeout,
            })
            .await
            .map_err(|e| format!("couldn't start claude: {e}"))?;
            let result = parse_claude_output(&run.stdout);
            // `is_error` is how a run that reached the model and then failed
            // reports itself; the exit code covers the rest (a bad flag, no
            // auth, a crash).
            if run.code != Some(0) || result.is_error {
                let detail = [result.text.trim(), run.stderr.trim()]
                    .into_iter()
                    .find(|s| !s.is_empty())
                    .unwrap_or("no output");
                let detail: String = detail.chars().take(MAX_ERROR_CHARS).collect();
                let code = run.code.map_or("null".to_string(), |c| c.to_string());
                return Err(format!("claude exited with code {code}: {detail}"));
            }
            Ok(result.text)
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // reading the headless output

    #[test]
    fn takes_the_result_field() {
        assert_eq!(
            parse_claude_output(r#"{"result":"done","is_error":false,"session_id":"abc"}"#),
            ClaudeResult {
                text: "done".into(),
                is_error: false,
                session_id: Some("abc".into()),
            }
        );
    }

    #[test]
    fn keeps_the_raw_text_when_the_output_isnt_the_shape_we_know() {
        assert_eq!(parse_claude_output("plain answer").text, "plain answer");
    }

    #[test]
    fn reports_a_run_that_failed_after_reaching_the_model() {
        assert!(parse_claude_output(r#"{"result":"no","is_error":true}"#).is_error);
    }
}
