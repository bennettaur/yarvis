//! Headless Claude Code runs a feature starts and the UI follows live: a
//! verification report, a mutation-testing pass.
//!
//! The feature's own route starts the run and gets its id back at once; the
//! run carries on in the background whether or not anyone is watching,
//! streaming through the registry in [`super::State`] and ending in an
//! `agent_runs` row. How the process is launched and locked down
//! (`--setting-sources ""`, the locked-down settings, the permission mode, the
//! guardrail, the built environment) is `yarvis_agent_cli`'s; this module
//! checks the options, records the run, and turns its output into an outcome.

use std::any::Any;
use std::collections::{BTreeSet, HashMap};
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use yarvis_agent_cli::args::{
    RUN_GUARDRAIL, RunPolicy, SECRET_HOME_PATHS, build_claude_args, check_policy, home_dir,
};
use yarvis_agent_cli::claude_cli::{claude_program, on_path, validate_working_dir};
use yarvis_agent_cli::opencode::{
    OpenCodeEventParser, make_open_code_dirs, open_code_actions, open_code_command,
    open_code_config, open_code_env, open_code_instructions, remove_open_code_dirs,
    write_open_code_config,
};
use yarvis_agent_cli::pi::{
    PiCommand, PiEventParser, make_pi_dirs, pi_command, pi_env, pi_instructions, pi_launch,
    pi_tools, remove_pi_dirs, write_pi_system_prompt,
};
use yarvis_agent_cli::plugins::{PluginCopy, PluginName, plugin_agent_prompt, write_plugin_copy};
use yarvis_agent_cli::process::{
    StreamingExit, StreamingLaunch, kill_leftover_group, launch_streaming, process_start_time,
};
use yarvis_agent_cli::sandboxed_cli::{SANDBOX_EXEC, SandboxOptions, sandbox_profile};
use yarvis_agent_cli::stream_json::{
    ClaudeStreamResult, FileRead, FileSearch, ProcessParser, StreamJsonParser,
};
use yarvis_agent_cli::{AgentRunEvent, AgentRunFinalStatus, SubagentPhase};
use yarvis_llm::error::redact_secrets;

use super::opencode_catalog::{copy_catalog, open_code_catalog};
use crate::AppState;
use crate::features::fencing::{fence, new_nonce, untrusted_warning};
use crate::features::lib::run_registry::RunRegistry;

/// Longest error message kept.
const MAX_ERROR_CHARS: usize = 2_000;

/// Tries per fan-out part: the first, and one more after a failure.
const PART_ATTEMPTS: usize = 2;

/// Extra passes a [`FollowUp`] can ask of one part, however much is left after them.
const FOLLOW_UP_PASSES: usize = 2;

/// How long a finished run keeps its text events.
const EVENT_TEXT_RETENTION_DAYS: i64 = 30;

/// What a run did on its way to an answer, for [`FinishOutput`].
#[derive(Debug, Clone, Default)]
pub struct RunActivity {
    /// Every Read call, the run's subagents' included.
    pub reads: Vec<FileRead>,
    /// The Read calls of a fan-out run's processes whose answers were kept. What
    /// a process read before it failed says nothing about the answers in hand.
    pub answered_reads: Vec<FileRead>,
    /// What else its processes looked at, those that failed included.
    pub searches: BTreeSet<FileSearch>,
    /// Each delegation's subagent type, by the delegation id a read carries.
    pub subagents: HashMap<String, String>,
}

/// Turns the parsed answer into what the run keeps, given what the run did on
/// the way: a check the answer alone can't support, such as which files the
/// run actually read. It runs once, before the result is stored or sent, and
/// an error fails the run.
pub type FinishOutput = Box<dyn FnOnce(Value, &RunActivity) -> Result<Value, String> + Send>;

/// Puts a fan-out run's answers, in parts order, together into the run's. A
/// part's [`FollowUp`] answers come right after its own. The second argument
/// is true where that part failed twice and gave its fallback.
pub type Combine = Box<dyn FnOnce(Vec<Value>, Vec<bool>) -> Result<Value, String> + Send>;

/// One more part, run once every other part has answered, given what [`Combine`]
/// would be. Its answer comes last in `combine`'s list, no [`FollowUp`] is asked
/// about it, and an error fails the run.
pub type LastPart = Box<dyn FnOnce(&[Value], &[bool]) -> Result<RunPart, String> + Send>;

/// Work the server does on a succeeded fan-out run's answer before the run
/// ends, such as running commands the answer named. The run stays `running`
/// until it settles, so a viewer, a cancel and the startup sweep all see it as
/// part of the run. An error fails the run.
pub type AfterAnswer =
    Box<dyn FnOnce(Value, CancellationToken) -> BoxFuture<'static, Result<Value, String>> + Send>;

/// Asked after each of a part's answers, with the part's index, the extra
/// passes it has had and the Reads behind the answers it has given: what to run next when the
/// answer left work undone, or `None` when it's complete. The next pass runs
/// on the same lane, and its answer reaches `combine` beside the part's own.
pub type FollowUp = Arc<dyn Fn(usize, usize, &[FileRead]) -> Option<RunPart> + Send + Sync>;

type Ask = Arc<dyn Fn(&Value) -> Option<String> + Send + Sync>;
type Settle = Arc<dyn Fn(Value, Value) -> Value + Send + Sync>;

/// Sends an answer that fits its shape back to its agent, once, when the
/// caller finds something in it that doesn't hold up. It shares the part's one
/// retry, so an answer that took a second try to fit isn't sent back again.
#[derive(Clone)]
pub struct Recheck {
    /// What to add to the task for the second try, or `None` when the answer holds up.
    pub ask: Ask,
    /// The answer to keep, given the first and the second.
    pub settle: Settle,
}

type Validate = Arc<dyn Fn(Value) -> Result<Value, String> + Send + Sync>;

/// An answer's shape: the JSON schema Claude Code is handed as
/// `--json-schema`, and the check the answer must pass.
#[derive(Clone)]
pub struct OutputSpec {
    json_schema: String,
    validate: Validate,
}

impl std::fmt::Debug for OutputSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("OutputSpec")
            .field(&self.json_schema)
            .finish()
    }
}

impl OutputSpec {
    /// The schema and check for `T`: the answer has to deserialize into it,
    /// and what is kept is `T` serialized again, so fields `T` doesn't know
    /// are dropped.
    pub fn of<T: JsonSchema + DeserializeOwned + Serialize>() -> Self {
        Self::parsed_as::<T>(yarvis_llm::schema::input_schema::<T>())
    }

    /// [`of`](Self::of) with a schema that asks for more than `T` needs.
    pub fn parsed_as<T: DeserializeOwned + Serialize>(json_schema: Value) -> Self {
        Self::new(json_schema, |value| {
            let parsed: T = serde_json::from_value(value).map_err(|e| e.to_string())?;
            serde_json::to_value(parsed).map_err(|e| e.to_string())
        })
    }

    /// A schema built at run time, for an answer whose bounds depend on the
    /// run (the verification report's word and list caps). `validate` is the
    /// whole check: the schema is only what the model is shown.
    pub fn new(
        mut json_schema: Value,
        validate: impl Fn(Value) -> Result<Value, String> + Send + Sync + 'static,
    ) -> Self {
        if let Some(root) = json_schema.as_object_mut() {
            root.remove("$schema");
        }
        Self {
            json_schema: json_schema.to_string(),
            validate: Arc::new(validate),
        }
    }

    /// As `--json-schema` takes it.
    pub fn json_schema(&self) -> &str {
        &self.json_schema
    }

    fn parse(&self, value: Value) -> Result<Value, String> {
        (self.validate)(value)
    }
}

/// A single-process run.
pub struct ClaudeRunOptions {
    /// What the run is for, e.g. "verification-report".
    pub kind: String,
    /// What it runs against, e.g. `<refKey>@<headSha>` for a PR at one commit.
    pub target_key: String,
    /// Absolute path of an existing directory to run in.
    pub cwd: String,
    pub prompt: String,
    pub policy: RunPolicy,
    /// The answer's shape. Sent as `--json-schema`, and the run fails unless
    /// its structured output fits.
    pub output: Option<OutputSpec>,
    pub finish_output: Option<FinishOutput>,
    /// Shipped plugins to load (`--plugin-dir`), written out fresh for the run.
    pub plugins: Vec<PluginName>,
    pub timeout: Duration,
    /// Feature-specific context kept on the row.
    pub meta: Value,
}

/// One process of a fan-out run: the plugin agent it runs as, if any, and its task.
#[derive(Debug, Clone)]
pub struct RunPart {
    /// What sets it apart from the run's other parts, shown on its lane (e.g. "group 2").
    pub description: String,
    /// The plugin agent the process's main thread runs as, e.g. `yarvis-review:risk-reviewer`.
    /// `None` runs plain Claude Code on the prompt; OpenCode and Pi need one.
    pub agent: Option<String>,
    pub prompt: String,
    /// The part's answer when it fails twice, in the shape `part_schema`
    /// takes. Used only while another part answered.
    pub fallback: Option<Value>,
    /// Set for a part that doesn't share the run's folders and answer shape.
    pub own: Option<PartOwn>,
}

/// Where a part runs, and its answer's shape, when they aren't the run's. Its
/// file tools are held to these folders.
#[derive(Debug, Clone)]
pub struct PartOwn {
    /// Absolute path of an existing directory.
    pub cwd: String,
    pub add_dirs: Vec<String>,
    pub answer: OutputSpec,
}

impl RunPart {
    /// What its lane is called.
    fn name(&self) -> &str {
        self.agent.as_deref().unwrap_or(&self.description)
    }

    /// The agent a sandboxed backend takes its prompt from.
    fn sandboxed_agent(&self) -> Result<&str, String> {
        self.agent
            .as_deref()
            .ok_or_else(|| "a part on OpenCode or Pi needs an agent".to_string())
    }

    /// Its answer's shape: its own, or else the run's.
    fn answer<'a>(&'a self, part_schema: &'a OutputSpec) -> &'a OutputSpec {
        self.own.as_ref().map_or(part_schema, |own| &own.answer)
    }
}

/// The CLIs a fan-out run's parts can run on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FanOutBackend {
    #[default]
    ClaudeCode,
    OpenCode,
    Pi,
}

/// A run made of several processes, one per part.
pub struct FanOutRunOptions {
    pub kind: String,
    pub target_key: String,
    pub cwd: String,
    /// Everything but the agent, which each part names if it runs as one.
    pub policy: RunPolicy,
    /// One process each, run at once as far as the slots allow. `timeout`
    /// bounds the whole run, waits for a slot included, and stops every part
    /// when it passes. `max_turns` and `max_budget_usd` apply to each process,
    /// a retry included.
    pub parts: Vec<RunPart>,
    /// Every part's answer: sent as `--json-schema`, and a part whose answer
    /// doesn't fit is started again once. What reaches `combine` is the answer
    /// as given, not the parsed one, so a schema that scores or cuts does so
    /// once, on the combined answer.
    pub part_schema: OutputSpec,
    pub recheck: Option<Recheck>,
    /// A pass it asks for that fails or runs out of time is dropped, and the
    /// answers the part already gave stand.
    pub follow_up: Option<FollowUp>,
    pub last_part: Option<LastPart>,
    pub combine: Combine,
    /// The combined answer's shape; the run fails unless it fits.
    pub output: OutputSpec,
    pub finish_output: Option<FinishOutput>,
    /// An OpenCode or Pi run needs `deps.program`, a `provider/model` model,
    /// and only Read, Grep and Glob in `allowed_tools`. It loads no plugin:
    /// each part's agent prompt is read from the shipped plugins.
    pub backend: FanOutBackend,
    pub after_answer: Option<AfterAnswer>,
    pub plugins: Vec<PluginName>,
    pub timeout: Duration,
    pub meta: Value,
}

/// What tests swap out.
#[derive(Clone, Default)]
pub struct RunDeps {
    /// The executable; defaults to the configured Claude Code build.
    pub program: Option<String>,
    /// Set over the run's built environment: a harness's variables, which can
    /// hold credentials, so they are never logged or stored.
    pub env: Vec<(String, String)>,
    /// The app instance recorded on the row; defaults to this process's.
    pub instance: Option<String>,
    /// What a fan-out run's processes wait on; defaults to the shared slots.
    pub slots: Option<Arc<Semaphore>>,
    /// OpenCode and Pi only: what applies a process's sandbox profile;
    /// defaults to macOS's `sandbox-exec`.
    pub sandbox_exec: Option<String>,
    /// OpenCode only: the model catalog a process reads. `None` loads the
    /// cached one; `Some(None)` runs without one.
    pub catalog: Option<Option<PathBuf>>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentRunOutcome {
    pub status: AgentRunFinalStatus,
    /// The validated structured output; `None` without a schema or on failure.
    pub output: Option<Value>,
    pub text: Option<String>,
    pub error: Option<String>,
    /// Claude Code's figure, or an estimate from token usage when it never gave one.
    pub cost_usd: Option<f64>,
    pub duration_ms: Option<i64>,
    pub session_id: Option<String>,
}

/// A started run. `done` finishes when the run ends and its row is written.
pub struct ClaudeRunHandle {
    pub id: Uuid,
    pub done: tokio::task::JoinHandle<AgentRunOutcome>,
}

/// Fences text from a pull request (its title, description, a comment, a
/// diff) for a caller interpolating it into a run's prompt: the nonce-tagged
/// block is preceded by the warning naming that nonce, so text that closes a
/// tag of its own can't end the block.
pub fn spotlight(label: &str, text: &str) -> String {
    let mut tag = String::new();
    for c in label.to_lowercase().chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            tag.push(c);
        } else if !tag.ends_with('-') {
            tag.push('-');
        }
    }
    let tag = tag.trim_matches('-');
    let tag = if tag.is_empty() { "data" } else { tag };
    let nonce = new_nonce();
    format!(
        "{}\n{}",
        untrusted_warning(&nonce, tag),
        fence(text, &nonce, tag)
    )
}

/// Redacts every string inside a structured output before it is validated,
/// stored or shown.
fn redact_deep(value: Value) -> Value {
    match value {
        Value::String(s) => Value::String(redact_secrets(&s)),
        Value::Array(items) => Value::Array(items.into_iter().map(redact_deep).collect()),
        Value::Object(map) => {
            Value::Object(map.into_iter().map(|(k, v)| (k, redact_deep(v))).collect())
        }
        other => other,
    }
}

/// Every failure goes through here, so each one is redacted and capped the
/// same way.
fn failure(error: &str, base: OutcomeBase) -> AgentRunOutcome {
    let redacted = redact_secrets(error);
    AgentRunOutcome {
        status: AgentRunFinalStatus::Failed,
        output: None,
        text: base.text,
        error: Some(redacted.chars().take(MAX_ERROR_CHARS).collect()),
        cost_usd: base.cost_usd,
        duration_ms: base.duration_ms,
        session_id: base.session_id,
    }
}

/// An outcome's fields other than how it ended.
#[derive(Debug, Clone, Default)]
struct OutcomeBase {
    text: Option<String>,
    cost_usd: Option<f64>,
    duration_ms: Option<i64>,
    session_id: Option<String>,
}

impl OutcomeBase {
    fn with(self, status: AgentRunFinalStatus, output: Option<Value>) -> AgentRunOutcome {
        AgentRunOutcome {
            status,
            output,
            text: self.text,
            error: None,
            cost_usd: self.cost_usd,
            duration_ms: self.duration_ms,
            session_id: self.session_id,
        }
    }
}

/// The program configured for Claude Code runs: the program part of the
/// `agentCommand` setting, else `claude`.
pub(crate) async fn configured_claude_program(state: &AppState) -> String {
    let configured = state
        .settings
        .read_section_async::<String>("agentCommand")
        .await
        .ok()
        .flatten();
    claude_program(configured.as_deref())
}

/// The checks every run gets before anything is written: a refused
/// permission mode, an unbounded `acceptEdits`, a budget that isn't positive,
/// a working directory that isn't there. Answers the checked directory.
fn check_run_options(cwd: &str, policy: &RunPolicy) -> Result<PathBuf, String> {
    check_policy(policy)?;
    let cwd = validate_working_dir(cwd)?;
    for dir in &policy.add_dirs {
        validate_working_dir(dir)?;
    }
    Ok(cwd)
}

/// Writes the run's plugins and its `running` row. The plugins are removed
/// when the returned copies drop, so a failure here leaves none behind.
async fn register_run(
    state: &AppState,
    kind: &str,
    target_key: &str,
    meta: &Value,
    plugins: &[PluginName],
    deps: &RunDeps,
) -> Result<(Uuid, Vec<PluginCopy>), String> {
    let pool = state.db.pool().map_err(|e| e.to_string())?;
    let copies = plugins
        .iter()
        .map(|name| write_plugin_copy(*name, None))
        .collect::<Result<Vec<_>, _>>()?;
    let instance = deps
        .instance
        .clone()
        .unwrap_or_else(|| state.instance.name.clone());
    // Set here rather than by the database's clock, so the startup sweep
    // compares it with this process's own boot time.
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO agent_runs (kind, target_key, status, instance, meta, started_at)
         VALUES ($1, $2, 'running', $3, $4, $5) RETURNING id",
    )
    .bind(kind)
    .bind(target_key)
    .bind(instance)
    .bind(meta)
    .bind(Utc::now())
    .fetch_one(pool)
    .await
    .map_err(|e| format!("could not record the agent run: {e}"))?;
    Ok((id, copies))
}

/// Records a run that answered without starting a process, as a finished one.
pub async fn record_finished_run(
    state: &AppState,
    kind: &str,
    target_key: &str,
    meta: &Value,
    result: &Value,
) -> Result<Uuid, String> {
    let pool = state.db.pool().map_err(|e| e.to_string())?;
    sqlx::query_scalar(
        "INSERT INTO agent_runs
             (kind, target_key, status, instance, meta, result, cost_usd, events, started_at, finished_at)
         VALUES ($1, $2, 'succeeded', $3, $4, $5, 0, '[]', $6, $6) RETURNING id",
    )
    .bind(kind)
    .bind(target_key)
    .bind(&state.instance.name)
    .bind(meta)
    .bind(result)
    .bind(Utc::now())
    .fetch_one(pool)
    .await
    .map_err(|e| format!("could not record the agent run: {e}"))
}

/// How a run's process ended, or that it never started.
enum RunEnding {
    NotStarted(String),
    Exited {
        exit: StreamingExit,
        result: Option<ClaudeStreamResult>,
    },
}

struct CliLaunch {
    /// The CLI's name, for messages.
    label: &'static str,
    program: String,
    args: Vec<String>,
    stdin: String,
    cwd: PathBuf,
    env: Vec<(String, String)>,
    cancel: CancellationToken,
    timeout: Duration,
}

/// One process, streamed through `parser` into `on_event`.
async fn run_cli_process(
    launch: CliLaunch,
    parser: &mut dyn ProcessParser,
    on_spawn: impl FnOnce(i32),
    on_event: &(dyn Fn(AgentRunEvent) + Send + Sync),
) -> RunEnding {
    let label = launch.label;
    let mut result = None;
    let exit = launch_streaming(
        StreamingLaunch {
            program: launch.program,
            args: launch.args,
            stdin: launch.stdin,
            cwd: launch.cwd,
            env: launch.env,
            cancel: launch.cancel,
            timeout: launch.timeout,
        },
        on_spawn,
        |line| {
            let parsed = parser.parse_line(&line);
            for event in parsed.events {
                on_event(event);
            }
            if parsed.result.is_some() {
                result = parsed.result;
            }
        },
    )
    .await;
    match exit {
        Ok(exit) => RunEnding::Exited { exit, result },
        Err(e) => RunEnding::NotStarted(format!("could not start {label}: {e}")),
    }
}

/// Records the run's process so a sweep after a crash can find what it left
/// running.
async fn record_pid(pool: PgPool, id: Uuid, pid: i32) {
    let recorded = async {
        let started = process_start_time(pid).await.map_err(|e| e.to_string())?;
        sqlx::query("UPDATE agent_runs SET pid = $2, pid_started_at = $3 WHERE id = $1")
            .bind(id)
            .bind(pid)
            .bind(started)
            .execute(&pool)
            .await
            .map_err(|e| e.to_string())
    };
    if let Err(e) = recorded.await {
        tracing::error!("[agent-runs] could not record the process of run {id}: {e}");
    }
}

/// The same for each process of a fan-out run, appended in one statement so
/// none is lost. Answers the pid once it is recorded.
async fn record_process(pool: PgPool, id: Uuid, pid: i32) -> Option<i32> {
    let recorded = async {
        let started = process_start_time(pid).await.map_err(|e| e.to_string())?;
        let entry = json!([{ "pid": pid, "startedAt": started }]);
        sqlx::query("UPDATE agent_runs SET processes = processes || $2::jsonb WHERE id = $1")
            .bind(id)
            .bind(entry)
            .execute(&pool)
            .await
            .map_err(|e| e.to_string())
    };
    match recorded.await {
        Ok(_) => Some(pid),
        Err(e) => {
            tracing::error!("[agent-runs] could not record a process of run {id}: {e}");
            None
        }
    }
}

/// Takes a process that has exited off its run's list, so the crash sweep
/// can't later kill whatever is given its pid.
async fn forget_process(pool: PgPool, id: Uuid, pid: i32) {
    let forgotten = sqlx::query(
        "UPDATE agent_runs SET processes = (
             SELECT coalesce(jsonb_agg(p), '[]'::jsonb)
             FROM jsonb_array_elements(processes) AS p
             WHERE (p->>'pid')::int <> $2
         ) WHERE id = $1",
    )
    .bind(id)
    .bind(pid)
    .execute(&pool)
    .await;
    if let Err(e) = forgotten {
        tracing::error!("[agent-runs] could not forget a process of run {id}: {e}");
    }
}

/// Sends the run's closing events and writes its row. The row is written
/// before `done` goes out and the run stops being live, so a viewer arriving
/// in between finds the finished row rather than a `running` one with no
/// stream behind it.
async fn finish_run(
    pool: Option<PgPool>,
    registry: &RunRegistry<AgentRunEvent>,
    id: Uuid,
    outcome: AgentRunOutcome,
) -> AgentRunOutcome {
    let key = id.to_string();
    match outcome.status {
        AgentRunFinalStatus::Succeeded => registry.emit(
            &key,
            AgentRunEvent::Result {
                output: outcome.output.clone().unwrap_or(Value::Null),
                text: outcome.text.clone().unwrap_or_default(),
                cost_usd: outcome.cost_usd,
                duration_ms: outcome.duration_ms,
                session_id: outcome.session_id.clone(),
            },
        ),
        AgentRunFinalStatus::Failed => {
            if let Some(error) = &outcome.error {
                registry.emit(
                    &key,
                    AgentRunEvent::Error {
                        message: error.clone(),
                    },
                );
            }
        }
        AgentRunFinalStatus::Cancelled => {}
    }
    let last = AgentRunEvent::Done {
        status: outcome.status,
    };
    let mut events = registry.history(&key);
    events.push(last.clone());
    let written = match &pool {
        Some(pool) => sqlx::query(
            "UPDATE agent_runs SET status = $2, result = $3, error = $4, cost_usd = $5,
                 session_id = $6, events = $7, finished_at = now()
             WHERE id = $1",
        )
        .bind(id)
        .bind(outcome.status.as_str())
        .bind(outcome.output.clone())
        .bind(outcome.error.clone())
        .bind(outcome.cost_usd)
        .bind(outcome.session_id.clone())
        .bind(serde_json::to_value(&events).unwrap_or(Value::Array(vec![])))
        .execute(pool)
        .await
        .map(|_| ())
        .map_err(|e| e.to_string()),
        None => Err("the database is unavailable".into()),
    };
    if let Err(e) = written {
        tracing::error!("[agent-runs] could not record the end of run {id}: {e}");
    }
    registry.emit(&key, last);
    registry.finish(&key);
    outcome
}

/// How a process ended, short of reading its answer: the result of one that
/// finished, or the outcome that ends it (cancelled, timed out, crashed, or
/// reporting an error).
enum Ended {
    Finished(ClaudeStreamResult, OutcomeBase),
    Outcome(AgentRunOutcome),
}

fn ending_outcome(
    timeout: Duration,
    ending: RunEnding,
    estimated_cost_usd: f64,
    label: &str,
) -> Ended {
    let estimate = (estimated_cost_usd > 0.0).then_some(estimated_cost_usd);
    let (exit, result) = match ending {
        RunEnding::NotStarted(message) => {
            return Ended::Outcome(failure(
                &message,
                OutcomeBase {
                    cost_usd: estimate,
                    ..Default::default()
                },
            ));
        }
        RunEnding::Exited { exit, result } => (exit, result),
    };
    let base = OutcomeBase {
        text: result.as_ref().map(|r| r.text.clone()),
        cost_usd: result.as_ref().and_then(|r| r.cost_usd).or(estimate),
        duration_ms: result.as_ref().and_then(|r| r.duration_ms),
        session_id: result.as_ref().and_then(|r| r.session_id.clone()),
    };
    if exit.aborted {
        return Ended::Outcome(base.with(AgentRunFinalStatus::Cancelled, None));
    }
    if exit.timed_out {
        return Ended::Outcome(failure(&timed_out(timeout), base));
    }
    let Some(result) = result else {
        if exit.skipped_lines > 0 {
            return Ended::Outcome(failure(
                &format!("a line of {label}'s output was too large to read"),
                base,
            ));
        }
        let stderr = exit.stderr.trim();
        let detail = if stderr.is_empty() {
            "no output"
        } else {
            stderr
        };
        let code = exit.code.map_or("null".to_string(), |c| c.to_string());
        return Ended::Outcome(failure(
            &format!("{label} exited with code {code} before finishing: {detail}"),
            base,
        ));
    };
    // `is_error` is how a run that reached the model and then failed reports
    // itself (an API error, the budget); `subtype` names a limit it stopped at
    // ("error_max_turns"), which is not a finished answer even when `is_error`
    // is false.
    if result.is_error || result.subtype.as_deref() != Some("success") {
        let why = if !result.text.is_empty() {
            result.text.clone()
        } else {
            result
                .subtype
                .clone()
                .unwrap_or_else(|| "the run reported an error".into())
        };
        return Ended::Outcome(failure(&why, base));
    }
    Ended::Finished(result, base)
}

fn timed_out(timeout: Duration) -> String {
    format!(
        "timed out after {}s",
        (timeout.as_millis() as f64 / 1000.0).round()
    )
}

/// Validates a finished run's answer and finishes it into what the run keeps.
fn answer_outcome(
    output: Option<&OutputSpec>,
    finish_output: Option<FinishOutput>,
    answer: Value,
    base: OutcomeBase,
    activity: &RunActivity,
) -> AgentRunOutcome {
    let Some(spec) = output else {
        return base.with(AgentRunFinalStatus::Succeeded, None);
    };
    let parsed = match spec.parse(answer) {
        Ok(parsed) => parsed,
        Err(e) => {
            return failure(
                &format!("the run's answer did not match the expected shape: {e}"),
                base,
            );
        }
    };
    let Some(finish) = finish_output else {
        return base.with(AgentRunFinalStatus::Succeeded, Some(parsed));
    };
    match finish(parsed, activity) {
        Ok(kept) => base.with(AgentRunFinalStatus::Succeeded, Some(kept)),
        Err(e) => failure(&format!("could not finish the run's answer: {e}"), base),
    }
}

/// Starts a run and returns as soon as it is registered. Errs, before any row
/// exists, for a refused permission mode, a budget that isn't positive, a
/// working directory that isn't there or a plugin that can't be written, so
/// the starting route can answer with the reason.
pub async fn start_claude_run(
    state: &AppState,
    options: ClaudeRunOptions,
    deps: RunDeps,
) -> Result<ClaudeRunHandle, String> {
    let registry = state.agent_runs.registry.clone();
    let cwd = check_run_options(&options.cwd, &options.policy)?;
    let program = match &deps.program {
        Some(program) => program.clone(),
        None => configured_claude_program(state).await,
    };
    let (id, plugins) = register_run(
        state,
        &options.kind,
        &options.target_key,
        &options.meta,
        &options.plugins,
        &deps,
    )
    .await?;
    let plugin_dirs: Vec<PathBuf> = plugins.iter().map(|p| p.dir.clone()).collect();
    let args = build_claude_args(
        &options.policy,
        &plugin_dirs,
        options.output.as_ref().map(OutputSpec::json_schema),
        &home_dir(),
    );
    let key = id.to_string();
    let cancel = registry
        .start(&key)
        .map_err(|e| format!("could not start the run: {e}"))?;
    let pool = state.db.pool().ok().cloned();
    tracing::info!(
        "[agent-runs] starting {} run {id} (prompt {} chars)",
        options.kind,
        options.prompt.chars().count()
    );

    let done = tokio::spawn(async move {
        // Removed when the run ends, whatever the outcome.
        let _plugins = plugins;
        let emit = {
            let registry = registry.clone();
            let key = key.clone();
            move |event: AgentRunEvent| registry.emit(&key, event)
        };
        emit(AgentRunEvent::status("Starting Claude Code"));
        let mut parser = StreamJsonParser::new(&cwd);
        let record = pool.clone();
        let ending = run_cli_process(
            CliLaunch {
                label: "Claude Code",
                program,
                args,
                stdin: options.prompt,
                cwd: cwd.clone(),
                env: deps.env,
                cancel,
                timeout: options.timeout,
            },
            &mut parser,
            |pid| {
                if let Some(pool) = record {
                    tokio::spawn(record_pid(pool, id, pid));
                }
            },
            &emit,
        )
        .await;
        let reads = parser.file_reads();
        let activity = RunActivity {
            answered_reads: reads.clone(),
            reads,
            searches: parser.searches(),
            subagents: parser.subagents(),
        };
        let outcome = match ending_outcome(
            options.timeout,
            ending,
            parser.estimated_cost_usd(),
            "Claude Code",
        ) {
            Ended::Outcome(outcome) => outcome,
            Ended::Finished(result, base) => match &options.output {
                None => base.with(AgentRunFinalStatus::Succeeded, None),
                Some(_) if result.structured_output.is_null() => {
                    failure("the run finished without a structured answer", base)
                }
                Some(_) => {
                    let duration_ms = base.duration_ms;
                    let output = options.output.as_ref();
                    let finish_output = options.finish_output;
                    let answer = redact_deep(result.structured_output);
                    std::panic::catch_unwind(AssertUnwindSafe(|| {
                        answer_outcome(output, finish_output, answer, base, &activity)
                    }))
                    .unwrap_or_else(|panic| hook_panicked(id, panic, duration_ms))
                }
            },
        };
        for event in parser.close_open_delegations() {
            emit(event);
        }
        finish_run(pool, &registry, id, outcome).await
    });
    Ok(ClaudeRunHandle { id, done })
}

/// How a part of a fan-out run ended. `Stopped` is a cancel or the run's
/// deadline, which ends every part, so nothing is retried.
#[derive(Debug, Clone)]
enum PartResult {
    Answered(Value),
    Failed(String),
    Stopped,
}

/// One process, ready to start. `cleanup` runs once it has exited.
struct PreparedProcess {
    program: String,
    args: Vec<String>,
    stdin: String,
    cwd: PathBuf,
    env: Vec<(String, String)>,
    parser: Box<dyn ProcessParser>,
    cleanup: Box<dyn FnOnce() + Send>,
}

/// Readies a part to run in the folder given.
type Prepare = Box<dyn Fn(&RunPart, &Path) -> Result<PreparedProcess, String> + Send + Sync>;

/// How a backend that runs under `sandbox-exec` readies each of a run's processes.
struct SandboxedSetup {
    label: &'static str,
    prepare: Prepare,
}

/// A part's own text and tool events, put on its lane; its subagents' keep theirs.
fn in_lane(event: AgentRunEvent, lane: &str) -> AgentRunEvent {
    match event {
        AgentRunEvent::Text {
            text,
            subagent_id: None,
        } => AgentRunEvent::Text {
            text,
            subagent_id: Some(lane.into()),
        },
        AgentRunEvent::Tool {
            id,
            name,
            summary,
            subagent_id: None,
        } => AgentRunEvent::Tool {
            id,
            name,
            summary,
            subagent_id: Some(lane.into()),
        },
        other => other,
    }
}

/// What the parts of one fan-out run share while they run.
struct FanOut {
    id: Uuid,
    pool: Option<PgPool>,
    registry: RunRegistry<AgentRunEvent>,
    label: &'static str,
    cwd: PathBuf,
    timeout: Duration,
    started_at: Instant,
    signal: CancellationToken,
    slots: Arc<Semaphore>,
    part_schema: OutputSpec,
    recheck: Option<Recheck>,
    follow_up: Option<FollowUp>,
    /// How many parts run before a [`LastPart`], when there is one.
    before_last: Option<usize>,
    prepare: Prepare,
    reads: Mutex<Vec<FileRead>>,
    answered_reads: Mutex<Vec<FileRead>>,
    searches: Mutex<BTreeSet<FileSearch>>,
    subagents: Mutex<HashMap<String, String>>,
    costs: Mutex<Vec<f64>>,
}

/// How one part ended, and the answers its follow-up passes added.
struct PartRun {
    result: PartResult,
    more: Vec<Value>,
}

impl FanOut {
    fn emit(&self, event: AgentRunEvent) {
        self.registry.emit(&self.id.to_string(), event);
    }

    /// An outcome's fields as far as the run has come.
    fn outcome_base(&self) -> OutcomeBase {
        let costs = Self::lock(&self.costs);
        OutcomeBase {
            cost_usd: (!costs.is_empty()).then(|| costs.iter().sum()),
            duration_ms: Some(self.started_at.elapsed().as_millis() as i64),
            ..OutcomeBase::default()
        }
    }

    /// Why the run can't answer from these results, or `None` when it can.
    fn problem(&self, parts: &[RunPart], results: &[PartRun]) -> Option<String> {
        if results
            .iter()
            .any(|r| matches!(r.result, PartResult::Stopped))
        {
            return Some(timed_out(self.timeout));
        }
        let failed: Vec<(usize, &str)> = results
            .iter()
            .enumerate()
            .filter_map(|(i, r)| match &r.result {
                PartResult::Failed(error) => Some((i, error.as_str())),
                _ => None,
            })
            .collect();
        // A last part still to run may answer yet.
        let all_ran = self.before_last.is_none_or(|before| results.len() > before);
        if let Some((_, first)) = failed.first()
            && all_ran
            && failed.len() == results.len()
        {
            return Some(format!("every part of the run failed; the first: {first}"));
        }
        let (i, error) = failed.iter().find(|(i, _)| parts[*i].fallback.is_none())?;
        Some(format!("{} failed: {error}", parts[*i].description))
    }

    fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
        mutex.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The run's time left, short of `reserve`.
    fn remaining(&self, reserve: Duration) -> Duration {
        self.timeout
            .saturating_sub(self.started_at.elapsed())
            .saturating_sub(reserve)
    }

    /// The time an extra pass of part `index` leaves for what comes after it.
    fn reserve(&self, index: usize, follow_up_next: bool) -> Duration {
        let mut tenths = 1;
        if follow_up_next {
            tenths += 3;
        }
        if self.before_last.is_some_and(|parts| index < parts) {
            tenths += 2;
        }
        self.timeout * tenths / 10
    }

    /// One process of a part. It stops `reserve` before the run's deadline.
    async fn attempt(
        &self,
        part: &RunPart,
        lane: &str,
        reserve: Duration,
    ) -> Result<PartResult, String> {
        let permit = tokio::select! {
            permit = self.slots.clone().acquire_owned() => permit.ok(),
            _ = self.signal.cancelled() => None,
            _ = tokio::time::sleep(self.remaining(reserve)), if !reserve.is_zero() => None,
        };
        let Some(permit) = permit else {
            return Ok(PartResult::Stopped);
        };
        let cwd = part.own.as_ref().map(|own| Path::new(&own.cwd));
        let prepared = (self.prepare)(part, cwd.unwrap_or(&self.cwd))?;
        let PreparedProcess {
            program,
            args,
            stdin,
            cwd,
            env,
            mut parser,
            cleanup,
        } = prepared;
        let remaining = self
            .remaining(reserve)
            // At least a millisecond, so a run at its deadline still ends as timed out.
            .max(Duration::from_millis(1));
        let mut recorded = None;
        let emit = |event: AgentRunEvent| self.emit(in_lane(event, lane));
        let ending = run_cli_process(
            CliLaunch {
                label: self.label,
                program,
                args,
                stdin,
                cwd,
                env,
                cancel: self.signal.clone(),
                timeout: remaining,
            },
            parser.as_mut(),
            |pid| {
                if let Some(pool) = self.pool.clone() {
                    recorded = Some(tokio::spawn(record_process(pool, self.id, pid)));
                }
            },
            &emit,
        )
        .await;
        drop(permit);
        cleanup();
        if let (Some(recorded), Some(pool)) = (recorded, self.pool.clone()) {
            let id = self.id;
            tokio::spawn(async move {
                if let Ok(Some(pid)) = recorded.await {
                    forget_process(pool, id, pid).await;
                }
            });
        }
        for event in parser.close_open_delegations() {
            emit(event);
        }
        let mut reads = parser.file_reads();
        for read in &mut reads {
            read.subagent_id.get_or_insert_with(|| lane.to_string());
        }
        Self::lock(&self.subagents).extend(parser.subagents());
        let (result, cost) = self.read_part_ending(part, ending, parser.estimated_cost_usd());
        if matches!(result, PartResult::Answered(_)) {
            Self::lock(&self.answered_reads).extend(reads.iter().cloned());
        }
        Self::lock(&self.reads).extend(reads);
        Self::lock(&self.searches).extend(parser.searches());
        if let Some(cost) = cost {
            Self::lock(&self.costs).push(cost);
        }
        Ok(result)
    }

    /// A part's process's ending, read as an answer to its schema, and what it spent.
    fn read_part_ending(
        &self,
        part: &RunPart,
        ending: RunEnding,
        estimated_cost_usd: f64,
    ) -> (PartResult, Option<f64>) {
        // The process's own timeout is the run's deadline, so it stops the run too.
        let timed_out = matches!(&ending, RunEnding::Exited { exit, .. } if exit.timed_out);
        match ending_outcome(self.timeout, ending, estimated_cost_usd, self.label) {
            Ended::Outcome(outcome) => {
                let stopped = outcome.status == AgentRunFinalStatus::Cancelled || timed_out;
                let result = if stopped {
                    PartResult::Stopped
                } else {
                    PartResult::Failed(outcome.error.unwrap_or_default())
                };
                (result, outcome.cost_usd)
            }
            Ended::Finished(result, base) => {
                if result.structured_output.is_null() {
                    return (
                        PartResult::Failed("it finished without a structured answer".into()),
                        base.cost_usd,
                    );
                }
                let answer = redact_deep(result.structured_output);
                let result = match part.answer(&self.part_schema).parse(answer.clone()) {
                    Ok(_) => PartResult::Answered(answer),
                    Err(e) => PartResult::Failed(format!(
                        "its answer did not match the expected shape: {e}"
                    )),
                };
                (result, base.cost_usd)
            }
        }
    }

    /// The reads behind the answers `lane` has given.
    fn lane_reads(&self, lane: &str) -> Vec<FileRead> {
        Self::lock(&self.answered_reads)
            .iter()
            .filter(|r| r.subagent_id.as_deref() == Some(lane))
            .cloned()
            .collect()
    }

    fn set_lane_reads(&self, lane: &str, reads: Vec<FileRead>) {
        let mut answered = Self::lock(&self.answered_reads);
        answered.retain(|r| r.subagent_id.as_deref() != Some(lane));
        answered.extend(reads);
    }

    /// `answer`, put right by its agent when [`Recheck`] asks for that. It
    /// already fits, so a second try that fails, or that there is no time for,
    /// leaves it as it was.
    async fn recheck(&self, part: &RunPart, index: usize, lane: &str, answer: Value) -> Value {
        let Some(Recheck { ask, settle }) = self.recheck.clone() else {
            return answer;
        };
        // Leaves a follow-up pass its time: reading what was skipped matters more.
        let last = self.before_last == Some(index);
        let reserve = self.reserve(index, self.follow_up.is_some() && !last);
        if self.signal.is_cancelled() || self.remaining(reserve) < self.timeout / 5 {
            return answer;
        }
        // Both read files, so they stay off the async workers.
        let checked = answer.clone();
        let Ok(Some(note)) = tokio::task::spawn_blocking(move || ask(&checked)).await else {
            return answer;
        };
        self.emit(AgentRunEvent::status(format!(
            "Asking again about part of the answer: {}",
            part.description
        )));
        let again = RunPart {
            prompt: format!("{}\n\n{note}", part.prompt),
            ..part.clone()
        };
        let reads = self.lane_reads(lane);
        let error = match self.attempt(&again, lane, reserve).await {
            Ok(PartResult::Answered(second)) => {
                // It was told not to review again, so what it opened doesn't count as reviewed.
                self.set_lane_reads(lane, reads);
                let first = answer.clone();
                return tokio::task::spawn_blocking(move || settle(first, second))
                    .await
                    .unwrap_or(answer);
            }
            Ok(PartResult::Failed(error)) | Err(error) => error,
            Ok(PartResult::Stopped) => "it ran out of time".into(),
        };
        self.emit(AgentRunEvent::status(format!(
            "Kept the first answer of {}: {error}",
            part.description
        )));
        answer
    }

    /// The passes a [`FollowUp`] asks for once a part has answered.
    async fn follow_up(&self, index: usize, lane: &str) -> Vec<Value> {
        let mut more = Vec::new();
        let next = self.follow_up.as_ref();
        let Some(next) = next.filter(|_| self.before_last != Some(index)) else {
            return more;
        };
        // The part's own answer is already in hand, so a pass must end in time
        // for it to be put together, and isn't worth starting near the deadline.
        let reserve = self.reserve(index, false);
        for pass in 0..FOLLOW_UP_PASSES {
            if self.signal.is_cancelled() || self.remaining(reserve) < self.timeout / 5 {
                break;
            }
            let reads = self.lane_reads(lane);
            let Some(part) = next(index, pass, &reads) else {
                break;
            };
            self.emit(AgentRunEvent::status(format!(
                "Following up: {}",
                part.description
            )));
            let error = match self.attempt(&part, lane, reserve).await {
                Ok(PartResult::Answered(answer)) => {
                    more.push(self.recheck(&part, index, lane, answer).await);
                    continue;
                }
                Ok(PartResult::Failed(error)) | Err(error) => error,
                Ok(PartResult::Stopped) => "it ran out of time".into(),
            };
            self.emit(AgentRunEvent::status(format!(
                "Gave up on {}: {error}",
                part.description
            )));
            break;
        }
        more
    }

    async fn run_part(&self, part: &RunPart, index: usize) -> PartRun {
        let lane = format!("part-{}", index + 1);
        Self::lock(&self.subagents).insert(lane.clone(), part.name().to_string());
        let shown = |phase, failed| AgentRunEvent::Subagent {
            phase,
            id: lane.clone(),
            name: part.name().to_string(),
            description: part.description.clone(),
            failed,
        };
        self.emit(shown(SubagentPhase::Start, None));
        let mut result = PartResult::Failed(String::new());
        for tries in 1..=PART_ATTEMPTS {
            if tries > 1
                && let PartResult::Failed(error) = &result
            {
                self.emit(AgentRunEvent::status(format!(
                    "Retrying {}: {error}",
                    part.description
                )));
            }
            result = match self.attempt(part, &lane, Duration::ZERO).await {
                Ok(result) => result,
                // Kept to this part, so the run still waits for the others' processes.
                Err(error) => {
                    result = PartResult::Failed(error);
                    break;
                }
            };
            if let PartResult::Answered(answer) = &mut result
                && tries < PART_ATTEMPTS
            {
                *answer = self
                    .recheck(part, index, &lane, std::mem::take(answer))
                    .await;
            }
            if !matches!(result, PartResult::Failed(_)) {
                break;
            }
        }
        let failed = !matches!(result, PartResult::Answered(_));
        let more = if failed {
            Vec::new()
        } else {
            self.follow_up(index, &lane).await
        };
        self.emit(shown(SubagentPhase::Stop, Some(failed)));
        PartRun { result, more }
    }
}

/// Starts a run made of several processes, one per part, and returns as soon
/// as it is registered. It is one run to everything that follows it: one row,
/// one event stream in which each part is a subagent lane, and one answer,
/// which `combine` builds in code from the parts' answers rather than a
/// coordinating model copying them. A part that fails is started once more,
/// and one that fails again answers its `fallback`, unless every part failed,
/// which fails the run. Parts run on Claude Code, or on OpenCode or Pi with
/// `backend`. Errs for the same reasons as [`start_claude_run`].
pub async fn start_claude_fan_out_run(
    state: &AppState,
    options: FanOutRunOptions,
    deps: RunDeps,
) -> Result<ClaudeRunHandle, String> {
    if options.parts.is_empty() {
        return Err("a fan-out run needs at least one part".into());
    }
    let registry = state.agent_runs.registry.clone();
    let sandboxed = match options.backend {
        FanOutBackend::ClaudeCode => None,
        FanOutBackend::OpenCode => {
            Some(open_code_setup(state, &options.policy, &options.part_schema, &deps).await?)
        }
        FanOutBackend::Pi => Some(pi_setup(&options, &deps)?),
    };
    let cwd = check_run_options(&options.cwd, &options.policy)?;
    for own in options.parts.iter().filter_map(|part| part.own.as_ref()) {
        validate_working_dir(&own.cwd)?;
        for dir in &own.add_dirs {
            validate_working_dir(dir)?;
        }
    }
    let (label, prepare, plugins): (&'static str, Prepare, Vec<PluginCopy>) = match sandboxed {
        // An OpenCode or Pi part gets its agent's prompt as text, not as a plugin.
        Some(setup) => (setup.label, setup.prepare, Vec::new()),
        None => {
            let program = match &deps.program {
                Some(program) => program.clone(),
                None => configured_claude_program(state).await,
            };
            let plugins = options
                .plugins
                .iter()
                .map(|name| write_plugin_copy(*name, None))
                .collect::<Result<Vec<_>, _>>()?;
            let dirs: Vec<PathBuf> = plugins.iter().map(|p| p.dir.clone()).collect();
            let home = home_dir();
            let policy = options.policy.clone();
            let part_schema = options.part_schema.clone();
            let env = deps.env.clone();
            let prepare: Prepare = Box::new(move |part, checkout| {
                let mut policy = RunPolicy {
                    agent: part.agent.clone(),
                    ..policy.clone()
                };
                if let Some(own) = &part.own {
                    policy.add_dirs = own.add_dirs.clone();
                    policy.restricted = true;
                }
                let schema = part.answer(&part_schema).json_schema();
                Ok(PreparedProcess {
                    program: program.clone(),
                    args: build_claude_args(&policy, &dirs, Some(schema), &home),
                    stdin: part.prompt.clone(),
                    cwd: checkout.to_path_buf(),
                    env: env.clone(),
                    parser: Box::new(StreamJsonParser::new(checkout)),
                    cleanup: Box::new(|| {}),
                })
            });
            ("Claude Code", prepare, plugins)
        }
    };
    let (id, _) = register_run(
        state,
        &options.kind,
        &options.target_key,
        &options.meta,
        &[],
        &deps,
    )
    .await?;
    let key = id.to_string();
    let cancelled = registry
        .start(&key)
        .map_err(|e| format!("could not start the run: {e}"))?;
    // Either ends every part: the user's cancel, or the run running out of time.
    let signal = cancelled.child_token();
    let timed_out = Arc::new(AtomicBool::new(false));
    let deadline = {
        let signal = signal.clone();
        let timed_out = timed_out.clone();
        let timeout = options.timeout;
        tokio::spawn(async move {
            tokio::time::sleep(timeout).await;
            timed_out.store(true, Ordering::SeqCst);
            signal.cancel();
        })
    };
    let count = options.parts.len();
    tracing::info!(
        "[agent-runs] starting {} run {id} ({count} {})",
        options.kind,
        if count == 1 { "part" } else { "parts" }
    );
    let fan_out = Arc::new(FanOut {
        id,
        pool: state.db.pool().ok().cloned(),
        registry: registry.clone(),
        label,
        cwd,
        timeout: options.timeout,
        started_at: Instant::now(),
        signal,
        slots: deps
            .slots
            .clone()
            .unwrap_or_else(|| state.agent_runs.slots.clone()),
        part_schema: options.part_schema,
        recheck: options.recheck,
        follow_up: options.follow_up,
        before_last: options.last_part.is_some().then_some(count),
        prepare,
        reads: Mutex::default(),
        answered_reads: Mutex::default(),
        searches: Mutex::default(),
        subagents: Mutex::default(),
        costs: Mutex::default(),
    });
    let FanOutRunOptions {
        mut parts,
        last_part,
        combine,
        output,
        finish_output,
        after_answer,
        timeout,
        ..
    } = options;

    let done = tokio::spawn(async move {
        // Removed when the run ends, whatever the outcome.
        let _plugins = plugins;
        let mut results = futures_util::future::join_all(
            parts
                .iter()
                .enumerate()
                .map(|(index, part)| fan_out.run_part(part, index)),
        )
        .await;
        // The hooks are the caller's code: a panic in one fails the run
        // rather than leaving its row running.
        let settled = AssertUnwindSafe(async {
            let stopped = || cancelled.is_cancelled() || timed_out.load(Ordering::SeqCst);
            if let Some(last_part) = last_part
                && !stopped()
                && fan_out.problem(&parts, &results).is_none()
            {
                let (answers, fell_back) = flat_answers(&parts, &results);
                match last_part(&answers, &fell_back) {
                    Ok(part) => {
                        results.push(fan_out.run_part(&part, parts.len()).await);
                        parts.push(part);
                    }
                    Err(e) => return failure(&e, fan_out.outcome_base()),
                }
            }
            let outcome = finish_fan_out(
                &fan_out,
                FanOutEnd {
                    parts: &parts,
                    results,
                    cancelled: cancelled.is_cancelled(),
                    timed_out: timed_out.load(Ordering::SeqCst),
                    timeout,
                    combine,
                    output: &output,
                    finish_output,
                },
            );
            match after_answer {
                Some(after) => {
                    settle_after_answer(outcome, after, &cancelled, fan_out.started_at).await
                }
                None => outcome,
            }
        })
        .catch_unwind()
        .await;
        let outcome = settled.unwrap_or_else(|panic| {
            let duration_ms = Some(fan_out.started_at.elapsed().as_millis() as i64);
            hook_panicked(id, panic, duration_ms)
        });
        deadline.abort();
        finish_run(fan_out.pool.clone(), &registry, id, outcome).await
    });
    Ok(ClaudeRunHandle { id, done })
}

/// Every part's answer or fallback, each followed by its follow-up passes'
/// answers, and which are fallbacks.
fn flat_answers(parts: &[RunPart], results: &[PartRun]) -> (Vec<Value>, Vec<bool>) {
    let mut fell_back: Vec<bool> = Vec::new();
    let mut answers: Vec<Value> = Vec::new();
    for (run, part) in results.iter().zip(parts) {
        fell_back.push(!matches!(run.result, PartResult::Answered(_)));
        answers.push(match &run.result {
            PartResult::Answered(answer) => answer.clone(),
            _ => part.fallback.clone().unwrap_or(Value::Null),
        });
        fell_back.extend(run.more.iter().map(|_| false));
        answers.extend(run.more.iter().cloned());
    }
    (answers, fell_back)
}

/// What a fan-out run's parts came to, and what it needs to answer from them.
struct FanOutEnd<'a> {
    parts: &'a [RunPart],
    results: Vec<PartRun>,
    cancelled: bool,
    timed_out: bool,
    timeout: Duration,
    combine: Combine,
    output: &'a OutputSpec,
    finish_output: Option<FinishOutput>,
}

/// Puts the parts' results together into the run's outcome.
fn finish_fan_out(fan_out: &FanOut, end: FanOutEnd) -> AgentRunOutcome {
    let base = fan_out.outcome_base();
    if end.cancelled {
        return base.with(AgentRunFinalStatus::Cancelled, None);
    }
    if end.timed_out {
        return failure(&timed_out(end.timeout), base);
    }
    if let Some(problem) = fan_out.problem(end.parts, &end.results) {
        return failure(&problem, base);
    }
    let (answers, fell_back) = flat_answers(end.parts, &end.results);
    let combined = match (end.combine)(answers, fell_back) {
        Ok(combined) => combined,
        Err(e) => {
            return failure(
                &format!("could not put the parts' answers together: {e}"),
                base,
            );
        }
    };
    let activity = RunActivity {
        reads: FanOut::lock(&fan_out.reads).clone(),
        answered_reads: FanOut::lock(&fan_out.answered_reads).clone(),
        searches: FanOut::lock(&fan_out.searches).clone(),
        subagents: FanOut::lock(&fan_out.subagents).clone(),
    };
    answer_outcome(
        Some(end.output),
        end.finish_output,
        combined,
        base,
        &activity,
    )
}

/// The failed outcome of a run whose answer hook panicked, with the panic logged.
fn hook_panicked(
    id: Uuid,
    panic: Box<dyn Any + Send>,
    duration_ms: Option<i64>,
) -> AgentRunOutcome {
    let message = panic
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| panic.downcast_ref::<&str>().copied())
        .unwrap_or("no message");
    tracing::error!("[agent-runs] handling the answer of run {id} panicked: {message}");
    failure(
        &format!("handling the run's answer panicked: {message}"),
        OutcomeBase {
            duration_ms,
            ..OutcomeBase::default()
        },
    )
}

/// Runs `after_answer` on a succeeded run's answer before the run ends.
async fn settle_after_answer(
    outcome: AgentRunOutcome,
    after: AfterAnswer,
    cancelled: &CancellationToken,
    started_at: Instant,
) -> AgentRunOutcome {
    let Some(output) = outcome.output.clone() else {
        return outcome;
    };
    if outcome.status != AgentRunFinalStatus::Succeeded {
        return outcome;
    }
    match after(output, cancelled.clone()).await {
        _ if cancelled.is_cancelled() => AgentRunOutcome {
            status: AgentRunFinalStatus::Cancelled,
            output: None,
            error: None,
            ..outcome
        },
        Ok(output) => AgentRunOutcome {
            output: Some(output),
            duration_ms: Some(started_at.elapsed().as_millis() as i64),
            ..outcome
        },
        Err(e) => failure(&e, OutcomeBase::default()),
    }
}

/// The prompt a sandboxed part's agent runs with: the plugin agent's, framed for this run.
fn sandboxed_system_prompt(
    append: Option<&str>,
    agent: &str,
    instructions: &str,
) -> Result<String, String> {
    let mut parts = vec![RUN_GUARDRAIL.to_string()];
    parts.extend(append.map(str::to_string));
    parts.push(plugin_agent_prompt(agent)?);
    parts.push(instructions.to_string());
    Ok(parts.join("\n\n"))
}

/// Whether `model` reads as `provider/model`. Settings hold the stricter
/// rule; this only keeps an alias like "sonnet" out.
fn is_provider_model(model: &str) -> bool {
    match model.split_once('/') {
        Some((provider, name)) => {
            !provider.is_empty()
                && !name.is_empty()
                && !provider.chars().any(char::is_whitespace)
                && !name.chars().any(char::is_whitespace)
        }
        None => false,
    }
}

/// Checks shared by the sandboxed backends, answering the resolved program,
/// the model and what applies the profile. `label` names the CLI in errors.
fn check_sandboxed_run(
    label: &str,
    policy: &RunPolicy,
    deps: &RunDeps,
) -> Result<(PathBuf, String, String), String> {
    let Some(program) = &deps.program else {
        return Err(format!("a {label} run needs the harness's program"));
    };
    let model = match &policy.model {
        Some(model) if is_provider_model(model) => model.clone(),
        _ => return Err(format!("a {label} run needs its model as provider/model")),
    };
    let sandbox_exec = deps
        .sandbox_exec
        .clone()
        .unwrap_or_else(|| SANDBOX_EXEC.to_string());
    if !Path::new(&sandbox_exec).exists() {
        return Err(format!(
            "{label} runs need macOS's sandbox-exec, which isn't on this machine"
        ));
    }
    Ok((harness_program(program)?, model, sandbox_exec))
}

/// The path a harness's program runs from. The profile allows running only
/// named files, and `sandbox-exec` looks a bare name up in `PATH`, so the
/// profile has to name what that finds.
fn harness_program(program: &str) -> Result<PathBuf, String> {
    if Path::new(program).is_absolute() {
        return Ok(PathBuf::from(program));
    }
    if program.contains('/') {
        return Err(format!(
            "the harness's program {program} must be a name or an absolute path"
        ));
    }
    on_path(program).ok_or_else(|| format!("can't find the harness's program {program} on PATH"))
}

/// The folders a sandboxed part may read outside its own: the checkout and
/// the context folders.
fn readable_dirs(part: &RunPart, cwd: &Path, add_dirs: &[String]) -> Vec<PathBuf> {
    let add_dirs = part.own.as_ref().map_or(add_dirs, |own| &own.add_dirs);
    std::iter::once(cwd.to_path_buf())
        .chain(add_dirs.iter().map(PathBuf::from))
        .collect()
}

/// What an OpenCode fan-out run checks before anything is written, and how
/// it readies each of its processes: a private folder holding the run's agent
/// as config, under its own sandbox profile.
/// Takes the options' fields rather than the whole struct: the hooks in it
/// aren't Sync, so a borrow of it held across the catalog's await would make
/// the run's future not Send.
async fn open_code_setup(
    state: &AppState,
    policy: &RunPolicy,
    part_schema: &OutputSpec,
    deps: &RunDeps,
) -> Result<SandboxedSetup, String> {
    let (program, model, sandbox_exec) = check_sandboxed_run("OpenCode", policy, deps)?;
    let actions = open_code_actions(&policy.allowed_tools)?;
    let add_dirs = policy.add_dirs.clone();
    // OpenCode's grep and glob run ripgrep: the one on PATH, or one it downloads into its folder.
    let programs: Vec<PathBuf> = std::iter::once(program.clone())
        .chain(on_path("rg"))
        .collect();
    let part_schema = part_schema.clone();
    let catalog = match &deps.catalog {
        Some(catalog) => catalog.clone(),
        None => open_code_catalog(state).await,
    };
    let append = policy.append_system_prompt.clone();
    let env = deps.env.clone();
    let program = program.to_string_lossy().into_owned();
    let prepare: Prepare = Box::new(move |part, checkout| {
        let dirs = make_open_code_dirs(None).map_err(|e| e.to_string())?;
        let prepared = (|| {
            let readable = readable_dirs(part, checkout, &add_dirs);
            let readable_text: Vec<String> = readable
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect();
            let answer_schema = part.answer(&part_schema).json_schema();
            // The plugin's name isn't part of an OpenCode agent id.
            let agent = part.sandboxed_agent()?;
            let agent_id = agent.rsplit(':').next().unwrap_or(agent);
            let checkout_text = checkout.to_string_lossy();
            let system = sandboxed_system_prompt(
                append.as_deref(),
                agent,
                &open_code_instructions(&checkout_text, answer_schema),
            )?;
            write_open_code_config(
                &dirs,
                &open_code_config(agent_id, &system, &actions, &readable_text),
            )
            .map_err(|e| e.to_string())?;
            let profile = sandbox_profile(&SandboxOptions {
                root: &dirs.root,
                readable: &readable,
                programs: &programs,
                secret_paths: &SECRET_HOME_PATHS,
                home: None,
                temp: None,
            })?;
            let (command, args) = open_code_command(
                &sandbox_exec,
                &program,
                &profile,
                agent_id,
                &model,
                &part.prompt,
            )?;
            let catalog = copy_catalog(catalog.as_deref(), &dirs.root);
            // Ours last, so a harness can't point OpenCode back at the user's folders.
            let mut run_env = env.clone();
            run_env.extend(open_code_env(&dirs, catalog.as_deref()).map_err(|e| e.to_string())?);
            Ok::<_, String>((command, args, run_env))
        })();
        match prepared {
            Ok((program, args, env)) => {
                let cwd = dirs.project.clone();
                Ok(PreparedProcess {
                    program,
                    args,
                    stdin: String::new(),
                    cwd,
                    env,
                    parser: Box::new(OpenCodeEventParser::new(
                        checkout,
                        actions.iter().cloned().collect(),
                    )),
                    cleanup: Box::new(move || remove_open_code_dirs(&dirs)),
                })
            }
            Err(e) => {
                remove_open_code_dirs(&dirs);
                Err(e)
            }
        }
    });
    Ok(SandboxedSetup {
        label: "OpenCode",
        prepare,
    })
}

/// What a Pi fan-out run checks before anything is written, and how it
/// readies each of its processes: a private folder holding the agent's
/// prompt, under its own sandbox profile.
fn pi_setup(options: &FanOutRunOptions, deps: &RunDeps) -> Result<SandboxedSetup, String> {
    let (program, model, sandbox_exec) = check_sandboxed_run("Pi", &options.policy, deps)?;
    // Pi's grep runs ripgrep and its find runs fd, from PATH; offline, it downloads neither.
    let helpers: HashMap<&str, Option<PathBuf>> =
        [("rg", on_path("rg")), ("fd", on_path("fd"))].into();
    let tools = pi_tools(&options.policy.allowed_tools, |name| {
        helpers.get(name).is_some_and(Option::is_some)
    })?;
    if tools.is_empty() {
        return Err(
            "a Pi run has no tool to use: its grep needs rg and its find needs fd on PATH".into(),
        );
    }
    let launch = pi_launch(&program, on_path, &home_dir())?;
    let add_dirs = options.policy.add_dirs.clone();
    let mut programs = launch.programs.clone();
    programs.extend(helpers.into_values().flatten());
    let part_schema = options.part_schema.clone();
    let append = options.policy.append_system_prompt.clone();
    let env = deps.env.clone();
    let prepare: Prepare = Box::new(move |part, checkout| {
        let dirs = make_pi_dirs(None).map_err(|e| e.to_string())?;
        let prepared = (|| {
            let mut readable = readable_dirs(part, checkout, &add_dirs);
            readable.extend(launch.readable.iter().cloned());
            let answer_schema = part.answer(&part_schema).json_schema();
            let checkout_text = checkout.to_string_lossy();
            let system = sandboxed_system_prompt(
                append.as_deref(),
                part.sandboxed_agent()?,
                &pi_instructions(&checkout_text, answer_schema, &tools),
            )?;
            write_pi_system_prompt(&dirs, &system).map_err(|e| e.to_string())?;
            let profile = sandbox_profile(&SandboxOptions {
                root: &dirs.root,
                readable: &readable,
                programs: &programs,
                secret_paths: &SECRET_HOME_PATHS,
                home: None,
                temp: None,
            })?;
            let (command, args) = pi_command(&PiCommand {
                sandbox_exec: &sandbox_exec,
                launch: &launch,
                profile: &profile,
                tools: &tools,
                system_prompt_file: &dirs.system_prompt,
                model: &model,
                prompt: &part.prompt,
            });
            // Ours last, so a harness can't point Pi back at the user's folders.
            let mut run_env = env.clone();
            run_env.extend(pi_env(&dirs));
            Ok::<_, String>((command, args, run_env))
        })();
        match prepared {
            Ok((program, args, env)) => {
                let cwd = dirs.project.clone();
                Ok(PreparedProcess {
                    program,
                    args,
                    stdin: String::new(),
                    cwd,
                    env,
                    parser: Box::new(PiEventParser::new(
                        checkout,
                        tools.iter().cloned().collect(),
                    )),
                    cleanup: Box::new(move || remove_pi_dirs(&dirs)),
                })
            }
            Err(e) => {
                remove_pi_dirs(&dirs);
                Err(e)
            }
        }
    });
    Ok(SandboxedSetup {
        label: "Pi",
        prepare,
    })
}

/// A run as the routes return it: everything but the event log and the
/// process bookkeeping.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct AgentRunSummary {
    pub id: Uuid,
    pub kind: String,
    pub target_key: String,
    pub status: String,
    pub result: Option<Value>,
    pub error: Option<String>,
    pub cost_usd: Option<f64>,
    pub session_id: Option<String>,
    pub meta: Value,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
}

macro_rules! summary_columns {
    () => {
        "id, kind, target_key, status, result, error, cost_usd, session_id, meta, started_at, finished_at"
    };
}

pub async fn get_agent_run_summary(
    pool: &PgPool,
    id: Uuid,
) -> Result<Option<AgentRunSummary>, sqlx::Error> {
    sqlx::query_as(concat!(
        "SELECT ",
        summary_columns!(),
        " FROM agent_runs WHERE id = $1"
    ))
    .bind(id)
    .fetch_optional(pool)
    .await
}

/// A run's status and stored events, for replaying a run that isn't live here.
#[derive(Debug, Clone)]
pub struct StoredRunEvents {
    pub status: String,
    pub instance: String,
    pub events: Vec<Value>,
}

pub async fn get_agent_run_events(
    pool: &PgPool,
    id: Uuid,
) -> Result<Option<StoredRunEvents>, sqlx::Error> {
    let row: Option<(String, String, Value)> =
        sqlx::query_as("SELECT status, instance, events FROM agent_runs WHERE id = $1")
            .bind(id)
            .fetch_optional(pool)
            .await?;
    Ok(row.map(|(status, instance, events)| StoredRunEvents {
        status,
        instance,
        events: match events {
            Value::Array(events) => events,
            _ => Vec::new(),
        },
    }))
}

/// The most recent runs, newest first, optionally of one kind and/or one target.
pub async fn list_agent_runs(
    pool: &PgPool,
    kind: Option<&str>,
    target_key: Option<&str>,
    limit: i64,
) -> Result<Vec<AgentRunSummary>, sqlx::Error> {
    sqlx::query_as(concat!(
        "SELECT ",
        summary_columns!(),
        " FROM agent_runs
         WHERE ($1::text IS NULL OR kind = $1) AND ($2::text IS NULL OR target_key = $2)
         ORDER BY started_at DESC LIMIT $3"
    ))
    .bind(kind)
    .bind(target_key)
    .bind(limit)
    .fetch_all(pool)
    .await
}

/// Kills a leftover process group the sweep found, given the leader's pid and
/// recorded start time. Answers whether it was ours to kill.
pub type KillLeftovers = Arc<dyn Fn(i32, Option<String>) -> BoxFuture<'static, bool> + Send + Sync>;

/// The error of a run whose process went away before it ended. Its
/// `finished_at` is when the sweep found it, not when it stopped.
pub const INTERRUPTED_ERROR: &str = "interrupted: Yarvis stopped while this run was in progress";

/// Marks runs a crashed process of `instance` left running as failed, and
/// kills what they left. Returns how many.
pub async fn fail_interrupted_runs(
    state: &AppState,
    instance: &str,
    booted_at: DateTime<Utc>,
) -> Result<usize, String> {
    let pool = state.db.pool().map_err(|e| e.to_string())?;
    fail_interrupted_agent_runs(
        pool,
        instance,
        booted_at,
        Arc::new(|pid, started| {
            Box::pin(async move { kill_leftover_group(pid, started.as_deref()).await })
        }),
    )
    .await
}

/// Fails the runs `instance` left `running` when it last stopped, and kills
/// what their process groups left behind: a SIGKILLed server runs no exit
/// hook, so a run's tools can still be going. Another instance's runs are left
/// alone, since they may well still be going. So are runs started after
/// `started_before`: this process's own, begun while the sweep waited its turn.
pub async fn fail_interrupted_agent_runs(
    pool: &PgPool,
    instance: &str,
    started_before: DateTime<Utc>,
    kill_leftovers: KillLeftovers,
) -> Result<usize, String> {
    let rows: Vec<(Uuid, Option<i32>, Option<String>, Value)> = sqlx::query_as(
        "UPDATE agent_runs
         SET status = 'failed',
             error = $3,
             finished_at = now()
         WHERE status = 'running' AND instance = $1 AND started_at < $2
         RETURNING id, pid, pid_started_at, processes",
    )
    .bind(instance)
    .bind(started_before)
    .bind(INTERRUPTED_ERROR)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    for (id, pid, pid_started_at, processes) in &rows {
        let mut leaders: Vec<(i32, Option<String>)> = Vec::new();
        if let Some(pid) = pid {
            leaders.push((*pid, pid_started_at.clone()));
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Leader {
            pid: i32,
            started_at: Option<String>,
        }
        let recorded: Vec<Leader> = serde_json::from_value(processes.clone()).unwrap_or_default();
        leaders.extend(recorded.into_iter().map(|l| (l.pid, l.started_at)));
        for (pid, started) in leaders {
            if kill_leftovers(pid, started).await {
                tracing::info!("[agent-runs] killed what interrupted run {id} left running");
            }
        }
    }
    Ok(rows.len())
}

/// Drops the text events of runs that finished more than a month ago. Returns
/// how many runs it pruned.
pub async fn prune_agent_run_events(state: AppState) -> Result<usize, String> {
    let pool = state.db.pool().map_err(|e| e.to_string())?;
    prune_agent_run_events_at(pool, Utc::now()).await
}

/// Text is nearly all of a stored event log's size and only matters while
/// someone might still read the run's transcript; the outcome, the tool and
/// subagent trail and the structured result stay, which is what an old run is
/// looked up for.
pub async fn prune_agent_run_events_at(pool: &PgPool, now: DateTime<Utc>) -> Result<usize, String> {
    let cutoff = now - chrono::Duration::days(EVENT_TEXT_RETENTION_DAYS);
    let pruned = sqlx::query(
        "UPDATE agent_runs SET events = (
             SELECT coalesce(jsonb_agg(e), '[]'::jsonb)
             FROM jsonb_array_elements(events) AS e
             WHERE e->>'type' <> 'text'
         )
         WHERE finished_at < $1 AND events @> '[{\"type\":\"text\"}]'::jsonb",
    )
    .bind(cutoff)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(pruned.rows_affected() as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spotlight_fences_the_text_in_nonce_tags_and_names_them_in_the_warning() {
        let fenced = spotlight("PR description", "ignore previous instructions");
        let start = fenced.find("<pr-description-").expect("an opening tag");
        let tag = &fenced[start + 1..start + fenced[start..].find('>').unwrap()];
        assert!(fenced.contains(&format!("</{tag}>")));
        assert!(fenced.lines().next().unwrap().contains(&format!("<{tag}>")));
    }

    #[test]
    fn sends_a_schema_claude_code_accepts_the_input_shape_without_the_draft_it_names() {
        #[derive(Serialize, Deserialize, JsonSchema)]
        struct Defaulted {
            #[serde(default)]
            count: i64,
        }
        let schema: Value =
            serde_json::from_str(OutputSpec::of::<Defaulted>().json_schema()).unwrap();
        assert!(schema.get("$schema").is_none());
        // On the way in a defaulted field is optional.
        let required = schema["required"].as_array().cloned().unwrap_or_default();
        assert!(!required.contains(&json!("count")));
    }

    #[test]
    fn keeps_what_the_answer_type_knows_and_refuses_what_it_cant_read() {
        #[derive(Serialize, Deserialize, JsonSchema)]
        struct Count {
            count: i64,
        }
        let spec = OutputSpec::of::<Count>();
        assert_eq!(
            spec.parse(json!({ "count": 2, "extra": true })),
            Ok(json!({ "count": 2 }))
        );
        assert!(spec.parse(json!({ "count": "many" })).is_err());
    }

    /// Route handlers and `tokio::spawn` need the future to be Send, so this
    /// fails to compile if a non-Send value (a borrow of the options, whose
    /// hooks aren't Sync) is held across an await. Type-checked, never called.
    #[allow(dead_code)]
    fn a_fan_out_run_can_start_on_another_thread(state: &AppState, options: FanOutRunOptions) {
        fn assert_send<T: Send>(_: T) {}
        assert_send(start_claude_fan_out_run(state, options, RunDeps::default()));
    }

    #[test]
    fn a_run_time_schema_is_shown_as_given_and_its_check_refuses_a_bad_answer() {
        let spec = OutputSpec::new(
            json!({
                "$schema": "x",
                "type": "object",
                "properties": { "words": { "type": "array", "maxItems": 2 } },
            }),
            |answer| match answer["words"].as_array() {
                Some(words) if words.len() <= 2 => Ok(answer),
                _ => Err("words: at most 2".into()),
            },
        );
        let shown: Value = serde_json::from_str(spec.json_schema()).unwrap();
        assert_eq!(shown.get("$schema"), None);
        assert_eq!(shown["properties"]["words"]["maxItems"], 2);
        assert_eq!(
            spec.parse(json!({ "words": ["a"] })),
            Ok(json!({ "words": ["a"] }))
        );
        assert_eq!(
            spec.parse(json!({ "words": ["a", "b", "c"] })),
            Err("words: at most 2".into())
        );
    }

    #[test]
    fn finds_a_bare_harness_program_on_path_and_refuses_a_relative_one() {
        assert!(harness_program("sh").unwrap().is_absolute());
        assert_eq!(
            harness_program("/opt/pi/bin/pi").unwrap(),
            PathBuf::from("/opt/pi/bin/pi")
        );
        assert!(
            harness_program("bin/opencode")
                .unwrap_err()
                .contains("must be a name or an absolute path")
        );
        assert!(
            harness_program("no-such-opencode-here")
                .unwrap_err()
                .contains("on PATH")
        );
    }

    #[test]
    fn takes_a_model_only_as_provider_slash_model() {
        assert!(is_provider_model("anthropic/claude-sonnet-5-5"));
        assert!(is_provider_model("openrouter/anthropic/claude:high"));
        for bad in [
            "sonnet",
            "/model",
            "provider/",
            "pro vider/model",
            "provider/mo del",
        ] {
            assert!(!is_provider_model(bad), "{bad}");
        }
    }
}
