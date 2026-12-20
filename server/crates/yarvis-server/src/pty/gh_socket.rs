//! The Unix socket a locked factory builder's `gh` reaches Yarvis through.
//!
//! A locked builder's sandbox blocks loopback and every Unix socket but the
//! one its settings name, which is this one. Each builder session gets its
//! own, in a folder only the user can open, removed when the session's shell
//! exits. It serves `POST /ingest/github-read` and nothing else, only for the
//! session it was made for, and passes each request on to the session
//! listener's route of the same name, which checks the tokens and the build
//! as it does for any other caller.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use serde_json::json;

use crate::features::attention::ingest::{SESSION_KEY_HEADER, SESSION_TOKEN_HEADER};

/// Where the builder's `gh` finds the socket.
pub const GH_SOCKET_ENV: &str = "YARVIS_GH_SOCKET";
/// The folder beside `settings.json` the sockets are made in.
pub const GH_SOCKET_DIR: &str = "gh";
/// macOS's `sun_path` holds 104 bytes, its closing NUL included.
const MAX_SOCKET_PATH_BYTES: usize = 103;
/// Longer than the session listener's own `gh` timeout, so its answer, or
/// its refusal, arrives first.
const FORWARD_TIMEOUT: Duration = Duration::from_secs(140);
/// How many of a session's reads may be in flight at once. Each can hold a
/// `gh` process on the listener for the whole timeout, so a builder can't
/// start more than this many at a time.
const MAX_IN_FLIGHT: usize = 8;
/// The headers the session listener's route reads. Nothing else is passed on.
const FORWARDED_HEADERS: [&str; 4] = [
    "authorization",
    "content-type",
    SESSION_KEY_HEADER,
    SESSION_TOKEN_HEADER,
];

/// A listening socket. Dropping it stops serving and removes the file.
pub struct GhReadSocket {
    path: PathBuf,
    task: tokio::task::JoinHandle<()>,
}

impl GhReadSocket {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for GhReadSocket {
    fn drop(&mut self) {
        self.task.abort();
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Where a socket's reads go: its session's listener, for that session only.
#[derive(Clone)]
struct SessionListener {
    port: u16,
    session_key: Arc<str>,
    client: reqwest::Client,
    in_flight: Arc<tokio::sync::Semaphore>,
}

/// Opens a socket in `<base>/gh` for the session `session_key`, forwarding
/// to the session listener on `port`. Needs a Tokio runtime to serve on.
pub fn open(base: &Path, port: u16, session_key: &str) -> Result<GhReadSocket, String> {
    let runtime = tokio::runtime::Handle::try_current()
        .map_err(|_| "no async runtime to serve the builder's gh socket on")?;
    let dir = base.join(GH_SOCKET_DIR);
    if let Err(e) = std::fs::create_dir(&dir)
        && e.kind() != std::io::ErrorKind::AlreadyExists
    {
        return Err(format!("couldn't create {}: {e}", dir.display()));
    }
    let meta = std::fs::symlink_metadata(&dir).map_err(|e| e.to_string())?;
    if !meta.is_dir() {
        return Err(format!("{} is not a folder", dir.display()));
    }
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("couldn't restrict {}: {e}", dir.display()))?;
    // Random, so a second spawn for the workspace never reuses, or removes,
    // the socket a running session holds.
    let name = uuid::Uuid::new_v4().simple().to_string();
    let path = dir.join(format!("{}.sock", &name[..16]));
    if path.as_os_str().len() > MAX_SOCKET_PATH_BYTES {
        return Err(format!(
            "the builder's gh socket path is too long for macOS: {}",
            path.display()
        ));
    }
    // Built before the bind, so a failure here leaves no socket file behind.
    yarvis_llm::http::ensure_crypto_provider();
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(FORWARD_TIMEOUT)
        .build()
        .map_err(|e| e.to_string())?;
    let socket = {
        let _entered = runtime.enter();
        tokio::net::UnixListener::bind(&path)
            .map_err(|e| format!("couldn't listen on {}: {e}", path.display()))?
    };
    if let Err(e) = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)) {
        let _ = std::fs::remove_file(&path);
        return Err(format!("couldn't restrict {}: {e}", path.display()));
    }
    let app = Router::new()
        .route("/ingest/github-read", post(forward))
        .with_state(SessionListener {
            port,
            session_key: session_key.into(),
            client,
            in_flight: Arc::new(tokio::sync::Semaphore::new(MAX_IN_FLIGHT)),
        });
    let task = runtime.spawn(async move {
        if let Err(e) = axum::serve(socket, app).await {
            tracing::warn!("[factory] a builder's gh socket stopped: {e}");
        }
    });
    Ok(GhReadSocket { path, task })
}

/// Removes the sockets in `<base>/gh` nothing listens on: those a server
/// that crashed or was killed left behind. Every instance sharing the folder
/// keeps its own sockets there, so one is removed only when connecting to it
/// is refused, never because this server didn't make it. Returns how many.
pub fn sweep_stale(base: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(base.join(GH_SOCKET_DIR)) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        let is_socket = entry.file_type().is_ok_and(|t| {
            use std::os::unix::fs::FileTypeExt;
            t.is_socket()
        });
        if !is_socket || path.extension().is_none_or(|ext| ext != "sock") {
            continue;
        }
        let refused = std::os::unix::net::UnixStream::connect(&path)
            .is_err_and(|e| e.kind() == std::io::ErrorKind::ConnectionRefused);
        if refused && std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

fn refused(status: StatusCode, why: &str) -> Response {
    (status, axum::Json(json!({ "error": why }))).into_response()
}

async fn forward(
    State(listener): State<SessionListener>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let key = headers
        .get(SESSION_KEY_HEADER)
        .and_then(|v| v.to_str().ok());
    if key != Some(&*listener.session_key) {
        return refused(
            StatusCode::FORBIDDEN,
            "this socket serves only the session it was made for",
        );
    }
    let Ok(_slot) = listener.in_flight.clone().try_acquire_owned() else {
        return refused(
            StatusCode::TOO_MANY_REQUESTS,
            "gh (Yarvis): too many reads at once; wait for one to finish",
        );
    };
    let mut request = listener
        .client
        .post(format!(
            "http://127.0.0.1:{}/ingest/github-read",
            listener.port
        ))
        .body(body);
    for name in FORWARDED_HEADERS {
        if let Some(value) = headers.get(name) {
            request = request.header(name, value);
        }
    }
    let answer = match request.send().await {
        Ok(answer) => answer,
        Err(e) => {
            return refused(
                StatusCode::BAD_GATEWAY,
                &format!("gh (Yarvis): couldn't reach Yarvis: {e}"),
            );
        }
    };
    let status = answer.status();
    let content_type = answer.headers().get(header::CONTENT_TYPE).cloned();
    let Ok(bytes) = answer.bytes().await else {
        return refused(
            StatusCode::BAD_GATEWAY,
            "gh (Yarvis): Yarvis's answer was cut off",
        );
    };
    let mut response = (status, bytes).into_response();
    if let Some(content_type) = content_type {
        response
            .headers_mut()
            .insert(header::CONTENT_TYPE, content_type);
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stand-in session listener that echoes the headers it got.
    async fn echo_listener() -> u16 {
        let app = Router::new().route(
            "/ingest/github-read",
            post(|headers: HeaderMap, body: Bytes| async move {
                let seen: Vec<String> = headers.keys().map(|k| k.to_string()).collect();
                axum::Json(json!({
                    "stdout": String::from_utf8_lossy(&body),
                    "stderr": seen.join(","),
                    "exitCode": 0,
                }))
            }),
        );
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        port
    }

    fn client(socket: &Path) -> reqwest::Client {
        reqwest::Client::builder()
            .unix_socket(socket)
            .build()
            .unwrap()
    }

    #[tokio::test]
    async fn forwards_its_own_sessions_reads_and_nothing_else() {
        let base = tempfile::tempdir().unwrap();
        let port = echo_listener().await;
        let socket = open(base.path(), port, "ws-claude:abc").unwrap();
        let path = socket.path().to_path_buf();

        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(&base.path().join(GH_SOCKET_DIR)), 0o700);

        let answer = client(&path)
            .post("http://localhost/ingest/github-read")
            .header(SESSION_KEY_HEADER, "ws-claude:abc")
            .header(SESSION_TOKEN_HEADER, "t")
            .header("x-other", "dropped")
            .body("{\"args\":[]}")
            .send()
            .await
            .unwrap();
        assert_eq!(answer.status(), StatusCode::OK);
        let body: serde_json::Value = answer.json().await.unwrap();
        assert_eq!(body["stdout"], "{\"args\":[]}");
        let seen = body["stderr"].as_str().unwrap();
        assert!(seen.contains(SESSION_TOKEN_HEADER), "{seen}");
        assert!(!seen.contains("x-other"), "{seen}");

        let other_session = client(&path)
            .post("http://localhost/ingest/github-read")
            .header(SESSION_KEY_HEADER, "ws-claude:other")
            .send()
            .await
            .unwrap();
        assert_eq!(other_session.status(), StatusCode::FORBIDDEN);

        let no_session = client(&path)
            .post("http://localhost/ingest/github-read")
            .send()
            .await
            .unwrap();
        assert_eq!(no_session.status(), StatusCode::FORBIDDEN);

        let other_route = client(&path)
            .post("http://localhost/ingest/permission")
            .header(SESSION_KEY_HEADER, "ws-claude:abc")
            .send()
            .await
            .unwrap();
        assert_eq!(other_route.status(), StatusCode::NOT_FOUND);

        drop(socket);
        assert!(!path.exists(), "the socket outlived its session");
    }

    #[tokio::test]
    async fn a_linked_socket_folder_is_refused_and_an_open_one_tightened() {
        let base = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), base.path().join(GH_SOCKET_DIR)).unwrap();
        assert!(open(base.path(), 1, "ws-claude:abc").is_err());

        let base = tempfile::tempdir().unwrap();
        let dir = base.path().join(GH_SOCKET_DIR);
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _socket = open(base.path(), 1, "ws-claude:abc").unwrap();
        assert_eq!(
            std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }

    #[tokio::test]
    async fn the_sweep_removes_only_sockets_nothing_listens_on() {
        let base = tempfile::tempdir().unwrap();
        let live = open(base.path(), echo_listener().await, "ws-claude:abc").unwrap();
        let dir = base.path().join(GH_SOCKET_DIR);
        // A std listener leaves its file behind when dropped, as a crashed
        // server does.
        let stale = dir.join("stale.sock");
        drop(std::os::unix::net::UnixListener::bind(&stale).unwrap());
        let not_a_socket = dir.join("note.sock");
        std::fs::write(&not_a_socket, "x").unwrap();

        assert_eq!(sweep_stale(base.path()), 1);
        assert!(!stale.exists());
        assert!(live.path().exists());
        assert!(not_a_socket.exists());
        assert_eq!(sweep_stale(&base.path().join("missing")), 0);
    }
}
