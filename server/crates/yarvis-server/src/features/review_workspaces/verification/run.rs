//! Starting a review PR's report sections: one fan-out run per section, each
//! with a context folder of its own that goes when the run ends.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex};

use async_trait::async_trait;
use serde::Serialize;
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use tokio::sync::OnceCell;
use tokio::task::JoinHandle;
use uuid::Uuid;
use yarvis_agent_cli::AgentRunFinalStatus;
use yarvis_agent_cli::args::RunPolicy;
use yarvis_agent_cli::claude_cli::ClaudeEffort as CliEffort;
use yarvis_agent_cli::plugins::PluginName;

use crate::AppState;
use crate::features::agent_runs::service::{
    AfterAnswer, FanOutBackend, FanOutRunOptions, FollowUp, LastPart, OutputSpec, PartOwn, Recheck,
    RunActivity, RunDeps, RunPart, record_finished_run, start_claude_fan_out_run,
};
use crate::features::core::{Core, HarnessRunEnv};
use crate::features::fencing::{keeping_nonces, nonces_made};
use crate::features::lib::keyed_lock::KeyedLock;
use crate::features::pr::graph::{LineRange, changed_line_ranges};
use crate::features::pr::models::{
    RunChoice, VerificationModel, VerificationRunConfig, get_verification_run_config,
};
use crate::features::pr::source::pr_source_for;
use crate::features::pr::tickets::{LinkedTickets, TicketedPr, read_pr_tickets};
use crate::features::pr::types::{PrDetail, PrRef};
use crate::features::review_workspaces::agent_context::{
    VERIFICATION_CONTEXT_DIR_PREFIX, VERIFICATION_RUN_TIMEOUT,
};
use crate::features::review_workspaces::checklist::{
    DRAFT_KEY, ReplayRuns, earlier_runs, first_pass_at_head, first_pass_in_replay,
    has_agent_in_replay, has_agent_on_pr,
};
use crate::features::review_workspaces::coverage::{
    LANE_CHECKS, ReadVolume, StoredCoverage, Where, coverage_of, safe_coverage, unread_items,
};
use crate::features::review_workspaces::not_needed::{SectionSigns, all_read};
use crate::features::review_workspaces::patch_files::{
    GroupItem, PatchIndexEntry, PatchRead, PatchSource, PatchText, ReadingGroup, WriteOptions,
    group_file, write_patch_files,
};
use crate::features::review_workspaces::repo_commands::{
    CommandRequest, CommandsRun, run_repo_commands,
};
use crate::features::review_workspaces::repo_instructions::{
    InstructionsPr, REPO_INSTRUCTIONS_DIR, RepoInstructionsError, write_repo_instructions,
};
use crate::features::review_workspaces::service::{
    ReviewDeps, ReviewResult, ReviewWorkspaceError, ReviewWorkspacePr,
    assert_worktree_in_workspace, get_review_pr, ready_from, review_changed_submodules,
    review_patch_sources, safe_message,
};
use crate::features::review_workspaces::test_commands::AllowedCommands;
use crate::features::review_workspaces::triage::TriageRun;
use crate::features::review_workspaces::tripwires::{
    ChangedFile, TripwireCollector, tripwires_file,
};
use crate::harness::{BUILTIN_HARNESS_ID, HarnessKind};
use crate::pty::hmac_sha256_hex;

use super::answer::MAX_REPO_COMMANDS;
use super::blind_side::BlindSide;
use super::citations::Citations;
use super::ledger::{LEDGER_FILE, Ledger};
use super::material::{PrStory, TICKET_SECTIONS, VerificationInput, build_verification_material};
use super::prevention::PreventionRun;
use super::report::{
    ReportAudit, ReportLimits, UNREAD_KEY, check_section_answer, combine_section_answers,
    findings_key, is_grouped, mark_changed_steps, parse_report, report_schema,
    section_answer_schema, with_command_results,
};
use super::reuse::{Earlier, LookedAt, Places, REUSE_VERSION, given};
use super::second_opinion::{self, FINDINGS_FILE, FirstPass, RanOn};
use super::{
    REPLAY_RUN_KIND, REPORT_SECTIONS, RUN_FORMAT, RepoVerificationSettings, ReportSection,
    VERIFICATION_RUN_KIND, normalize_sections, repo_section_refusal, repo_verification_settings,
    run_sections, section_parts, section_run_choice, without_story,
};

/// Read-only tools: the agents read the checkout and the context, and nothing
/// else. Each process is one agent's whole job, so it delegates nothing.
pub(super) const ALLOWED_TOOLS: [&str; 3] = ["Read", "Grep", "Glob"];
pub(super) const DISALLOWED_TOOLS: [&str; 9] = [
    "Bash",
    "Write",
    "Edit",
    "NotebookEdit",
    "WebFetch",
    "WebSearch",
    "Agent",
    "Task",
    "Skill",
];
/// A runaway guard on one agent's turns, not a throttle: an agent reads its
/// group in pages of 800 lines, a few patches a turn, and a run that runs out
/// of turns has nothing to show for them. The run's timeout bounds it too.
pub(super) const MAX_TURNS: u32 = 150;

/// The file the user's `verify` playbook is written to, in a playbook check's context.
const PLAYBOOK_FILE: &str = "playbook.md";

/// The instance a replay's runs are recorded under. Never an app's name, so an
/// app starting up doesn't fail the runs of a replay still going.
pub const REPLAY_INSTANCE: &str = "review-replay";

/// One check-and-start at a time per PR, so two clicks can't start a check twice.
pub(super) static PR_LOCK: LazyLock<KeyedLock> = LazyLock::new(KeyedLock::new);

/// The PR at one commit: what a report was made against.
pub fn target_key_for(ref_key: &str, head_sha: &str) -> String {
    format!("{ref_key}@{head_sha}")
}

/// What a verification run needs from outside: the provider, the tickets, the
/// settings and the harness. Behind a trait so tests can fake them.
#[async_trait]
pub trait VerificationDeps: Send + Sync {
    /// The PR's description, checks and threads from its provider.
    async fn load_detail(&self, pr_ref: &PrRef) -> Result<PrDetail, String>;
    /// The PR's tickets: those the reviewer `named`, then those the PR links.
    async fn load_tickets(
        &self,
        pr_ref: &PrRef,
        pr: &TicketedPr,
        named: &[String],
    ) -> Result<LinkedTickets, String>;
    async fn settings(&self) -> Result<VerificationRunConfig, String>;
    /// A saved harness's kind, program and environment, from the core.
    async fn harness_run_env(&self, harness: &str) -> Result<HarnessRunEnv, String>;
    /// What the PR's registered repo allows and runs by default.
    async fn repo_settings(
        &self,
        db: &PgPool,
        pr_ref: &PrRef,
    ) -> sqlx::Result<RepoVerificationSettings> {
        repo_verification_settings(db, pr_ref).await
    }
    /// Passed to the fan-out run; tests swap in a fake `claude`.
    fn run_deps(&self) -> RunDeps {
        RunDeps::default()
    }
}

/// The real provider, settings and core.
pub struct DefaultVerificationDeps {
    pub state: AppState,
}

#[async_trait]
impl VerificationDeps for DefaultVerificationDeps {
    async fn load_detail(&self, pr_ref: &PrRef) -> Result<PrDetail, String> {
        let source = pr_source_for(&self.state, pr_ref).await?;
        source.detail().await.map_err(|e| safe_message(&e))
    }

    async fn load_tickets(
        &self,
        pr_ref: &PrRef,
        pr: &TicketedPr,
        named: &[String],
    ) -> Result<LinkedTickets, String> {
        read_pr_tickets(&self.state, pr_ref, pr, named).await
    }

    async fn settings(&self) -> Result<VerificationRunConfig, String> {
        get_verification_run_config(&self.state.settings)
            .await
            .map_err(|e| e.to_string())
    }

    async fn harness_run_env(&self, harness: &str) -> Result<HarnessRunEnv, String> {
        Core::new(&self.state)
            .harness_run_env(harness)
            .await
            .map_err(|e| e.to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartedCheck {
    pub section: ReportSection,
    pub run_id: Uuid,
    /// True when nothing new started: a run writing this section was already going, or its
    /// last result is shown again.
    pub existing: bool,
    /// Its last result still holds, since nothing it read has changed.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub reused: bool,
    /// The rules answered, so there is nothing for a second opinion to judge.
    #[serde(skip)]
    pub not_needed: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FailedCheck {
    pub section: ReportSection,
    pub error: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct StartedVerification {
    /// One per section that started or joined a run, or whose last result still holds, in
    /// report order.
    pub runs: Vec<StartedCheck>,
    /// Sections whose run couldn't start. The others still run, so a failure
    /// part way through doesn't leave runs going that nobody follows.
    pub failed: Vec<FailedCheck>,
}

#[derive(Debug, Clone, Default)]
pub struct StartVerificationOptions {
    pub sections: Option<Vec<ReportSection>>,
    /// Tickets the reviewer named for the change map and claims, as keys or links.
    pub named_tickets: Vec<String>,
    /// A model or effort for every section this call starts, over the user's settings.
    /// The second opinion keeps its own.
    pub choice: RunChoice,
    /// The harness every section this call starts runs with, over the user's setting.
    /// The second opinion keeps its own.
    pub harness: Option<String>,
    /// The user asked for this run, rather than review prep starting it.
    pub user_asked: bool,
    /// Run even where nothing the section read has changed since its last result.
    pub fresh: bool,
    /// Fields added to each run's meta, for a caller that finds its runs by them.
    pub meta: Map<String, Value>,
    /// What the second opinion judges, for a caller whose runs aren't all under
    /// the PR's key. Left out, the PR's own results at its head.
    pub first_pass: Option<FirstPass>,
}

/// The PR's head, once its checkout is ready for agents to read.
pub fn require_checkout(root: &Path, pr: &ReviewWorkspacePr) -> ReviewResult<String> {
    let head = pr
        .head_sha
        .clone()
        .filter(|_| pr.status == "ready" && pr.worktree_status == "ready");
    let Some(head) = head else {
        let state = if pr.status != "ready" {
            &pr.status
        } else {
            &pr.worktree_status
        };
        return Err(ReviewWorkspaceError::conflict(format!(
            "the checkout is {state}, not ready"
        )));
    };
    assert_worktree_in_workspace(root, pr)?;
    Ok(head)
}

/// The PR's running verification runs, by the sections they write.
pub(super) async fn running_sections(
    db: &PgPool,
    ref_key: &str,
) -> sqlx::Result<Vec<(ReportSection, Uuid)>> {
    let rows: Vec<(Uuid, Value)> = sqlx::query_as(
        "SELECT id, meta FROM agent_runs WHERE kind = $1 AND status = 'running' \
         AND meta->>'refKey' = $2 ORDER BY started_at DESC",
    )
    .bind(VERIFICATION_RUN_KIND)
    .bind(ref_key)
    .fetch_all(db)
    .await?;
    let mut running: Vec<(ReportSection, Uuid)> = Vec::new();
    for (id, meta) in rows {
        for section in run_sections(&meta) {
            if !running.iter().any(|(s, _)| *s == section) {
                running.push((section, id));
            }
        }
    }
    Ok(running)
}

/// A harness a section runs with.
#[derive(Clone)]
pub(super) struct RunHarness {
    pub id: String,
    pub kind: HarnessKind,
    pub deps: RunDeps,
}

/// What tells a harness from an earlier setup of it. Its environment can hold secrets, so only a
/// hash under this server's own key goes in: with one set, checks run again after a restart.
fn harness_about(state: &AppState, harness: &RunHarness) -> Value {
    let RunDeps { program, env, .. } = &harness.deps;
    let env = (!env.is_empty()).then(|| {
        let key = &state.session_tokens.signing_key;
        hmac_sha256_hex(key, &format!("review-harness:{}", json!(env)))
    });
    json!({ "id": harness.id, "kind": harness.kind, "program": program, "env": env })
}

/// The run dependencies for `harness`: the configured Claude Code build for
/// the built-in agent, or a saved harness's kind, program and environment from
/// the core, which refuses one that isn't Claude Code, OpenCode or Pi. Read
/// once for every section a call starts, since the secret store may prompt.
async fn harness_run(
    deps: &dyn VerificationDeps,
    harness: Option<&str>,
) -> ReviewResult<RunHarness> {
    let run_deps = deps.run_deps();
    let Some(harness) = harness.filter(|h| *h != BUILTIN_HARNESS_ID) else {
        return Ok(RunHarness {
            id: BUILTIN_HARNESS_ID.into(),
            kind: HarnessKind::ClaudeCode,
            deps: run_deps,
        });
    };
    let env = deps.harness_run_env(harness).await.map_err(|e| {
        ReviewWorkspaceError::bad_request(format!(
            "can't run the checks with harness \"{harness}\": {}",
            safe_message(&e)
        ))
    })?;
    Ok(RunHarness {
        id: harness.into(),
        kind: env.kind,
        deps: RunDeps {
            program: Some(env.program),
            env: env.env.into_iter().collect(),
            ..run_deps
        },
    })
}

pub(super) fn backend_of(kind: HarnessKind) -> ReviewResult<FanOutBackend> {
    match kind {
        HarnessKind::ClaudeCode => Ok(FanOutBackend::ClaudeCode),
        HarnessKind::Opencode => Ok(FanOutBackend::OpenCode),
        HarnessKind::Pi => Ok(FanOutBackend::Pi),
        HarnessKind::Custom => Err(ReviewWorkspaceError::bad_request(
            "the checks run only on a Claude Code, OpenCode or Pi harness",
        )),
    }
}

/// The model a section's run is started with: the Claude Code alias itself,
/// or the OpenCode or Pi model the harness's settings give that alias. Fails
/// when such a harness has none for it, naming what to set.
pub(super) fn harness_model(
    harness: &RunHarness,
    settings: &VerificationRunConfig,
    model: VerificationModel,
) -> ReviewResult<String> {
    let cli = match harness.kind {
        HarnessKind::ClaudeCode => return Ok(model.as_str().into()),
        HarnessKind::Opencode => "OpenCode",
        _ => "Pi",
    };
    settings
        .harness_models
        .get(&harness.id)
        .and_then(|tiers| tiers.get(&model))
        .filter(|m| !m.is_empty())
        .cloned()
        .ok_or_else(|| {
            ReviewWorkspaceError::bad_request(format!(
                "harness \"{}\" has no {cli} model for the {} tier; pick one under Settings → PR review → Review models",
                harness.id,
                model.as_str()
            ))
        })
}

/// The harness and first-pass findings the second opinion runs with.
struct SecondOpinionInputs {
    harness: RunHarness,
    first_pass: FirstPass,
}

/// What a second opinion needs to start, or why it can't: it has to be turned
/// on, and every check it judges has to be finished, with at least one result
/// at `head_sha`. `judged_running` says whether such a check is running or starting.
async fn second_opinion_inputs(
    db: &PgPool,
    deps: &dyn VerificationDeps,
    settings: &VerificationRunConfig,
    (ref_key, head_sha): (&str, &str),
    given: Option<FirstPass>,
    judged_running: bool,
) -> ReviewResult<SecondOpinionInputs> {
    if !settings.second_opinion.enabled {
        return Err(ReviewWorkspaceError::conflict(
            "the second opinion is off; turn it on under Settings → PR review",
        ));
    }
    if judged_running {
        return Err(ReviewWorkspaceError::conflict(
            "the second opinion judges the other checks' findings; run it once they have finished",
        ));
    }
    let first_pass = match given {
        Some(given) => Some(given),
        None => first_pass_at_head(db, ref_key, head_sha).await?,
    };
    let first_pass = first_pass.ok_or_else(|| {
        ReviewWorkspaceError::conflict(
            "there is nothing for a second opinion to judge; run the other checks on this commit first",
        )
    })?;
    Ok(SecondOpinionInputs {
        harness: harness_run(deps, second_opinion::harness_id(settings)).await?,
        first_pass,
    })
}

/// The PR's tickets for the sections that read them. A failure is noted, not
/// thrown: the description is still worth checking without them. Without the
/// PR's details, whether it comes from a fork is unknown, so it is treated as
/// one and no keys are taken from its title.
pub async fn tickets_for(
    deps: &dyn VerificationDeps,
    pr: &ReviewWorkspacePr,
    detail: Option<&PrDetail>,
    named: &[String],
) -> LinkedTickets {
    let ticketed = TicketedPr {
        title: detail.map_or_else(|| pr.title.clone(), |d| d.title.clone()),
        head_ref: detail.map(|d| d.head_ref.clone()).unwrap_or_default(),
        from_fork: detail.is_none_or(|d| d.from_fork),
    };
    match deps.load_tickets(&pr.pr_ref, &ticketed, named).await {
        Ok(tickets) => tickets,
        Err(e) => {
            tracing::error!("[verification] could not load tickets: {e}");
            LinkedTickets {
                tickets: vec![],
                notes: vec![format!("Couldn't read tickets: {}", safe_message(&e))],
            }
        }
    }
}

/// A claim's source as one the run was given: the title, the description, or
/// a ticket it read. Anything else, such as a key the agent made up or one
/// dressed up by injected text, reads as the description.
fn known_source(source: &str, keys: &[String]) -> String {
    if source == "title" || keys.iter().any(|k| k == source) {
        source.into()
    } else {
        "description".into()
    }
}

/// The same source, with its patch read once however many sections write it.
fn read_once(mut source: PatchSource) -> PatchSource {
    let read = source.read.clone();
    let text: Arc<OnceCell<Result<PatchText, String>>> = Arc::new(OnceCell::new());
    let cached: PatchRead = Arc::new(move || {
        let read = read.clone();
        let text = text.clone();
        Box::pin(async move {
            text.get_or_init(|| async { read().await.map_err(|e| e.to_string()) })
                .await
                .clone()
                .map_err(Into::into)
        })
    });
    source.read = cached;
    source
}

fn changed_file(source: &PatchSource) -> ChangedFile<'_> {
    ChangedFile {
        path: &source.path,
        old_path: source.old_path.as_deref(),
        status: &source.status,
        binary: source.binary,
        skim: source.skim.is_some(),
    }
}

/// What every section's run is given, loaded once for all of them.
struct RunInputs<'a> {
    state: &'a AppState,
    review_deps: &'a dyn ReviewDeps,
    choice: RunChoice,
    harness: RunHarness,
    /// Set only when the second opinion is starting.
    second_opinion: Option<SecondOpinionInputs>,
    pr: ReviewWorkspacePr,
    head_sha: String,
    sources: Vec<PatchSource>,
    detail: Option<PrDetail>,
    /// Read only when a section that needs them is starting.
    tickets: Option<LinkedTickets>,
    /// The tickets the reviewer named, kept on the run so the tab can offer them again.
    named_tickets: Vec<String>,
    user_asked: bool,
    settings: VerificationRunConfig,
    repo: RepoVerificationSettings,
    /// Fields added to each run's meta.
    meta: Map<String, Value>,
    /// Set when this is a replay, which is stored apart from the PR's report.
    replay: Option<ReplayTag>,
    /// The PR's last results. `None` for a replay, whose results are never shown again.
    earlier: Option<Earlier>,
    /// Whether to run checks again whose last result still holds.
    fresh: bool,
}

/// What a replay's runs are found by, and what it ran with.
#[derive(Debug, Clone)]
pub struct ReplayTag {
    /// The PR's row in the replay set.
    pub entry: Uuid,
    pub label: String,
    /// What the user can change between two replays besides the checks, for a comparison to name.
    pub setup: Value,
}

/// Starts a run for each picked section of a review PR's report, each on its
/// own so one can be re-run, or fail, without the others. A section that
/// already has a run going (whatever head it was started at, in any instance)
/// joins that run. Needs the worktree checked out, since the agents read the
/// files themselves. Fails only when no section started or joined a run.
///
/// The PR row is read once, inside the lock, and that one row supplies the
/// diff's head, the target key and the working directory, so they can't
/// disagree about which commit the report is for.
pub async fn start_verification(
    state: &AppState,
    workspace_id: Uuid,
    pr_id: Uuid,
    review_deps: &dyn ReviewDeps,
    deps: &dyn VerificationDeps,
    options: StartVerificationOptions,
) -> ReviewResult<StartedVerification> {
    let db = state.db.pool()?;
    // Read once for the lock key, which can't change; everything else comes
    // from the read inside.
    let first = get_review_pr(db, workspace_id, pr_id).await?;
    let _guard = PR_LOCK.lock(&first.ref_key).await;

    // Before the row, so a checkout that starts right after it is read counts.
    let checkouts = &state.review_workspaces.checkouts;
    let checkouts = checkouts.count(&first.worktree_path);
    let pr = get_review_pr(db, workspace_id, pr_id).await?;
    start_checks(state, pr, checkouts, review_deps, deps, options).await
}

/// [`start_verification`] for a checkout the caller already has, a PR's row or
/// a coding session's own commit. `checkouts` is how often its worktree had been
/// checked out before `pr` was read. The caller keeps two calls for one ref apart.
pub async fn start_checks(
    state: &AppState,
    pr: ReviewWorkspacePr,
    checkouts: u64,
    review_deps: &dyn ReviewDeps,
    deps: &dyn VerificationDeps,
    options: StartVerificationOptions,
) -> ReviewResult<StartedVerification> {
    let db = state.db.pool()?;
    let repo = deps.repo_settings(db, &pr.pr_ref).await?;
    let sections = normalize_sections(options.sections.as_deref(), &repo.default_sections);
    let with_checks = sections.iter().any(|s| second_opinion::is_judged(*s));
    let head_sha = require_checkout(state.workspaces.root(), &pr)?;
    let running = running_sections(db, &pr.ref_key).await?;
    let mut runs: Vec<StartedCheck> = Vec::new();
    let mut failed: Vec<FailedCheck> = Vec::new();
    let mut first_error: Option<ReviewWorkspaceError> = None;
    let mut to_start: Vec<ReportSection> = Vec::new();
    for section in sections {
        if let Some((_, run_id)) = running.iter().find(|(s, _)| *s == section) {
            runs.push(StartedCheck {
                section,
                run_id: *run_id,
                existing: true,
                reused: false,
                not_needed: false,
            });
        } else if let Some(refusal) = repo_section_refusal(section, &repo) {
            first_error.get_or_insert_with(|| ReviewWorkspaceError::conflict(refusal));
            failed.push(FailedCheck {
                section,
                error: refusal.into(),
            });
        } else {
            to_start.push(section);
        }
    }

    let settings = if to_start.is_empty() {
        None
    } else {
        Some(
            deps.settings()
                .await
                .map_err(ReviewWorkspaceError::internal)?,
        )
    };
    if with_checks && settings.as_ref().is_some_and(|s| s.second_opinion.enabled) {
        // It starts by itself once they have finished.
        to_start.retain(|s| *s != ReportSection::SecondOpinion);
    }
    let mut second_opinion = None;
    if let Some(settings) = &settings
        && to_start.contains(&ReportSection::SecondOpinion)
    {
        let judged_running = running
            .iter()
            .map(|(s, _)| s)
            .chain(&to_start)
            .any(|s| second_opinion::is_judged(*s));
        let key = (pr.ref_key.as_str(), head_sha.as_str());
        let given = options.first_pass.clone();
        match second_opinion_inputs(db, deps, settings, key, given, judged_running).await {
            Ok(inputs) => second_opinion = Some(inputs),
            Err(e) => {
                to_start.retain(|s| *s != ReportSection::SecondOpinion);
                failed.push(FailedCheck {
                    section: ReportSection::SecondOpinion,
                    error: safe_message(&e),
                });
                first_error.get_or_insert(e);
            }
        }
    }

    if let Some(settings) = settings.filter(|_| !to_start.is_empty()) {
        // First, so a harness that can't run fails before the provider reads.
        let harness = match &second_opinion {
            // Alone, it doesn't need the checks' harness, which may not be able to run.
            Some(second) if to_start == [ReportSection::SecondOpinion] => second.harness.clone(),
            _ => {
                // The run's pick wins over Settings.
                let harness_id = options.harness.as_deref().or(settings.harness.as_deref());
                harness_run(deps, harness_id).await?
            }
        };
        let (sources, detail) = tokio::join!(
            review_patch_sources(
                state,
                pr.clone(),
                review_deps,
                crate::features::review_workspaces::patch_files::PATCH_LIMITS.max_patch_bytes
            ),
            deps.load_detail(&pr.pr_ref)
        );
        let sources = sources?.sources;
        // The report is still worth having without the description and
        // checks; the context says they are missing so nothing reads their
        // absence as "none".
        let detail = detail
            .inspect_err(|e| tracing::error!("[verification] could not load PR details: {e}"))
            .ok();
        let tickets = if to_start.iter().any(|s| TICKET_SECTIONS.contains(s)) {
            Some(tickets_for(deps, &pr, detail.as_ref(), &options.named_tickets).await)
        } else {
            None
        };
        let results = if options.fresh {
            HashMap::new()
        } else {
            earlier_runs(db, &pr.ref_key).await?
        };
        let ready = ready_from(state, pr.clone(), review_deps).await?;
        let earlier = Some(Earlier::new(ready, checkouts, results).await);
        let inputs = RunInputs {
            state,
            review_deps,
            earlier,
            choice: options.choice,
            harness,
            second_opinion,
            pr: pr.clone(),
            head_sha,
            // Each run writes its own copy of the patches, so each diff is read once.
            sources: sources.into_iter().map(read_once).collect(),
            detail,
            tickets,
            named_tickets: options.named_tickets,
            user_asked: options.user_asked,
            settings,
            repo,
            meta: options.meta,
            replay: None,
            fresh: options.fresh,
        };
        // The claim ledger first copies the whole checkout, which the others needn't wait for.
        // They start in report order, so bugs and quality can be told whether external services,
        // which comes before them, has an agent.
        let (ledger, others): (Vec<_>, Vec<_>) = to_start
            .into_iter()
            .partition(|s| *s == ReportSection::Claims);
        for section in others.into_iter().chain(ledger) {
            match keeping_nonces(start_section_run(&inputs, section)).await {
                Ok(start) => {
                    let (run_id, reused, not_needed) = match start {
                        SectionStart::Started(run_id, _) => (run_id, false, false),
                        SectionStart::Reused(run_id) => (run_id, true, false),
                        SectionStart::NotNeeded { run_id, reused } => (run_id, reused, true),
                    };
                    runs.push(StartedCheck {
                        section,
                        run_id,
                        existing: reused,
                        reused,
                        not_needed,
                    });
                }
                Err(e) => {
                    let error = safe_message(&e);
                    tracing::error!(
                        "[verification] could not start {}: {error}",
                        section.as_str()
                    );
                    // Sent to the client as is, so redacted like any other error the routes answer with.
                    failed.push(FailedCheck { section, error });
                    first_error.get_or_insert(e);
                }
            }
        }
    }
    if runs.is_empty()
        && let Some(e) = first_error
    {
        return Err(e);
    }
    runs.sort_by_key(|r| REPORT_SECTIONS.iter().position(|s| *s == r.section));
    Ok(StartedVerification { runs, failed })
}

/// Writes what a repo or playbook check follows into its context folder and
/// returns the task lines that point at it, with the repo's instructions as
/// the server records them. The repo's instructions are read from its base
/// branch; the playbook is the user's own text from Settings.
async fn write_instructions(
    inputs: &RunInputs<'_>,
    section: ReportSection,
    context_dir: &Path,
) -> ReviewResult<(String, Option<Value>)> {
    if section == ReportSection::PlaybookVerify {
        let file = context_dir.join(PLAYBOOK_FILE);
        let playbook = inputs.repo.verify_playbook.as_deref().unwrap_or_default();
        tokio::fs::write(&file, format!("{playbook}\n"))
            .await
            .map_err(ReviewWorkspaceError::internal)?;
        return Ok((format!("PLAYBOOK={}", file.display()), None));
    }
    let ready = ready_from(inputs.state, inputs.pr.clone(), inputs.review_deps).await?;
    let instructions = write_repo_instructions(
        InstructionsPr {
            runners: &ready.runners,
            clone_path: &ready.clone_path,
            base_ref: inputs.pr.base_ref.as_deref(),
            base_sha: inputs.pr.base_sha.as_deref(),
            clone_lock: &inputs.state.review_workspaces.clone_lock,
        },
        inputs.repo.default_branch.as_deref(),
        context_dir,
    )
    .await
    .map_err(|e| match e {
        RepoInstructionsError::Refused(message) => {
            ReviewWorkspaceError::conflict(format!("can't run repo verification: {message}"))
        }
        RepoInstructionsError::Git(e) => e.into(),
    })?;
    let task = [
        format!(
            "REPO_INSTRUCTIONS={}",
            context_dir.join(REPO_INSTRUCTIONS_DIR).display()
        ),
        format!("REPO_INSTRUCTION_FILES={}", instructions.files.len()),
        format!("REPO_INSTRUCTIONS_OMITTED={}", instructions.omitted),
        format!(
            "RUNNABLE_COMMANDS={}",
            AllowedCommands::RepoChecks.prefixes().join(", ")
        ),
        format!("MAX_COMMANDS={MAX_REPO_COMMANDS}"),
    ];
    let recorded = serde_json::to_value(&instructions).map_err(ReviewWorkspaceError::internal)?;
    Ok((task.join("\n"), Some(recorded)))
}

/// Asks a check's process that skipped some of its patches for another pass
/// over just those. Agents are told to open every patch and often don't, and a
/// check that passes on files it never opened reads as a clean one.
pub(super) fn unread_follow_up(
    agent: &'static str,
    task: &str,
    groups: Vec<ReadingGroup>,
    index: Vec<PatchIndexEntry>,
    cwd: String,
    context_dir: String,
    own: Option<PartOwn>,
) -> FollowUp {
    let task = task.to_string();
    Arc::new(move |part, pass, reads| {
        let at = Where {
            cwd: &cwd,
            context_dir: &context_dir,
        };
        let group = groups.get(part)?;
        let items = unread_items(&group.items, &index, reads, at);
        if items.is_empty() {
            return None;
        }
        // Named apart from the numbered groups, so what an agent does only for
        // GROUP=1 isn't done twice.
        let name = format!("{}-unread-{}", part + 1, pass + 1);
        let paths: BTreeSet<&str> = items.iter().map(|i| i.path.as_str()).collect();
        let (left, total) = (paths.len(), group.items.len());
        let file = Path::new(&context_dir).join(format!("groups/{name}.md"));
        let unread = ReadingGroup { items, bytes: 0 };
        if let Err(e) = std::fs::write(&file, group_file(&unread, &name)) {
            tracing::error!("[verification] could not write a follow-up group: {e}");
            return None;
        }
        Some(RunPart {
            description: format!("group {}, {left} of {total} patches unread", part + 1),
            agent: Some(agent.into()),
            prompt: format!(
                "{task}\nGROUP={name}\nAn earlier pass of this check answered for the rest of \
                 group {n}. It never opened these patches, or stopped partway through them. Open \
                 every one, then answer for these only. They belong to group {n} in index.md, so \
                 where your instructions say which group owns a change, these are yours.",
                n = part + 1
            ),
            fallback: None,
            own: own.clone(),
        })
    })
}

/// The same for the ledger's blind readers. They come after its lister, which
/// has no patches to read.
fn unread_by_blind_reader(blind: &BlindSide) -> FollowUp {
    let next = blind.follow_up();
    Arc::new(move |part, pass, reads| next(part.checked_sub(1)?, pass, reads))
}

/// Shared between the run's callbacks and the task that tidies up once it ends.
#[derive(Default)]
struct RunRecord {
    audit: ReportAudit,
    volumes: Vec<ReadVolume>,
    looked_at: Option<LookedAt>,
}

/// The run that last answered for a check.
#[derive(sqlx::FromRow)]
struct LastAnswer {
    id: Uuid,
    head_sha: Option<String>,
    /// Whether the rules answered, not the agent.
    not_needed: bool,
}

async fn last_answer(
    db: &PgPool,
    ref_key: &str,
    section: ReportSection,
) -> sqlx::Result<Option<LastAnswer>> {
    sqlx::query_as(
        "SELECT id, meta->>'headSha' AS head_sha, meta->>'notNeeded' IS NOT NULL AS not_needed
         FROM agent_runs
         WHERE kind = $1 AND meta->>'refKey' = $2 AND status = 'succeeded'
           AND meta->'sections' @> to_jsonb($3::text)
         ORDER BY started_at DESC LIMIT 1",
    )
    .bind(VERIFICATION_RUN_KIND)
    .bind(ref_key)
    .bind(section.as_str())
    .fetch_optional(db)
    .await
}

/// Records a check that has nothing to look at as a finished run, with the reason.
async fn record_not_needed(
    inputs: &RunInputs<'_>,
    section: ReportSection,
    reason: &str,
) -> ReviewResult<Uuid> {
    let RunInputs {
        state,
        pr,
        head_sha,
        ..
    } = inputs;
    let mut meta = json!({
        "workspaceId": pr.workspace_id,
        "prId": pr.id,
        "refKey": pr.ref_key,
        "headSha": head_sha,
        "mergeBaseSha": pr.merge_base_sha,
        "sections": [section],
        "notNeeded": section,
        "format": RUN_FORMAT,
    });
    if let Value::Object(meta) = &mut meta {
        meta.extend(inputs.meta.clone());
    }
    let result = json!({
        section.as_str(): { "status": "pass", "findings": [], "notNeeded": reason },
    });
    record_finished_run(
        state,
        VERIFICATION_RUN_KIND,
        &target_key_for(&pr.ref_key, head_sha),
        &meta,
        &result,
    )
    .await
    .map_err(ReviewWorkspaceError::internal)
}

/// Whether the external services check has an agent on this commit, so another check can leave
/// problems to it. No when that can't be told: a problem reported twice beats one nobody reports.
async fn external_services_runs(inputs: &RunInputs<'_>) -> bool {
    let RunInputs { pr, head_sha, .. } = inputs;
    let section = ReportSection::ExternalServices;
    let read = async {
        let db = inputs.state.db.pool()?;
        let found = match &inputs.replay {
            None => has_agent_on_pr(db, &pr.ref_key, section, head_sha).await?,
            Some(replay) => {
                let target_key = target_key_for(&pr.ref_key, head_sha);
                let runs = ReplayRuns {
                    entry: replay.entry,
                    label: &replay.label,
                    target_key: &target_key,
                    head_sha,
                };
                has_agent_in_replay(db, &runs, section).await?
            }
        };
        ReviewResult::Ok(found)
    };
    read.await.unwrap_or_else(|e| {
        tracing::error!("[verification] could not look up the external services check: {e}");
        false
    })
}

enum SectionStart {
    /// The task ends once the run's row is complete.
    Started(Uuid, JoinHandle<()>),
    /// Nothing the section read has changed since this run.
    Reused(Uuid),
    /// The rules answered, so no agent runs.
    NotNeeded { run_id: Uuid, reused: bool },
}

/// Starts one section's run, with a context folder of its own that goes when
/// the run ends, unless its last result still holds.
async fn start_section_run(
    inputs: &RunInputs<'_>,
    section: ReportSection,
) -> ReviewResult<SectionStart> {
    let RunInputs {
        state,
        pr,
        head_sha,
        settings,
        ..
    } = inputs;
    let second_opinion = inputs
        .second_opinion
        .as_ref()
        .filter(|_| section == ReportSection::SecondOpinion);
    let harness = second_opinion.map_or(&inputs.harness, |s| &s.harness);
    let sections = vec![section];
    let run = section_run_choice(section, settings, inputs.choice);
    let model = harness_model(harness, settings, run.model)?;
    let backend = backend_of(harness.kind)?;
    let context = tempfile::Builder::new()
        .prefix(VERIFICATION_CONTEXT_DIR_PREFIX)
        .tempdir_in(state.review_workspaces.context_root())
        .map_err(ReviewWorkspaceError::internal)?;
    let context_dir = context.path().to_path_buf();
    let context_str = context_dir.to_string_lossy().into_owned();

    // The malicious-intent check also gets what the diff sets off.
    let collector = (section == ReportSection::Malice).then(|| {
        Arc::new(Mutex::new(TripwireCollector::new(
            inputs.sources.iter().map(changed_file),
        )))
    });
    let signs = SectionSigns::for_section(
        section,
        // A migration moved away stops running, and only its old path says so.
        inputs
            .sources
            .iter()
            .flat_map(|s| [Some(s.path.as_str()), s.old_path.as_deref()])
            .flatten(),
    )
    .map(|signs| Arc::new(Mutex::new(signs)));
    // The patch hook must be 'static, so it keeps its own copy of what the rules read.
    let mut note_tripwires = collector.clone().map(|collector| {
        let files: HashMap<String, (String, bool)> = inputs
            .sources
            .iter()
            .map(|s| (s.path.clone(), (s.status.clone(), s.skim.is_some())))
            .collect();
        move |path: &str, patch: &str| {
            if let Some((status, skim)) = files.get(path) {
                let file = ChangedFile {
                    path,
                    old_path: None,
                    status,
                    binary: false,
                    skim: *skim,
                };
                collector
                    .lock()
                    .expect("tripwire lock")
                    .on_patch(&file, patch);
            }
        }
    });
    let mut note_signs = signs.clone().map(|signs| {
        move |path: &str, patch: &str| signs.lock().expect("signs lock").on_patch(path, patch)
    });
    // The flow diagram's changed steps are checked against the lines the diff changes.
    let changed_lines = (section == ReportSection::Flow)
        .then(Arc::<Mutex<HashMap<String, Vec<LineRange>>>>::default);
    let mut note_lines = changed_lines.clone().map(|lines| {
        move |path: &str, patch: &str| {
            lines
                .lock()
                .expect("changed lines lock")
                .insert(path.to_string(), changed_line_ranges(patch));
        }
    });
    let mut write = WriteOptions::new("diff");
    // At most one of these is set, since each belongs to a different section.
    if let Some(note_tripwires) = note_tripwires.as_mut() {
        write.on_patch = Some(note_tripwires);
    }
    if let Some(note_signs) = note_signs.as_mut() {
        write.on_patch = Some(note_signs);
    }
    if let Some(note_lines) = note_lines.as_mut() {
        write.on_patch = Some(note_lines);
    }
    let index: Vec<PatchIndexEntry> =
        write_patch_files(&context_dir, inputs.sources.clone(), write)
            .await
            .map_err(|e| ReviewWorkspaceError::internal(e.to_string()))?;
    let tripped = collector.map(|c| c.lock().expect("tripwire lock").result());
    // A replay compares the agents, so it always starts one.
    let not_needed = if inputs.replay.is_some() || !all_read(&index) {
        None
    } else {
        let outside_author = inputs.detail.as_ref().is_none_or(|d| d.from_fork);
        (signs.as_ref()).and_then(|s| s.lock().expect("signs lock").not_needed(outside_author))
    };
    // The patches leave submodules out, so the rules can't see one that moved.
    let not_needed = match not_needed {
        Some(_)
            if !review_changed_submodules(state, pr.clone(), inputs.review_deps)
                .await?
                .is_empty() =>
        {
            None
        }
        other => other,
    };
    if let Some(reason) = not_needed {
        let last = last_answer(state.db.pool()?, &pr.ref_key, section).await?;
        match last {
            // A pass from the rules would hide what the agent found.
            Some(last) if !last.not_needed => {}
            Some(last) if last.head_sha.as_ref() == Some(head_sha) => {
                // Asked for again at the same commit, so the reviewer wants the agent.
                if !inputs.fresh {
                    return Ok(SectionStart::NotNeeded {
                        run_id: last.id,
                        reused: true,
                    });
                }
            }
            _ => {
                let run_id = record_not_needed(inputs, section, reason).await?;
                return Ok(SectionStart::NotNeeded {
                    run_id,
                    reused: false,
                });
            }
        }
    }
    let partial_diffs: HashSet<String> = index
        .iter()
        .filter(|file| file.hides_changes())
        .map(|file| file.path.clone())
        .collect();
    let write_file = |name: &str, text: &str| {
        std::fs::write(context_dir.join(name), text).map_err(ReviewWorkspaceError::internal)
    };
    if let Some(tripped) = &tripped {
        write_file("tripwires.md", &tripwires_file(tripped))?;
    }

    let tickets = inputs
        .tickets
        .as_ref()
        .filter(|_| TICKET_SECTIONS.contains(&section));
    let material = build_verification_material(
        VerificationInput {
            head_sha,
            detail: inputs.detail.as_ref().map(|d| PrStory {
                resolution_known: inputs.replay.is_none(),
                ..PrStory::from(d)
            }),
            tickets,
            fallback_title: &pr.title,
            index: &index,
            sections: &sections,
        },
        &context_str,
    );
    if !without_story(&sections) {
        write_file("pr.md", &material.context_file)?;
    }
    write_file("index.md", &material.index_file)?;
    std::fs::create_dir(context_dir.join("groups")).map_err(ReviewWorkspaceError::internal)?;
    for (i, file) in material.group_files.iter().enumerate() {
        write_file(&format!("groups/{}.md", i + 1), file)?;
    }
    let followed = if section.is_repo_section() {
        Some(write_instructions(inputs, section, &context_dir).await?)
    } else {
        None
    };
    if let Some(second) = second_opinion {
        write_file(FINDINGS_FILE, &second.first_pass.findings_file())?;
    }
    let mut task = match &followed {
        Some((lines, _)) => format!("{}\n{lines}", material.task),
        None => material.task.clone(),
    };
    if matches!(section, ReportSection::Bugs | ReportSection::Quality) {
        let runs = external_services_runs(inputs).await;
        task.push_str("\nEXTERNAL_SERVICES=");
        task.push_str(if runs { "yes" } else { "no" });
    }

    // Repo verification also runs commands, whose results depend on more than what it read.
    let earlier = inputs.earlier.as_ref();
    let earlier = earlier.filter(|_| section != ReportSection::RepoVerify);
    let mut keeping = None;
    if let Some((earlier, files)) = earlier.and_then(|e| Some((e, e.files()?))) {
        let about = json!({
            "version": REUSE_VERSION,
            "format": RUN_FORMAT,
            "files": files,
            "harness": harness_about(state, harness),
            "model": model,
            "effort": run.effort,
            "prompts": PluginName::YarvisReview.files(),
            "schema": section_answer_schema(section, &material.limits),
            "judges": second_opinion.map(|s| s.first_pass.run_ids()),
        });
        let given = given(
            &context_dir,
            &task,
            head_sha,
            section,
            &nonces_made(),
            &about,
        )
        .map_err(ReviewWorkspaceError::internal)?;
        let holds = earlier.holding(state.db.pool()?, section, &given).await?;
        if let Some(run_id) = holds {
            return Ok(SectionStart::Reused(run_id));
        }
        keeping = Some(earlier.keeping(given));
    }

    let limits = ReportLimits {
        checkout_dir: Some(pr.worktree_path.clone()),
        ..material.limits.clone()
    };
    let record = Arc::new(Mutex::new(RunRecord::default()));
    let citations = Arc::new(Citations::new(
        Path::new(&pr.worktree_path),
        &context_dir,
        &index,
    ));
    let ledger = if section == ReportSection::Claims {
        let root = state.review_workspaces.context_root();
        let prepared = Ledger::prepare(
            &root,
            Path::new(&pr.worktree_path),
            inputs.sources.clone(),
            head_sha,
            &material.context_file,
            citations.clone(),
        );
        let prepared = prepared.await.map_err(ReviewWorkspaceError::internal)?;
        Some(Arc::new(prepared))
    } else {
        None
    };
    let part_schema = OutputSpec::new(section_answer_schema(section, &limits), move |answer| {
        check_section_answer(section, &answer).map(|()| answer)
    });
    let output = {
        let limits = limits.clone();
        let record = record.clone();
        OutputSpec::new(report_schema(&limits), move |answer| {
            let mut record = record.lock().expect("run record lock");
            parse_report(&answer, &limits, &mut record.audit).map(Value::Object)
        })
    };

    // The commands the repo check asked for: taken off its answer when the run
    // finishes, and run once it has, before the run ends.
    let requested: Arc<Mutex<Vec<CommandRequest>>> = Arc::default();
    let finish_output = {
        let requested = requested.clone();
        let index = index.clone();
        let cwd = pr.worktree_path.clone();
        let context_str = context_str.clone();
        let record = record.clone();
        // Every patch a check's processes were given between them.
        let given: Option<Vec<GroupItem>> = is_grouped(section).then(|| {
            let groups = material.groups.iter();
            groups.flat_map(|g| g.items.clone()).collect()
        });
        let read: Vec<Value> = tickets
            .map(|t| {
                t.tickets
                    .iter()
                    .map(|t| json!({ "key": t.key, "title": t.title, "url": t.url }))
                    .collect()
            })
            .unwrap_or_default();
        let keys: Vec<String> = tickets
            .map(|t| t.tickets.iter().map(|t| t.key.clone()).collect())
            .unwrap_or_default();
        let notes = tickets.map(|t| t.notes.clone()).unwrap_or_default();
        let tripped = tripped.clone();
        let ledger = ledger.clone();
        let citations = citations.clone();
        let instructions = followed.as_ref().and_then(|(_, i)| i.clone());
        let judged = second_opinion.map(|s| {
            let ran_on = RanOn {
                harness: harness.id.clone(),
                model: model.clone(),
            };
            (s.first_pass.clone(), ran_on)
        });
        let lanes: std::collections::HashSet<String> = sections
            .iter()
            .map(|s| s.agent())
            .filter(|a| LANE_CHECKS.iter().any(|(k, _)| k == a))
            .map(str::to_string)
            .collect();
        Box::new(move |report: Value, activity: &RunActivity| {
            let Value::Object(mut report) = report else {
                return Err("the report is not an object".to_string());
            };
            let counted = safe_coverage("verification", || {
                coverage_of(
                    &index,
                    activity,
                    Where {
                        cwd: &cwd,
                        context_dir: &context_str,
                    },
                    Some(&lanes),
                )
            });
            let blind = ledger.as_ref().map(|l| (l.blind.checkout(), l.given()));
            let mut places = Places {
                checkouts: vec![&cwd],
                given: vec![&context_str],
            };
            if let Some((copy, given)) = &blind {
                places.checkouts.push(copy);
                places.given.extend(given.iter().map(String::as_str));
            }
            {
                let mut record = record.lock().expect("run record lock");
                record.volumes = counted.volumes;
                record.looked_at = Some(LookedAt::of(activity, &places));
            }
            if let Some(given) = &given {
                let at = Where {
                    cwd: &cwd,
                    context_dir: &context_str,
                };
                let unread: BTreeSet<String> =
                    unread_items(given, &index, &activity.answered_reads, at)
                        .into_iter()
                        .map(|i| i.path)
                        .collect();
                report.insert(UNREAD_KEY.into(), json!(unread));
            }
            // What the claims were checked against is the server's record, not the agent's.
            if let Some(Value::Object(claims)) = report.get_mut("claims") {
                if let Some(Value::Array(items)) = claims.get_mut("items") {
                    for item in items {
                        let source = item.get("source").and_then(Value::as_str).unwrap_or("");
                        item["source"] = known_source(source, &keys).into();
                    }
                }
                claims.insert("tickets".into(), Value::Array(read));
                claims.insert("ticketNotes".into(), json!(notes));
                if let (Some(ledger), Some(Value::Array(notes))) =
                    (&ledger, claims.get_mut("blindNotes"))
                {
                    let unread = ledger.blind.blind_notes(activity);
                    notes.extend(unread.into_iter().map(Value::String));
                }
            }
            if let (Some(Value::Object(malice)), Some(tripped)) =
                (report.get_mut("malice"), &tripped)
            {
                malice.insert("tripwires".into(), json!(tripped.tripwires));
                malice.insert("tripwiresOmitted".into(), json!(tripped.omitted));
            }
            if let (Some(flow), Some(lines)) = (report.get_mut("flow"), &changed_lines) {
                let lines = lines.lock().expect("changed lines lock");
                mark_changed_steps(flow, &lines, &partial_diffs)?;
            }
            // Which commit the instructions came from is the server's record, not the agent's.
            if let (Some(Value::Object(repo)), Some(instructions)) =
                (report.get_mut("repoVerify"), instructions)
            {
                let asked = repo.remove("requested").unwrap_or_default();
                *requested.lock().expect("requested lock") =
                    serde_json::from_value(asked).unwrap_or_default();
                repo.insert("instructions".into(), instructions);
            }
            if let (Some(Value::Object(second)), Some((first_pass, ran_on))) =
                (report.get_mut(section.as_str()), &judged)
            {
                first_pass.resolve(second, ran_on, |cited| citations.proof(cited));
            }
            report.insert(
                "coverage".into(),
                serde_json::to_value(&counted.coverage).map_err(|e| e.to_string())?,
            );
            Ok(Value::Object(report))
        }) as Box<dyn FnOnce(Value, &RunActivity) -> Result<Value, String> + Send>
    };

    // The run id isn't known until the run starts, so the command runner reads it from here.
    let run_id_cell: Arc<OnceCell<Uuid>> = Arc::new(OnceCell::new());
    let run_commands: Option<AfterAnswer> = (section == ReportSection::RepoVerify).then(|| {
        let state = (*state).clone();
        let pr = pr.clone();
        let head_sha = head_sha.clone();
        let run_id_cell = run_id_cell.clone();
        let requested = requested.clone();
        let user_asked = inputs.user_asked;
        Box::new(move |mut report: Value, cancel| {
            Box::pin(async move {
                let asked = std::mem::take(&mut *requested.lock().expect("requested lock"));
                let Some(Value::Object(check)) = report.get_mut("repoVerify") else {
                    return Ok(report);
                };
                if asked.is_empty() {
                    return Ok(report);
                }
                let run_id = *run_id_cell.get().ok_or("the run has no id yet")?;
                let run = CommandsRun {
                    id: run_id.to_string(),
                    workspace_id: pr.workspace_id.to_string(),
                    pr_id: pr.id.to_string(),
                    head_sha,
                    user_asked,
                };
                let results = run_repo_commands(&state, &run, &asked, cancel).await;
                with_command_results(check, &results);
                Ok(report)
            }) as futures_util::future::BoxFuture<'static, Result<Value, String>>
        }) as AfterAnswer
    });
    let db = state.db.pool()?.clone();
    // Before the run ends, so a start right after it finds what it needs to keep the result.
    let after_answer = run_commands.or_else(|| {
        let keeping = keeping?;
        let checkouts = state.review_workspaces.checkouts.clone();
        let db = db.clone();
        let run_id_cell = run_id_cell.clone();
        let record = record.clone();
        Some(Box::new(move |report: Value, _| {
            Box::pin(async move {
                let looked_at = record.lock().expect("run record lock").looked_at.take();
                if let Some(looked_at) = looked_at
                    && let Some(meta) = keeping.meta(&checkouts, &looked_at).await
                    && let Some(run_id) = run_id_cell.get()
                    && let Err(e) = merge_meta(&db, *run_id, meta).await
                {
                    tracing::error!("[verification] a result can't be kept: {e}");
                }
                Ok(report)
            }) as futures_util::future::BoxFuture<'static, Result<Value, String>>
        }) as AfterAnswer)
    });

    let is_claude = harness.kind == HarnessKind::ClaudeCode;
    let mut meta = json!({
        "workspaceId": pr.workspace_id,
        "prId": pr.id,
        "refKey": pr.ref_key,
        "headSha": head_sha,
        "mergeBaseSha": pr.merge_base_sha,
        "summaryWords": material.limits.summary_words,
        "mustReadMax": material.limits.must_read_max,
        "binaryFiles": index.iter().filter(|e| e.binary).count(),
        "truncatedFiles": index.iter().filter(|e| e.truncated).count(),
        "patchBytes": index.iter().map(|e| e.bytes).sum::<usize>(),
        "readingGroups": material.groups.len(),
        "detailLoaded": inputs.detail.is_some(),
        "sections": sections,
        "model": model,
        // The section's Claude Code alias, which an OpenCode or Pi harness maps to `model`.
        "tier": run.model,
        // Neither OpenCode nor Pi takes an effort: the model's `#variant` or `:thinking` stands in.
        "effort": if is_claude { json!(run.effort) } else { Value::Null },
        "harness": harness.id,
        "format": RUN_FORMAT,
    });
    if TICKET_SECTIONS.contains(&section) {
        meta["namedTickets"] = json!(inputs.named_tickets);
    }
    if let Some(Some(instructions)) = followed.as_ref().map(|(_, i)| i) {
        meta["instructionsCommit"] = instructions.get("commit").cloned().unwrap_or_default();
        meta["instructionsBranch"] = instructions.get("branch").cloned().unwrap_or_default();
    }
    if let Value::Object(meta) = &mut meta {
        meta.extend(inputs.meta.clone());
    }

    let mut kind = VERIFICATION_RUN_KIND;
    if let (Some(replay), Some(meta)) = (&inputs.replay, meta.as_object_mut()) {
        kind = REPLAY_RUN_KIND;
        meta.insert("replayEntry".into(), json!(replay.entry));
        meta.insert("replayLabel".into(), json!(replay.label));
        meta.insert("replaySetup".into(), replay.setup.clone());
        // A replay belongs to no workspace, and nothing that looks a PR's runs up should find it.
        for key in ["workspaceId", "prId", "refKey"] {
            meta.remove(key);
        }
    }

    let combined = record.clone();
    let last_part = ledger.clone().map(|ledger| {
        let file = context_dir.join(LEDGER_FILE);
        let task = task.clone();
        Box::new(move |answers: &[Value], _: &[bool]| {
            std::fs::write(&file, ledger.file(answers))
                .map_err(|e| format!("could not write the claim ledger: {e}"))?;
            Ok(RunPart {
                description: "matching the two".into(),
                agent: Some(section.agent().into()),
                prompt: task,
                fallback: None,
                own: None,
            })
        }) as LastPart
    });
    let parts = match &ledger {
        Some(ledger) => ledger.parts(),
        None => section_parts(section, &task, material.groups.len()),
    };
    let blind_follow_up = ledger.as_deref().map(|l| unread_by_blind_reader(&l.blind));
    let matched = ledger.clone();
    let options = FanOutRunOptions {
        kind: kind.into(),
        target_key: target_key_for(&pr.ref_key, head_sha),
        cwd: pr.worktree_path.clone(),
        policy: RunPolicy {
            add_dirs: vec![context_str.clone()],
            allowed_tools: ALLOWED_TOOLS.map(String::from).into(),
            disallowed_tools: DISALLOWED_TOOLS.map(String::from).into(),
            model: Some(model),
            effort: CliEffort::parse(run.effort.as_str()),
            max_turns: Some(MAX_TURNS),
            ..RunPolicy::default()
        },
        parts,
        part_schema,
        recheck: findings_key(section).map(|_| Recheck {
            ask: {
                let citations = citations.clone();
                Arc::new(move |answer: &Value| citations.ask_again(section, answer))
            },
            settle: {
                let citations = citations.clone();
                Arc::new(move |first: Value, second: Value| {
                    citations.settle(section, first, &second)
                })
            },
        }),
        follow_up: blind_follow_up.or_else(|| {
            is_grouped(section).then(|| {
                unread_follow_up(
                    section.agent(),
                    &task,
                    material.groups.clone(),
                    index.clone(),
                    pr.worktree_path.clone(),
                    context_str.clone(),
                    None,
                )
            })
        }),
        last_part,
        combine: Box::new(move |mut answers, mut fell_back| {
            let mut record = combined.lock().expect("run record lock");
            if let Some(ledger) = matched {
                answers = vec![ledger.settle(&answers, &mut record.audit)];
                fell_back = vec![false];
            }
            let marked = citations.mark_all(section, &mut answers, &fell_back);
            record.audit.unplaced_findings.extend(marked);
            drop(record);
            Ok(combine_section_answers(section, &answers, &fell_back))
        }),
        output,
        finish_output: Some(finish_output),
        backend,
        after_answer,
        plugins: vec![PluginName::YarvisReview],
        timeout: VERIFICATION_RUN_TIMEOUT,
        meta,
    };
    let handle = start_claude_fan_out_run(state, options, harness.deps.clone())
        .await
        .map_err(ReviewWorkspaceError::internal)?;
    let _ = run_id_cell.set(handle.id);

    let run_id = handle.id;
    // A session fixes what it is told before there is a PR to suggest anything on.
    let on_a_pr = inputs.replay.is_none() && !inputs.meta.contains_key(DRAFT_KEY);
    let prevention = on_a_pr.then(|| PreventionRun {
        state: (*state).clone(),
        workspace_id: pr.workspace_id,
        pr_id: pr.id,
        ref_key: pr.ref_key.clone(),
        head_sha: head_sha.clone(),
        harness: inputs.harness.clone(),
        settings: settings.clone(),
        choice: inputs.choice,
        run_id,
    });
    // A draft is reviewed over and over as its session works, and a replay
    // judges a past PR, so either would count the same places many times.
    let triage = (on_a_pr && section == ReportSection::Malice).then(|| TriageRun {
        state: (*state).clone(),
        run_id,
        ref_key: pr.ref_key.clone(),
        head_sha: head_sha.clone(),
        index,
    });
    let recorded = tokio::spawn(async move {
        // The context folder goes when this task ends, whatever the outcome,
        // unless triage still has to read the patches in it.
        let context = context;
        let outcome = handle.done.await;
        if let Some(ledger) = ledger {
            ledger.blind.remove().await;
        }
        if let Ok(outcome) = &outcome
            && let Some(coverage) = outcome.output.as_ref().and_then(|o| o.get("coverage"))
            && let Ok(StoredCoverage::Counted(c)) = serde_json::from_value(coverage.clone())
        {
            tracing::info!(
                "[verification] run {run_id} ({}): examined {} of {} changed files, skimmed {}",
                section.as_str(),
                c.examined,
                c.total,
                c.skimmed.len()
            );
        }
        let RunRecord { audit, volumes, .. } =
            std::mem::take(&mut *record.lock().expect("run record lock"));
        if let Err(e) = record_read_volumes(&db, run_id, &volumes).await {
            tracing::error!("[verification] could not record the read volumes: {e}");
        }
        if let Err(e) = record_audit(&db, run_id, &audit).await {
            tracing::error!("[verification] could not record the audit: {e}");
        }
        let (status, report) = match outcome {
            Ok(outcome) => (Some(outcome.status), outcome.output),
            Err(_) => (None, None),
        };
        let cancelled = status == Some(AgentRunFinalStatus::Cancelled);
        if let Some(prevention) = prevention.filter(|_| !cancelled) {
            tokio::spawn(prevention.after_section());
        }
        // In a task of its own, so nothing waits for the decision model.
        if let (Some(triage), Some(report)) = (triage, report) {
            tokio::spawn(triage.after_check(report, context));
        }
    });
    Ok(SectionStart::Started(run_id, recorded))
}

/// One past PR to run sections on again, from what was kept about it.
pub struct ReplayInput {
    pub tag: ReplayTag,
    /// The PR at the replayed head, checked out. No row in the database.
    pub pr: ReviewWorkspacePr,
    pub head_sha: String,
    pub detail: PrDetail,
    pub tickets: LinkedTickets,
    pub settings: VerificationRunConfig,
    pub repo: RepoVerificationSettings,
}

/// Runs `sections` on a past PR and waits for them, the second opinion last
/// since it judges the others. Returns the sections that couldn't start.
pub async fn run_replay_sections(
    state: &AppState,
    review_deps: &dyn ReviewDeps,
    deps: &dyn VerificationDeps,
    input: ReplayInput,
    sections: &[ReportSection],
) -> ReviewResult<Vec<FailedCheck>> {
    // It would run the PR's code, which nobody is there to agree to.
    if sections.contains(&ReportSection::RepoVerify) {
        return Err(ReviewWorkspaceError::bad_request(
            "a replay never runs the repo's own verification",
        ));
    }
    let max_patch_bytes =
        crate::features::review_workspaces::patch_files::PATCH_LIMITS.max_patch_bytes;
    let sources = review_patch_sources(state, input.pr.clone(), review_deps, max_patch_bytes)
        .await?
        .sources;
    let harness = replay_harness(deps, input.settings.harness.as_deref()).await?;
    let mut inputs = RunInputs {
        state,
        review_deps,
        choice: RunChoice::default(),
        harness,
        second_opinion: None,
        pr: input.pr,
        head_sha: input.head_sha,
        sources: sources.into_iter().map(read_once).collect(),
        detail: Some(input.detail),
        tickets: Some(input.tickets),
        named_tickets: vec![],
        user_asked: false,
        settings: input.settings,
        repo: input.repo,
        meta: Map::new(),
        replay: Some(input.tag.clone()),
        earlier: None,
        fresh: true,
    };
    let (last, first): (Vec<ReportSection>, Vec<ReportSection>) = sections
        .iter()
        .partition(|s| **s == ReportSection::SecondOpinion);
    let mut failed = Vec::new();
    run_to_the_end(&inputs, &first, &mut failed).await;
    if last.is_empty() {
        return Ok(failed);
    }
    let target_key = target_key_for(&inputs.pr.ref_key, &inputs.head_sha);
    let first_pass = first_pass_in_replay(
        state.db.pool()?,
        &ReplayRuns {
            entry: input.tag.entry,
            label: &input.tag.label,
            target_key: &target_key,
            head_sha: &inputs.head_sha,
        },
    )
    .await?;
    let Some(first_pass) = first_pass else {
        failed.push(FailedCheck {
            section: ReportSection::SecondOpinion,
            error: "no other check answered, so there was nothing to judge".into(),
        });
        return Ok(failed);
    };
    inputs.second_opinion = Some(SecondOpinionInputs {
        harness: replay_harness(deps, second_opinion::harness_id(&inputs.settings)).await?,
        first_pass,
    });
    run_to_the_end(&inputs, &last, &mut failed).await;
    Ok(failed)
}

async fn replay_harness(
    deps: &dyn VerificationDeps,
    harness: Option<&str>,
) -> ReviewResult<RunHarness> {
    let mut run = harness_run(deps, harness).await?;
    run.deps.instance = Some(REPLAY_INSTANCE.into());
    Ok(run)
}

async fn run_to_the_end(
    inputs: &RunInputs<'_>,
    sections: &[ReportSection],
    failed: &mut Vec<FailedCheck>,
) {
    let mut running = Vec::new();
    for section in sections {
        match start_section_run(inputs, *section).await {
            Ok(SectionStart::Started(_, recorded)) => running.push(recorded),
            Ok(SectionStart::Reused(_) | SectionStart::NotNeeded { .. }) => {}
            Err(e) => failed.push(FailedCheck {
                section: *section,
                error: safe_message(&e),
            }),
        }
    }
    futures_util::future::join_all(running).await;
}

/// Adds how much patch each agent read to the run's meta, so a reader near the
/// read budget (and so near compacting) shows. Shared with the re-review.
pub async fn record_read_volumes(
    db: &PgPool,
    run_id: Uuid,
    volumes: &[ReadVolume],
) -> sqlx::Result<()> {
    if volumes.is_empty() {
        return Ok(());
    }
    merge_meta(db, run_id, json!({ "readBytesByAgent": volumes })).await
}

/// Adds what the server took out of the answer to the run's meta.
async fn record_audit(db: &PgPool, run_id: Uuid, audit: &ReportAudit) -> sqlx::Result<()> {
    if audit.is_empty() {
        return Ok(());
    }
    tracing::info!(
        "[verification] run {run_id}: dropped {} duplicate findings, {} must-reads for unchanged \
         paths, {} must-read flags a finding or concern already reported, {} claim verdicts with \
         no place in the code, {} behaviours in no known file; {} findings with no line found",
        audit.dropped_duplicates.len(),
        audit.dropped_must_reads.len(),
        audit.dropped_flags.len(),
        audit.unplaced_claims.len(),
        audit.unplaced_behaviours.len(),
        audit.unplaced_findings.len()
    );
    merge_meta(db, run_id, serde_json::to_value(audit).unwrap_or_default()).await
}

async fn merge_meta(db: &PgPool, run_id: Uuid, fields: Value) -> sqlx::Result<()> {
    sqlx::query("UPDATE agent_runs SET meta = meta || $1::jsonb WHERE id = $2")
        .bind(fields)
        .bind(run_id)
        .execute(db)
        .await
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn harness(id: &str, kind: HarnessKind) -> RunHarness {
        RunHarness {
            id: id.into(),
            kind,
            deps: RunDeps::default(),
        }
    }

    #[test]
    fn a_claim_source_is_the_title_a_ticket_read_or_else_the_description() {
        let keys = vec!["ABC-1".to_string()];
        assert_eq!(known_source("title", &keys), "title");
        assert_eq!(known_source("ABC-1", &keys), "ABC-1");
        assert_eq!(known_source("ABC-2", &keys), "description");
        assert_eq!(known_source("", &keys), "description");
    }

    #[test]
    fn claude_code_runs_the_alias_and_other_harnesses_need_a_model_for_the_tier() {
        let mut settings = VerificationRunConfig::default();
        let claude = harness(BUILTIN_HARNESS_ID, HarnessKind::ClaudeCode);
        assert_eq!(
            harness_model(&claude, &settings, VerificationModel::Sonnet).unwrap(),
            "sonnet"
        );
        let open = harness("oc", HarnessKind::Opencode);
        let missing = harness_model(&open, &settings, VerificationModel::Sonnet).unwrap_err();
        assert!(
            missing
                .to_string()
                .contains("no OpenCode model for the sonnet tier")
        );
        settings.harness_models.insert(
            "oc".into(),
            [(
                VerificationModel::Sonnet,
                "anthropic/claude-sonnet-5".to_string(),
            )]
            .into(),
        );
        assert_eq!(
            harness_model(&open, &settings, VerificationModel::Sonnet).unwrap(),
            "anthropic/claude-sonnet-5"
        );
    }

    /// The start route and the kickoff queue spawn this, so its future must be
    /// Send. Type-checked, never called.
    #[allow(dead_code)]
    fn starting_a_report_can_run_on_another_thread(
        state: &AppState,
        review: &dyn ReviewDeps,
        deps: &dyn VerificationDeps,
    ) {
        fn assert_send<T: Send>(_: T) {}
        assert_send(start_verification(
            state,
            Uuid::nil(),
            Uuid::nil(),
            review,
            deps,
            StartVerificationOptions::default(),
        ));
    }

    #[test]
    fn a_custom_harness_cant_run_the_checks() {
        assert!(backend_of(HarnessKind::Custom).is_err());
        assert!(matches!(backend_of(HarnessKind::Pi), Ok(FanOutBackend::Pi)));
    }
}
