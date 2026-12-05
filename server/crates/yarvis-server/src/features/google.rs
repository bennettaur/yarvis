//! Google Calendar: the OAuth flow, the stored token, and the calendar routes.
//!
//! The user's browser opens Google's consent page, Google redirects to
//! [`callback_route`], and the token lands in the `google_tokens` table, one
//! row at most. The client id is a setting; the client secret is in the
//! secrets blob.

pub mod tools;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_db::Timestamp;

use super::events::{EventType, NewEvent, emit_event};
use super::mcp::{done_page, oauth_error_code};
use super::{MAX_CALLBACK_QUERY, QueryPairs, is_web_link, json_body, random_hex};
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::secret_blob::secret_from_root;

// Not overridable: it's the consent page the user's browser opens, not a
// request the server makes.
const AUTH_ENDPOINT: &str = "https://accounts.google.com/o/oauth2/v2/auth";

/// Read plus event-create. `calendar.events` is the narrowest scope Google
/// offers that allows creating an event (there is no create-only scope), so
/// the restraint is enforced here instead: this client has no update or delete
/// call, and the agent has no tool for one. Changing or cancelling a meeting
/// stays something the user does in their own calendar.
///
/// Widening the scope means existing tokens no longer cover it, so
/// [`scope_satisfied`] drives a re-consent prompt rather than failing a create
/// with an opaque 403.
pub const CALENDAR_SCOPE: &str = "https://www.googleapis.com/auth/calendar.events";

/// Whether a stored grant covers what we now ask for. A token minted against
/// the old read-only scope satisfies reading but not creating.
pub fn scope_satisfied(granted: Option<&str>) -> bool {
    granted
        .unwrap_or_default()
        .split_whitespace()
        .any(|s| s == CALENDAR_SCOPE)
}

/// Where the client sends token and Calendar API requests. Tests point them at
/// a local fake; `crate::endpoints` reads the demo's overrides, loopback only,
/// since the stored credentials go wherever these point.
#[derive(Clone, Debug)]
pub struct Endpoints {
    pub token: String,
    pub calendar: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            token: "https://oauth2.googleapis.com/token".into(),
            calendar: "https://www.googleapis.com/calendar/v3".into(),
        }
    }
}

/// Refresh a little early so a token doesn't expire mid-request.
const EXPIRY_SKEW_MS: i64 = 60_000;

/// An abandoned consent attempt stops being valid after this long.
const STATE_TTL: Duration = Duration::from_secs(5 * 60);
/// So many flows started without finishing can't grow the set without bound.
const MAX_PENDING_STATES: usize = 64;

/// A Google call that hangs can't hold a request open forever.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// The longest token lifetime believed, so a junk `expires_in` can't
/// overflow the expiry or keep a token forever. Google's are an hour.
const MAX_EXPIRES_IN_SECS: f64 = 24.0 * 60.0 * 60.0;

/// The process's Google state: the HTTP client, where it sends requests, and
/// the OAuth `state` nonces issued and not yet used.
#[derive(Clone)]
pub struct Google {
    http: reqwest::Client,
    pub endpoints: Arc<Endpoints>,
    /// CSRF protection between issuing the consent URL and handling the
    /// callback. In memory: the flow completes within one server run.
    pending_states: Arc<Mutex<Vec<(String, Instant)>>>,
}

impl Default for Google {
    fn default() -> Self {
        Self::new(Endpoints::default())
    }
}

impl Google {
    pub fn new(endpoints: Endpoints) -> Self {
        // No redirects: the token request carries the client secret, and a
        // redirect would send it on to wherever Google's answer pointed.
        yarvis_llm::http::ensure_crypto_provider();
        let http = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("couldn't build the HTTP client");
        Self {
            http,
            endpoints: Arc::new(endpoints),
            pending_states: Arc::default(),
        }
    }

    pub fn issue_state(&self) -> String {
        let now = Instant::now();
        let mut states = self
            .pending_states
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        states.retain(|(_, issued)| now.duration_since(*issued) <= STATE_TTL);
        while states.len() >= MAX_PENDING_STATES {
            states.remove(0);
        }
        let state = random_hex();
        states.push((state.clone(), now));
        state
    }

    /// Validates and uses up a state nonce; false if unknown or expired.
    pub fn consume_state(&self, state: &str) -> bool {
        let mut states = self
            .pending_states
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Some(at) = states.iter().position(|(s, _)| s == state) else {
            return false;
        };
        let (_, issued) = states.remove(at);
        issued.elapsed() <= STATE_TTL
    }

    fn client(&self, credentials: Credentials) -> CalendarClient<'_> {
        CalendarClient {
            google: self,
            credentials,
        }
    }
}

/// The OAuth client's id and secret.
pub struct Credentials {
    pub client_id: String,
    pub client_secret: String,
}

/// The client id from settings and the secret from the secrets blob, or
/// `None` until both are set. The secret is a blocking read (the Keychain,
/// `op`), so it runs off the async threads.
async fn credentials(state: &AppState) -> Result<Option<Credentials>, String> {
    let Some(client_id) = client_id(state) else {
        return Ok(None);
    };
    let secrets = state.secrets.clone();
    let client_secret = tokio::task::spawn_blocking(move || {
        let root = secrets.read_root()?;
        Ok::<_, String>(secret_from_root(&root, "google_client_secret"))
    })
    .await
    .map_err(|e| e.to_string())??;
    Ok(client_secret.map(|client_secret| Credentials {
        client_id,
        client_secret,
    }))
}

fn client_id(state: &AppState) -> Option<String> {
    state
        .settings
        .snapshot()
        .google_client_id
        .filter(|s| !s.is_empty())
}

/// A client for the agent's calendar tools, or `None` until the integration
/// is set up.
pub async fn tool_client(state: &AppState) -> Result<Option<CalendarClient<'_>>, String> {
    Ok(credentials(state).await?.map(|c| state.google.client(c)))
}

/// A client, or a 400 while the integration isn't set up, which is what the
/// app expects then. A secrets store that can't be read is a 503: the user
/// fixes it by unlocking, not by configuring.
async fn require_client(state: &AppState) -> ApiResult<CalendarClient<'_>> {
    match credentials(state).await {
        Ok(Some(credentials)) => Ok(state.google.client(credentials)),
        Ok(None) => Err(not_configured()),
        Err(e) => Err(ApiError::new(StatusCode::SERVICE_UNAVAILABLE, e)),
    }
}

fn not_configured() -> ApiError {
    ApiError::bad_request("google oauth not configured")
}

/// Builds the Google consent URL. `access_type=offline` and `prompt=consent`
/// make sure a refresh token comes back, so the integration keeps working
/// unattended.
pub fn build_auth_url(client_id: &str, redirect_uri: &str, state: &str) -> String {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("client_id", client_id)
        .append_pair("redirect_uri", redirect_uri)
        .append_pair("response_type", "code")
        .append_pair("scope", CALENDAR_SCOPE)
        .append_pair("access_type", "offline")
        .append_pair("prompt", "consent")
        .append_pair("state", state)
        .finish();
    format!("{AUTH_ENDPOINT}?{query}")
}

/// Where Google sends the user back after consent. On a server reached from
/// other machines it is the server's public origin, which needs a Google "Web
/// application" client with that redirect registered. Otherwise it is this
/// server's loopback port, which a "Desktop app" client accepts on any port.
pub fn redirect_uri(state: &AppState) -> String {
    match state.config.auth.public_origin() {
        Some(origin) => format!("{origin}{CALLBACK_PATH}"),
        None => format!(
            "http://127.0.0.1:{}{CALLBACK_PATH}",
            state.config.server.bind.port()
        ),
    }
}

pub const CALLBACK_PATH: &str = "/api/oauth/google/callback";

pub struct TokenResponse {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub scope: Option<String>,
    /// Epoch ms when the access token expires.
    pub expires_at_ms: i64,
}

fn to_token_response(data: &Value) -> Result<TokenResponse, String> {
    let access_token = data["access_token"]
        .as_str()
        .ok_or("google's token response has no access_token")?
        .to_string();
    let expires_in = match &data["expires_in"] {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
    .filter(|n| n.is_finite())
    .unwrap_or(3600.0)
    .clamp(0.0, MAX_EXPIRES_IN_SECS);
    Ok(TokenResponse {
        access_token,
        refresh_token: data["refresh_token"].as_str().map(str::to_string),
        scope: data["scope"].as_str().map(str::to_string),
        expires_at_ms: chrono::Utc::now().timestamp_millis() + (expires_in * 1000.0) as i64,
    })
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Attachment {
    pub title: String,
    pub url: String,
    #[serde(rename = "mimeType")]
    pub mime_type: Option<String>,
}

/// An event in the flat shape the app reads.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CalendarEvent {
    pub id: String,
    pub title: String,
    /// ISO start; date-only for all-day events.
    pub start: String,
    pub end: String,
    pub all_day: bool,
    pub location: Option<String>,
    /// Google Meet or other video link when present.
    pub meet_link: Option<String>,
    pub html_link: Option<String>,
    /// The user's own RSVP, or `None` on an event with no guest list.
    pub response: Option<String>,
    /// The organizer marked the user's attendance optional.
    pub optional: bool,
    /// Files attached to the event, such as the Gemini notes Meet adds after
    /// a call.
    pub attachments: Vec<Attachment>,
}

fn str_of(v: &Value) -> Option<String> {
    v.as_str().map(str::to_string)
}

/// The best video link Google attaches to an event, if any. Web links only:
/// it ends up behind a Join button, and an alarm with any other link never
/// rings.
fn meet_link(item: &Value) -> Option<String> {
    if let Some(link) = item["hangoutLink"]
        .as_str()
        .filter(|s| !s.is_empty() && is_web_link(s))
    {
        return Some(link.to_string());
    }
    item["conferenceData"]["entryPoints"]
        .as_array()?
        .iter()
        .find(|e| e["entryPointType"] == "video")
        .and_then(|e| str_of(&e["uri"]))
        .filter(|link| is_web_link(link))
}

/// Normalizes a Calendar API event resource into [`CalendarEvent`].
pub fn to_calendar_event(item: &Value) -> CalendarEvent {
    let truthy = |v: &Value| v.as_str().is_some_and(|s| !s.is_empty());
    let all_day = truthy(&item["start"]["date"]) && !truthy(&item["start"]["dateTime"]);
    let own = item["attendees"]
        .as_array()
        .and_then(|a| a.iter().find(|a| a["self"] == true));
    let when = |side: &str| {
        str_of(&item[side]["dateTime"])
            .or_else(|| str_of(&item[side]["date"]))
            .unwrap_or_default()
    };
    let attachments = item["attachments"]
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(|a| {
                    let url = a["fileUrl"].as_str().filter(|u| is_web_link(u))?;
                    Some(Attachment {
                        title: str_of(&a["title"]).unwrap_or_else(|| "(untitled)".into()),
                        url: url.to_string(),
                        mime_type: str_of(&a["mimeType"]),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    CalendarEvent {
        id: str_of(&item["id"]).unwrap_or_default(),
        title: str_of(&item["summary"]).unwrap_or_else(|| "(no title)".into()),
        start: when("start"),
        end: when("end"),
        all_day,
        location: str_of(&item["location"]),
        meet_link: meet_link(item),
        html_link: str_of(&item["htmlLink"]),
        response: own.and_then(|a| str_of(&a["responseStatus"])),
        optional: own.is_some_and(|a| a["optional"] == true),
        attachments,
    }
}

/// A new event for [`CalendarClient::create_event`].
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewCalendarEvent {
    pub title: String,
    /// ISO instant, or a date for an all-day event.
    pub start: String,
    pub end: String,
    pub all_day: Option<bool>,
    pub description: Option<String>,
    pub location: Option<String>,
    pub attendees: Option<Vec<String>>,
    /// Asks Google to mint a Meet link.
    pub conference_link: Option<bool>,
}

#[derive(Default)]
pub struct ListOptions {
    /// Now when unset, for upcoming events.
    pub time_min: Option<String>,
    pub time_max: Option<String>,
    pub max_results: Option<u32>,
}

/// Talks to Google's token endpoint and the Calendar API with one OAuth
/// client's credentials.
pub struct CalendarClient<'a> {
    google: &'a Google,
    credentials: Credentials,
}

impl CalendarClient<'_> {
    fn events_url(&self) -> String {
        format!(
            "{}/calendars/primary/events",
            self.google.endpoints.calendar
        )
    }

    async fn token_request(
        &self,
        form: &[(&str, &str)],
        what: &str,
    ) -> Result<TokenResponse, String> {
        let body = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(form)
            .append_pair("client_id", &self.credentials.client_id)
            .append_pair("client_secret", &self.credentials.client_secret)
            .finish();
        let res = self
            .google
            .http
            .post(&self.google.endpoints.token)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(body)
            .send()
            .await
            .map_err(|e| e.without_url().to_string())?;
        if !res.status().is_success() {
            return Err(format!("google {what} -> {}", res.status().as_u16()));
        }
        to_token_response(&read_json(res).await?)
    }

    /// Exchanges an authorization code for access and refresh tokens.
    pub async fn exchange_code(
        &self,
        code: &str,
        redirect_uri: &str,
    ) -> Result<TokenResponse, String> {
        self.token_request(
            &[
                ("code", code),
                ("redirect_uri", redirect_uri),
                ("grant_type", "authorization_code"),
            ],
            "token exchange",
        )
        .await
    }

    /// Trades a refresh token for a fresh access token (no new refresh token).
    pub async fn refresh(&self, refresh_token: &str) -> Result<TokenResponse, String> {
        self.token_request(
            &[
                ("refresh_token", refresh_token),
                ("grant_type", "refresh_token"),
            ],
            "token refresh",
        )
        .await
    }

    /// Events on the primary calendar, soonest first.
    pub async fn list_events(
        &self,
        access_token: &str,
        options: ListOptions,
    ) -> Result<Vec<CalendarEvent>, String> {
        let time_min = options
            .time_min
            .unwrap_or_else(|| Timestamp::now().to_js_string());
        let max_results = options.max_results.unwrap_or(20).to_string();
        let mut pairs = vec![
            ("timeMin", time_min.as_str()),
            ("singleEvents", "true"),
            ("orderBy", "startTime"),
            ("maxResults", max_results.as_str()),
        ];
        if let Some(time_max) = &options.time_max {
            pairs.push(("timeMax", time_max));
        }
        let query = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(pairs)
            .finish();
        let res = self
            .google
            .http
            .get(format!("{}?{query}", self.events_url()))
            .bearer_auth(access_token)
            .send()
            .await
            .map_err(|e| e.without_url().to_string())?;
        if !res.status().is_success() {
            return Err(format!(
                "google calendar events -> {}",
                res.status().as_u16()
            ));
        }
        let data = read_json(res).await?;
        Ok(data["items"]
            .as_array()
            .map(|items| items.iter().map(to_calendar_event).collect())
            .unwrap_or_default())
    }

    /// One event on the primary calendar, or `None` when there is no such
    /// event (or it was deleted).
    pub async fn get_event(
        &self,
        access_token: &str,
        id: &str,
    ) -> Result<Option<CalendarEvent>, String> {
        let id: String = url::form_urlencoded::byte_serialize(id.as_bytes()).collect();
        let res = self
            .google
            .http
            .get(format!("{}/{id}", self.events_url()))
            .bearer_auth(access_token)
            .send()
            .await
            .map_err(|e| e.without_url().to_string())?;
        match res.status().as_u16() {
            404 | 410 => Ok(None),
            code if !res.status().is_success() => Err(format!("google calendar event -> {code}")),
            _ => Ok(Some(to_calendar_event(&read_json(res).await?))),
        }
    }

    /// Creates an event on the primary calendar. The only write: there is no
    /// update or delete, so a mistaken create can be fixed by the user, but
    /// nothing already on their calendar can be moved or removed by an agent.
    pub async fn create_event(
        &self,
        access_token: &str,
        input: &NewCalendarEvent,
    ) -> Result<CalendarEvent, String> {
        let all_day = input.all_day.unwrap_or(false);
        let when = |value: &str| {
            if all_day {
                json!({ "date": value.chars().take(10).collect::<String>() })
            } else {
                json!({ "dateTime": value })
            }
        };
        let mut body = json!({
            "summary": input.title,
            "start": when(&input.start),
            "end": when(&input.end),
        });
        if let Some(description) = input.description.as_deref().filter(|s| !s.is_empty()) {
            body["description"] = json!(description);
        }
        if let Some(location) = input.location.as_deref().filter(|s| !s.is_empty()) {
            body["location"] = json!(location);
        }
        if let Some(attendees) = input.attendees.as_ref().filter(|a| !a.is_empty()) {
            body["attendees"] = attendees
                .iter()
                .map(|email| json!({ "email": email }))
                .collect();
        }
        let conference = input.conference_link.unwrap_or(false);
        if conference {
            body["conferenceData"] = json!({ "createRequest": { "requestId": random_hex() } });
        }
        // Google ignores conferenceData without this parameter.
        let url = if conference {
            format!("{}?conferenceDataVersion=1", self.events_url())
        } else {
            self.events_url()
        };
        let res = self
            .google
            .http
            .post(url)
            .bearer_auth(access_token)
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
            .await
            .map_err(|e| e.without_url().to_string())?;
        if !res.status().is_success() {
            return Err(format!(
                "google calendar create -> {}",
                res.status().as_u16()
            ));
        }
        Ok(to_calendar_event(&read_json(res).await?))
    }
}

async fn read_json(res: reqwest::Response) -> Result<Value, String> {
    let bytes = res.bytes().await.map_err(|e| e.without_url().to_string())?;
    serde_json::from_slice(&bytes).map_err(|e| format!("google answered with bad JSON: {e}"))
}

/// The stored token. No `Debug`, so a token can't end up in a log line.
#[derive(sqlx::FromRow)]
pub struct GoogleToken {
    /// The row a refresh updates.
    pub id: Uuid,
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub scope: Option<String>,
    pub expires_at: Option<Timestamp>,
}

/// The stored token row (most recent), or `None` if not connected.
pub async fn get_stored_token(db: &PgPool) -> sqlx::Result<Option<GoogleToken>> {
    sqlx::query_as(
        "SELECT id, access_token, refresh_token, scope, expires_at FROM google_tokens
         ORDER BY created_at DESC LIMIT 1",
    )
    .fetch_optional(db)
    .await
}

fn expires_at(token: &TokenResponse) -> Option<Timestamp> {
    chrono::DateTime::from_timestamp_millis(token.expires_at_ms).map(Timestamp)
}

/// Stores a newly granted token as the single connected account, replacing
/// any other. The table lock makes two sign-ins finishing at once leave one
/// row, and holds off a refresh until the swap is done.
pub async fn save_token(db: &PgPool, token: &TokenResponse) -> sqlx::Result<()> {
    let mut tx = db.begin().await?;
    sqlx::query("LOCK TABLE google_tokens IN SHARE ROW EXCLUSIVE MODE")
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM google_tokens")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO google_tokens (access_token, refresh_token, scope, expires_at, updated_at)
         VALUES ($1, $2, $3, $4, now())",
    )
    .bind(&token.access_token)
    .bind(&token.refresh_token)
    .bind(&token.scope)
    .bind(expires_at(token))
    .execute(&mut *tx)
    .await?;
    tx.commit().await
}

/// Writes a refreshed token over row `id`. A refresh answer usually leaves
/// out the refresh token and may leave out the scope, so those stay as they
/// were. Returns false when the row is gone: a disconnect made during the
/// refresh wins, and a second refresh can't add a row.
pub async fn update_token(db: &PgPool, id: Uuid, token: &TokenResponse) -> sqlx::Result<bool> {
    let result = sqlx::query(
        "UPDATE google_tokens SET access_token = $1,
           refresh_token = coalesce($2, refresh_token), scope = coalesce($3, scope),
           expires_at = $4, updated_at = now()
         WHERE id = $5",
    )
    .bind(&token.access_token)
    .bind(&token.refresh_token)
    .bind(&token.scope)
    .bind(expires_at(token))
    .bind(id)
    .execute(db)
    .await?;
    Ok(result.rows_affected() > 0)
}

pub async fn clear_token(db: &PgPool) -> sqlx::Result<()> {
    sqlx::query("DELETE FROM google_tokens")
        .execute(db)
        .await
        .map(drop)
}

/// A valid access token, refreshed with the stored refresh token when the
/// current one is expired or about to be. Fails when not connected or when
/// the refresh fails.
pub async fn get_valid_access_token(
    db: &PgPool,
    client: &CalendarClient<'_>,
) -> Result<String, String> {
    let stored = get_stored_token(db).await.map_err(|e| e.to_string())?;
    valid_access_token(db, client, stored).await
}

/// [`get_valid_access_token`] for a token the caller already read.
async fn valid_access_token(
    db: &PgPool,
    client: &CalendarClient<'_>,
    stored: Option<GoogleToken>,
) -> Result<String, String> {
    const NOT_CONNECTED: &str = "google calendar not connected";
    let mut stored = stored.ok_or(NOT_CONNECTED)?;
    // A second pass only when the row was replaced during the refresh.
    for _ in 0..2 {
        let expires_at = stored.expires_at.map_or(0, |t| t.0.timestamp_millis());
        if chrono::Utc::now().timestamp_millis() < expires_at - EXPIRY_SKEW_MS {
            return Ok(stored.access_token);
        }
        let refresh_token = stored
            .refresh_token
            .ok_or("google access token expired and no refresh token stored")?;
        let refreshed = client.refresh(&refresh_token).await?;
        if update_token(db, stored.id, &refreshed)
            .await
            .map_err(|e| e.to_string())?
        {
            return Ok(refreshed.access_token);
        }
        // The row is gone. The sidecar saves a token by deleting the row and
        // inserting a new one, so a reconnect may have replaced it.
        stored = get_stored_token(db)
            .await
            .map_err(|e| e.to_string())?
            .ok_or(NOT_CONNECTED)?;
    }
    Err(NOT_CONNECTED.into())
}

/// The calendar routes, under `/api/calendar`.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/status", get(status_route))
        .route("/auth-url", get(auth_url_route))
        .route("/events", get(list_events_route).post(create_event_route))
        .route("/disconnect", post(disconnect_route))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Status {
    configured: bool,
    connected: bool,
    scope: Option<String>,
    can_create_events: bool,
}

async fn status_route(State(state): State<AppState>) -> ApiResult<Json<Status>> {
    let db = state.db.pool()?;
    let (credentials, token) = tokio::join!(credentials(&state), get_stored_token(db));
    let configured = match credentials {
        Ok(credentials) => credentials.is_some(),
        Err(e) => {
            tracing::warn!("[calendar] couldn't read the client secret: {e}");
            false
        }
    };
    let token = token?;
    Ok(Json(Status {
        configured,
        connected: token.is_some(),
        // A grant made before the scope widened can read but not create, and
        // the only fix is re-consent, so the UI needs to know before a create
        // fails.
        can_create_events: token
            .as_ref()
            .is_some_and(|t| scope_satisfied(t.scope.as_deref())),
        scope: token.and_then(|t| t.scope),
    }))
}

async fn auth_url_route(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let client_id = client_id(&state).ok_or_else(not_configured)?;
    let url = build_auth_url(
        &client_id,
        &redirect_uri(&state),
        &state.google.issue_state(),
    );
    Ok(Json(json!({ "url": url })))
}

/// A failed Google call is a 502, so the app can tell Google's failure from
/// its own request being wrong.
fn upstream(e: String) -> ApiError {
    ApiError::new(StatusCode::BAD_GATEWAY, e)
}

/// The `max` query as a page size: up to 250, since a month grid can hold
/// many events, and 20 for anything not a number. Parsed the way JavaScript's
/// `Number()` reads it, which is what the app's callers were written against.
fn page_size(raw: Option<&str>) -> u32 {
    let raw = raw.unwrap_or("20").trim();
    let n = if raw.is_empty() {
        Some(0.0)
    } else {
        raw.parse::<f64>().ok()
    };
    match n.filter(|n| n.is_finite()) {
        Some(n) => n.trunc().clamp(1.0, 250.0) as u32,
        None => 20,
    }
}

async fn list_events_route(
    State(state): State<AppState>,
    query: QueryPairs,
) -> ApiResult<Json<Vec<CalendarEvent>>> {
    // Both reads at once; their errors are still reported in this order:
    // not configured, a bad query, then the database.
    let db = state.db.pool();
    let read_token = async {
        match db {
            Ok(db) => get_stored_token(db).await.map_err(ApiError::from),
            Err(e) => Err(ApiError::from(e)),
        }
    };
    let (client, token) = tokio::join!(require_client(&state), read_token);
    let client = client?;
    let time_min = query.get("timeMin").map(str::to_string);
    let time_max = query.get("timeMax").map(str::to_string);
    let valid = |v: &Option<String>| v.as_deref().is_none_or(|v| Timestamp::parse(v).is_some());
    if !valid(&time_min) || !valid(&time_max) {
        return Err(ApiError::bad_request(
            "timeMin/timeMax must be ISO timestamps",
        ));
    }
    let (db, token) = (state.db.pool()?, token?);
    let access_token = valid_access_token(db, &client, token)
        .await
        .map_err(upstream)?;
    let options = ListOptions {
        time_min,
        time_max,
        max_results: Some(page_size(query.get("max"))),
    };
    let events = client
        .list_events(&access_token, options)
        .await
        .map_err(upstream)?;
    Ok(Json(events))
}

/// zod's limits from the sidecar's schema, in code points. Attendees are
/// capped because this is the one route that sends mail on the user's behalf:
/// Google notifies everyone invited.
const MAX_TITLE_LEN: usize = 300;
const MAX_DESCRIPTION_LEN: usize = 4000;
const MAX_LOCATION_LEN: usize = 500;
const MAX_ATTENDEES: usize = 25;

fn check_new_event(event: &NewCalendarEvent) -> ApiResult<()> {
    let too_long = |field: &str, value: Option<&str>, max: usize| match value {
        Some(v) if v.chars().count() > max => Err(ApiError::bad_request(format!(
            "{field} is longer than {max} characters"
        ))),
        _ => Ok(()),
    };
    if event.title.is_empty() {
        return Err(ApiError::bad_request("title can't be empty"));
    }
    too_long("title", Some(&event.title), MAX_TITLE_LEN)?;
    too_long(
        "description",
        event.description.as_deref(),
        MAX_DESCRIPTION_LEN,
    )?;
    too_long("location", event.location.as_deref(), MAX_LOCATION_LEN)?;
    for (field, value) in [("start", &event.start), ("end", &event.end)] {
        if Timestamp::parse(value).is_none() {
            return Err(ApiError::bad_request(format!(
                "{field} must be a timestamp or date"
            )));
        }
    }
    if let Some(attendees) = &event.attendees {
        if attendees.len() > MAX_ATTENDEES {
            return Err(ApiError::bad_request(format!(
                "at most {MAX_ATTENDEES} attendees"
            )));
        }
        if let Some(bad) = attendees.iter().find(|a| !is_email(a)) {
            return Err(ApiError::bad_request(format!(
                "not an email address: {bad}"
            )));
        }
    }
    Ok(())
}

/// zod 4's `.email()` pattern, by hand: a local part of letters, digits and
/// `_'+-.` that doesn't start or end with a dot or hold `..`, then a domain of
/// labels that don't start with a hyphen and a letters-only TLD of two or more.
fn is_email(s: &str) -> bool {
    let Some((local, domain)) = s.split_once('@') else {
        return false;
    };
    let local_ok = !local.is_empty()
        && !local.starts_with('.')
        && !local.ends_with('.')
        && !s.contains("..")
        && local
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_'+-.".contains(c))
        && !local.ends_with('\'');
    let labels: Vec<&str> = domain.split('.').collect();
    let Some((tld, rest)) = labels.split_last() else {
        return false;
    };
    let domain_ok = !rest.is_empty()
        && tld.len() >= 2
        && tld.chars().all(|c| c.is_ascii_alphabetic())
        && rest.iter().all(|label| {
            label
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric())
                && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        });
    local_ok && domain_ok
}

/// Creates an event on the primary calendar. There is deliberately no update
/// or delete counterpart: the agent can put something on the calendar, and
/// only the user can move or cancel it.
async fn create_event_route(
    State(state): State<AppState>,
    body: Bytes,
) -> ApiResult<(StatusCode, Json<CalendarEvent>)> {
    let client = require_client(&state).await?;
    let input: NewCalendarEvent = json_body(&body)?;
    check_new_event(&input)?;
    let db = state.db.pool()?;
    let token = get_stored_token(db)
        .await?
        .ok_or_else(|| ApiError::bad_request("calendar not connected"))?;
    if !scope_satisfied(token.scope.as_deref()) {
        return Err(ApiError::forbidden(
            "calendar is connected read-only; reconnect to allow creating events",
        ));
    }
    let access_token = valid_access_token(db, &client, Some(token))
        .await
        .map_err(upstream)?;
    let event = client
        .create_event(&access_token, &input)
        .await
        .map_err(upstream)?;
    emit_event(
        db,
        NewEvent {
            source: Some("calendar"),
            payload: Some(json!({
                "eventId": event.id, "title": event.title, "start": event.start
            })),
            ..NewEvent::new(EventType::CalendarEventCreated)
        },
    )
    .await;
    Ok((StatusCode::CREATED, Json(event)))
}

async fn disconnect_route(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    clear_token(state.db.pool()?).await?;
    Ok(Json(json!({ "ok": true })))
}

/// Where Google sends the browser back. Unauthenticated, since the redirect
/// can't carry a device token: it accepts only a `state` this server issued,
/// exchanges the code, and stores the token.
pub async fn callback_route(State(state): State<AppState>, uri: Uri) -> Response {
    let raw = uri.query().unwrap_or_default();
    if raw.len() > MAX_CALLBACK_QUERY {
        return ApiError::bad_request("the callback's query is too long").into_response();
    }
    let query: Vec<(String, String)> = url::form_urlencoded::parse(raw.as_bytes())
        .into_owned()
        .collect();
    let get = |key: &str| {
        query
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
            .filter(|v| !v.is_empty())
    };
    if let Some(err) = get("error") {
        return done_page(
            StatusCode::BAD_REQUEST,
            &format!("Authorization failed{}.", oauth_error_code(err)),
        );
    }
    let (Some(code), Some(nonce)) = (get("code"), get("state")) else {
        return done_page(StatusCode::BAD_REQUEST, "Invalid or expired authorization.");
    };
    if !state.google.consume_state(nonce) {
        return done_page(StatusCode::BAD_REQUEST, "Invalid or expired authorization.");
    }
    let (client, db) = match (credentials(&state).await, state.db.pool()) {
        (Ok(Some(credentials)), Ok(db)) => (state.google.client(credentials), db),
        _ => {
            return done_page(
                StatusCode::BAD_REQUEST,
                "Calendar integration is not configured.",
            );
        }
    };
    let saved = match client.exchange_code(code, &redirect_uri(&state)).await {
        Ok(token) => save_token(db, &token).await.map_err(|e| e.to_string()),
        Err(e) => Err(e),
    };
    match saved {
        Ok(()) => done_page(
            StatusCode::OK,
            "Calendar connected. You can close this tab.",
        ),
        // The detail goes to the log, not to whoever holds the browser tab.
        Err(e) => {
            tracing::warn!("[calendar] connecting failed: {e}");
            done_page(
                StatusCode::BAD_GATEWAY,
                "Token exchange failed. Check the server log, then try again.",
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emails_as_zod_reads_them() {
        for ok in ["a@x.example", "first.last+tag@mail.co.uk", "o'neil@x.io"] {
            assert!(is_email(ok), "{ok}");
        }
        for bad in [
            "not-an-email",
            "@x.example",
            "a@x",
            ".a@x.example",
            "a.@x.example",
            "a..b@x.example",
            "a@-x.example",
            "a@x.c0m",
            "a b@x.example",
        ] {
            assert!(!is_email(bad), "{bad}");
        }
    }

    #[test]
    fn the_page_size_follows_javascript_number_parsing() {
        assert_eq!(page_size(None), 20);
        assert_eq!(page_size(Some("1000")), 250);
        assert_eq!(page_size(Some("0")), 1);
        assert_eq!(page_size(Some("")), 1);
        assert_eq!(page_size(Some("abc")), 20);
        assert_eq!(page_size(Some("7.9")), 7);
        assert_eq!(page_size(Some("-3")), 1);
    }

    #[test]
    fn scope_is_matched_by_whole_word() {
        assert!(scope_satisfied(Some(&format!("openid {CALENDAR_SCOPE}"))));
        assert!(!scope_satisfied(Some(
            "https://www.googleapis.com/auth/calendar.readonly"
        )));
        assert!(!scope_satisfied(None));
    }
}
