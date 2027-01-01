//! What a heads-down pass may do with nobody watching.
//!
//! Every built-in that would need the user's go-ahead on some turn goes
//! through [`decide_call`], and so does every MCP tool. A call the user hasn't
//! allowed is not run: it becomes an approval question on the Heads down page,
//! the pass moves on, and once the user approves, the same call runs on a
//! later pass. Nothing ever waits for the user.
//!
//! What the user allowed is decided from state a pass can't write. A pass
//! reads tickets, messages and recaps that anyone can author, so "this
//! workspace is linked to a stream" only counts when a chat turn made the
//! link, never when the pass did. A link the factory made is not the user's
//! go-ahead either: acting on a PR only the factory linked always asks.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex};

use chrono::{DateTime, Duration, Utc};
use regex::Regex;
use serde_json::Value;
use sqlx::PgPool;
use sqlx::types::Json;
use unicode_normalization::UnicodeNormalization;
use uuid::Uuid;

use super::attention::{
    MergeAnnouncement, MergeReview, MergeRisk, announce_merge, ask_user, has_pending_merge_alert,
    key_of, merge_key, was_announced,
};
use super::auto_approve::{
    AutoApproveCall, PassReview, PassReviewContext, approval_question, approval_situation,
    review_pass_call,
};
use super::merge_feedback::{
    MergeFeedbackLoader, MergeFeedbackResult, MergeSubject, PrFeedback, feedback_summary,
    hand_off_feedback, holds_merge, utf16_prefix, with_handoffs,
};
use super::reply_approvals::{
    PostApproval, is_agreed, is_posting_tool, post_approval, spend_go_ahead,
};
use super::service::{
    AutoApprovalInput, HeadsDownRun, QuestionInput, QuestionKind, denied_approval_exists,
    keeps_open_approval, may_run_passes, open_approval_exists, record_auto_approval,
    retire_outdated_approvals, spend_approval,
};
use crate::AppState;
use crate::features::agent_tools::risk::{
    self, CHAINING_WORDS, DEPLOY_WORDS, READ_VERBS, REVERT_WORDS, ToolRisk, effective_risk,
    runs_by_rating,
};
use crate::features::agent_tools::store::{ManagedTool, get_managed_tool};
use crate::features::agents::find_specialist;
use crate::features::chat::destructive_tools::{always_confirm, destructive};
use crate::features::chat::tool_family::{ToolFamily, ToolPolicy};
use crate::features::mcp::chat_tools::{
    ApprovalHooks, ApprovalRequest, ApprovalRequested, ToolReviewOutcome,
};
use crate::features::mcp::trust::trusted_server_ids;
use crate::features::pr::resolve_conflicts::SendInstruction;
use crate::features::web::extract::{StrippedText, strip_invisible};
use crate::features::work_streams::service::{OPEN_STREAM_STATUSES, canonical_pr_url, ref_key_of};
use crate::features::work_streams::ship::{AFTER_MERGE_STAGES, PrStateCheck, drop_safe_to_ship};
use crate::features::work_streams::types::{
    PrProvider, ShipStage, TicketProvider, WorkStreamLinkRef, WorkStreamShip,
};
use crate::features::workspaces::service::get_repo;
use crate::features::workspaces::service::{RepoRemote, parse_repo_remote};
use crate::pty::{MAX_INSTRUCTION_CHARS, sanitize_prompt_text};

/// Tools a pass never runs, so asking the user about them would be noise.
/// Answers are recorded by the page; heads-down mode doesn't start, stop,
/// pause or schedule itself; and memory is kept out of reach of a turn that
/// spends its time reading other people's text, since a planted "fact" would
/// outlive the pass.
pub const PASS_REFUSED_TOOLS: [&str; 19] = [
    "record_decision",
    "start_heads_down",
    "stop_heads_down",
    "pause_heads_down",
    "resume_heads_down",
    "set_heads_down_stop_time",
    // A pass proposes routines with its own create_routine instead.
    "save_heads_down_routine",
    "set_heads_down_routine_enabled",
    // A pass can suggest a specialist, which waits in Settings for the user.
    "create_specialist",
    "remember",
    "correct_memory",
    "confirm_memory",
    "link_entity",
    "take_note",
    // Only the user answers a factory gate or ends a run, and a note for a run
    // reaches an agent with its own permissions (`factory::tools`).
    "factory_answer",
    "factory_abandon_run",
    "factory_tell_run",
    // Queueing work and pausing a run are the user's calls, not a pass's.
    "factory_enqueue",
    "factory_pause_run",
];

/// A pass's own tools that always wait for the user. A routine's body reaches
/// every later pass as the user's own words, so one a pass wrote has to be one
/// the user read and approved.
pub const PASS_APPROVAL_TOOLS: [&str; 1] = ["create_routine"];

fn is_refused(tool: &str) -> bool {
    PASS_REFUSED_TOOLS.contains(&tool)
}

/// The built-ins a pass routes through [`decide_call`] rather than running
/// directly: every one that asks on some chat turn, plus the pass's own lists.
pub fn pass_confirmed_tools(families: &[ToolFamily]) -> BTreeSet<String> {
    let mut tools = always_confirm(families);
    tools.extend(destructive(families));
    tools.extend(
        PASS_APPROVAL_TOOLS
            .iter()
            .chain(PASS_REFUSED_TOOLS.iter())
            .map(|t| t.to_string()),
    );
    tools
}

/// Filing a ticket lands in the user's own tracker, where they see it.
/// Starting work is narrower, see [`starts_planned_work`].
const FILING_TOOLS: [&str; 1] = ["jira_create_issue"];

/// Most PRs one pass may prepare without asking; the routine asks for five.
pub const MAX_PREPS_PER_PASS: i64 = 5;

/// Tools that act on one workspace's session. Fine on a workspace the loop is pushing.
const WORKSPACE_TOOLS: [&str; 2] = ["send_workspace_instruction", "start_workspace_session"];

/// What a pass is told when a call is waiting on the user.
pub const QUEUED_FOR_APPROVAL: &str = "Not run: this needs the user's approval, and is now waiting for them on the Heads down page. Move on to other work. If they approve, the approval and its exact arguments show in a later pass's prompt: call it again with those arguments.";

pub const REFUSED: &str = "Not available in heads-down mode. Don't call it again in this pass.";

const DECIDING_FAILED: &str = "Not run: deciding whether it was allowed failed. Move on.";

pub const STOPPED: &str =
    "Not run: the user stopped or paused heads-down mode. End the pass now with finish_pass.";

pub const DENIED: &str = "Not run: the user denied this exact call. Don't call it again; find another way or ask them with ask_user.";

/// How long an approval can still be spent.
const APPROVAL_TTL: Duration = Duration::hours(24);

/// Grants are good for this run only, and for a day: what was approved may
/// not hold later. The user's own approval is their go-ahead at any hour.
pub(super) fn approvals_since(run: &HeadsDownRun) -> DateTime<Utc> {
    run.started_at.0.max(Utc::now() - APPROVAL_TTL)
}

fn string_arg<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

/// Finding and preparing reviews, in a pass the user's review-prep routine
/// was given to; any other pass asks, since a message or ticket it read could
/// name any PR. The review-scout specialist only reads, so it runs without
/// asking unless the user's own definition of it grants tools that act
/// unattended. Preparing a review clones and verifies a PR without running
/// its code, only in a repo the user registered and within any verification
/// budget they set, and at most [`MAX_PREPS_PER_PASS`] per pass: anything past
/// that asks.
async fn is_review_prep_call(
    state: &AppState,
    db: &PgPool,
    tool: &str,
    args: &Value,
    review_prep_since: Option<DateTime<Utc>>,
) -> sqlx::Result<bool> {
    let Some(since) = review_prep_since else {
        return Ok(false);
    };
    if tool == "delegate" {
        if string_arg(args, "specialist") != Some("review-scout") {
            return Ok(false);
        }
        let scout = find_specialist(state, "review-scout").await;
        return Ok(scout.is_some_and(|s| s.unattended.is_empty()));
    }
    if tool != "prep_pr_review" {
        return Ok(false);
    }
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM review_preps WHERE requested_at >= $1")
            .bind(since)
            .fetch_one(db)
            .await?;
    Ok(count < MAX_PREPS_PER_PASS)
}

fn open_statuses() -> Vec<&'static str> {
    OPEN_STREAM_STATUSES.iter().map(|s| s.as_str()).collect()
}

/// Whether something is linked, by a chat turn, to a stream that is still
/// open and not paused. A paused stream's work waits for the user's approval,
/// like work on no stream at all. A watch only reports, so a ticket or
/// workspace linked to one isn't work the user put in the loop's hands.
async fn is_chat_linked_to_open_stream(db: &PgPool, ref_key: &str) -> sqlx::Result<bool> {
    Ok(!chat_linked_to_open_streams(db, &[ref_key.to_string()])
        .await?
        .is_empty())
}

/// Which of `ref_keys` are linked the way [`is_chat_linked_to_open_stream`] asks.
async fn chat_linked_to_open_streams(
    db: &PgPool,
    ref_keys: &[String],
) -> sqlx::Result<HashSet<String>> {
    let linked: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT work_stream_links.ref_key FROM work_stream_links
         JOIN work_streams ON work_streams.id = work_stream_links.stream_id
         WHERE work_stream_links.ref_key = ANY($1) AND work_stream_links.created_by = 'chat'
           AND work_streams.kind = 'work' AND work_streams.status::text = ANY($2)
           AND work_streams.paused_at IS NULL",
    )
    .bind(ref_keys)
    .bind(open_statuses())
    .fetch_all(db)
    .await?;
    Ok(linked.into_iter().collect())
}

fn ticket_key(provider: TicketProvider, key: String) -> String {
    ref_key_of(&WorkStreamLinkRef::Ticket {
        provider,
        key,
        url: None,
    })
}

pub(super) fn workspace_key(workspace_id: Uuid) -> String {
    ref_key_of(&WorkStreamLinkRef::Workspace {
        workspace_id: workspace_id.to_string(),
    })
}

/// A workspace the loop is pushing: one a chat turn linked to an open stream,
/// or one that start-work opened for a ticket a chat turn linked to an open
/// stream. Start-work records which ticket it opened a workspace for, and a
/// pass can't write that record, so it can't pass off a workspace the user
/// started as one of its own.
pub async fn is_pushed_workspace(db: &PgPool, workspace_id: Uuid) -> sqlx::Result<bool> {
    if is_chat_linked_to_open_stream(db, &workspace_key(workspace_id)).await? {
        return Ok(true);
    }
    let tickets: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT provider, source_key, external_id FROM issue_links WHERE workspace_id = $1",
    )
    .bind(workspace_id)
    .fetch_all(db)
    .await?;
    for (provider, source_key, external_id) in tickets {
        let (provider, key) = match provider.as_str() {
            "github" => (
                TicketProvider::Github,
                format!("{source_key}#{external_id}"),
            ),
            "azure" => (TicketProvider::AzureBoards, external_id),
            _ => (TicketProvider::Jira, external_id),
        };
        if is_chat_linked_to_open_stream(db, &ticket_key(provider, key)).await? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Starting work the user planned: a ticket a chat turn linked to an open
/// stream. A ticket the pass found or filed from a message waits for
/// approval, because its text becomes an agent session's instructions. So
/// does every new session: its brief or task is text the pass chose, and a
/// task is one it can edit.
async fn starts_planned_work(db: &PgPool, tool: &str, args: &Value) -> sqlx::Result<bool> {
    match tool {
        "jira_start_work_on_issue" => {
            let Some(key) = string_arg(args, "key").filter(|k| !k.is_empty()) else {
                return Ok(false);
            };
            is_chat_linked_to_open_stream(db, &ticket_key(TicketProvider::Jira, key.into())).await
        }
        "start_work_on_issue" => {
            let repo_id = string_arg(args, "repoId").and_then(|id| Uuid::parse_str(id).ok());
            let number = args.get("issueNumber").and_then(Value::as_f64);
            let (Some(repo_id), Some(number)) = (repo_id, number) else {
                return Ok(false);
            };
            let Some(repo) = get_repo(db, repo_id).await? else {
                return Ok(false);
            };
            let key = format!("{}/{}#{}", repo.owner, repo.repo, js_number(number));
            is_chat_linked_to_open_stream(db, &ticket_key(TicketProvider::Github, key)).await
        }
        _ => Ok(false),
    }
}

/// A number as JavaScript prints it: whole numbers without a fraction.
fn js_number(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        n.to_string()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallDecision {
    Run,
    Ask,
    Refuse,
    Denied,
    Stopped,
}

#[derive(Debug, Clone, Copy)]
pub struct DecideOptions {
    /// Outside working hours a merge waits for the user, even through a tool
    /// they let run unattended or a session the loop may steer.
    pub within_working_hours: bool,
    /// True for a merge held back by open review feedback, or feedback that
    /// couldn't be checked: like a merge outside working hours, it needs the user.
    pub merge_held: bool,
    /// When the pass started, set only when it was given the review-prep
    /// routine: the preps it made since then count toward [`MAX_PREPS_PER_PASS`].
    pub review_prep_since: Option<DateTime<Utc>>,
    /// The call ships a PR the user marked safe to ship, still at the commit
    /// they marked; see [`is_safe_to_ship_call`].
    pub safe_to_ship: bool,
}

impl Default for DecideOptions {
    fn default() -> Self {
        Self {
            within_working_hours: true,
            merge_held: false,
            review_prep_since: None,
            safe_to_ship: false,
        }
    }
}

fn is_high_risk(listed: &ManagedTool) -> bool {
    effective_risk(&listed.tool) == Some(ToolRisk::High)
}

/// The registry's row for the definition the pass is calling. `None` when the
/// two differ, since another instance can sync the server while a pass runs.
async fn listed_as_called(
    db: &PgPool,
    tool: &str,
    content_hash: Option<&str>,
) -> sqlx::Result<Option<ManagedTool>> {
    let listed = get_managed_tool(db, tool).await?;
    Ok(listed.filter(|t| content_hash == Some(t.tool.content_hash.as_str())))
}

async fn is_turned_off(db: &PgPool, tool: &str) -> sqlx::Result<bool> {
    let listed = get_managed_tool(db, tool).await?;
    Ok(listed.is_some_and(|t| t.tool.policy == ToolPolicy::Disabled))
}

/// Whether the user's settings let a pass call this MCP tool without asking:
/// they allowed it here, or it runs by its rating. A high-risk tool always asks.
async fn may_run_unasked(
    state: &AppState,
    db: &PgPool,
    tool: &str,
    content_hash: Option<&str>,
) -> sqlx::Result<bool> {
    let Some(listed) = listed_as_called(db, tool, content_hash).await? else {
        return Ok(false);
    };
    if is_high_risk(&listed) {
        return Ok(false);
    }
    Ok(listed.heads_down || runs_by_rating(&listed.tool, &trusted_server_ids(state).await))
}

/// Whether a pass may make this call now. `tool` is a built-in's name or an
/// MCP tool's registry id, and `content_hash` is of the definition an MCP call
/// is for.
pub async fn decide_call(
    state: &AppState,
    db: &PgPool,
    run: &HeadsDownRun,
    tool: &str,
    content_hash: Option<&str>,
    args: &Value,
    opts: DecideOptions,
) -> sqlx::Result<CallDecision> {
    if is_refused(tool) {
        return Ok(CallDecision::Refuse);
    }
    // Stopped, paused or past its stop time, here or on another instance:
    // nothing more runs, whatever the pass is still doing.
    if !may_run_passes(db, run.id).await? {
        return Ok(CallDecision::Stopped);
    }
    if FILING_TOOLS.contains(&tool) {
        return Ok(CallDecision::Run);
    }
    if is_review_prep_call(state, db, tool, args, opts.review_prep_since).await? {
        return Ok(CallDecision::Run);
    }
    if starts_planned_work(db, tool, args).await? {
        return Ok(CallDecision::Run);
    }
    let merge_off_hours = !opts.within_working_hours && is_merge_call(tool, args);
    // Review prep and planned work above only read a PR or start on a ticket.
    // Anything past here that acts on a factory PR waits for the user, even
    // through a tool allowed unattended or a session the loop may steer: the
    // user or the factory itself merges it, and the factory's links aren't their
    // go-ahead. Their own approval of the exact call below still is.
    let factory_pr = touches_factory_pr(db, tool, args).await?;
    // Marking the PR safe to ship was the user's go-ahead for what shipping
    // it takes, deploys included. A revert still asks, and so does a merge
    // outside working hours or one held for open review feedback, and
    // anything that acts on a factory PR.
    if opts.safe_to_ship
        && !opts.merge_held
        && !merge_off_hours
        && !factory_pr
        && !is_revert_call(tool, args)
    {
        return Ok(CallDecision::Run);
    }
    let needs_user =
        opts.merge_held || merge_off_hours || reverts_or_deploys(tool, args) || factory_pr;
    if WORKSPACE_TOOLS.contains(&tool)
        && !needs_user
        && let Some(workspace_id) =
            string_arg(args, "workspaceId").and_then(|id| Uuid::parse_str(id).ok())
        && may_steer_workspace(db, workspace_id).await?
    {
        return Ok(CallDecision::Run);
    }
    let since = approvals_since(run);
    let is_mcp = tool.starts_with("mcp:");
    // A post takes a go-ahead for this exact message, whatever the user allowed
    // its tool, and needs nothing more than that.
    let posts = is_posting_tool(state, tool).await;
    // A tool turned off while the pass runs is still in the pass's toolset, and
    // a go-ahead given before that mustn't send through it.
    if posts && is_turned_off(db, tool).await? {
        return Ok(CallDecision::Refuse);
    }
    let approved = if posts {
        spend_go_ahead(db, tool, content_hash, args, since).await?
    } else {
        spend_approval(db, tool, content_hash, args, since).await?
    };
    if approved {
        return Ok(CallDecision::Run);
    }
    // Here too, since a call that runs without asking raises no question.
    if let Some(tool_hash) = content_hash {
        retire_outdated_approvals(db, tool, tool_hash, args).await?;
    }
    if denied_approval_exists(db, tool, args, run.started_at.0).await?
        && !(posts && is_agreed(db, tool, args, since).await?)
    {
        return Ok(CallDecision::Denied);
    }
    // Checked after the user's answers to this exact call, which outrank what
    // they allowed for the tool. One still waiting for an answer keeps waiting,
    // since the user may not have read it.
    if is_mcp
        && !posts
        && !needs_user
        && may_run_unasked(state, db, tool, content_hash).await?
        && !open_approval_exists(db, tool, args).await?
    {
        return Ok(CallDecision::Run);
    }
    Ok(CallDecision::Ask)
}

/// Argument names MCP tools use for a PR's number, GitHub's, Azure's and GitLab's.
const PR_NUMBER_ARGS: [&str; 10] = [
    "pullNumber",
    "pull_number",
    "prNumber",
    "pr_number",
    "pullRequestId",
    "merge_request_iid",
    "mergeRequestIid",
    "iid",
    "number",
    "pr",
];

// Owner and repo characters are spelled out as ASCII, as JavaScript's `\w` is.
const PR_URL: &str = r"github\.com/([A-Za-z0-9_.-]+)/([A-Za-z0-9_.-]+)/pull/(\d+)";

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a valid pattern")
}

static PR_URL_RE: LazyLock<Regex> = LazyLock::new(|| regex(PR_URL));

/// Tool names that merge a PR: `merge_pull_request`, `mergePullRequest`,
/// `merge`, … Turning on auto-merge or putting a PR in a merge queue merges it
/// later with nobody asked again, so `enable_auto_merge` and
/// `add_to_merge_queue` count too.
static MERGE_TOOL: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)^(merge|squash_merge|accept_merge_request|complete_pull_request)|merge_?(pull_?request|pr|merge_?request|mr)$|auto_?merge|merge_?queue|enqueue_?(pull_?request|pr)\b",
    )
});

/// Tools that back out of an auto-merge or a queue, which merges nothing.
static STOPS_A_MERGE: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?i)^(disable|remove|dequeue|cancel|delete)"));

/// Tools that only read about merges, like `get_merge_status` or `list_merged_prs`.
static READS_ABOUT_MERGES: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?i)^(get|list|search|check|can|is|has)|status|base|mergeab|merged"));

/// A positive whole number from an argument given as a number or as digits.
fn pr_number_arg(args: &Value, key: &str) -> Option<i64> {
    let value = match args.get(key)? {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => s.trim().parse::<f64>().ok()?,
        _ => return None,
    };
    (value.fract() == 0.0 && value > 0.0 && value < 9e15).then_some(value as i64)
}

pub(super) fn tool_name(tool: &str) -> &str {
    tool.rsplit(':').next().unwrap_or(tool)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeTarget {
    /// "owner/repo", or empty when the arguments don't name one.
    pub repo: String,
    pub number: i64,
}

/// The PR an MCP call merges, when it looks like a merge: a tool named like
/// `merge_pull_request` with a PR number or URL in its arguments.
pub fn merge_call_target(tool: &str, args: &Value) -> Option<MergeTarget> {
    if !tool.starts_with("mcp:") {
        return None;
    }
    let name = tool_name(tool);
    if !MERGE_TOOL.is_match(name)
        || READS_ABOUT_MERGES.is_match(name)
        || STOPS_A_MERGE.is_match(name)
    {
        return None;
    }
    pr_target_in_args(args)
}

/// The PR a call's arguments name: a GitHub PR URL, or a PR number with the
/// repo beside it. The repo is empty when the arguments give only a number.
fn pr_target_in_args(args: &Value) -> Option<MergeTarget> {
    for key in ["url", "prUrl", "pr_url", "pullRequestUrl"] {
        if let Some(m) = string_arg(args, key).and_then(|url| PR_URL_RE.captures(url)) {
            return Some(MergeTarget {
                repo: format!("{}/{}", &m[1], &m[2]),
                number: m[3].parse().ok()?,
            });
        }
    }
    let number = PR_NUMBER_ARGS
        .iter()
        .find_map(|key| pr_number_arg(args, key))?;
    let owner = string_arg(args, "owner").filter(|o| !o.is_empty());
    let repo = string_arg(args, "repo")
        .or_else(|| string_arg(args, "repository"))
        .filter(|r| !r.is_empty());
    let repo = match (owner, repo) {
        (Some(owner), Some(repo)) => format!("{owner}/{repo}"),
        (_, Some(repo)) if repo.contains('/') => repo.to_string(),
        _ => String::new(),
    };
    Some(MergeTarget { repo, number })
}

/// The one PR a call's arguments name with its repo, or `None` when anything
/// else in them names another PR, since the tool may act on either.
pub(super) fn only_pr_named(args: &Value) -> Option<MergeTarget> {
    let target = pr_target_in_args(args).filter(|t| !t.repo.is_empty())?;
    let (owner, repo) = target.repo.split_once('/')?;
    let is_target = |repo: &str, number: i64| {
        number == target.number && repo.eq_ignore_ascii_case(&target.repo)
    };
    let facts = ArgFacts::of(args);
    let another_repo = string_arg(args, "owner").is_some_and(|o| !o.eq_ignore_ascii_case(owner))
        || ["repo", "repository"]
            .iter()
            .filter_map(|key| string_arg(args, key))
            .any(|r| !r.eq_ignore_ascii_case(repo) && !r.eq_ignore_ascii_case(&target.repo));
    let another_number = names_another_number(args, target.number);
    let another_in_text = facts.strings.iter().any(|text| {
        let refs = pr_refs_in(text);
        refs.named.iter().any(|r| !is_target(&r.repo, r.number))
            || refs.bare_numbers.iter().any(|n| *n != target.number)
    });
    (!another_repo && !another_number && !another_in_text).then_some(target)
}

/// Whether a key that numbers a PR, at any depth, holds anything but
/// `number`. GitHub's own comment tool takes a PR as `issue_number`, and a
/// node ID can't be told apart from another PR's.
fn names_another_number(value: &Value, number: i64) -> bool {
    let numbers_a_pr = |key: &str| {
        let lower = key.to_lowercase();
        PR_NUMBER_ARGS.contains(&key)
            || ["number", "issue", "pullrequestid", "pull_request_id"]
                .iter()
                .any(|word| lower.contains(word))
    };
    match value {
        Value::Object(map) => map.iter().any(|(key, v)| {
            let differs = numbers_a_pr(key)
                && (v.is_number() || v.is_string())
                && pr_number_arg(value, key) != Some(number);
            differs || names_another_number(v, number)
        }),
        Value::Array(items) => items.iter().any(|v| names_another_number(v, number)),
        _ => false,
    }
}

static NOT_A_PR_MERGE: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?i)merge conflicts?|merge (in )?(the )?(main|master|base|origin)\b"));
static MERGES_LATER: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?i)\bauto[- ]?merge\b|\bmerge[- ]queue\b"));
static NAMES_PR: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"(?i)\b(PRs?|pull requests?)\b|#\d+|/(?:pull|pulls|pullrequest|merge_requests)/\d+")
});
static MERGE_VERB: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?i)\b(squash[- ])?merge\b|\benqueue\b"));

static MERGE_CONFLICT: LazyLock<Regex> = LazyLock::new(|| regex(r"(?i)merge conflicts?"));

/// "Merge the base PR", which [`NOT_A_PR_MERGE`] would take for the base branch.
static MERGES_BASE_PR: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)\bmerge (?:in )?(?:the )?(?:main|master|base) (?:branch )?(?:PRs?\b|pull requests?\b|\S*#\d)",
    )
});

/// Taking in the base branch, as in "fetch main and merge it" or "get main
/// merged into PR #12", and files named like a branch or a verb (`main.rs`).
static UPDATES_BRANCH: LazyLock<Regex> = LazyLock::new(|| {
    regex(concat!(
        r"(?i)\b(?:fetch|pull|get|take)\s+(?:(?:the|latest)\s+)*(?:origin/)?(?:main|master|base|upstream)(?:\s+branch)?",
        r"\s*[,.]?\s*(?:and then\s+|and\s+|then\s+)?merge\s+(?:it|this|that)\b",
        r"|\bmerg(?:e|ing)\s+(?:in\s+)?(?:the\s+)?(?:latest\s+)?(?:origin/)?(?:main|master|base|origin)\b",
        r"|\b(?:main|master|base(?:\s+branch)?)\s+(?:(?:is|gets|has been)\s+)?merged\s+in(?:to)?\b",
        r"|\b(?:main|master|ship|land|merge)\.[a-z]{1,4}\b",
    ))
});

/// "Keep going until PR #12 is merged". Read before [`WAITS_ON_A_MERGE`] is
/// taken out, which would hide it.
static MERGED_IS_THE_GOAL: LazyLock<Regex> = LazyLock::new(|| {
    regex(concat!(
        r"(?i)\b(?:stop|keep|carry on|continue|work|working|stay|finish|complete)\b(?:[^.:?!;]|[.:]\S)*\buntil\b",
        r"(?:[^.:?!;]|[.:]\S)*\b(?:merged|merges|landed|lands|shipped|ships)\b",
        r"|\b(?:done|finished|stop|stop only)\s+(?:when|once|after)\b(?:[^.:?!;]|[.:]\S)*\b(?:merged|merges|landed|lands|shipped|ships)\b",
    ))
});

/// Phrases that mention merging or shipping without asking for it: a merge
/// that other work waits for ("now that #11 is merged"), what stops a merge,
/// the text of a PR, and Yarvis's own ship streams.
static WAITS_ON_A_MERGE: LazyLock<Regex> = LazyLock::new(|| {
    regex(concat!(
        r"(?i)\b(?:now that|since|because|after|once|when|if|whether|until)\s+",
        r"(?:(?:the|that|this|its?|your|base|parent|bottom|lower|PRs?|pull|requests?|branch|[\w./-]*#?\d+)(?:['’]s)?\s+)+",
        r"(?:(?:is|are|was|were|has|have|had|been|gets|got|already|just|now)\s+)*merged\b",
        r"|\bfrom merging\b|\bship (?:streams?|stages?)\b",
        r"|\b(?:PRs?|pull requests?)\s+(?:description|template|title|body|checklist)\b",
    ))
});

/// "Make sure PR #12 is merged". Read before [`ALREADY_MERGED`] is taken out,
/// since "is merged" on its own reports a merge rather than asking for one.
///
/// Here and below, `(?:[^.:?!;]|[.:]\S)*` runs to the end of the sentence. A dot
/// or colon inside a name or link doesn't end it, and neither does a line
/// break, which is typed as a space.
static ENSURES_MERGED: LazyLock<Regex> = LazyLock::new(|| {
    regex(concat!(
        r"(?i)\b(?:make sure|be sure|ensure|see to it|see that)\b(?:[^.:?!;]|[.:]\S)*\b(?:merged|merges|landed|lands|shipped|ships)\b",
        // Only with a "by", since "confirm PR #11 is merged" alone asks for a check.
        r"|\bconfirm\b(?:[^.:?!;]|[.:]\S)*\b(?:merged|landed|shipped)\s+by\b",
    ))
});

static ALREADY_MERGED: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)\b(?:is|are|was|were|has|have|had|been|got|already|just|recently)\s+(?:merged|landed|shipped)\b",
    )
});

/// Ways to ask for a merge that count once the instruction names a PR. A bare
/// "land" or "ship" has to start a clause or be about a PR, so "we ship to
/// Canada" doesn't count.
static ASKS_TO_MERGE_PR: LazyLock<Regex> = LazyLock::new(|| {
    regex(concat!(
        r"(?i)\bmerging\b",
        r"|(?:^|[.,;:!?\n]\s*|\b(?:and|then|please|now|to|can|should|must|don['’]?t|not)\s+)(?:land|ship)\b",
        r"|\b(?:land|ship)\s+(?:(?:it|this|that|them|both)\b|(?:\S+\s+){0,4}?(?:PRs?\b|pull requests?\b|\S*#\d|\S*/(?:pull|pulls|pullrequest|merge_requests)/\d))",
        r"|\b(?:landing|shipping)\s+(?:(?:it|this|that|them|both)\b|(?:the\s+|your\s+)?(?:PRs?\b|pull requests?\b|\S*#\d|\S*/pull/\d))",
        r"|\bcomplet(?:e|ing)\s+(?:the\s+|your\s+)?(?:PRs?\b|pull requests?\b|\S*#\d|\S*/pull/\d)",
        r"|\b(?:set|turn on|enable)\b(?:[^.:?!;]|[.:]\S)*\bauto[- ]?complete\b",
        r"|\bbe\s+(?:merged|landed|shipped)\b",
        r"|\b(?:get|getting|have|want|need|needs|like)\b(?:[^.:?!;]|[.:]\S)*\b(?:merged|landed|shipped)\b",
        r"|\b(?:get|getting|put|bring|pull|push|take|integrate)\b(?:[^.:?!;]|[.:]\S)*\binto\s+(?:the\s+)?(?:main|master|trunk)\b",
    ))
});

/// Ways to ask for a merge that count with no PR named, since a session takes
/// them to mean its own. A bare "merge" has to start a clause, so "the deep
/// merge when both are null" doesn't count.
static ASKS_TO_MERGE_OWN_PR: LazyLock<Regex> = LazyLock::new(|| {
    regex(concat!(
        r"(?i)\b(?:land|ship)\s+(?:it|this|that|(?:your|the)\s+(?:branch|work|changes))\b",
        r"|\bget\s+(?:it|this|that)\s+(?:merged|landed|shipped)\b",
        r"|\bmerge\s+(?:it|this|that|(?:your|the|this)\s+(?:branch|work|changes))\s*",
        r"(?:$|[.,;:!?)–—-]|\b(?:now|once|when|after|if|as|and|then|in|into it|for|today|tonight|please|yourself)\b)",
        r"|(?:^|[.,;:!?\n]\s*|\b(?:and|then|please|now|to|can)\s+)(?:squash[- ])?merge\s*(?:$|[.,;!?]|\b(?:now|once|when|after|if|as soon as)\b)",
        r"|\bgo ahead and merge\b|\b(?:squash|rebase|approve) and merge\b|\bmerge button\b",
        r"|\bmerge\s+(?:\S+\s+){0,4}(?:in)?to\s+(?:the\s+)?(?:main|master|trunk|default branch|base branch)\b",
    ))
});

/// Whether an instruction to a workspace's session asks it to merge a PR.
///
/// - With a PR named, "merge" or "enqueue" counts, and so does asking to land
///   it, ship it or get it merged. Even "don't merge PR #12 until CI is green"
///   counts, since a session reads it as a merge once CI is green.
/// - With no PR named, auto-merge, a merge queue and phrases like "merge it"
///   count, since a session takes them to mean its own PR.
/// - Merge conflicts, taking in the base branch and a merge that already
///   happened ("rebase now that #11 is merged") don't count.
///
/// When unsure it leans towards counting: one missed here skips the feedback
/// check, the working-hours hold and the merge alert. Invisible and fullwidth
/// characters are read as the text they hide or stand for.
///
/// This is a best-effort net. A list of words can't catch every way to ask for
/// a merge, so `false` alone is no proof that an instruction merges nothing.
pub fn is_merge_instruction(instruction: Option<&str>) -> bool {
    let Some(instruction) = instruction.filter(|i| !i.is_empty()) else {
        return false;
    };
    let instruction = readable(instruction);
    let text = NOT_A_PR_MERGE.replace_all(&instruction, "");
    if MERGES_LATER.is_match(&text) || MERGES_BASE_PR.is_match(&instruction) {
        return true;
    }
    let names_pr = NAMES_PR.is_match(&text);
    if names_pr && MERGE_VERB.is_match(&text) {
        return true;
    }
    // The looser patterns below read the whole instruction, less the phrases
    // that would fool them. The two checks above never see those removed.
    let text = MERGE_CONFLICT.replace_all(&instruction, "");
    let text = UPDATES_BRANCH.replace_all(&text, "");
    if ASKS_TO_MERGE_OWN_PR.is_match(&text) {
        return true;
    }
    if !names_pr {
        return false;
    }
    if MERGED_IS_THE_GOAL.is_match(&text) {
        return true;
    }
    let text = WAITS_ON_A_MERGE.replace_all(&text, "");
    ENSURES_MERGED.is_match(&text)
        || ASKS_TO_MERGE_PR.is_match(&ALREADY_MERGED.replace_all(&text, ""))
}

/// What a call types into a workspace's session: the outer `None` for a call
/// that types nothing, the inner one when its text argument is missing. A
/// slash command is checked as the whole line, since a skill's name
/// (`/merge-pr`) can ask for a merge as plainly as its arguments can.
fn session_text(tool: &str, args: &Value) -> Option<Option<String>> {
    match tool {
        "send_workspace_instruction" => Some(string_arg(args, "instruction").map(String::from)),
        "send_workspace_slash_command" => {
            let Some(command) = string_arg(args, "command").filter(|c| !c.is_empty()) else {
                return Some(None);
            };
            Some(Some(match string_arg(args, "arguments") {
                Some(rest) if !rest.is_empty() => format!("{command} {rest}"),
                _ => command.to_string(),
            }))
        }
        _ => None,
    }
}

/// The words in the name of an MCP tool given by its id.
pub(super) fn name_words(tool: &str) -> Vec<String> {
    risk::name_words(tool_name(tool))
}

/// Whether an MCP tool only reads: it starts with a read verb and chains no other action.
pub(super) fn is_read_only_name(words: &[String]) -> bool {
    words
        .first()
        .is_some_and(|w| READ_VERBS.contains(&w.as_str()))
        && !words.iter().any(|w| CHAINING_WORDS.contains(&w.as_str()))
}

fn names_action(tool: &str, action_words: &[&str]) -> bool {
    if !tool.starts_with("mcp:") {
        return false;
    }
    let words = name_words(tool);
    words.iter().any(|w| action_words.contains(&w.as_str())) && !is_read_only_name(&words)
}

/// An MCP tool named like a revert or rollback that isn't only reading about one.
fn is_revert_tool(tool: &str) -> bool {
    names_action(tool, REVERT_WORDS)
}

/// An MCP tool named like a deploy or release that isn't only reading about one.
fn is_deploy_tool(tool: &str) -> bool {
    names_action(tool, DEPLOY_WORDS)
}

static REVERT_VERB: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)\b(revert(s|ed|ing)?|roll(s|ed|ing)?[ -]?back|rollback|undo(es|ne|ing)?|back(s|ed|ing)? out)\b",
    )
});

/// What a revert has to name to be about shipped work: a PR, merge, commit (or SHA), deploy or branch.
static SHIPPED_WORK: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)\b(PRs?|pull requests?|merges?|commits?|deploy\w*|releases?|prod|production|main|master)\b|#\d+|\b[0-9a-f]{7,40}\b",
    )
});

/// Deploying, or shipping, promoting, releasing or rolling out to production
/// within one sentence (`[^.\n]*`).
static DEPLOY_VERB: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)\b(re-?)?deploy(s|ed|ing|ments?)?\b|\brollout\b|\b(ship|promote|release|roll(s|ing)?[ -]?out)\b[^.\n]*\bprod(uction)?\b",
    )
});

/// Drops invisible characters and folds compatibility lookalikes (NFKC), so
/// neither can hide a word.
fn readable(text: &str) -> String {
    strip_invisible(text).text.nfkc().collect()
}

/// Whether an instruction to a workspace's session reverts shipped work or
/// deploys. Reverting a line in the session's own branch ("revert your change
/// to foo.ts") doesn't count, so a revert has to name shipped work. It reads
/// words, so it is a best-effort net: it asks about "fix the deploy script"
/// too, and can miss a revert phrased some other way, or written with
/// lookalike letters from another alphabet.
pub fn is_revert_or_deploy_instruction(instruction: Option<&str>) -> bool {
    let Some(instruction) = instruction.filter(|i| !i.is_empty()) else {
        return false;
    };
    let text = readable(instruction);
    is_revert_text(&text) || DEPLOY_VERB.is_match(&text)
}

fn is_revert_text(readable_text: &str) -> bool {
    REVERT_VERB.is_match(readable_text) && SHIPPED_WORK.is_match(readable_text)
}

/// A call that reverts shipped work: an MCP revert or rollback tool, or
/// telling a workspace's session to revert or roll back. The part of
/// [`reverts_or_deploys`] that waits for the user even on a PR they marked
/// safe to ship.
fn is_revert_call(tool: &str, args: &Value) -> bool {
    match session_text(tool, args) {
        Some(told) => told.is_some_and(|told| is_revert_text(&readable(&told))),
        None => is_revert_tool(tool),
    }
}

/// A call that reverts shipped work or deploys: an MCP revert or rollback
/// tool, or telling a workspace's session to revert, roll back or deploy.
/// These wait for the user every time, even on a workspace the loop may steer
/// or with a tool allowed for heads-down mode. An MCP deploy tool isn't one: its
/// high rating makes it ask, until the user rates it a write and allows it.
pub fn reverts_or_deploys(tool: &str, args: &Value) -> bool {
    match session_text(tool, args) {
        Some(told) => is_revert_or_deploy_instruction(told.as_deref()),
        None => is_revert_tool(tool),
    }
}

/// Calls the decision model never approves: reverts and deploys of every kind.
fn never_auto_approved(tool: &str, args: &Value) -> bool {
    reverts_or_deploys(tool, args) || is_deploy_tool(tool)
}

/// Whether a workspace's PR is on an open ship stream that has merged it.
/// From there anything the session is told can reach production, whatever
/// the wording, so every instruction waits for the user. The workspace counts
/// when a stream links it, or links a PR the workspace has.
async fn ships_merged_work(db: &PgPool, workspace_id: Uuid) -> sqlx::Result<bool> {
    let mut ref_keys = vec![workspace_key(workspace_id)];
    ref_keys.extend(workspace_pr_keys(db, workspace_id).await?);
    let stages: Vec<&str> = AFTER_MERGE_STAGES.iter().map(|s| s.as_str()).collect();
    sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM work_stream_links
             JOIN work_streams ON work_streams.id = work_stream_links.stream_id
             WHERE work_stream_links.ref_key = ANY($1) AND work_streams.status::text = ANY($2)
               AND work_streams.ship->>'stage' = ANY($3))",
    )
    .bind(ref_keys)
    .bind(open_statuses())
    .bind(stages)
    .fetch_one(db)
    .await
}

/// Whether a pass may type into a workspace's session without asking: one it is
/// pushing, before its PR has merged.
async fn may_steer_workspace(db: &PgPool, workspace_id: Uuid) -> sqlx::Result<bool> {
    Ok(
        is_pushed_workspace(db, workspace_id).await?
            && !ships_merged_work(db, workspace_id).await?,
    )
}

/// The PRs a workspace opened from its own branch, the ones whose head branch
/// is the workspace's. A PR linked to it from elsewhere doesn't count, since
/// an agent can link one.
async fn own_pr_urls(db: &PgPool, workspace_id: Uuid) -> sqlx::Result<Vec<String>> {
    let urls: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT workspace_repo_pr.pr_url FROM workspace_repo_pr
         JOIN workspace_repos ON workspace_repos.id = workspace_repo_pr.workspace_repo_id
         WHERE workspace_repos.workspace_id = $1 AND NOT workspace_repo_pr.dismissed
           AND workspace_repo_pr.head_branch = workspace_repos.branch",
    )
    .bind(workspace_id)
    .fetch_all(db)
    .await?;
    // A PR that hasn't been polled has no URL yet. It stays in the list as an
    // empty one, so the workspace doesn't look like it has one PR fewer.
    Ok(urls
        .into_iter()
        .map(|u| canonical_pr_url(&u.unwrap_or_default()))
        .collect())
}

fn has_only_pr(own_prs: &[String], url: &str) -> bool {
    !own_prs.is_empty() && own_prs.iter().all(|own| own == url)
}

/// Asks a session to change the PR's code, which would ship a commit the user
/// never marked. Merging a branch counts, since [`is_merge_instruction`] doesn't
/// catch that. "merged" counts only after "get", so "now that PR #12 is merged,
/// deploy it" still runs.
static CHANGES_CODE: LazyLock<Regex> = LazyLock::new(|| {
    regex(concat!(
        r"(?i)\b(commit(s|ted|ting)?|(force[- ]?)?push(es|ed|ing)?|amend(s|ed|ing)?|rebas(e|es|ed|ing)",
        r"|cherry[- ]?pick(s|ed|ing)?|reset(s|ting)?|merg(e|es|ing)|land",
        r"|get\b(?:[^.?!;]|\.\S)*\b(merged|landed))\b",
    ))
});

/// What merge tools call the commit a PR's head must still be at: GitHub's MCP
/// server (in either case style), and GitLab ones, which use the REST API's name.
const EXPECTED_HEAD_ARGS: [&str; 3] = ["expectedHeadSha", "expected_head_sha", "sha"];

/// Merge tools that merge later rather than now, like `enable_auto_merge`.
static MERGES_LATER_TOOL: LazyLock<Regex> = LazyLock::new(|| regex(r"(?i)auto|queue|when|schedul"));

/// Arguments that make a merge tool merge later, like GitLab's
/// `merge_when_pipeline_succeeds`.
static MERGES_LATER_ARG: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?i)^auto$|auto_?(merge|complete)|merge_?when|queue"));

/// Whether an instruction is nothing but the `gh pr merge` command that merges
/// `ship`'s PR now and only at `sha`. Any other wording could have the session
/// merge a later commit, another PR, or past the branch rules, and no list of
/// words would catch every way to say so.
fn is_pinned_merge_command(instruction: &str, ship: &WorkStreamShip, sha: &str) -> bool {
    // Split on spaces alone: a line break would end the command early.
    let mut words = instruction.trim().split(' ').filter(|w| !w.is_empty());
    if ["gh", "pr", "merge"]
        .iter()
        .any(|word| words.next() != Some(word))
    {
        return false;
    }
    let (mut names_pr, mut pinned) = (false, false);
    while let Some(word) = words.next() {
        match word {
            "--squash" | "--merge" | "--rebase" | "--delete-branch" => {}
            "--match-head-commit" if !pinned && words.next() == Some(sha) => pinned = true,
            _ if !pinned && word.strip_prefix("--match-head-commit=") == Some(sha) => pinned = true,
            _ if !names_pr && (word == ship.number.to_string() || word == ship.url) => {
                names_pr = true;
            }
            _ => return false,
        }
    }
    names_pr && pinned
}

/// Whether an MCP merge call merges right away and only at `sha`. The tool has
/// to declare the argument that names the commit, since a server may ignore
/// one it doesn't know and merge whatever the head is.
fn merges_now_at(tool: &str, schema: Option<&Value>, args: &Value, sha: &str) -> bool {
    let Some(map) = args.as_object() else {
        return false;
    };
    let is_off = |value: &Value| match value {
        Value::Null | Value::Bool(false) => true,
        Value::String(s) => s.is_empty() || s.eq_ignore_ascii_case("false"),
        _ => false,
    };
    let later = MERGES_LATER_TOOL.is_match(tool_name(tool))
        || map
            .iter()
            .any(|(key, value)| MERGES_LATER_ARG.is_match(key) && !is_off(value));
    let declared = |key: &str| {
        schema
            .and_then(|s| s.get("properties"))
            .is_some_and(|p| p.get(key).is_some())
    };
    let heads: Vec<&Value> = EXPECTED_HEAD_ARGS
        .iter()
        .filter(|key| declared(key))
        .filter_map(|key| map.get(*key))
        .collect();
    !later && !heads.is_empty() && heads.iter().all(|head| head.as_str() == Some(sha))
}

/// The ship streams with a safe-to-ship mark that are open, not paused and not
/// done: all of them, or just `only`.
async fn marked_streams(
    db: &PgPool,
    only: Option<Uuid>,
) -> sqlx::Result<Vec<(Uuid, Json<WorkStreamShip>)>> {
    sqlx::query_as(
        "SELECT id, ship FROM work_streams
         WHERE ship->'safeToShip' IS NOT NULL AND ship->>'stage' <> 'done'
           AND status::text = ANY($1) AND paused_at IS NULL
           AND ($2::uuid IS NULL OR id = $2)",
    )
    .bind(open_statuses())
    .bind(only)
    .fetch_all(db)
    .await
}

/// Whether the stream still ships the PR in `ship`, at the same stage and with
/// the same mark. The user can unmark, pause or close it while its PR's head is
/// being read.
async fn still_marked(db: &PgPool, stream_id: Uuid, ship: &WorkStreamShip) -> sqlx::Result<bool> {
    let streams = marked_streams(db, Some(stream_id)).await?;
    Ok(streams.iter().any(|(_, Json(current))| {
        current.safe_to_ship == ship.safe_to_ship
            && current.stage == ship.stage
            && current.url == ship.url
    }))
}

/// Whether a call ships a PR the user marked safe to ship. All of these hold:
///
/// - The PR's ship stream is open, not paused and not done.
/// - The call is an MCP merge of that PR while the stream is at its merge
///   stage, or it starts or instructs the session of the workspace that opened
///   the PR from its own branch, and has no other PR of its own.
/// - An MCP merge happens now, not through auto-merge or a merge queue, and
///   passes the marked commit as the head it expects, so a push after the check
///   below can't ship.
/// - An instruction at the merge stage is exactly the command
///   [`is_pinned_merge_command`] takes. After the merge it may deploy, but
///   names no other PR, and doesn't ask for a merge, commit or push.
/// - The PR's head, read live, is still the commit the user marked. A push
///   since clears the mark; a head that can't be read leaves the call out.
/// - The stream, read again after the head, is still open, not paused, at the
///   same stage and with the same mark. The workspace, read again too, still
///   has no other PR of its own.
///
/// What still asks the user is up to [`decide_call`].
pub async fn is_safe_to_ship_call(
    db: &PgPool,
    check_pr: &PrStateCheck,
    tool: &str,
    content_hash: Option<&str>,
    args: &Value,
) -> sqlx::Result<bool> {
    let workspace_id = if WORKSPACE_TOOLS.contains(&tool) {
        string_arg(args, "workspaceId").and_then(|id| Uuid::parse_str(id).ok())
    } else {
        None
    };
    let merge_target = merge_call_target(tool, args).filter(|t| !t.repo.is_empty());
    if workspace_id.is_none() && merge_target.is_none() {
        return Ok(false);
    }
    let streams = marked_streams(db, None).await?;
    if streams.is_empty() {
        return Ok(false);
    }
    let merges = is_merge_call(tool, args);
    let typed = session_text(tool, args);
    let types_text = typed.is_some();
    let told = typed.flatten().unwrap_or_default();
    let changes_code = CHANGES_CODE.is_match(&readable(&told));
    let listed = match merge_target {
        Some(_) => listed_as_called(db, tool, content_hash).await?,
        None => None,
    };
    let schema = listed.as_ref().and_then(|t| t.tool.input_schema.as_ref());
    let refs = pr_refs_in(&told);
    let own_prs = match workspace_id {
        Some(id) => own_pr_urls(db, id).await?,
        None => Vec::new(),
    };
    for (stream_id, Json(ship)) in streams {
        let Some(marked) = &ship.safe_to_ship else {
            continue;
        };
        let after_merge = AFTER_MERGE_STAGES.contains(&ship.stage);
        let is_this_pr = |repo: &str, number: i64| {
            repo.eq_ignore_ascii_case(&ship.repo) && number == ship.number
        };
        let for_this_pr = match merge_target {
            Some(ref target) => {
                ship.stage == ShipStage::Merge
                    && is_this_pr(&target.repo, target.number)
                    && merges_now_at(tool, schema, args, &marked.head_sha)
            }
            None => {
                let url = canonical_pr_url(&ship.url);
                let stage_allows = if after_merge {
                    !merges && !changes_code
                } else {
                    // Starting the session types nothing into it.
                    ship.stage == ShipStage::Merge
                        && (!types_text || is_pinned_merge_command(&told, &ship, &marked.head_sha))
                };
                // A session with another PR of its own could merge or deploy
                // that one too, so this one has to be its only one.
                stage_allows
                    && has_only_pr(&own_prs, &url)
                    && refs.named.iter().all(|pr| is_this_pr(&pr.repo, pr.number))
                    && refs.bare_numbers.iter().all(|n| *n == ship.number)
                    && !refs.partly_named
            }
        };
        if !for_this_pr {
            continue;
        }
        match check_pr(ship.repo.clone(), ship.number).await {
            Ok(pr) if pr.head_sha == marked.head_sha => {
                // The user may have changed the stream while the head was read.
                if !still_marked(db, stream_id, &ship).await? {
                    continue;
                }
                // And the workspace may have gained a PR.
                let still_its_only_pr = match workspace_id {
                    Some(id) => {
                        has_only_pr(&own_pr_urls(db, id).await?, &canonical_pr_url(&ship.url))
                    }
                    None => true,
                };
                if still_its_only_pr {
                    return Ok(true);
                }
            }
            Ok(_) => {
                // Not fatal: the head check already left the call out.
                if let Err(e) = drop_safe_to_ship(db, stream_id, &ship).await {
                    tracing::warn!("[heads-down] clearing a stale safe-to-ship mark failed: {e}");
                }
            }
            Err(e) => {
                tracing::warn!(
                    "[heads-down] couldn't read {}#{}'s head: {e}",
                    ship.repo,
                    ship.number
                );
            }
        }
    }
    Ok(false)
}

/// The URLs of the PRs a workspace has.
async fn workspace_pr_urls(db: &PgPool, workspace_id: Uuid) -> sqlx::Result<Vec<String>> {
    let urls: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT workspace_repo_pr.pr_url FROM workspace_repo_pr
         JOIN workspace_repos ON workspace_repos.id = workspace_repo_pr.workspace_repo_id
         WHERE workspace_repos.workspace_id = $1",
    )
    .bind(workspace_id)
    .fetch_all(db)
    .await?;
    Ok(urls.into_iter().flatten().collect())
}

/// The work-stream ref keys of the PRs a workspace has.
async fn workspace_pr_keys(db: &PgPool, workspace_id: Uuid) -> sqlx::Result<Vec<String>> {
    Ok(workspace_pr_urls(db, workspace_id)
        .await?
        .into_iter()
        .map(|url| {
            ref_key_of(&WorkStreamLinkRef::Pr {
                provider: PrProvider::Github,
                url,
            })
        })
        .collect())
}

/// A GitHub PR, its owner and repo lower-cased, since GitHub ignores case there.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct PrId {
    owner: String,
    repo: String,
    number: i64,
}

impl PrId {
    fn new(owner: &str, repo: &str, number: i64) -> Self {
        Self {
            owner: owner.to_lowercase(),
            repo: repo.to_lowercase(),
            number,
        }
    }

    fn ref_key(&self) -> String {
        ref_key_of(&WorkStreamLinkRef::Pr {
            provider: PrProvider::Github,
            url: format!(
                "https://github.com/{}/{}/pull/{}",
                self.owner, self.repo, self.number
            ),
        })
    }
}

/// The owner an Azure DevOps PR's id has here.
const AZURE_OWNER: &str = "_git";

/// An Azure DevOps PR, by its number alone: numbers are unique across an
/// organization, and calls name the repo by a GUID as often as by name.
fn azure_pr(number: i64) -> PrId {
    PrId::new(AZURE_OWNER, "", number)
}

/// The end of an Azure DevOps PR's web link or REST path.
static AZURE_PR: LazyLock<Regex> = LazyLock::new(|| regex(r"(?i)\bpullrequests?/(\d+)\b"));

fn azure_prs_in(text: &str) -> impl Iterator<Item = PrId> {
    AZURE_PR
        .captures_iter(text)
        .filter_map(|m| Some(azure_pr(m[1].parse().ok()?)))
}

/// Whether an argument's key says its value is an Azure DevOps PR's number:
/// `pullRequestId`, `pull_request_id` and the like.
fn is_pr_id_key(key: &str) -> bool {
    let key: String = key.chars().filter(char::is_ascii_alphanumeric).collect();
    matches!(
        key.to_lowercase().as_str(),
        "pullrequestid" | "prid" | "pullrequestnumber" | "prnumber"
    )
}

/// The PR a GitHub or Azure DevOps link points at.
fn pr_of(url: &str) -> Option<PrId> {
    if let Some(m) = PR_URL_RE.captures(url) {
        return Some(PrId::new(&m[1], &m[2], m[3].parse().ok()?));
    }
    azure_prs_in(url).next()
}

/// A PR heads-down mode only watches, because the factory made it.
#[derive(Debug)]
struct FactoryPr {
    id: PrId,
    /// GitHub's GraphQL node ID for it, when the factory read one.
    node_id: Option<String>,
}

/// The factory's PRs the user hasn't handed to heads-down mode: every PR a
/// factory ticket has, whatever its status (one still building is in review or a
/// fix round), and one the factory ever linked to a stream, open or closed,
/// so closing the ship stream doesn't lift it. The user or the factory itself
/// merges it, and nothing the factory did is them handing it over; a chat link to an
/// open, unpaused stream is.
async fn factory_prs(db: &PgPool) -> sqlx::Result<Vec<FactoryPr>> {
    type TicketRow = (
        String,
        String,
        String,
        Option<i32>,
        Option<String>,
        Option<String>,
    );
    let tickets: Vec<TicketRow> = sqlx::query_as(
        "SELECT repos.owner, repos.repo, repos.clone_url, factory_tickets.pr_number, factory_tickets.pr_url,
                factory_tickets.pr_node_id
         FROM factory_tickets JOIN repos ON repos.id = factory_tickets.repo_id
         WHERE factory_tickets.pr_number IS NOT NULL OR factory_tickets.pr_url IS NOT NULL",
    )
    .fetch_all(db)
    .await?;
    let linked: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT ref_key FROM work_stream_links WHERE created_by = 'factory'",
    )
    .fetch_all(db)
    .await?;

    let mut node_ids: HashMap<PrId, String> = HashMap::new();
    // Each with the key a stream links it by.
    let mut protected: BTreeMap<PrId, String> = BTreeMap::new();
    for (owner, repo, clone_url, number, url, node_id) in tickets {
        let azure = matches!(
            parse_repo_remote(&clone_url),
            Some(RepoRemote::Azure { .. })
        );
        let id = match number {
            Some(n) if azure => azure_pr(i64::from(n)),
            Some(n) => PrId::new(&owner, &repo, i64::from(n)),
            None => match url.as_deref().and_then(pr_of) {
                Some(id) => id,
                None => continue,
            },
        };
        if let Some(node_id) = node_id
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty())
        {
            node_ids.insert(id.clone(), node_id);
        }
        let key = match url {
            Some(url) if azure => ref_key_of(&WorkStreamLinkRef::Pr {
                provider: PrProvider::Azure,
                url,
            }),
            _ => id.ref_key(),
        };
        protected.insert(id, key);
    }
    for key in linked {
        // A PR's ref key is `["pr", "<its canonical URL>"]`.
        if let Ok((kind, url)) = serde_json::from_str::<(String, String)>(&key)
            && kind == "pr"
            && let Some(id) = pr_of(&url)
        {
            protected.insert(id, key);
        }
    }
    if protected.is_empty() {
        return Ok(Vec::new());
    }
    let keys: Vec<String> = protected.values().cloned().collect();
    let handed_over = chat_linked_to_open_streams(db, &keys).await?;
    Ok(protected
        .into_iter()
        .filter(|(_, key)| !handed_over.contains(key))
        .map(|(id, _)| FactoryPr {
            node_id: node_ids.remove(&id),
            id,
        })
        .collect())
}

/// A PR's REST path or web link: `/repos/o/r/pulls/N`, `repos/o/r/issues/N`
/// (as `gh api` takes it), `github.com/o/r/pull/N` or `github.com/o/r/issues/N`.
/// The `\b` keeps the number whole, so `pull/41` never matches inside `pull/410`.
static PR_PATH: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)(?:\brepos/|github\.com/)([A-Za-z0-9_.-]+)/([A-Za-z0-9_.-]+)/(?:pulls?|issues)/(\d+)\b",
    )
});

/// A positive whole number, as a PR number is.
fn whole_number(n: f64) -> Option<i64> {
    (n.fract() == 0.0 && n > 0.0 && n < 9e15).then_some(n as i64)
}

/// Whether `hay` names the repo `path` (`owner/repo`, lower-cased) whole,
/// not inside a longer owner or repo name: `acme/billing.git` counts,
/// `acme/billing-v2` and `xacme/billing` don't.
fn names_repo_path(hay: &str, path: &str) -> bool {
    let name_char = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.');
    hay.match_indices(path).any(|(at, _)| {
        let before = hay[..at].chars().next_back();
        let rest = &hay[at + path.len()..];
        let rest = rest.strip_prefix(".git").unwrap_or(rest);
        let after_ok = match rest.chars().next() {
            None => true,
            // A full stop ending a sentence, not a longer name.
            Some('.') => !rest[1..].starts_with(name_char),
            Some(c) => !name_char(c),
        };
        before.is_none_or(|c| !name_char(c)) && after_ok
    })
}

/// What a call's arguments could name a PR by, gathered from every value at
/// any depth.
#[derive(Default)]
struct ArgFacts {
    /// Every string, invisible characters dropped and lookalikes folded.
    strings: Vec<String>,
    /// The same, trimmed and lower-cased.
    lowered: Vec<String>,
    /// Every positive whole number given as a value, as a number or as
    /// digits (`"12"`, `"#12"`), under any key. Numbers inside longer text
    /// don't count.
    numbers: HashSet<i64>,
    /// PRs a string names by REST path, link or `owner/repo#N`.
    refs: HashSet<PrId>,
}

impl ArgFacts {
    fn of(args: &Value) -> Self {
        let mut facts = Self::default();
        facts.add(args);
        facts
    }

    fn add(&mut self, value: &Value) {
        match value {
            Value::Number(n) => {
                if let Some(n) = n.as_f64().and_then(whole_number) {
                    self.numbers.insert(n);
                }
            }
            Value::String(s) => {
                let text = readable(s);
                let trimmed = text.trim();
                if let Some(n) = trimmed
                    .strip_prefix('#')
                    .unwrap_or(trimmed)
                    .parse::<f64>()
                    .ok()
                    .and_then(whole_number)
                {
                    self.numbers.insert(n);
                }
                for caps in PR_PATH
                    .captures_iter(&text)
                    .chain(PR_REF.captures_iter(&text))
                {
                    if let Ok(number) = caps[3].parse() {
                        self.refs.insert(PrId::new(&caps[1], &caps[2], number));
                    }
                }
                self.refs.extend(azure_prs_in(&text));
                self.lowered.push(trimmed.to_lowercase());
                self.strings.push(text);
            }
            Value::Array(items) => items.iter().for_each(|v| self.add(v)),
            Value::Object(map) => {
                for (key, value) in map {
                    let mut given = Self::default();
                    if is_pr_id_key(key) {
                        given.add(value);
                    }
                    self.refs.extend(given.numbers.into_iter().map(azure_pr));
                    self.add(value);
                }
            }
            _ => {}
        }
    }

    /// Whether the arguments name `pr`: by REST path, link or `owner/repo#N`;
    /// by its node ID; or by its repo (owner and repo as values of their own,
    /// or `owner/repo` in any string) with its number as some key's value.
    /// Whether the call names `pr`. A bare PR number counts when the args
    /// name its repo, or when the tool's server or name does, as a
    /// repo-scoped server's `merge` taking only `{pull_number}` would.
    fn names(&self, pr: &FactoryPr, tool: &str) -> bool {
        if self.refs.contains(&pr.id) {
            return true;
        }
        if let Some(node_id) = &pr.node_id
            && self.strings.iter().any(|s| s.contains(node_id.as_str()))
        {
            return true;
        }
        pr.id.owner != AZURE_OWNER
            && self.numbers.contains(&pr.id.number)
            && (self.names_repo(&pr.id) || tool_names_repo(tool, &pr.id.repo))
    }

    fn names_repo(&self, id: &PrId) -> bool {
        let has_value = |want: &str| self.lowered.iter().any(|s| s == want);
        let path = format!("{}/{}", id.owner, id.repo);
        (has_value(&id.owner) && has_value(&id.repo))
            || self.lowered.iter().any(|s| names_repo_path(s, &path))
    }
}

/// Whether an MCP tool's server or name holds the repo's name whole:
/// `mcp:billing:merge_pr` and `mcp:github:billing_merge` name `billing`,
/// `mcp:github:merge_pr` doesn't. A hit only makes heads-down ask, so a
/// broader match than the repo alone (`billing-v2`) errs the safe way.
fn tool_names_repo(tool: &str, repo: &str) -> bool {
    let Some(rest) = tool.strip_prefix("mcp:") else {
        return false;
    };
    let rest = rest.to_lowercase();
    let repo = repo.to_lowercase();
    let word_char = |c: char| c.is_ascii_alphanumeric();
    rest.match_indices(repo.as_str()).any(|(at, _)| {
        let before = rest[..at].chars().next_back();
        let after = rest[at + repo.len()..].chars().next();
        !before.is_some_and(word_char) && !after.is_some_and(word_char)
    })
}

/// Words that make a tool named as a read act on a PR as well, as in
/// `get_merge_…` or `list_reviews_and_approve`. Matched anywhere in the name.
const PR_ACTION_WORDS: [&str; 7] = [
    "merge", "ready", "approve", "label", "comment", "review", "close",
];

/// An MCP tool that only reads a PR, so it may look at a factory PR. Narrower
/// than [`is_read_only_name`], which the revert and deploy checks share.
fn only_reads_pr(tool: &str) -> bool {
    if !tool.starts_with("mcp:") || !is_read_only_name(&name_words(tool)) {
        return false;
    }
    let name = tool_name(tool).to_lowercase();
    !PR_ACTION_WORDS.iter().any(|w| name.contains(w))
}

/// Tools that tell a workspace's session what to do, or start one. The
/// session acts on its own PR without the call naming it.
fn steers_a_session(tool: &str) -> bool {
    matches!(
        tool,
        "send_workspace_instruction" | "send_workspace_slash_command" | "start_workspace_session"
    )
}

/// Whether a call may act on a factory PR (see [`factory_prs`]), which waits
/// for the user whatever else would let it run. A call does when any of its
/// arguments name the PR (see [`ArgFacts::names`]), or when it steers or
/// starts the session of a workspace whose own PR is one, whatever it says.
/// An MCP tool that only reads (see [`only_reads_pr`]) never counts.
async fn touches_factory_pr(db: &PgPool, tool: &str, args: &Value) -> sqlx::Result<bool> {
    if only_reads_pr(tool) {
        return Ok(false);
    }
    let prs = factory_prs(db).await?;
    if prs.is_empty() {
        return Ok(false);
    }
    let facts = ArgFacts::of(args);
    if prs.iter().any(|pr| facts.names(pr, tool)) {
        return Ok(true);
    }
    if !steers_a_session(tool) {
        return Ok(false);
    }
    let Some(workspace_id) =
        string_arg(args, "workspaceId").and_then(|id| Uuid::parse_str(id).ok())
    else {
        return Ok(false);
    };
    Ok(workspace_pr_urls(db, workspace_id)
        .await?
        .iter()
        .filter_map(|url| pr_of(url))
        .any(|id| prs.iter().any(|pr| pr.id == id)))
}

/// Whether a held merge would wait for the user even with no open feedback: it
/// also reverts or deploys, acts on a factory PR, or tells a session something
/// a pass may not tell it unasked.
async fn asks_whatever_the_feedback(db: &PgPool, tool: &str, args: &Value) -> sqlx::Result<bool> {
    if reverts_or_deploys(tool, args) || touches_factory_pr(db, tool, args).await? {
        return Ok(true);
    }
    if session_text(tool, args).is_none() {
        return Ok(false);
    }
    let workspace_id = string_arg(args, "workspaceId").and_then(|id| Uuid::parse_str(id).ok());
    Ok(match workspace_id {
        Some(id) if WORKSPACE_TOOLS.contains(&tool) => !may_steer_workspace(db, id).await?,
        _ => true,
    })
}

/// A call that merges a PR, through an MCP tool or by telling a workspace's session to.
pub fn is_merge_call(tool: &str, args: &Value) -> bool {
    match session_text(tool, args) {
        Some(told) => is_merge_instruction(told.as_deref()),
        None => merge_call_target(tool, args).is_some(),
    }
}

/// The merges a pass announced, keyed by [`merge_key`]. The pass's
/// `announce_merge` tool adds to it; the backstop here adds its own keys.
pub type AnnouncedMerges = Arc<Mutex<HashSet<String>>>;

/// Marks keys the backstop added, so they don't count as the pass announcing a merge.
const BACKSTOP: &str = "backstop:";

/// Adds `key` to the set, and says whether it was new.
fn claim_key(announced: &AnnouncedMerges, key: String) -> bool {
    announced
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key)
}

/// The keys of the PRs an instruction to a workspace's session could have it
/// merge: those linked to the workspace that aren't merged or closed, and any
/// the instruction names. `None` when that can't be worked out: there are no
/// such PRs, or a number with no full repo may not be one of the linked ones.
async fn prs_it_may_merge(
    db: &PgPool,
    told: &str,
    workspace_id: Option<Uuid>,
) -> sqlx::Result<Option<HashSet<String>>> {
    // Named by repo and number, since a PR has no URL until it is first polled.
    let linked: Vec<(String, String, i32)> = sqlx::query_as(
        "SELECT repos.owner, repos.repo, workspace_repo_pr.pr_number FROM workspace_repo_pr
         JOIN workspace_repos ON workspace_repos.id = workspace_repo_pr.workspace_repo_id
         JOIN repos ON repos.id = workspace_repos.repo_id
         WHERE workspace_repos.workspace_id = $1
           AND NOT workspace_repo_pr.dismissed
           AND COALESCE(workspace_repo_pr.pr_state, 'open') NOT IN ('merged', 'closed')",
    )
    .bind(workspace_id)
    .fetch_all(db)
    .await?;
    let refs = pr_refs_in(told);
    let is_linked = |n: &i64| linked.iter().any(|(_, _, number)| i64::from(*number) == *n);
    if refs.partly_named || !refs.bare_numbers.iter().all(is_linked) {
        return Ok(None);
    }
    let keys: HashSet<String> = linked
        .iter()
        .map(|(owner, repo, number)| merge_key(&format!("{owner}/{repo}"), i64::from(*number)))
        .chain(refs.named.iter().map(|pr| merge_key(&pr.repo, pr.number)))
        .collect();
    Ok((!keys.is_empty()).then_some(keys))
}

/// Raises the merge alert for a merge the pass didn't announce first: an MCP
/// merge call, or an instruction to a workspace's session that mentions
/// merging, which the alert quotes since it may not ask for a merge. It never
/// replaces an alert already up for the same PR.
async fn alert_unannounced_merge(
    db: &PgPool,
    tool: &str,
    args: &Value,
    announced: &AnnouncedMerges,
) -> sqlx::Result<()> {
    if let Some(told) = session_text(tool, args) {
        if !is_merge_instruction(told.as_deref()) {
            return Ok(());
        }
        let workspace_id = string_arg(args, "workspaceId").map(String::from);
        let workspace = workspace_id
            .as_deref()
            .and_then(|id| Uuid::parse_str(id).ok());
        let prs = prs_it_may_merge(db, told.as_deref().unwrap_or_default(), workspace)
            .await
            .unwrap_or_else(|e| {
                tracing::warn!("[heads-down] reading the PRs an instruction may merge failed: {e}");
                None
            });
        if let Some(prs) = prs {
            let set = announced.lock().unwrap_or_else(|e| e.into_inner());
            if prs.is_subset(&set) {
                return Ok(());
            }
        }
        let merge = MergeAnnouncement {
            repo: String::new(),
            number: None,
            workspace_id,
            title: None,
            risk: MergeRisk::Unknown,
            why: format!(
                "It is sending this to the workspace's session:\n\n{}",
                displayed_session_text(tool, args).unwrap_or_default()
            ),
        };
        if !claim_key(announced, format!("{BACKSTOP}{}", key_of(&merge))) {
            return Ok(());
        }
        return announce_merge(db, &merge).await;
    }
    let Some(target) = merge_call_target(tool, args) else {
        return Ok(());
    };
    {
        let set = announced.lock().unwrap_or_else(|e| e.into_inner());
        if was_announced(&set, &target.repo, target.number) {
            return Ok(());
        }
    }
    let key = format!("{BACKSTOP}{}", merge_key(&target.repo, target.number));
    if !claim_key(announced, key) {
        return Ok(());
    }
    if has_pending_merge_alert(db, &target.repo, target.number).await? {
        return Ok(());
    }
    announce_merge(
        db,
        &MergeAnnouncement {
            repo: target.repo,
            number: Some(target.number),
            workspace_id: None,
            title: None,
            risk: MergeRisk::Unknown,
            why: format!(
                "Merging with {} without announcing it first, so it didn't say how risky it is.",
                tool_name(tool)
            ),
        },
    )
    .await
}

/// Which PRs a merge call is for: `subjects` to read, and `bare_numbers`, PR
/// numbers an instruction gives without a full repo, one of which may be another
/// repo's when the flag is set. Both empty when the call doesn't say.
fn merge_subjects(tool: &str, args: &Value) -> (Vec<MergeSubject>, Vec<i64>, bool) {
    if tool == "send_workspace_instruction" {
        // The session may merge its own PR or any PR the instruction names, so
        // all of them are checked. A named PR is looked up on GitHub only when
        // a workspace owns it, since the session may merge it anywhere.
        let refs = pr_refs_in(string_arg(args, "instruction").unwrap_or_default());
        let named: Vec<MergeSubject> = refs
            .named
            .into_iter()
            .map(|pr| MergeSubject::Pr {
                repo: pr.repo,
                number: pr.number,
                github_only: false,
            })
            .collect();
        let names_other_prs = !named.is_empty();
        let mut subjects = Vec::new();
        if let Some(workspace_id) = string_arg(args, "workspaceId") {
            subjects.push(MergeSubject::Workspace {
                // An id that isn't a UUID names no workspace, so it finds no PR.
                workspace_id: Uuid::parse_str(workspace_id).unwrap_or_default(),
                names_other_prs,
            });
        }
        subjects.extend(named);
        return (subjects, refs.bare_numbers, refs.partly_named);
    }
    let Some(target) = merge_call_target(tool, args) else {
        return (Vec::new(), Vec::new(), false);
    };
    // `mcp:<server>:<tool>`: only a GitHub server's PR can be looked up on GitHub.
    let server = tool.split(':').nth(1).unwrap_or_default();
    (
        vec![MergeSubject::Pr {
            repo: target.repo,
            number: target.number,
            github_only: server.to_lowercase().contains("github"),
        }],
        Vec::new(),
        false,
    )
}

/// `owner/repo#N`. A GitHub owner has no dots, and a slash before it means a
/// longer path: [`pr_refs_in`] checks the character before each match itself.
static PR_REF: LazyLock<Regex> =
    LazyLock::new(|| regex(r"([A-Za-z0-9_-]+)/([A-Za-z0-9_.-]+)#(\d+)\b"));

/// A "repo" that is really a document, as in `docs/setup.md#3`, which links a
/// heading. Only document extensions: repos like `next.js` or `tool.py` are real.
static DOC_LIKE: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?i)\.(md|mdx|markdown|txt|rst|adoc|html?)$"));

/// A PR number with no repo: any `#57` left once the full refs are taken out
/// (`api#57`, `org/acme/api#57`), `PR 57`, `PRs 57 and 58`, `PR-57`, or a
/// pull request link on another host. `&#39;` is an HTML entity, not a PR,
/// which [`pr_refs_in`] checks itself.
static BARE_PR: LazyLock<[Regex; 3]> = LazyLock::new(|| {
    [
        regex(r"#(\d+)\b"),
        regex(
            r"(?i)\b(?:PRs?|pull requests?)[\s-]*(?:number\s*|no\.\s*)?#?\s*(\d+(?:\s*(?:,|and|or|&)\s*#?\s*\d+)*)",
        ),
        regex(r"(?i)/(?:pull|pulls|pullrequest|merge_requests)/(\d+)\b"),
    ]
});

/// A number after part of a repo's name, as in `api#57` or `**api**#57`, but
/// also `PR#57`, which [`pr_refs_in`] leaves out. A comma, slash or dash between
/// them starts something new, as in `#57,#58`.
static WORD_THEN_NUMBER: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"((?i:pull\s+)?[A-Za-z0-9_][A-Za-z0-9_.-]*)[^\sA-Za-z0-9#&,;/\u{2013}\u{2014}]*#\d+\b")
});

static PR_WORD: LazyLock<Regex> = LazyLock::new(|| regex(r"(?i)^([PM]Rs?|pull[\s-]+requests?)$"));

/// A link to another host, but not an Azure DevOps one: its numbers are unique
/// across an organisation, so the workspace's own number is the workspace's PR.
static OTHER_HOSTS_PR: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?i)/(pull|pulls|merge_requests)/\d"));

static DIGITS: LazyLock<Regex> = LazyLock::new(|| regex(r"\d+"));

struct PrRefs {
    named: Vec<MergeTarget>,
    bare_numbers: Vec<i64>,
    /// One of `bare_numbers` came with part of a repo's name or in a link to
    /// another host, so it may be another repo's PR.
    partly_named: bool,
}

/// Matches of `re` in `text` whose preceding character passes `allowed_before`,
/// searching on from the next character when one doesn't, as a JavaScript
/// lookbehind would.
fn matches_after<'t>(
    re: &Regex,
    text: &'t str,
    allowed_before: impl Fn(char) -> bool,
) -> Vec<regex::Captures<'t>> {
    let mut found = Vec::new();
    let mut at = 0;
    while at <= text.len() {
        let Some(caps) = re.captures_at(text, at) else {
            break;
        };
        let whole = caps.get(0).expect("group 0 is the match");
        if text[..whole.start()]
            .chars()
            .next_back()
            .is_none_or(&allowed_before)
        {
            at = whole.end().max(whole.start() + 1);
            found.push(caps);
        } else {
            at = whole.start()
                + text[whole.start()..]
                    .chars()
                    .next()
                    .map_or(1, char::len_utf8);
        }
    }
    found
}

/// `text` with each given span replaced by a space.
fn blank_out(text: &str, spans: &[(usize, usize)]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for &(start, end) in spans {
        out.push_str(&text[last..start]);
        out.push(' ');
        last = end;
    }
    out.push_str(&text[last..]);
    out
}

/// The PRs an instruction names: as `owner/repo#N` or by GitHub URL, and by
/// number alone. Invisible characters are dropped and lookalikes folded
/// first, so a zero-width space or a fullwidth `＃` inside `acme/api#57`
/// can't hide it.
fn pr_refs_in(instruction: &str) -> PrRefs {
    let mut found: Vec<MergeTarget> = Vec::new();
    let mut seen = HashMap::new();
    let mut add = |repo: String, number: i64| {
        let key = merge_key(&repo, number);
        match seen.get(&key) {
            Some(&i) => found[i] = MergeTarget { repo, number },
            None => {
                seen.insert(key, found.len());
                found.push(MergeTarget { repo, number });
            }
        }
    };
    let text = readable(instruction);

    let mut spans = Vec::new();
    for caps in PR_URL_RE.captures_iter(&text) {
        if let Ok(n) = caps[3].parse() {
            add(format!("{}/{}", &caps[1], &caps[2]), n);
        }
        let whole = caps.get(0).expect("group 0 is the match");
        spans.push((whole.start(), whole.end()));
    }
    let text = blank_out(&text, &spans);

    let not_path = |c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '/' | '-'));
    let mut spans = Vec::new();
    for caps in matches_after(&PR_REF, &text, not_path) {
        if !DOC_LIKE.is_match(&caps[2])
            && let Ok(n) = caps[3].parse()
        {
            add(format!("{}/{}", &caps[1], &caps[2]), n);
        }
        let whole = caps.get(0).expect("group 0 is the match");
        spans.push((whole.start(), whole.end()));
    }
    let text = blank_out(&text, &spans);

    let mut bare: Vec<i64> = Vec::new();
    let mut push_numbers = |group: &str| {
        for n in DIGITS.find_iter(group) {
            if let Ok(n) = n.as_str().parse()
                && !bare.contains(&n)
            {
                bare.push(n);
            }
        }
    };
    for caps in matches_after(&BARE_PR[0], &text, |c| c != '&') {
        push_numbers(&caps[1]);
    }
    for re in &BARE_PR[1..] {
        for caps in re.captures_iter(&text) {
            push_numbers(caps.get(1).map_or("", |m| m.as_str()));
        }
    }
    let partly_named = OTHER_HOSTS_PR.is_match(&text)
        || WORD_THEN_NUMBER
            .captures_iter(&text)
            .any(|caps| !PR_WORD.is_match(&caps[1]));
    PrRefs {
        named: found,
        bare_numbers: bare,
        partly_named,
    }
}

/// The open feedback on everything a merge call may merge. One PR that
/// couldn't be checked leaves the whole call unchecked, and so does a call
/// that doesn't say which PR, or a PR number with no full repo that may not be
/// the workspace's own.
async fn feedback_for(load: &MergeFeedbackLoader, tool: &str, args: &Value) -> MergeFeedbackResult {
    let unchecked = |reason: String| MergeFeedbackResult {
        prs: Vec::new(),
        unchecked: Some(reason),
        checked: None,
    };
    let (subjects, bare_numbers, partly_named) = merge_subjects(tool, args);
    if subjects.is_empty() && bare_numbers.is_empty() {
        return unchecked("the merge call doesn't say which PR it merges".into());
    }
    let mut prs: Vec<PrFeedback> = Vec::new();
    let mut checked = HashSet::new();
    let mut own_numbers = HashSet::new();
    for subject in &subjects {
        // The workspace's own PR, named again, was already read.
        if let MergeSubject::Pr { repo, number, .. } = subject
            && checked.contains(&merge_key(repo, *number))
        {
            continue;
        }
        let result = load(subject.clone()).await;
        if let Some(reason) = result.unchecked {
            return unchecked(reason);
        }
        for pr in result.prs {
            let key = merge_key(&pr.repo, pr.number);
            match prs.iter_mut().find(|p| merge_key(&p.repo, p.number) == key) {
                Some(existing) => *existing = pr,
                None => prs.push(pr),
            }
        }
        for pr in result.checked.unwrap_or_default() {
            checked.insert(merge_key(&pr.repo, pr.number));
            // A number with no repo can only mean the workspace's own PR: a
            // named PR in another repo may share the number.
            if matches!(subject, MergeSubject::Workspace { .. }) {
                own_numbers.insert(pr.number);
            }
        }
    }
    if let Some(n) = bare_numbers.iter().find(|n| !own_numbers.contains(n)) {
        return unchecked(format!(
            "the instruction names PR #{n} without saying which repo"
        ));
    }
    if partly_named {
        return unchecked("the instruction names a PR without its full repo".into());
    }
    MergeFeedbackResult {
        prs,
        unchecked: None,
        checked: None,
    }
}

/// Everything a pass's approval hooks need; see [`pass_approval_hooks`].
#[derive(Clone)]
pub struct PassHookOptions {
    /// Asks the decision model about a call. Absent, no call is reviewed.
    pub review: Option<PassReviewContext>,
    pub announced_merges: AnnouncedMerges,
    pub within_working_hours: bool,
    /// Reads a merge's open review feedback. Absent, merges aren't checked for it.
    pub merge_feedback: Option<MergeFeedbackLoader>,
    /// Types the feedback handoff into a workspace's session; the real session when `None`.
    pub send_instruction: Option<SendInstruction>,
    /// See [`DecideOptions::review_prep_since`].
    pub review_prep_since: Option<DateTime<Utc>>,
    /// Reads a PR's head commit, for PRs the user marked safe to ship.
    /// Absent, no call counts as one.
    pub check_pr: Option<PrStateCheck>,
}

impl Default for PassHookOptions {
    fn default() -> Self {
        Self {
            review: None,
            announced_merges: AnnouncedMerges::default(),
            within_working_hours: true,
            merge_feedback: None,
            send_instruction: None,
            review_prep_since: None,
            check_pr: None,
        }
    }
}

struct PassHooks {
    state: AppState,
    db: PgPool,
    run: HeadsDownRun,
    on_changed: Arc<dyn Fn() + Send + Sync>,
    opts: PassHookOptions,
}

fn denied(message: &str) -> ApprovalRequested {
    ApprovalRequested {
        denied_message: Some(message.to_string()),
    }
}

impl PassHooks {
    async fn on_request(&self, request: ApprovalRequest) -> ApprovalRequested {
        let mut approved = false;
        let answer = match self.decide(&request, &mut approved).await {
            Ok(answer) => answer,
            Err(e) => {
                approved = false;
                tracing::error!("[heads-down] deciding a call failed: {e}");
                denied(DECIDING_FAILED)
            }
        };
        // Decided before the wrapper starts waiting; the registry keeps an
        // early decision for it, and a failure above still settles the call.
        self.state
            .tool_approvals
            .resolve(&request.approval_id, approved);
        // After resolving, so a slow or failed alert never holds up the call;
        // covers calls the user allowed and ones the decision model approved.
        if approved
            && let Err(e) = alert_unannounced_merge(
                &self.db,
                &request.id,
                &request.args,
                &self.opts.announced_merges,
            )
            .await
        {
            tracing::error!("[heads-down] merge alert failed: {e}");
        }
        answer
    }

    async fn decide(
        &self,
        request: &ApprovalRequest,
        approved: &mut bool,
    ) -> sqlx::Result<ApprovalRequested> {
        let (db, tool, args) = (&self.db, request.id.as_str(), &request.args);
        let content_hash = request.content_hash.as_deref();
        // Read live from the provider, so skipped for a call decide_call's
        // first checks will refuse or stop anyway.
        let feedback = match &self.opts.merge_feedback {
            Some(load)
                if is_merge_call(tool, args)
                    && !is_refused(tool)
                    && may_run_passes(db, self.run.id).await? =>
            {
                Some(feedback_for(load, tool, args).await)
            }
            _ => None,
        };
        let held = holds_merge(feedback.as_ref());
        let safe_to_ship = match &self.opts.check_pr {
            Some(check) if !is_refused(tool) => {
                is_safe_to_ship_call(db, check, tool, content_hash, args).await?
            }
            _ => false,
        };
        let decision = decide_call(
            &self.state,
            db,
            &self.run,
            tool,
            content_hash,
            args,
            DecideOptions {
                within_working_hours: self.opts.within_working_hours,
                merge_held: held,
                review_prep_since: self.opts.review_prep_since,
                safe_to_ship,
            },
        )
        .await?;
        *approved = decision == CallDecision::Run;
        match decision {
            CallDecision::Refuse => return Ok(denied(REFUSED)),
            CallDecision::Denied => return Ok(denied(DENIED)),
            CallDecision::Stopped => return Ok(denied(STOPPED)),
            CallDecision::Run => return Ok(ApprovalRequested::default()),
            CallDecision::Ask => {}
        }
        if let Some(feedback) = feedback.filter(|_| held) {
            let answer = self.hold_merge(request, feedback).await?;
            (self.on_changed)();
            return Ok(answer);
        }
        let post = if is_posting_tool(&self.state, tool).await {
            Some(post_approval(&self.state, db, tool, args, approvals_since(&self.run)).await?)
        } else {
            None
        };
        let posts = post.is_some();
        let PostApproval {
            question,
            situation,
            replaces,
        } = post.unwrap_or_else(|| PostApproval {
            question: call_question(tool, args),
            situation: approval_situation(tool, args),
            replaces: None,
        });
        let situation = with_reason(situation, request.reason.as_deref());
        // A merge outside working hours, a revert, a deploy, a message, a high-risk
        // tool and anything acting on a factory PR are never the decision
        // model's to allow.
        let may_auto_approve = !posts
            && (self.opts.within_working_hours || !is_merge_call(tool, args))
            && !never_auto_approved(tool, args)
            && listed_as_called(db, tool, content_hash)
                .await?
                .is_some_and(|listed| !is_high_risk(&listed))
            && !touches_factory_pr(db, tool, args).await?;
        let review = self.review(request, may_auto_approve).await?;
        if self.stopped().await? {
            return Ok(denied(STOPPED));
        }
        let auto_approved = match review.outcome {
            Some(ToolReviewOutcome { reason, .. }) if review.approved => {
                record_auto_approval(
                    db,
                    &AutoApprovalInput {
                        action: tool.to_string(),
                        args: args.clone(),
                        question,
                        situation,
                        reason,
                    },
                )
                .await?;
                true
            }
            outcome => {
                let input = QuestionInput {
                    replaces,
                    ..approval_input(question, situation, request, outcome)
                };
                ask_user(db, &input, None).await?;
                false
            }
        };
        (self.on_changed)();
        // Set last, so a failure above can't settle the call as approved.
        *approved = auto_approved;
        Ok(ApprovalRequested::default())
    }

    /// Whether the pass ended while a call was being reviewed. Queued then, the
    /// question would outlive the run, or keep a verdict the stop cut short.
    async fn stopped(&self) -> sqlx::Result<bool> {
        let cancelled = |review: &PassReviewContext| review.cancel.is_cancelled();
        Ok(self.opts.review.as_ref().is_some_and(cancelled)
            || !may_run_passes(&self.db, self.run.id).await?)
    }

    /// The decision model's review of a call about to be queued for the user.
    /// A failed one is a no with nothing to show, never a reason to drop the
    /// question. A call already waiting keeps the verdict it was queued with.
    async fn review(
        &self,
        request: &ApprovalRequest,
        may_auto_approve: bool,
    ) -> sqlx::Result<PassReview> {
        let Some(review) = &self.opts.review else {
            return Ok(PassReview::default());
        };
        if keeps_open_approval(
            &self.db,
            &request.id,
            &request.args,
            request.content_hash.as_deref(),
        )
        .await?
        {
            return Ok(PassReview::default());
        }
        let call = AutoApproveCall {
            tool: request.id.clone(),
            content_hash: request.content_hash.clone(),
            args: request.args.clone(),
            description: request.description.clone(),
            messages: request.messages.clone(),
        };
        Ok(review_pass_call(review, &call, may_auto_approve)
            .await
            .unwrap_or_else(|e| {
                tracing::error!("[heads-down] reviewing a call failed: {e}");
                PassReview::default()
            }))
    }

    /// A merge held for open feedback: hands the feedback to the PR's
    /// workspace the first time, and otherwise asks the user, with the
    /// feedback attached for the merge review modal. Never the decision
    /// model's to allow.
    async fn hold_merge(
        &self,
        request: &ApprovalRequest,
        feedback: MergeFeedbackResult,
    ) -> sqlx::Result<ApprovalRequested> {
        let (db, tool, args) = (&self.db, request.id.as_str(), &request.args);
        // The handoff steers a session unasked, so only where a pass may
        // already steer one: a workspace it is pushing, within working hours.
        // And only for a call that open feedback alone holds: one that asks for
        // another reason still has to reach the user.
        let may_hand_off = feedback.unchecked.is_none()
            && self.opts.within_working_hours
            && !asks_whatever_the_feedback(db, tool, args).await?;
        let (prs, handed) = if may_hand_off {
            let hand_off = hand_off_feedback(
                &self.state,
                db,
                self.run.id,
                &feedback,
                |workspace_id| may_steer_workspace(db, workspace_id),
                self.opts.send_instruction.as_ref(),
            )
            .await?;
            (hand_off.prs, hand_off.handed)
        } else {
            (
                with_handoffs(db, self.run.id, feedback.prs.clone()).await?,
                Vec::new(),
            )
        };
        if !handed.is_empty() {
            let mut lines = vec![
                "Not run: the PR has open review feedback, so Yarvis told its workspace's session to address it.".to_string(),
            ];
            lines.extend(handed.iter().map(|pr| {
                format!(
                    "{}, handed to workspace {}.",
                    feedback_summary(pr),
                    pr.workspace_id.map(|id| id.to_string()).unwrap_or_default()
                )
            }));
            lines.push("Don't merge on this pass, and leave the feedback to the session. Once get_workspace_activity shows it has finished, try the merge again on a later pass: if the feedback is resolved it runs as usual, and if not it waits for the user's approval with the feedback shown to them.".into());
            return Ok(ApprovalRequested {
                denied_message: Some(lines.join("\n")),
            });
        }
        let (question, why) = match &feedback.unchecked {
            Some(unchecked) => (
                held_merge_question(
                    tool,
                    args,
                    "this PR",
                    "Heads down couldn't check it for open review feedback.",
                ),
                format!("Couldn't check the PR for open review feedback: {unchecked}."),
            ),
            None => {
                let labels: Vec<String> = prs
                    .iter()
                    .map(|pr| format!("{}#{}", pr.repo, pr.number))
                    .collect();
                let summaries: Vec<String> = prs.iter().map(feedback_summary).collect();
                (
                    held_merge_question(
                        tool,
                        args,
                        &labels.join(", "),
                        "It has open review feedback.",
                    ),
                    format!("{}.", summaries.join(". ")),
                )
            }
        };
        let situation = with_reason(
            format!("{why} {}", approval_situation(tool, args)),
            request.reason.as_deref(),
        );
        let review = MergeReview {
            prs: prs
                .iter()
                .map(|pr| serde_json::to_value(pr).expect("PR feedback serializes"))
                .collect(),
            unchecked: feedback.unchecked.clone(),
            instruction: displayed_session_text(tool, args),
        };
        let outcome = self.review(request, false).await?.outcome;
        if self.stopped().await? {
            return Ok(denied(STOPPED));
        }
        ask_user(
            db,
            &approval_input(question, situation, request, outcome),
            Some(review),
        )
        .await?;
        Ok(denied(QUEUED_FOR_APPROVAL))
    }
}

/// At most this much of the pass's reason for a call goes into its situation.
const MAX_REASON_IN_SITUATION: usize = 300;

/// What a call would type into a workspace's session, for the user to
/// approve. Line breaks become spaces as they do when typed, so model text
/// can't start lines that pass for the app's own. Invisible characters can't
/// be shown, so a note says how many the session would get. A session rejects
/// text over `MAX_INSTRUCTION_CHARS`, so nothing it accepts is cut here.
pub fn displayed_session_text(tool: &str, args: &Value) -> Option<String> {
    // Outer `?`: not a call that types. Inner: one with no text argument.
    let typed = sanitize_prompt_text(&session_text(tool, args)??);
    let StrippedText { text, removed } = strip_invisible(&typed);
    let total = text.chars().count();
    let mut shown: String = text.chars().take(MAX_INSTRUCTION_CHARS).collect();
    if total > MAX_INSTRUCTION_CHARS {
        shown.push_str(&format!(
            " [{} more characters not shown]",
            total - MAX_INSTRUCTION_CHARS
        ));
    }
    if removed > 0 {
        shown.push_str(&format!(
            " [plus {removed} invisible character{}, which the session would also get]",
            if removed == 1 { "" } else { "s" }
        ));
    }
    Some(shown)
}

fn workspace_label(args: &Value) -> String {
    string_arg(args, "workspaceId")
        .map_or_else(|| "a workspace".to_string(), |id| format!("workspace {id}"))
}

/// The approval question for a call. A call that types into a workspace's
/// session says so and quotes the text, so the user approves what is sent.
pub fn call_question(tool: &str, args: &Value) -> String {
    match displayed_session_text(tool, args) {
        Some(text) => format!(
            "Heads-down mode wants to send this to {}'s session:\n\n{text}",
            workspace_label(args)
        ),
        None => approval_question(tool),
    }
}

/// The question for a merge held for review feedback. `hold_reason` says
/// what about the PR holds it, as in "It has open review feedback."
fn held_merge_question(tool: &str, args: &Value, merge_label: &str, hold_reason: &str) -> String {
    match displayed_session_text(tool, args) {
        Some(text) => format!(
            "Send this to {}'s session? It mentions merging {merge_label}, so it is held. {hold_reason}\n\n{text}",
            workspace_label(args)
        ),
        None => format!("Merge {merge_label}? {hold_reason}"),
    }
}

/// The situation with the pass's own reason for the call appended, on one
/// line, so it can't add lines that read as the app's.
pub fn with_reason(situation: String, pass_reason: Option<&str>) -> String {
    let reason = pass_reason.map(|r| sanitize_prompt_text(&strip_invisible(r).text));
    match reason.filter(|r| !r.is_empty()) {
        Some(reason) => format!(
            "{situation}\nThe pass's reason: {}",
            utf16_prefix(&reason, MAX_REASON_IN_SITUATION)
        ),
        None => situation,
    }
}

fn approval_input(
    question: String,
    situation: String,
    request: &ApprovalRequest,
    decision_review: Option<ToolReviewOutcome>,
) -> QuestionInput {
    QuestionInput {
        kind: QuestionKind::Approval,
        question,
        stream_id: None,
        situation: Some(situation),
        options: vec!["approve".into(), "deny".into()],
        action: Some(request.id.clone()),
        tool_args: Some(request.args.clone()),
        tool_hash: request.content_hash.clone(),
        replaces: None,
        decision_review,
    }
}

/// Approval hooks for a pass: each call is decided at once, and one that
/// needs the user becomes a question for them instead of a prompt to wait on,
/// unless the decision model may settle it (`auto_approve`). A merge outside
/// working hours always goes to the user, and so does one with open review
/// feedback once the PR's workspace has had its chance to address it
/// (`merge_feedback`). A merge that runs without the pass having announced it
/// still raises the merge alert.
pub fn pass_approval_hooks(
    state: &AppState,
    db: PgPool,
    run: HeadsDownRun,
    on_changed: Arc<dyn Fn() + Send + Sync>,
    opts: PassHookOptions,
) -> ApprovalHooks {
    let hooks = Arc::new(PassHooks {
        state: state.clone(),
        db,
        run,
        on_changed,
        opts,
    });
    ApprovalHooks {
        on_request: Arc::new(move |request| {
            let hooks = hooks.clone();
            Box::pin(async move { hooks.on_request(request).await })
        }),
        denied_message: Some(QUEUED_FOR_APPROVAL.into()),
    }
}

#[cfg(test)]
mod tests;
