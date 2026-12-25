//! Writing a ticket for work that started without one: a model drafts it from
//! what the workspace knows about the work, the user edits it, and only the
//! user's own request files it and links it.
//!
//! A ticket goes where the repo's "Tickets go to" setting says, never to a
//! tracker the client names, so these routes can't file anywhere the user
//! hasn't chosen.

use std::collections::{HashMap, VecDeque};
use std::path::Path as FsPath;
use std::sync::Mutex;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::DateTime;
use futures_util::future::join_all;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;
use yarvis_forge::azure_boards::NewWorkItem;
use yarvis_git::{ChangedFile, commit_messages, list_changed_files};

use super::activity::recap_workspace_session;
use super::brief::WORKSPACE_BRIEF_FILE;
use super::files::read_worktree_file;
use super::service::{
    LinkIssueInput, Repo, WorkspaceDetail, WorkspaceRepoDetail, get_workspace, is_github_clone_url,
    link_issue,
};
use super::tracker::RepoTracker;
use super::worktrees::{resolve_worktree, worktree_diff_base};
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::agents::run::{RunSpecialist, run_specialist};
use crate::features::azure_boards::routes::{boards, create_item};
use crate::features::factory::publish_scan::{HeldSecrets, scan};
use crate::features::issues::clients::{Failure, RouteResult, TrackerCredentials, created};
use crate::features::issues::routes::{MAX_BODY, len16, length_within, open_issue};
use crate::features::issues::service::sanitize_issue_text;
use crate::features::issues::types::{IssueProvider, IssueSummary};
use crate::features::jira::routes::{CreateBody, create_issue, jira};
use crate::features::lib::keyed_lock::{KeyedLock, KeyedLockGuard};
use crate::features::{json_body, parse_uuid};

/// The shortest of the three trackers' title limits (GitHub allows 256).
const MAX_TITLE: usize = 255;
/// What JIRA and Azure Boards take for a description.
const MAX_TRACKER_TEXT: usize = 32_000;

// Together these stay under `MAX_MATERIAL_CHARS`, past which the material is
// cut without saying so.
const MAX_BRIEF_CHARS: usize = 8_000;
const MAX_COMMIT_CHARS: usize = 7_000;
const MAX_FILE_LIST_CHARS: usize = 5_000;
const MAX_COMMITS: usize = 50;

/// Bounds [`TicketFilings`]. A retry comes within minutes of the first try.
const MAX_REMEMBERED_FILINGS: usize = 200;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/{id}/ticket-targets", get(targets_route))
        .route("/{id}/ticket-draft", post(draft_route))
        .route("/{id}/ticket", post(file_route))
}

/// Tickets filed by recent requests, so a retry finds the ticket the first try
/// filed instead of filing a second one.
#[derive(Default)]
pub struct TicketFilings {
    filed: Mutex<Filed>,
    in_progress: KeyedLock,
}

#[derive(Default)]
struct Filed {
    tickets: HashMap<Uuid, RememberedTicket>,
    order: VecDeque<Uuid>,
}

#[derive(Clone)]
struct RememberedTicket {
    issue: IssueSummary,
    /// What was filed, to tell a plain retry from one the user edited since.
    content: TicketContent,
}

#[derive(Clone, PartialEq, Eq)]
struct TicketContent {
    workspace_repo_id: String,
    issue_type: Option<String>,
    title: String,
    body: String,
}

impl TicketFilings {
    /// Held while a request files, so a retry waits to see how it ended.
    async fn lock(&self, request: Uuid) -> KeyedLockGuard {
        self.in_progress.lock(&request.to_string()).await
    }

    fn get(&self, request: Uuid) -> Option<RememberedTicket> {
        let filed = self.filed.lock().unwrap_or_else(|e| e.into_inner());
        filed.tickets.get(&request).cloned()
    }

    fn remember(&self, request: Uuid, ticket: RememberedTicket) {
        let mut filed = self.filed.lock().unwrap_or_else(|e| e.into_inner());
        filed.tickets.insert(request, ticket);
        filed.order.push_back(request);
        if filed.order.len() > MAX_REMEMBERED_FILINGS
            && let Some(oldest) = filed.order.pop_front()
        {
            filed.tickets.remove(&oldest);
        }
    }
}

/// Where a repo's tickets are filed.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Destination {
    Github {
        owner: String,
        repo: String,
    },
    Jira {
        project_key: String,
    },
    Boards {
        project: String,
        area_path: Option<String>,
    },
}

impl Destination {
    /// The repo's "Tickets go to" setting. With none set, a repo on github.com
    /// uses its own issues, and any other repo has nowhere to file.
    fn of(repo: &Repo) -> Result<Self, String> {
        let github = || Self::Github {
            owner: repo.owner.clone(),
            repo: repo.repo.clone(),
        };
        match &repo.tracker {
            Some(RepoTracker::Jira { project_key }) => Ok(Self::Jira {
                project_key: project_key.clone(),
            }),
            Some(RepoTracker::AzureBoards { project, area_path }) => Ok(Self::Boards {
                project: project.clone(),
                area_path: area_path.clone(),
            }),
            Some(RepoTracker::Github) | None if is_github_clone_url(&repo.clone_url) => {
                Ok(github())
            }
            // A repo hosted elsewhere shares its owner and name with some
            // unrelated GitHub repo, which must not get this ticket.
            Some(RepoTracker::Github) => Err(format!(
                "{} isn't on github.com, so it has no GitHub issues to file in. Choose another \
                 tracker for it under Settings → Repositories.",
                repo.name
            )),
            None => Err(format!(
                "Choose where {}'s tickets go under Settings → Repositories.",
                repo.name
            )),
        }
    }

    fn provider(&self) -> &'static str {
        match self {
            Self::Github { .. } => "github",
            Self::Jira { .. } => "jira",
            Self::Boards { .. } => "azure",
        }
    }

    /// The tracker's own name for the place, as the user knows it.
    fn label(&self) -> String {
        match self {
            Self::Github { owner, repo } => format!("{owner}/{repo}"),
            Self::Jira { project_key } => project_key.clone(),
            Self::Boards {
                project,
                area_path: None,
            } => project.clone(),
            Self::Boards {
                project,
                area_path: Some(area),
            } => format!("{project} ({area})"),
        }
    }
}

/// Where one of the workspace's repos would file a ticket.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct TicketTarget {
    workspace_repo_id: Uuid,
    repo_name: String,
    /// `None` when the repo has nowhere to file; `problem` says why.
    provider: Option<&'static str>,
    destination: Option<String>,
    /// Whether a GitHub repo is private, or `None` when GitHub didn't say or
    /// the ticket goes to another tracker.
    private: Option<bool>,
    /// The ticket types to pick from. Empty on GitHub, which has none, and
    /// when the tracker couldn't list them.
    types: Vec<String>,
    default_type: Option<String>,
    /// Why nothing can be filed here.
    problem: Option<String>,
    /// The draft leaves out the brief and the session: see [`covers_other_repos`].
    branch_only: bool,
}

async fn load_workspace(state: &AppState, raw_id: &str) -> ApiResult<WorkspaceDetail> {
    let not_found = || ApiError::new(StatusCode::NOT_FOUND, "workspace not found");
    let id = parse_uuid(raw_id).ok_or_else(not_found)?;
    get_workspace(state.db.pool()?, id)
        .await?
        .ok_or_else(not_found)
}

fn find_repo<'a>(detail: &'a WorkspaceDetail, raw_id: &str) -> ApiResult<&'a WorkspaceRepoDetail> {
    parse_uuid(raw_id)
        .and_then(|id| detail.repos.iter().find(|r| r.row.id == id))
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "workspace repo not found"))
}

async fn targets_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Vec<TicketTarget>>> {
    let detail = load_workspace(&state, &id).await?;
    let creds = TrackerCredentials::read(&state).await?;
    let branch_only = covers_other_repos(&state, &detail).await?;
    let mut targets = join_all(detail.repos.iter().map(|r| target_for(&state, &creds, r))).await;
    for target in &mut targets {
        target.branch_only = branch_only;
    }
    Ok(Json(targets))
}

async fn target_for(
    state: &AppState,
    creds: &TrackerCredentials,
    repo: &WorkspaceRepoDetail,
) -> TicketTarget {
    let mut target = TicketTarget {
        workspace_repo_id: repo.row.id,
        repo_name: repo.repo.name.clone(),
        provider: None,
        destination: None,
        private: None,
        types: Vec::new(),
        default_type: None,
        problem: None,
        branch_only: false,
    };
    let destination = match Destination::of(&repo.repo) {
        Ok(destination) => destination,
        Err(problem) => {
            target.problem = Some(problem);
            return target;
        }
    };
    target.provider = Some(destination.provider());
    target.destination = Some(destination.label());
    let not_set_up =
        |tracker: &str| Some(format!("Set up {tracker} under Settings → Credentials."));
    match &destination {
        Destination::Github { owner, repo } => match creds.github(state) {
            Some(github) => match github.repo_is_private(owner, repo).await {
                Ok(private) => target.private = private,
                Err(e) => {
                    tracing::warn!("[tickets] couldn't read whether {owner}/{repo} is private: {e}")
                }
            },
            None => target.problem = not_set_up("GitHub"),
        },
        Destination::Jira { project_key } => match creds.jira(state) {
            Ok(client) => match client.project_issue_types(project_key).await {
                // A subtask needs a parent issue, which a draft doesn't have.
                Ok(types) => {
                    target.types = types
                        .into_iter()
                        .filter(|t| !t.subtask)
                        .map(|t| t.name)
                        .collect();
                }
                Err(e) => tracing::warn!("[tickets] couldn't list JIRA issue types: {e}"),
            },
            Err(_) => target.problem = not_set_up("JIRA"),
        },
        Destination::Boards { project, .. } => match creds.boards(state) {
            Ok(client) => match client.work_item_types(project).await {
                Ok(types) => target.types = types,
                Err(e) => tracing::warn!("[tickets] couldn't list work item types: {e}"),
            },
            Err(_) => target.problem = not_set_up("Azure DevOps"),
        },
    }
    if !matches!(destination, Destination::Github { .. }) {
        let task = target.types.iter().find(|t| t.eq_ignore_ascii_case("task"));
        target.default_type = Some(
            task.or(target.types.first())
                .cloned()
                .unwrap_or_else(|| "Task".into()),
        );
    }
    target
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DraftBody {
    workspace_repo_id: String,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
struct TicketDraft {
    title: String,
    body: String,
}

/// Drafts a ticket for one repo's work. Files nothing.
async fn draft_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<Json<TicketDraft>> {
    let input: DraftBody = json_body(&body)?;
    let detail = load_workspace(&state, &id).await?;
    let repo = find_repo(&detail, &input.workspace_repo_id)?;
    let held = HeldSecrets::read_shared(&state)
        .await
        .map_err(ApiError::internal)?;
    let branch_only = covers_other_repos(&state, &detail).await?;
    let material = draft_material(&state, &detail, repo, branch_only, &held)
        .await
        .ok_or_else(|| {
            ApiError::bad_request(if branch_only {
                "there's nothing to draft from yet: no commits or changed files in this repo"
            } else {
                "there's nothing to draft from yet: no brief, commits, changed files or session"
            })
        })?;
    let run = run_specialist(
        &state,
        RunSpecialist {
            material: Some(material),
            ..RunSpecialist::new("ticket-drafter", "Write a ticket for this work.")
        },
    )
    .await
    .map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, e))?;
    // The user judges the draft by what they can see, so nothing hidden stays
    // in it, and a secret the model pieced together is masked too.
    parse_draft(&held.mask(&sanitize_issue_text(&run.text)))
        .map(Json)
        .ok_or_else(|| ApiError::new(StatusCode::BAD_GATEWAY, "the model returned no draft"))
}

/// Whether the workspace's name, brief and session can describe work in repos
/// other than the one a ticket is for. True with several repos, and for a
/// factory run that builds a plan for several: each repo gets a workspace of
/// its own, but they share the plan's title and requirements.
async fn covers_other_repos(state: &AppState, detail: &WorkspaceDetail) -> ApiResult<bool> {
    if detail.repos.len() > 1 {
        return Ok(true);
    }
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM factory_runs f
             WHERE (f.shaping_run_id IS NOT NULL
                    OR (SELECT count(*) FROM factory_tickets t WHERE t.run_id = f.id) > 1)
               AND (f.planning_workspace_id = $1
                    OR EXISTS (SELECT 1 FROM factory_tickets t
                               WHERE t.run_id = f.id AND t.workspace_id = $1)))",
    )
    .bind(detail.workspace.id)
    .fetch_one(state.db.pool()?)
    .await?)
}

/// What the workspace knows about the work, with secrets masked. A source that
/// can't be read is left out; `None` when there are none.
///
/// With `branch_only` the workspace's name, brief and recap never reach the
/// model, since a ticket in a public repo could then mention a private one's
/// work.
async fn draft_material(
    state: &AppState,
    detail: &WorkspaceDetail,
    repo: &WorkspaceRepoDetail,
    branch_only: bool,
    held: &HeldSecrets,
) -> Option<String> {
    let (brief, (commits, files), recap) = tokio::join!(
        async {
            if branch_only {
                return None;
            }
            read_brief(detail).await
        },
        read_branch(state, repo.row.id),
        async {
            if branch_only {
                return None;
            }
            read_recap(state, detail).await
        },
    );
    // Masked before it is cut: half a token no longer looks like one.
    let part = |heading: &str, text: Option<String>, max: usize| {
        let text = held.mask(text?.trim());
        (!text.is_empty()).then(|| format!("## {heading}\n\n{}", cut(&text, max)))
    };
    let parts: Vec<String> = [
        part("Brief", brief, MAX_BRIEF_CHARS),
        part("Commit messages, newest first", commits, MAX_COMMIT_CHARS),
        part("Files changed", files, MAX_FILE_LIST_CHARS),
        part("Recap of the agent session", recap, usize::MAX),
    ]
    .into_iter()
    .flatten()
    .collect();
    if parts.is_empty() {
        return None;
    }
    let mut heading = format!("Repo: {}", repo.repo.name);
    if !branch_only {
        heading = format!("Workspace: {}\n{heading}", detail.workspace.name);
    }
    let heading = held.mask(&heading);
    Some(format!("{heading}\n\n{}", parts.join("\n\n")))
}

fn cut(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((at, _)) => format!("{}\n…(truncated)", &text[..at]),
        None => text.to_string(),
    }
}

/// The brief still waiting for its session, or the file it was written to.
async fn read_brief(detail: &WorkspaceDetail) -> Option<String> {
    if let Some(brief) = &detail.workspace.pending_brief {
        return Some(brief.clone());
    }
    let root = detail.workspace.root_path.clone();
    // The session can write this folder. `read_worktree_file` refuses a brief
    // swapped for a link to a file elsewhere.
    tokio::task::spawn_blocking(move || {
        read_worktree_file(FsPath::new(&root), WORKSPACE_BRIEF_FILE)
    })
    .await
    .ok()?
    .ok()?
    .content
}

/// The branch's commit messages and changed files.
async fn read_branch(
    state: &AppState,
    workspace_repo_id: Uuid,
) -> (Option<String>, Option<String>) {
    let git = state.workspaces.git();
    let read = async {
        let db = state.db.pool().map_err(|e| e.to_string())?;
        let worktree = resolve_worktree(db, workspace_repo_id, None, git)
            .await
            .map_err(|e| e.to_string())?;
        let base = worktree_diff_base(git, &worktree)
            .await
            .map_err(|e| e.to_string())?;
        let (commits, files) = tokio::join!(
            commit_messages(git, &worktree.path, &base, MAX_COMMITS),
            list_changed_files(git, &worktree.path, &base),
        );
        Ok::<_, String>((
            commits.map_err(|e| e.to_string()),
            files.map_err(|e| e.to_string()),
        ))
    };
    let warn = |e: String| tracing::warn!("[tickets] drafting without the branch's work: {e}");
    match read.await {
        Ok((commits, files)) => (
            commits.map_err(warn).ok(),
            files.map_err(warn).ok().map(|f| file_list(&f)),
        ),
        Err(e) => {
            warn(e);
            (None, None)
        }
    }
}

fn file_list(files: &[ChangedFile]) -> String {
    files
        .iter()
        .map(|f| {
            format!(
                "{} {} (+{} -{})",
                f.status, f.path, f.additions, f.deletions
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Archiving a workspace frees its folder's name but leaves its session behind,
/// so a session that ended before this workspace existed isn't its own. That one
/// may have covered other repos.
async fn read_recap(state: &AppState, detail: &WorkspaceDetail) -> Option<String> {
    let workspace = &detail.workspace;
    match recap_workspace_session(state, &workspace.root_path, None).await {
        Ok(session) => {
            let session = session?;
            let ended = DateTime::parse_from_rfc3339(session.last_activity_at.as_deref()?).ok()?;
            (ended >= workspace.created_at.0)
                .then_some(session.recap)
                .flatten()
        }
        Err(e) => {
            tracing::warn!("[tickets] drafting without a session recap: {e}");
            None
        }
    }
}

/// The first line as the title and the rest as the description. Models add a
/// heading mark or a label to the title despite being told not to.
fn parse_draft(text: &str) -> Option<TicketDraft> {
    let (first, rest) = text
        .trim()
        .split_once('\n')
        .unwrap_or_else(|| (text.trim(), ""));
    let title = first.trim_start_matches('#').trim().trim_matches('*');
    let title = title
        .strip_prefix("Title:")
        .unwrap_or(title)
        .trim_matches(|c: char| c == '*' || c.is_whitespace());
    (!title.is_empty()).then(|| TicketDraft {
        title: title.chars().take(MAX_TITLE).collect(),
        body: rest.trim().to_string(),
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileBody {
    /// Made by the client once per ticket and sent again on a retry.
    request_id: String,
    workspace_repo_id: String,
    /// The tracker and place the user was shown. A setting changed since then
    /// is refused rather than filing somewhere they didn't see.
    provider: String,
    destination: String,
    /// A JIRA issue type or Azure Boards work item type.
    issue_type: Option<String>,
    title: String,
    #[serde(default)]
    body: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FiledTicket {
    issue: IssueSummary,
    /// Set when the ticket was filed but couldn't be linked to the workspace.
    link_error: Option<String>,
    /// Set when an earlier try had already filed the ticket, so what the user
    /// changed since then isn't in it.
    changes_not_filed: bool,
}

impl FileBody {
    fn content(&self) -> TicketContent {
        TicketContent {
            workspace_repo_id: self.workspace_repo_id.clone(),
            issue_type: self.issue_type.clone(),
            title: self.title.clone(),
            body: self.body.clone(),
        }
    }
}

/// Files the ticket the user approved and links it to the workspace.
async fn file_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> RouteResult {
    let input: FileBody = json_body(&body)?;
    let request = parse_uuid(&input.request_id)
        .ok_or_else(|| Failure::bad_request("requestId must be a uuid"))?;
    // On its own task, so a client that disconnects halfway can't leave a
    // ticket filed but not remembered.
    tokio::spawn(async move {
        let filings = state.workspaces.ticket_filings();
        let _in_progress = filings.lock(request).await;
        let content = input.content();
        let ticket = match filings.get(request) {
            Some(ticket) => ticket,
            None => {
                let ticket = RememberedTicket {
                    issue: file_ticket(&state, &id, &input).await?,
                    content: content.clone(),
                };
                filings.remember(request, ticket.clone());
                ticket
            }
        };
        let link_error = link(&state, &id, &ticket.issue).await.err();
        Ok(created(FiledTicket {
            changes_not_filed: ticket.content != content,
            issue: ticket.issue,
            link_error,
        }))
    })
    .await
    .map_err(ApiError::internal)?
}

async fn file_ticket(
    state: &AppState,
    id: &str,
    input: &FileBody,
) -> Result<IssueSummary, Failure> {
    let detail = load_workspace(state, id).await?;
    let repo = find_repo(&detail, &input.workspace_repo_id)?;
    let destination = Destination::of(&repo.repo).map_err(Failure::bad_request)?;
    if (destination.provider(), destination.label())
        != (input.provider.as_str(), input.destination.clone())
    {
        return Err(Failure::json(
            StatusCode::CONFLICT,
            json!({ "error": format!(
                "{}'s tickets now go to {}. Check that's right, then file again.",
                repo.repo.name,
                destination.label()
            ) }),
        ));
    }
    let title = input.title.trim();
    if !length_within(title, 1, MAX_TITLE) {
        return Err(Failure::bad_request(format!(
            "title must be 1 to {MAX_TITLE} characters"
        )));
    }
    let max_body = match destination {
        Destination::Github { .. } => MAX_BODY,
        _ => MAX_TRACKER_TEXT,
    };
    let text = input.body.trim();
    if len16(text) > max_body {
        return Err(Failure::bad_request(format!(
            "description must be at most {max_body} characters"
        )));
    }
    let held = HeldSecrets::read_shared(state)
        .await
        .map_err(ApiError::internal)?;
    if let Some(found) = scan("the title", title.as_bytes(), &held)
        .or_else(|| scan("the description", text.as_bytes(), &held))
    {
        return Err(Failure::bad_request(format!(
            "there is {}. Take it out before filing.",
            found.located()
        )));
    }
    let issue_type = || {
        input
            .issue_type
            .as_deref()
            .map(str::trim)
            .filter(|t| length_within(t, 1, 100))
            .map(str::to_string)
            .ok_or_else(|| Failure::bad_request("pick a ticket type"))
    };

    match destination {
        Destination::Github { owner, repo } => {
            let github = TrackerCredentials::read(state)
                .await?
                .github(state)
                .ok_or_else(Failure::missing_github_token)?;
            open_issue(state.db.pool()?, &github, &owner, &repo, title, text).await
        }
        Destination::Jira { project_key } => {
            let issue_type_name = issue_type()?;
            let (db, client) = jira(state).await?;
            create_issue(
                &db,
                &client,
                CreateBody {
                    project_key,
                    summary: title.to_string(),
                    description: Some(text.to_string()),
                    issue_type_name,
                },
            )
            .await
        }
        Destination::Boards { project, area_path } => {
            let item_type = issue_type()?;
            let (db, client) = boards(state).await?;
            let item = NewWorkItem {
                title: title.to_string(),
                description: Some(text.to_string()),
                area_path,
                ..NewWorkItem::default()
            };
            create_item(&db, &client, &project, &item_type, &item).await
        }
    }
}

/// Links a filed ticket, or says why it couldn't be. Never an HTTP error: the
/// ticket exists, and the client has to be told which one it is.
async fn link(state: &AppState, id: &str, issue: &IssueSummary) -> Result<(), String> {
    let failed = |e: String| {
        tracing::warn!(
            "[tickets] filed {} but couldn't link it: {e}",
            issue.display_id
        );
        "couldn't link the ticket to this workspace".to_string()
    };
    let workspace = parse_uuid(id).ok_or_else(|| failed("bad workspace id".into()))?;
    let db = state.db.pool().map_err(|e| failed(e.to_string()))?;
    let provider = match issue.provider {
        IssueProvider::Github => "github",
        IssueProvider::Jira => "jira",
        IssueProvider::Azure => "azure",
    };
    let linked = link_issue(
        db,
        workspace,
        LinkIssueInput {
            provider: provider.to_string(),
            source_key: issue.source_key.clone(),
            external_id: issue.external_id.clone(),
            title: Some(issue.title.clone()),
            url: Some(issue.url.clone()),
        },
    )
    .await
    .map_err(|e| failed(e.to_string()))?;
    linked
        .map(|_| ())
        .ok_or_else(|| failed("the workspace is gone".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_the_first_line_as_the_title_whatever_the_model_put_around_it() {
        for text in [
            "Fix login\n\nIt times out.",
            "# Fix login\nIt times out.",
            "\n**Title: Fix login**\n\nIt times out.\n",
        ] {
            assert_eq!(
                parse_draft(text),
                Some(TicketDraft {
                    title: "Fix login".into(),
                    body: "It times out.".into(),
                }),
                "{text}"
            );
        }
        assert_eq!(parse_draft("  \n "), None);
        assert_eq!(parse_draft("Only a title").unwrap().body, "");
    }
}
