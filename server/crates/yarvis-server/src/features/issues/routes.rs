//! Ticket-system issue routes under `/issues/{provider}`. Every path is scoped
//! by provider. JIRA and Azure Boards use only the database-backed slices here
//! (stars, saved filters, workspace links); their live queries live under
//! `/jira` and `/azure-boards`, since they're keyed by issue key or work item
//! id rather than owner/repo/number. The GitHub-shaped live routes are
//! GitHub-only.

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::routing::{delete, get, post};
use futures_util::future::join_all;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgPool;
use yarvis_forge::github::{GithubClient, IssueUpdate, RepoIssuesFilter};

use super::clients::{Failure, RouteResult, TrackerCredentials, created, ok};
use super::service::{
    IN_PROGRESS_LABEL, IssuePromptInput, RepoRef, StarInput, StartWorkSideEffectOptions,
    UpsertLinkInput, add_star, apply_start_work_side_effects, build_issue_prompt, create_filter,
    delete_filter, find_repo_by_source_key, list_filters, list_issue_repos, list_links, list_stars,
    merge_repo_issues, remove_star, upsert_link,
};
use super::tools::YARVIS_REPO;
use super::types::IssueSummary;
use super::validation::{is_owner_name, is_repo_name, parse_issue_number};
use crate::AppState;
use crate::features::events::{EventType, NewEvent, emit_event};
use crate::features::workspaces::service::{
    CreateWorkspaceInput, create_workspace, start_kick_off,
};
use crate::features::{QueryPairs, json_body, parse_uuid};

const SUPPORTED_PROVIDERS: [&str; 3] = ["github", "jira", "azure"];

/// String length as zod counted it (UTF-16 units), for its `.min`/`.max`.
pub(crate) fn len16(s: &str) -> usize {
    s.encode_utf16().count()
}

/// Whether `s` is between `min` and `max` UTF-16 units long.
pub(crate) fn length_within(s: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&len16(s))
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/{provider}/repos", get(repos_route))
        .route("/{provider}/assigned", get(assigned_route))
        .route("/{provider}/all", get(all_route))
        .route("/{provider}/search", get(search_route))
        .route(
            "/{provider}/detail/{owner}/{repo}/{number}",
            get(detail_route).patch(update_route),
        )
        .route(
            "/{provider}/detail/{owner}/{repo}/{number}/comments",
            post(comment_route),
        )
        .route("/{provider}/create/{owner}/{repo}", post(create_route))
        .route("/{provider}/repo-meta/{owner}/{repo}", get(repo_meta_route))
        .route(
            "/{provider}/filters",
            get(list_filters_route).post(create_filter_route),
        )
        .route("/{provider}/filters/{id}", delete(delete_filter_route))
        .route(
            "/{provider}/stars",
            get(list_stars_route)
                .post(add_star_route)
                .delete(remove_star_route),
        )
        .route("/{provider}/links", get(links_route))
        .route("/{provider}/start-work", post(start_work_route))
}

/// The provider segment, or a 404 for one these routes don't serve.
fn provider(raw: &str) -> Result<&str, Failure> {
    if SUPPORTED_PROVIDERS.contains(&raw) {
        Ok(raw)
    } else {
        Err(Failure::not_found(format!(
            "unsupported issue provider: {raw}"
        )))
    }
}

/// The GitHub-shaped live routes 404 for any other provider, rather than
/// handing it GitHub data.
fn github_only(raw: &str) -> Result<(), Failure> {
    provider(raw)?;
    if raw != "github" {
        return Err(Failure::not_found("route is github-only"));
    }
    Ok(())
}

fn owner_repo(owner: &str, repo: &str) -> Result<(), Failure> {
    if !is_owner_name(owner) {
        return Err(Failure::bad_request("invalid github owner"));
    }
    if !is_repo_name(repo) {
        return Err(Failure::bad_request("invalid github repo"));
    }
    Ok(())
}

fn issue_params(owner: &str, repo: &str, number: &str) -> Result<i64, Failure> {
    owner_repo(owner, repo)?;
    parse_issue_number(number).ok_or_else(|| Failure::bad_request("bad number"))
}

/// The database, after the provider checks. The checks run in this order:
/// database, provider, then GitHub-only.
fn open(state: &AppState, raw: &str, github_route: bool) -> Result<PgPool, Failure> {
    let db = state.db.pool()?.clone();
    if github_route {
        github_only(raw)?;
    } else {
        provider(raw)?;
    }
    Ok(db)
}

/// A saved GitHub token, checked before the request's input. The client is
/// built after the input passes, so a bad request costs no client.
async fn github_credentials(state: &AppState) -> Result<TrackerCredentials, Failure> {
    let creds = TrackerCredentials::read(state).await?;
    if creds.github_token.is_none() {
        return Err(Failure::missing_github_token());
    }
    Ok(creds)
}

fn github_client(creds: &TrackerCredentials, state: &AppState) -> Result<GithubClient, Failure> {
    creds
        .github(state)
        .ok_or_else(Failure::missing_github_token)
}

#[derive(Serialize)]
struct RepoRow {
    id: uuid::Uuid,
    owner: String,
    repo: String,
    name: String,
}

async fn repos_route(State(state): State<AppState>, Path(p): Path<String>) -> RouteResult {
    let db = open(&state, &p, true)?;
    let rows = list_issue_repos(&db).await?;
    Ok(ok(rows
        .into_iter()
        .map(|r| RepoRow {
            id: r.id,
            owner: r.owner,
            repo: r.repo,
            name: r.name,
        })
        .collect::<Vec<_>>()))
}

/// Open issues across the configured repos, optionally only the viewer's.
async fn repo_issues(state: &AppState, p: &str, mine: bool) -> RouteResult {
    let db = open(state, p, true)?;
    let gh = github_client(&github_credentials(state).await?, state)?;
    let route = if mine { "assigned" } else { "all" };
    let repos = list_issue_repos(&db).await?;
    if repos.is_empty() {
        return Ok(ok(Vec::<()>::new()));
    }
    let filter = if mine {
        let login = gh
            .viewer()
            .await
            .map_err(|e| Failure::github(route, e))?
            .login;
        RepoIssuesFilter {
            assignee: Some(login),
            ..RepoIssuesFilter::default()
        }
    } else {
        RepoIssuesFilter::default()
    };
    let results = join_all(
        repos
            .iter()
            .map(|r| gh.list_repo_issues(&r.owner, &r.repo, &filter)),
    )
    .await;
    let refs: Vec<RepoRef> = repos
        .iter()
        .map(|r| RepoRef {
            owner: r.owner.clone(),
            repo: r.repo.clone(),
        })
        .collect();
    merge_repo_issues(&refs, results)
        .map(ok)
        .map_err(|e| Failure::github(route, e))
}

async fn assigned_route(State(state): State<AppState>, Path(p): Path<String>) -> RouteResult {
    repo_issues(&state, &p, true).await
}

async fn all_route(State(state): State<AppState>, Path(p): Path<String>) -> RouteResult {
    repo_issues(&state, &p, false).await
}

/// Free-text search in GitHub's syntax, for saved filters.
async fn search_route(
    State(state): State<AppState>,
    Path(p): Path<String>,
    query: QueryPairs,
) -> RouteResult {
    open(&state, &p, true)?;
    let creds = github_credentials(&state).await?;
    let q = query
        .get("q")
        .filter(|q| !q.is_empty())
        .ok_or_else(|| Failure::bad_request("missing q"))?;
    github_client(&creds, &state)?
        .search_issues(q)
        .await
        .map(ok)
        .map_err(|e| Failure::github("search", e))
}

async fn detail_route(
    State(state): State<AppState>,
    Path((p, owner, repo, number)): Path<(String, String, String, String)>,
) -> RouteResult {
    open(&state, &p, true)?;
    let creds = github_credentials(&state).await?;
    let number = issue_params(&owner, &repo, &number)?;
    github_client(&creds, &state)?
        .issue_detail(&owner, &repo, number)
        .await
        .map(ok)
        .map_err(|e| Failure::github("detail", e))
}

// GitHub caps a title at 256 characters, a body or comment at 65536, a label
// at 50, a login at 39 and an issue at 10 assignees. The 100-label bound is
// ours, to keep an unbounded array off the wire.
const MAX_TITLE: usize = 256;
pub(crate) const MAX_BODY: usize = 65536;

/// Trimmed label names, as the issue editors send them.
pub(crate) fn label_names(labels: Vec<String>) -> Result<Vec<String>, String> {
    if labels.len() > 100 {
        return Err("at most 100 labels".into());
    }
    labels
        .into_iter()
        .map(|l| {
            let l = l.trim().to_string();
            if length_within(&l, 1, 50) {
                Ok(l)
            } else {
                Err("a label must be 1 to 50 characters".into())
            }
        })
        .collect()
}

pub(crate) fn assignee_logins(logins: Vec<String>) -> Result<Vec<String>, String> {
    if logins.len() > 10 {
        return Err("at most 10 assignees".into());
    }
    logins
        .into_iter()
        .map(|l| {
            let l = l.trim().to_string();
            if length_within(&l, 1, 39) {
                Ok(l)
            } else {
                Err("an assignee must be 1 to 39 characters".into())
            }
        })
        .collect()
}

pub(crate) fn issue_title(title: &str) -> Result<String, String> {
    let title = title.trim();
    if length_within(title, 1, MAX_TITLE) {
        Ok(title.to_string())
    } else {
        Err(format!("title must be 1 to {MAX_TITLE} characters"))
    }
}

#[derive(Deserialize)]
struct CreateIssueBody {
    title: String,
    #[serde(default)]
    body: String,
}

/// Opens an issue in a repo configured to pull issues (the set the create
/// dialog offers), so this route can't open issues in any repo the token can
/// write to. Yarvis's own repo (`YARVIS_REPO`) is the exception: the app's
/// "Report this error" files there, and most users never pull its issues.
async fn create_route(
    State(state): State<AppState>,
    Path((p, owner, repo)): Path<(String, String, String)>,
    body: Bytes,
) -> RouteResult {
    let db = open(&state, &p, true)?;
    let creds = github_credentials(&state).await?;
    owner_repo(&owner, &repo)?;
    let input: CreateIssueBody = json_body(&body)?;
    let title = issue_title(&input.title).map_err(Failure::bad_request)?;
    if len16(&input.body) > MAX_BODY {
        return Err(Failure::bad_request("body is too long"));
    }
    let reporting_an_error = (owner.as_str(), repo.as_str()) == YARVIS_REPO;
    if !reporting_an_error
        && !list_issue_repos(&db)
            .await?
            .iter()
            .any(|r| r.owner == owner && r.repo == repo)
    {
        return Err(Failure::bad_request(format!(
            "repo {owner}/{repo} is not set to pull issues"
        )));
    }
    let gh = github_client(&creds, &state)?;
    open_issue(&db, &gh, &owner, &repo, &title, &input.body)
        .await
        .map(created)
}

/// Opens an issue and records that it was. The caller has already checked
/// that the user's tickets may go to this repo.
pub(crate) async fn open_issue(
    db: &PgPool,
    gh: &GithubClient,
    owner: &str,
    repo: &str,
    title: &str,
    body: &str,
) -> Result<IssueSummary, Failure> {
    let issue = gh
        .create_issue(owner, repo, title, Some(body))
        .await
        .map_err(|e| Failure::github("create", e))?;
    emit_event(
        db,
        NewEvent {
            source: Some("github"),
            payload: Some(json!({
                "key": format!("{owner}/{repo}#{}", issue.external_id),
                "title": issue.title,
            })),
            ..NewEvent::new(EventType::IssueCreated)
        },
    )
    .await;
    Ok(issue)
}

#[derive(Deserialize)]
struct UpdateIssueBody {
    title: Option<String>,
    body: Option<String>,
    state: Option<IssueState>,
    labels: Option<Vec<String>>,
    assignees: Option<Vec<String>>,
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub(crate) enum IssueState {
    Open,
    Closed,
}

impl IssueState {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Closed => "closed",
        }
    }
}

impl UpdateIssueBody {
    fn into_update(self) -> Result<IssueUpdate, String> {
        if self.title.is_none()
            && self.body.is_none()
            && self.state.is_none()
            && self.labels.is_none()
            && self.assignees.is_none()
        {
            return Err("no fields to update".into());
        }
        if self.body.as_deref().is_some_and(|b| len16(b) > MAX_BODY) {
            return Err("body is too long".into());
        }
        Ok(IssueUpdate {
            title: self.title.as_deref().map(issue_title).transpose()?,
            body: self.body,
            state: self.state.map(|s| s.as_str().to_string()),
            labels: self.labels.map(label_names).transpose()?,
            assignees: self.assignees.map(assignee_logins).transpose()?,
        })
    }
}

/// Edits an issue's title, body, state, labels or assignees, then answers with
/// freshly fetched detail, so the caller shows what GitHub stored. Not scoped
/// to the configured repos: saved filters surface issues from any repo, and
/// those are the tickets a user opens here to groom.
async fn update_route(
    State(state): State<AppState>,
    Path((p, owner, repo, number)): Path<(String, String, String, String)>,
    body: Bytes,
) -> RouteResult {
    open(&state, &p, true)?;
    let creds = github_credentials(&state).await?;
    let number = issue_params(&owner, &repo, &number)?;
    let update = json_body::<UpdateIssueBody>(&body)?
        .into_update()
        .map_err(Failure::bad_request)?;
    let gh = github_client(&creds, &state)?;
    let fail = |e| Failure::github("update", e);
    gh.update_issue(&owner, &repo, number, &update)
        .await
        .map_err(fail)?;
    gh.issue_detail(&owner, &repo, number)
        .await
        .map(ok)
        .map_err(fail)
}

#[derive(Deserialize)]
struct CommentBody {
    body: String,
}

/// Posts a comment and answers with fresh detail, so the comment shows as
/// GitHub stored it. Scoped like the edit route rather than like create: a
/// comment changes an issue already on screen.
async fn comment_route(
    State(state): State<AppState>,
    Path((p, owner, repo, number)): Path<(String, String, String, String)>,
    body: Bytes,
) -> RouteResult {
    let db = open(&state, &p, true)?;
    let creds = github_credentials(&state).await?;
    let number = issue_params(&owner, &repo, &number)?;
    let input: CommentBody = json_body(&body)?;
    let text = input.body.trim();
    if !length_within(text, 1, MAX_BODY) {
        return Err(Failure::bad_request(
            "comment must be 1 to 65536 characters",
        ));
    }
    let gh = github_client(&creds, &state)?;
    let fail = |e| Failure::github("comment", e);
    gh.add_issue_comment(&owner, &repo, number, text)
        .await
        .map_err(fail)?;
    emit_event(
        &db,
        NewEvent {
            source: Some("github"),
            payload: Some(json!({ "key": format!("{owner}/{repo}#{number}") })),
            ..NewEvent::new(EventType::IssueCommented)
        },
    )
    .await;
    gh.issue_detail(&owner, &repo, number)
        .await
        .map(created)
        .map_err(fail)
}

/// The label and assignee sets the issue editors pick from, per repo.
async fn repo_meta_route(
    State(state): State<AppState>,
    Path((p, owner, repo)): Path<(String, String, String)>,
) -> RouteResult {
    open(&state, &p, true)?;
    let creds = github_credentials(&state).await?;
    owner_repo(&owner, &repo)?;
    github_client(&creds, &state)?
        .repo_issue_meta(&owner, &repo)
        .await
        .map(ok)
        .map_err(|e| Failure::github("repo-meta", e))
}

// ---- Saved filters ----

async fn list_filters_route(State(state): State<AppState>, Path(p): Path<String>) -> RouteResult {
    let db = open(&state, &p, false)?;
    Ok(ok(list_filters(&db, &p).await?))
}

#[derive(Deserialize)]
struct FilterBody {
    name: String,
    query: String,
}

async fn create_filter_route(
    State(state): State<AppState>,
    Path(p): Path<String>,
    body: Bytes,
) -> RouteResult {
    let db = open(&state, &p, false)?;
    let input: FilterBody = json_body(&body)?;
    if input.name.is_empty() || input.query.is_empty() {
        return Err(Failure::bad_request("name and query can't be empty"));
    }
    Ok(created(
        create_filter(&db, &p, &input.name, &input.query).await?,
    ))
}

async fn delete_filter_route(
    State(state): State<AppState>,
    Path((p, id)): Path<(String, String)>,
) -> RouteResult {
    let db = open(&state, &p, false)?;
    // An id that isn't a uuid names no filter.
    let deleted = match parse_uuid(&id) {
        Some(id) => delete_filter(&db, id).await?,
        None => false,
    };
    Ok(ok(json!({ "deleted": deleted })))
}

// ---- Stars ----

async fn list_stars_route(State(state): State<AppState>, Path(p): Path<String>) -> RouteResult {
    let db = open(&state, &p, false)?;
    Ok(ok(list_stars(&db, &p).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StarBody {
    source_key: String,
    external_id: String,
    title: Option<String>,
    url: Option<String>,
}

async fn add_star_route(
    State(state): State<AppState>,
    Path(p): Path<String>,
    body: Bytes,
) -> RouteResult {
    let db = open(&state, &p, false)?;
    let input: StarBody = json_body(&body)?;
    if !length_within(&input.source_key, 1, 140) || !length_within(&input.external_id, 1, 64) {
        return Err(Failure::bad_request(
            "sourceKey must be 1 to 140 characters and externalId 1 to 64",
        ));
    }
    add_star(
        &db,
        &StarInput {
            provider: p.clone(),
            source_key: input.source_key,
            external_id: input.external_id,
            title: input.title,
            url: input.url,
        },
    )
    .await?;
    Ok(created(json!({ "ok": true })))
}

async fn remove_star_route(
    State(state): State<AppState>,
    Path(p): Path<String>,
    query: QueryPairs,
) -> RouteResult {
    let db = open(&state, &p, false)?;
    let (Some(source_key), Some(external_id)) = (
        query.get("sourceKey").filter(|s| !s.is_empty()),
        query.get("externalId").filter(|s| !s.is_empty()),
    ) else {
        return Err(Failure::bad_request("missing sourceKey/externalId"));
    };
    let deleted = remove_star(&db, &p, source_key, external_id).await?;
    Ok(ok(json!({ "deleted": deleted })))
}

// ---- Workspace links ----

async fn links_route(State(state): State<AppState>, Path(p): Path<String>) -> RouteResult {
    let db = open(&state, &p, false)?;
    Ok(ok(list_links(&db, &p).await?))
}

// ---- Start work ----

fn default_true() -> bool {
    true
}

fn default_label() -> String {
    IN_PROGRESS_LABEL.to_string()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartWorkBody {
    source_key: String,
    external_id: String,
    title: String,
    #[serde(default)]
    body: String,
    url: Option<String>,
    #[serde(default = "default_true")]
    assign_self: bool,
    #[serde(default = "default_true")]
    apply_label: bool,
    #[serde(default = "default_label")]
    label: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StartWorkReceipt {
    pub workspace_id: uuid::Uuid,
    pub warnings: Vec<String>,
}

/// Creates a workspace for an issue, links it (local status in progress), and,
/// best-effort, assigns the issue to the viewer and labels it in progress on
/// GitHub. A failed GitHub write is a warning, not an error, so work still
/// starts. The answer is only the receipt: provisioning, seeding the brief and
/// launching the agent run in the background.
async fn start_work_route(
    State(state): State<AppState>,
    Path(p): Path<String>,
    body: Bytes,
) -> RouteResult {
    let db = open(&state, &p, true)?;
    let input: StartWorkBody = json_body(&body)?;
    if !length_within(&input.source_key, 1, 140)
        || !length_within(&input.external_id, 1, 64)
        || input.title.is_empty()
        || !length_within(&input.label, 1, 50)
    {
        return Err(Failure::bad_request("invalid start-work request"));
    }
    let number = parse_issue_number(&input.external_id)
        .ok_or_else(|| Failure::bad_request("bad issue id"))?;
    let repo = find_repo_by_source_key(&db, &input.source_key)
        .await?
        .ok_or_else(|| {
            Failure::bad_request(format!("repo {} is not registered", input.source_key))
        })?;

    let prompt = build_issue_prompt(&IssuePromptInput {
        display_id: &format!("#{number}"),
        title: &input.title,
        url: input.url.as_deref(),
        body: &input.body,
        source_key: &input.source_key,
    });
    let workspace_id = create_workspace(
        &state,
        CreateWorkspaceInput {
            name: input.title.clone(),
            repo_ids: vec![repo.id],
            brief: Some(prompt),
            ..CreateWorkspaceInput::default()
        },
    )
    .await
    .map_err(|e| Failure::bad_request(e.to_string()))?
    .id;

    upsert_link(
        &db,
        &UpsertLinkInput {
            provider: "github".into(),
            source_key: input.source_key.clone(),
            external_id: input.external_id.clone(),
            title: Some(input.title.clone()),
            url: input.url.clone(),
            workspace_id,
            local_status: None,
        },
    )
    .await?;

    // Best-effort: the workspace and link already succeeded.
    let warnings = match TrackerCredentials::read(&state).await?.github(&state) {
        Some(gh) => {
            apply_start_work_side_effects(
                &gh,
                &repo.owner,
                &repo.repo,
                number,
                &StartWorkSideEffectOptions {
                    assign_self: input.assign_self,
                    apply_label: input.apply_label,
                    label: input.label,
                },
            )
            .await
        }
        None => Vec::new(),
    };

    start_kick_off(&state, workspace_id);

    emit_event(
        &db,
        NewEvent {
            source: Some("github"),
            payload: Some(json!({
                "provider": "github",
                "key": format!("{}#{number}", input.source_key),
                "workspaceId": workspace_id,
            })),
            ..NewEvent::new(EventType::IssueWorkStarted)
        },
    )
    .await;

    Ok(created(StartWorkReceipt {
        workspace_id,
        warnings,
    }))
}
