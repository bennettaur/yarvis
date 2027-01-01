//! Mutation testing for a PR in a review workspace: does the PR's test suite
//! fail when the logic it changes is wrong? A pass has three parts:
//!
//! 1. A read-only Claude Code run plans the mutants: where, the exact edit,
//!    and which test command covers each, plus a blatant positive control.
//! 2. The server runs the plan itself, in a scratch copy (`mutant_copy.rs`)
//!    and a Seatbelt sandbox (`test_sandbox.rs`): baselines, the control, then
//!    each mutant, applied, tested and reverted (`mutation_executor.rs`). No
//!    model decides what ran or how it scored.
//! 3. When mutants survive, a second read-only run explains why the tests
//!    missed them and what assertion is missing.
//!
//! The summary and verdict are computed from the results (`mutation_report.rs`).
//! Progress streams through [`MutationState::registry`], and every result is
//! written to the pass's row as it lands.
//!
//! Running the tests runs the PR's code, so a pass only starts on code the
//! user agreed to run: setup consent granted for the current head, and setup
//! succeeded, or there was no setup script and the user confirmed running the
//! tests anyway.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use yarvis_agent_cli::args::RunPolicy;
use yarvis_agent_cli::process::{kill_leftover_group, process_start_time};
use yarvis_agent_cli::{AgentRunEvent, AgentRunFinalStatus};
use yarvis_db::Timestamp;
use yarvis_llm::error::redact_secrets;

use super::git::{ChangeStatus, ReviewGitOptions};
use super::mutant_copy::{
    CopiedPr, MutantCopyDeps, create_mutant_copy, mutant_copy_path, remove_mutant_copy,
};
use super::mutants::{LineRange, MutationPlan, parse_plan};
use super::mutation_config::{MutationTestingConfig, get_mutation_testing_config};
use super::mutation_executor::{
    ExecutionEvent, ExecutionInput, ExecutorDeps, OnEvent, OnUpdate, caught, execute_mutation_plan,
};
use super::mutation_prompts::{
    EXPLANATION_INSTRUCTIONS, Explanation, PLANNING_INSTRUCTIONS, PlanningPromptInput,
    attach_findings, build_explanation_prompt, build_planning_prompt, changed_file_listing,
    changed_ranges, parse_explanation,
};
use super::mutation_report::{
    MutantOutcome, MutationExecution, MutationFinding, MutationSummary, summarize,
};
use super::progress::RunHandle;
use super::service::{
    ReviewDeps, ReviewWorkspaceError, ReviewWorkspacePr, get_review_pr, require_active_workspace,
    review_changed_files, review_clone_path,
};
use super::test_commands::AllowedCommands;
use super::test_sandbox::{OnSpawn, SANDBOX_NOTES, SandboxPaths};
use crate::AppState;
use crate::features::agent_runs::service::{
    AgentRunOutcome, ClaudeRunOptions, OutputSpec, RunDeps, start_claude_run,
};
use crate::features::lib::keyed_lock::KeyedLock;
use crate::features::lib::run_registry::{RunRegistry, RunRegistryOptions};

type ReviewResult<T> = Result<T, ReviewWorkspaceError>;

// ---------------------------------------------------------------------------
// Gating
// ---------------------------------------------------------------------------

/// The fields of a review PR the gate reads.
#[derive(Debug, Clone, Copy)]
pub struct GatedPr<'a> {
    pub status: &'a str,
    pub head_sha: Option<&'a str>,
    pub worktree_status: &'a str,
    pub setup_consent: Option<&'a str>,
    pub setup_head_sha: Option<&'a str>,
    pub setup_status: Option<&'a str>,
}

impl<'a> From<&'a ReviewWorkspacePr> for GatedPr<'a> {
    fn from(pr: &'a ReviewWorkspacePr) -> Self {
        Self {
            status: &pr.status,
            head_sha: pr.head_sha.as_deref(),
            worktree_status: &pr.worktree_status,
            setup_consent: pr.setup_consent.as_deref(),
            setup_head_sha: pr.setup_head_sha.as_deref(),
            setup_status: pr.setup_status.as_deref(),
        }
    }
}

/// Why a pass can't start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Blocked {
    pub reason: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub needs_test_confirmation: bool,
}

/// Whether mutation testing may run on this PR now, and on which head, or why
/// not. `confirmed_run_tests` is the user's explicit yes to running the tests
/// of a PR with no setup script, where consent alone said nothing about what
/// would run.
pub fn mutation_testing_gate(
    pr: GatedPr<'_>,
    confirmed_run_tests: bool,
) -> Result<String, Blocked> {
    let refuse = |reason: &str| {
        Err(Blocked {
            reason: reason.to_string(),
            needs_test_confirmation: false,
        })
    };
    let head_sha = checked_out_head(&pr)?;
    if pr.setup_consent != Some("granted") {
        return refuse("running this pull request's code needs your consent first");
    }
    if pr.setup_head_sha != Some(head_sha.as_str()) {
        return refuse("consent was given for an earlier commit; review the setup again");
    }
    match pr.setup_status {
        Some("succeeded") => Ok(head_sha),
        Some("skipped") if confirmed_run_tests => Ok(head_sha),
        Some("skipped") => Err(Blocked {
            reason: "there is no setup script; confirm running the tests without one".into(),
            needs_test_confirmation: true,
        }),
        Some("running") => refuse("setup is still running"),
        Some("failed") => refuse("setup failed, so the tests can't be trusted to run"),
        _ => refuse("setup hasn't run"),
    }
}

/// The commit checked out for the PR, or why there is none to run.
pub fn checked_out_head(pr: &GatedPr<'_>) -> Result<String, Blocked> {
    let refuse = |reason: String| {
        Err(Blocked {
            reason,
            needs_test_confirmation: false,
        })
    };
    let head_sha = match pr.head_sha {
        Some(head) if pr.status == "ready" => head.to_string(),
        _ => return refuse(format!("the pull request is {}", pr.status)),
    };
    if pr.worktree_status != "ready" {
        return refuse(format!("the checkout is {}", pr.worktree_status));
    }
    Ok(head_sha)
}

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum MutationPhase {
    Copying,
    Planning,
    Baseline,
    Control,
    Mutants,
    Explaining,
    Done,
}

impl MutationPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Copying => "copying",
            Self::Planning => "planning",
            Self::Baseline => "baseline",
            Self::Control => "control",
            Self::Mutants => "mutants",
            Self::Explaining => "explaining",
            Self::Done => "done",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(
    tag = "type",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
pub enum MutationProgressEvent {
    Phase {
        phase: MutationPhase,
        #[serde(skip_serializing_if = "Option::is_none")]
        agent_run_id: Option<Uuid>,
    },
    Agent {
        phase: MutationPhase,
        event: AgentRunEvent,
    },
    Baseline {
        result: super::mutation_report::BaselineResult,
    },
    Mutant {
        result: super::mutation_report::MutantResult,
        index: usize,
        total: usize,
        control: bool,
    },
    Error {
        message: String,
    },
    Done {
        status: String,
    },
}

/// What a test swaps in for the real Claude Code, copy, sandbox and settings.
#[derive(Clone, Default)]
pub struct MutationTestingDeps {
    pub run: RunDeps,
    pub copy: MutantCopyDeps,
    pub exec: ExecutorDeps,
    /// `None` reads the settings file.
    pub config: Option<MutationTestingConfig>,
}

/// The passes in flight in this process.
#[derive(Clone)]
pub struct MutationState {
    pub registry: RunRegistry<MutationProgressEvent>,
    /// Copies this process is making or using, which the startup sweep leaves alone.
    copies_in_use: Arc<Mutex<HashSet<Uuid>>>,
    pub deps: MutationTestingDeps,
}

impl Default for MutationState {
    fn default() -> Self {
        Self {
            registry: RunRegistry::new(RunRegistryOptions {
                history_cap: 1_000,
                follower_queue_cap: 2_000,
                keep_finished: Duration::ZERO,
                one_run_per_key: false,
            }),
            copies_in_use: Arc::default(),
            deps: MutationTestingDeps::default(),
        }
    }
}

impl MutationState {
    pub fn copies_in_use(&self) -> HashSet<Uuid> {
        self.copies().clone()
    }

    /// Marks a copy as being made or used here, so the sweep leaves it alone,
    /// or clears the mark.
    pub fn mark_copy_in_use(&self, id: Uuid, in_use: bool) {
        if in_use {
            self.copies().insert(id);
        } else {
            self.copies().remove(&id);
        }
    }

    fn copies(&self) -> std::sync::MutexGuard<'_, HashSet<Uuid>> {
        self.copies_in_use.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl super::state::State {
    /// The same state with mutation testing run by `deps`. For tests.
    pub fn with_mutation_deps(mut self, deps: MutationTestingDeps) -> Self {
        self.mutation.deps = deps;
        self
    }
}

/// One start at a time per PR, so two clicks can't both find nothing running.
static START_LOCK: LazyLock<KeyedLock> = LazyLock::new(KeyedLock::new);

const READ_ONLY_TOOLS: [&str; 3] = ["Read(./**)", "Grep(./**)", "Glob(./**)"];
const NO_ACTION_TOOLS: [&str; 5] = ["Bash", "Edit", "Write", "NotebookEdit", "Task"];
const PLANNING_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const EXPLANATION_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const MAX_ERROR_CHARS: usize = 2_000;

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct MutationRunRow {
    pub id: Uuid,
    pub workspace_id: Uuid,
    pub pr_id: Uuid,
    pub ref_key: String,
    pub head_sha: String,
    pub status: String,
    pub phase: String,
    pub instance: String,
    pub settings: Value,
    pub pid: Option<i32>,
    pub pid_started_at: Option<String>,
    pub plan_run_id: Option<Uuid>,
    pub explain_run_id: Option<Uuid>,
    pub plan: Option<Value>,
    pub execution: Option<Value>,
    pub summary: Option<Value>,
    pub findings: Option<Value>,
    pub error: Option<String>,
    pub cost_usd: Option<f64>,
    pub started_at: Timestamp,
    pub finished_at: Option<Timestamp>,
}

const RUN_COLUMNS: &str = "id, workspace_id, pr_id, ref_key, head_sha, status, phase, instance, \
     settings, pid, pid_started_at, plan_run_id, explain_run_id, plan, execution, summary, \
     findings, error, cost_usd, started_at, finished_at";

async fn latest_run(db: &PgPool, pr_id: Uuid) -> ReviewResult<Option<MutationRunRow>> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {RUN_COLUMNS} FROM mutation_runs WHERE pr_id = $1 ORDER BY started_at DESC LIMIT 1"
    )))
    .bind(pr_id)
    .fetch_optional(db)
    .await?)
}

/// The PR's latest pass, whether it ran against the current head, and whether
/// one can start.
pub async fn get_mutation_testing(
    state: &AppState,
    workspace_id: Uuid,
    pr_id: Uuid,
) -> ReviewResult<Value> {
    let db = state.db.pool()?;
    let pr = get_review_pr(db, workspace_id, pr_id).await?;
    let run = latest_run(db, pr.id).await?;
    let blocked = mutation_testing_gate(GatedPr::from(&pr), false).err();
    let run = match run {
        Some(run) => {
            let mut body = json!(run);
            body["isCurrentHead"] = json!(pr.head_sha.as_deref() == Some(run.head_sha.as_str()));
            body["live"] = json!(
                state
                    .review_workspaces
                    .mutation
                    .registry
                    .is_live(&run.id.to_string())
            );
            body
        }
        None => Value::Null,
    };
    Ok(json!({
        "run": run,
        "headSha": pr.head_sha,
        "blocked": blocked,
        "sandboxNotes": SANDBOX_NOTES,
    }))
}

/// The id of the PR's pass in flight, if there is one.
pub async fn running_mutation_run_id(
    db: &PgPool,
    workspace_id: Uuid,
    pr_id: Uuid,
) -> ReviewResult<Option<Uuid>> {
    let pr = get_review_pr(db, workspace_id, pr_id).await?;
    let run = latest_run(db, pr.id).await?;
    Ok(run.filter(|r| r.status == "running").map(|r| r.id))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Started {
    pub run_id: Uuid,
    pub existing: bool,
}

pub struct StartRequest {
    /// The head commit the user was looking at; nothing starts if the PR has moved.
    pub head_sha: String,
    /// The user's yes to running the tests of a PR that has no setup script.
    pub confirm_run_tests: bool,
}

fn error_text(e: &impl std::fmt::Display) -> String {
    redact_secrets(&e.to_string())
        .chars()
        .take(MAX_ERROR_CHARS)
        .collect()
}

/// What a pass needs once its row exists.
struct PassContext {
    row: MutationRunRow,
    pr: CopiedPr,
    /// Where its copy goes.
    copy_path: PathBuf,
    prompt: String,
    changed_paths: HashSet<String>,
    changed_ranges: HashMap<String, Vec<LineRange>>,
    settings: MutationTestingConfig,
    cancel: CancellationToken,
}

/// Starts a pass, or answers with the one already running for this PR. The
/// request carries the head the user was looking at, and nothing starts
/// unless it is still the PR's head. Answers once the pass is recorded;
/// copying, planning, running and explaining carry on in the background.
pub async fn start_mutation_testing(
    state: &AppState,
    workspace_id: Uuid,
    pr_id: Uuid,
    request: StartRequest,
    review_deps: Arc<dyn ReviewDeps>,
) -> ReviewResult<Started> {
    let _guard = START_LOCK.lock(&pr_id.to_string()).await;
    let db = state.db.pool()?;
    require_active_workspace(db, workspace_id).await?;
    let pr = get_review_pr(db, workspace_id, pr_id).await?;
    if let Some(latest) = latest_run(db, pr.id).await?
        && latest.status == "running"
    {
        return Ok(Started {
            run_id: latest.id,
            existing: true,
        });
    }

    let head_sha = mutation_testing_gate(GatedPr::from(&pr), request.confirm_run_tests)
        .map_err(|blocked| ReviewWorkspaceError::conflict(blocked.reason))?;
    if request.head_sha != head_sha {
        return Err(ReviewWorkspaceError::conflict(
            "the pull request has moved; look at it again",
        ));
    }
    // Held until the copy is made, so no refresh or setup can move the
    // worktree while it is read and copied.
    let Some(claim) = state
        .review_workspaces
        .progress
        .claim_run(&pr.id.to_string())
    else {
        return Err(ReviewWorkspaceError::conflict(
            "this pull request is still being updated",
        ));
    };
    // Its own task: a request dropped part way must not leave the PR claimed,
    // or a row nothing is running.
    let run_id = tokio::spawn(begin(state.clone(), pr, head_sha, review_deps, claim))
        .await
        .map_err(ReviewWorkspaceError::internal)??;
    Ok(Started {
        run_id,
        existing: false,
    })
}

/// Records the pass and leaves it going in the background.
async fn begin(
    state: AppState,
    pr: ReviewWorkspacePr,
    head_sha: String,
    review_deps: Arc<dyn ReviewDeps>,
    claim: RunHandle,
) -> ReviewResult<Uuid> {
    // A panic must release the claim too, or the PR stays locked.
    let prepared =
        caught(async { Ok(prepare_pass(&state, &pr, &head_sha, review_deps.as_ref()).await) })
            .await
            .unwrap_or_else(|panicked| Err(ReviewWorkspaceError::internal(panicked)));
    let ctx = match prepared {
        Ok(ctx) => ctx,
        Err(e) => {
            claim.finish();
            return Err(e);
        }
    };
    let run_id = ctx.row.id;
    tokio::spawn(run_pass(state, ctx, claim));
    Ok(run_id)
}

/// Reads the PR's changes and records the pass.
async fn prepare_pass(
    state: &AppState,
    pr: &ReviewWorkspacePr,
    head_sha: &str,
    review_deps: &dyn ReviewDeps,
) -> ReviewResult<PassContext> {
    let db = state.db.pool()?;
    let mutation = &state.review_workspaces.mutation;
    let root = state.workspaces.root();
    let settings = match &mutation.deps.config {
        Some(config) => config.clone(),
        None => get_mutation_testing_config(&state.settings)
            .await
            .map_err(ReviewWorkspaceError::internal)?,
    };
    let read = review_changed_files(state, pr.workspace_id, pr.id, review_deps).await?;
    let clone_path = review_clone_path(root, &pr.pr_ref)?;
    let ranges = changed_ranges(
        review_deps.git(&ReviewGitOptions::default()).local.as_ref(),
        &clone_path,
        &read.merge_base_sha,
        head_sha,
    )
    .await;
    let changed_paths: HashSet<String> = read
        .files
        .iter()
        .filter(|f| f.status != ChangeStatus::Deleted)
        .map(|f| f.path.clone())
        .collect();
    let prompt = build_planning_prompt(&PlanningPromptInput {
        head_sha,
        max_mutants: settings.max_mutants,
        setup_ran: pr.setup_status.as_deref() == Some("succeeded"),
        files: &changed_file_listing(&read.files, &ranges),
    });
    // Started at this process's clock rather than the database's, so the
    // startup sweep compares it with this process's own boot time.
    let row: MutationRunRow = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "INSERT INTO mutation_runs (workspace_id, pr_id, ref_key, head_sha, instance, settings, started_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING {RUN_COLUMNS}"
    )))
    .bind(pr.workspace_id)
    .bind(pr.id)
    .bind(&pr.ref_key)
    .bind(head_sha)
    .bind(&state.instance.name)
    .bind(json!(settings))
    .bind(Utc::now())
    .fetch_one(db)
    .await?;
    let cancel = mutation
        .registry
        .start(&row.id.to_string())
        .map_err(ReviewWorkspaceError::internal)?;
    let pr = CopiedPr::from(pr);
    let copy_path = mutant_copy_path(root, &pr, row.id);
    Ok(PassContext {
        row,
        pr,
        copy_path,
        prompt,
        changed_paths,
        changed_ranges: ranges,
        settings,
        cancel,
    })
}

/// Loopback ports of this app's own services. The session listener's is
/// picked by the system, so it is inside the ephemeral range the sandbox
/// opens; the others are outside it unless configured into it.
pub fn local_service_ports(state: &AppState) -> Vec<u16> {
    let mut ports = vec![state.config.server.bind.port()];
    ports.extend(state.session_port.get());
    if let Ok(pool) = state.db.pool() {
        ports.push(pool.connect_options().get_port());
    }
    ports.retain(|port| *port > 0);
    ports
}

/// Writes to the pass's row. Errors are logged: the pass carries on, and its
/// final write says how it ended.
async fn update_row(db: &PgPool, id: Uuid, set: &str, values: Vec<Value>) {
    let mut query = sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE mutation_runs SET {set} WHERE id = $1"
    )))
    .bind(id);
    for value in values {
        query = query.bind(value);
    }
    if let Err(e) = query.execute(db).await {
        tracing::error!("[mutation-testing] could not update run {id}: {e}");
    }
}

/// One headless Claude Code run inside a pass: started with the pass's id on
/// it, its events forwarded, and cancelled with the pass.
async fn agent_step(
    state: &AppState,
    ctx: &PassContext,
    phase: MutationPhase,
    options: ClaudeRunOptions,
) -> Result<AgentRunOutcome, String> {
    let mutation = &state.review_workspaces.mutation;
    let key = ctx.row.id.to_string();
    let handle = start_claude_run(state, options, mutation.deps.run.clone()).await?;
    if let Ok(db) = state.db.pool() {
        let column = if phase == MutationPhase::Planning {
            "plan_run_id"
        } else {
            "explain_run_id"
        };
        update_row(
            db,
            ctx.row.id,
            &format!("{column} = ($2 #>> '{{}}')::uuid"),
            vec![json!(handle.id)],
        )
        .await;
    }
    mutation.registry.emit(
        &key,
        MutationProgressEvent::Phase {
            phase,
            agent_run_id: Some(handle.id),
        },
    );
    let agents = state.agent_runs.registry.clone();
    let follower = agents.follow(&handle.id.to_string()).map(|mut rx| {
        let registry = mutation.registry.clone();
        let key = key.clone();
        tokio::spawn(async move {
            while let Some(event) = rx.recv().await {
                if matches!(
                    event,
                    AgentRunEvent::Status { .. }
                        | AgentRunEvent::Tool { .. }
                        | AgentRunEvent::Subagent { .. }
                ) {
                    registry.emit(&key, MutationProgressEvent::Agent { phase, event });
                }
            }
        })
    });
    let mut done = handle.done;
    let outcome = tokio::select! {
        outcome = &mut done => outcome,
        _ = ctx.cancel.cancelled() => {
            agents.cancel(&handle.id.to_string());
            done.await
        }
    };
    if let Some(follower) = follower {
        follower.abort();
    }
    outcome.map_err(|e| format!("the run stopped unexpectedly: {e}"))
}

fn agent_policy(model: Option<String>, max_turns: u32, instructions: &str) -> RunPolicy {
    RunPolicy {
        allowed_tools: READ_ONLY_TOOLS.iter().map(|s| s.to_string()).collect(),
        disallowed_tools: NO_ACTION_TOOLS.iter().map(|s| s.to_string()).collect(),
        append_system_prompt: Some(instructions.to_string()),
        model,
        max_turns: Some(max_turns),
        ..RunPolicy::default()
    }
}

fn plan_spec() -> OutputSpec {
    OutputSpec::new(
        yarvis_llm::schema::input_schema::<MutationPlan>(),
        parse_plan,
    )
}

fn explanation_spec() -> OutputSpec {
    OutputSpec::new(
        yarvis_llm::schema::input_schema::<Explanation>(),
        parse_explanation,
    )
}

/// How a pass ended, written to its row.
struct PassEnd {
    status: &'static str,
    error: Option<String>,
    findings: Option<Vec<MutationFinding>>,
    notes: Vec<String>,
}

async fn run_pass(state: AppState, ctx: PassContext, claim: RunHandle) {
    let mutation = state.review_workspaces.mutation.clone();
    let key = ctx.row.id.to_string();
    let cost = Arc::new(Mutex::new(0.0f64));
    let latest: Arc<Mutex<Option<MutationExecution>>> = Arc::default();

    mutation.mark_copy_in_use(ctx.row.id, true);
    claim.log("Copying the checkout for mutation testing");
    let copying = create_mutant_copy(
        state.workspaces.root(),
        &ctx.pr,
        ctx.row.id,
        &ctx.row.head_sha,
        &mutation.deps.copy,
    );
    // Dropping the copying kills its `cp`.
    let copied = tokio::select! {
        copied = caught(copying) => copied,
        () = ctx.cancel.cancelled() => Err("stopped".into()),
    };
    claim.finish();
    let ended = match copied {
        Ok(_) => caught(async { Ok(plan_and_run(&state, &ctx, &cost, &latest).await) })
            .await
            // The outer error is a panic; the pass's own is inside.
            .unwrap_or_else(|panicked| Err((panicked, Vec::new()))),
        Err(e) => Err((e, Vec::new())),
    };
    let end = match ended {
        Ok(end) => end,
        Err((e, notes)) => {
            if ctx.cancel.is_cancelled() {
                PassEnd {
                    status: "cancelled",
                    error: None,
                    findings: None,
                    notes,
                }
            } else {
                let message = error_text(&e);
                mutation.registry.emit(
                    &key,
                    MutationProgressEvent::Error {
                        message: message.clone(),
                    },
                );
                PassEnd {
                    status: "failed",
                    error: Some(message),
                    findings: None,
                    notes,
                }
            }
        }
    };

    let execution = latest.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let summary: Option<MutationSummary> = execution.as_ref().map(|execution| {
        let mut summary = summarize(execution);
        summary.notes.extend(end.notes.iter().cloned());
        summary
    });
    let total_cost = *cost.lock().unwrap_or_else(|e| e.into_inner());
    match state.db.pool() {
        Ok(db) => {
            let result = sqlx::query(
                "UPDATE mutation_runs SET status = $2, phase = 'done', execution = $3, summary = $4, \
                 findings = $5, error = $6, cost_usd = $7, finished_at = now() WHERE id = $1",
            )
            .bind(ctx.row.id)
            .bind(end.status)
            .bind(execution.as_ref().map(|e| json!(e)))
            .bind(summary.as_ref().map(|s| json!(s)))
            .bind(end.findings.as_ref().map(|f| json!(f)))
            .bind(&end.error)
            .bind(total_cost)
            .execute(db)
            .await;
            if let Err(e) = result {
                tracing::error!(
                    "[mutation-testing] could not record the end of run {}: {e}",
                    ctx.row.id
                );
            }
        }
        Err(e) => tracing::error!(
            "[mutation-testing] could not record the end of run {}: {e}",
            ctx.row.id
        ),
    }
    mutation.registry.emit(
        &key,
        MutationProgressEvent::Done {
            status: end.status.into(),
        },
    );
    mutation.registry.finish(&key);
    if let Err(e) = remove_mutant_copy(
        state.workspaces.root(),
        ctx.row.workspace_id,
        &ctx.copy_path,
    )
    .await
    {
        tracing::error!(
            "[mutation-testing] could not remove {}: {e}",
            ctx.copy_path.display()
        );
    }
    mutation.mark_copy_in_use(ctx.row.id, false);
}

type PassFailure = (String, Vec<String>);

/// Plans, runs and explains. Errs with what went wrong and the notes gathered
/// so far, which often explain it.
async fn plan_and_run(
    state: &AppState,
    ctx: &PassContext,
    cost: &Arc<Mutex<f64>>,
    latest: &Arc<Mutex<Option<MutationExecution>>>,
) -> Result<PassEnd, PassFailure> {
    let mutation = state.review_workspaces.mutation.clone();
    let db = state
        .db
        .pool()
        .map_err(|e| (e.to_string(), Vec::new()))?
        .clone();
    let row = &ctx.row;
    let settings = &ctx.settings;
    let mut notes: Vec<String> = Vec::new();
    let add_cost = |outcome: &AgentRunOutcome| {
        *cost.lock().unwrap_or_else(|e| e.into_inner()) += outcome.cost_usd.unwrap_or(0.0);
    };
    let total_cost = || *cost.lock().unwrap_or_else(|e| e.into_inner());
    let cancelled = |notes: Vec<String>| PassEnd {
        status: "cancelled",
        error: None,
        findings: None,
        notes,
    };
    let meta = json!({ "mutationRunId": row.id, "prId": row.pr_id, "headSha": row.head_sha });
    let target_key = format!("{}@{}", row.ref_key, row.head_sha);
    let cwd = ctx.copy_path.to_string_lossy().into_owned();

    let planned = agent_step(
        state,
        ctx,
        MutationPhase::Planning,
        ClaudeRunOptions {
            kind: "mutation-plan".into(),
            target_key: target_key.clone(),
            cwd: cwd.clone(),
            prompt: ctx.prompt.clone(),
            policy: agent_policy(settings.planning_model.clone(), 60, PLANNING_INSTRUCTIONS),
            output: Some(plan_spec()),
            finish_output: None,
            plugins: Vec::new(),
            timeout: PLANNING_TIMEOUT,
            meta: meta.clone(),
        },
    )
    .await
    .map_err(|e| (e, Vec::new()))?;
    add_cost(&planned);
    if planned.status == AgentRunFinalStatus::Cancelled || ctx.cancel.is_cancelled() {
        return Ok(cancelled(notes));
    }
    let plan: MutationPlan = match (&planned.status, &planned.output) {
        (AgentRunFinalStatus::Succeeded, Some(output)) => serde_json::from_value(output.clone())
            .map_err(|e| (format!("planning failed: {e}"), Vec::new()))?,
        _ => {
            let why = planned.error.clone().unwrap_or_else(|| "no plan".into());
            return Err((format!("planning failed: {why}"), Vec::new()));
        }
    };
    // Kept whatever happens next: they often explain why it went wrong.
    if !plan.notes.trim().is_empty() {
        notes.push(format!("Planner: {}", plan.notes.trim()));
    }
    update_row(
        &db,
        row.id,
        "plan = $2, cost_usd = ($3 #>> '{}')::double precision",
        vec![json!(plan), json!(total_cost())],
    )
    .await;

    let on_event: OnEvent = {
        let registry = mutation.registry.clone();
        let db = db.clone();
        let key = row.id.to_string();
        let id = row.id;
        Arc::new(move |event| match event {
            ExecutionEvent::Phase(phase) => {
                let phase = match phase {
                    super::mutation_executor::ExecutionPhase::Baseline => MutationPhase::Baseline,
                    super::mutation_executor::ExecutionPhase::Control => MutationPhase::Control,
                    super::mutation_executor::ExecutionPhase::Mutants => MutationPhase::Mutants,
                };
                registry.emit(
                    &key,
                    MutationProgressEvent::Phase {
                        phase,
                        agent_run_id: None,
                    },
                );
                let db = db.clone();
                // Spawned, so it can land after the pass's final write: only a
                // running pass takes it, or a finished pass would lose `done`.
                tokio::spawn(async move {
                    update_row(
                        &db,
                        id,
                        "phase = CASE WHEN status = 'running' THEN $2 #>> '{}' ELSE phase END",
                        vec![json!(phase.as_str())],
                    )
                    .await;
                });
            }
            ExecutionEvent::Baseline(result) => {
                registry.emit(&key, MutationProgressEvent::Baseline { result });
            }
            ExecutionEvent::Mutant {
                result,
                index,
                total,
                control,
            } => registry.emit(
                &key,
                MutationProgressEvent::Mutant {
                    result,
                    index,
                    total,
                    control,
                },
            ),
        })
    };
    let on_update: OnUpdate = {
        let db = db.clone();
        let latest = latest.clone();
        let id = row.id;
        Arc::new(move |execution: MutationExecution| {
            let db = db.clone();
            let summary = summarize(&execution);
            let stored = json!(execution);
            *latest.lock().unwrap_or_else(|e| e.into_inner()) = Some(execution);
            Box::pin(async move {
                update_row(
                    &db,
                    id,
                    "execution = $2, summary = $3",
                    vec![stored, json!(summary)],
                )
                .await;
            })
        })
    };
    let on_spawn: OnSpawn = {
        let db = db.clone();
        let id = row.id;
        Arc::new(move |pgid| {
            tokio::spawn(record_process(db.clone(), id, pgid));
        })
    };
    let execution = execute_mutation_plan(
        ExecutionInput {
            copy_root: ctx.copy_path.clone(),
            plan: plan.clone(),
            allowed: AllowedCommands::TestRunners,
            changed_paths: ctx.changed_paths.clone(),
            changed_ranges: Some(ctx.changed_ranges.clone()),
            max_mutants: settings.max_mutants as usize,
            timeout_cap: Duration::from_secs(settings.test_timeout_cap_seconds),
            cancel: ctx.cancel.clone(),
            sandbox: SandboxPaths {
                workspaces_root: state.workspaces.root().to_path_buf(),
                extra_blocked_ports: local_service_ports(state),
                ..SandboxPaths::default()
            },
            on_event,
            on_update,
            on_spawn: Some(on_spawn),
        },
        mutation.deps.exec.clone(),
    )
    .await
    .map_err(|e| (e.to_string(), notes.clone()))?;
    *latest.lock().unwrap_or_else(|e| e.into_inner()) = Some(execution.clone());
    if ctx.cancel.is_cancelled() {
        return Ok(cancelled(notes));
    }

    let survivors: Vec<_> = execution
        .mutants
        .iter()
        .filter(|m| m.outcome == MutantOutcome::Survived)
        .cloned()
        .collect();
    if survivors.is_empty() {
        return Ok(PassEnd {
            status: "succeeded",
            error: None,
            findings: Some(Vec::new()),
            notes,
        });
    }
    let commands: HashMap<String, Vec<String>> = plan
        .test_commands
        .iter()
        .map(|c| (c.id.clone(), c.argv.clone()))
        .collect();
    let explained = agent_step(
        state,
        ctx,
        MutationPhase::Explaining,
        ClaudeRunOptions {
            kind: "mutation-explain".into(),
            target_key,
            cwd,
            prompt: build_explanation_prompt(&survivors, &commands),
            policy: agent_policy(
                settings.explanation_model.clone(),
                30,
                EXPLANATION_INSTRUCTIONS,
            ),
            output: Some(explanation_spec()),
            finish_output: None,
            plugins: Vec::new(),
            timeout: EXPLANATION_TIMEOUT,
            meta,
        },
    )
    .await
    .map_err(|e| (e, notes.clone()))?;
    add_cost(&explained);
    if explained.status == AgentRunFinalStatus::Cancelled || ctx.cancel.is_cancelled() {
        return Ok(cancelled(notes));
    }
    let answer = (explained.status == AgentRunFinalStatus::Succeeded)
        .then_some(explained.output.as_ref())
        .flatten()
        .and_then(|output| serde_json::from_value::<Explanation>(output.clone()).ok());
    let findings = match answer {
        Some(answer) => Some(attach_findings(answer, &survivors)),
        None => {
            let why = explained
                .error
                .clone()
                .unwrap_or_else(|| "no answer".into());
            notes.push(format!("The survivors couldn't be explained: {why}"));
            None
        }
    };
    Ok(PassEnd {
        status: "succeeded",
        error: None,
        findings,
        notes,
    })
}

/// Fails the passes this instance left `running` when it last stopped. Their
/// Claude Code runs are swept as agent runs; their copies by the copy sweep,
/// which runs after this.
pub async fn fail_interrupted_mutation_runs(
    db: &PgPool,
    instance: &str,
    started_before: DateTime<Utc>,
) -> Result<usize, sqlx::Error> {
    let rows: Vec<(Uuid, Option<i32>, Option<String>)> = sqlx::query_as(
        "UPDATE mutation_runs SET status = 'failed', phase = 'done', \
         error = 'interrupted: Yarvis stopped while this run was in progress', finished_at = now() \
         WHERE status = 'running' AND instance = $1 AND started_at < $2 \
         RETURNING id, pid, pid_started_at",
    )
    .bind(instance)
    .bind(started_before)
    .fetch_all(db)
    .await?;
    for (id, pid, pid_started_at) in &rows {
        let Some(pid) = pid else { continue };
        if kill_leftover_group(*pid, pid_started_at.as_deref()).await {
            tracing::info!("[mutation-testing] killed what interrupted run {id} left running");
        }
    }
    Ok(rows.len())
}

/// Marks runs a crashed process left running as failed. Returns how many.
pub async fn fail_interrupted_runs(
    state: &AppState,
    booted_at: DateTime<Utc>,
) -> Result<usize, String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    fail_interrupted_mutation_runs(db, &state.instance.name, booted_at)
        .await
        .map_err(|e| e.to_string())
}

/// Records the test command running now, so a sweep after a crash can kill
/// its group. Best effort: the command is usually over before it matters.
async fn record_process(db: PgPool, id: Uuid, pgid: i32) {
    let started = match process_start_time(pgid).await {
        Ok(started) => started,
        Err(e) => {
            tracing::error!("[mutation-testing] could not record the process of run {id}: {e}");
            return;
        }
    };
    let result =
        sqlx::query("UPDATE mutation_runs SET pid = $2, pid_started_at = $3 WHERE id = $1")
            .bind(id)
            .bind(pgid)
            .bind(started)
            .execute(&db)
            .await;
    if let Err(e) = result {
        tracing::error!("[mutation-testing] could not record the process of run {id}: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn ready() -> GatedPr<'static> {
        GatedPr {
            status: "ready",
            head_sha: Some(HEAD),
            worktree_status: "ready",
            setup_consent: Some("granted"),
            setup_head_sha: Some(HEAD),
            setup_status: Some("succeeded"),
        }
    }

    #[test]
    fn runs_once_setup_succeeded_under_consent_for_the_current_head() {
        assert_eq!(mutation_testing_gate(ready(), false), Ok(HEAD.to_string()));
    }

    #[test]
    fn with_no_setup_script_runs_only_once_the_user_confirms_running_the_tests() {
        let skipped = GatedPr {
            setup_status: Some("skipped"),
            ..ready()
        };
        let blocked = mutation_testing_gate(skipped, false).unwrap_err();
        assert!(blocked.reason.contains("no setup script"));
        assert!(blocked.needs_test_confirmation);
        assert_eq!(mutation_testing_gate(skipped, true), Ok(HEAD.to_string()));
    }

    #[test]
    fn refuses_even_with_the_tests_confirmed() {
        let other = "b".repeat(40);
        let cases: Vec<(&str, GatedPr<'_>, &str)> = vec![
            (
                "a PR still cloning",
                GatedPr {
                    status: "cloning",
                    ..ready()
                },
                "is cloning",
            ),
            (
                "a PR with no head",
                GatedPr {
                    head_sha: None,
                    ..ready()
                },
                "is ready",
            ),
            (
                "a checkout in progress",
                GatedPr {
                    worktree_status: "checking-out",
                    ..ready()
                },
                "checkout is checking-out",
            ),
            (
                "a failed checkout",
                GatedPr {
                    worktree_status: "error",
                    ..ready()
                },
                "checkout is error",
            ),
            (
                "no answer to the consent prompt",
                GatedPr {
                    setup_consent: None,
                    ..ready()
                },
                "consent",
            ),
            (
                "declined consent",
                GatedPr {
                    setup_consent: Some("declined"),
                    ..ready()
                },
                "consent",
            ),
            (
                "consent for an earlier head",
                GatedPr {
                    setup_head_sha: Some(&other),
                    ..ready()
                },
                "earlier commit",
            ),
            (
                "consent recorded without a head",
                GatedPr {
                    setup_head_sha: None,
                    ..ready()
                },
                "earlier commit",
            ),
            (
                "setup still running",
                GatedPr {
                    setup_status: Some("running"),
                    ..ready()
                },
                "still running",
            ),
            (
                "failed setup",
                GatedPr {
                    setup_status: Some("failed"),
                    ..ready()
                },
                "setup failed",
            ),
            (
                "setup that never ran",
                GatedPr {
                    setup_status: None,
                    ..ready()
                },
                "hasn't run",
            ),
        ];
        for (what, pr, reason) in cases {
            let blocked = mutation_testing_gate(pr, true).unwrap_err();
            assert!(
                blocked.reason.contains(reason),
                "{what}: {}",
                blocked.reason
            );
        }
    }

    /// The start route spawns the pass, so both futures must be Send.
    /// Type-checked, never called.
    #[allow(dead_code)]
    fn a_pass_can_run_on_another_thread(
        state: &AppState,
        ctx: PassContext,
        claim: RunHandle,
        review: Arc<dyn ReviewDeps>,
    ) {
        fn assert_send<T: Send>(_: T) {}
        assert_send(start_mutation_testing(
            state,
            Uuid::nil(),
            Uuid::nil(),
            StartRequest {
                head_sha: String::new(),
                confirm_run_tests: false,
            },
            review,
        ));
        assert_send(run_pass(state.clone(), ctx, claim));
    }
}
