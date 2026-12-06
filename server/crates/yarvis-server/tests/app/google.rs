//! Ported from `sidecar/src/google/calendarRoutes.test.ts`,
//! `sidecar/src/google/service.test.ts` and the parts of
//! `sidecar/src/google/client.test.ts` the routes use. Google is a local
//! server that records each request and answers what the test set.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use yarvis_server::features::google::*;
use yarvis_server::secret_blob::{SecretBlob, Store};
use yarvis_server::secret_store::memory::MemoryBackend;
use yarvis_server::settings::SettingsStore;

use crate::common::features::Api;

const EVENTS_PATH: &str = "/calendar/v3/calendars/primary/events";
const READONLY: &str = "https://www.googleapis.com/auth/calendar.readonly";

#[derive(Clone, Debug)]
struct Seen {
    method: Method,
    path: String,
    query: HashMap<String, String>,
    auth: Option<String>,
    body: String,
}

impl Seen {
    fn form(&self) -> HashMap<String, String> {
        url::form_urlencoded::parse(self.body.as_bytes())
            .into_owned()
            .collect()
    }
}

/// A reply the fake sends: JSON, or a bare error status.
#[derive(Clone)]
enum Reply {
    Json(Value),
    Status(u16),
}

#[derive(Clone, Default)]
struct Fake {
    seen: Arc<Mutex<Vec<Seen>>>,
    replies: Arc<Mutex<HashMap<String, Reply>>>,
    /// SQL to run once, on the next request, before replying: a write another
    /// process makes while a request to Google is in flight.
    meanwhile: Arc<Mutex<Option<(sqlx::PgPool, String)>>>,
}

impl Fake {
    fn reply(&self, method: &str, path: &str, reply: Reply) {
        self.replies
            .lock()
            .unwrap()
            .insert(format!("{method} {path}"), reply);
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    fn last(&self) -> Seen {
        self.seen().pop().expect("google wasn't called")
    }
}

async fn fake_google(State(fake): State<Fake>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let body: Bytes = body.collect().await.unwrap().to_bytes();
    let seen = Seen {
        method: parts.method.clone(),
        path: parts.uri.path().to_string(),
        query: url::form_urlencoded::parse(parts.uri.query().unwrap_or_default().as_bytes())
            .into_owned()
            .collect(),
        auth: parts
            .headers
            .get("authorization")
            .map(|v| v.to_str().unwrap().to_string()),
        body: String::from_utf8_lossy(&body).into_owned(),
    };
    fake.seen.lock().unwrap().push(seen);
    let meanwhile = fake.meanwhile.lock().unwrap().take();
    if let Some((db, sql)) = meanwhile {
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
            .execute(&db)
            .await
            .unwrap();
    }
    let key = format!("{} {}", parts.method, parts.uri.path());
    match fake.replies.lock().unwrap().get(&key).cloned() {
        Some(Reply::Json(v)) => axum::Json(v).into_response(),
        Some(Reply::Status(s)) => (StatusCode::from_u16(s).unwrap(), "nope").into_response(),
        None => (StatusCode::NOT_FOUND, "not found").into_response(),
    }
}

/// An app with the calendar integration set up and Google faked, or with no
/// client id or secret when `configured` is false.
struct Setup {
    api: Api,
    google: Fake,
    _dir: tempfile::TempDir,
}

async fn setup(configured: bool) -> Setup {
    let google = Fake::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = axum::Router::new()
        .fallback(fake_google)
        .with_state(google.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let dir = tempfile::tempdir().unwrap();
    let settings_path = dir.path().join("settings.json");
    let (settings, secrets) = if configured {
        (
            r#"{"googleClientId":"cid"}"#,
            r#"{"google_client_secret":"csecret"}"#,
        )
    } else {
        ("{}", "{}")
    };
    std::fs::write(&settings_path, settings).unwrap();
    let settings = SettingsStore::new(settings_path);

    let mut api = Api::new().await;
    api.state.secrets = SecretBlob::with_store(
        Store {
            label: "the test store",
            backend: MemoryBackend::holding(secrets),
        },
        settings.clone(),
    );
    api.state.settings = settings;
    api.state.google = Google::new(Endpoints {
        token: format!("{base}/token"),
        calendar: format!("{base}/calendar/v3"),
    });
    Setup {
        api,
        google,
        _dir: dir,
    }
}

async fn connect(api: &Api, scope: &str, expires_in_ms: i64, refresh: Option<&str>) {
    sqlx::query(
        "INSERT INTO google_tokens (access_token, refresh_token, scope, expires_at)
         VALUES ('stored-at', $1, $2, now() + make_interval(secs => $3::float8 / 1000))",
    )
    .bind(refresh)
    .bind(scope)
    .bind(expires_in_ms as f64)
    .execute(api.db())
    .await
    .unwrap();
}

async fn connected(api: &Api) {
    connect(api, CALENDAR_SCOPE, 3_600_000, Some("stored-rt")).await;
}

fn standup() -> Value {
    json!({
        "id": "e1",
        "summary": "Standup",
        "start": { "dateTime": "2026-05-25T09:00:00Z" },
        "end": { "dateTime": "2026-05-25T09:15:00Z" },
        "hangoutLink": "https://meet.google.com/abc",
    })
}

async fn token_rows(api: &Api) -> Vec<(String, Option<String>, Option<String>)> {
    sqlx::query_as("SELECT access_token, refresh_token, scope FROM google_tokens")
        .fetch_all(api.db())
        .await
        .unwrap()
}

// Status.

#[tokio::test]
async fn reports_an_integration_with_no_credentials_and_no_connection() {
    let s = setup(false).await;
    let (status, body) = s.api.get("/api/calendar/status").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({ "configured": false, "connected": false, "scope": null, "canCreateEvents": false })
    );
}

#[tokio::test]
async fn reports_a_connection_that_can_create_events() {
    let s = setup(true).await;
    connected(&s.api).await;
    let (_, body) = s.api.get("/api/calendar/status").await;
    assert_eq!(
        body,
        json!({
            "configured": true,
            "connected": true,
            "scope": CALENDAR_SCOPE,
            "canCreateEvents": true,
        })
    );
}

#[tokio::test]
async fn reports_a_read_only_grant_as_unable_to_create_events() {
    let s = setup(true).await;
    connect(&s.api, READONLY, 3_600_000, Some("rt")).await;
    let (_, body) = s.api.get("/api/calendar/status").await;
    assert_eq!(body["canCreateEvents"], false);
    assert_eq!(body["scope"], READONLY);
}

// The consent URL.

#[tokio::test]
async fn the_auth_url_needs_a_client_id() {
    let s = setup(false).await;
    let (status, body) = s.api.get("/api/calendar/auth-url").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({ "error": "google oauth not configured" }));
}

fn url_params(url: &str) -> (String, HashMap<String, String>) {
    let url = url::Url::parse(url).unwrap();
    let base = format!("{}{}", url.origin().ascii_serialization(), url.path());
    (base, url.query_pairs().into_owned().collect())
}

#[tokio::test]
async fn asks_for_offline_access_to_the_calendar_with_a_fresh_state() {
    let s = setup(true).await;
    let (_, first) = s.api.get("/api/calendar/auth-url").await;
    let (_, second) = s.api.get("/api/calendar/auth-url").await;
    let (base, first) = url_params(first["url"].as_str().unwrap());
    let (_, second) = url_params(second["url"].as_str().unwrap());

    assert_eq!(base, "https://accounts.google.com/o/oauth2/v2/auth");
    assert_eq!(first["client_id"], "cid");
    assert_eq!(first["response_type"], "code");
    assert_eq!(first["scope"], CALENDAR_SCOPE);
    assert_eq!(first["access_type"], "offline");
    assert_eq!(first["prompt"], "consent");
    let state = &first["state"];
    assert_eq!(state.len(), 32);
    assert!(state.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_ne!(state, &second["state"]);
}

#[tokio::test]
async fn redirects_to_the_loopback_callback_for_a_desktop_client() {
    let s = setup(true).await;
    let (_, body) = s.api.get("/api/calendar/auth-url").await;
    let (_, params) = url_params(body["url"].as_str().unwrap());
    let port = s.api.state.config.server.bind.port();
    assert_eq!(
        params["redirect_uri"],
        format!("http://127.0.0.1:{port}/api/oauth/google/callback")
    );
}

// Listing events.

#[tokio::test]
async fn listing_needs_the_integration_configured() {
    let s = setup(false).await;
    assert_eq!(
        s.api.get("/api/calendar/events").await.0,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn listing_answers_502_while_the_calendar_isnt_connected() {
    let s = setup(true).await;
    let (status, body) = s.api.get("/api/calendar/events").await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(body, json!({ "error": "google calendar not connected" }));
}

#[tokio::test]
async fn rejects_a_time_range_that_isnt_iso() {
    let s = setup(true).await;
    let (status, body) = s.api.get("/api/calendar/events?timeMin=not-a-date").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().unwrap().contains("ISO"));
    let (status, _) = s.api.get("/api/calendar/events?timeMax=garbage").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn lists_events_with_the_stored_token_and_the_requested_range() {
    let s = setup(true).await;
    connected(&s.api).await;
    s.google.reply(
        "GET",
        EVENTS_PATH,
        Reply::Json(json!({ "items": [standup()] })),
    );

    let (status, events) = s
        .api
        .get("/api/calendar/events?timeMin=2026-05-25T00:00:00.000Z&timeMax=2026-05-26T00:00:00.000Z&max=50")
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        events,
        json!([{
            "id": "e1",
            "title": "Standup",
            "start": "2026-05-25T09:00:00Z",
            "end": "2026-05-25T09:15:00Z",
            "allDay": false,
            "location": null,
            "meetLink": "https://meet.google.com/abc",
            "htmlLink": null,
            "response": null,
            "optional": false,
            "attachments": [],
        }])
    );
    let call = s.google.last();
    assert_eq!(call.auth.as_deref(), Some("Bearer stored-at"));
    assert_eq!(call.query["timeMin"], "2026-05-25T00:00:00.000Z");
    assert_eq!(call.query["timeMax"], "2026-05-26T00:00:00.000Z");
    assert_eq!(call.query["maxResults"], "50");
    assert_eq!(call.query["singleEvents"], "true");
    assert_eq!(call.query["orderBy"], "startTime");
}

#[tokio::test]
async fn defaults_the_range_to_upcoming_events() {
    let s = setup(true).await;
    connected(&s.api).await;
    s.google
        .reply("GET", EVENTS_PATH, Reply::Json(json!({ "items": [] })));
    s.api.get("/api/calendar/events").await;
    let call = s.google.last();
    assert!(call.query.contains_key("timeMin"));
    assert!(!call.query.contains_key("timeMax"));
}

#[tokio::test]
async fn bounds_the_page_size() {
    let s = setup(true).await;
    connected(&s.api).await;
    s.google
        .reply("GET", EVENTS_PATH, Reply::Json(json!({ "items": [] })));
    for (max, sent) in [("1000", "250"), ("0", "1"), ("abc", "20"), ("7.9", "7")] {
        s.api.get(&format!("/api/calendar/events?max={max}")).await;
        assert_eq!(s.google.last().query["maxResults"], sent, "{max}");
    }
    s.api.get("/api/calendar/events").await;
    assert_eq!(s.google.last().query["maxResults"], "20");
}

#[tokio::test]
async fn refreshes_an_expired_token_first_and_keeps_the_refresh_token() {
    let s = setup(true).await;
    connect(&s.api, CALENDAR_SCOPE, -1000, Some("stored-rt")).await;
    s.google.reply(
        "POST",
        "/token",
        Reply::Json(json!({ "access_token": "new-at", "expires_in": 3600 })),
    );
    s.google
        .reply("GET", EVENTS_PATH, Reply::Json(json!({ "items": [] })));

    let (status, _) = s.api.get("/api/calendar/events").await;
    assert_eq!(status, StatusCode::OK);
    let refresh = s
        .google
        .seen()
        .into_iter()
        .find(|c| c.path == "/token")
        .unwrap();
    let form = refresh.form();
    assert_eq!(refresh.method, Method::POST);
    assert_eq!(form["grant_type"], "refresh_token");
    assert_eq!(form["refresh_token"], "stored-rt");
    assert_eq!(form["client_id"], "cid");
    assert_eq!(form["client_secret"], "csecret");
    assert_eq!(s.google.last().auth.as_deref(), Some("Bearer new-at"));
    let rows = token_rows(&s.api).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, "new-at");
    assert_eq!(rows[0].1.as_deref(), Some("stored-rt"));
}

fn token_calls(s: &Setup) -> usize {
    s.google
        .seen()
        .iter()
        .filter(|c| c.path == "/token")
        .count()
}

#[tokio::test]
async fn stores_the_refreshed_expiry_so_the_next_request_doesnt_refresh_again() {
    let s = setup(true).await;
    connect(&s.api, CALENDAR_SCOPE, -1000, Some("stored-rt")).await;
    s.google.reply(
        "POST",
        "/token",
        Reply::Json(json!({ "access_token": "new-at", "expires_in": 3600 })),
    );
    s.google
        .reply("GET", EVENTS_PATH, Reply::Json(json!({ "items": [] })));

    assert_eq!(s.api.get("/api/calendar/events").await.0, StatusCode::OK);
    let (seconds,): (f64,) =
        sqlx::query_as("SELECT extract(epoch FROM expires_at - now())::float8 FROM google_tokens")
            .fetch_one(s.api.db())
            .await
            .unwrap();
    assert!((3590.0..=3600.0).contains(&seconds), "{seconds}");

    assert_eq!(s.api.get("/api/calendar/events").await.0, StatusCode::OK);
    assert_eq!(token_calls(&s), 1);
    assert_eq!(s.google.last().auth.as_deref(), Some("Bearer new-at"));
}

#[tokio::test]
async fn refreshes_a_token_a_minute_before_it_expires() {
    let s = setup(true).await;
    s.google.reply(
        "POST",
        "/token",
        Reply::Json(json!({ "access_token": "new-at", "expires_in": 3600 })),
    );
    s.google
        .reply("GET", EVENTS_PATH, Reply::Json(json!({ "items": [] })));

    // Two minutes left: used as it is.
    connect(&s.api, CALENDAR_SCOPE, 120_000, Some("rt")).await;
    s.api.get("/api/calendar/events").await;
    assert_eq!(token_calls(&s), 0);

    // Thirty seconds left: refreshed first.
    clear_token(s.api.db()).await.unwrap();
    connect(&s.api, CALENDAR_SCOPE, 30_000, Some("rt")).await;
    s.api.get("/api/calendar/events").await;
    assert_eq!(token_calls(&s), 1);
}

#[tokio::test]
async fn a_failed_refresh_answers_502_and_leaves_the_token_alone() {
    let s = setup(true).await;
    connect(&s.api, CALENDAR_SCOPE, -1000, Some("stored-rt")).await;
    let before = token_rows(&s.api).await;
    s.google.reply("POST", "/token", Reply::Status(400));

    let (status, body) = s.api.get("/api/calendar/events").await;

    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(body, json!({ "error": "google token refresh -> 400" }));
    assert_eq!(token_rows(&s.api).await, before);
}

#[tokio::test]
async fn fails_an_expired_token_with_no_refresh_token() {
    let s = setup(true).await;
    connect(&s.api, CALENDAR_SCOPE, -1000, None).await;
    let (status, body) = s.api.get("/api/calendar/events").await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(
        body,
        json!({ "error": "google access token expired and no refresh token stored" })
    );
}

#[tokio::test]
async fn listing_answers_502_when_google_refuses() {
    let s = setup(true).await;
    connected(&s.api).await;
    s.google.reply("GET", EVENTS_PATH, Reply::Status(500));
    let (status, body) = s.api.get("/api/calendar/events").await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(body, json!({ "error": "google calendar events -> 500" }));
}

// Creating events.

fn new_event() -> Value {
    json!({
        "title": "Planning",
        "start": "2026-05-25T10:00:00Z",
        "end": "2026-05-25T11:00:00Z",
    })
}

fn with(mut base: Value, extra: Value) -> Value {
    for (k, v) in extra.as_object().unwrap() {
        base[k] = v.clone();
    }
    base
}

async fn create(s: &Setup, body: Value) -> (StatusCode, Value) {
    s.api.call("POST", "/api/calendar/events", Some(body)).await
}

#[tokio::test]
async fn refuses_a_malformed_event() {
    let s = setup(true).await;
    connected(&s.api).await;
    let too_many: Vec<String> = (0..26).map(|i| format!("p{i}@x.example")).collect();
    for body in [
        with(new_event(), json!({ "title": "" })),
        with(new_event(), json!({ "start": "garbage" })),
        with(new_event(), json!({ "attendees": ["not-an-email"] })),
        with(new_event(), json!({ "attendees": too_many })),
        with(new_event(), json!({ "description": "d".repeat(4001) })),
    ] {
        assert_eq!(
            create(&s, body.clone()).await.0,
            StatusCode::BAD_REQUEST,
            "{body}"
        );
    }
    assert!(s.google.seen().is_empty());
}

#[tokio::test]
async fn creating_needs_a_connection_that_can_create_events() {
    let unconfigured = setup(false).await;
    assert_eq!(
        create(&unconfigured, new_event()).await.0,
        StatusCode::BAD_REQUEST
    );

    let s = setup(true).await;
    let (status, body) = create(&s, new_event()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({ "error": "calendar not connected" }));

    connect(&s.api, READONLY, 3_600_000, Some("rt")).await;
    assert_eq!(create(&s, new_event()).await.0, StatusCode::FORBIDDEN);
    assert!(s.google.seen().is_empty());
}

#[tokio::test]
async fn refreshes_an_expired_token_before_creating() {
    let s = setup(true).await;
    connect(&s.api, CALENDAR_SCOPE, -1000, Some("stored-rt")).await;
    s.google.reply(
        "POST",
        "/token",
        Reply::Json(json!({ "access_token": "new-at", "expires_in": 3600 })),
    );
    s.google.reply("POST", EVENTS_PATH, Reply::Json(standup()));

    assert_eq!(create(&s, new_event()).await.0, StatusCode::CREATED);
    assert_eq!(token_calls(&s), 1);
    assert_eq!(s.google.last().auth.as_deref(), Some("Bearer new-at"));
    assert_eq!(token_rows(&s.api).await[0].0, "new-at");
}

#[tokio::test]
async fn creates_the_event_on_the_primary_calendar_and_logs_it() {
    let s = setup(true).await;
    connected(&s.api).await;
    s.google.reply(
        "POST",
        EVENTS_PATH,
        Reply::Json(with(
            standup(),
            json!({ "id": "new1", "summary": "Planning" }),
        )),
    );

    let (status, event) = create(
        &s,
        with(
            new_event(),
            json!({
                "description": "Agenda",
                "attendees": ["a@x.example"],
                "conferenceLink": true,
            }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{event}");
    assert_eq!(event["id"], "new1");
    let call = s.google.last();
    assert_eq!(call.auth.as_deref(), Some("Bearer stored-at"));
    assert_eq!(call.query["conferenceDataVersion"], "1");
    let sent: Value = serde_json::from_str(&call.body).unwrap();
    assert_eq!(sent["summary"], "Planning");
    assert_eq!(sent["start"], json!({ "dateTime": "2026-05-25T10:00:00Z" }));
    assert_eq!(sent["end"], json!({ "dateTime": "2026-05-25T11:00:00Z" }));
    assert_eq!(sent["description"], "Agenda");
    assert_eq!(sent["attendees"], json!([{ "email": "a@x.example" }]));
    assert!(sent["conferenceData"]["createRequest"]["requestId"].is_string());

    let logged: Vec<(String, Option<String>, Value)> =
        sqlx::query_as("SELECT type::text, source, payload FROM events")
            .fetch_all(s.api.db())
            .await
            .unwrap();
    assert_eq!(
        logged,
        [(
            "calendar.event_created".to_string(),
            Some("calendar".to_string()),
            json!({ "eventId": "new1", "title": "Planning", "start": "2026-05-25T09:00:00Z" }),
        )]
    );
}

#[tokio::test]
async fn sends_an_all_day_event_as_dates() {
    let s = setup(true).await;
    connected(&s.api).await;
    s.google.reply(
        "POST",
        EVENTS_PATH,
        Reply::Json(json!({
            "id": "d1",
            "start": { "date": "2026-05-25" },
            "end": { "date": "2026-05-26" },
        })),
    );
    let body = with(
        new_event(),
        json!({ "start": "2026-05-25T00:00:00Z", "end": "2026-05-26", "allDay": true }),
    );
    let (status, event) = create(&s, body).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(event["allDay"], true);
    let call = s.google.last();
    assert!(!call.query.contains_key("conferenceDataVersion"));
    let sent: Value = serde_json::from_str(&call.body).unwrap();
    assert_eq!(sent["start"], json!({ "date": "2026-05-25" }));
    assert_eq!(sent["end"], json!({ "date": "2026-05-26" }));
    assert!(sent.get("attendees").is_none());
    assert!(sent.get("conferenceData").is_none());
}

#[tokio::test]
async fn creating_answers_502_when_google_refuses() {
    let s = setup(true).await;
    connected(&s.api).await;
    s.google.reply("POST", EVENTS_PATH, Reply::Status(403));
    let (status, body) = create(&s, new_event()).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(body, json!({ "error": "google calendar create -> 403" }));
    let (count,): (i64,) = sqlx::query_as("SELECT count(*) FROM events")
        .fetch_one(s.api.db())
        .await
        .unwrap();
    assert_eq!(count, 0);
}

// Disconnecting.

#[tokio::test]
async fn disconnecting_forgets_the_stored_token() {
    let s = setup(true).await;
    connected(&s.api).await;
    let (status, body) = s.api.call("POST", "/api/calendar/disconnect", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "ok": true }));
    assert!(token_rows(&s.api).await.is_empty());
}

// The OAuth callback, which no device token reaches.

async fn callback(s: &Setup, query: &str) -> (StatusCode, String, String) {
    let request = axum::http::Request::get(format!("/api/oauth/google/callback?{query}"))
        .header("host", "localhost")
        .body(Body::empty())
        .unwrap();
    let response = yarvis_server::app(s.api.state.clone())
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    let kind = response
        .headers()
        .get("content-type")
        .map(|v| v.to_str().unwrap().to_string())
        .unwrap_or_default();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, kind, String::from_utf8_lossy(&body).into_owned())
}

async fn issued_state(s: &Setup) -> String {
    let (_, body) = s.api.get("/api/calendar/auth-url").await;
    url_params(body["url"].as_str().unwrap()).1["state"].clone()
}

#[tokio::test]
async fn the_callback_reports_a_refusal_by_its_code_alone() {
    let s = setup(true).await;
    let (status, _, html) = callback(&s, "error=access_denied").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        html.contains("Authorization failed (access_denied)."),
        "{html}"
    );

    let (_, _, html) = callback(&s, "error=%3Cb%3Evisit%20evil.example%3C%2Fb%3E").await;
    assert!(html.contains("Authorization failed."), "{html}");
    assert!(!html.contains("evil"));
}

#[tokio::test]
async fn the_callback_refuses_a_state_it_didnt_issue_or_one_already_used() {
    let s = setup(true).await;
    let (status, _, html) = callback(&s, "code=c&state=nope").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(html.contains("Invalid or expired authorization."));
    assert_eq!(callback(&s, "code=c").await.0, StatusCode::BAD_REQUEST);
    assert!(s.google.seen().is_empty());
}

#[tokio::test]
async fn the_callback_exchanges_the_code_and_stores_the_token_once_per_state() {
    let s = setup(true).await;
    s.google.reply(
        "POST",
        "/token",
        Reply::Json(json!({
            "access_token": "fresh-at",
            "refresh_token": "fresh-rt",
            "expires_in": 3600,
            "scope": CALENDAR_SCOPE,
        })),
    );
    let state = issued_state(&s).await;

    let (status, kind, html) = callback(&s, &format!("code=the-code&state={state}")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(kind.contains("text/html"), "{kind}");
    assert!(html.contains("Calendar connected. You can close this tab."));
    let form = s.google.last().form();
    assert_eq!(form["grant_type"], "authorization_code");
    assert_eq!(form["code"], "the-code");
    let port = s.api.state.config.server.bind.port();
    assert_eq!(
        form["redirect_uri"],
        format!("http://127.0.0.1:{port}/api/oauth/google/callback")
    );
    assert_eq!(
        token_rows(&s.api).await,
        [(
            "fresh-at".to_string(),
            Some("fresh-rt".to_string()),
            Some(CALENDAR_SCOPE.to_string())
        )]
    );

    let again = callback(&s, &format!("code=the-code&state={state}")).await;
    assert_eq!(again.0, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn keeps_the_calendar_tokens_in_postgres_and_out_of_the_secret_store() {
    let s = setup(true).await;
    s.google.reply(
        "POST",
        "/token",
        Reply::Json(json!({
            "access_token": "fresh-at",
            "refresh_token": "fresh-rt",
            "expires_in": 0,
            "scope": CALENDAR_SCOPE,
        })),
    );
    s.google
        .reply("GET", EVENTS_PATH, Reply::Json(json!({ "items": [] })));
    let state = issued_state(&s).await;

    assert_eq!(
        callback(&s, &format!("code=the-code&state={state}"))
            .await
            .0,
        StatusCode::OK
    );
    // The stored token has already expired, so listing refreshes it.
    assert_eq!(s.api.get("/api/calendar/events").await.0, StatusCode::OK);

    assert_eq!(token_rows(&s.api).await.len(), 1);
    assert_eq!(
        s.api.state.secrets.read_root().unwrap(),
        json!({ "google_client_secret": "csecret" })
    );
}

#[tokio::test]
async fn the_callback_answers_502_when_the_exchange_fails() {
    let s = setup(true).await;
    s.google.reply("POST", "/token", Reply::Status(400));
    let state = issued_state(&s).await;
    let (status, _, html) = callback(&s, &format!("code=c&state={state}")).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(html.contains("Token exchange failed"));
    // The detail is for the log, not the browser tab.
    assert!(!html.contains("400"), "{html}");
    assert!(token_rows(&s.api).await.is_empty());

    // The state is used up all the same.
    let (again, _, html) = callback(&s, &format!("code=c&state={state}")).await;
    assert_eq!(again, StatusCode::BAD_REQUEST);
    assert!(html.contains("Invalid or expired authorization."));
    assert_eq!(token_calls(&s), 1);
}

#[tokio::test]
async fn the_callback_answers_502_when_google_sends_no_access_token() {
    let s = setup(true).await;
    s.google.reply(
        "POST",
        "/token",
        Reply::Json(json!({ "refresh_token": "rt", "expires_in": 3600 })),
    );
    let state = issued_state(&s).await;
    let (status, _, _) = callback(&s, &format!("code=c&state={state}")).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(token_rows(&s.api).await.is_empty());
}

#[tokio::test]
async fn the_callback_needs_the_integration_configured() {
    let s = setup(false).await;
    // Issued directly: the consent URL route refuses without a client id.
    let state = s.api.state.google.issue_state();
    let (status, _, html) = callback(&s, &format!("code=c&state={state}")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(html.contains("Calendar integration is not configured."));
    assert!(s.google.seen().is_empty());
}

#[tokio::test]
async fn the_callback_refuses_a_query_too_long_to_be_one() {
    let s = setup(true).await;
    let state = issued_state(&s).await;
    let query = format!("code={}&state={state}", "c".repeat(9 * 1024));
    assert_eq!(callback(&s, &query).await.0, StatusCode::BAD_REQUEST);
    assert!(s.google.seen().is_empty());
}

#[tokio::test]
async fn a_read_only_grant_connects_but_cant_create_events() {
    let s = setup(true).await;
    s.google.reply(
        "POST",
        "/token",
        Reply::Json(json!({
            "access_token": "at",
            "refresh_token": "rt",
            "expires_in": 3600,
            "scope": READONLY,
        })),
    );
    let state = issued_state(&s).await;
    assert_eq!(
        callback(&s, &format!("code=c&state={state}")).await.0,
        StatusCode::OK
    );

    let (_, status) = s.api.get("/api/calendar/status").await;
    assert_eq!(status["connected"], true);
    assert_eq!(status["canCreateEvents"], false);
    assert_eq!(create(&s, new_event()).await.0, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn redirects_to_the_public_origin_on_a_server_reached_remotely() {
    let s = setup(true).await;
    let mut state = s.api.state.clone();
    let mut config = (*state.config).clone();
    config.auth.origins = vec!["https://yarvis.example.ts.net".into()];
    state.config = Arc::new(config);
    assert_eq!(
        redirect_uri(&state),
        "https://yarvis.example.ts.net/api/oauth/google/callback"
    );
}

#[test]
fn too_many_unfinished_sign_ins_forget_the_oldest() {
    let google = Google::default();
    let oldest = google.issue_state();
    let next = google.issue_state();
    for _ in 0..63 {
        google.issue_state();
    }
    assert!(!google.consume_state(&oldest));
    assert!(google.consume_state(&next));
}

// The token store.

fn token(access: &str, refresh: Option<&str>, expires_in_ms: i64) -> TokenResponse {
    TokenResponse {
        access_token: access.into(),
        refresh_token: refresh.map(str::to_string),
        scope: None,
        expires_at_ms: chrono::Utc::now().timestamp_millis() + expires_in_ms,
    }
}

#[tokio::test]
async fn stores_a_single_most_recent_token_row() {
    let api = Api::new().await;
    save_token(api.db(), &token("a1", Some("r1"), 1_000_000))
        .await
        .unwrap();
    save_token(api.db(), &token("a2", Some("r2"), 1_000_000))
        .await
        .unwrap();
    let stored = get_stored_token(api.db()).await.unwrap().unwrap();
    assert_eq!(stored.access_token, "a2");
    assert_eq!(token_rows(&api).await.len(), 1);
}

#[tokio::test]
async fn two_sign_ins_finishing_at_once_leave_one_row() {
    let api = Api::new().await;
    let (first, second) = (
        token("a1", Some("r1"), 1_000_000),
        token("a2", Some("r2"), 1_000_000),
    );
    let (a, b) = tokio::join!(save_token(api.db(), &first), save_token(api.db(), &second));
    a.unwrap();
    b.unwrap();
    assert_eq!(token_rows(&api).await.len(), 1);
}

#[tokio::test]
async fn a_refresh_keeps_the_refresh_token_and_scope_it_leaves_out() {
    let api = Api::new().await;
    let granted = TokenResponse {
        scope: Some(CALENDAR_SCOPE.into()),
        ..token("a", Some("keep-me"), 0)
    };
    save_token(api.db(), &granted).await.unwrap();
    let stored = get_stored_token(api.db()).await.unwrap().unwrap();

    assert!(
        update_token(api.db(), stored.id, &token("a2", None, 1_000_000))
            .await
            .unwrap()
    );

    assert_eq!(
        token_rows(&api).await,
        [(
            "a2".to_string(),
            Some("keep-me".to_string()),
            Some(CALENDAR_SCOPE.to_string())
        )]
    );
}

#[tokio::test]
async fn a_refresh_finishing_after_a_disconnect_stores_nothing() {
    let api = Api::new().await;
    save_token(api.db(), &token("a", Some("r"), 0))
        .await
        .unwrap();
    let stored = get_stored_token(api.db()).await.unwrap().unwrap();
    clear_token(api.db()).await.unwrap();

    let updated = update_token(api.db(), stored.id, &token("a2", None, 1_000_000))
        .await
        .unwrap();

    assert!(!updated);
    assert!(token_rows(&api).await.is_empty());
}

#[tokio::test]
async fn clears_tokens_on_disconnect() {
    let api = Api::new().await;
    save_token(api.db(), &token("a", Some("r"), 0))
        .await
        .unwrap();
    clear_token(api.db()).await.unwrap();
    assert!(get_stored_token(api.db()).await.unwrap().is_none());
}

#[test]
fn oauth_states_are_single_use_and_reject_unknown_values() {
    let google = Google::default();
    let state = google.issue_state();
    assert!(google.consume_state(&state));
    assert!(!google.consume_state(&state));
    assert!(!google.consume_state("never-issued"));
}

// Normalizing Google's events.

#[test]
fn keeps_attachments_that_link_somewhere_filling_in_a_missing_title_or_type() {
    let ev = to_calendar_event(&json!({
        "id": "e9",
        "start": { "dateTime": "2026-05-25T09:00:00Z" },
        "end": { "dateTime": "2026-05-25T09:30:00Z" },
        "attachments": [
            { "title": "Notes by Gemini", "fileUrl": "https://docs.google.com/d/1", "mimeType": "x/doc" },
            { "fileUrl": "https://docs.google.com/d/2" },
            { "title": "no link" },
            { "title": "plain", "fileUrl": "http://intranet/notes" },
            { "title": "script", "fileUrl": "javascript:alert(1)" },
            null,
        ],
    }));
    let urls: Vec<_> = ev.attachments.iter().map(|a| a.url.as_str()).collect();
    assert_eq!(
        urls,
        [
            "https://docs.google.com/d/1",
            "https://docs.google.com/d/2",
            "http://intranet/notes"
        ]
    );
    assert_eq!(ev.attachments[1].title, "(untitled)");
    assert_eq!(ev.attachments[1].mime_type, None);
    assert_eq!(ev.attachments[0].mime_type.as_deref(), Some("x/doc"));
    assert!(
        to_calendar_event(&json!({ "id": "e10", "attachments": "nope" }))
            .attachments
            .is_empty()
    );
}

#[test]
fn flags_all_day_events_and_falls_back_for_missing_fields() {
    let ev = to_calendar_event(&json!({
        "id": "e2",
        "start": { "date": "2026-05-25" },
        "end": { "date": "2026-05-26" },
    }));
    assert!(ev.all_day);
    assert_eq!(ev.title, "(no title)");
    assert_eq!(ev.start, "2026-05-25");
    assert_eq!(ev.meet_link, None);
}

#[test]
fn reads_a_video_link_from_conference_data_entry_points() {
    let ev = to_calendar_event(&json!({
        "id": "e3",
        "conferenceData": { "entryPoints": [
            { "entryPointType": "phone", "uri": "tel:+1" },
            { "entryPointType": "video", "uri": "https://zoom.example/j/1" },
        ]},
    }));
    assert_eq!(ev.meet_link.as_deref(), Some("https://zoom.example/j/1"));
}

#[test]
fn reads_the_users_own_rsvp_and_whether_they_are_optional() {
    let ev = to_calendar_event(&json!({
        "id": "e4",
        "attendees": [
            { "email": "boss@x.example", "responseStatus": "accepted" },
            { "email": "me@x.example", "self": true, "responseStatus": "tentative", "optional": true },
        ],
    }));
    assert_eq!(ev.response.as_deref(), Some("tentative"));
    assert!(ev.optional);
    let no_guests = to_calendar_event(&json!({ "id": "e5" }));
    assert_eq!(no_guests.response, None);
    assert!(!no_guests.optional);
}

#[test]
fn builds_the_consent_url() {
    let (_, params) = url_params(&build_auth_url("cid", "http://127.0.0.1:9/cb", "xyz"));
    assert_eq!(params["client_id"], "cid");
    assert_eq!(params["redirect_uri"], "http://127.0.0.1:9/cb");
    assert_eq!(params["scope"], CALENDAR_SCOPE);
    assert_eq!(params["access_type"], "offline");
    assert_eq!(params["state"], "xyz");
}

// Scopes.

#[tokio::test]
async fn disconnecting_needs_admin() {
    use yarvis_server::auth::Scope;
    let s = setup(true).await;
    connected(&s.api).await;
    let chat = s.api.token_with(&[Scope::Read, Scope::Chat]).await;
    let (status, _) = s
        .api
        .call_as(Some(&chat), "POST", "/api/calendar/disconnect", None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(token_rows(&s.api).await.len(), 1);
}

#[tokio::test]
async fn the_consent_url_needs_admin() {
    use yarvis_server::auth::Scope;
    // Its state lets the holder connect their own Google account through the
    // unauthenticated callback.
    let s = setup(true).await;
    let chat = s.api.token_with(&[Scope::Read, Scope::Chat]).await;
    let (status, _) = s
        .api
        .call_as(Some(&chat), "GET", "/api/calendar/auth-url", None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn creating_an_event_needs_more_than_read() {
    use yarvis_server::auth::Scope;
    let s = setup(true).await;
    connected(&s.api).await;
    let reader = s.api.token_with(&[Scope::Read]).await;
    let (status, _) = s
        .api
        .call_as(
            Some(&reader),
            "POST",
            "/api/calendar/events",
            Some(new_event()),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(s.google.seen().is_empty());
}

/// The sidecar saves a token by deleting the row and inserting a new one, so
/// a reconnect during a refresh leaves the refresh nothing to update.
async fn reconnect_during_refresh(s: &Setup, expires_in_ms: i64) {
    *s.google.meanwhile.lock().unwrap() = Some((
        s.api.db().clone(),
        format!(
            "DELETE FROM google_tokens;
             INSERT INTO google_tokens (access_token, refresh_token, scope, expires_at)
             VALUES ('reconnected-at', 'reconnected-rt', '{CALENDAR_SCOPE}',
                     now() + interval '{expires_in_ms} milliseconds')"
        ),
    ));
}

#[tokio::test]
async fn uses_the_token_a_reconnect_saved_during_a_refresh() {
    let s = setup(true).await;
    connect(&s.api, CALENDAR_SCOPE, -1000, Some("stored-rt")).await;
    s.google.reply(
        "POST",
        "/token",
        Reply::Json(json!({ "access_token": "new-at", "expires_in": 3600 })),
    );
    s.google
        .reply("GET", EVENTS_PATH, Reply::Json(json!({ "items": [] })));
    reconnect_during_refresh(&s, 3_600_000).await;

    let (status, _) = s.api.get("/api/calendar/events").await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(token_calls(&s), 1);
    assert_eq!(
        s.google.last().auth.as_deref(),
        Some("Bearer reconnected-at")
    );
}

#[tokio::test]
async fn refreshes_the_token_a_reconnect_saved_if_it_too_is_expired() {
    let s = setup(true).await;
    connect(&s.api, CALENDAR_SCOPE, -1000, Some("stored-rt")).await;
    s.google.reply(
        "POST",
        "/token",
        Reply::Json(json!({ "access_token": "new-at", "expires_in": 3600 })),
    );
    s.google
        .reply("GET", EVENTS_PATH, Reply::Json(json!({ "items": [] })));
    reconnect_during_refresh(&s, -1000).await;

    let (status, _) = s.api.get("/api/calendar/events").await;

    assert_eq!(status, StatusCode::OK);
    let refreshes: Vec<String> = s
        .google
        .seen()
        .into_iter()
        .filter(|c| c.path == "/token")
        .map(|c| c.form()["refresh_token"].clone())
        .collect();
    assert_eq!(refreshes, ["stored-rt", "reconnected-rt"]);
    let rows = token_rows(&s.api).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, "new-at");
    assert_eq!(rows[0].1.as_deref(), Some("reconnected-rt"));
}

#[tokio::test]
async fn a_disconnect_during_a_refresh_answers_not_connected() {
    let s = setup(true).await;
    connect(&s.api, CALENDAR_SCOPE, -1000, Some("stored-rt")).await;
    s.google.reply(
        "POST",
        "/token",
        Reply::Json(json!({ "access_token": "new-at", "expires_in": 3600 })),
    );
    *s.google.meanwhile.lock().unwrap() =
        Some((s.api.db().clone(), "DELETE FROM google_tokens".into()));

    let (_, body) = s.api.get("/api/calendar/events").await;

    assert_eq!(body["error"], "google calendar not connected");
    assert_eq!(token_calls(&s), 1);
    assert!(token_rows(&s.api).await.is_empty());
}
