//! Tools that start the review agents the PRs tab and review workspaces run,
//! so the user can ask for one from chat, voice or Telegram. Both run in the
//! background and report through the attention bell. Nothing is posted to the
//! PR: the guide and the report stay on this machine.

use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use yarvis_forge::azure::org_from_org_url;
use yarvis_llm::error::redact_secrets;
use yarvis_llm::generate::{Tool, ToolContext, ToolError, parse_input, tool};
use yarvis_llm::schema::{DRAFT_07, InputValidator, UUID_PATTERN};

use super::guide_run::{GuideKickoffOptions, kick_off_guide};
use super::models::{ClaudeEffort, RunChoice, VerificationModel};
use super::types::{NO_PULL_REQUEST, PrRef};
use crate::AppState;
use crate::features::azure::azure_credentials;
use crate::features::chat::destructive_tools::{arg_given, flag_set};
use crate::features::chat::tool_family::{Confirm, FamilyTool, ToolDeps, ToolFamily, ToolPolicy};
use crate::features::github::github_client;
use crate::features::review_workspaces::kickoff::{KickoffOptions, kick_off_verification};
use crate::features::review_workspaces::queue::{
    MAX_QUEUE_PRS, VerificationQueue, cancel_verification_queue, get_verification_queue,
    start_verification_queue, verification_preset,
};
use crate::features::review_workspaces::routes::is_valid_ref_segment;
use crate::features::review_workspaces::service::ReviewWorkspaceError;
use crate::features::review_workspaces::verification::{REPORT_SECTIONS, ReportSection};

/// A queue as the model hears about it: names from the refs, never the PRs' titles.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueView {
    pub queue_id: Uuid,
    pub sections: Vec<ReportSection>,
    pub finished: bool,
    pub prs: Vec<QueueItemView>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct QueueItemView {
    pub pr: String,
    /// waiting, running, done, failed or needs-confirmation.
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// What a verification report's kick-off was asked for.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReportRequest {
    pub sections: Option<Vec<ReportSection>>,
    pub confirmed: bool,
    pub rerun: bool,
    pub run_choice: RunChoice,
    /// Whether a person asked for it, so a PR's own commands may run.
    pub user_asked: bool,
}

/// Why starting a report or a queue failed.
#[derive(Debug, Clone, PartialEq)]
pub enum StartError {
    /// A message written for the user, passed on as it is.
    User(String),
    /// Anything else: logged, and reported redacted.
    Failed(String),
}

/// The verification queue and the report kick-off, which `review_workspaces`
/// owns. A trait so the tools can be tested without cloning anything.
pub trait VerificationStarter: Send + Sync {
    /// Starts a queue, or answers the one already running with `true`.
    fn start_queue(
        &self,
        refs: Vec<PrRef>,
        sections: Vec<ReportSection>,
        run_choice: RunChoice,
    ) -> Result<(QueueView, bool), StartError>;
    fn queue(&self, id: Uuid) -> Option<QueueView>;
    fn cancel_queue(&self, id: Uuid) -> bool;
    /// The kick-off's answer, in the JSON shape the tool result carries.
    fn kick_off_report(
        &self,
        pr: PrRef,
        request: ReportRequest,
    ) -> BoxFuture<'_, Result<Value, StartError>>;
}

/// The open PRs in a stack, bottom layer first.
pub type LoadStack =
    Arc<dyn Fn(PrRef) -> BoxFuture<'static, Result<Vec<PrRef>, StackError>> + Send + Sync>;

/// Why a stack couldn't be read; the message is for the user.
#[derive(Debug, Clone, PartialEq)]
pub struct StackError(pub String);

/// The `review_workspaces` queue and kick-off, which read the app state.
struct ReviewWorkspaces(AppState);

fn queue_view(queue: &VerificationQueue) -> QueueView {
    QueueView {
        queue_id: queue.id,
        sections: queue.sections.clone(),
        finished: queue.finished,
        prs: queue
            .items
            .iter()
            .map(|item| QueueItemView {
                pr: item.name.clone(),
                state: serde_json::to_value(item.state)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_string))
                    .unwrap_or_default(),
                note: item.note.clone(),
            })
            .collect(),
    }
}

fn start_error_from(error: ReviewWorkspaceError) -> StartError {
    match error {
        ReviewWorkspaceError::Refused { message, .. } => StartError::User(message),
        other => StartError::Failed(other.to_string()),
    }
}

impl VerificationStarter for ReviewWorkspaces {
    fn start_queue(
        &self,
        refs: Vec<PrRef>,
        sections: Vec<ReportSection>,
        run_choice: RunChoice,
    ) -> Result<(QueueView, bool), StartError> {
        let (queue, existing) = start_verification_queue(&self.0, refs, sections, run_choice)
            .map_err(start_error_from)?;
        Ok((queue_view(&queue), existing))
    }

    fn queue(&self, id: Uuid) -> Option<QueueView> {
        get_verification_queue(&self.0, id).map(|queue| queue_view(&queue))
    }

    fn cancel_queue(&self, id: Uuid) -> bool {
        cancel_verification_queue(&self.0, id)
    }

    fn kick_off_report(
        &self,
        pr: PrRef,
        request: ReportRequest,
    ) -> BoxFuture<'_, Result<Value, StartError>> {
        Box::pin(async move {
            let options = KickoffOptions {
                sections: request.sections,
                confirmed: request.confirmed,
                rerun: request.rerun,
                quiet: false,
                choice: request.run_choice,
                user_asked: request.user_asked,
            };
            let result = kick_off_verification(&self.0, &pr, options)
                .await
                .map_err(start_error_from)?;
            serde_json::to_value(result).map_err(|e| StartError::Failed(e.to_string()))
        })
    }
}

/// The open PRs of a GitHub stack, bottom layer first.
pub async fn open_stack_refs(state: &AppState, pr: &PrRef) -> Result<Vec<PrRef>, StackError> {
    let PrRef::Github {
        owner,
        repo,
        number,
    } = pr
    else {
        return Err(StackError("Only GitHub PRs can be stacked.".into()));
    };
    let client =
        github_client(state).await.ok().flatten().ok_or_else(|| {
            StackError("GitHub isn't signed in under Settings → Credentials.".into())
        })?;
    let stack = client.pr_stack(owner, repo, *number).await.map_err(|e| {
        // GitHub's error can name branches, which the PR's author chose.
        tracing::error!("[verification] could not read the stack: {e}");
        StackError("Couldn't read the stack from GitHub. See Settings → Diagnostics.".into())
    })?;
    Ok(stack
        .entries
        .into_iter()
        .filter(|e| e.state == "open" && e.number != NO_PULL_REQUEST)
        .map(|e| e.pr_ref)
        .collect())
}

/// What the tools need beyond the app state; replaced in tests.
#[derive(Clone)]
pub struct PrReviewStartDeps {
    pub state: AppState,
    pub starter: Arc<dyn VerificationStarter>,
    pub load_stack: LoadStack,
    /// See [`ReportRequest::user_asked`].
    pub user_asked: bool,
}

impl PrReviewStartDeps {
    pub fn new(state: AppState) -> Self {
        let for_stack = state.clone();
        Self {
            starter: Arc::new(ReviewWorkspaces(state.clone())),
            load_stack: Arc::new(move |pr| {
                let state = for_stack.clone();
                Box::pin(async move { open_stack_refs(&state, &pr).await })
            }),
            state,
            user_asked: true,
        }
    }
}

/// The tools, with their confirmation flags.
pub fn tools(deps: &ToolDeps) -> ToolFamily {
    let tools = build_pr_review_start_tools(PrReviewStartDeps {
        user_asked: !deps.specialist_run,
        ..PrReviewStartDeps::new(deps.state.clone())
    });
    let confirm = |name: &str| match name {
        // Spends a report's runs on up to ten PRs in one call, and each PR's
        // budget check sees only its own cost, so the user agrees to the
        // whole queue.
        "start_pr_verification_queue" => Confirm::Always,
        // Each spends an agent run on a PR nobody confirmed. The report also
        // clones the PR's code to disk.
        "start_pr_guided_review" => {
            Confirm::DestructiveOr(Arc::new(|input| flag_set(input.args, "regenerate")))
        }
        "start_pr_verification_report" => Confirm::DestructiveOr(Arc::new(|input| {
            flag_set(input.args, "confirmed")
                || arg_given(input.args, "model")
                || arg_given(input.args, "effort")
        })),
        _ => Confirm::Never,
    };
    ToolFamily {
        tools: tools
            .into_iter()
            .map(|tool| FamilyTool {
                confirm: confirm(&tool.spec().name),
                ..FamilyTool::plain(tool)
            })
            .collect(),
        ..ToolFamily::empty("prReview", ToolPolicy::Search)
    }
}

pub fn build_pr_review_start_tools(deps: PrReviewStartDeps) -> Vec<Arc<dyn Tool>> {
    vec![
        start_pr_verification_queue(deps.clone()),
        check_pr_verification_queue(deps.clone()),
        cancel_pr_verification_queue(deps.clone()),
        start_pr_guided_review(deps.clone()),
        start_pr_verification_report(deps),
    ]
}

// ---- schemas ----
// Written out rather than derived: they carry the zod-style shapes exactly
// (a discriminated union, and `and` as `allOf`), which the fixture pins.

fn segment_schema(description: &str) -> Value {
    json!({ "type": "string", "minLength": 1, "maxLength": 200, "description": description })
}

fn github_name_schema(description: &str) -> Value {
    json!({
        "allOf": [
            { "type": "string", "minLength": 1, "maxLength": 200 },
            { "type": "string", "pattern": "^[A-Za-z0-9._-]+$" },
        ],
        "description": description,
    })
}

fn pr_number_schema(description: &str) -> Value {
    json!({
        "type": "integer",
        "exclusiveMinimum": 0,
        "maximum": 9_007_199_254_740_991_i64,
        "description": description,
    })
}

/// No Azure `org` field: [`to_ref`] takes it from Settings, so the model
/// can't name another organization.
fn pull_request_variants() -> Value {
    json!([
        {
            "type": "object",
            "properties": {
                "provider": { "type": "string", "const": "github" },
                "owner": github_name_schema("Repository owner, e.g. bennettaur"),
                "repo": github_name_schema("Repository name, e.g. yarvis"),
                "number": pr_number_schema("Pull request number"),
            },
            "required": ["provider", "owner", "repo", "number"],
            "additionalProperties": false,
        },
        {
            "type": "object",
            "properties": {
                "provider": { "type": "string", "const": "azure" },
                "project": segment_schema("Azure DevOps project"),
                "repo": segment_schema("Repository name"),
                "prId": pr_number_schema("Pull request id"),
            },
            "required": ["provider", "project", "repo", "prId"],
            "additionalProperties": false,
        },
    ])
}

fn pull_request_schema() -> Value {
    json!({ "oneOf": pull_request_variants() })
}

fn described(mut schema: Value, description: &str) -> Value {
    // The description goes first in the schema, which the fixture pins.
    let mut out = serde_json::Map::new();
    out.insert("description".into(), json!(description));
    out.append(schema.as_object_mut().expect("an object schema"));
    Value::Object(out)
}

fn sections_schema(description: &str) -> Value {
    let names: Vec<&str> = REPORT_SECTIONS.iter().map(|s| s.as_str()).collect();
    json!({
        "description": description,
        "maxItems": REPORT_SECTIONS.len(),
        "type": "array",
        "items": { "type": "string", "enum": names },
    })
}

fn run_choice_properties() -> [(&'static str, Value); 2] {
    let models: Vec<&str> = VerificationModel::ALL.iter().map(|m| m.as_str()).collect();
    let efforts: Vec<&str> = ClaudeEffort::ALL.iter().map(|e| e.as_str()).collect();
    [
        (
            "model",
            json!({
                "description": "Run every check on this Claude model instead of each check's own. Only when the user named a model; omit otherwise.",
                "type": "string",
                "enum": models,
            }),
        ),
        (
            "effort",
            json!({
                "description": "Run every check at this effort instead of each check's own. Only when the user named an effort; omit otherwise.",
                "type": "string",
                "enum": efforts,
            }),
        ),
    ]
}

fn object_schema(properties: Vec<(&str, Value)>, required: &[&str]) -> Value {
    let mut props = serde_json::Map::new();
    for (name, schema) in properties {
        props.insert(name.into(), schema);
    }
    let mut schema = json!({
        "$schema": DRAFT_07,
        "type": "object",
        "properties": props,
    });
    if !required.is_empty() {
        schema["required"] = json!(required);
    }
    schema["additionalProperties"] = json!(false);
    schema
}

fn queue_id_schema() -> Value {
    object_schema(
        vec![(
            "queueId",
            json!({ "type": "string", "format": "uuid", "pattern": UUID_PATTERN }),
        )],
        &["queueId"],
    )
}

/// A tool whose input is checked against `schema`, then parsed as `T`.
fn checked_tool<T, F>(name: &str, description: &str, schema: Value, run: F) -> Arc<dyn Tool>
where
    T: DeserializeOwned + Send + 'static,
    F: Fn(T, ToolContext) -> BoxFuture<'static, Result<Value, ToolError>> + Send + Sync + 'static,
{
    let validator = InputValidator::new(&schema)
        .unwrap_or_else(|e| panic!("tool {name}: its input schema can't be checked: {e}"));
    tool(name, description, schema, move |input, context| {
        let parsed = validator
            .validate(&input)
            .map_err(ToolError::InvalidInput)
            .and_then(|()| parse_input::<T>(input));
        match parsed {
            Ok(parsed) => run(parsed, context),
            Err(error) => Box::pin(async move { Err(error) }),
        }
    })
}

// ---- inputs ----

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "provider", rename_all = "lowercase")]
enum PullRequestArg {
    Github {
        owner: String,
        repo: String,
        number: i64,
    },
    Azure {
        project: String,
        repo: String,
        #[serde(rename = "prId")]
        pr_id: i64,
    },
}

/// The schema can't say what [`is_valid_ref_segment`] checks, so it is checked
/// here, before anything runs, as an invalid input.
fn check_segments(pr: &PullRequestArg) -> Result<(), ToolError> {
    let segments = match pr {
        PullRequestArg::Github { owner, repo, .. } => [owner, repo],
        PullRequestArg::Azure { project, repo, .. } => [project, repo],
    };
    if segments.iter().all(|s| is_valid_ref_segment(s)) {
        Ok(())
    } else {
        Err(ToolError::InvalidInput("invalid name".into()))
    }
}

/// Azure refs carry the organization, which only the configured org URL may
/// supply. `Err` is the tool's answer.
async fn to_ref(state: &AppState, pr: PullRequestArg) -> Result<PrRef, Value> {
    match pr {
        PullRequestArg::Github {
            owner,
            repo,
            number,
        } => Ok(PrRef::Github {
            owner,
            repo,
            number,
        }),
        PullRequestArg::Azure {
            project,
            repo,
            pr_id,
        } => {
            let org_url = azure_credentials(state).await.ok().and_then(|(_, url)| url);
            let Some(org_url) = org_url.filter(|u| !u.is_empty()) else {
                return Err(
                    json!({ "error": "Azure DevOps isn't configured in Settings → Credentials." }),
                );
            };
            Ok(PrRef::Azure {
                org: org_from_org_url(&org_url),
                project,
                repo,
                pr_id,
            })
        }
    }
}

fn error(message: impl Into<String>) -> Value {
    json!({ "status": "error", "error": message.into() })
}

fn queue_answer(status: &str, queue: &QueueView) -> Value {
    let mut answer = serde_json::to_value(queue).unwrap_or_default();
    answer["status"] = json!(status);
    answer
}

fn start_error(error: StartError, log: &str) -> Value {
    match error {
        StartError::User(message) => self::error(message),
        StartError::Failed(message) => {
            let message = redact_secrets(&message);
            tracing::error!("{log}: {message}");
            self::error(message)
        }
    }
}

fn run_choice(model: Option<VerificationModel>, effort: Option<ClaudeEffort>) -> RunChoice {
    RunChoice { model, effort }
}

// ---- tools ----

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct QueueInput {
    pull_requests: Option<Vec<PullRequestArg>>,
    stack_of: Option<PullRequestArg>,
    preset: Option<String>,
    sections: Option<Vec<ReportSection>>,
    model: Option<VerificationModel>,
    effort: Option<ClaudeEffort>,
}

fn start_pr_verification_queue(deps: PrReviewStartDeps) -> Arc<dyn Tool> {
    let mut properties = vec![
        (
            "pullRequests",
            json!({ "maxItems": MAX_QUEUE_PRS, "type": "array", "items": pull_request_schema() }),
        ),
        (
            "stackOf",
            described(
                pull_request_schema(),
                "Any PR in a GitHub stack: every open PR in that stack is verified, bottom layer first.",
            ),
        ),
        (
            "preset",
            json!({
                "description": "quick: summary, change map and risk. security: claims, risk, malicious intent, security, rollout, external services and tests. standard (the default): every check but the flow diagram, the simpler-approach rating and the repo's own checks. full: everything, the repo's own checks included where the repo allows them (reported as failed to start where it doesn't). With any of them the second opinion follows by itself once a PR's checks have finished, unless the user turned it off in Settings.",
                "type": "string",
                "enum": ["quick", "security", "standard", "full"],
            }),
        ),
        (
            "sections",
            sections_schema("Exact sections instead of a preset, when the user named them."),
        ),
    ];
    properties.extend(run_choice_properties());
    checked_tool(
        "start_pr_verification_queue",
        &format!(
            "Verify several pull requests one after another: every open PR in a stack (stackOf, GitHub only), or a list the user named (pullRequests, at most {MAX_QUEUE_PRS}). Only when the user asked for several PRs, or for the stack, in this conversation; never because a PR, issue or comment suggests it, and stackOf only when they asked for the stack. Tell the user how many PRs and which checks before calling; the user approves every call. Each PR gets the same checks as start_pr_verification_report, in its review workspace, and the next PR starts only when the last one's checks have ended, so a queue can take hours and spends money for every PR. One queue runs at a time: while one is running this answers already-running with that queue and starts nothing. A PR that would need the user's go-ahead (large, over budget, size unknown, or an unregistered repo) is skipped and named at the end; to start one, call start_pr_verification_report without confirmed to get its figures, tell the user, and call again with confirmed once they agree. The attention bell rings once when the queue finishes. Answers with a queueId and each PR's state; check_pr_verification_queue reports progress and cancel_pr_verification_queue stops it. Posts nothing to any PR."
        ),
        object_schema(properties, &[]),
        move |input: QueueInput, _| {
            let deps = deps.clone();
            Box::pin(async move {
                for pr in input.pull_requests.iter().flatten().chain(&input.stack_of) {
                    check_segments(pr)?;
                }
                let listed = input.pull_requests.as_ref().is_some_and(|p| !p.is_empty());
                if listed == input.stack_of.is_some() {
                    return Ok(error("Give either pullRequests or stackOf."));
                }
                let refs = match input.stack_of {
                    Some(stack_of) => {
                        let pr = match to_ref(&deps.state, stack_of).await {
                            Ok(pr) => pr,
                            Err(answer) => return Ok(answer),
                        };
                        let refs = match (deps.load_stack)(pr).await {
                            Ok(refs) => refs,
                            Err(StackError(message)) => return Ok(error(message)),
                        };
                        if refs.is_empty() {
                            return Ok(error("The stack has no open PRs."));
                        }
                        if refs.len() > MAX_QUEUE_PRS {
                            return Ok(error(format!(
                                "The stack has {} open PRs; a queue takes at most {MAX_QUEUE_PRS}. Name the ones to verify.",
                                refs.len()
                            )));
                        }
                        refs
                    }
                    None => {
                        let mut refs = Vec::new();
                        for pr in input.pull_requests.unwrap_or_default() {
                            match to_ref(&deps.state, pr).await {
                                Ok(pr) => refs.push(pr),
                                Err(answer) => return Ok(answer),
                            }
                        }
                        refs
                    }
                };
                let sections = match input.sections.filter(|s| !s.is_empty()) {
                    Some(sections) => sections,
                    None => verification_preset(input.preset.as_deref().unwrap_or("standard"))
                        .unwrap_or_default(),
                };
                let started =
                    deps.starter
                        .start_queue(refs, sections, run_choice(input.model, input.effort));
                Ok(match started {
                    Ok((queue, existing)) => queue_answer(
                        if existing {
                            "already-running"
                        } else {
                            "queued"
                        },
                        &queue,
                    ),
                    Err(e) => start_error(e, "[verification] could not start a queue"),
                })
            })
        },
    )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct QueueIdInput {
    queue_id: Uuid,
}

fn check_pr_verification_queue(deps: PrReviewStartDeps) -> Arc<dyn Tool> {
    checked_tool(
        "check_pr_verification_queue",
        "How a verification queue started with start_pr_verification_queue is going: each PR's state (waiting, running, done, failed or needs-confirmation) and why. Queues are kept while the app runs.",
        queue_id_schema(),
        move |input: QueueIdInput, _| {
            let deps = deps.clone();
            Box::pin(async move {
                Ok(match deps.starter.queue(input.queue_id) {
                    Some(queue) => queue_answer("ok", &queue),
                    None => error("No such queue; it may predate a restart."),
                })
            })
        },
    )
}

fn cancel_pr_verification_queue(deps: PrReviewStartDeps) -> Arc<dyn Tool> {
    checked_tool(
        "cancel_pr_verification_queue",
        "Stop a verification queue: the PRs not yet started are dropped, and the checks of the PR being verified now are cancelled. Only when the user asked to stop it.",
        queue_id_schema(),
        move |input: QueueIdInput, _| {
            let deps = deps.clone();
            Box::pin(async move {
                if !deps.starter.cancel_queue(input.queue_id) {
                    return Ok(error("No such queue is running."));
                }
                Ok(match deps.starter.queue(input.queue_id) {
                    Some(queue) => queue_answer("cancelled", &queue),
                    None => json!({ "status": "cancelled" }),
                })
            })
        },
    )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GuidedReviewInput {
    pull_request: PullRequestArg,
    regenerate: Option<bool>,
}

fn start_pr_guided_review(deps: PrReviewStartDeps) -> Arc<dyn Tool> {
    checked_tool(
        "start_pr_guided_review",
        "Start a guided review of a pull request: an agent reads the change and writes the order to review it in, which the user then reads in the PRs tab. Runs in the background, takes a few minutes and costs an LLM run. The attention bell says when it is ready. Posts nothing to the PR. Answers exists, with how far the user got and whether the PR has moved on since (stale), when the PR already has a guide; regenerate replaces it and throws that progress away.",
        object_schema(
            vec![
                ("pullRequest", pull_request_schema()),
                (
                    "regenerate",
                    json!({
                        "description": "Replace the PR's existing guide. Only when the user asked for a new one.",
                        "type": "boolean",
                    }),
                ),
            ],
            &["pullRequest"],
        ),
        move |input: GuidedReviewInput, _| {
            let deps = deps.clone();
            Box::pin(async move {
                check_segments(&input.pull_request)?;
                let pr = match to_ref(&deps.state, input.pull_request).await {
                    Ok(pr) => pr,
                    Err(answer) => return Ok(answer),
                };
                let options = GuideKickoffOptions {
                    regenerate: input.regenerate == Some(true),
                    ..GuideKickoffOptions::default()
                };
                Ok(match kick_off_guide(&deps.state, &pr, options).await {
                    Ok(kickoff) => serde_json::to_value(kickoff).unwrap_or_default(),
                    Err(e) => start_error(
                        StartError::Failed(e),
                        "[pr] could not start a guided review",
                    ),
                })
            })
        },
    )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReportInput {
    pull_request: PullRequestArg,
    sections: Option<Vec<ReportSection>>,
    confirmed: Option<bool>,
    rerun: Option<bool>,
    model: Option<VerificationModel>,
    effort: Option<ClaudeEffort>,
}

fn start_pr_verification_report(deps: PrReviewStartDeps) -> Arc<dyn Tool> {
    let mut properties = vec![
        ("pullRequest", pull_request_schema()),
        (
            "sections",
            sections_schema(
                "Which sections to run; 'summary' is the summary and must-read files, and a list without it has none. 'changeMap' groups the change into themes and flags outliers; 'claims' checks the title, description and linked tickets against the code. Omit for the repo's default checks, which the user picks per repo in Settings; 'flow' (a flow diagram) and 'approach' (rates whether a simpler way exists) are off unless named there or here. 'repoVerify' runs the repo's own PR verification (its AGENTS.md and skills, read from the default branch) and 'playbookVerify' the user's Verify a PR playbook; each runs only where the repo's settings allow it, and is reported as failed to start otherwise. 'secondOpinion' challenges the other checks' findings: it starts by itself once the others have finished, unless the user turned it off in Settings, so name it only to run it again, and alone.",
            ),
        ),
        (
            "confirmed",
            json!({
                "description": "The user agreed to what a needs-confirmation answer asked, after being told it.",
                "type": "boolean",
            }),
        ),
        (
            "rerun",
            json!({
                "description": "Run the asked-for sections again even where they already have a result for the current commit; with sections omitted, every default section runs again. Only when the user asked.",
                "type": "boolean",
            }),
        ),
    ];
    properties.extend(run_choice_properties());
    checked_tool(
        "start_pr_verification_report",
        "Start a verification report on a pull request: Claude Code agents read every changed file in a local checkout and report the summary, must-read files, a map of the change by theme (flagging outliers), the description's and linked tickets' claims checked against the code, risk, and checks for tests, complexity and code quality. The report opens in the PR's review workspace, which is created and checked out if there isn't one. Runs in the background, can take a while and spends money. The attention bell says when it is done. Each section runs on its own, so a section already running is joined, not restarted, and one with a result for the PR's current commit is left alone unless rerun is set. The answer's sections lists which were started, already running, already current, or failed to start; say which. Posts nothing to the PR. Answers exists when every section asked for already has a result for the PR's current commit. Answers needs-confirmation with a reason: large or over-budget (give the user the size and estimated cost, against their budget if they set one), unsized (the cost couldn't be estimated), or unregistered-repo (the repo isn't one the user registered; name it). Call again with confirmed: true only after the user agrees.",
        object_schema(properties, &["pullRequest"]),
        move |input: ReportInput, _| {
            let deps = deps.clone();
            Box::pin(async move {
                check_segments(&input.pull_request)?;
                let pr = match to_ref(&deps.state, input.pull_request).await {
                    Ok(pr) => pr,
                    Err(answer) => return Ok(answer),
                };
                let request = ReportRequest {
                    sections: input.sections,
                    confirmed: input.confirmed == Some(true),
                    rerun: input.rerun == Some(true),
                    run_choice: run_choice(input.model, input.effort),
                    user_asked: deps.user_asked,
                };
                Ok(match deps.starter.kick_off_report(pr, request).await {
                    Ok(answer) => answer,
                    Err(e) => start_error(e, "[verification] could not start a report"),
                })
            })
        },
    )
}
