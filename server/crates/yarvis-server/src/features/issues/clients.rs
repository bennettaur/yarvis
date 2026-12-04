//! The tracker clients the issue, JIRA and Azure Boards routes and tools build
//! from the user's credentials, and the error answers the routes share.
//!
//! Each provider is checked per call, so an unconfigured tracker fails only
//! what belongs to it. The JIRA and Boards clients refuse a base URL their
//! credential mustn't go to; the reason is reported so Settings can say which
//! value to fix.

use std::sync::Arc;

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use yarvis_forge::azure::is_allowed_azure_org_url;
use yarvis_forge::azure_boards::AzureBoardsClient;
use yarvis_forge::github::{ClientError as GithubClientError, GithubClient, create_github_client};
use yarvis_forge::jira::{JiraClient, Transport, is_allowed_jira_base_url};

use crate::AppState;
use crate::error::ApiError;
use crate::features::secrets_root;
use crate::secret_blob::secret_from_root;

/// The credentials every tracker reads: secrets from the blob, base URLs and
/// the JIRA email from `settings.json`. Read once per request or turn.
#[derive(Clone, Default)]
pub struct TrackerCredentials {
    pub github_token: Option<String>,
    pub jira_base_url: Option<String>,
    pub jira_email: Option<String>,
    pub jira_api_token: Option<String>,
    pub azure_devops_token: Option<String>,
    pub azure_devops_org_url: Option<String>,
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|v| !v.is_empty())
}

impl TrackerCredentials {
    pub async fn read(state: &AppState) -> Result<Self, ApiError> {
        let root = secrets_root(state).await?;
        let settings = state.settings.snapshot();
        Ok(Self {
            github_token: secret_from_root(&root, "github_token"),
            jira_api_token: secret_from_root(&root, "jira_api_token"),
            azure_devops_token: secret_from_root(&root, "azure_devops_token"),
            jira_base_url: non_empty(settings.jira_base_url),
            jira_email: non_empty(settings.jira_email),
            azure_devops_org_url: non_empty(settings.azure_devops_org_url),
        })
    }

    pub fn github(&self, state: &AppState) -> Option<GithubClient> {
        let token = self.github_token.as_deref()?;
        Some(create_github_client(&github_config(state), token))
    }

    pub fn jira(&self, state: &AppState) -> Result<JiraClient, JiraUnavailable> {
        let base_url = self
            .jira_base_url
            .as_deref()
            .ok_or(JiraUnavailable::MissingBaseUrl)?;
        let email = self
            .jira_email
            .clone()
            .ok_or(JiraUnavailable::MissingEmail)?;
        let token = self
            .jira_api_token
            .clone()
            .ok_or(JiraUnavailable::MissingToken)?;
        // The API token is sent to this host, so it must be Atlassian's.
        if !is_allowed_jira_base_url(base_url) {
            return Err(JiraUnavailable::InvalidBaseUrl);
        }
        match rest_transport(state) {
            Some(transport) => JiraClient::with_transport(base_url, email, token, transport),
            None => JiraClient::new(base_url, email, token),
        }
        .map_err(|_| JiraUnavailable::InvalidBaseUrl)
    }

    pub fn boards(&self, state: &AppState) -> Result<AzureBoardsClient, BoardsUnavailable> {
        let token = self
            .azure_devops_token
            .clone()
            .ok_or(BoardsUnavailable::MissingToken)?;
        let org_url = self
            .azure_devops_org_url
            .as_deref()
            .ok_or(BoardsUnavailable::MissingOrgUrl)?;
        // The PAT is sent to this host on every request, so it must be Azure's.
        if !is_allowed_azure_org_url(org_url) {
            return Err(BoardsUnavailable::InvalidOrgUrl);
        }
        match rest_transport(state) {
            Some(transport) => AzureBoardsClient::with_transport(token, org_url, transport),
            None => AzureBoardsClient::new(token, org_url),
        }
        .map_err(|_| BoardsUnavailable::InvalidOrgUrl)
    }
}

/// Why no JIRA client could be built; `reason` in a route's 400.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JiraUnavailable {
    MissingBaseUrl,
    MissingEmail,
    MissingToken,
    InvalidBaseUrl,
}

impl JiraUnavailable {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MissingBaseUrl => "missing_base_url",
            Self::MissingEmail => "missing_email",
            Self::MissingToken => "missing_token",
            Self::InvalidBaseUrl => "invalid_base_url",
        }
    }
}

/// Why no Azure Boards client could be built; `reason` in a route's 400.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoardsUnavailable {
    MissingToken,
    MissingOrgUrl,
    InvalidOrgUrl,
}

impl BoardsUnavailable {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MissingToken => "missing_token",
            Self::MissingOrgUrl => "missing_org_url",
            Self::InvalidOrgUrl => "invalid_org_url",
        }
    }
}

/// The process's GitHub config, shared by every client so they share its
/// rate-limit backoff, cached viewer logins and HTTP clients.
pub fn github_config(state: &AppState) -> yarvis_forge::github::GithubConfig {
    let _ = state;
    unimplemented!("github: State::github_config")
}

/// What the JIRA and Boards clients send through: the real network, unless a
/// test put a fake in the app state.
fn rest_transport(state: &AppState) -> Option<Arc<dyn Transport>> {
    let _ = state;
    None
}

/// A route's early answer: an `ApiError`, or a body of the sidecar's own shape
/// (the `reason` field the issue views read).
/// Boxed so every `Result<_, Failure>` stays small.
pub struct Failure(Box<Response>);

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        *self.0
    }
}

impl From<ApiError> for Failure {
    fn from(e: ApiError) -> Self {
        Self(Box::new(e.into_response()))
    }
}

impl From<sqlx::Error> for Failure {
    fn from(e: sqlx::Error) -> Self {
        ApiError::from(e).into()
    }
}

impl From<yarvis_db::DbError> for Failure {
    fn from(e: yarvis_db::DbError) -> Self {
        ApiError::from(e).into()
    }
}

impl Failure {
    pub fn json(status: StatusCode, body: Value) -> Self {
        Self(Box::new((status, Json(body)).into_response()))
    }

    pub fn bad_request(error: impl Into<String>) -> Self {
        ApiError::bad_request(error).into()
    }

    pub fn not_found(error: impl Into<String>) -> Self {
        Self::json(StatusCode::NOT_FOUND, json!({ "error": error.into() }))
    }

    /// The answer every GitHub route gives when no token is saved.
    pub fn missing_github_token() -> Self {
        Self::json(
            StatusCode::BAD_REQUEST,
            json!({ "error": "github token not configured", "reason": "missing_token" }),
        )
    }

    /// A failed GitHub call: GitHub's refusal keeps its status and the
    /// explanation a user can act on; anything else is a 502.
    pub fn github(route: &str, e: GithubClientError) -> Self {
        tracing::error!("[github] {route} failed: {e}");
        match e.github() {
            Some(refused) => Self::json(
                StatusCode::from_u16(refused.reason.http_status())
                    .unwrap_or(StatusCode::BAD_GATEWAY),
                json!({ "error": refused.explanation, "reason": refused.reason.as_str() }),
            ),
            None => Self::json(
                StatusCode::BAD_GATEWAY,
                json!({ "error": e.to_string(), "reason": "upstream_error" }),
            ),
        }
    }
}

pub type RouteResult = Result<Response, Failure>;

/// `(201, body)` as a response.
pub fn created(body: impl serde::Serialize) -> Response {
    (StatusCode::CREATED, Json(body)).into_response()
}

pub fn ok(body: impl serde::Serialize) -> Response {
    Json(body).into_response()
}

impl Failure {
    /// A tracker that isn't set up: a 400 naming which value to fix.
    pub fn not_configured(tracker: &str, reason: &str) -> Self {
        Self::json(
            StatusCode::BAD_REQUEST,
            json!({ "error": format!("{tracker} not configured"), "reason": reason }),
        )
    }

    /// A failed JIRA or Boards call. The detail can carry the tracker's own
    /// text, so it's logged and the caller gets a fixed message.
    pub fn upstream(tracker: &str, e: impl std::fmt::Display) -> Self {
        tracing::warn!("[{tracker}] upstream error: {e}");
        Self::json(
            StatusCode::BAD_GATEWAY,
            json!({ "error": format!("{tracker} request failed") }),
        )
    }
}
