//! For tests of the routes: an app on a fresh, migrated database and a
//! device holding every scope, and requests by the route's own path
//! (`/api/events`), sent where clients send them (`/api/sidecar/api/events`).

use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::Value;
use sqlx::PgPool;
use tower::ServiceExt;
use yarvis_db::Db;
use yarvis_server::auth::{Scope, create_device};
use yarvis_server::config::Config;
use yarvis_server::features::browser::bridge::{
    BrowserBridge, BrowserProfile, CommandResult, PollResult,
};
use yarvis_server::{AppState, app};

/// Where a test's repo `name` would be cloned: in a temp folder named after
/// the test's own database, so no two tests share a clone. The server reads
/// and writes this path, and a folder left at a fixed one makes every later
/// test's clone look tampered with. Nothing is created here.
pub fn clone_path(db: &PgPool, name: &str) -> String {
    let options = db.connect_options();
    let database = options.get_database().expect("a database of its own");
    std::env::temp_dir()
        .join(format!("yarvis-test-clones-{database}"))
        .join(name)
        .to_string_lossy()
        .into_owned()
}

pub struct Api {
    pub state: AppState,
    /// A device with every scope.
    pub token: String,
}

impl Api {
    pub async fn new() -> Self {
        let (store, db) = yarvis_server::store::testing::store_and_db().await;
        Self::on(store, db).await
    }

    /// An app whose database never became ready, as while Postgres is down.
    pub async fn without_db() -> Self {
        Self::on(super::test_store().await, Db::unavailable()).await
    }

    async fn on(store: yarvis_server::store::Store, db: Db) -> Self {
        let mut state = yarvis_server::testing::state(Config::default(), store);
        state.db = db;
        // As `main` does once the database is up. Waited for, so a change a
        // test makes right away is heard.
        if state.db.is_ready() {
            state.db_notify.spawn(state.db.clone());
            state.db_notify.listening().await;
        }
        let (_, token) = create_device(&state.store, "test", "token", &Scope::ALL, None)
            .await
            .unwrap();
        Self { state, token }
    }

    /// Points the Claude data routes (`/api/cc`) at `dir` instead of
    /// `~/.claude`.
    pub fn with_claude_home(mut self, dir: &std::path::Path) -> Self {
        self.state.claude_home = dir.to_path_buf();
        self
    }

    pub fn db(&self) -> &PgPool {
        self.state.db.pool().unwrap()
    }

    /// A device with only `scopes`, for checking what a route asks for.
    pub async fn token_with(&self, scopes: &[Scope]) -> String {
        create_device(&self.state.store, "scoped", "token", scopes, None)
            .await
            .unwrap()
            .1
    }

    /// `path` is the route's own, starting `/api/`.
    pub async fn call(&self, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        self.call_as(Some(&self.token), method, path, body).await
    }

    pub async fn get(&self, path: &str) -> (StatusCode, Value) {
        self.call("GET", path, None).await
    }

    /// A request whose body is sent as is, for bodies that aren't JSON.
    pub async fn call_raw(
        &self,
        method: &str,
        path: &str,
        body: impl AsRef<[u8]>,
    ) -> (StatusCode, Value) {
        let body = Body::from(body.as_ref().to_vec());
        self.send(Some(&self.token), method, path, body).await
    }

    pub async fn call_as(
        &self,
        token: Option<&str>,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let body = body.map_or_else(Body::empty, |b| Body::from(b.to_string()));
        self.send(token, method, path, body).await
    }

    /// A request from a page at `origin`, as a browser sends it.
    pub async fn call_from(
        &self,
        origin: &str,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let body = body.map_or_else(Body::empty, |b| Body::from(b.to_string()));
        let uri = format!("/api/sidecar{path}");
        self.send_with_origin(Some(&self.token), Some(origin), method, &uri, body)
            .await
    }

    /// Stores `key` as registered on this server's page, skipping the
    /// registration ceremony.
    pub async fn add_security_key(&self, key: &super::security_key::FakeKey) {
        sqlx::query(
            "INSERT INTO security_keys
                 (id, name, credential_id, public_key, rp_id, vendor, aaguid, sign_count,
                  created_at, origin)
             VALUES ('key-1', 'test key', $1, $2, 'localhost', 'Test Key', '', 0, 0, $3)",
        )
        .bind(&key.credential_id)
        .bind(key.public_key())
        .bind(super::ORIGIN)
        .execute(self.state.store.db().unwrap())
        .await
        .unwrap();
    }

    /// Asks for the approval a security key signs for one pull request.
    pub async fn start_approval(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
    ) -> (StatusCode, Value) {
        self.call_from(
            super::ORIGIN,
            "POST",
            "/api/signed-approvals/challenge",
            Some(serde_json::json!({ "owner": owner, "repo": repo, "number": number })),
        )
        .await
    }

    /// A core command (`POST /api/core/{command}`), as `lib/core.ts` sends it.
    pub async fn core(&self, command: &str, args: Value) -> (StatusCode, Value) {
        self.core_as(&self.token, command, args).await
    }

    /// A core command sent with another device's token.
    pub async fn core_as(&self, token: &str, command: &str, args: Value) -> (StatusCode, Value) {
        let body = Body::from(args.to_string());
        self.send_to(Some(token), "POST", &format!("/api/core/{command}"), body)
            .await
    }

    async fn send(
        &self,
        token: Option<&str>,
        method: &str,
        path: &str,
        body: Body,
    ) -> (StatusCode, Value) {
        self.send_to(token, method, &format!("/api/sidecar{path}"), body)
            .await
    }

    async fn send_to(
        &self,
        token: Option<&str>,
        method: &str,
        uri: &str,
        body: Body,
    ) -> (StatusCode, Value) {
        self.send_with_origin(token, None, method, uri, body).await
    }

    async fn send_with_origin(
        &self,
        token: Option<&str>,
        origin: Option<&str>,
        method: &str,
        uri: &str,
        body: Body,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json")
            .header("host", "localhost");
        if let Some(token) = token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        if let Some(origin) = origin {
            request = request.header("origin", origin);
        }
        let response = app(self.state.clone())
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }
}

/// `text` as a tool fences it under `tag`, with the nonce `warning` names.
pub fn fenced_under(warning: &Value, tag: &str, text: &str) -> String {
    let warning = warning.as_str().expect("the warning is a string");
    let nonce = warning
        .split(&format!("<{tag}-"))
        .nth(1)
        .and_then(|rest| rest.split('>').next())
        .unwrap_or_else(|| panic!("the warning names no <{tag}-…> nonce: {warning}"));
    format!("<{tag}-{nonce}>\n{text}\n</{tag}-{nonce}>")
}

/// Connects a Chrome profile that answers every command with `data`, until
/// the test ends.
pub async fn answer_browser(bridge: &BrowserBridge, data: Value) {
    let profile = BrowserProfile {
        id: "p1".into(),
        name: "work".into(),
    };
    bridge.next(profile.clone(), Duration::from_millis(1)).await;
    let bridge = bridge.clone();
    tokio::spawn(async move {
        loop {
            let next = bridge.next(profile.clone(), Duration::from_secs(1)).await;
            if let PollResult::Command(item) = next {
                let result = CommandResult {
                    ok: true,
                    data: Some(data.clone()),
                    error: None,
                };
                bridge.complete(&item.id, result);
            }
        }
    });
}
