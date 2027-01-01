//! Ship streams: a work stream that carries one GitHub PR from CI to
//! production through fixed stages.
//!
//! The stage, and how each stage ended, are recorded here so the Heads down
//! page can show them. A pass reports the current stage done or failed and the
//! next stage is decided in code, so it can't report stages out of order.
//! Whether a stage really passed is the pass's word, except the merge, which
//! is checked against GitHub. Merging, deploying and reverting still go through
//! the pass's approval rules (`heads_down::policy`); nothing here runs them.

use std::sync::Arc;

use crate::features::pr::types::PrRef;
use crate::features::workspaces::service::{RepoRemote, parse_repo_remote};
use chrono::Duration;
use futures_util::future::BoxFuture;
use serde::Serialize;
use serde_json::Value;
use sqlx::PgPool;
use yarvis_db::Timestamp;
use yarvis_forge::azure::AzureRef;

use super::service::{
    UpdateOptions, UpdateStreamInput, WorkStream, find_streams_linked_to, get_stream, update_stream,
};
use super::types::{
    PrProvider, ReviewGateResult, SafeToShip, ShipLogEntry, ShipReviewGate, ShipStage,
    ShipStageOutcome, ShipStageResult, WorkStreamLinkRef, WorkStreamShip, WorkStreamStatus,
};
use crate::AppState;
use crate::features::attention::nav_target::AttentionNavTarget;
use crate::features::attention::raise::{
    RaisableKind, RaiseAttention, raise_attention, resolve_raised_attention,
};
use crate::features::attention::service::{AttentionCategory, AttentionSource};
use crate::features::factory::forge::azure_for;
use crate::features::pr::source::pr_source_for;
use crate::features::workspaces::service::list_repos;

/// Stages after the merge: what goes wrong here is live, so a failure proposes a revert.
pub const AFTER_MERGE_STAGES: [ShipStage; 4] = [
    ShipStage::Deploy,
    ShipStage::MonitorDeploy,
    ShipStage::MonitorProduction,
    ShipStage::TestProduction,
];

/// Kept so a stream row stays small; the oldest lines go first.
const MAX_SHIP_LOG_ENTRIES: usize = 50;
pub const MAX_SHIP_LOG_CHARS: usize = 1000;

/// The playbook prompts each stage follows when the repo has them. The merge
/// stage also checks `reviewBeforeMerge`, the user's list of what must be true
/// of the review before anything merges.
fn stage_playbook(stage: ShipStage) -> &'static [&'static str] {
    match stage {
        ShipStage::Ci => &["ci"],
        ShipStage::Reviewer => &["pickReviewer"],
        ShipStage::Feedback => &["feedback"],
        ShipStage::StagingTest => &["testStaging"],
        ShipStage::Merge => &["reviewBeforeMerge", "merge"],
        ShipStage::Deploy => &["deploy"],
        ShipStage::MonitorDeploy => &["monitorDeploy"],
        ShipStage::MonitorProduction => &["monitorProduction"],
        ShipStage::TestProduction => &["testProduction"],
        ShipStage::Done => &[],
    }
}

/// Stages that only exist to run a playbook step, so they are skipped when the
/// repo's step is empty. The rest have work of their own and always run.
fn playbook_only(stage: ShipStage) -> bool {
    stage == ShipStage::StagingTest || AFTER_MERGE_STAGES.contains(&stage)
}

/// Stages a pass checks on a cadence rather than finishing in one go.
fn is_monitor_stage(stage: ShipStage) -> bool {
    matches!(
        stage,
        ShipStage::MonitorDeploy | ShipStage::MonitorProduction
    )
}

/// Mirrored by `SHIP_STAGE_LABEL` in src/components/headsDown/StreamList.tsx.
pub fn stage_label(stage: ShipStage) -> &'static str {
    match stage {
        ShipStage::Ci => "CI",
        ShipStage::Reviewer => "Reviewer",
        ShipStage::Feedback => "Review feedback",
        ShipStage::StagingTest => "Staging test",
        ShipStage::Merge => "Merge",
        ShipStage::Deploy => "Deploy",
        ShipStage::MonitorDeploy => "Watch deploy",
        ShipStage::MonitorProduction => "Watch production",
        ShipStage::TestProduction => "Production test",
        ShipStage::Done => "Done",
    }
}

/// The next step a stage means, as the stream's next action. App-written, so
/// it is safe to show.
pub fn ship_next_action(stage: ShipStage) -> &'static str {
    match stage {
        ShipStage::Ci => "Get CI green",
        ShipStage::Reviewer => "Request a review",
        ShipStage::Feedback => "Get the review feedback addressed",
        ShipStage::StagingTest => "Test the change in staging",
        ShipStage::Merge => "Merge the PR",
        ShipStage::Deploy => "Run the deploy steps",
        ShipStage::MonitorDeploy => "Watch the deploy until it finishes",
        ShipStage::MonitorProduction => "Watch production",
        ShipStage::TestProduction => "Test the change in production",
        ShipStage::Done => "Shipped",
    }
}

/// A repo's playbook: trimmed prompts by key, as `repos.playbooks` stores them.
pub type RepoPlaybooks = Value;

fn has_step(playbook: &RepoPlaybooks, key: &str) -> bool {
    playbook
        .get(key)
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
}

/// The prompts in the repo's playbook that a stage follows. A missing playbook has none.
fn stage_playbook_steps(stage: ShipStage, playbook: Option<&RepoPlaybooks>) -> Vec<&'static str> {
    let Some(playbook) = playbook else {
        return Vec::new();
    };
    stage_playbook(stage)
        .iter()
        .copied()
        .filter(|key| has_step(playbook, key))
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShipPr {
    pub repo: String,
    pub number: i64,
    pub url: String,
}

/// A GitHub PR from `owner/repo#N` or its URL; `None` for anything else.
pub fn parse_ship_pr(input: &str) -> Option<ShipPr> {
    static PR_URL: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)^https://github\.com/([\w.-]+)/([\w.-]+)/pull/(\d+)(?:[/?#].*)?$")
            .expect("valid")
    });
    static PR_REF: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^([\w-]+)/([\w.-]+)#(\d+)$").expect("valid")
    });
    let text = input.trim();
    let caps = PR_URL.captures(text).or_else(|| PR_REF.captures(text))?;
    // Within JavaScript's safe-integer range, which the web UI can hold exactly.
    let number: i64 = caps[3]
        .parse()
        .ok()
        .filter(|n| *n > 0 && *n <= 9_007_199_254_740_991)?;
    let repo = format!("{}/{}", &caps[1], &caps[2]);
    Some(ShipPr {
        url: format!("https://github.com/{repo}/pull/{number}"),
        repo,
        number,
    })
}

/// The open stream already shipping a PR, if there is one.
pub async fn open_ship_stream_for(db: &PgPool, pr: &ShipPr) -> sqlx::Result<Option<WorkStream>> {
    let pr_ref = WorkStreamLinkRef::Pr {
        provider: PrProvider::Github,
        url: pr.url.clone(),
    };
    Ok(find_streams_linked_to(db, &pr_ref)
        .await?
        .into_iter()
        .find(|s| s.ship.is_some() && s.status.is_open()))
}

pub fn initial_ship(pr: ShipPr) -> WorkStreamShip {
    WorkStreamShip {
        repo: pr.repo,
        number: pr.number,
        url: pr.url,
        stage: ShipStage::Ci,
        stages: Default::default(),
        monitor_started_at: None,
        monitor_until: None,
        log: Vec::new(),
        review_gate: None,
        safe_to_ship: None,
    }
}

/// The attention item a failed stage raises, one per stream and stage.
pub fn ship_attention_key(stream_id: uuid::Uuid, stage: ShipStage) -> String {
    format!("ship:{stream_id}:{stage}")
}

/// The repo's playbook, or `None` when no registered repo matches: then
/// nothing is known about which steps the user wants, so no stage is skipped
/// for them.
async fn playbook_for(db: &PgPool, repo: &str) -> sqlx::Result<Option<RepoPlaybooks>> {
    let wanted = repo.to_lowercase();
    Ok(list_repos(db)
        .await?
        .into_iter()
        .find(|r| {
            let name = match parse_repo_remote(&r.clone_url) {
                Some(RepoRemote::Azure { org, project, repo }) => format!("{org}/{project}/{repo}"),
                _ => format!("{}/{}", r.owner, r.repo),
            };
            name.to_lowercase() == wanted
        })
        .map(|r| r.playbooks))
}

/// The first stage from `index` on that has work to do, and the playbook
/// stages passed over.
fn first_stage_to_run(
    index: usize,
    playbook: Option<&RepoPlaybooks>,
) -> (ShipStage, Vec<ShipStage>) {
    let mut auto_skipped = Vec::new();
    for stage in ShipStage::ALL.into_iter().skip(index) {
        // With no playbook known for the repo, nothing is skipped on the user's behalf.
        let empty_step = playbook_only(stage)
            && playbook.is_some()
            && stage_playbook_steps(stage, playbook).is_empty();
        if !empty_step {
            return (stage, auto_skipped);
        }
        auto_skipped.push(stage);
    }
    (ShipStage::Done, auto_skipped)
}

/// What the PR's provider shows of it right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrState {
    pub merged: bool,
    pub head_sha: String,
}

/// Whether the PR is merged and its head commit, read live, or why it couldn't
/// be read. Takes `owner/repo`, or `org/project/repo` on Azure DevOps, and the
/// number.
pub type PrStateCheck =
    Arc<dyn Fn(String, i64) -> BoxFuture<'static, Result<PrState, String>> + Send + Sync>;

/// Reads the PR with the user's token. GitHub's GraphQL state is OPEN, CLOSED
/// or MERGED.
pub fn pr_state_check(state: AppState) -> PrStateCheck {
    Arc::new(move |repo: String, number: i64| {
        let state = state.clone();
        Box::pin(async move {
            let mut parts = repo.splitn(3, '/').map(str::to_string);
            let mut part = || parts.next().unwrap_or_default();
            let (first, second, third) = (part(), part(), part());
            if !third.is_empty() {
                let at = AzureRef {
                    project: second,
                    repo: third,
                    pr_id: number,
                };
                // The PR detail's head is from Azure's last test merge, which
                // trails a push. This one is read from the branch.
                let pr = azure_for(&state, &first)
                    .await?
                    .pr_head(&at)
                    .await
                    .map_err(|e| e.to_string())?;
                return Ok(PrState {
                    merged: pr.merged,
                    head_sha: pr.head_sha,
                });
            }
            let pr_ref = PrRef::Github {
                owner: first,
                repo: second,
                number,
            };
            let source = pr_source_for(&state, &pr_ref).await?;
            let detail = source.detail().await.map_err(|e| e.to_string())?;
            Ok(PrState {
                merged: detail.state.eq_ignore_ascii_case("MERGED"),
                head_sha: detail.head_sha,
            })
        })
    })
}

#[derive(Debug, Clone)]
pub struct ReviewGateInput {
    pub result: ReviewGateResult,
    pub note: String,
}

#[derive(Debug, Clone)]
pub struct ShipUpdateInput {
    /// The stage the pass believes is current, so a stale read can't finish the wrong one.
    pub stage: ShipStage,
    pub outcome: Option<ShipStageOutcome>,
    /// What ran and what was seen, appended to the ship log.
    pub log: Option<String>,
    /// `None` leaves it; `Some(None)` clears it.
    pub waiting_on: Option<Option<String>>,
    /// The pass's check of the repo's reviewBeforeMerge playbook step, recorded
    /// against the PR's current head commit.
    pub review_gate: Option<ReviewGateInput>,
}

impl ShipUpdateInput {
    pub fn new(stage: ShipStage) -> Self {
        Self {
            stage,
            outcome: None,
            log: None,
            waiting_on: None,
            review_gate: None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ShipSettings {
    pub monitor_window_minutes: i64,
    pub check_every_minutes: i64,
}

#[derive(Clone, Default)]
pub struct ShipUpdateOptions {
    pub now: Option<Timestamp>,
    /// Leaves a stream the user paused untouched.
    pub unless_paused: bool,
    /// Absent, the merge stage can't be left and a review gate can't be
    /// recorded, since nothing can read the PR.
    pub check_pr: Option<PrStateCheck>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShipUpdated {
    pub stage: ShipStage,
    /// Stages passed over because the playbook has no step for them.
    pub auto_skipped: Vec<ShipStage>,
    /// The repo's playbook prompts the new stage follows; read them with get_repo_playbook.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub playbook_steps: Option<Vec<&'static str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub monitor_until: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_check_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// A refusal the pass reads, or a database failure.
#[derive(Debug, thiserror::Error)]
pub enum ShipUpdateError {
    #[error("{0}")]
    Refused(String),
    /// The PR's head isn't the commit the user was shown.
    #[error(
        "The PR has a newer commit than the one you were shown. Look at it before marking the PR safe to ship."
    )]
    HeadMoved,
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

fn refused(message: impl Into<String>) -> ShipUpdateError {
    ShipUpdateError::Refused(message.into())
}

fn minutes_from(now: Timestamp, minutes: i64) -> Timestamp {
    Timestamp(now.0 + Duration::minutes(minutes))
}

/// The first `max` UTF-16 units of `text`, as JavaScript's `slice` cut it.
fn js_slice(text: &str, max: usize) -> String {
    let mut units = 0;
    let mut out = String::new();
    for c in text.chars() {
        units += c.len_utf16();
        if units > max {
            break;
        }
        out.push(c);
    }
    out
}

fn append_log(
    ship: &WorkStreamShip,
    stage: ShipStage,
    text: &str,
    now: Timestamp,
) -> Vec<ShipLogEntry> {
    let mut log = ship.log.clone();
    log.push(ShipLogEntry {
        at: now.to_js_string(),
        stage,
        text: js_slice(text, MAX_SHIP_LOG_CHARS),
    });
    let excess = log.len().saturating_sub(MAX_SHIP_LOG_ENTRIES);
    log.drain(..excess);
    log
}

const CHECK_AGAIN: &str = "check each item in the repo's reviewBeforeMerge playbook step against the PR and pass reviewGate; if any is unmet, ask the user instead";

/// Records progress on a ship stream's current stage. `Done` moves to the next
/// stage, passing over playbook stages the user left empty; `Failed` keeps the
/// stage, puts the stream on the user and raises an attention item; no outcome
/// only adds to the log. The merge stage is left only once GitHub shows the PR
/// merged, and production monitoring only once its window ends.
pub async fn update_ship_stage(
    db: &PgPool,
    stream: &WorkStream,
    input: ShipUpdateInput,
    settings: ShipSettings,
    options: ShipUpdateOptions,
) -> Result<ShipUpdated, ShipUpdateError> {
    let now = options.now.unwrap_or_else(Timestamp::now);
    let Some(ship) = &stream.ship else {
        return Err(refused("this work stream isn't shipping a PR"));
    };
    if ship.stage == ShipStage::Done {
        return Err(refused("this PR has already shipped"));
    }
    // Only the user reopens a closed stream; reporting a stage would bring it back.
    if stream.status.is_closed() {
        return Err(refused("this work stream is closed"));
    }
    if input.stage != ship.stage {
        return Err(refused(format!(
            "the stream is at stage {}, not {}",
            ship.stage, input.stage
        )));
    }
    let stage = ship.stage;
    let after_merge = AFTER_MERGE_STAGES.contains(&stage);
    let finishing = matches!(
        input.outcome,
        Some(ShipStageOutcome::Done | ShipStageOutcome::Skipped)
    );
    let mut updated_ship = ship.clone();
    if let Some(log) = &input.log {
        updated_ship.log = append_log(ship, stage, log, now);
    }
    let mut patch = UpdateStreamInput {
        waiting_on: input.waiting_on.clone(),
        ..UpdateStreamInput::default()
    };
    let mut result = ShipUpdated {
        stage,
        auto_skipped: Vec::new(),
        playbook_steps: None,
        monitor_until: None,
        next_check_at: None,
        note: None,
    };
    #[derive(PartialEq)]
    enum Alert {
        Raise,
        Resolve,
    }
    let mut attention: Option<Alert> = None;
    let playbook = if finishing {
        playbook_for(db, &ship.repo).await?
    } else {
        None
    };

    if input.outcome == Some(ShipStageOutcome::Skipped) {
        if !playbook_only(stage) {
            return Err(refused(format!(
                "{stage} can't be skipped; mark it done with a log saying why"
            )));
        }
        if let Some(key) = stage_playbook_steps(stage, playbook.as_ref()).first() {
            return Err(refused(format!(
                "the playbook has a {key} step for this repo; follow it"
            )));
        }
    }
    if finishing
        && stage == ShipStage::MonitorProduction
        && let Some(until) = &ship.monitor_until
        && Timestamp::parse(until).is_some_and(|u| now < u)
    {
        return Err(refused(format!(
            "keep watching production until {until}; log what you see in the meantime"
        )));
    }

    // Read at most once per call: the merge check and the review gate both need it.
    let mut pr_state: Option<Result<PrState, String>> = None;
    let read_pr = async |cache: &mut Option<Result<PrState, String>>| -> Result<PrState, String> {
        if cache.is_none() {
            *cache = Some(match &options.check_pr {
                Some(check) => check(ship.repo.clone(), ship.number).await,
                None => Err("no way to read the PR".into()),
            });
        }
        cache.clone().expect("just filled")
    };

    if let Some(gate) = &input.review_gate {
        if after_merge {
            return Err(refused("the review gate is checked before the merge"));
        }
        let pr = read_pr(&mut pr_state).await.map_err(|e| {
            refused(format!(
                "couldn't read the PR's head commit ({}); try again later",
                js_slice(&e, 200)
            ))
        })?;
        updated_ship.review_gate = Some(ShipReviewGate {
            result: gate.result,
            head_sha: pr.head_sha,
            at: now.to_js_string(),
            note: js_slice(&gate.note, MAX_SHIP_LOG_CHARS),
        });
    }

    if finishing && stage == ShipStage::Merge {
        let checked = read_pr(&mut pr_state).await.map_err(|e| {
            refused(format!(
                "couldn't confirm the PR is merged ({}); try again later or ask the user",
                js_slice(&e, 200)
            ))
        })?;
        if !checked.merged {
            return Err(refused("the PR isn't merged yet"));
        }
    }

    if input.outcome == Some(ShipStageOutcome::Failed) {
        updated_ship.stages.insert(
            stage,
            ShipStageResult {
                status: ShipStageOutcome::Failed,
                at: now.to_js_string(),
                note: input.log.clone(),
            },
        );
        patch.status = Some(WorkStreamStatus::WaitingOnUser);
        // A failure always names the user, even when the pass sent an empty waitingOn.
        if matches!(patch.waiting_on, None | Some(None)) {
            patch.waiting_on = Some(Some(format!(
                "You: {} failed on {}#{}",
                stage_label(stage).to_lowercase(),
                ship.repo,
                ship.number
            )));
        }
        attention = Some(Alert::Raise);
        if after_merge {
            result.note = Some("Propose a revert: read the playbook's revert step with get_repo_playbook and make the revert call it describes, as an instruction to the PR's workspace or a revert tool. A revert waits for the user's approval; if the call runs straight away instead, say so in finish_pass's notes. With no revert step, ask the user with ask_user.".into());
        }
    } else if finishing && let Some(outcome) = input.outcome {
        // After the merge a failure was a production alarm, so its alert stays for the user to clear.
        if ship
            .stages
            .get(&stage)
            .is_some_and(|r| r.status == ShipStageOutcome::Failed)
            && !after_merge
        {
            attention = Some(Alert::Resolve);
        }
        let mut stages = ship.stages.clone();
        stages.insert(
            stage,
            ShipStageResult {
                status: outcome,
                at: now.to_js_string(),
                note: input.log.clone(),
            },
        );
        let (next, auto_skipped) = first_stage_to_run(stage.index() + 1, playbook.as_ref());
        // The user marking the PR safe to ship at its current head is their
        // go-ahead to merge it, so it stands in for the review gate.
        if next == ShipStage::Merge
            && playbook
                .as_ref()
                .is_some_and(|p| has_step(p, "reviewBeforeMerge"))
        {
            if updated_ship.review_gate.is_none() && updated_ship.safe_to_ship.is_none() {
                return Err(refused(format!(
                    "the review gate hasn't been checked: {CHECK_AGAIN}"
                )));
            }
            let pr = read_pr(&mut pr_state).await.map_err(|e| {
                refused(format!(
                    "couldn't read the PR's head commit ({}); try again later",
                    js_slice(&e, 200)
                ))
            })?;
            let at_head = |sha: Option<&String>| sha.is_some_and(|sha| *sha == pr.head_sha);
            let gate_holds = at_head(updated_ship.review_gate.as_ref().map(|g| &g.head_sha));
            let marked_safe = at_head(updated_ship.safe_to_ship.as_ref().map(|s| &s.head_sha));
            if !gate_holds && !marked_safe {
                return Err(refused(match updated_ship.review_gate {
                    None => format!("the review gate hasn't been checked: {CHECK_AGAIN}"),
                    Some(_) => format!(
                        "the PR has new commits since the review gate was checked: {CHECK_AGAIN}"
                    ),
                }));
            }
        }
        for skipped in &auto_skipped {
            stages.insert(
                *skipped,
                ShipStageResult {
                    status: ShipStageOutcome::Skipped,
                    at: now.to_js_string(),
                    note: Some("No playbook step for this stage.".into()),
                },
            );
        }
        updated_ship.stage = next;
        updated_ship.stages = stages;
        result.stage = next;
        result.playbook_steps = Some(stage_playbook_steps(next, playbook.as_ref()));
        result.auto_skipped = auto_skipped;
        patch.next_action = Some(Some(ship_next_action(next).to_string()));
        if input.waiting_on.is_none() {
            patch.waiting_on = Some(None);
        }
        patch.status = Some(if next == ShipStage::Done {
            WorkStreamStatus::Done
        } else {
            WorkStreamStatus::Active
        });
        if next == ShipStage::MonitorProduction {
            let until = minutes_from(now, settings.monitor_window_minutes).to_js_string();
            updated_ship.monitor_started_at = Some(now.to_js_string());
            updated_ship.monitor_until = Some(until.clone());
            result.monitor_until = Some(until);
        }
    }

    // A monitored stage is looked at again on the cadence, not on every pass.
    if is_monitor_stage(updated_ship.stage) && input.outcome != Some(ShipStageOutcome::Failed) {
        let next_check = minutes_from(now, settings.check_every_minutes);
        patch.wake_at = Some(Some(next_check));
        result.next_check_at = Some(next_check.to_js_string());
    } else if finishing {
        patch.wake_at = Some(None);
    }

    // A push since the user marked the PR safe to ship ends their go-ahead.
    if let Some(Ok(pr)) = &pr_state
        && updated_ship
            .safe_to_ship
            .as_ref()
            .is_some_and(|s| s.head_sha != pr.head_sha)
    {
        updated_ship.safe_to_ship = None;
    }

    patch.ship = Some(Some(updated_ship));
    let updated = update_stream(
        db,
        stream.id,
        patch,
        UpdateOptions {
            unless_paused: options.unless_paused,
            expected_ship: Some(Some(ship.clone())),
        },
    )
    .await?;
    if updated.is_none() {
        return Err(refused(
            "the stream changed since you read it, or was paused; read it again",
        ));
    }

    let key = ship_attention_key(stream.id, stage);
    match attention {
        Some(Alert::Raise) => {
            // The title is fixed text: the repo name came from a model and could say anything.
            let body = match &input.log {
                Some(log) => format!(
                    "{}#{}\n\nHeads down reported: {log}",
                    ship.repo, ship.number
                ),
                None => format!("{}#{}", ship.repo, ship.number),
            };
            raise_attention(
                db,
                RaiseAttention {
                    body: Some(body),
                    nav_target: Some(AttentionNavTarget::HeadsDown),
                    dedupe_key: Some(key),
                    ..RaiseAttention::new(
                        AttentionCategory::Build,
                        RaisableKind::Action,
                        format!("Ship stage failed: {}", stage_label(stage)),
                    )
                },
            )
            .await?;
        }
        Some(Alert::Resolve) => {
            resolve_raised_attention(db, &key, AttentionSource::System).await?;
        }
        None => {}
    }
    Ok(result)
}

/// A ship stream's PR's head commit, read live for the user to look at before
/// marking it. `None` when there is no such stream.
pub async fn safe_to_ship_head(
    db: &PgPool,
    stream_id: uuid::Uuid,
    check_pr: &PrStateCheck,
) -> Result<Option<String>, ShipUpdateError> {
    let markable = read_markable(db, stream_id, check_pr).await?;
    Ok(markable.map(|m| m.head_sha))
}

/// Marks a ship stream's PR safe to ship at `head_sha`, the commit the user
/// was shown, refusing if the PR's head is another one. Heads-down mode then
/// merges it and tells its workspace's session to deploy it, without asking,
/// while the PR stays at that commit (`heads_down::policy`). Only the user's route calls this: no tool sets it.
/// `None` when there is no such stream.
pub async fn mark_safe_to_ship(
    db: &PgPool,
    stream_id: uuid::Uuid,
    head_sha: &str,
    check_pr: &PrStateCheck,
    now: Timestamp,
) -> Result<Option<WorkStream>, ShipUpdateError> {
    let Some(markable) = read_markable(db, stream_id, check_pr).await? else {
        return Ok(None);
    };
    if markable.head_sha != head_sha {
        return Err(ShipUpdateError::HeadMoved);
    }
    let marked = WorkStreamShip {
        safe_to_ship: Some(SafeToShip {
            head_sha: markable.head_sha,
            at: now.to_js_string(),
        }),
        ..markable.ship.clone()
    };
    replace_ship(db, stream_id, &markable.ship, marked)
        .await
        .map(Some)
}

struct Markable {
    ship: WorkStreamShip,
    head_sha: String,
}

/// A stream whose PR the user may mark safe to ship, with the PR's head read
/// live. `None` when there is no such stream.
async fn read_markable(
    db: &PgPool,
    stream_id: uuid::Uuid,
    check_pr: &PrStateCheck,
) -> Result<Option<Markable>, ShipUpdateError> {
    let Some(found) = get_stream(db, stream_id).await? else {
        return Ok(None);
    };
    let stream = found.stream;
    let Some(ship) = stream.ship else {
        return Err(refused("this work stream isn't shipping a PR"));
    };
    if ship.stage == ShipStage::Done || stream.status.is_closed() {
        return Err(refused("this work stream has finished"));
    }
    let pr = check_pr(ship.repo.clone(), ship.number)
        .await
        .map_err(|e| {
            refused(format!(
                "couldn't read the PR's head commit ({}); try again later",
                js_slice(&e, 200)
            ))
        })?;
    Ok(Some(Markable {
        ship,
        head_sha: pr.head_sha,
    }))
}

/// Takes back the user's safe-to-ship mark. `None` when there is no such stream.
pub async fn clear_safe_to_ship(
    db: &PgPool,
    stream_id: uuid::Uuid,
) -> Result<Option<WorkStream>, ShipUpdateError> {
    let Some(found) = get_stream(db, stream_id).await? else {
        return Ok(None);
    };
    let stream = found.stream;
    let Some(ship) = &stream.ship else {
        return Err(refused("this work stream isn't shipping a PR"));
    };
    if ship.safe_to_ship.is_none() {
        return Ok(Some(stream));
    }
    drop_safe_to_ship(db, stream.id, ship).await.map(Some)
}

/// `ship` without its safe-to-ship mark, written only while the stream still has `ship`.
pub async fn drop_safe_to_ship(
    db: &PgPool,
    stream_id: uuid::Uuid,
    ship: &WorkStreamShip,
) -> Result<WorkStream, ShipUpdateError> {
    let cleared = WorkStreamShip {
        safe_to_ship: None,
        ..ship.clone()
    };
    replace_ship(db, stream_id, ship, cleared).await
}

/// Writes `ship` only while the stream still has `expected`, so a stage the
/// pass reported in between isn't lost.
async fn replace_ship(
    db: &PgPool,
    stream_id: uuid::Uuid,
    expected: &WorkStreamShip,
    ship: WorkStreamShip,
) -> Result<WorkStream, ShipUpdateError> {
    update_stream(
        db,
        stream_id,
        UpdateStreamInput {
            ship: Some(Some(ship)),
            ..UpdateStreamInput::default()
        },
        UpdateOptions {
            unless_paused: false,
            expected_ship: Some(Some(expected.clone())),
        },
    )
    .await?
    .ok_or_else(|| refused("the stream changed in the meantime; try again"))
}
