//! The JIRA client and its document format (ADF).
//!
//! An issue is addressed by its key ("PROJ-45"). Auth is HTTP Basic with the
//! account email and an API token.

pub mod adf;
#[cfg(test)]
mod tests;
pub mod types;

use std::sync::Arc;

use futures_util::future::try_join3;
use reqwest::Method;
use serde_json::{Map, Value, json};

use self::adf::{adf_to_markdown, text_to_adf};
use self::types::*;
pub use crate::rest::{ClientError, Request, Response, Transport};
use crate::rest::{
    default_transport, encode_component, is_allowed_base_url, items, json_bytes, request, string,
};
use crate::types::issues::{IssueComment, IssueDetail, IssueLabel, IssueProvider, IssueSummary};

/// Fields fetched for a list row; detail adds the description and links.
const SUMMARY_FIELDS: &str =
    "summary,status,labels,assignee,reporter,issuetype,priority,created,updated,project";
const DETAIL_EXTRA_FIELDS: &str = "description,issuelinks";

/// True for an https JIRA Cloud site URL. The API token is sent to this host on
/// every request, and the URL is typed by the user. Custom domains aren't
/// supported.
pub fn is_allowed_jira_base_url(base_url: &str) -> bool {
    is_allowed_base_url(base_url, |host| host.ends_with(".atlassian.net"))
}

/// An id Atlassian may send as a string or a number.
fn id_string(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_string)
}

fn status_category(key: &Value) -> JiraStatusCategory {
    match key.as_str() {
        Some("done") => JiraStatusCategory::Done,
        Some("indeterminate") => JiraStatusCategory::InProgress,
        _ => JiraStatusCategory::Todo,
    }
}

fn to_comment(comment: &Value) -> IssueComment {
    IssueComment {
        author: string(&comment["author"]["displayName"]),
        body: adf_to_markdown(&comment["body"]),
        created_at: string(&comment["created"]),
    }
}

fn to_user(user: &Value) -> JiraUser {
    JiraUser {
        account_id: string(&user["accountId"]),
        display_name: string(&user["displayName"]),
        email: user["emailAddress"].as_str().map(str::to_string),
    }
}

/// Editable fields; only the ones given are sent.
#[derive(Debug, Clone, Default)]
pub struct JiraFieldUpdate {
    pub summary: Option<String>,
    /// Plain text.
    pub description: Option<String>,
    /// Replaces the full set.
    pub labels: Option<Vec<String>>,
}

#[derive(Debug, Clone)]
pub struct NewJiraIssue {
    pub project_key: String,
    pub summary: String,
    /// Plain text.
    pub description: Option<String>,
    /// The type's name, such as "Task" or "Bug".
    pub issue_type_name: String,
}

pub struct JiraClient {
    base_url: String,
    email: String,
    token: String,
    transport: Arc<dyn Transport>,
}

impl JiraClient {
    /// Fails for a base URL the API token must not be sent to.
    pub fn new(
        base_url: &str,
        email: impl Into<String>,
        token: impl Into<String>,
    ) -> Result<Self, ClientError> {
        Self::with_transport(base_url, email, token, default_transport())
    }

    pub fn with_transport(
        base_url: &str,
        email: impl Into<String>,
        token: impl Into<String>,
        transport: Arc<dyn Transport>,
    ) -> Result<Self, ClientError> {
        if !is_allowed_jira_base_url(base_url) {
            return Err(ClientError::BaseUrl(
                "not an https JIRA Cloud site URL".into(),
            ));
        }
        Ok(Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            email: email.into(),
            token: token.into(),
            transport,
        })
    }

    /// The decoded answer, or null for an empty one (204).
    async fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, ClientError> {
        let url = format!("{}/rest/api/3{path}", self.base_url);
        let content_type = body.as_ref().map(|_| "application/json");
        let body = body.as_ref().map(json_bytes).transpose()?;
        let request = request(
            method.clone(),
            url,
            &self.email,
            &self.token,
            content_type,
            body,
        )?;
        let response = self.transport.send(request).await?;
        if !response.is_ok() {
            return Err(failed(&method, path, &response));
        }
        if response.body.is_empty() {
            return Ok(Value::Null);
        }
        response.json()
    }

    async fn get(&self, path: &str) -> Result<Value, ClientError> {
        match self.send(Method::GET, path, None).await? {
            Value::Null => Err(ClientError::Response(format!("jira GET {path} was empty"))),
            value => Ok(value),
        }
    }

    fn browse_url(&self, key: &str) -> String {
        format!("{}/browse/{key}", self.base_url)
    }

    pub async fn myself(&self) -> Result<JiraViewer, ClientError> {
        let me = self.get("/myself").await?;
        Ok(JiraViewer {
            login: string(&me["displayName"]),
            account_id: string(&me["accountId"]),
        })
    }

    fn to_summary(&self, issue: &Value) -> IssueSummary {
        let fields = &issue["fields"];
        let key = string(&issue["key"]);
        let project_key = fields["project"]["key"]
            .as_str()
            .map_or_else(|| project_of_key(&key).to_string(), str::to_string);
        let category = status_category(&fields["status"]["statusCategory"]["key"]);
        let state = if category == JiraStatusCategory::Done {
            "closed"
        } else {
            "open"
        };
        IssueSummary {
            provider: IssueProvider::Jira,
            source_label: fields["project"]["name"]
                .as_str()
                .unwrap_or(&project_key)
                .to_string(),
            source_key: project_key,
            external_id: key.clone(),
            display_id: key.clone(),
            title: string(&fields["summary"]),
            url: self.browse_url(&key),
            state: state.into(),
            author: string(&fields["reporter"]["displayName"]),
            assignees: fields["assignee"]["displayName"]
                .as_str()
                .filter(|name| !name.is_empty())
                .map(str::to_string)
                .into_iter()
                .collect(),
            labels: items(&fields["labels"])
                .filter_map(Value::as_str)
                .map(|name| IssueLabel {
                    name: name.to_string(),
                    color: None,
                })
                .collect(),
            created_at: string(&fields["created"]),
            updated_at: string(&fields["updated"]),
            // List queries don't fetch comments; the detail view counts them.
            comment_count: 0,
            status_name: Some(string(&fields["status"]["name"])),
            status_category: Some(category.as_str().into()),
            issue_type: Some(string(&fields["issuetype"]["name"])),
        }
    }

    fn to_linked_issues(&self, links: &Value) -> Vec<JiraLinkedIssue> {
        items(links)
            .filter_map(|link| {
                let (linked, direction) = match &link["inwardIssue"] {
                    Value::Null => (&link["outwardIssue"], "outward"),
                    inward => (inward, "inward"),
                };
                let key = linked["key"].as_str()?.to_string();
                let fields = &linked["fields"];
                Some(JiraLinkedIssue {
                    summary: string(&fields["summary"]),
                    status_name: string(&fields["status"]["name"]),
                    status_category: status_category(&fields["status"]["statusCategory"]["key"]),
                    link_type: string(&link["type"][direction]),
                    issue_type: string(&fields["issuetype"]["name"]),
                    url: self.browse_url(&key),
                    key,
                })
            })
            .collect()
    }

    /// Runs a JQL query, returning at most `max_results` issues (default 50).
    pub async fn search_issues(
        &self,
        jql: &str,
        max_results: Option<u32>,
    ) -> Result<Vec<IssueSummary>, ClientError> {
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("jql", jql)
            .append_pair("maxResults", &max_results.unwrap_or(50).to_string())
            .append_pair("fields", SUMMARY_FIELDS)
            .finish();
        let data = self.get(&format!("/search/jql?{query}")).await?;
        Ok(items(&data["issues"]).map(|i| self.to_summary(i)).collect())
    }

    /// Up to 20 open issues assigned to the current user, most recent first.
    pub async fn assigned_to_me(&self) -> Result<Vec<IssueSummary>, ClientError> {
        self.search_issues(
            "assignee = currentUser() AND statusCategory != Done ORDER BY updated DESC",
            Some(20),
        )
        .await
    }

    /// Up to 50 issues assigned to the current user in an in-progress status,
    /// most recent first.
    pub async fn in_progress_assigned_to_me(&self) -> Result<Vec<IssueSummary>, ClientError> {
        self.search_issues(
            "assignee = currentUser() AND statusCategory = \"In Progress\" ORDER BY updated DESC",
            None,
        )
        .await
    }

    /// Up to 20 open issues the current user reported. "Created by me" means
    /// reporter, which the detail view shows and which defaults to the creator.
    pub async fn created_by_me(&self) -> Result<Vec<IssueSummary>, ClientError> {
        self.search_issues(
            "reporter = currentUser() AND statusCategory != Done ORDER BY updated DESC",
            Some(20),
        )
        .await
    }

    pub async fn issue_detail(&self, key: &str) -> Result<JiraIssueDetail, ClientError> {
        let path = format!(
            "/issue/{}?fields={SUMMARY_FIELDS},{DETAIL_EXTRA_FIELDS}",
            encode_component(key)
        );
        let (issue, comments, transitions) =
            try_join3(self.get(&path), self.comments(key), self.transitions(key)).await?;
        let fields = &issue["fields"];
        let mut summary = self.to_summary(&issue);
        summary.comment_count = comments.len() as i64;
        let text = |value: &Value| value.as_str().map(str::to_string);
        Ok(JiraIssueDetail {
            detail: IssueDetail {
                summary,
                body: adf_to_markdown(&fields["description"]),
                comments,
            },
            reporter: string(&fields["reporter"]["displayName"]),
            assignee: text(&fields["assignee"]["displayName"]),
            assignee_account_id: text(&fields["assignee"]["accountId"]),
            priority: text(&fields["priority"]["name"]),
            linked_issues: self.to_linked_issues(&fields["issuelinks"]),
            transitions,
        })
    }

    async fn comments(&self, key: &str) -> Result<Vec<IssueComment>, ClientError> {
        let data = self
            .get(&format!(
                "/issue/{}/comment?maxResults=100&orderBy=created",
                encode_component(key)
            ))
            .await?;
        Ok(items(&data["comments"]).map(to_comment).collect())
    }

    pub async fn transitions(&self, key: &str) -> Result<Vec<JiraTransition>, ClientError> {
        let data = self
            .get(&format!("/issue/{}/transitions", encode_component(key)))
            .await?;
        Ok(items(&data["transitions"])
            .map(|t| JiraTransition {
                id: id_string(&t["id"]),
                name: string(&t["name"]),
                to_status_name: string(&t["to"]["name"]),
                to_status_category: status_category(&t["to"]["statusCategory"]["key"]),
            })
            .collect())
    }

    /// Changes the status by applying a workflow transition.
    pub async fn transition_issue(
        &self,
        key: &str,
        transition_id: &str,
    ) -> Result<(), ClientError> {
        let path = format!("/issue/{}/transitions", encode_component(key));
        let body = json!({ "transition": { "id": transition_id } });
        self.send(Method::POST, &path, Some(body)).await?;
        Ok(())
    }

    /// Assigns the issue, or unassigns it when `account_id` is None.
    pub async fn assign(&self, key: &str, account_id: Option<&str>) -> Result<(), ClientError> {
        let path = format!("/issue/{}/assignee", encode_component(key));
        let body = json!({ "accountId": account_id });
        self.send(Method::PUT, &path, Some(body)).await?;
        Ok(())
    }

    pub async fn update_fields(
        &self,
        key: &str,
        input: &JiraFieldUpdate,
    ) -> Result<(), ClientError> {
        let mut fields = Map::new();
        if let Some(summary) = &input.summary {
            fields.insert("summary".into(), json!(summary));
        }
        if let Some(description) = &input.description {
            fields.insert("description".into(), text_to_adf(description));
        }
        if let Some(labels) = &input.labels {
            fields.insert("labels".into(), json!(labels));
        }
        if fields.is_empty() {
            return Ok(());
        }
        let path = format!("/issue/{}", encode_component(key));
        self.send(Method::PUT, &path, Some(json!({ "fields": fields })))
            .await?;
        Ok(())
    }

    /// Posts a plain-text comment and returns it as stored.
    pub async fn add_comment(&self, key: &str, text: &str) -> Result<IssueComment, ClientError> {
        let path = format!("/issue/{}/comment", encode_component(key));
        let body = json!({ "body": text_to_adf(text) });
        let comment = self.send(Method::POST, &path, Some(body)).await?;
        Ok(to_comment(&comment))
    }

    /// Files an issue. Once JIRA has answered with a key this never fails: a
    /// caller told of an error would retry and file a second one.
    pub async fn create_issue(&self, input: &NewJiraIssue) -> Result<IssueSummary, ClientError> {
        let mut fields = json!({
            "project": { "key": input.project_key },
            "summary": input.summary,
            "issuetype": { "name": input.issue_type_name },
        });
        if let Some(description) = input.description.as_deref().filter(|d| !d.is_empty()) {
            fields["description"] = text_to_adf(description);
        }
        let created = self
            .send(Method::POST, "/issue", Some(json!({ "fields": fields })))
            .await?;
        let key = created["key"]
            .as_str()
            .ok_or_else(|| ClientError::Response("jira create returned no issue key".into()))?;
        Ok(match self.issue_summary_by_key(key).await {
            Ok(summary) => summary,
            Err(_) => self.to_summary(&json!({
                "key": key,
                "fields": {
                    "summary": input.summary,
                    "project": { "key": input.project_key },
                    "issuetype": { "name": input.issue_type_name },
                },
            })),
        })
    }

    pub async fn issue_summary_by_key(&self, key: &str) -> Result<IssueSummary, ClientError> {
        let issue = self
            .get(&format!(
                "/issue/{}?fields={SUMMARY_FIELDS}",
                encode_component(key)
            ))
            .await?;
        Ok(self.to_summary(&issue))
    }

    pub async fn list_projects(&self) -> Result<Vec<JiraProject>, ClientError> {
        let data = self
            .get("/project/search?maxResults=100&orderBy=name")
            .await?;
        Ok(items(&data["values"])
            .map(|p| JiraProject {
                id: id_string(&p["id"]),
                key: string(&p["key"]),
                name: string(if p["name"].is_null() {
                    &p["key"]
                } else {
                    &p["name"]
                }),
            })
            .collect())
    }

    pub async fn project_issue_types(
        &self,
        project_key: &str,
    ) -> Result<Vec<JiraIssueType>, ClientError> {
        let project = self
            .get(&format!("/project/{}", encode_component(project_key)))
            .await?;
        Ok(items(&project["issueTypes"])
            .map(|t| JiraIssueType {
                id: id_string(&t["id"]),
                name: string(&t["name"]),
                subtask: t["subtask"].as_bool().unwrap_or(false),
            })
            .collect())
    }

    /// Users who can be assigned to the issue and match `query`.
    pub async fn search_assignable_users(
        &self,
        key: &str,
        query: &str,
    ) -> Result<Vec<JiraUser>, ClientError> {
        let params = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("issueKey", key)
            .append_pair("query", query)
            .append_pair("maxResults", "20")
            .finish();
        let data = self
            .get(&format!("/user/assignable/search?{params}"))
            .await?;
        Ok(items(&data).map(to_user).collect())
    }
}

// "PROJ-45" belongs to "PROJ".
fn project_of_key(key: &str) -> &str {
    match key.rsplit_once('-') {
        Some((project, number))
            if !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()) =>
        {
            project
        }
        _ => key,
    }
}

// JIRA's own messages say why a write was refused (an unknown field, say).
fn failed(method: &Method, path: &str, response: &Response) -> ClientError {
    let body: Value = response.json().unwrap_or_default();
    let messages: Vec<&str> = items(&body["errorMessages"])
        .chain(body["errors"].as_object().into_iter().flat_map(Map::values))
        .filter_map(Value::as_str)
        .collect();
    let detail = if messages.is_empty() {
        String::new()
    } else {
        format!(": {}", messages.join("; "))
    };
    ClientError::Status {
        status: response.status,
        message: format!("jira {method} {path} -> {}{detail}", response.status),
    }
}

/// A client for the configured credentials, or None when they are incomplete
/// or the base URL isn't a JIRA Cloud site.
pub fn jira_client_from_config(
    base_url: Option<&str>,
    email: Option<&str>,
    token: Option<&str>,
) -> Option<JiraClient> {
    let non_empty = |value: Option<&str>| value.filter(|v| !v.is_empty()).map(str::to_string);
    JiraClient::new(&non_empty(base_url)?, non_empty(email)?, non_empty(token)?).ok()
}
