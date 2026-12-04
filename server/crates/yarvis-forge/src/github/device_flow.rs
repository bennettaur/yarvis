//! Signs the user in to GitHub with the OAuth device flow.
//!
//! The device flow is the one GitHub OAuth flow that needs no client secret, so
//! it works in a distributed desktop app: the user enters a short code at
//! github.com/login/device, approves the app, and we poll GitHub until it hands
//! back their token. OAuth App tokens don't expire, so there is nothing to
//! refresh. <https://docs.github.com/en/apps/oauth-apps/building-oauth-apps/authorizing-oauth-apps#device-flow>
//!
//! The flow runs server-side so the token never passes through the webview.
//! It goes only to `save_token`, never into a status, a log or an error.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};
use futures_util::future::BoxFuture;
use reqwest::Method;
use serde::Serialize;
use serde_json::Value;

use super::endpoints::{Clock, system_clock};
use super::transport::{HttpRequest, ReqwestTransport, SharedTransport};

/// The Yarvis OAuth App's client ID. A client ID is public by design, and the
/// device flow never uses a secret. `YARVIS_GITHUB_CLIENT_ID` points a build at
/// a different app.
const DEFAULT_CLIENT_ID: &str = "Ov23li5eiMR2dElA7v2T";

/// Issues and PRs in private repos need `repo`; org membership needs `read:org`.
const SCOPES: &str = "repo read:org";

// Always github.com. The demo's endpoint overrides stand in for the REST and
// GraphQL APIs only, so sign-in is off under them.
const GITHUB_ORIGIN: &str = "https://github.com";
const DEVICE_CODE_URL: &str = "https://github.com/login/device/code";
const ACCESS_TOKEN_URL: &str = "https://github.com/login/oauth/access_token";
const DEFAULT_VERIFICATION_URI: &str = "https://github.com/login/device";

/// GitHub's defaults when its reply leaves these out.
const DEFAULT_EXPIRES_IN_SECS: f64 = 900.0;
const DEFAULT_INTERVAL_SECS: f64 = 5.0;

/// The OAuth App to sign in with: `configured` (the `YARVIS_GITHUB_CLIENT_ID`
/// value) when it isn't blank, else the shipped one.
pub fn github_client_id(configured: Option<&str>) -> String {
    configured
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .unwrap_or(DEFAULT_CLIENT_ID)
        .to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(
    tag = "state",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
pub enum DeviceFlowStatus {
    Pending {
        user_code: String,
        verification_uri: String,
        expires_at: String,
    },
    Authorized {
        login: Option<String>,
    },
    Denied,
    Expired,
    Failed {
        error: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceFlowStart {
    pub id: String,
    pub user_code: String,
    pub verification_uri: String,
    pub expires_at: String,
}

/// Stores the token once GitHub issues it. The error is shown to the user.
pub type SaveToken = Arc<dyn Fn(String) -> BoxFuture<'static, Result<(), String>> + Send + Sync>;

/// The account a token belongs to, so Settings can show who signed in.
pub type LookupLogin =
    Arc<dyn Fn(String) -> BoxFuture<'static, Result<String, String>> + Send + Sync>;

type Sleep = Arc<dyn Fn(Duration) -> BoxFuture<'static, ()> + Send + Sync>;

pub struct DeviceFlowDeps {
    pub client_id: String,
    pub save_token: SaveToken,
    pub lookup_login: Option<LookupLogin>,
}

struct Flow {
    id: String,
    status: Mutex<DeviceFlowStatus>,
    cancelled: AtomicBool,
}

impl Flow {
    fn set(&self, status: DeviceFlowStatus) {
        *self.status.lock().expect("flow status") = status;
    }
}

struct Inner {
    deps: DeviceFlowDeps,
    transport: SharedTransport,
    sleep: Sleep,
    now: Clock,
    current: Mutex<Option<Arc<Flow>>>,
}

/// Runs at most one sign-in at a time. Starting a new one cancels the last, so
/// a user who closes the dialog and tries again isn't racing an old poll loop.
#[derive(Clone)]
pub struct GithubDeviceFlow(Arc<Inner>);

impl GithubDeviceFlow {
    pub fn new(deps: DeviceFlowDeps) -> Self {
        let transport: SharedTransport = Arc::new(ReqwestTransport::for_origins([GITHUB_ORIGIN]));
        let sleep: Sleep = Arc::new(|d| Box::pin(tokio::time::sleep(d)));
        Self::with_parts(deps, transport, sleep, system_clock())
    }

    fn with_parts(
        deps: DeviceFlowDeps,
        transport: SharedTransport,
        sleep: Sleep,
        now: Clock,
    ) -> Self {
        Self(Arc::new(Inner {
            deps,
            transport,
            sleep,
            now,
            current: Mutex::new(None),
        }))
    }

    /// Asks GitHub for a code to show the user, and polls for the token in the
    /// background. Must be called within a tokio runtime.
    pub async fn start(&self) -> Result<DeviceFlowStart, String> {
        self.cancel_current();

        let body = self
            .post(
                DEVICE_CODE_URL,
                &[("client_id", &self.0.deps.client_id), ("scope", SCOPES)],
            )
            .await?;
        let (Some(device_code), Some(user_code)) =
            (body["device_code"].as_str(), body["user_code"].as_str())
        else {
            return Err(describe_oauth_error(
                &body,
                "GitHub didn't return a device code",
            ));
        };

        let expires_at_ms = (self.0.now)()
            + (seconds(&body["expires_in"], DEFAULT_EXPIRES_IN_SECS) * 1000.0) as i64;
        let started = DeviceFlowStart {
            id: uuid::Uuid::new_v4().to_string(),
            user_code: user_code.to_string(),
            verification_uri: github_uri(&body["verification_uri"]),
            expires_at: iso(expires_at_ms),
        };
        let flow = Arc::new(Flow {
            id: started.id.clone(),
            status: Mutex::new(DeviceFlowStatus::Pending {
                user_code: started.user_code.clone(),
                verification_uri: started.verification_uri.clone(),
                expires_at: started.expires_at.clone(),
            }),
            cancelled: AtomicBool::new(false),
        });
        *self.0.current.lock().expect("current flow") = Some(flow.clone());
        let interval = seconds(&body["interval"], DEFAULT_INTERVAL_SECS);
        tokio::spawn(
            self.clone()
                .poll(flow, device_code.to_string(), interval, expires_at_ms),
        );
        Ok(started)
    }

    /// The sign-in's outcome so far; `None` for one that isn't the current sign-in.
    pub fn status(&self, id: &str) -> Option<DeviceFlowStatus> {
        let current = self.0.current.lock().expect("current flow");
        current
            .as_ref()
            .filter(|flow| flow.id == id)
            .map(|flow| flow.status.lock().expect("flow status").clone())
    }

    pub fn cancel(&self, id: &str) {
        let mut current = self.0.current.lock().expect("current flow");
        if current.as_ref().is_some_and(|flow| flow.id == id)
            && let Some(flow) = current.take()
        {
            flow.cancelled.store(true, Ordering::SeqCst);
        }
    }

    fn cancel_current(&self) {
        if let Some(flow) = self.0.current.lock().expect("current flow").take() {
            flow.cancelled.store(true, Ordering::SeqCst);
        }
    }

    async fn poll(
        self,
        flow: Arc<Flow>,
        device_code: String,
        interval_secs: f64,
        expires_at_ms: i64,
    ) {
        let cancelled = || flow.cancelled.load(Ordering::SeqCst);
        let mut interval = interval_secs;
        while !cancelled() {
            (self.0.sleep)(Duration::from_secs_f64(interval)).await;
            if cancelled() {
                return;
            }
            if (self.0.now)() >= expires_at_ms {
                flow.set(DeviceFlowStatus::Expired);
                return;
            }

            let form = [
                ("client_id", self.0.deps.client_id.as_str()),
                ("device_code", device_code.as_str()),
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
            ];
            let body = match self.post(ACCESS_TOKEN_URL, &form).await {
                Ok(body) => body,
                Err(e) => {
                    // A dropped connection shouldn't end a sign-in the user may be
                    // halfway through; the code's expiry still bounds the retries.
                    tracing::warn!("[github] device flow poll failed, retrying: {e}");
                    continue;
                }
            };
            if cancelled() {
                return;
            }

            if let Some(token) = body["access_token"].as_str() {
                let status = self.finish(token.to_string()).await;
                flow.set(status);
                return;
            }
            match body["error"].as_str() {
                Some("authorization_pending") => continue,
                Some("slow_down") => {
                    // GitHub sends the new minimum; adding 5s is what it asks for otherwise.
                    interval = Some(seconds(&body["interval"], 0.0))
                        .filter(|s| *s > 0.0)
                        .unwrap_or(interval + 5.0);
                }
                Some("expired_token") => {
                    flow.set(DeviceFlowStatus::Expired);
                    return;
                }
                Some("access_denied") => {
                    flow.set(DeviceFlowStatus::Denied);
                    return;
                }
                _ => {
                    flow.set(DeviceFlowStatus::Failed {
                        error: describe_oauth_error(&body, "Sign-in failed"),
                    });
                    return;
                }
            }
        }
    }

    /// Saves the token, then looks up whose it is. The lookup is only for display.
    async fn finish(&self, token: String) -> DeviceFlowStatus {
        if let Err(reason) = (self.0.deps.save_token)(token.clone()).await {
            tracing::error!("[github] saving the signed-in token failed: {reason}");
            return DeviceFlowStatus::Failed {
                error: format!("Signed in, but the token couldn't be saved: {reason}"),
            };
        }
        let login = match &self.0.deps.lookup_login {
            Some(lookup) => lookup(token).await.ok(),
            None => None,
        };
        DeviceFlowStatus::Authorized { login }
    }

    /// GitHub's OAuth endpoints answer JSON only when asked to.
    async fn post(&self, url: &str, form: &[(&str, &str)]) -> Result<Value, String> {
        let body = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(form)
            .finish();
        let request = HttpRequest::new(Method::POST, url.to_string())
            .header("accept", "application/json")
            .header("content-type", "application/x-www-form-urlencoded")
            .body(body.into_bytes());
        let path = url::Url::parse(url)
            .map(|u| u.path().to_string())
            .unwrap_or_default();
        let response = self
            .0
            .transport
            .send(request)
            .await
            .map_err(|e| e.message)?;
        if !response.ok() {
            return Err(format!("github {path} -> {}", response.status));
        }
        serde_json::from_slice(&response.body)
            .map_err(|e| format!("github {path} answered with no JSON: {e}"))
    }
}

/// A count of seconds from GitHub's reply, as `Number()` reads it: `default`
/// when absent, unreadable or not finite.
fn seconds(value: &Value, default: f64) -> f64 {
    let n = match value {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    };
    n.filter(|n| n.is_finite()).unwrap_or(default)
}

fn iso(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms)
        .unwrap_or_default()
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// The page the user is sent to, kept on github.com whatever the response says.
fn github_uri(value: &Value) -> String {
    value
        .as_str()
        .and_then(|raw| url::Url::parse(raw).ok())
        .filter(|url| url.scheme() == "https" && url.host_str() == Some("github.com"))
        .map(String::from)
        .unwrap_or_else(|| DEFAULT_VERIFICATION_URI.to_string())
}

fn describe_oauth_error(body: &Value, fallback: &str) -> String {
    match body["error"].as_str() {
        Some("device_flow_disabled") => {
            return "Device flow is turned off for this GitHub OAuth App. Enable it in the app's settings on GitHub."
                .into();
        }
        Some("incorrect_client_credentials") => {
            return "GitHub doesn't recognize this build's OAuth client ID.".into();
        }
        _ => {}
    }
    let description = if body["error_description"].is_null() {
        &body["error"]
    } else {
        &body["error_description"]
    };
    match description.as_str() {
        Some(description) => format!("{fallback}: {description}"),
        None => fallback.to_string(),
    }
}

#[cfg(test)]
#[path = "device_flow_tests.rs"]
mod tests;
