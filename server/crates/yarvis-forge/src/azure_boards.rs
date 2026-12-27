//! The Azure Boards work-item client.
//!
//! It uses the same PAT and org URL as the Azure DevOps PR client. A work item
//! id is unique across the org, so most calls are org-level; comments and a
//! type's states are project-scoped.

pub mod html;
#[cfg(test)]
mod tests;
pub mod types;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use futures_util::future::{join_all, try_join};
use reqwest::Method;
use serde_json::{Value, json};

use self::html::{html_to_markdown, text_to_html};
use self::types::*;
use crate::azure::is_allowed_azure_org_url;
pub use crate::rest::{ClientError, Request, Response, Transport};
use crate::rest::{default_transport, encode_component, items, json_bytes, request, string};
use crate::types::issues::{IssueComment, IssueDetail, IssueLabel, IssueProvider, IssueSummary};

const API_VERSION: &str = "7.1";
// The comments endpoints only exist under a preview version.
const COMMENTS_API_VERSION: &str = "7.1-preview.4";
const JSON: &str = "application/json";
const JSON_PATCH: &str = "application/json-patch+json";

/// The most ids Azure's work item batch endpoint accepts.
const BATCH_LIMIT: usize = 200;
/// How many work items a list or search returns.
const LIST_LIMIT: usize = 50;

// "Finished" states of the built-in processes. WIQL filters on state names,
// not categories, so a custom process's other done states still show as open.
const DONE_STATE_NAMES: [&str; 5] = ["Closed", "Done", "Removed", "Resolved", "Completed"];

const SUMMARY_FIELDS: [&str; 11] = [
    "System.Id",
    "System.Title",
    "System.State",
    "System.WorkItemType",
    "System.AssignedTo",
    "System.CreatedBy",
    "System.CreatedDate",
    "System.ChangedDate",
    "System.Tags",
    "System.TeamProject",
    "System.CommentCount",
];

// A type's states change only when someone edits the process, but every list
// needs them to colour its rows. Keyed by org URL, project and type.
const STATES_CACHE_TTL: Duration = Duration::from_secs(10 * 60);
type StatesCache = HashMap<String, (Vec<BoardsState>, Instant)>;
static STATES_CACHE: LazyLock<Mutex<StatesCache>> = LazyLock::new(Mutex::default);

// Fixed for a PAT and org, and needed on every assign-to-me.
static VIEWERS: LazyLock<Mutex<HashMap<String, BoardsViewer>>> = LazyLock::new(Mutex::default);

fn field<'a>(item: &'a Value, name: &str) -> &'a Value {
    &item["fields"][name]
}

fn id_of(item: &Value) -> Option<i64> {
    item["id"].as_i64()
}

/// Maps Azure's state category onto to-do, in progress and done.
pub fn map_state_category(category: Option<&str>) -> BoardsStateCategory {
    match category {
        Some("InProgress") => BoardsStateCategory::InProgress,
        Some("Resolved" | "Completed" | "Removed") => BoardsStateCategory::Done,
        _ => BoardsStateCategory::Todo,
    }
}

// Used only when a type's states didn't load.
fn guess_state_category(state: &str) -> BoardsStateCategory {
    let lower = state.to_lowercase();
    if DONE_STATE_NAMES.iter().any(|s| s.to_lowercase() == lower) {
        return BoardsStateCategory::Done;
    }
    let in_progress = lower.strip_prefix("in").is_some_and(|rest| {
        let rest = rest
            .strip_prefix(|c: char| c == '-' || c.is_whitespace())
            .unwrap_or(rest);
        rest == "progress"
    });
    if in_progress || ["active", "committed", "doing"].contains(&lower.as_str()) {
        BoardsStateCategory::InProgress
    } else {
        BoardsStateCategory::Todo
    }
}

fn category_in(states: Option<&Vec<BoardsState>>, state: &str) -> BoardsStateCategory {
    states
        .and_then(|s| s.iter().find(|s| s.name == state))
        .map_or_else(|| guess_state_category(state), |s| s.category)
}

// Azure stores tags as one "a; b; c" string.
fn labels(tags: &Value) -> Vec<IssueLabel> {
    tags.as_str()
        .unwrap_or_default()
        .split(';')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(|name| IssueLabel {
            name: name.to_string(),
            color: None,
        })
        .collect()
}

// WIQL escapes a quote by doubling it.
fn wiql_string(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn open_items_query(condition: &str) -> String {
    let done = DONE_STATE_NAMES.map(wiql_string).join(", ");
    format!(
        "SELECT [System.Id] FROM WorkItems WHERE {condition} AND [System.State] NOT IN ({done}) ORDER BY [System.ChangedDate] DESC"
    )
}

// The work items an item links to. The same list holds links to commits, PRs
// and wiki pages, which are left out.
fn work_item_links(item: &Value) -> Vec<(i64, String)> {
    items(&item["relations"])
        .filter_map(|relation| {
            let url = relation["url"].as_str()?.to_ascii_lowercase();
            let (base, id) = url.rsplit_once('/')?;
            if !base.ends_with("/_apis/wit/workitems") || !id.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let name = [&relation["attributes"]["name"], &relation["rel"]]
                .into_iter()
                .filter_map(Value::as_str)
                .find(|n| !n.is_empty())
                .unwrap_or("Related");
            Some((id.parse().ok()?, name.to_string()))
        })
        .collect()
}

fn add(field: &str, value: impl Into<Value>) -> Value {
    json!({ "op": "add", "path": format!("/fields/{field}"), "value": value.into() })
}

/// Editable fields; only the ones given are sent. `description` and
/// `repro_steps` are plain text.
#[derive(Debug, Clone, Default)]
pub struct BoardsFieldUpdate {
    pub title: Option<String>,
    pub description: Option<String>,
    pub repro_steps: Option<String>,
    /// Replaces the full set.
    pub tags: Option<Vec<String>>,
    pub state: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct NewWorkItem {
    pub title: String,
    /// Plain text.
    pub description: Option<String>,
    /// Without one the item lands in the project's root area.
    pub area_path: Option<String>,
    pub tags: Vec<String>,
    /// The work item it is a child of.
    pub parent: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct BoardsStateInfo {
    pub state: String,
    pub states: Vec<BoardsState>,
}

pub struct AzureBoardsClient {
    token: String,
    org_url: String,
    transport: Arc<dyn Transport>,
}

impl AzureBoardsClient {
    /// Fails for an org URL the PAT must not be sent to.
    pub fn new(token: impl Into<String>, org_url: &str) -> Result<Self, ClientError> {
        Self::with_transport(token, org_url, default_transport())
    }

    pub fn with_transport(
        token: impl Into<String>,
        org_url: &str,
        transport: Arc<dyn Transport>,
    ) -> Result<Self, ClientError> {
        if !is_allowed_azure_org_url(org_url) {
            return Err(ClientError::BaseUrl(
                "not an https Azure DevOps organization URL".into(),
            ));
        }
        Ok(Self {
            token: token.into(),
            org_url: org_url.trim_end_matches('/').to_string(),
            transport,
        })
    }

    /// The decoded answer to a request that must have one.
    async fn call(
        &self,
        method: Method,
        url: &str,
        version: Option<&str>,
        body: Option<(&'static str, Value)>,
    ) -> Result<Value, ClientError> {
        self.send(method, url, version, body)
            .await?
            .ok_or_else(|| ClientError::Response("azure boards answered with an empty body".into()))
    }

    /// The decoded answer, or None for an empty one. `version` is None for the
    /// one endpoint that rejects the parameter.
    async fn send(
        &self,
        method: Method,
        url: &str,
        version: Option<&str>,
        body: Option<(&'static str, Value)>,
    ) -> Result<Option<Value>, ClientError> {
        let full_url = match version {
            Some(version) => {
                let separator = if url.contains('?') { '&' } else { '?' };
                format!("{url}{separator}api-version={version}")
            }
            None => url.to_string(),
        };
        let content_type = body.as_ref().map(|(content_type, _)| *content_type);
        let body = body.map(|(_, value)| json_bytes(&value)).transpose()?;
        let request = request(
            method.clone(),
            full_url,
            "",
            &self.token,
            content_type,
            body,
        )?;
        let response = self.transport.send(request).await?;
        if !response.is_ok() {
            return Err(self.failed(&method, url, &response));
        }
        if response.body.is_empty() {
            return Ok(None);
        }
        response.json().map(Some)
    }

    // Azure's `message` says why a field update was rejected.
    fn failed(&self, method: &Method, url: &str, response: &Response) -> ClientError {
        let body: Value = response.json().unwrap_or_default();
        let detail = body["message"]
            .as_str()
            .filter(|m| !m.is_empty())
            .map(|m| format!(": {m}"))
            .unwrap_or_default();
        let path = url.strip_prefix(&self.org_url).unwrap_or(url);
        ClientError::Status {
            status: response.status,
            message: format!(
                "azure boards {method} {path} -> {}{detail}",
                response.status
            ),
        }
    }

    async fn get(&self, url: &str) -> Result<Value, ClientError> {
        self.call(Method::GET, url, Some(API_VERSION), None).await
    }

    fn project_base(&self, project: &str) -> String {
        format!("{}/{}", self.org_url, encode_component(project))
    }

    fn work_item_url(&self, id: i64) -> String {
        format!("{}/_apis/wit/workitems/{id}", self.org_url)
    }

    // Neither part can hold a newline, so two keys can't collide.
    fn viewer_key(&self) -> String {
        format!("{}\n{}", self.org_url, self.token)
    }

    /// The signed-in user, cached per org and token. The org-scoped
    /// connectionData endpoint rejects an api-version.
    pub async fn viewer(&self) -> Result<BoardsViewer, ClientError> {
        let key = self.viewer_key();
        let cached = VIEWERS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .cloned();
        if let Some(viewer) = cached {
            return Ok(viewer);
        }
        let url = format!("{}/_apis/connectionData", self.org_url);
        let data = self.call(Method::GET, &url, None, None).await?;
        let user = &data["authenticatedUser"];
        if user["id"].as_str().is_none_or(str::is_empty) {
            return Err(ClientError::Response(
                "azure connectionData returned no authenticated user".into(),
            ));
        }
        let login = string(&user["providerDisplayName"]);
        let account = string(&user["properties"]["Account"]["$value"]);
        let unique_name = if account.is_empty() {
            login.clone()
        } else {
            account
        };
        let viewer = BoardsViewer { login, unique_name };
        VIEWERS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, viewer.clone());
        Ok(viewer)
    }

    /// The types a project's process offers for filing. Hidden types (Shared
    /// Steps and the like) and disabled ones aren't filed by hand.
    pub async fn work_item_types(&self, project: &str) -> Result<Vec<String>, ClientError> {
        let base = self.project_base(project);
        let types_url = format!("{base}/_apis/wit/workitemtypes");
        let categories_url = format!("{base}/_apis/wit/workitemtypecategories");
        let (types, categories) = try_join(self.get(&types_url), self.get(&categories_url)).await?;
        let hidden: HashSet<&str> = items(&categories["value"])
            .filter(|c| c["referenceName"] == "Microsoft.HiddenCategory")
            .flat_map(|c| items(&c["workItemTypes"]))
            .filter_map(|t| t["name"].as_str())
            .collect();
        Ok(items(&types["value"])
            .filter(|t| t["isDisabled"] != true)
            .filter_map(|t| t["name"].as_str())
            .filter(|name| !name.is_empty() && !hidden.contains(name))
            .map(str::to_string)
            .collect())
    }

    /// The states a work item type allows in a project, cached briefly.
    pub async fn type_states(
        &self,
        project: &str,
        item_type: &str,
    ) -> Result<Vec<BoardsState>, ClientError> {
        let key = format!("{}\n{project}\n{item_type}", self.org_url);
        let cached = STATES_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .filter(|(_, at)| at.elapsed() < STATES_CACHE_TTL)
            .map(|(states, _)| states.clone());
        if let Some(states) = cached {
            return Ok(states);
        }
        let url = format!(
            "{}/_apis/wit/workitemtypes/{}/states",
            self.project_base(project),
            encode_component(item_type)
        );
        let data = self.get(&url).await?;
        let states: Vec<BoardsState> = items(&data["value"])
            .filter_map(|s| {
                Some(BoardsState {
                    name: s["name"].as_str().filter(|n| !n.is_empty())?.to_string(),
                    category: map_state_category(s["category"].as_str()),
                })
            })
            .collect();
        STATES_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, (states.clone(), Instant::now()));
        Ok(states)
    }

    // The states, or none when they fail to load: one bad lookup shouldn't
    // fail a list or a detail view.
    async fn states_or_warn(&self, project: &str, item_type: &str) -> Option<Vec<BoardsState>> {
        self.type_states(project, item_type)
            .await
            .inspect_err(|error| {
                tracing::warn!("[azure-boards] could not load states for {item_type}: {error}");
            })
            .ok()
    }

    // Each item's category, looking up each (project, type) pair once.
    async fn categories(&self, rows: &[Value]) -> Vec<BoardsStateCategory> {
        let pair = |item: &Value| {
            (
                string(field(item, "System.TeamProject")),
                string(field(item, "System.WorkItemType")),
            )
        };
        let pairs: HashSet<(String, String)> = rows
            .iter()
            .map(pair)
            .filter(|(project, item_type)| !project.is_empty() && !item_type.is_empty())
            .collect();
        let states: HashMap<(String, String), Vec<BoardsState>> =
            join_all(pairs.into_iter().map(|key| async move {
                let states = self.states_or_warn(&key.0, &key.1).await?;
                Some((key, states))
            }))
            .await
            .into_iter()
            .flatten()
            .collect();
        rows.iter()
            .map(|item| {
                let state = field(item, "System.State").as_str().unwrap_or_default();
                category_in(states.get(&pair(item)), state)
            })
            .collect()
    }

    fn to_summary(&self, item: &Value, category: BoardsStateCategory) -> IssueSummary {
        let id = id_of(item).unwrap_or_default();
        let project = string(field(item, "System.TeamProject"));
        let state = if category == BoardsStateCategory::Done {
            "closed"
        } else {
            "open"
        };
        IssueSummary {
            provider: IssueProvider::Azure,
            source_key: project.clone(),
            source_label: project.clone(),
            external_id: id.to_string(),
            display_id: format!("#{id}"),
            title: string(field(item, "System.Title")),
            url: format!("{}/_workitems/edit/{id}", self.project_base(&project)),
            state: state.into(),
            author: string(&field(item, "System.CreatedBy")["displayName"]),
            assignees: field(item, "System.AssignedTo")["displayName"]
                .as_str()
                .filter(|name| !name.is_empty())
                .map(str::to_string)
                .into_iter()
                .collect(),
            labels: labels(field(item, "System.Tags")),
            created_at: string(field(item, "System.CreatedDate")),
            updated_at: string(field(item, "System.ChangedDate")),
            comment_count: field(item, "System.CommentCount").as_i64().unwrap_or(0),
            status_name: Some(string(field(item, "System.State"))),
            status_category: Some(category.as_str().into()),
            issue_type: Some(string(field(item, "System.WorkItemType"))),
        }
    }

    async fn summaries(&self, rows: &[Value]) -> Vec<IssueSummary> {
        let categories = self.categories(rows).await;
        rows.iter()
            .zip(categories)
            .map(|(item, category)| self.to_summary(item, category))
            .collect()
    }

    /// Work items by id as list rows, in the order given. Deleted ones are skipped.
    pub async fn work_items(&self, ids: &[i64]) -> Result<Vec<IssueSummary>, ClientError> {
        let mut seen = HashSet::new();
        let unique: Vec<i64> = ids.iter().copied().filter(|id| seen.insert(*id)).collect();
        let url = format!("{}/_apis/wit/workitemsbatch", self.org_url);
        let mut by_id = HashMap::new();
        for batch in unique.chunks(BATCH_LIMIT) {
            // `omit` returns a deleted item as null instead of failing the batch.
            let body = json!({ "ids": batch, "fields": SUMMARY_FIELDS, "errorPolicy": "omit" });
            let mut data = self
                .call(Method::POST, &url, Some(API_VERSION), Some((JSON, body)))
                .await?;
            if let Value::Array(rows) = data["value"].take() {
                by_id.extend(rows.into_iter().filter_map(|row| Some((id_of(&row)?, row))));
            }
        }
        let rows: Vec<Value> = unique.iter().filter_map(|id| by_id.remove(id)).collect();
        Ok(self.summaries(&rows).await)
    }

    /// Runs a WIQL query across the org and returns the first hits. A query
    /// that uses `@project` fails here, since no project is in scope.
    pub async fn query_wiql(&self, wiql: &str) -> Result<Vec<IssueSummary>, ClientError> {
        let url = format!("{}/_apis/wit/wiql?$top={LIST_LIMIT}", self.org_url);
        let body = Some((JSON, json!({ "query": wiql })));
        let data = self
            .call(Method::POST, &url, Some(API_VERSION), body)
            .await?;
        let ids: Vec<i64> = items(&data["workItems"]).filter_map(id_of).collect();
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        self.work_items(&ids).await
    }

    /// Open items assigned to the current user, most recently changed first.
    pub async fn assigned_to_me(&self) -> Result<Vec<IssueSummary>, ClientError> {
        self.query_wiql(&open_items_query("[System.AssignedTo] = @Me"))
            .await
    }

    /// Open items the current user created, most recently changed first.
    pub async fn created_by_me(&self) -> Result<Vec<IssueSummary>, ClientError> {
        self.query_wiql(&open_items_query("[System.CreatedBy] = @Me"))
            .await
    }

    /// Open items whose title contains `text`.
    pub async fn search_title(&self, text: &str) -> Result<Vec<IssueSummary>, ClientError> {
        let condition = format!("[System.Title] CONTAINS {}", wiql_string(text));
        self.query_wiql(&open_items_query(&condition)).await
    }

    /// One work item with its comments, its type's states and its links.
    pub async fn work_item_detail(&self, id: i64) -> Result<BoardsWorkItemDetail, ClientError> {
        let item = self
            .get(&format!("{}?$expand=relations", self.work_item_url(id)))
            .await?;
        let project = string(field(&item, "System.TeamProject"));
        let item_type = string(field(&item, "System.WorkItemType"));
        let (comments, states, relations) = futures_util::future::join3(
            self.comments(&project, id),
            // If the states fail to load, only changing the state is unavailable.
            self.states_or_warn(&project, &item_type),
            self.relations(&item),
        )
        .await;
        let (comments, total) = comments?;
        let category = category_in(
            states.as_ref(),
            field(&item, "System.State").as_str().unwrap_or_default(),
        );
        let filled = |f: BoardsBodyField| {
            field(&item, f.reference_name())
                .as_str()
                .is_some_and(|text| !text.is_empty())
        };
        // Bugs often leave Description empty. Edits go back to whichever field
        // the text came from.
        let body_field =
            if !filled(BoardsBodyField::Description) && filled(BoardsBodyField::ReproSteps) {
                BoardsBodyField::ReproSteps
            } else {
                BoardsBodyField::Description
            };
        let mut summary = self.to_summary(&item, category);
        summary.comment_count = total;
        let priority = match field(&item, "Microsoft.VSTS.Common.Priority") {
            Value::Null => None,
            Value::String(s) => Some(s.clone()),
            other => Some(other.to_string()),
        };
        Ok(BoardsWorkItemDetail {
            detail: IssueDetail {
                summary,
                body: html_to_markdown(
                    field(&item, body_field.reference_name())
                        .as_str()
                        .unwrap_or_default(),
                ),
                comments,
            },
            assignee: field(&item, "System.AssignedTo")["displayName"]
                .as_str()
                .map(str::to_string),
            priority,
            body_field,
            states: states.unwrap_or_default(),
            relations,
        })
    }

    // The item's links with each linked item's title, state and type. A failed
    // lookup still returns the links.
    async fn relations(&self, item: &Value) -> Vec<BoardsRelation> {
        let links = work_item_links(item);
        if links.is_empty() {
            return Vec::new();
        }
        let ids: Vec<i64> = links.iter().map(|(id, _)| *id).collect();
        let rows = self
            .work_items(&ids)
            .await
            .inspect_err(|error| {
                tracing::warn!("[azure-boards] could not load linked work items: {error}");
            })
            .unwrap_or_default();
        let by_id: HashMap<&str, &IssueSummary> =
            rows.iter().map(|r| (r.external_id.as_str(), r)).collect();
        links
            .into_iter()
            .map(|(id, relation)| {
                let row = by_id.get(id.to_string().as_str());
                let text = |value: Option<&String>| value.cloned().unwrap_or_default();
                BoardsRelation {
                    id,
                    relation,
                    title: text(row.map(|r| &r.title)),
                    state: text(row.and_then(|r| r.status_name.as_ref())),
                    item_type: text(row.and_then(|r| r.issue_type.as_ref())),
                    url: text(row.map(|r| &r.url)),
                }
            })
            .collect()
    }

    /// The item's state and the states its type allows, without a full load.
    pub async fn state_info(&self, id: i64) -> Result<BoardsStateInfo, ClientError> {
        let item = self
            .get(&format!(
                "{}?fields=System.State,System.TeamProject,System.WorkItemType",
                self.work_item_url(id)
            ))
            .await?;
        let states = self
            .type_states(
                &string(field(&item, "System.TeamProject")),
                &string(field(&item, "System.WorkItemType")),
            )
            .await?;
        Ok(BoardsStateInfo {
            state: string(field(&item, "System.State")),
            states,
        })
    }

    /// Up to the first 200 comments, oldest first, and the item's total count.
    async fn comments(
        &self,
        project: &str,
        id: i64,
    ) -> Result<(Vec<IssueComment>, i64), ClientError> {
        let url = format!(
            "{}/_apis/wit/workItems/{id}/comments?$top=200&order=asc",
            self.project_base(project)
        );
        let data = self
            .call(Method::GET, &url, Some(COMMENTS_API_VERSION), None)
            .await?;
        let comments: Vec<IssueComment> = items(&data["comments"]).map(to_comment).collect();
        let total = data["totalCount"].as_i64().unwrap_or(comments.len() as i64);
        Ok((comments, total))
    }

    /// Creates a work item and returns it as a list row. A Bug's text goes in
    /// Repro Steps, where the built-in Bug form shows it.
    pub async fn create_work_item(
        &self,
        project: &str,
        item_type: &str,
        input: &NewWorkItem,
    ) -> Result<IssueSummary, ClientError> {
        let mut ops = vec![add("System.Title", input.title.as_str())];
        if let Some(description) = input.description.as_deref().filter(|d| !d.is_empty()) {
            let body_field = if item_type.eq_ignore_ascii_case("bug") {
                BoardsBodyField::ReproSteps
            } else {
                BoardsBodyField::Description
            };
            ops.push(add(body_field.reference_name(), text_to_html(description)));
        }
        if let Some(area) = input.area_path.as_deref().filter(|a| !a.is_empty()) {
            ops.push(add("System.AreaPath", area));
        }
        if !input.tags.is_empty() {
            ops.push(add("System.Tags", input.tags.join("; ")));
        }
        if let Some(parent) = input.parent {
            ops.push(json!({
                "op": "add",
                "path": "/relations/-",
                "value": {
                    "rel": "System.LinkTypes.Hierarchy-Reverse",
                    "url": self.work_item_url(parent),
                },
            }));
        }
        // Azure names the type in the path, after a literal `$`.
        let url = format!(
            "{}/_apis/wit/workitems/${}",
            self.project_base(project),
            encode_component(item_type)
        );
        let body = Some((JSON_PATCH, Value::Array(ops)));
        let created = self
            .call(Method::POST, &url, Some(API_VERSION), body)
            .await?;
        if id_of(&created).is_none() {
            return Err(ClientError::Response("azure created no work item".into()));
        }
        Ok(self.to_summary(
            &created,
            self.categories(std::slice::from_ref(&created)).await[0],
        ))
    }

    async fn patch(&self, id: i64, ops: Vec<Value>) -> Result<(), ClientError> {
        if ops.is_empty() {
            return Ok(());
        }
        let body = Some((JSON_PATCH, Value::Array(ops)));
        self.send(
            Method::PATCH,
            &self.work_item_url(id),
            Some(API_VERSION),
            body,
        )
        .await?;
        Ok(())
    }

    /// Updates fields. A `state` goes in the same patch, so a rejected change
    /// saves nothing rather than leaving the rest half applied.
    pub async fn update_fields(
        &self,
        id: i64,
        input: &BoardsFieldUpdate,
    ) -> Result<(), ClientError> {
        let mut ops = Vec::new();
        if let Some(state) = &input.state {
            ops.push(add("System.State", state.as_str()));
        }
        if let Some(title) = &input.title {
            ops.push(add("System.Title", title.as_str()));
        }
        for (body_field, text) in [
            (BoardsBodyField::Description, &input.description),
            (BoardsBodyField::ReproSteps, &input.repro_steps),
        ] {
            if let Some(text) = text {
                ops.push(add(body_field.reference_name(), text_to_html(text)));
            }
        }
        if let Some(tags) = &input.tags {
            ops.push(add("System.Tags", tags.join("; ")));
        }
        self.patch(id, ops).await
    }

    /// Adds a link to a page outside Azure. `comment` shows beside it.
    pub async fn add_hyperlink(
        &self,
        id: i64,
        url: &str,
        comment: &str,
    ) -> Result<(), ClientError> {
        let link = json!({
            "op": "add",
            "path": "/relations/-",
            "value": { "rel": "Hyperlink", "url": url, "attributes": { "comment": comment } },
        });
        self.patch(id, vec![link]).await
    }

    /// Moves the work item to a state its type allows.
    pub async fn set_state(&self, id: i64, state: &str) -> Result<(), ClientError> {
        self.patch(id, vec![add("System.State", state)]).await
    }

    /// Assigns by unique name, or unassigns when None.
    pub async fn assign(&self, id: i64, unique_name: Option<&str>) -> Result<(), ClientError> {
        let op = match unique_name {
            Some(name) => add("System.AssignedTo", name),
            None => json!({ "op": "remove", "path": "/fields/System.AssignedTo" }),
        };
        self.patch(id, vec![op]).await
    }

    /// Posts a plain-text comment and returns it as stored.
    pub async fn add_comment(&self, id: i64, text: &str) -> Result<IssueComment, ClientError> {
        // The comments endpoint is project-scoped and the caller only has the id.
        let item = self
            .get(&format!(
                "{}?fields=System.TeamProject",
                self.work_item_url(id)
            ))
            .await?;
        let project = string(field(&item, "System.TeamProject"));
        let url = format!(
            "{}/_apis/wit/workItems/{id}/comments",
            self.project_base(&project)
        );
        let body = Some((JSON, json!({ "text": text_to_html(text) })));
        let comment = self
            .call(Method::POST, &url, Some(COMMENTS_API_VERSION), body)
            .await?;
        Ok(to_comment(&comment))
    }
}

fn to_comment(comment: &Value) -> IssueComment {
    IssueComment {
        author: string(&comment["createdBy"]["displayName"]),
        body: html_to_markdown(comment["text"].as_str().unwrap_or_default()),
        created_at: string(&comment["createdDate"]),
    }
}

/// A client for the configured credentials, or None when they are incomplete
/// or the org URL isn't Azure's.
pub fn boards_client_from_config(
    token: Option<&str>,
    org_url: Option<&str>,
) -> Option<AzureBoardsClient> {
    let token = token.filter(|t| !t.is_empty())?;
    AzureBoardsClient::new(token, org_url?).ok()
}
