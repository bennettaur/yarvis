//! What the user has in flight, and what to point them at next. The attention
//! bell's In progress list, the Tasks page, the assistant's tools and the
//! stalled-work reminders all read [`in_flight`]. It owns no table: it reads the
//! PR and ticket providers, the workspace and task services, the agent's own
//! todos and the event log, then ranks. Every item carries a `key`, the same
//! one a dismissal is recorded against, so "not that one" sticks.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Duration, Local, NaiveDate, Utc};
use futures_util::future::try_join_all;
use sqlx::PgPool;
use sqlx::types::Json;
use uuid::Uuid;
use yarvis_db::Timestamp;
use yarvis_forge::github::{GithubClient, PrNumberRef};
use yarvis_forge::types::pr::{PrInvolvement, PrRef, PrSummary};

use super::dismissals::dismissed_keys;
use super::grouping::{group, stored_links};
use super::sources::{
    azure_prs, boards_issues, guided_reviews, jira_issues, labeled_issues, read_failed,
    starred_issues, starred_prs, started_issues,
};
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
use crate::features::tasks::{Task, TaskFilter, TaskStage, TaskStatus, list_tasks, local_day};
use crate::features::todos::{ListTodos, Todo, TodoStatus, list_todos};
use crate::features::wip::config::get_wip_config;
use crate::features::workspaces::service::{
    CheckRollup, WorkspaceStatus, WorkspaceSummary, list_workspaces,
};

/// Where an item came from. Declared strongest claim first, which decides
/// which entry stands for a PR found twice and which item leads a group: a
/// review someone waits on beats the user's own PR, and a prepared one is the
/// better place to send them. Suggestions rank by `weight` instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DanglingKind {
    ReviewReady,
    ReviewRequested,
    ReviewInProgress,
    StarredPr,
    MyPr,
    GuidedReview,
    Question,
    Issue,
    StarredIssue,
    Task,
    Workspace,
    Todo,
}

impl DanglingKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MyPr => "my-pr",
            Self::StarredPr => "starred-pr",
            Self::GuidedReview => "guided-review",
            Self::Issue => "issue",
            Self::StarredIssue => "starred-issue",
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
            Self::Workspace | Self::Issue => 3.0,
            Self::MyPr => 2.0,
            Self::GuidedReview | Self::StarredPr | Self::StarredIssue | Self::Todo | Self::Task => {
                1.0
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct DanglingItem {
    /// Stable identity, used for dismissals and for de-duplication.
    pub key: String,
    pub kind: DanglingKind,
    pub title: String,
    /// The title alone, when `title` leads with where the item lives.
    pub name: Option<String>,
    /// Where it lives or how far along it is, for a list row.
    pub subtitle: Option<String>,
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
    /// The same piece of work's other parts, such as a PR's ticket and
    /// workspace, by the links stored for them.
    pub related: Vec<DanglingItem>,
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
            name: None,
            subtitle: None,
            reason: reason.into(),
            url: None,
            nav_target: None,
            updated_at: None,
            waiting_since: None,
            category: None,
            related: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct DanglingWork {
    pub items: Vec<DanglingItem>,
    /// Sources that couldn't be read, so the list can say it isn't complete.
    /// Of those that aren't set up, only GitHub is here: without it the list
    /// misses most reviews.
    pub unavailable: Vec<String>,
}

impl DanglingWork {
    /// Adds what `source` returned. A source is named at most once, however
    /// many of its reads failed.
    fn add(&mut self, source: &str, read: Result<Vec<DanglingItem>, String>) {
        match read {
            Ok(items) => self.items.extend(items),
            Err(e) => {
                if e != NO_GITHUB_TOKEN {
                    tracing::warn!("[in-flight] {source}: {e}");
                }
                if !self
                    .unavailable
                    .iter()
                    .any(|u| u.starts_with(&format!("{source} (")))
                {
                    self.unavailable.push(format!("{source} ({e})"));
                }
            }
        }
    }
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
        name: Some(pr.title.clone()),
        subtitle: Some(format!("{}/{} #{}", pr.owner, pr.repo, pr.number)),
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
    /// Ask the providers again, whatever they answered a moment ago.
    pub refresh: bool,
}

/// Why GitHub couldn't be read when nobody signed in to it.
pub const NO_GITHUB_TOKEN: &str = "no token configured";

/// The user's own open GitHub PRs.
async fn my_github_prs(gh: &GithubClient) -> Result<Vec<DanglingItem>, String> {
    let mine = gh.search("is:pr is:open author:@me").await;
    Ok(mine
        .map_err(|e| e.to_string())?
        .iter()
        .map(|pr| pr_item(pr, DanglingKind::MyPr, my_pr_reason(pr.draft).into()))
        .collect())
}

pub(super) fn my_pr_reason(draft: bool) -> &'static str {
    if draft {
        "your own PR, still a draft"
    } else {
        "your own PR, open and waiting on review or merge"
    }
}

/// GitHub reviews requested of the user, and reviews they started and left.
async fn github_reviews(
    db: &PgPool,
    gh: &GithubClient,
    review_query: &str,
    lookback_days: i64,
    review_workspaces: &[ReviewWorkspaceSummary],
) -> Result<Vec<DanglingItem>, String> {
    let now = Utc::now();
    let since = now - Duration::days(lookback_days);
    // Only the reviewing list needs the viewer's login, so the search
    // doesn't wait on that round trip.
    let (requested, reviewing, touches) = tokio::join!(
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
        subtitle: (!workspace.repo_names.is_empty()).then(|| workspace.repo_names.join(", ")),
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

fn todo_item(todo: Todo) -> DanglingItem {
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
}

/// An open task that has slipped, is marked in progress or, with
/// `due_today`, is due today. A later or undated one is a plan.
fn task_item(task: Task, today: NaiveDate, due_today: bool) -> Option<DanglingItem> {
    let scope = task.scope.as_str();
    let reason = match task.target_date {
        Some(due) if due < today => format!("{scope} task that was due {due} and is still open"),
        _ if task.stage == Some(TaskStage::InProgress) => "task marked in progress".into(),
        Some(due) if due == today && due_today => format!("{scope} task due today"),
        _ => return None,
    };
    Some(DanglingItem {
        nav_target: Some(AttentionNavTarget::Task {
            task_id: task.id.to_string(),
        }),
        subtitle: Some(scope.into()),
        updated_at: Some(task.created_at.to_js_string()),
        ..DanglingItem::new(
            format!("task:{}", task.id),
            DanglingKind::Task,
            task.title,
            reason,
        )
    })
}

/// Which work to look for. One left off is never fetched.
#[derive(Debug, Clone, Default)]
pub struct InFlightSources {
    /// Reviews requested on GitHub, started and left, or prepared and not
    /// opened.
    pub reviews: bool,
    pub azure_reviews: bool,
    pub guided_reviews: bool,
    pub my_prs: bool,
    pub starred_prs: bool,
    /// Issues started from Yarvis, and tickets assigned and in progress.
    pub issues: bool,
    pub starred_issues: bool,
    /// Open GitHub issues assigned to the user with any of these labels.
    pub issue_labels: Vec<String>,
    /// Tasks that have slipped or are marked in progress.
    pub tasks: bool,
    /// With `tasks`, the ones due today too.
    pub tasks_due_today: bool,
    pub workspaces: bool,
    pub questions: bool,
    pub todos: bool,
}

/// Everything in flight from `sources`, each piece of work once: entries for
/// the same PR or issue are merged, and a PR leads the ticket, task and
/// workspace linked to it. A source that fails is named in `unavailable`; only
/// the database failing is an error.
pub async fn in_flight(
    state: &AppState,
    sources: &InFlightSources,
    options: &FindDanglingOptions,
) -> Result<DanglingWork, String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let today = local_day(Utc::now(), &Local);
    let text = |e: sqlx::Error| e.to_string();

    let review_workspaces = if sources.reviews {
        list_review_workspaces(db, false).await.map_err(text)?
    } else {
        Vec::new()
    };
    let providers = async {
        tokio::join!(
            github_work(state, db, sources, options, &review_workspaces),
            azure_prs(
                state,
                sources.my_prs,
                sources.azure_reviews,
                options.refresh
            ),
            jira_issues(state, sources.issues, options.refresh),
            boards_issues(state, sources.issues, options.refresh),
        )
    };
    let local = local_work(state, db, sources, &review_workspaces, today);
    let ((github, azure, jira, boards), local) = tokio::join!(providers, local);
    let mut work = DanglingWork::default();
    for read in github {
        work.add("github", read);
    }
    for read in azure {
        work.add("azure devops", read);
    }
    work.add("jira", jira);
    work.add("azure boards", boards);
    if sources.guided_reviews {
        // One guide this build can't read shouldn't take the list with it.
        let guides = guided_reviews(db).await;
        work.add("guided reviews", guides.map_err(|e| read_failed(&e)));
    }
    // Last, so a ticket's current title from its tracker is the one that stays.
    work.items.extend(local?);

    if !options.include_dismissed {
        let dismissed = dismissed_keys(db).await.map_err(text)?;
        work.items.retain(|item| !dismissed.contains(&item.key));
    }
    let links = stored_links(db).await.map_err(text)?;
    work.items = group(dedupe(work.items), &links);
    Ok(work)
}

/// What GitHub is asked, one result per question.
async fn github_work(
    state: &AppState,
    db: &PgPool,
    sources: &InFlightSources,
    options: &FindDanglingOptions,
    review_workspaces: &[ReviewWorkspaceSummary],
) -> Vec<Result<Vec<DanglingItem>, String>> {
    if !sources.reviews && !sources.my_prs && sources.issue_labels.is_empty() {
        return Vec::new();
    }
    let gh = match github_client(state).await {
        Ok(Some(gh)) => gh,
        Ok(None) => return vec![Err(NO_GITHUB_TOKEN.into())],
        Err(e) => return vec![Err(read_failed(&e))],
    };
    let reviews = async {
        if !sources.reviews {
            return Ok(Vec::new());
        }
        let config = get_github_pr_config(&state.settings)
            .await
            .map_err(|e| read_failed(&e))?;
        let lookback = options
            .lookback_days
            .unwrap_or(config.reviewing_lookback_days);
        github_reviews(db, &gh, &config.review_query, lookback, review_workspaces).await
    };
    let mine = async {
        if sources.my_prs {
            my_github_prs(&gh).await
        } else {
            Ok(Vec::new())
        }
    };
    let (reviews, mine, mut results) = tokio::join!(
        reviews,
        mine,
        labeled_issues(state, db, &gh, &sources.issue_labels, options.refresh)
    );
    results.extend([reviews, mine]);
    results
}

/// The sources kept in Yarvis's own database.
async fn local_work(
    state: &AppState,
    db: &PgPool,
    sources: &InFlightSources,
    review_workspaces: &[ReviewWorkspaceSummary],
    today: NaiveDate,
) -> Result<Vec<DanglingItem>, String> {
    let text = |e: sqlx::Error| e.to_string();
    let mut items = Vec::new();
    if sources.reviews {
        items.extend(
            prepared_reviews(db, review_workspaces)
                .await
                .map_err(text)?,
        );
    }
    if sources.starred_prs {
        items.extend(starred_prs(db).await.map_err(text)?);
    }
    if sources.issues {
        items.extend(started_issues(db).await.map_err(text)?);
    }
    if sources.starred_issues {
        items.extend(starred_issues(db).await.map_err(text)?);
    }
    if sources.questions {
        let questions = list_questions(db, &ListQuestionsOptions::default())
            .await
            .map_err(|e| e.to_string())?;
        items.extend(question_items(db, questions).await.map_err(text)?);
    }
    if sources.workspaces {
        let workspaces = list_workspaces(state, false).await;
        items.extend(
            workspaces
                .map_err(|e| e.to_string())?
                .into_iter()
                .filter(|w| w.status == WorkspaceStatus::Active)
                .map(workspace_item),
        );
    }
    if sources.tasks {
        let open = TaskFilter {
            status: Some(TaskStatus::Open),
            ..TaskFilter::default()
        };
        let tasks = list_tasks(db, &open).await.map_err(text)?;
        items.extend(
            tasks
                .into_iter()
                .filter_map(|task| task_item(task, today, sources.tasks_due_today)),
        );
    }
    if sources.todos {
        let todos = list_todos(db, &ListTodos::default()).await;
        items.extend(todos.map_err(|e| e.to_string())?.into_iter().map(todo_item));
    }
    Ok(items)
}

/// Everything the user has left in flight, for the assistant. Today's tasks
/// are left out, since they are the plan rather than left over, and so are
/// stars and guided reviews, which can outlive the PR they are about.
pub async fn find_dangling_work(
    state: &AppState,
    options: &FindDanglingOptions,
) -> Result<DanglingWork, String> {
    let config = get_wip_config(&state.settings)
        .await
        .map_err(|e| e.to_string())?;
    let sources = InFlightSources {
        reviews: true,
        azure_reviews: true,
        my_prs: true,
        issues: true,
        issue_labels: config.issue_labels,
        tasks: true,
        workspaces: true,
        questions: true,
        todos: true,
        ..InFlightSources::default()
    };
    in_flight(state, &sources, options).await
}

/// The work that can stall (`stalled`), without asking the providers about
/// anything else.
pub async fn find_waiting_work(state: &AppState) -> Result<DanglingWork, String> {
    let sources = InFlightSources {
        reviews: true,
        questions: true,
        ..InFlightSources::default()
    };
    in_flight(state, &sources, &FindDanglingOptions::default()).await
}

/// The strongest entry for a key wins, but the user's latest touch from any of
/// them is when it started waiting: a requested review the user opened and
/// left can stall like any other.
fn dedupe(mut items: Vec<DanglingItem>) -> Vec<DanglingItem> {
    items.sort_by_key(|item| item.kind);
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
    // A group counts as its strongest part: a PR in a live workspace is
    // started work.
    let kinds = || std::iter::once(&item).chain(&item.related).map(|i| i.kind);
    let weight = kinds().map(DanglingKind::weight).fold(0.0, f64::max);
    let boost = if low_activity && is_review { 3.0 } else { 0.0 };
    // Staleness is capped so a month-old draft can't outrank a review someone
    // is actively waiting on.
    let score = weight + boost + stale_days.min(14.0) / 7.0;
    let rationale = if boost > 0.0 {
        "raised because you have done little reviewing this week"
    } else if kinds().any(|kind| {
        matches!(
            kind,
            DanglingKind::ReviewInProgress | DanglingKind::Workspace | DanglingKind::Issue
        )
    }) {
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

#[cfg(test)]
mod tests {
    use chrono::FixedOffset;

    use super::*;
    use crate::features::tasks::{TaskOwner, TaskReporter, TaskScope};

    fn task(due: Option<&str>, stage: Option<TaskStage>) -> Task {
        let now = Timestamp::now();
        Task {
            id: Uuid::new_v4(),
            title: "Task".into(),
            scope: TaskScope::Daily,
            status: TaskStatus::Open,
            target_date: due.map(|d| d.parse().unwrap()),
            notes: None,
            source_session_id: None,
            workspace_id: None,
            project_id: None,
            created_at: now,
            completed_at: None,
            owner: TaskOwner::User,
            reporter: TaskReporter::User,
            reporter_name: None,
            reporter_workspace_id: None,
            stage,
            priority: None,
            due_at: None,
            progress: Json(Vec::new()),
            updated_at: now,
        }
    }

    #[test]
    fn todays_task_is_due_today_until_local_midnight_behind_utc() {
        let toronto = FixedOffset::west_opt(5 * 3600).unwrap();
        let reason = |now: &str| {
            let today = local_day(now.parse().unwrap(), &toronto);
            task_item(task(Some("2026-12-01"), None), today, true).map(|i| i.reason)
        };
        // Already December 2nd in UTC, still the evening of the 1st here.
        assert_eq!(
            reason("2026-12-02T01:00:00Z").unwrap(),
            "daily task due today"
        );
        assert_eq!(
            reason("2026-12-02T04:59:59Z").unwrap(),
            "daily task due today"
        );
        assert_eq!(
            reason("2026-12-02T05:00:00Z").unwrap(),
            "daily task that was due 2026-12-01 and is still open"
        );
        assert_eq!(reason("2026-12-01T04:59:59Z"), None);
    }

    #[test]
    fn a_task_marked_in_progress_is_in_flight_whatever_its_date() {
        let today = "2026-12-01".parse().unwrap();
        let listed = |due, stage| task_item(task(due, stage), today, false).is_some();
        assert!(listed(None, Some(TaskStage::InProgress)));
        assert!(listed(Some("2026-12-24"), Some(TaskStage::InProgress)));
        assert!(!listed(None, None));
        assert!(!listed(Some("2026-12-01"), None));
    }

    fn item(key: &str, kind: DanglingKind) -> DanglingItem {
        DanglingItem::new(key, kind, key, "")
    }

    #[test]
    fn the_strongest_claim_stands_for_work_found_twice() {
        use DanglingKind::*;
        let kept = dedupe(vec![
            item("workspace", Workspace),
            item("ticket", StarredIssue),
            item("ticket", Issue),
            item("mine", MyPr),
            item("mine", StarredPr),
            item("theirs", ReviewRequested),
            item("theirs", ReviewReady),
        ]);
        let kinds: Vec<_> = kept.iter().map(|i| (i.key.as_str(), i.kind)).collect();
        assert_eq!(
            kinds,
            [
                ("theirs", ReviewReady),
                ("mine", StarredPr),
                ("ticket", Issue),
                ("workspace", Workspace),
            ]
        );
    }

    #[test]
    fn a_group_ranks_as_its_strongest_part() {
        let alone = rank(item("pr", DanglingKind::MyPr), false, Utc::now());
        let started = rank(
            DanglingItem {
                related: vec![item("w", DanglingKind::Workspace)],
                ..item("pr", DanglingKind::MyPr)
            },
            false,
            Utc::now(),
        );
        assert_eq!((alone.score, started.score), (2.0, 3.0));
        assert!(started.rationale.starts_with("already started"));
        assert!(!alone.rationale.starts_with("already started"));
    }
}
