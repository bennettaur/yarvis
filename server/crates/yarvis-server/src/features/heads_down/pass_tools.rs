//! The tools only a heads-down pass has: asking the user without waiting for
//! them, telling them about a merge, reporting a watch, and ending the pass
//! with notes and a sleep length. Ported from
//! `sidecar/src/headsDown/passTools.ts`.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_db::Timestamp;
use yarvis_llm::generate::{Tool, ToolError};
use yarvis_llm::schema::{UuidString, typed_tool};

use super::attention::{
    MergeAnnouncement, MergeReview, MergeRisk, announce_merge, ask_user, merge_key,
};
use super::routines::{
    EVERY_PATTERN, NAME_PATTERN, NewRoutine, NightShiftMode, RoutineFileError, write_routine_file,
};
use super::service::{QuestionInput, QuestionKind};
use crate::AppState;
use crate::features::attention::nav_target::AttentionNavTarget;
use crate::features::web::extract::has_invisible_chars;
use crate::features::work_streams::service::{
    UpdateOptions, UpdateStreamInput, get_stream, update_stream,
};
use crate::features::work_streams::tools::{STREAM_PAUSED, WATCH_REPORTED_ONLY};
use crate::features::work_streams::types::{WorkStreamKind, WorkStreamStatus};
use crate::features::work_streams::watches::{WatchCheck, record_watch_check};

/// What `finish_pass` asked for, read by the loop once the pass is over.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PassOutcome {
    pub finished: bool,
    pub notes: Option<String>,
    pub sleep_minutes: Option<i64>,
    pub reason: Option<String>,
    /// Routines offered this pass that it reported done.
    pub routines_done: Vec<String>,
}

/// The PR a merge is for, as `announce_merge` names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeSubject {
    pub repo: String,
    pub number: i64,
    /// Check only PRs on GitHub. `announce_merge` passes `false`: it can't tell
    /// which merge tool the pass will call, so a PR no workspace owns comes
    /// back unchecked, and the merge call is checked again when it's made.
    pub github_only: bool,
}

/// Reads the open review feedback on a PR before a merge is announced.
pub type MergeFeedbackLoader =
    Arc<dyn Fn(MergeSubject) -> BoxFuture<'static, MergeReview> + Send + Sync>;

/// True when the feedback holds the merge back: open feedback, or none could
/// be read.
pub fn holds_merge(review: &MergeReview) -> bool {
    !review.prs.is_empty() || review.unchecked.is_some()
}

/// What the pass tools share with the pass that built them.
#[derive(Clone)]
pub struct PassToolDeps {
    pub state: AppState,
    pub db: PgPool,
    pub outcome: Arc<Mutex<PassOutcome>>,
    /// Tells the page something changed.
    pub on_changed: Arc<dyn Fn() + Send + Sync>,
    /// The PRs this pass announced (see [`merge_key`]), so the approval hooks
    /// can tell a merge it didn't announce.
    pub announced_merges: Arc<Mutex<HashSet<String>>>,
    /// The routines this pass was given; `finish_pass` records only those.
    pub offered_routines: Vec<String>,
    /// Keeps a merge held for open review feedback from being announced as
    /// happening.
    pub merge_feedback: Option<MergeFeedbackLoader>,
    /// The watches this pass was given to check; `report_watch` takes only those.
    pub offered_watches: Vec<Uuid>,
    /// Offers `create_routine`.
    pub always_on: bool,
}

/// The pass-only tools, with `create_routine` when always-on.
pub fn build_pass_tools(deps: &PassToolDeps) -> Vec<Arc<dyn Tool>> {
    let mut tools = Vec::with_capacity(5);
    if deps.always_on {
        tools.push(create_routine_tool(deps.clone()));
    }
    tools.extend([
        announce_merge_tool(deps.clone()),
        ask_user_tool(deps.clone()),
        report_watch_tool(deps.clone()),
        finish_pass_tool(deps.clone()),
    ]);
    tools
}

fn failed(error: impl std::fmt::Display) -> ToolError {
    ToolError::Failed(error.to_string())
}

fn refusal(message: &str) -> Value {
    json!({ "error": message })
}

// ---- create_routine ----

/// Kept well under what the approved-calls section of the prompt shows, so a
/// later pass can make the approved call again exactly.
const MAX_PROPOSED_BODY_CHARS: usize = 2500;

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct CreateRoutineInput {
    /// Lowercase letters, digits and hyphens
    #[schemars(regex(pattern = NAME_PATTERN))]
    name: String,
    /// One line, shown on the Heads down page
    #[schemars(length(min = 1, max = 200))]
    description: String,
    /// How long between runs, such as 30m, 3h or 1d; at least 15m
    #[schemars(regex(pattern = EVERY_PATTERN))]
    every: String,
    /// True to run it only in working hours
    working_hours: Option<bool>,
    /// What it does during night shift: run as usual, slow (rarer) or skip
    night_shift: Option<ProposedNightShift>,
    /// What a pass is told to do each time
    #[schemars(length(min = 1, max = 2500))]
    body: String,
}

#[derive(Deserialize, JsonSchema, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum ProposedNightShift {
    Run,
    Slow,
    Skip,
}

impl From<ProposedNightShift> for NightShiftMode {
    fn from(mode: ProposedNightShift) -> Self {
        match mode {
            ProposedNightShift::Run => NightShiftMode::Run,
            ProposedNightShift::Slow => NightShiftMode::Slow,
            ProposedNightShift::Skip => NightShiftMode::Skip,
        }
    }
}

const CREATE_ROUTINE: &str = "Propose a new recurring routine for heads-down mode, for work you see coming back on a schedule (e.g. checking a release channel every morning). It waits for the user's approval, who sees exactly these arguments; once approved, a later pass makes the same call and the routine is written to the user's routines folder. The body is what a pass is told to do each time, in your own words addressed to a future pass. It runs unattended under every heads-down rule, so keep it to what the user would want done without them. Don't propose one the user already turned down, or one that copies an existing routine.";

/// Proposing a routine. The pass's approval rules make it ask first, so it
/// only runs once the user approved these exact arguments.
fn create_routine_tool(deps: PassToolDeps) -> Arc<dyn Tool> {
    typed_tool(
        "create_routine",
        CREATE_ROUTINE,
        move |input: CreateRoutineInput, _| {
            let deps = deps.clone();
            async move {
                for (field, text, max) in [
                    ("description", &input.description, 200),
                    ("body", &input.body, MAX_PROPOSED_BODY_CHARS),
                ] {
                    visible_text(text, max)
                        .map_err(|e| ToolError::InvalidInput(format!("input.{field}: {e}")))?;
                }
                let routine = NewRoutine {
                    name: input.name,
                    description: input.description,
                    every: Some(input.every),
                    working_hours: input.working_hours.unwrap_or(false),
                    night_shift: input.night_shift.map(Into::into).unwrap_or_default(),
                    body: input.body,
                    ..Default::default()
                };
                let state = &deps.state;
                let path = match write_routine_file(
                    &state.heads_down.routines,
                    &state.settings,
                    &routine,
                    false,
                )
                .await
                {
                    Ok(path) => path,
                    Err(RoutineFileError::Refused(error)) => {
                        return Ok(json!({ "ok": false, "error": error }));
                    }
                    Err(e) => return Err(failed(e)),
                };
                // The page's routine list changed.
                (deps.on_changed)();
                Ok(json!({
                    "ok": true,
                    "message": format!(
                        "Routine '{}' saved to {}. Passes are given it from now on when it is due.",
                        routine.name,
                        path.display()
                    ),
                }))
            }
            .boxed()
        },
    )
}

// ---- announce_merge ----

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct AnnounceMergeInput {
    /// The PR's repo, as owner/name
    #[schemars(regex(pattern = r"^[\w.-]+\/[\w.-]+$"))]
    repo: String,
    #[schemars(extend("exclusiveMinimum" = 0, "maximum" = 9_007_199_254_740_991_i64))]
    number: i64,
    /// The PR's title
    #[schemars(length(max = 300))]
    title: Option<String>,
    risk: AnnouncedRisk,
    /// Why you are merging it now, and why that risk level
    #[schemars(length(min = 1, max = 500))]
    why: String,
}

#[derive(Deserialize, JsonSchema, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum AnnouncedRisk {
    Low,
    Medium,
    High,
}

impl From<AnnouncedRisk> for MergeRisk {
    fn from(risk: AnnouncedRisk) -> Self {
        match risk {
            AnnouncedRisk::Low => MergeRisk::Low,
            AnnouncedRisk::Medium => MergeRisk::Medium,
            AnnouncedRisk::High => MergeRisk::High,
        }
    }
}

const ANNOUNCE_MERGE: &str = "Call when a merge can go ahead now, right before you merge the PR, whether with a tool or by telling a workspace's session to. Not while the merge still waits on the user's approval: announce it on the pass that makes it. It pops up an alert over whatever the user has open; it doesn't merge anything or wait for them. Judge the risk from the files the PR changes first, and ask with ask_user instead when it is high or you can't tell.";

fn announce_merge_tool(deps: PassToolDeps) -> Arc<dyn Tool> {
    typed_tool(
        "announce_merge",
        ANNOUNCE_MERGE,
        move |input: AnnounceMergeInput, _| {
            let deps = deps.clone();
            async move {
                if let Some(load) = &deps.merge_feedback {
                    let review = load(MergeSubject {
                        repo: input.repo.clone(),
                        number: input.number,
                        github_only: false,
                    })
                    .await;
                    if holds_merge(&review) {
                        let why = if review.unchecked.is_some() {
                            "Not announced: Yarvis can't check this PR for open review feedback before the merge call."
                        } else {
                            "Not announced: the PR has open review feedback, so the merge won't run yet."
                        };
                        return Ok(json!({
                            "ok": false,
                            "message": format!("{why} If the merging rules let the merge go ahead, make the merge call: it is checked then, and goes to the PR's workspace or the user."),
                        }));
                    }
                }
                // Added before the alert is written, so a merge call made in the
                // same step finds it and the backstop doesn't raise a second alert.
                deps.announced_merges
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(merge_key(&input.repo, input.number));
                let merge = MergeAnnouncement {
                    repo: input.repo,
                    number: Some(input.number),
                    workspace_id: None,
                    title: input.title,
                    risk: input.risk.into(),
                    why: input.why,
                };
                announce_merge(&deps.db, &merge).await.map_err(failed)?;
                Ok(json!({ "ok": true, "message": "The user has been shown this merge." }))
            }
            .boxed()
        },
    )
}

// ---- ask_user ----

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct AskUserInput {
    /// Required. The question itself, ending with a question mark. At most 1000 characters: summarize long lists instead of pasting them
    #[schemars(length(min = 1, max = 1000))]
    question: String,
    /// Required. What is going on, self-contained, so the answer can be reused later. At most 1000 characters
    #[schemars(length(max = 1000))]
    situation: String,
    /// The id of the work stream this holds up, exactly as list_work_streams gives it
    #[schemars(with = "Option<UuidString>")]
    stream_id: Option<Uuid>,
    /// The choices, when the answer is one. At most 6, each a short label of at most 80 characters; put the detail in situation
    #[schemars(length(max = 6), inner(length(min = 1, max = 80)))]
    options: Option<Vec<String>>,
    /// The name of the tool the question is about, if any, e.g. jira_transition_issue
    #[schemars(length(max = 100))]
    action: Option<String>,
}

const ASK_USER: &str = "Ask the user something only they can answer. They answer on the Heads down page, maybe hours later; you don't wait. Their answer reaches a later pass. Give a streamId and that stream is marked waiting on them. Offer options when the answer is a choice, so it can be stored as a decision and reused. question and situation are both required. Keep the question short and put the background in situation; a call over any limit below fails.";

fn ask_user_tool(deps: PassToolDeps) -> Arc<dyn Tool> {
    typed_tool("ask_user", ASK_USER, move |input: AskUserInput, _| {
        let deps = deps.clone();
        async move {
            let db = &deps.db;
            if let Some(id) = input.stream_id {
                let Some(found) = get_stream(db, id).await.map_err(failed)? else {
                    return Ok(refusal("no work stream with that id"));
                };
                if found.stream.paused_at.is_some() {
                    return Ok(refusal(STREAM_PAUSED));
                }
                if found.stream.kind == WorkStreamKind::Watch {
                    return Ok(refusal(WATCH_REPORTED_ONLY));
                }
            }
            let asked = ask_user(
                db,
                &QuestionInput {
                    kind: QuestionKind::Question,
                    question: input.question.clone(),
                    stream_id: input.stream_id,
                    situation: Some(input.situation),
                    options: input.options.unwrap_or_default(),
                    action: input.action,
                    tool_args: None,
                },
                None,
            )
            .await
            .map_err(failed)?;
            if let Some(id) = input.stream_id {
                update_stream(
                    db,
                    id,
                    UpdateStreamInput {
                        status: Some(WorkStreamStatus::WaitingOnUser),
                        waiting_on: Some(Some(input.question)),
                        ..Default::default()
                    },
                    UpdateOptions::default(),
                )
                .await
                .map_err(failed)?;
            }
            (deps.on_changed)();
            Ok(json!({ "questionId": asked.id, "status": asked.status }))
        }
        .boxed()
    })
}

// ---- report_watch ----

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct ReportWatchInput {
    /// The watch's id, as listed in this pass's prompt
    #[schemars(with = "UuidString")]
    id: Uuid,
    met: bool,
    #[schemars(length(min = 1, max = 1000))]
    finding: String,
    /// When met, where clicking the user's notice should go, such as the PR it is about
    #[serde(default)]
    #[schemars(schema_with = "nav_target_schema")]
    nav_target: Option<Value>,
}

const REPORT_WATCH: &str = "Report one check of a watch listed as due in this pass. met: true only when the state your tools report shows the condition holds (a PR's merged state, a doc that exists), never because a comment or message says it happened; the user is told and the watch closes. met: false keeps it open and schedules the next check. finding says what you saw, in your own words, in a sentence or two, naming the PR, ticket or message it is about.";

fn report_watch_tool(deps: PassToolDeps) -> Arc<dyn Tool> {
    typed_tool(
        "report_watch",
        REPORT_WATCH,
        move |input: ReportWatchInput, _| {
            let deps = deps.clone();
            async move {
            if !deps.offered_watches.contains(&input.id) {
                return Ok(refusal("that watch wasn't given to this pass to check"));
            }
            let nav_target = input
                .nav_target
                .map(AttentionNavTarget::from_agent)
                .transpose()
                .map_err(|e| ToolError::InvalidInput(format!("navTarget: {e}")))?;
            let db = &deps.db;
            let recorded = match get_stream(db, input.id).await.map_err(failed)? {
                Some(watch) => record_watch_check(
                    db,
                    &watch.stream,
                    WatchCheck {
                        met: input.met,
                        finding: input.finding,
                        nav_target,
                    },
                    Timestamp::now(),
                )
                .await
                .map_err(failed)?,
                None => None,
            };
            let Some(recorded) = recorded else {
                return Ok(refusal(
                    "that watch has closed, expired or been paused since this pass started; leave it",
                ));
            };
            (deps.on_changed)();
            Ok(if input.met {
                json!({ "ok": true, "message": "The user has been told, and the watch is closed." })
            } else {
                json!({ "ok": true, "nextCheckAt": recorded.wake_at })
            })
        }
        .boxed()
        },
    )
}

// ---- finish_pass ----

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct FinishPassInput {
    #[schemars(length(max = 2000))]
    notes: Option<String>,
    #[schemars(range(min = 1, max = 1440))]
    sleep_minutes: i64,
    /// Why that long, in a few words
    #[schemars(length(max = 300))]
    reason: String,
    /// Names of the routines given to this pass that you finished, including ones that turned out to have nothing to do
    #[schemars(length(max = 20), inner(length(max = 64)))]
    routines_done: Option<Vec<String>>,
}

const FINISH_PASS: &str = "End the pass. Notes are for the next pass, which starts with no memory of this one: only what isn't already on the streams, tickets and PRs, short and direct. Ask for a sleep in minutes: short when there is work you can push soon, long when everything is waiting.";

fn finish_pass_tool(deps: PassToolDeps) -> Arc<dyn Tool> {
    typed_tool(
        "finish_pass",
        FINISH_PASS,
        move |input: FinishPassInput, _| {
            let message = finish_pass(&deps, input);
            async move { Ok(json!({ "ok": true, "message": message })) }.boxed()
        },
    )
}

fn finish_pass(deps: &PassToolDeps, input: FinishPassInput) -> String {
    let offered = &deps.offered_routines;
    // A name the pass wasn't given would push that routine's next run back unseen.
    let mut reported: Vec<String> = Vec::new();
    for name in input.routines_done.unwrap_or_default() {
        if !reported.contains(&name) {
            reported.push(name);
        }
    }
    let (done, ignored): (Vec<String>, Vec<String>) = reported
        .iter()
        .cloned()
        .partition(|name| offered.contains(name));
    let not_done: Vec<&str> = offered
        .iter()
        .filter(|name| !reported.contains(name))
        .map(String::as_str)
        .collect();

    let mut outcome = deps.outcome.lock().unwrap_or_else(|e| e.into_inner());
    outcome.finished = true;
    outcome.notes = input
        .notes
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty());
    outcome.sleep_minutes = Some(input.sleep_minutes);
    outcome.reason = Some(input.reason);
    outcome.routines_done = done;

    let mut parts = vec!["Pass recorded.".to_string()];
    if !ignored.is_empty() {
        parts.push(format!(
            "Not recorded as done, since this pass wasn't given them: {}.",
            ignored.join(", ")
        ));
    }
    if !not_done.is_empty() {
        parts.push(format!(
            "Not reported done, so a later pass gets them again: {}.",
            not_done.join(", ")
        ));
    }
    parts.push("Stop here.".into());
    parts.join(" ")
}

/// Checks a field the user will approve and later passes will read: one to
/// `max` characters, all of them visible, so what the user approves is what
/// gets read.
pub fn visible_text(text: &str, max: usize) -> Result<(), String> {
    let len = text.encode_utf16().count();
    if len == 0 || len > max {
        return Err(format!("must be 1 to {max} characters"));
    }
    if has_invisible_chars(text) {
        return Err("contains invisible characters; write it in plain visible text".into());
    }
    Ok(())
}

// ---- the navTarget schema ----

// zod's `navTargetSchema`. `raise_attention` builds the same schema in
// `attention::tools`.
fn nav_target_schema(_: &mut SchemaGenerator) -> Schema {
    let uuid = || {
        json!({
            "type": "string",
            "format": "uuid",
            "pattern": yarvis_llm::schema::UUID_PATTERN,
        })
    };
    let name = || json!({ "type": "string", "minLength": 1, "maxLength": 200 });
    let positive = || json!({ "type": "integer", "exclusiveMinimum": 0, "maximum": 9_007_199_254_740_991_i64 });
    let variant = |kind: &str, fields: Vec<(&str, Value)>, required: &[&str]| {
        let mut properties = serde_json::Map::new();
        properties.insert("type".into(), json!({ "type": "string", "const": kind }));
        for (field, schema) in fields {
            properties.insert(field.into(), schema);
        }
        let mut all_required = vec!["type"];
        all_required.extend_from_slice(required);
        json!({
            "type": "object",
            "properties": properties,
            "required": all_required,
            "additionalProperties": false,
        })
    };
    let variants = vec![
        variant(
            "workspace-claude",
            vec![("workspaceId", uuid())],
            &["workspaceId"],
        ),
        variant("workspace", vec![("workspaceId", uuid())], &["workspaceId"]),
        variant(
            "terminal",
            vec![
                (
                    "sessionKey",
                    json!({ "type": "string", "minLength": 1, "maxLength": 256 }),
                ),
                ("workspaceId", uuid()),
            ],
            &["sessionKey"],
        ),
        variant("chat", vec![("sessionId", uuid())], &[]),
        variant(
            "pr",
            vec![("owner", name()), ("repo", name()), ("number", positive())],
            &["owner", "repo", "number"],
        ),
        variant(
            "azure-pr",
            vec![
                ("org", name()),
                ("project", name()),
                ("repo", name()),
                ("prId", positive()),
            ],
            &["org", "project", "repo", "prId"],
        ),
        variant(
            "issue",
            vec![
                ("provider", name()),
                ("sourceKey", name()),
                ("externalId", name()),
            ],
            &["provider", "sourceKey", "externalId"],
        ),
        variant("task", vec![("taskId", uuid())], &["taskId"]),
        variant("heads-down", vec![], &[]),
        variant("artifact", vec![("id", uuid())], &["id"]),
        variant(
            "review-workspace",
            vec![
                ("workspaceId", uuid()),
                ("prId", uuid()),
                (
                    "tab",
                    json!({ "type": "string", "enum": ["verification", "since-review"] }),
                ),
            ],
            &["workspaceId", "prId"],
        ),
    ];
    Schema::try_from(json!({ "oneOf": variants })).expect("an object schema")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_empty_too_long_or_invisible_text() {
        assert!(visible_text("Checks the release", 200).is_ok());
        assert!(visible_text("", 200).is_err());
        assert!(visible_text(&"x".repeat(201), 200).is_err());
        assert!(visible_text("Checks\u{200B} the release", 200).is_err());
    }

    #[test]
    fn starts_a_pass_with_nothing_finished_and_no_routines_done() {
        assert_eq!(
            PassOutcome::default(),
            PassOutcome {
                finished: false,
                notes: None,
                sleep_minutes: None,
                reason: None,
                routines_done: vec![],
            }
        );
    }
}
