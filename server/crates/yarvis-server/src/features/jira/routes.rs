//! JIRA issue routes under `/jira`. A JIRA issue is addressed by its key
//! ("PROJ-45") and carries workflow transitions and editable fields, so its
//! live queries and mutations live here rather than under the shared
//! `/issues/{provider}` routes, which JIRA still uses for stars, saved filters
//! and workspace links.

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::routing::{get, post, put};
use serde::Deserialize;
use serde_json::json;
use sqlx::PgPool;
use yarvis_forge::jira::{JiraClient, JiraFieldUpdate, NewJiraIssue};

use super::service::{JiraStartWorkOptions, apply_jira_start_work_side_effects};
use super::validation::{is_issue_key, is_project_key};
use crate::AppState;
use crate::features::events::{EventType, NewEvent, emit_event};
use crate::features::issues::clients::{
    Failure, JiraUnavailable, RouteResult, TrackerCredentials, created, ok,
};
use crate::features::issues::routes::{StartWorkReceipt, len16, length_within};
use crate::features::issues::service::{
    IssuePromptInput, UpsertLinkInput, build_issue_prompt, upsert_link,
};
use crate::features::issues::types::IssueSummary;
use crate::features::workspaces::service::{
    CreateWorkspaceInput, create_workspace, start_kick_off,
};
use crate::features::{QueryPairs, json_body, parse_uuid};

const MAX_JQL: usize = 2000;
const MAX_SUMMARY: usize = 255;
const MAX_TEXT: usize = 32_000;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/viewer", get(viewer_route))
        .route("/assigned", get(assigned_route))
        .route("/created", get(created_route))
        .route("/search", get(search_route))
        .route("/issue/{key}", get(detail_route).patch(update_route))
        .route("/issue/{key}/transition", post(transition_route))
        .route("/issue/{key}/assignee", put(assignee_route))
        .route("/issue/{key}/comment", post(comment_route))
        .route("/issue/{key}/assignable", get(assignable_route))
        .route("/projects", get(projects_route))
        .route("/projects/{key}/issue-types", get(issue_types_route))
        .route("/issues", post(create_route))
        .route("/start-work", post(start_work_route))
}

/// The database and a JIRA client, or the answer naming what's missing. The
/// database is checked first, for every route.
pub(crate) async fn jira(state: &AppState) -> Result<(PgPool, JiraClient), Failure> {
    let db = state.db.pool()?.clone();
    let client = TrackerCredentials::read(state)
        .await?
        .jira(state)
        .map_err(|reason| {
            if reason == JiraUnavailable::InvalidBaseUrl {
                tracing::warn!("[jira] invalid base URL");
            }
            Failure::not_configured("jira", reason.as_str())
        })?;
    Ok((db, client))
}

fn upstream(e: impl std::fmt::Display) -> Failure {
    Failure::upstream("jira", e)
}

/// The key goes into the API path, so anything but a plain issue key is refused.
fn issue_key(key: &str) -> Result<&str, Failure> {
    if is_issue_key(key) {
        Ok(key)
    } else {
        Err(Failure::bad_request("invalid jira issue key"))
    }
}

/// Also the "is JIRA configured and working" probe.
async fn viewer_route(State(state): State<AppState>) -> RouteResult {
    let (_, client) = jira(&state).await?;
    client.myself().await.map(ok).map_err(upstream)
}

async fn assigned_route(State(state): State<AppState>) -> RouteResult {
    let (_, client) = jira(&state).await?;
    client.assigned_to_me().await.map(ok).map_err(upstream)
}

async fn created_route(State(state): State<AppState>) -> RouteResult {
    let (_, client) = jira(&state).await?;
    client.created_by_me().await.map(ok).map_err(upstream)
}

/// Free-form JQL, which also backs saved filters.
async fn search_route(State(state): State<AppState>, query: QueryPairs) -> RouteResult {
    let (_, client) = jira(&state).await?;
    let jql = query
        .get("jql")
        .filter(|q| !q.is_empty())
        .ok_or_else(|| Failure::bad_request("missing jql"))?;
    if len16(jql) > MAX_JQL {
        return Err(Failure::bad_request("jql too long"));
    }
    client
        .search_issues(jql, None)
        .await
        .map(ok)
        .map_err(upstream)
}

async fn detail_route(State(state): State<AppState>, Path(key): Path<String>) -> RouteResult {
    let (_, client) = jira(&state).await?;
    let key = issue_key(&key)?;
    client.issue_detail(key).await.map(ok).map_err(upstream)
}

#[derive(Deserialize)]
struct UpdateBody {
    summary: Option<String>,
    description: Option<String>,
    labels: Option<Vec<String>>,
}

impl UpdateBody {
    /// The given field names, for the event, or the reason the body is refused.
    fn validate(&self) -> Result<Vec<&'static str>, String> {
        let mut fields = Vec::new();
        if let Some(summary) = &self.summary {
            if !length_within(summary, 1, MAX_SUMMARY) {
                return Err("summary must be 1 to 255 characters".into());
            }
            fields.push("summary");
        }
        if let Some(description) = &self.description {
            if len16(description) > MAX_TEXT {
                return Err("description is too long".into());
            }
            fields.push("description");
        }
        if let Some(labels) = &self.labels {
            if labels.len() > 50 || labels.iter().any(|l| !length_within(l, 1, 255)) {
                return Err("at most 50 labels of 1 to 255 characters".into());
            }
            fields.push("labels");
        }
        if fields.is_empty() {
            return Err("no fields to update".into());
        }
        Ok(fields)
    }
}

async fn update_route(
    State(state): State<AppState>,
    Path(key): Path<String>,
    body: Bytes,
) -> RouteResult {
    let (db, client) = jira(&state).await?;
    let key = issue_key(&key)?;
    let input: UpdateBody = json_body(&body)?;
    let fields = input.validate().map_err(Failure::bad_request)?;
    client
        .update_fields(
            key,
            &JiraFieldUpdate {
                summary: input.summary,
                description: input.description,
                labels: input.labels,
            },
        )
        .await
        .map_err(upstream)?;
    emit_event(
        &db,
        NewEvent {
            source: Some("jira"),
            payload: Some(json!({ "key": key, "fields": fields })),
            ..NewEvent::new(EventType::JiraIssueUpdated)
        },
    )
    .await;
    client.issue_detail(key).await.map(ok).map_err(upstream)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TransitionBody {
    transition_id: String,
}

async fn transition_route(
    State(state): State<AppState>,
    Path(key): Path<String>,
    body: Bytes,
) -> RouteResult {
    let (db, client) = jira(&state).await?;
    let key = issue_key(&key)?;
    let input: TransitionBody = json_body(&body)?;
    if !length_within(&input.transition_id, 1, 64) {
        return Err(Failure::bad_request(
            "transitionId must be 1 to 64 characters",
        ));
    }
    client
        .transition_issue(key, &input.transition_id)
        .await
        .map_err(upstream)?;
    emit_event(
        &db,
        NewEvent {
            source: Some("jira"),
            payload: Some(json!({ "key": key, "transitioned": true })),
            ..NewEvent::new(EventType::JiraIssueUpdated)
        },
    )
    .await;
    client.issue_detail(key).await.map(ok).map_err(upstream)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AssigneeBody {
    /// Null unassigns. Required, so a body without it isn't read as "unassign".
    #[serde(deserialize_with = "nullable")]
    account_id: Option<String>,
}

/// A field that must be present but may be null.
fn nullable<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Option::<String>::deserialize(d)
}

async fn assignee_route(
    State(state): State<AppState>,
    Path(key): Path<String>,
    body: Bytes,
) -> RouteResult {
    let (_, client) = jira(&state).await?;
    let key = issue_key(&key)?;
    let input: AssigneeBody = json_body(&body)?;
    if input
        .account_id
        .as_deref()
        .is_some_and(|id| !length_within(id, 1, 128))
    {
        return Err(Failure::bad_request(
            "accountId must be 1 to 128 characters",
        ));
    }
    client
        .assign(key, input.account_id.as_deref())
        .await
        .map_err(upstream)?;
    client.issue_detail(key).await.map(ok).map_err(upstream)
}

#[derive(Deserialize)]
struct CommentBody {
    body: String,
}

async fn comment_route(
    State(state): State<AppState>,
    Path(key): Path<String>,
    body: Bytes,
) -> RouteResult {
    let (db, client) = jira(&state).await?;
    let key = issue_key(&key)?;
    let input: CommentBody = json_body(&body)?;
    if !length_within(&input.body, 1, MAX_TEXT) {
        return Err(Failure::bad_request(
            "comment must be 1 to 32000 characters",
        ));
    }
    let comment = client
        .add_comment(key, &input.body)
        .await
        .map_err(upstream)?;
    emit_event(
        &db,
        NewEvent {
            source: Some("jira"),
            payload: Some(json!({ "key": key })),
            ..NewEvent::new(EventType::JiraIssueCommented)
        },
    )
    .await;
    Ok(created(comment))
}

async fn assignable_route(
    State(state): State<AppState>,
    Path(key): Path<String>,
    query: QueryPairs,
) -> RouteResult {
    let (_, client) = jira(&state).await?;
    let key = issue_key(&key)?;
    client
        .search_assignable_users(key, query.get("query").unwrap_or(""))
        .await
        .map(ok)
        .map_err(upstream)
}

async fn projects_route(State(state): State<AppState>) -> RouteResult {
    let (_, client) = jira(&state).await?;
    client.list_projects().await.map(ok).map_err(upstream)
}

async fn issue_types_route(State(state): State<AppState>, Path(key): Path<String>) -> RouteResult {
    let (_, client) = jira(&state).await?;
    if !is_project_key(&key) {
        return Err(Failure::bad_request("invalid jira project key"));
    }
    client
        .project_issue_types(&key)
        .await
        .map(ok)
        .map_err(upstream)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CreateBody {
    pub project_key: String,
    pub summary: String,
    pub description: Option<String>,
    pub issue_type_name: String,
}

async fn create_route(State(state): State<AppState>, body: Bytes) -> RouteResult {
    let (db, client) = jira(&state).await?;
    create_issue(&db, &client, json_body(&body)?)
        .await
        .map(created)
}

/// Checks and files an issue, and records that it was.
pub(crate) async fn create_issue(
    db: &PgPool,
    client: &JiraClient,
    input: CreateBody,
) -> Result<IssueSummary, Failure> {
    if !is_project_key(&input.project_key) {
        return Err(Failure::bad_request("invalid jira project key"));
    }
    if !length_within(&input.summary, 1, MAX_SUMMARY)
        || input
            .description
            .as_deref()
            .is_some_and(|d| len16(d) > MAX_TEXT)
        || !length_within(&input.issue_type_name, 1, 100)
    {
        return Err(Failure::bad_request("invalid jira issue"));
    }
    let issue = client
        .create_issue(&NewJiraIssue {
            project_key: input.project_key.clone(),
            summary: input.summary,
            description: input.description,
            issue_type_name: input.issue_type_name,
        })
        .await
        .map_err(upstream)?;
    emit_event(
        db,
        NewEvent {
            source: Some("jira"),
            payload: Some(json!({ "key": issue.external_id, "projectKey": input.project_key })),
            ..NewEvent::new(EventType::JiraIssueCreated)
        },
    )
    .await;
    Ok(issue)
}

fn default_true() -> bool {
    true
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
    /// Repos to build the workspace from; none gives a scratch workspace.
    #[serde(default)]
    repo_ids: Vec<String>,
    #[serde(default = "default_true")]
    assign_self: bool,
    #[serde(default = "default_true")]
    transition_to_in_progress: bool,
    /// The transition picked in the Start Work dialog, over the in-progress
    /// heuristic.
    transition_id: Option<String>,
}

/// Creates a workspace for a JIRA issue and links it (local status in
/// progress). A JIRA ticket isn't tied to a repo, so the caller picks the
/// repos. Assigning the viewer and moving the issue to in progress are
/// best-effort: a failure is a warning, since the workspace and link already
/// exist. Provisioning, seeding the brief and launching the agent run in the
/// background, so none of it depends on the caller staying connected.
async fn start_work_route(State(state): State<AppState>, body: Bytes) -> RouteResult {
    let (db, client) = jira(&state).await?;
    let input: StartWorkBody = json_body(&body)?;
    if !is_project_key(&input.source_key) {
        return Err(Failure::bad_request("invalid jira project key"));
    }
    if !is_issue_key(&input.external_id) {
        return Err(Failure::bad_request("invalid jira issue key"));
    }
    if input.title.is_empty()
        || input
            .transition_id
            .as_deref()
            .is_some_and(|t| !length_within(t, 1, 64))
    {
        return Err(Failure::bad_request("invalid start-work request"));
    }
    let repo_ids = input
        .repo_ids
        .iter()
        .map(|id| parse_uuid(id))
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| Failure::bad_request("repoIds must be uuids"))?;

    let prompt = build_issue_prompt(&IssuePromptInput {
        display_id: &input.external_id,
        title: &input.title,
        url: input.url.as_deref(),
        body: &input.body,
        source_key: &input.source_key,
    });
    let repo_count = repo_ids.len();
    let workspace_id = create_workspace(
        &state,
        CreateWorkspaceInput {
            name: input.title.clone(),
            repo_ids,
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
            provider: "jira".into(),
            source_key: input.source_key.clone(),
            external_id: input.external_id.clone(),
            title: Some(input.title.clone()),
            url: input.url.clone(),
            workspace_id,
            local_status: None,
        },
    )
    .await?;

    let warnings = apply_jira_start_work_side_effects(
        &client,
        &input.external_id,
        &JiraStartWorkOptions {
            assign_self: input.assign_self,
            transition_to_in_progress: input.transition_to_in_progress,
            transition_id: input.transition_id,
        },
    )
    .await;

    start_kick_off(&state, workspace_id);

    emit_event(
        &db,
        NewEvent {
            source: Some("jira"),
            payload: Some(json!({
                "key": input.external_id,
                "workspaceId": workspace_id,
                "repos": repo_count,
            })),
            ..NewEvent::new(EventType::JiraWorkStarted)
        },
    )
    .await;

    Ok(created(StartWorkReceipt {
        workspace_id,
        warnings,
    }))
}
