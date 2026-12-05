//! Finding the work that fell off the user's radar, and deciding what to
//! point them at next. It owns no table: it reads the PR provider, the
//! workspace and task services, the agent's own todos and the event log, then
//! ranks. Every item carries a `key`, the same one a dismissal is recorded
//! against, so "not that one" sticks.
//! Ported from `sidecar/src/digest/service.ts`.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Duration, Utc};
use futures_util::future::try_join_all;
use sqlx::PgPool;
use sqlx::types::Json;
use uuid::Uuid;
use yarvis_db::Timestamp;
use yarvis_forge::github::{GithubClient, PrNumberRef};
use yarvis_forge::types::pr::{PrInvolvement, PrRef, PrSummary};

use super::dismissals::dismissed_keys;
use crate::AppState;
use crate::features::attention::category::stream_category;
use crate::features::attention::nav_target::{
    AttentionNavTarget, ReviewWorkspaceTab, pr_nav_target,
};
use crate::features::attention::service::AttentionCategory;
use crate::features::events::{
    EventType, ListEvents, REVIEW_EVENT_TYPES, count_events_by_type, list_events,
};
use crate::features::github::config::get_github_pr_config;
use crate::features::github::github_client;
use crate::features::github::reviewing::{
    get_reviewing_list, is_review_complete, viewed_refs_from_events,
};
use crate::features::heads_down::service::{
    HeadsDownQuestion, ListQuestionsOptions, QuestionKind, list_questions,
};
use crate::features::review_workspaces::kickoff::short_pr_name;
use crate::features::review_workspaces::service::{ReviewWorkspaceSummary, list_review_workspaces};
use crate::features::tasks::{TaskFilter, TaskStatus, list_tasks};
use crate::features::todos::{ListTodos, TodoStatus, list_todos};
use crate::features::workspaces::service::{
    CheckRollup, WorkspaceStatus, WorkspaceSummary, list_workspaces,
};

/// Where a dangling item came from, which is also its ranking bucket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DanglingKind {
    MyPr,
    ReviewRequested,
    ReviewInProgress,
    ReviewReady,
    Question,
    Workspace,
    Task,
    Todo,
}

impl DanglingKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MyPr => "my-pr",
            Self::ReviewRequested => "review-requested",
            Self::ReviewInProgress => "review-in-progress",
            Self::ReviewReady => "review-ready",
            Self::Question => "question",
            Self::Workspace => "workspace",
            Self::Task => "task",
            Self::Todo => "todo",
        }
    }

    /// Ranking weight: finishing beats starting, and a review someone is
    /// waiting on beats the user's own PR sitting in a queue.
    fn weight(self) -> f64 {
        match self {
            Self::ReviewInProgress | Self::Question => 5.0,
            Self::ReviewReady | Self::ReviewRequested => 4.0,
            Self::Workspace => 3.0,
            Self::MyPr => 2.0,
            Self::Todo | Self::Task => 1.0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DanglingItem {
    /// Stable identity, used for dismissals and for de-duplication.
    pub key: String,
    pub kind: DanglingKind,
    pub title: String,
    /// Why this is outstanding, in words the agent can relay.
    pub reason: String,
    pub url: Option<String>,
    pub nav_target: Option<AttentionNavTarget>,
    /// Last time anything happened to it, for staleness ordering.
    pub updated_at: Option<String>,
    /// When it started waiting on the user: their last touch of a review they
    /// started, when a prepared review reached them, when a question was
    /// asked. Only items with one can stall (`stalled`).
    pub waiting_since: Option<DateTime<Utc>>,
    /// The attention category a reminder about it goes under.
    pub category: Option<AttentionCategory>,
}

impl DanglingItem {
    pub fn new(
        key: impl Into<String>,
        kind: DanglingKind,
        title: impl Into<String>,
        reason: impl Into<String>,
    ) -> Self {
        Self {
            key: key.into(),
            kind,
            title: title.into(),
            reason: reason.into(),
            url: None,
            nav_target: None,
            updated_at: None,
            waiting_since: None,
            category: None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct DanglingWork {
    pub items: Vec<DanglingItem>,
    /// Sources that couldn't be read, so the agent can say so.
    pub unavailable: Vec<String>,
}

fn pr_ref(pr: &PrSummary) -> PrRef {
    PrRef::Github {
        owner: pr.owner.clone(),
        repo: pr.repo.clone(),
        number: pr.number,
    }
}

/// An item for a provider PR.
fn pr_item(pr: &PrSummary, kind: DanglingKind, reason: String) -> DanglingItem {
    let identity = pr_ref(pr);
    DanglingItem {
        url: Some(pr.url.clone()),
        nav_target: Some(pr_nav_target(&identity)),
        updated_at: Some(pr.updated_at.clone()),
        ..DanglingItem::new(
            identity.key(),
            kind,
            format!("{}/{}#{} {}", pr.owner, pr.repo, pr.number, pr.title),
            reason,
        )
    }
}

/// The user's last look at a PR: opening it in Yarvis, or its review
/// workspace.
struct ReviewTouch {
    at: DateTime<Utc>,
    /// Workspace id and PR id.
    workspace: Option<(Uuid, Uuid)>,
}

fn review_workspace_target(
    (workspace_id, pr_id): (Uuid, Uuid),
    tab: Option<ReviewWorkspaceTab>,
) -> AttentionNavTarget {
    AttentionNavTarget::ReviewWorkspace {
        workspace_id: workspace_id.to_string(),
        pr_id: pr_id.to_string(),
        tab,
    }
}

fn in_progress_item(item: &PrInvolvement, touch: Option<&ReviewTouch>) -> DanglingItem {
    let mut out = pr_item(
        &item.summary,
        DanglingKind::ReviewInProgress,
        "you looked at or commented on this but never signed it off".into(),
    );
    if let Some(workspace) = touch.and_then(|t| t.workspace) {
        out.nav_target = Some(review_workspace_target(workspace, None));
    }
    out.category = Some(AttentionCategory::Review);
    // Only a review with nothing said yet can stall: a comment or verdict is
    // the user acting on it.
    out.waiting_since = touch
        .filter(|_| item.my_review_states.is_empty())
        .map(|t| t.at);
    out
}

/// Upper bound on the `pr.viewed` rows read for when each PR was last looked at.
const MAX_VIEW_EVENTS: i64 = 500;

/// When the user last looked at each GitHub PR, by its key.
async fn review_touches(
    db: &PgPool,
    since: DateTime<Utc>,
    workspaces: &[ReviewWorkspaceSummary],
) -> sqlx::Result<HashMap<String, ReviewTouch>> {
    let mut touches: HashMap<String, ReviewTouch> = HashMap::new();
    // Keeps the latest time, but remembers a workspace from any touch: it is a
    // better place to send the user than the PRs tab, even when a later view
    // was there.
    let mut touch = |key: String, at: DateTime<Utc>, workspace: Option<(Uuid, Uuid)>| {
        let seen = touches.entry(key).or_insert(ReviewTouch { at, workspace });
        if seen.at < at {
            seen.at = at;
            seen.workspace = workspace.or(seen.workspace);
        } else {
            seen.workspace = seen.workspace.or(workspace);
        }
    };
    let viewed = list_events(
        db,
        &ListEvents {
            types: vec![EventType::PrViewed],
            since: Some(Timestamp(since)),
            limit: Some(MAX_VIEW_EVENTS),
            ..ListEvents::default()
        },
    )
    .await?;
    for row in viewed {
        if let Some(r) = viewed_refs_from_events([row.payload.as_ref()]).pop() {
            let key = PrRef::Github {
                owner: r.owner,
                repo: r.repo,
                number: r.number,
            }
            .key();
            touch(key, row.occurred_at.0, None);
        }
    }
    for ws in workspaces {
        let Some(opened) = ws.workspace.last_opened_at else {
            continue;
        };
        if ws.workspace.status != "active" {
            continue;
        }
        for pr in &ws.prs {
            let pr = &pr.0;
            if matches!(pr.pr_ref, PrRef::Github { .. }) {
                touch(pr.ref_key.clone(), opened.0, Some((ws.workspace.id, pr.id)));
            }
        }
    }
    Ok(touches)
}

/// A review workspace PR the searches don't cover is looked up; at most this
/// many at once.
const MAX_WORKSPACE_LOOKUPS: usize = 40;

/// Review prep's finished states, each of which raised an item for the user.
const PREPARED_STATES: [&str; 3] = ["ready", "failed", "needs-go-ahead"];

fn prepared_reason(state: &str) -> &'static str {
    match state {
        "failed" => "review prep couldn't finish it and you haven't opened it",
        "needs-go-ahead" => "review prep is waiting on your go-ahead for its checks",
        _ => "review prep got it ready for you and you haven't opened it",
    }
}

#[derive(sqlx::FromRow)]
struct PreparedRow {
    ref_key: String,
    #[sqlx(rename = "ref")]
    pr_ref: Json<PrRef>,
    state: String,
    workspace_id: Uuid,
    pr_id: Uuid,
    raised_at: Timestamp,
}

/// Prepared reviews the user hasn't opened since they reached them, keyed by
/// PR so the item stands in for the PR's other entries.
async fn prepared_reviews(
    db: &PgPool,
    workspaces: &[ReviewWorkspaceSummary],
) -> sqlx::Result<Vec<DanglingItem>> {
    let rows: Vec<PreparedRow> = sqlx::query_as(
        "SELECT ref_key, ref, state, workspace_id, pr_id, raised_at FROM review_preps
         WHERE state = ANY($1) AND raised_at IS NOT NULL
           AND workspace_id IS NOT NULL AND pr_id IS NOT NULL",
    )
    .bind(&PREPARED_STATES[..])
    .fetch_all(db)
    .await?;
    let active: HashMap<Uuid, &ReviewWorkspaceSummary> = workspaces
        .iter()
        .filter(|w| w.workspace.status == "active")
        .map(|w| (w.workspace.id, w))
        .collect();
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            let ws = active.get(&row.workspace_id)?;
            let pr = &ws.prs.iter().find(|p| p.0.id == row.pr_id)?.0;
            if ws
                .workspace
                .last_opened_at
                .is_some_and(|at| at.0 >= row.raised_at.0)
            {
                return None;
            }
            let title = format!("{} {}", short_pr_name(&row.pr_ref.0), pr.title);
            Some(DanglingItem {
                nav_target: Some(review_workspace_target(
                    (ws.workspace.id, pr.id),
                    Some(ReviewWorkspaceTab::Verification),
                )),
                updated_at: Some(row.raised_at.to_js_string()),
                waiting_since: Some(row.raised_at.0),
                category: Some(AttentionCategory::Review),
                ..DanglingItem::new(
                    row.ref_key,
                    DanglingKind::ReviewReady,
                    title.trim(),
                    prepared_reason(&row.state),
                )
            })
        })
        .collect())
}

/// Heads-down questions and approvals still waiting on an answer.
async fn question_items(
    db: &PgPool,
    questions: Vec<HeadsDownQuestion>,
) -> sqlx::Result<Vec<DanglingItem>> {
    let stream_ids: HashSet<Option<Uuid>> = questions.iter().map(|q| q.stream_id).collect();
    let categories: HashMap<Option<Uuid>, Option<AttentionCategory>> = try_join_all(
        stream_ids
            .into_iter()
            .map(|id| async move { stream_category(db, id).await.map(|category| (id, category)) }),
    )
    .await?
    .into_iter()
    .collect();
    Ok(questions
        .into_iter()
        .map(|q| {
            let one_line: String = q
                .question
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(200)
                .collect();
            let reason = if q.kind == QuestionKind::Approval {
                "heads-down mode is waiting on your approval"
            } else {
                "heads-down mode asked you this and is waiting on your answer"
            };
            DanglingItem {
                nav_target: Some(AttentionNavTarget::HeadsDown),
                updated_at: Some(q.created_at.to_js_string()),
                waiting_since: Some(q.created_at.0),
                category: Some(
                    categories
                        .get(&q.stream_id)
                        .copied()
                        .flatten()
                        .unwrap_or(AttentionCategory::General),
                ),
                ..DanglingItem::new(
                    format!("question:{}", q.id),
                    DanglingKind::Question,
                    one_line,
                    reason,
                )
            }
        })
        .collect())
}

#[derive(Debug, Clone, Default)]
pub struct FindDanglingOptions {
    /// How far back to look for review involvement. Defaults to the PR config.
    pub lookback_days: Option<i64>,
    /// Include items the user has dismissed. Off by default.
    pub include_dismissed: bool,
}

/// The provider's part: reviews requested, reviews started and left, and the
/// user's own open PRs.
async fn provider_items(
    db: &PgPool,
    gh: &GithubClient,
    review_query: &str,
    lookback_days: i64,
    review_workspaces: &[ReviewWorkspaceSummary],
) -> Result<Vec<DanglingItem>, String> {
    let now = Utc::now();
    let since = now - Duration::days(lookback_days);
    // Only the reviewing list needs the viewer's login, so the two searches
    // don't wait on that round trip.
    let (mine, requested, reviewing, touches) = tokio::join!(
        gh.search("is:pr is:open author:@me"),
        gh.search(review_query),
        async {
            let viewer = gh.viewer().await.map_err(|e| e.to_string())?;
            let list = get_reviewing_list(db, gh, &viewer.login, lookback_days, now)
                .await
                .map_err(|e| format!("{e:?}"))?;
            Ok::<_, String>((viewer.login, list))
        },
        review_touches(db, since, review_workspaces),
    );
    let mine = mine.map_err(|e| e.to_string())?;
    let requested = requested.map_err(|e| e.to_string())?;
    let (login, reviewing) = reviewing?;
    let touches = touches.map_err(|e| e.to_string())?;

    // A PR opened only in a review workspace is a review started too, but only
    // the `pr.viewed` log feeds the reviewing list, so those are looked up.
    let listed: HashSet<String> = reviewing
        .in_progress
        .iter()
        .chain(&reviewing.complete)
        .map(|i| pr_ref(&i.summary).key())
        .collect();
    // Most recently opened first, so the cap drops the same ones every run.
    let mut by_recency: Vec<_> = touches.iter().collect();
    by_recency.sort_by_key(|(key, touch)| (Reverse(touch.at), key.as_str()));
    let unlisted: Vec<PrNumberRef> = by_recency
        .into_iter()
        .filter(|(key, touch)| touch.workspace.is_some() && !listed.contains(*key))
        .filter_map(|(key, _)| match PrRef::parse_key(key)? {
            PrRef::Github {
                owner,
                repo,
                number,
            } => Some(PrNumberRef {
                owner,
                repo,
                number,
            }),
            PrRef::Azure { .. } => None,
        })
        .take(MAX_WORKSPACE_LOOKUPS)
        .collect();
    let mut in_progress = reviewing.in_progress;
    in_progress.extend(
        gh.lookup_involvement(&unlisted, &login)
            .await
            .map_err(|e| e.to_string())?,
    );

    // Strongest claim first, because the dedupe keeps the first entry for a
    // key: a PR someone is waiting on the user to review matters more than the
    // same PR also being one of theirs.
    let mut items: Vec<DanglingItem> = requested
        .iter()
        .map(|pr| {
            let reason = format!("review requested from you, opened by {}", pr.author);
            pr_item(pr, DanglingKind::ReviewRequested, reason)
        })
        .collect();
    // The reviewing list is partly fed by the local `pr.viewed` log, which
    // keeps the user's own PRs, and opening your own PR is not a review you owe
    // anyone.
    items.extend(
        in_progress
            .iter()
            .filter(|item| !is_review_complete(item) && item.summary.author != login)
            .map(|item| in_progress_item(item, touches.get(&pr_ref(&item.summary).key()))),
    );
    items.extend(mine.iter().map(|pr| {
        let reason = if pr.draft {
            "your own PR, still a draft"
        } else {
            "your own PR, open and waiting on review or merge"
        };
        pr_item(pr, DanglingKind::MyPr, reason.into())
    }));
    Ok(items)
}

fn workspace_item(workspace: WorkspaceSummary) -> DanglingItem {
    let reason = match workspace.prs.first() {
        Some(pr) => format!(
            "workspace still open; {} PR #{} is {}{}",
            pr.repo_name,
            pr.pr_number,
            pr.pr_state.as_deref().unwrap_or("open"),
            if pr.check_rollup == CheckRollup::Failure {
                " with failing checks"
            } else {
                ""
            }
        ),
        None => "workspace still open with no PR yet".into(),
    };
    DanglingItem {
        nav_target: Some(AttentionNavTarget::Workspace {
            workspace_id: workspace.id.to_string(),
        }),
        updated_at: Some(workspace.updated_at.to_js_string()),
        ..DanglingItem::new(
            format!("workspace:{}", workspace.id),
            DanglingKind::Workspace,
            workspace.name,
            reason,
        )
    }
}

/// The wire name of a unit enum value, as the stored column spells it.
fn label(value: impl serde::Serialize) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(name)) => name,
        _ => String::new(),
    }
}

/// Everything in flight that nobody is currently looking at: the user's own
/// open PRs, reviews requested of them, reviews they started and never
/// finished, reviews prepared for them that they haven't opened, heads-down
/// questions waiting on an answer, active workspaces, overdue tasks, and the
/// assistant's own open todos.
///
/// A missing GitHub token degrades to the local sources rather than failing.
pub async fn find_dangling_work(
    state: &AppState,
    options: &FindDanglingOptions,
) -> Result<DanglingWork, String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let today = Utc::now().date_naive();
    let mut unavailable = Vec::new();

    let review_workspaces = async {
        list_review_workspaces(db, false)
            .await
            .map_err(|e| e.to_string())
    };
    let provider = async {
        let review_workspaces = review_workspaces.await?;
        let items = match github_client(state).await {
            Ok(Some(gh)) => {
                let config = get_github_pr_config(&state.settings)
                    .await
                    .map_err(|e| e.to_string())?;
                let lookback = options
                    .lookback_days
                    .unwrap_or(config.reviewing_lookback_days);
                provider_items(db, &gh, &config.review_query, lookback, &review_workspaces).await
            }
            Ok(None) => Err("no token configured".into()),
            Err(e) => Err(e),
        };
        Ok::<_, String>((review_workspaces, items))
    };
    // The local reads are independent of GitHub, so they run alongside it.
    let local = async {
        let open_tasks = TaskFilter {
            status: Some(TaskStatus::Open),
            ..TaskFilter::default()
        };
        let todo_options = ListTodos::default();
        let question_options = ListQuestionsOptions::default();
        tokio::try_join!(
            async {
                list_workspaces(state, false)
                    .await
                    .map_err(|e| e.to_string())
            },
            async { list_tasks(db, &open_tasks).await.map_err(|e| e.to_string()) },
            async {
                list_todos(db, &todo_options)
                    .await
                    .map_err(|e| e.to_string())
            },
            async {
                if options.include_dismissed {
                    return Ok(HashSet::new());
                }
                dismissed_keys(db).await.map_err(|e| e.to_string())
            },
            async {
                list_questions(db, &question_options)
                    .await
                    .map_err(|e| e.to_string())
            },
        )
    };
    let (provider, local) = tokio::join!(provider, local);
    let (review_workspaces, provider) = provider?;
    let (workspaces, tasks, todos, dismissed, questions) = local?;

    // Prepared reviews go ahead of the provider's entries for the same PR:
    // they are the more useful place to send the user.
    let mut items = prepared_reviews(db, &review_workspaces)
        .await
        .map_err(|e| e.to_string())?;
    match provider {
        Ok(found) => items.extend(found),
        Err(e) => unavailable.push(format!("github ({e})")),
    }
    items.extend(
        question_items(db, questions)
            .await
            .map_err(|e| e.to_string())?,
    );
    items.extend(
        workspaces
            .into_iter()
            .filter(|w| w.status == WorkspaceStatus::Active)
            .map(workspace_item),
    );
    // Only tasks that have slipped: today's list is the plan, not dangling
    // work, and a task with no date can't be judged.
    items.extend(tasks.into_iter().filter_map(|task| {
        let due = task.target_date.filter(|date| *date < today)?;
        Some(DanglingItem {
            nav_target: Some(AttentionNavTarget::Task {
                task_id: task.id.to_string(),
            }),
            updated_at: Some(task.created_at.to_js_string()),
            ..DanglingItem::new(
                format!("task:{}", task.id),
                DanglingKind::Task,
                task.title,
                format!(
                    "{} task that was due {due} and is still open",
                    task.scope.as_str()
                ),
            )
        })
    }));
    items.extend(todos.into_iter().map(|todo| {
        let reason = if todo.status == TodoStatus::Blocked {
            "your own todo, blocked".to_string()
        } else {
            format!(
                "your own todo ({}, {})",
                label(todo.status),
                label(todo.priority)
            )
        };
        DanglingItem {
            updated_at: Some(todo.updated_at.to_js_string()),
            ..DanglingItem::new(
                format!("todo:{}", todo.id),
                DanglingKind::Todo,
                todo.title,
                reason,
            )
        }
    }));

    let mut items = dedupe(items);
    items.retain(|item| !dismissed.contains(&item.key));
    Ok(DanglingWork { items, unavailable })
}

/// The first entry for a key wins, but the user's latest touch from any of
/// them is when it started waiting: a requested review the user opened and
/// left can stall like any other.
fn dedupe(items: Vec<DanglingItem>) -> Vec<DanglingItem> {
    let mut kept: Vec<DanglingItem> = Vec::with_capacity(items.len());
    let mut at: HashMap<String, usize> = HashMap::new();
    for item in items {
        match at.get(&item.key) {
            None => {
                at.insert(item.key.clone(), kept.len());
                kept.push(item);
            }
            Some(&i) => {
                let first = &mut kept[i];
                if item.waiting_since > first.waiting_since {
                    first.waiting_since = item.waiting_since;
                    first.category = first.category.or(item.category);
                }
            }
        }
    }
    kept
}

/// Review events in a week below which the planner starts promoting reviews.
const MIN_WEEKLY_REVIEW_EVENTS: i64 = 3;

#[derive(Debug, Clone, Copy)]
pub struct ReviewCadence {
    /// Review-flavoured events in the last week.
    pub last_week: i64,
    /// True when the week is thin enough that a review should be suggested.
    pub low_activity: bool,
}

/// How much reviewing the user has done lately, which shapes the suggestions.
pub async fn review_cadence(db: &PgPool, now: DateTime<Utc>) -> sqlx::Result<ReviewCadence> {
    let counts = count_events_by_type(
        db,
        &ListEvents {
            types: REVIEW_EVENT_TYPES.to_vec(),
            since: Some(Timestamp(now - Duration::days(7))),
            ..ListEvents::default()
        },
    )
    .await?;
    let last_week = counts.iter().map(|c| c.count).sum();
    Ok(ReviewCadence {
        last_week,
        low_activity: last_week < MIN_WEEKLY_REVIEW_EVENTS,
    })
}

#[derive(Debug, Clone)]
pub struct Suggestion {
    pub item: DanglingItem,
    /// Why this is being suggested now, on top of why it is outstanding.
    pub rationale: &'static str,
    pub score: f64,
}

#[derive(Debug, Clone)]
pub struct NextWork {
    pub suggestions: Vec<Suggestion>,
    pub cadence: ReviewCadence,
    pub unavailable: Vec<String>,
}

fn rank(item: DanglingItem, low_activity: bool, now: DateTime<Utc>) -> Suggestion {
    let stale_days = item
        .updated_at
        .as_deref()
        .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
        .map_or(0.0, |at| {
            (now - at.with_timezone(&Utc)).num_milliseconds() as f64 / 86_400_000.0
        });
    let is_review = matches!(
        item.kind,
        DanglingKind::ReviewRequested | DanglingKind::ReviewInProgress | DanglingKind::ReviewReady
    );
    let boost = if low_activity && is_review { 3.0 } else { 0.0 };
    // Staleness is capped so a month-old draft can't outrank a review someone
    // is actively waiting on.
    let score = item.kind.weight() + boost + stale_days.min(14.0) / 7.0;
    let rationale = if boost > 0.0 {
        "raised because you have done little reviewing this week"
    } else if matches!(
        item.kind,
        DanglingKind::ReviewInProgress | DanglingKind::Workspace
    ) {
        "already started — finishing it costs less than starting something new"
    } else {
        "outstanding and waiting on you"
    };
    Suggestion {
        item,
        rationale,
        score: (score * 100.0).round() / 100.0,
    }
}

/// Ranks the dangling work into a short list to offer. The order is by kind
/// weight then staleness, so the suggestions don't shuffle between turns, and
/// a low-review week promotes a review without the prompt having to ask.
pub async fn suggest_next_work(state: &AppState, limit: Option<usize>) -> Result<NextWork, String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let now = Utc::now();
    let options = FindDanglingOptions::default();
    let (work, cadence) =
        tokio::join!(find_dangling_work(state, &options), review_cadence(db, now));
    let work = work?;
    let cadence = cadence.map_err(|e| e.to_string())?;
    let mut suggestions: Vec<Suggestion> = work
        .items
        .into_iter()
        .map(|item| rank(item, cadence.low_activity, now))
        .collect();
    suggestions.sort_by(|a, b| {
        b.score.total_cmp(&a.score).then_with(|| {
            a.item
                .title
                .to_lowercase()
                .cmp(&b.item.title.to_lowercase())
        })
    });
    suggestions.truncate(limit.unwrap_or(3));
    Ok(NextWork {
        suggestions,
        cadence,
        unavailable: work.unavailable,
    })
}
