//! The Azure DevOps pull-request client.
//!
//! A PR is addressed by project, repository (its name works as the id) and
//! pull-request id. The organization is fixed by the configured org URL.

pub mod api_types;
pub mod diff;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, NaiveDate, NaiveTime};
use futures_util::future::{try_join, try_join3};
use reqwest::Method;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use self::api_types::*;
use self::diff::build_patch;
use crate::github::PrFilesAtHead;
pub use crate::rest::{ClientError, Request, Response, Transport};
use crate::rest::{default_transport, encode_component, is_allowed_base_url, json_bytes, request};
use crate::types::pr::{
    AllPrFiles, CheckItem, ChecksSummary, CommitsSince, DiffSide, NewComment, PrDetail, PrFile,
    PrHead, PrStatus, ReviewComment, ReviewDecision, ReviewThread, Reviewer, ReviewerState, Viewer,
    ViewerReview, is_commit_sha,
};

const API_VERSION: &str = "7.1";
// policy/evaluations only exists under a preview version and answers 400 on 7.1.
const POLICY_API_VERSION: &str = "7.1-preview.1";
// Code search is a separate service, still preview-only.
const SEARCH_API_VERSION: &str = "7.1-preview.1";
// The "Build" policy type, by id because its display name is localized.
const BUILD_POLICY_TYPE_ID: &str = "0609b952-1397-4640-95ec-e00a01b2c241";

const COMMENT_TYPE_TEXT: i64 = 1;
const THREAD_STATUS_ACTIVE: i64 = 1;
const THREAD_STATUS_FIXED: i64 = 2;

/// Pages of 2,000 changed files `pr_files` reads before giving up.
const MAX_CHANGE_PAGES: usize = 5;

/// How many of a PR's commits `commits_since` reads, newest first.
const COMMITS_PAGE: usize = 500;

// Every per-file diff needs the PR's base and head commits, so they are kept
// briefly rather than re-read once per file.
const COMMIT_CACHE_TTL: Duration = Duration::from_secs(60);
type CommitCache = HashMap<String, (String, String, Instant)>;
static COMMIT_CACHE: LazyLock<Mutex<CommitCache>> = LazyLock::new(Mutex::default);

// The user's identity id is fixed for a PAT and org. The key holds both, so a
// changed one is looked up again.
static VIEWER_IDS: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(Mutex::default);

/// True when `org_url` is an https Azure DevOps organization URL. The PAT is
/// sent to this host on every request, and the URL is typed by the user.
pub fn is_allowed_azure_org_url(org_url: &str) -> bool {
    is_allowed_base_url(org_url, |host| {
        ["dev.azure.com", "visualstudio.com"].iter().any(|allowed| {
            host == *allowed
                || host
                    .strip_suffix(allowed)
                    .is_some_and(|rest| rest.ends_with('.'))
        })
    })
}

/// The organization named by an org URL: the first path segment of
/// `dev.azure.com/{org}`, or the subdomain of `{org}.visualstudio.com`. The
/// poller compares it with the org it reads from a repo's clone URL.
pub fn org_from_org_url(org_url: &str) -> String {
    let Ok(url) = url::Url::parse(org_url) else {
        return org_url
            .split('/')
            .rfind(|s| !s.is_empty())
            .unwrap_or_default()
            .to_string();
    };
    if let Some(host) = url.host_str().filter(|h| h.ends_with(".visualstudio.com")) {
        return host.split('.').next().unwrap_or_default().to_string();
    }
    url.path()
        .split('/')
        .find(|s| !s.is_empty())
        .unwrap_or_default()
        .to_string()
}

/// One pull request within the configured org.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AzureRef {
    pub project: String,
    pub repo: String,
    pub pr_id: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AzurePrSummary {
    pub pr_id: i64,
    pub title: String,
    pub url: String,
    pub org: String,
    pub project: String,
    pub repo: String,
    pub author: String,
    pub draft: bool,
    pub status: String,
    pub created_at: String,
}

/// The mergeable vocabulary both providers map onto.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Mergeable {
    Mergeable,
    Conflicting,
    Unknown,
}

impl Mergeable {
    fn from_merge_status(status: Option<&str>) -> Self {
        match status {
            Some("succeeded") => Self::Mergeable,
            Some("conflicts" | "rejectedByPolicy") => Self::Conflicting,
            _ => Self::Unknown,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mergeable => "MERGEABLE",
            Self::Conflicting => "CONFLICTING",
            Self::Unknown => "UNKNOWN",
        }
    }
}

/// A branch's PR, shaped for the workspace poller's cache row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AzureBranchPr {
    pub number: i64,
    pub url: String,
    pub draft: bool,
    /// The branch the PR merges from; `fork:branch` for a fork's.
    pub head_branch: String,
    /// When the PR was completed or abandoned; None while it is active.
    pub closed_at: Option<String>,
    /// "open", "closed" or "merged".
    pub state: String,
    /// The source commit the PR last merged from; None when Azure leaves it out.
    pub head_sha: Option<String>,
    pub mergeable: Mergeable,
    pub review_decision: ReviewDecision,
    /// Policy evaluations are addressed by it; empty when absent.
    pub project_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirEntry {
    pub path: String,
    /// "dir" or "file".
    #[serde(rename = "type")]
    pub kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeHit {
    pub path: String,
}

fn map_change_type(change_type: &str) -> &'static str {
    let t = change_type.to_lowercase();
    if t.contains("delete") {
        "removed"
    } else if t.contains("rename") {
        "renamed"
    } else if t.contains("add") {
        "added"
    } else {
        "modified"
    }
}

// "Rejected" and "waiting for author" both block the merge on the author.
fn map_reviewer_vote(vote: i64) -> ReviewerState {
    match vote {
        10 | 5 => ReviewerState::Approved,
        -10 | -5 => ReviewerState::ChangesRequested,
        _ => ReviewerState::Pending,
    }
}

/// Azure has no login, so the display name fills `login`. A reviewer with no
/// vote is the closest thing to "review requested".
pub fn map_reviewer(reviewer: &AzureReviewer) -> Reviewer {
    let vote = reviewer.vote.unwrap_or(0);
    Reviewer {
        login: reviewer.display_name.clone().unwrap_or_default(),
        state: map_reviewer_vote(vote),
        is_requested: vote == 0,
        is_team: reviewer.is_container.unwrap_or(false),
        trusted: Some(true),
        previous_state: None,
    }
}

/// One verdict from the reviewers' votes; a blocking vote outranks an approval.
pub fn summarize_review_decision(reviewers: &[AzureReviewer]) -> ReviewDecision {
    let states: Vec<_> = reviewers
        .iter()
        .map(|r| map_reviewer_vote(r.vote.unwrap_or(0)))
        .collect();
    if states.contains(&ReviewerState::ChangesRequested) {
        ReviewDecision::ChangesRequested
    } else if states.contains(&ReviewerState::Approved) {
        ReviewDecision::Approved
    } else {
        ReviewDecision::ReviewRequired
    }
}

// A build policy, or a status policy waiting on an external service.
fn is_ci_policy(evaluation: &AzurePolicyEvaluation) -> bool {
    let Some(config) = &evaluation.configuration else {
        return false;
    };
    config.policy_type.as_ref().and_then(|t| t.id.as_deref()) == Some(BUILD_POLICY_TYPE_ID)
        || config
            .settings
            .as_ref()
            .and_then(|s| s.status_name.as_deref())
            .is_some_and(|name| !name.is_empty())
}

/// A policy evaluation as a check, or None when the policy doesn't apply.
pub fn map_policy_evaluation(evaluation: &AzurePolicyEvaluation) -> Option<CheckItem> {
    let (status, conclusion) = match evaluation.status.as_deref() {
        Some("notApplicable") => return None,
        Some("approved") => ("COMPLETED", Some("SUCCESS")),
        Some("rejected") => ("COMPLETED", Some("FAILURE")),
        _ => ("IN_PROGRESS", None),
    };
    let name = evaluation
        .configuration
        .as_ref()
        .and_then(|c| c.policy_type.as_ref())
        .and_then(|t| t.display_name.clone().or_else(|| t.id.clone()))
        .unwrap_or_else(|| "policy".into());
    Some(CheckItem {
        name,
        status: status.into(),
        conclusion: conclusion.map(Into::into),
        url: None,
        check_run_id: None,
    })
}

// Azure's UI files every status but the open ones under "resolved". A thread
// with no status is a plain comment.
fn is_resolved_status(status: Option<&str>) -> bool {
    status.is_some_and(|s| !["active", "pending", "unknown"].contains(&s))
}

struct Anchor {
    line: Option<i64>,
    start_line: Option<i64>,
    start_side: Option<DiffSide>,
    side: DiffSide,
}

// The right side wins when both are set, which is where Azure draws the thread.
fn thread_anchor(context: Option<&AzureThreadContext>) -> Anchor {
    let line = |p: &Option<AzureFilePosition>| p.as_ref().and_then(|p| p.line);
    let (side, start, end) = match context {
        Some(c) if line(&c.right_file_start).is_some() => (
            DiffSide::Right,
            line(&c.right_file_start),
            line(&c.right_file_end),
        ),
        Some(c) => (
            DiffSide::Left,
            line(&c.left_file_start),
            line(&c.left_file_end),
        ),
        None => (DiffSide::Left, None, None),
    };
    let Some(start) = start else {
        return Anchor {
            line: None,
            start_line: None,
            start_side: None,
            side: DiffSide::Right,
        };
    };
    let end = end.unwrap_or(start);
    let is_range = start < end;
    Anchor {
        line: Some(end),
        start_line: is_range.then_some(start),
        start_side: is_range.then_some(side),
        side,
    }
}

fn branch_name(reference: Option<&str>) -> String {
    let reference = reference.unwrap_or_default();
    reference
        .strip_prefix("refs/heads/")
        .unwrap_or(reference)
        .to_string()
}

fn without_leading_slash(path: &str) -> &str {
    path.strip_prefix('/').unwrap_or(path)
}

fn commit_id(commit: &Option<AzureCommitRef>) -> Option<String> {
    commit.as_ref().and_then(|c| c.commit_id.clone())
}

fn project_of(pr: &AzurePullRequest) -> Option<&AzureProject> {
    pr.repository.as_ref().and_then(|r| r.project.as_ref())
}

// Milliseconds since the epoch, for ordering votes against pushes.
fn parse_time(value: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(value)
        .map(|t| t.timestamp_millis())
        .ok()
        .or_else(|| {
            let date: NaiveDate = value.parse().ok()?;
            Some(date.and_time(NaiveTime::MIN).and_utc().timestamp_millis())
        })
}

// The `$value` of a system thread's property.
fn property<'a>(thread: &'a AzureThread, name: &str) -> Option<&'a Value> {
    thread.properties.as_ref()?.get(name)?.get("$value")
}

// Azure writes a vote as a number or a string; 0 is a vote that was reset.
fn is_reset_vote(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Number(n)) => n.as_f64() == Some(0.0),
        Some(Value::String(s)) => {
            let s = s.trim();
            s.is_empty() || s.parse() == Ok(0.0)
        }
        Some(Value::Null) | Some(Value::Bool(false)) => true,
        _ => false,
    }
}

pub struct AzureDevOpsClient {
    token: String,
    org_url: String,
    org: String,
    transport: Arc<dyn Transport>,
}

impl AzureDevOpsClient {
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
        let org_url = org_url.trim_end_matches('/').to_string();
        Ok(Self {
            token: token.into(),
            org: org_from_org_url(&org_url),
            org_url,
            transport,
        })
    }

    /// The configured organization, for the poller to skip other orgs' repos.
    pub fn org(&self) -> &str {
        &self.org
    }

    /// Sends a request. `version` is None for the one endpoint that rejects the parameter.
    async fn send(
        &self,
        method: Method,
        url: &str,
        version: Option<&str>,
        body: Option<Value>,
    ) -> Result<Response, ClientError> {
        let url = match version {
            Some(version) => {
                let separator = if url.contains('?') { '&' } else { '?' };
                format!("{url}{separator}api-version={version}")
            }
            None => url.to_string(),
        };
        let content_type = body.as_ref().map(|_| "application/json");
        let body = body.as_ref().map(json_bytes).transpose()?;
        let request = request(method, url, "", &self.token, content_type, body)?;
        self.transport.send(request).await
    }

    async fn get_versioned<T: DeserializeOwned>(
        &self,
        url: &str,
        version: Option<&str>,
    ) -> Result<T, ClientError> {
        let response = self.send(Method::GET, url, version, None).await?;
        if !response.is_ok() {
            return Err(failed(&format!("GET {url}"), response.status));
        }
        response.json()
    }

    async fn get<T: DeserializeOwned>(&self, url: &str) -> Result<T, ClientError> {
        self.get_versioned(url, Some(API_VERSION)).await
    }

    /// A write whose answer isn't read.
    async fn write(
        &self,
        method: Method,
        url: &str,
        body: Value,
        label: &str,
    ) -> Result<(), ClientError> {
        let response = self
            .send(method, url, Some(API_VERSION), Some(body))
            .await?;
        if !response.is_ok() {
            return Err(failed(label, response.status));
        }
        Ok(())
    }

    fn repo_base(&self, r: &AzureRef) -> String {
        format!(
            "{}/{}/_apis/git/repositories/{}",
            self.org_url,
            encode_component(&r.project),
            encode_component(&r.repo)
        )
    }

    fn pr_base(&self, r: &AzureRef) -> String {
        format!("{}/pullRequests/{}", self.repo_base(r), r.pr_id)
    }

    /// File content at a commit, or "" when the file is absent on that side.
    async fn item_content(
        &self,
        repo_base: &str,
        path: &str,
        commit: &str,
    ) -> Result<String, ClientError> {
        let url = format!(
            "{repo_base}/items?path={}&versionDescriptor.version={}&versionDescriptor.versionType=commit&includeContent=true",
            encode_component(path),
            encode_component(commit)
        );
        let response = self
            .send(Method::GET, &url, Some(API_VERSION), None)
            .await?;
        if response.status == 404 {
            return Ok(String::new());
        }
        if !response.is_ok() {
            return Err(failed(&format!("GET items {path}"), response.status));
        }
        Ok(response
            .json::<AzureItemContent>()?
            .content
            .unwrap_or_default())
    }

    // connectionData is org-scoped, so an org-scoped PAT can read it, unlike the
    // cross-org vssps profile endpoint. It answers 400 if sent an api-version.
    async fn authenticated_user(&self) -> Result<(String, Option<String>), ClientError> {
        let url = format!("{}/_apis/connectionData", self.org_url);
        let data: AzureConnectionData = self.get_versioned(&url, None).await?;
        let user = data.authenticated_user;
        match user.and_then(|u| u.id.map(|id| (id, u.provider_display_name))) {
            Some((id, name)) if !id.is_empty() => Ok((id, name)),
            _ => Err(ClientError::Response(
                "azure connectionData returned no authenticated user".into(),
            )),
        }
    }

    // Neither part can hold a newline, so two keys can't collide.
    fn viewer_cache_key(&self) -> String {
        format!("{}\n{}", self.org_url, self.token)
    }

    fn remember_viewer(&self, id: &str) {
        VIEWER_IDS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(self.viewer_cache_key(), id.to_string());
    }

    async fn viewer_id(&self) -> Result<String, ClientError> {
        let cached = VIEWER_IDS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&self.viewer_cache_key())
            .cloned();
        if let Some(id) = cached {
            return Ok(id);
        }
        let (id, _) = self.authenticated_user().await?;
        self.remember_viewer(&id);
        Ok(id)
    }

    /// Always a live call: this is what checks that the PAT still works.
    pub async fn viewer(&self) -> Result<Viewer, ClientError> {
        let (id, name) = self.authenticated_user().await?;
        self.remember_viewer(&id);
        Ok(Viewer {
            login: name.unwrap_or_default(),
            id: Some(id),
        })
    }

    /// Active PRs of the user's: `scope` "review" for ones they review,
    /// anything else for ones they created.
    pub async fn search(
        &self,
        scope: &str,
        project: Option<&str>,
    ) -> Result<Vec<AzurePrSummary>, ClientError> {
        let id = self.viewer_id().await?;
        let criterion = if scope == "review" {
            "reviewerId"
        } else {
            "creatorId"
        };
        let prs = self.active_prs(criterion, &id, project).await?;
        Ok(prs.iter().map(|pr| self.to_summary(pr)).collect())
    }

    /// Active PRs of other people's that wait on the user's vote.
    pub async fn review_requests(&self) -> Result<Vec<AzurePrSummary>, ClientError> {
        let id = self.viewer_id().await?;
        let is_me = |other: Option<&String>| other.is_some_and(|o| o.eq_ignore_ascii_case(&id));
        let prs = self.active_prs("reviewerId", &id, None).await?;
        Ok(prs
            .iter()
            .filter(|pr| !is_me(pr.created_by.as_ref().and_then(|u| u.id.as_ref())))
            .filter(|pr| {
                let mut reviewers = pr.reviewers.iter().flatten();
                !reviewers.any(|r| is_me(r.id.as_ref()) && r.vote.unwrap_or(0) != 0)
            })
            .map(|pr| self.to_summary(pr))
            .collect())
    }

    async fn active_prs(
        &self,
        criterion: &str,
        id: &str,
        project: Option<&str>,
    ) -> Result<Vec<AzurePullRequest>, ClientError> {
        let base = match project.filter(|p| !p.is_empty()) {
            Some(project) => format!(
                "{}/{}/_apis/git/pullrequests",
                self.org_url,
                encode_component(project)
            ),
            None => format!("{}/_apis/git/pullrequests", self.org_url),
        };
        let data: AzureList<AzurePullRequest> = self
            .get(&format!(
                "{base}?searchCriteria.status=active&searchCriteria.{criterion}={id}&$top=50"
            ))
            .await?;
        Ok(data.into_vec())
    }

    /// Up to `top` (default 20) PRs from `branch`, newest first, merged and abandoned ones included.
    pub async fn find_prs_by_branch(
        &self,
        project: &str,
        repo: &str,
        branch: &str,
        top: Option<usize>,
    ) -> Result<Vec<AzureBranchPr>, ClientError> {
        let url = format!(
            "{}/{}/_apis/git/repositories/{}/pullrequests?searchCriteria.sourceRefName={}&searchCriteria.status=all&$top={}",
            self.org_url,
            encode_component(project),
            encode_component(repo),
            encode_component(&format!("refs/heads/{branch}")),
            top.unwrap_or(20)
        );
        let data: AzureList<AzurePullRequest> = self.get(&url).await?;
        Ok(data
            .into_vec()
            .iter()
            .map(|pr| self.to_branch_pr(pr))
            .collect())
    }

    /// One PR by id, in the shape `find_prs_by_branch` answers with.
    pub async fn branch_pr_by_id(&self, r: &AzureRef) -> Result<AzureBranchPr, ClientError> {
        Ok(self.to_branch_pr(&self.pr_raw(r).await?))
    }

    fn to_branch_pr(&self, pr: &AzurePullRequest) -> AzureBranchPr {
        let branch = branch_name(pr.source_ref_name.as_deref());
        // Qualified like GitHub's, so a fork's head can't pass for the repo's own branch.
        let head_branch = match &pr.fork_source {
            Some(fork) => {
                let name = fork.repository.as_ref().and_then(|r| r.name.as_deref());
                format!("{}:{branch}", name.unwrap_or("fork"))
            }
            None => branch,
        };
        let state = match pr.status.as_deref() {
            Some("completed") => "merged",
            Some("abandoned") => "closed",
            _ => "open",
        };
        AzureBranchPr {
            number: pr.pull_request_id,
            url: self.web_url(pr),
            draft: pr.is_draft.unwrap_or(false),
            head_branch,
            closed_at: pr.closed_date.clone(),
            state: state.into(),
            head_sha: commit_id(&pr.last_merge_source_commit),
            mergeable: Mergeable::from_merge_status(pr.merge_status.as_deref()),
            review_decision: summarize_review_decision(pr.reviewers.as_deref().unwrap_or_default()),
            project_id: project_of(pr)
                .and_then(|p| p.id.clone())
                .unwrap_or_default(),
        }
    }

    fn web_url(&self, pr: &AzurePullRequest) -> String {
        let repository = pr.repository.as_ref();
        if let Some(url) = repository
            .and_then(|r| r.web_url.as_deref())
            .filter(|u| !u.is_empty())
        {
            return format!("{url}/pullrequest/{}", pr.pull_request_id);
        }
        let project = project_of(pr).and_then(|p| p.name.as_deref()).unwrap_or("");
        let repo = repository.and_then(|r| r.name.as_deref()).unwrap_or("");
        format!(
            "{}/{}/_git/{}/pullrequest/{}",
            self.org_url,
            encode_component(project),
            encode_component(repo),
            pr.pull_request_id
        )
    }

    fn to_summary(&self, pr: &AzurePullRequest) -> AzurePrSummary {
        AzurePrSummary {
            pr_id: pr.pull_request_id,
            title: pr.title.clone().unwrap_or_default(),
            url: self.web_url(pr),
            org: self.org.clone(),
            project: project_of(pr)
                .and_then(|p| p.name.clone())
                .unwrap_or_default(),
            repo: pr
                .repository
                .as_ref()
                .and_then(|r| r.name.clone())
                .unwrap_or_default(),
            author: pr
                .created_by
                .as_ref()
                .and_then(|u| u.display_name.clone())
                .unwrap_or_default(),
            draft: pr.is_draft.unwrap_or(false),
            status: pr.status.clone().unwrap_or_else(|| "active".into()),
            created_at: pr.creation_date.clone().unwrap_or_default(),
        }
    }

    /// The list-row summary for one PR.
    pub async fn pr_summary(&self, r: &AzureRef) -> Result<AzurePrSummary, ClientError> {
        Ok(self.to_summary(&self.pr_raw(r).await?))
    }

    async fn pr_raw(&self, r: &AzureRef) -> Result<AzurePullRequest, ClientError> {
        self.get(&self.pr_base(r)).await
    }

    /// Where the PR's branches point, never from the cache. An open PR's head is
    /// read from its branch: the one on the PR is from Azure's last test merge,
    /// which trails a push.
    pub async fn pr_head(&self, r: &AzureRef) -> Result<PrHead, ClientError> {
        let pr = self.pr_raw(r).await?;
        if pr.fork_source.is_some() {
            return Err(ClientError::Response(
                "the pull request comes from a fork".into(),
            ));
        }
        let commit = |commit: &Option<AzureCommitRef>, which: &str| {
            commit_id(commit)
                .filter(|sha| is_commit_sha(sha))
                .ok_or_else(|| ClientError::Response(format!("Azure gave no {which} commit yet")))
        };
        let status = pr.status.as_deref();
        let ended = matches!(status, Some("completed" | "abandoned"));
        let head_ref = pr.source_ref_name.clone().unwrap_or_default();
        let pushed = if ended {
            None
        } else {
            self.branch_tip(r, &head_ref).await?
        };
        Ok(PrHead {
            head_sha: match pushed {
                Some(sha) => sha,
                None => commit(&pr.last_merge_source_commit, "head")?,
            },
            head_ref,
            base_sha: commit(&pr.last_merge_target_commit, "base")?,
            node_id: String::new(),
            base_ref: branch_name(pr.target_ref_name.as_deref()),
            state: if ended { "closed" } else { "open" }.into(),
            merged: status == Some("completed"),
            title: pr.title.unwrap_or_default(),
            body: pr.description.unwrap_or_default(),
        })
    }

    /// The commit the full ref `name` (`refs/heads/x`) points at, or `None`
    /// when there is no such branch.
    async fn branch_tip(&self, r: &AzureRef, name: &str) -> Result<Option<String>, ClientError> {
        let Some(short) = name.strip_prefix("refs/") else {
            return Ok(None);
        };
        // The filter matches a prefix, so `heads/fix` also returns `heads/fix-2`.
        let url = format!(
            "{}/refs?filter={}",
            self.repo_base(r),
            encode_component(short)
        );
        let refs: AzureList<AzureGitRef> = self.get(&url).await?;
        Ok(refs
            .into_vec()
            .into_iter()
            .find(|found| found.name == name)
            .map(|found| found.object_id)
            .filter(|sha| is_commit_sha(sha)))
    }

    /// Whether only the organization's people can see the repo, or `None` when
    /// Azure doesn't say. Read from the repo, which the token's Code scope
    /// covers; the project itself needs a scope of its own.
    pub async fn repo_is_private(
        &self,
        project: &str,
        repo: &str,
    ) -> Result<Option<bool>, ClientError> {
        let at = AzureRef {
            project: project.into(),
            repo: repo.into(),
            pr_id: 0,
        };
        let repo: AzureRepository = self.get(&self.repo_base(&at)).await?;
        let visibility = repo.project.and_then(|p| p.visibility);
        Ok(match visibility.as_deref() {
            Some("private" | "organization") => Some(true),
            Some("public") => Some(false),
            _ => None,
        })
    }

    /// The PR's base and head commit ids, cached briefly.
    async fn commit_pair(
        &self,
        r: &AzureRef,
    ) -> Result<(Option<String>, Option<String>), ClientError> {
        let key = format!("{}/{}/{}/{}", self.org, r.project, r.repo, r.pr_id);
        let cached = COMMIT_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .filter(|(_, _, at)| at.elapsed() < COMMIT_CACHE_TTL)
            .map(|(base, head, _)| (Some(base.clone()), Some(head.clone())));
        if let Some(pair) = cached {
            return Ok(pair);
        }
        let pr = self.pr_raw(r).await?;
        let head = commit_id(&pr.last_merge_source_commit);
        let base = commit_id(&pr.last_merge_target_commit);
        if let (Some(base), Some(head)) = (&base, &head) {
            COMMIT_CACHE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(key, (base.clone(), head.clone(), Instant::now()));
        }
        Ok((base, head))
    }

    /// `head` and the merge base of the push that brought it, cached briefly.
    /// The target branch's own commit would show what landed there since as
    /// edits this PR undoes.
    async fn commit_pair_at(
        &self,
        r: &AzureRef,
        head: &str,
    ) -> Result<(Option<String>, Option<String>), ClientError> {
        let key = format!("{}/{}/{}/{}@{head}", self.org, r.project, r.repo, r.pr_id);
        let cached = COMMIT_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .filter(|(_, _, at)| at.elapsed() < COMMIT_CACHE_TTL)
            .map(|(base, _, _)| base.clone());
        if let Some(base) = cached {
            return Ok((Some(base), Some(head.to_string())));
        }
        let iteration = self.iteration_at(r, head).await?;
        let Some(base) = commit_id(&iteration.common_ref_commit) else {
            return Ok((self.commit_pair(r).await?.0, Some(head.to_string())));
        };
        COMMIT_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, (base.clone(), head.to_string(), Instant::now()));
        Ok((Some(base), Some(head.to_string())))
    }

    /// The PR's head commit as Azure last merged it, or None before it has one.
    pub async fn head_sha(&self, r: &AzureRef) -> Result<Option<String>, ClientError> {
        Ok(self.commit_pair(r).await?.1)
    }

    /// The newest commit pushed to the PR, or `None` when Azure names none.
    /// An open PR's is read from its branch. Without one to read (it is gone, in
    /// a fork's repo, or may have been reused since the PR was abandoned), it is
    /// the last push Azure recorded, which can miss one from the last few
    /// moments. Never from the PR itself until it is merged: that commit is
    /// from Azure's last test merge, which trails a push.
    pub async fn pushed_head(&self, r: &AzureRef) -> Result<Option<String>, ClientError> {
        let pr = self.pr_raw(r).await?;
        if pr.status.as_deref() == Some("completed") {
            return Ok(commit_id(&pr.last_merge_source_commit));
        }
        if let (Some(name), None) = (&pr.source_ref_name, &pr.fork_source)
            && pr.status.as_deref() != Some("abandoned")
            && let Some(tip) = self.branch_tip(r, name).await?
        {
            return Ok(Some(tip));
        }
        let last = self.iterations(r).await?.pop();
        Ok(last.and_then(|push| commit_id(&push.source_ref_commit)))
    }

    /// The commits the viewer voted on.
    ///
    /// Azure keeps no commit on a vote, so each vote is matched to the push it
    /// followed: it leaves a `VoteUpdate` system thread stamped with the voter
    /// and time. A vote cast from a page loaded before the latest push is still
    /// matched to that push, so it can claim a commit the viewer never saw.
    pub async fn viewer_votes(&self, r: &AzureRef) -> Result<Vec<ViewerReview>, ClientError> {
        let threads_url = format!("{}/threads", self.pr_base(r));
        let iterations_url = format!("{}/iterations", self.pr_base(r));
        let (viewer_id, threads, iterations) = try_join3(
            self.viewer_id(),
            self.get::<AzureList<AzureThread>>(&threads_url),
            self.get::<AzureList<AzureIteration>>(&iterations_url),
        )
        .await?;
        let mut pushes: Vec<(i64, AzureIteration)> = iterations
            .into_vec()
            .into_iter()
            .filter(|it| commit_id(&it.source_ref_commit).is_some())
            .filter_map(|it| Some((parse_time(it.created_date.as_deref()?)?, it)))
            .collect();
        pushes.sort_by_key(|(at, _)| *at);

        let mut votes: Vec<(i64, ViewerReview)> = Vec::new();
        for thread in threads.into_vec() {
            if property(&thread, "CodeReviewThreadType").and_then(Value::as_str)
                != Some("VoteUpdate")
                || is_reset_vote(property(&thread, "CodeReviewVoteResult"))
            {
                continue;
            }
            let comment = thread.comments.as_ref().and_then(|c| c.first());
            let voter = property(&thread, "CodeReviewVotedByIdentity")
                .and_then(|by| {
                    let index = by.as_str().map_or_else(|| by.to_string(), str::to_string);
                    thread.identities.as_ref()?.get(&index)?.get("id")?.as_str()
                })
                .or_else(|| comment?.author.as_ref()?.id.as_deref());
            let Some(published) = comment.and_then(|c| c.published_date.as_deref()) else {
                continue;
            };
            if voter != Some(viewer_id.as_str()) {
                continue;
            }
            let Some(at) = parse_time(published) else {
                continue;
            };
            let Some((_, push)) = pushes.iter().rfind(|(pushed, _)| *pushed <= at) else {
                continue;
            };
            let Some(head_sha) = commit_id(&push.source_ref_commit) else {
                continue;
            };
            votes.push((
                at,
                ViewerReview {
                    head_sha,
                    merge_base_sha: commit_id(&push.common_ref_commit),
                    submitted_at: published.to_string(),
                },
            ));
        }
        votes.sort_by_key(|(at, _)| *at);
        Ok(votes.into_iter().map(|(_, vote)| vote).collect())
    }

    /// How far the PR has moved on from `sha`.
    ///
    /// The PR's commit list answers while `sha` is in it. After a force-push
    /// drops it, only whether the repo still has the commit can be said. If a
    /// full page lacks it, `sha` may just be older, so it is reported as
    /// existing and not rewritten, with an unknown count.
    pub async fn commits_since(
        &self,
        r: &AzureRef,
        sha: &str,
    ) -> Result<CommitsSince, ClientError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Commit {
            commit_id: Option<String>,
        }
        let list: AzureList<Commit> = self
            .get(&format!("{}/commits?$top={COMMITS_PAGE}", self.pr_base(r)))
            .await?;
        let commits = list.into_vec();
        let answer = |exists, commits, rewritten| CommitsSince {
            exists,
            commits,
            rewritten,
        };
        if let Some(index) = commits
            .iter()
            .position(|c| c.commit_id.as_deref() == Some(sha))
        {
            return Ok(answer(true, Some(index as i64), false));
        }
        if commits.len() >= COMMITS_PAGE {
            return Ok(answer(true, None, false));
        }
        let url = format!("{}/commits/{}", self.repo_base(r), encode_component(sha));
        let response = self
            .send(Method::GET, &url, Some(API_VERSION), None)
            .await?;
        if !response.is_ok() && response.status != 404 {
            return Err(failed("GET commit", response.status));
        }
        Ok(answer(response.is_ok(), None, true))
    }

    /// Per-row status: one call, no policy evaluations.
    pub async fn pr_status(&self, r: &AzureRef) -> Result<PrStatus, ClientError> {
        let pr = self.pr_raw(r).await?;
        let mergeable = match Mergeable::from_merge_status(pr.merge_status.as_deref()) {
            Mergeable::Mergeable => Some(true),
            Mergeable::Conflicting => Some(false),
            Mergeable::Unknown => None,
        };
        Ok(PrStatus {
            head_sha: commit_id(&pr.last_merge_source_commit),
            merged: pr.status.as_deref() == Some("completed"),
            state: pr.status.unwrap_or_else(|| "active".into()),
            mergeable,
            mergeable_state: pr.merge_status.unwrap_or_else(|| "unknown".into()),
            checks: ChecksSummary {
                total: 0,
                success: 0,
                failure: 0,
                pending: 0,
            },
        })
    }

    pub async fn pr_detail(&self, r: &AzureRef) -> Result<PrDetail, ClientError> {
        let pr = self.pr_raw(r).await?;
        let project_id = project_of(&pr)
            .and_then(|p| p.id.clone())
            .unwrap_or_default();
        let web_url = self.web_url(&pr);
        let (checks_and_threads, viewer_id) = futures_util::future::join(
            try_join(
                self.checks(&r.project, &project_id, r.pr_id),
                self.threads(r, &web_url),
            ),
            // Only feeds the review buttons, so a failure doesn't cost the page.
            self.viewer_id(),
        )
        .await;
        let (checks, review_threads) = checks_and_threads?;
        let reviewers = pr.reviewers.unwrap_or_default();
        let viewer_review = viewer_id.ok().map(|id| {
            let own = reviewers.iter().find(|v| v.id.as_deref() == Some(&id));
            map_reviewer_vote(own.and_then(|v| v.vote).unwrap_or(0))
        });
        let author = pr.created_by.unwrap_or_default();
        let merge_status = pr.merge_status.as_deref();
        Ok(PrDetail {
            number: pr.pull_request_id,
            title: pr.title.unwrap_or_default(),
            body: pr.description.unwrap_or_default(),
            state: pr.status.unwrap_or_else(|| "active".into()),
            draft: pr.is_draft.unwrap_or(false),
            author: author.display_name.unwrap_or_default(),
            author_id: author.id.filter(|id| !id.is_empty()),
            base_ref: branch_name(pr.target_ref_name.as_deref()),
            head_ref: branch_name(pr.source_ref_name.as_deref()),
            // Azure names the source repository only when it differs from the target.
            from_fork: pr.fork_source.is_some(),
            head_sha: commit_id(&pr.last_merge_source_commit).unwrap_or_default(),
            additions: 0,
            deletions: 0,
            mergeable: Mergeable::from_merge_status(merge_status).as_str().into(),
            // Not `mergeable`: a merge a branch policy rejected can't happen
            // either, but has nothing to resolve.
            has_conflicts: merge_status == Some("conflicts"),
            // Azure's completion flow isn't wired to the review UI.
            merge_methods: Vec::new(),
            auto_merge_enabled: false,
            can_enable_auto_merge: false,
            can_disable_auto_merge: false,
            can_bypass_rules: false,
            checks,
            checks_unavailable: None,
            review_threads,
            review_threads_truncated: None,
            conversation: None,
            conversation_truncated: None,
            reviewers: reviewers
                .iter()
                .map(map_reviewer)
                .filter(|r| !r.login.is_empty())
                .collect(),
            viewer_review,
        })
    }

    async fn policy_evaluations(
        &self,
        project: &str,
        project_id: &str,
        pr_id: i64,
    ) -> Result<Vec<AzurePolicyEvaluation>, ClientError> {
        if project_id.is_empty() {
            return Ok(Vec::new());
        }
        let artifact = format!("vstfs:///CodeReview/CodeReviewId/{project_id}/{pr_id}");
        let url = format!(
            "{}/{}/_apis/policy/evaluations?artifactId={}",
            self.org_url,
            encode_component(project),
            encode_component(&artifact)
        );
        let data: AzureList<AzurePolicyEvaluation> =
            self.get_versioned(&url, Some(POLICY_API_VERSION)).await?;
        Ok(data.into_vec())
    }

    async fn checks(
        &self,
        project: &str,
        project_id: &str,
        pr_id: i64,
    ) -> Result<Vec<CheckItem>, ClientError> {
        let evaluations = self.policy_evaluations(project, project_id, pr_id).await?;
        Ok(evaluations
            .iter()
            .filter_map(map_policy_evaluation)
            .collect())
    }

    /// The PR's build and status policies only. Reviewer policies read as
    /// rejected until someone approves, which would show every PR awaiting
    /// review as failing CI.
    pub async fn pr_ci_checks(
        &self,
        project: &str,
        project_id: &str,
        pr_id: i64,
    ) -> Result<Vec<CheckItem>, ClientError> {
        let evaluations = self.policy_evaluations(project, project_id, pr_id).await?;
        Ok(evaluations
            .iter()
            .filter(|e| is_ci_policy(e))
            .filter_map(map_policy_evaluation)
            .collect())
    }

    /// `pr_ci_checks` for a PR known only by its ref.
    pub async fn pr_ci_checks_for(&self, r: &AzureRef) -> Result<Vec<CheckItem>, ClientError> {
        let pr = self.pr_raw(r).await?;
        let project_id = project_of(&pr).and_then(|p| p.id.as_deref()).unwrap_or("");
        self.pr_ci_checks(&r.project, project_id, r.pr_id).await
    }

    /// The ids of the work items linked to a PR.
    pub async fn pr_work_item_ids(&self, r: &AzureRef) -> Result<Vec<i64>, ClientError> {
        let data: AzureList<Value> = self.get(&format!("{}/workitems", self.pr_base(r))).await?;
        Ok(data
            .into_vec()
            .iter()
            .filter_map(|item| match item.get("id")? {
                Value::String(s) => s.trim().parse().ok(),
                id => id.as_i64(),
            })
            .filter(|id| *id > 0)
            .collect())
    }

    /// `pr_url` is the PR's web page, which each thread links into.
    async fn threads(&self, r: &AzureRef, pr_url: &str) -> Result<Vec<ReviewThread>, ClientError> {
        let data: AzureList<AzureThread> =
            self.get(&format!("{}/threads", self.pr_base(r))).await?;
        Ok(data
            .into_vec()
            .into_iter()
            .filter_map(|thread| to_thread(thread, pr_url))
            .collect())
    }

    /// The changed files, without patches: those load one file at a time.
    pub async fn pr_files(&self, r: &AzureRef) -> Result<AllPrFiles, ClientError> {
        let listed = self.pr_files_at_head(r).await?;
        Ok(AllPrFiles {
            files: listed.files,
            incomplete: listed.incomplete,
        })
    }

    /// The PR's pushes, oldest first.
    async fn iterations(&self, r: &AzureRef) -> Result<Vec<AzureIteration>, ClientError> {
        let list: AzureList<AzureIteration> =
            self.get(&format!("{}/iterations", self.pr_base(r))).await?;
        Ok(list.into_vec())
    }

    /// The push that brought the PR to `head`: the latest one, when a
    /// force-push went back to an earlier commit.
    async fn iteration_at(&self, r: &AzureRef, head: &str) -> Result<AzureIteration, ClientError> {
        self.iterations(r)
            .await?
            .into_iter()
            .rfind(|it| commit_id(&it.source_ref_commit).as_deref() == Some(head))
            .ok_or_else(|| {
                ClientError::Refused(
                    "Azure DevOps has no push of this pull request at the commit you were \
                     viewing. Reload to review its current head."
                        .into(),
                )
            })
    }

    /// What a push changes against the target branch, and whether the list
    /// stops short of the last file.
    async fn iteration_changes(
        &self,
        r: &AzureRef,
        iteration: i64,
    ) -> Result<(Vec<AzureChangeEntry>, bool), ClientError> {
        let url = format!("{}/iterations/{iteration}/changes", self.pr_base(r));
        let mut entries = Vec::new();
        let mut skip = 0;
        for _ in 0..MAX_CHANGE_PAGES {
            let page: AzureChanges = self.get(&format!("{url}?$top=2000&$skip={skip}")).await?;
            entries.extend(page.change_entries.unwrap_or_default());
            // Azure leaves `nextSkip` out, or sends 0, on the last page.
            match page.next_skip {
                Some(next) if next > skip => skip = next,
                _ => return Ok((entries, false)),
            }
        }
        Ok((entries, true))
    }

    /// The changed files and the commit they belong to. An iteration is one
    /// push, and names both, so a push landing mid-read can't mix them up.
    pub async fn pr_files_at_head(&self, r: &AzureRef) -> Result<PrFilesAtHead, ClientError> {
        let Some(last) = self.iterations(r).await?.pop() else {
            return Ok(PrFilesAtHead {
                head_sha: None,
                files: Vec::new(),
                incomplete: false,
            });
        };
        let (entries, incomplete) = self.iteration_changes(r, last.id).await?;
        let files = entries
            .into_iter()
            .filter_map(|entry| {
                let item = entry.item?;
                if item.is_folder == Some(true) {
                    return None;
                }
                let path = item.path.filter(|p| !p.is_empty())?;
                Some(PrFile {
                    filename: without_leading_slash(&path).to_string(),
                    previous_filename: None,
                    status: map_change_type(entry.change_type.as_deref().unwrap_or("edit")).into(),
                    additions: 0,
                    deletions: 0,
                    patch: None,
                })
            })
            .collect();
        Ok(PrFilesAtHead {
            head_sha: commit_id(&last.source_ref_commit),
            files,
            incomplete,
        })
    }

    /// A file's full text at a commit; a missing path is empty.
    pub async fn file_content(
        &self,
        r: &AzureRef,
        path: &str,
        commit: &str,
    ) -> Result<String, ClientError> {
        let path = format!("/{}", without_leading_slash(path));
        self.item_content(&self.repo_base(r), &path, commit).await
    }

    /// The entries directly under a directory at a commit.
    pub async fn list_dir(
        &self,
        r: &AzureRef,
        path: &str,
        commit: &str,
    ) -> Result<Vec<DirEntry>, ClientError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Item {
            path: Option<String>,
            is_folder: Option<bool>,
        }
        let scope = format!("/{}", path.trim_matches('/'));
        let url = format!(
            "{}/items?scopePath={}&recursionLevel=OneLevel&versionDescriptor.version={}&versionDescriptor.versionType=commit",
            self.repo_base(r),
            encode_component(&scope),
            encode_component(commit)
        );
        let response = self
            .send(Method::GET, &url, Some(API_VERSION), None)
            .await?;
        if response.status == 404 {
            return Ok(Vec::new());
        }
        if !response.is_ok() {
            return Err(failed(&format!("GET items {scope}"), response.status));
        }
        Ok(response
            .json::<AzureList<Item>>()?
            .into_vec()
            .into_iter()
            .filter_map(|item| {
                // Azure lists the directory itself first.
                let path = item.path.filter(|p| !p.is_empty() && *p != scope)?;
                let kind = if item.is_folder == Some(true) {
                    "dir"
                } else {
                    "file"
                };
                Some(DirEntry {
                    path: without_leading_slash(&path).to_string(),
                    kind: kind.into(),
                })
            })
            .collect())
    }

    /// Repo-scoped code search, or None when it isn't available.
    ///
    /// It runs on Azure's separate `almsearch` host, from an extension an
    /// organization may not have installed. Matches come back as offsets, not
    /// text, so only paths are returned.
    pub async fn search_code(
        &self,
        r: &AzureRef,
        query: &str,
        limit: Option<usize>,
    ) -> Result<Option<Vec<CodeHit>>, ClientError> {
        #[derive(Deserialize)]
        struct Hit {
            path: Option<String>,
        }
        #[derive(Deserialize)]
        struct Results {
            results: Option<Vec<Hit>>,
        }
        let host = self.org_url.replacen(
            "https://dev.azure.com",
            "https://almsearch.dev.azure.com",
            1,
        );
        let url = format!(
            "{host}/{}/_apis/search/codesearchresults",
            encode_component(&r.project)
        );
        let body = json!({
            "searchText": query,
            "$top": limit.unwrap_or(10),
            "filters": { "Repository": [r.repo] },
        });
        let response = self
            .send(Method::POST, &url, Some(SEARCH_API_VERSION), Some(body))
            .await?;
        if !response.is_ok() {
            return Ok(None);
        }
        let hits = response.json::<Results>()?.results.unwrap_or_default();
        Ok(Some(
            hits.into_iter()
                .map(|hit| CodeHit {
                    path: without_leading_slash(&hit.path.unwrap_or_default()).to_string(),
                })
                .collect(),
        ))
    }

    /// One file's unified diff between the PR's base and head commits, or up
    /// to `head` from the merge base it was pushed with.
    pub async fn pr_file_diff(
        &self,
        r: &AzureRef,
        path: &str,
        head: Option<&str>,
    ) -> Result<PrFile, ClientError> {
        let (base, head) = match head {
            Some(head) => self.commit_pair_at(r, head).await?,
            None => self.commit_pair(r).await?,
        };
        let filename = without_leading_slash(path).to_string();
        let (Some(base), Some(head)) = (base, head) else {
            return Ok(PrFile {
                filename,
                previous_filename: None,
                status: "modified".into(),
                additions: 0,
                deletions: 0,
                patch: None,
            });
        };
        let repo_base = self.repo_base(r);
        let item = format!("/{filename}");
        let (before, after) = try_join(
            self.item_content(&repo_base, &item, &base),
            self.item_content(&repo_base, &item, &head),
        )
        .await?;
        // A big rewrite takes long enough to stall other requests on this thread.
        let (before, after, built) = tokio::task::spawn_blocking(move || {
            let built = build_patch(&before, &after);
            (before, after, built)
        })
        .await
        .map_err(|e| ClientError::Response(format!("diff failed: {e}")))?;
        let status = if before.is_empty() {
            "added"
        } else if after.is_empty() {
            "removed"
        } else {
            "modified"
        };
        Ok(PrFile {
            filename,
            previous_filename: None,
            status: status.into(),
            additions: built.additions,
            deletions: built.deletions,
            patch: built.patch,
        })
    }

    /// Publishes a draft PR.
    pub async fn mark_ready(&self, r: &AzureRef) -> Result<(), ClientError> {
        self.write(
            Method::PATCH,
            &self.pr_base(r),
            json!({ "isDraft": false }),
            "mark ready",
        )
        .await
    }

    /// Casts the viewer's vote (10, 5, 0, -5 or -10). Azure votes carry no
    /// text, so a `body` is posted as a PR-level comment thread afterwards.
    pub async fn submit_vote(
        &self,
        r: &AzureRef,
        vote: i64,
        body: Option<&str>,
    ) -> Result<(), ClientError> {
        let reviewer_id = self.viewer_id().await?;
        self.write(
            Method::PUT,
            &format!("{}/reviewers/{reviewer_id}", self.pr_base(r)),
            json!({ "vote": vote, "id": reviewer_id }),
            "submit vote",
        )
        .await?;
        if let Some(body) = body.filter(|b| !b.trim().is_empty()) {
            let thread = json!({
                "comments": [{ "content": body, "commentType": COMMENT_TYPE_TEXT }],
                "status": THREAD_STATUS_ACTIVE,
            });
            self.write(
                Method::POST,
                &format!("{}/threads", self.pr_base(r)),
                thread,
                "post pr comment",
            )
            .await?;
        }
        Ok(())
    }

    /// Opens a comment thread on a line or range of the old or new file. A
    /// thread holds one side's start and end, so a range keeps to the side it
    /// ends on. Offsets are 1 because the caller knows lines, not columns.
    ///
    /// `viewed_head` is the commit the line was read at. Azure takes no commit,
    /// so the thread names that commit's iteration, and Azure follows the line
    /// from there. When it can't be named the comment isn't posted.
    pub async fn post_comment(
        &self,
        r: &AzureRef,
        input: &NewComment,
        viewed_head: Option<&str>,
    ) -> Result<(), ClientError> {
        let pinned_to = match viewed_head {
            Some(head) => Some(self.thread_iteration(r, &input.path, head).await?),
            None => None,
        };
        let side = match input.side {
            Some(DiffSide::Left) => "left",
            _ => "right",
        };
        let mut context = serde_json::Map::new();
        context.insert(
            "filePath".into(),
            format!("/{}", without_leading_slash(&input.path)).into(),
        );
        context.insert(
            format!("{side}FileStart"),
            json!({ "line": input.start_line.unwrap_or(input.line), "offset": 1 }),
        );
        context.insert(
            format!("{side}FileEnd"),
            json!({ "line": input.line, "offset": 1 }),
        );
        let mut thread = json!({
            "comments": [{ "content": input.body, "commentType": COMMENT_TYPE_TEXT }],
            "status": THREAD_STATUS_ACTIVE,
            "threadContext": context,
        });
        if let Some(pinned_to) = pinned_to {
            thread["pullRequestThreadContext"] = pinned_to;
        }
        self.write(
            Method::POST,
            &format!("{}/threads", self.pr_base(r)),
            thread,
            "post comment",
        )
        .await
    }

    /// The `pullRequestThreadContext` for a comment on `path` as it was at `head`.
    async fn thread_iteration(
        &self,
        r: &AzureRef,
        path: &str,
        head: &str,
    ) -> Result<Value, ClientError> {
        let iteration = self.iteration_at(r, head).await?.id;
        let path = without_leading_slash(path);
        let (changes, _) = self.iteration_changes(r, iteration).await?;
        let tracking_id = changes
            .iter()
            .find(|change| {
                let changed = change.item.as_ref().and_then(|item| item.path.as_deref());
                changed.map(without_leading_slash) == Some(path)
            })
            .and_then(|change| change.change_tracking_id)
            .ok_or_else(|| {
                ClientError::Refused(format!(
                    "Azure DevOps doesn't list {path} among the changes at the commit you were \
                     viewing, so the comment could land on the wrong line. Reload and try again."
                ))
            })?;
        // The same iteration on both sides means the diff against the merge base.
        Ok(json!({
            "changeTrackingId": tracking_id,
            "iterationContext": {
                "firstComparingIteration": iteration,
                "secondComparingIteration": iteration,
            },
        }))
    }

    /// Replies to a thread. With no `parent_comment_id` it answers the first
    /// comment, which Azure numbers 1.
    pub async fn reply_to_thread(
        &self,
        r: &AzureRef,
        thread_id: i64,
        body: &str,
        parent_comment_id: Option<i64>,
    ) -> Result<(), ClientError> {
        self.write(
            Method::POST,
            &format!("{}/threads/{thread_id}/comments", self.pr_base(r)),
            json!({
                "content": body,
                "parentCommentId": parent_comment_id.unwrap_or(1),
                "commentType": COMMENT_TYPE_TEXT,
            }),
            "reply to thread",
        )
        .await
    }

    /// Resolves a thread as fixed, or reopens it.
    pub async fn set_thread_resolved(
        &self,
        r: &AzureRef,
        thread_id: i64,
        resolved: bool,
    ) -> Result<(), ClientError> {
        let (status, label) = if resolved {
            (THREAD_STATUS_FIXED, "resolve thread")
        } else {
            (THREAD_STATUS_ACTIVE, "reactivate thread")
        };
        self.write(
            Method::PATCH,
            &format!("{}/threads/{thread_id}", self.pr_base(r)),
            json!({ "status": status }),
            label,
        )
        .await
    }
}

fn failed(what: &str, status: u16) -> ClientError {
    ClientError::Status {
        status,
        message: format!("azure {what} -> {status}"),
    }
}

fn to_thread(thread: AzureThread, pr_url: &str) -> Option<ReviewThread> {
    if thread.is_deleted == Some(true) {
        return None;
    }
    let comments: Vec<AzureComment> = thread
        .comments
        .unwrap_or_default()
        .into_iter()
        .filter(|c| c.comment_type.as_deref() != Some("system") && c.is_deleted != Some(true))
        .collect();
    if comments.is_empty() {
        return None;
    }
    let context = thread.thread_context.as_ref();
    let path = context
        .and_then(|c| c.file_path.as_deref())
        .filter(|p| !p.is_empty())
        .map(|p| without_leading_slash(p).to_string());
    let anchor = thread_anchor(context);
    // Azure reports no per-thread permissions and no "outdated" flag: whoever
    // can read a PR can comment and set a status. A write only needs the ids.
    let has_thread_id = thread.id.is_some();
    let has_parent_id = comments.first().is_some_and(|c| c.id.is_some());
    let url = thread.id.map(|id| format!("{pr_url}?discussionId={id}"));
    Some(ReviewThread {
        id: thread.id.map(|id| id.to_string()).unwrap_or_default(),
        path,
        line: anchor.line,
        start_line: anchor.start_line,
        start_side: anchor.start_side,
        original_line: None,
        original_start_line: None,
        side: anchor.side,
        is_resolved: is_resolved_status(thread.status.as_deref()),
        is_outdated: false,
        can_reply: has_thread_id && has_parent_id,
        can_resolve: has_thread_id,
        can_unresolve: has_thread_id,
        comments: comments
            .into_iter()
            .map(|c| {
                let author = c.author.unwrap_or_default();
                ReviewComment {
                    id: c.id.map(|id| id.to_string()).unwrap_or_default(),
                    author: author.display_name.unwrap_or_default(),
                    author_id: author.id.filter(|id| !id.is_empty()),
                    // Only the organization can see an Azure repo.
                    trusted: Some(true),
                    is_bot: None,
                    body: c.content.unwrap_or_default(),
                    created_at: c.published_date.unwrap_or_default(),
                    url: url.clone(),
                }
            })
            .collect(),
        comments_truncated: None,
    })
}
