//! The host end of a container builder's bridge (the `yarvis-bridge` crate).
//! The container runs with no network; `container exec -i` starts the
//! container end, and its stdin and stdout are the only way out. What comes
//! through reaches the session listener as the build step's terminal, the
//! model API with the line's credential, and the package registries.

use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite};
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;
use yarvis_bridge::frame::FrameError;
use yarvis_bridge::host::{
    self, EgressPolicy, HostConfig, ModelCredential, ModelUpstream, SessionUpstream,
};
use yarvis_llm::error::LineRedactor;

use super::builder::SYSTEM_PATH;
use super::runner::{PASSED_ENV, container_program, kill_group};
use crate::AppState;
use crate::factory_lines::ContainerCredential;
use crate::features::attention::ingest::{
    SESSION_KEY_HEADER, SESSION_TOKEN_HEADER, WORKSPACE_ID_HEADER,
};
use crate::features::factory::steps::{FactoryStep, StepStatus, session_key_workspace};
use crate::features::factory::store::FactoryRun;
use crate::features::mcp_server::WORKSPACE_HEADER;

/// Where the base image installs the container end.
pub const BRIDGE_PATH: &str = "/opt/yarvis/bridge";
/// `container exec` starts in a running container in well under a second;
/// this covers a VM that is slow to answer.
const READY_TIMEOUT: Duration = Duration::from_secs(20);
const ANTHROPIC_API: &str = "https://api.anthropic.com";
pub const API_KEY_SECRET: &str = "factory_anthropic_api_key";
pub const OAUTH_TOKEN_SECRET: &str = "factory_claude_oauth_token";
/// Lines of the container end's stderr logged per bridge, so a looping error
/// can't fill the log. Past it, stderr is read and dropped.
const MAX_LOGGED_LINES: usize = 50;
/// Bytes of one stderr line kept; the rest of a longer line is dropped.
const MAX_LINE: usize = 4096;
/// The container end runs as the image's bridge user, by number, so what
/// /etc/passwd says at run time doesn't matter.
use yarvis_bridge::image::BRIDGE_ID;

/// A running bridge. Dropping it stops the container end.
pub struct BridgeHandle {
    child: Option<Child>,
    done: JoinHandle<Result<(), FrameError>>,
    /// What `done` ended with, kept since a finished task can't be awaited again.
    outcome: Option<Result<(), String>>,
}

impl BridgeHandle {
    /// Waits until the pipe closes: the container stopped, the container end
    /// exited, or it broke the protocol.
    pub async fn wait(&mut self) -> Result<(), String> {
        if let Some(outcome) = &self.outcome {
            return outcome.clone();
        }
        let outcome = match (&mut self.done).await {
            Ok(result) => result.map_err(|e| format!("the bridge closed: {e}")),
            Err(e) => Err(format!("the bridge stopped: {e}")),
        };
        self.outcome = Some(outcome.clone());
        outcome
    }

    pub fn is_finished(&self) -> bool {
        self.done.is_finished()
    }

    /// Stops the container end and waits for it to exit.
    pub async fn stop(mut self) {
        self.done.abort();
        if let Some(mut child) = self.child.take() {
            kill_group(child.id());
            let _ = child.wait().await;
        }
    }
}

impl Drop for BridgeHandle {
    fn drop(&mut self) {
        // Aborting `done` stops the host end's tasks with it.
        self.done.abort();
        if let Some(child) = &self.child {
            kill_group(child.id());
        }
    }
}

/// A container name `container` would take, and nothing it would read as
/// an option.
fn is_container_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
        && name.len() <= 128
}

/// Starts the bridge into `container` for `step`, a build step of `run`.
/// The container must be running and built from the current base image.
pub async fn start(
    state: &AppState,
    container: &str,
    run: &FactoryRun,
    step: &FactoryStep,
) -> Result<BridgeHandle, String> {
    if !is_container_name(container) {
        return Err(format!("\"{container}\" isn't a container name"));
    }
    let config = host_config(state, run, step).await?;
    let program = container_program().ok_or("`container` isn't installed")?;
    let mut child = Command::new(program)
        .args([
            "exec",
            "-i",
            "--user",
            BRIDGE_ID,
            "--env",
            &format!("PATH={SYSTEM_PATH}"),
            container,
            BRIDGE_PATH,
            "serve",
        ])
        .env_clear()
        .envs(
            PASSED_ENV
                .iter()
                .filter_map(|key| std::env::var_os(key).map(|value| (key, value))),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => "`container` isn't installed".to_string(),
            _ => format!("couldn't run `container exec`: {e}"),
        })?;
    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        return Err("`container exec` started without its pipes".into());
    };
    tokio::spawn(log_stderr(stderr, run.build_key()));
    start_on_pipe(stdout, stdin, config, Some(child)).await
}

/// Logs what the container end prints: its protocol errors and the reason
/// it exited.
async fn log_stderr(stderr: impl AsyncRead + Unpin, build: uuid::Uuid) {
    read_stderr(stderr, |line| {
        tracing::warn!("[factory] build {build}'s bridge: {line}")
    })
    .await;
}

/// Hands `log` up to [`MAX_LOGGED_LINES`] lines of `stderr`, each cut to
/// [`MAX_LINE`] bytes, redacted and escaped, then reads the rest without
/// keeping it. The container end is the container's program, so it gets no
/// more of the host's memory or log than that.
async fn read_stderr(mut stderr: impl AsyncRead + Unpin, mut log: impl FnMut(String)) {
    let mut chunk = [0u8; 4096];
    let mut line = Vec::new();
    let mut logged = 0;
    let mut redactor = LineRedactor::default();
    let mut emit = |line: &mut Vec<u8>, logged: &mut usize| {
        if *logged < MAX_LOGGED_LINES {
            // Redacted first: escaping turns a trailing \r into text.
            let line = redactor.redact(&String::from_utf8_lossy(line));
            log(line.escape_debug().to_string());
            *logged += 1;
        }
        line.clear();
    };
    loop {
        let n = match stderr.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        if logged >= MAX_LOGGED_LINES {
            continue;
        }
        for &byte in &chunk[..n] {
            if byte == b'\n' {
                emit(&mut line, &mut logged);
            } else if line.len() < MAX_LINE {
                line.push(byte);
            }
        }
    }
    if !line.is_empty() {
        emit(&mut line, &mut logged);
    }
}

/// Serves the host end over any pipe and waits for the container end's
/// hello.
pub(crate) async fn start_on_pipe<R, W>(
    reader: R,
    writer: W,
    config: HostConfig,
    child: Option<Child>,
) -> Result<BridgeHandle, String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let running = host::start(reader, writer, config)?;
    let handle = BridgeHandle {
        child,
        done: running.done,
        outcome: None,
    };
    match tokio::time::timeout(READY_TIMEOUT, running.ready).await {
        Ok(Ok(())) => Ok(handle),
        Ok(Err(_)) => {
            handle.stop().await;
            Err("the bridge in the container exited before it was ready".into())
        }
        Err(_) => {
            handle.stop().await;
            Err("the bridge in the container didn't start in time".into())
        }
    }
}

/// What the step's container may reach, and as whom.
pub(crate) async fn host_config(
    state: &AppState,
    run: &FactoryRun,
    step: &FactoryStep,
) -> Result<HostConfig, String> {
    let session_key = step
        .session_key
        .as_deref()
        .ok_or("the step has no terminal yet")?;
    let workspace = step.workspace_id.ok_or("the step has no workspace")?;
    // The bridge speaks as this terminal, so it must be the run's own build
    // terminal, still at work, and nothing else.
    if step.kind != "build" || !matches!(step.status, StepStatus::Running | StepStatus::Waiting) {
        return Err("the step isn't a build step at work".into());
    }
    if step.run_id != run.id
        || step.ticket_id != Some(run.ticket.id)
        || run.ticket.workspace_id != Some(workspace)
        || session_key_workspace(session_key) != Some(workspace)
    {
        return Err("the step's terminal isn't the run's build terminal".into());
    }
    let port = state
        .session_port
        .get()
        .ok_or("the session listener isn't running")?;
    let tokens = &state.session_tokens;
    let session_token = crate::pty::session_token(&tokens.signing_key, session_key);
    let line = run
        .line()
        .ok_or("the run has no line to take a credential from")?;
    let model = match line.container_credential {
        ContainerCredential::ApiKey => ModelUpstream {
            base_url: ANTHROPIC_API.into(),
            credential: ModelCredential::ApiKey(read_secret(state, API_KEY_SECRET).await?),
        },
        ContainerCredential::OauthToken => ModelUpstream {
            base_url: ANTHROPIC_API.into(),
            credential: ModelCredential::OAuthToken(read_secret(state, OAUTH_TOKEN_SECRET).await?),
        },
        ContainerCredential::Local => {
            let url = line
                .local_model_url
                .filter(|url| crate::factory_lines::is_loopback_model_url(url))
                .ok_or("the line's local model URL isn't on loopback")?;
            ModelUpstream {
                base_url: url,
                credential: ModelCredential::None,
            }
        }
    };
    let identity = |token: &str| {
        vec![
            ("authorization".to_string(), format!("Bearer {token}")),
            (SESSION_KEY_HEADER.to_string(), session_key.to_string()),
            (SESSION_TOKEN_HEADER.to_string(), session_token.clone()),
        ]
    };
    let mut mcp_headers = identity(&tokens.mcp);
    mcp_headers.push((WORKSPACE_HEADER.to_string(), workspace.to_string()));
    let mut ingest_headers = identity(&tokens.attention);
    ingest_headers.push((WORKSPACE_ID_HEADER.to_string(), workspace.to_string()));
    Ok(HostConfig {
        session: SessionUpstream {
            port,
            session_key: session_key.to_string(),
            workspace_id: workspace.to_string(),
            mcp_headers,
            ingest_headers,
        },
        model,
        egress: EgressPolicy::registries(),
    })
}

async fn read_secret(state: &AppState, key: &str) -> Result<String, String> {
    let root = state
        .secrets
        .read_root_async()
        .await
        .map_err(|e| format!("couldn't read the secret store: {e}"))?;
    root.get(key)
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .ok_or_else(|| format!("{key} isn't set: add it in Settings → Credentials"))
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;
    use std::sync::{Arc, Mutex};

    use axum::body::{Body, to_bytes};
    use axum::http::{HeaderMap, Request};
    use serde_json::json;
    use tokio::net::TcpListener;
    use uuid::Uuid;
    use yarvis_bridge::container::{self, Ports};
    use yarvis_db::Timestamp;

    use super::*;
    use crate::factory_lines::FactoryLine;
    use crate::features::factory::steps::StepStatus;
    use crate::secret_store::memory::MemoryBackend;

    #[test]
    fn only_plain_container_names_pass() {
        for name in ["yarvis-build-1", "a", "x.y_z-9"] {
            assert!(is_container_name(name), "{name}");
        }
        for name in ["", "-it", "--rm", "a b", "a/b", ".hidden", &"a".repeat(129)] {
            assert!(!is_container_name(name), "{name}");
        }
    }

    fn app(secrets: &str) -> AppState {
        let store =
            crate::store::Store::connect_lazy("postgres://localhost/unused", "yarvis_server")
                .unwrap();
        crate::testing::state_with_secrets(
            crate::config::Config::default(),
            store,
            MemoryBackend::holding(secrets),
        )
    }

    fn line(credential: &str, local: Option<String>) -> serde_json::Value {
        let mut line = json!({
            "id": "l", "name": "L", "priority": "low", "repos": [Uuid::nil()],
            "harness": "claude", "merge": "ask",
            "inFlight": { "limit": 1, "mode": "hold" },
            "builderIsolation": "container",
            "containerCredential": credential,
        });
        if let Some(url) = local {
            line["localModelUrl"] = json!(url);
        }
        let parsed: FactoryLine = serde_json::from_value(line.clone()).unwrap();
        assert_eq!(parsed.builder_isolation.as_str(), "container");
        line
    }

    fn run_and_step(line: serde_json::Value) -> (FactoryRun, FactoryStep) {
        let workspace = Uuid::new_v4();
        let mut run = FactoryRun::for_tests();
        run.id = Uuid::new_v4();
        run.ticket.workspace_id = Some(workspace);
        run.line_config = Some(line);
        let step = FactoryStep {
            id: Uuid::new_v4(),
            run_id: run.id,
            ticket_id: Some(run.ticket.id),
            kind: "build".into(),
            status: StepStatus::Running,
            outcome: None,
            summary: None,
            data: None,
            workspace_id: Some(workspace),
            session_key: Some(format!("ws-claude:{workspace}")),
            unreported_turns: 0,
            held_turn_ended: false,
            created_at: Timestamp(chrono::Utc::now()),
            running_since: Timestamp(chrono::Utc::now()),
            finished_at: None,
            updated_at: Timestamp(chrono::Utc::now()),
        };
        (run, step)
    }

    type Seen = Arc<Mutex<Vec<(String, HeaderMap)>>>;

    /// A loopback HTTP server that records each request's path and headers.
    async fn stub() -> (u16, Seen) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen: Seen = Arc::default();
        let log = seen.clone();
        let app = axum::Router::new().fallback(move |request: Request<Body>| {
            let log = log.clone();
            async move {
                let (parts, body) = request.into_parts();
                let _ = to_bytes(body, 1 << 20).await;
                log.lock()
                    .unwrap()
                    .push((parts.uri.to_string(), parts.headers));
                Ok::<_, Infallible>("{}")
            }
        });
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (port, seen)
    }

    /// Both ends over an in-memory pipe, the container end on ephemeral
    /// ports: (session, model).
    async fn bridge(config: HostConfig) -> (BridgeHandle, u16, u16) {
        let (container_io, host_io) = tokio::io::duplex(64 * 1024);
        let (container_read, container_write) = tokio::io::split(container_io);
        let (host_read, host_write) = tokio::io::split(host_io);
        let listeners = container::bind(Ports {
            session: 0,
            model: 0,
            proxy: 0,
        })
        .await
        .unwrap();
        let ports: Vec<u16> = listeners
            .iter()
            .map(|(_, l)| l.local_addr().unwrap().port())
            .collect();
        tokio::spawn(container::serve(container_read, container_write, listeners));
        let handle = start_on_pipe(host_read, host_write, config, None)
            .await
            .unwrap();
        (handle, ports[0], ports[1])
    }

    #[tokio::test]
    async fn the_container_speaks_as_the_build_terminal_and_nothing_else() {
        let (upstream, seen) = stub().await;
        let (model, model_seen) = stub().await;
        let state = app("{}");
        state.session_port.set(upstream);
        let (run, step) = run_and_step(line("local", Some(format!("http://localhost:{model}"))));
        let key = step.session_key.clone().unwrap();
        let config = host_config(&state, &run, &step).await.unwrap();
        let (_handle, session, model_port) = bridge(config).await;
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        for (path, token) in [
            ("/ingest/activity", &state.session_tokens.attention),
            ("/mcp", &state.session_tokens.mcp),
        ] {
            let response = client
                .post(format!("http://127.0.0.1:{session}{path}"))
                .header(
                    "authorization",
                    format!("Bearer {}", container::PLACEHOLDER_TOKEN),
                )
                .header(SESSION_KEY_HEADER, "ws-claude:another")
                .body("{}")
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), 200, "{path}");
            let seen = seen.lock().unwrap();
            let (seen_path, headers) = seen.last().unwrap();
            assert_eq!(seen_path, path);
            assert_eq!(headers["authorization"], format!("Bearer {token}").as_str());
            assert_eq!(headers[SESSION_KEY_HEADER], key.as_str());
            assert!(crate::features::attention::ingest::session_token_matches(
                &state.session_tokens.signing_key,
                &key,
                headers[SESSION_TOKEN_HEADER].to_str().unwrap(),
            ));
        }
        assert_eq!(
            seen.lock().unwrap()[1].1[WORKSPACE_HEADER],
            step.workspace_id.unwrap().to_string().as_str()
        );
        let response = client
            .post(format!("http://127.0.0.1:{model_port}/v1/messages"))
            .header("x-api-key", container::PLACEHOLDER_TOKEN)
            .body("{}")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let model_seen = model_seen.lock().unwrap();
        assert_eq!(model_seen[0].0, "/v1/messages");
        assert!(model_seen[0].1.get("x-api-key").is_none());
    }

    #[tokio::test]
    async fn each_credential_comes_from_its_own_secret() {
        let key = format!("key-{}", Uuid::new_v4());
        let token = format!("token-{}", Uuid::new_v4());
        let state = app(&json!({ API_KEY_SECRET: key, OAUTH_TOKEN_SECRET: token }).to_string());
        state.session_port.set(1);
        let (run, step) = run_and_step(line("apiKey", None));
        let config = host_config(&state, &run, &step).await.unwrap();
        assert_eq!(config.model.base_url, ANTHROPIC_API);
        assert!(matches!(config.model.credential, ModelCredential::ApiKey(k) if k == key));
        let (run, step) = run_and_step(line("oauthToken", None));
        let config = host_config(&state, &run, &step).await.unwrap();
        assert!(matches!(config.model.credential, ModelCredential::OAuthToken(t) if t == token));
    }

    #[tokio::test]
    async fn a_missing_or_blank_secret_fails_the_bridge() {
        let state = app(&json!({ API_KEY_SECRET: "  " }).to_string());
        state.session_port.set(1);
        for (credential, secret) in [
            ("apiKey", API_KEY_SECRET),
            ("oauthToken", OAUTH_TOKEN_SECRET),
        ] {
            let (run, step) = run_and_step(line(credential, None));
            let error = host_config(&state, &run, &step).await.err().unwrap();
            assert!(error.contains(secret), "{error}");
        }
    }

    #[tokio::test]
    async fn a_step_that_isnt_the_runs_build_terminal_gets_no_bridge() {
        let state = app("{}");
        state.session_port.set(1);
        let local = || line("local", Some("http://127.0.0.1:1".into()));
        type Edit = Box<dyn Fn(&mut FactoryRun, &mut FactoryStep)>;
        let cases: Vec<Edit> = vec![
            Box::new(|_, step| step.session_key = None),
            Box::new(|_, step| step.session_key = Some(format!("ws-claude:{}", Uuid::new_v4()))),
            Box::new(|run, _| run.ticket.workspace_id = Some(Uuid::new_v4())),
            Box::new(|_, step| step.run_id = Uuid::new_v4()),
            Box::new(|_, step| step.kind = "refine".into()),
            Box::new(|_, step| step.status = StepStatus::Done),
            Box::new(|_, step| step.status = StepStatus::Cancelled),
            Box::new(|run, _| run.line_config = None),
            Box::new(|run, _| {
                run.line_config = Some(line("local", Some("http://10.0.0.2".into())))
            }),
        ];
        for (i, edit) in cases.iter().enumerate() {
            let (mut run, mut step) = run_and_step(local());
            edit(&mut run, &mut step);
            assert!(host_config(&state, &run, &step).await.is_err(), "case {i}");
        }
        let (run, mut step) = run_and_step(local());
        let config = host_config(&state, &run, &step).await.unwrap();
        let workspace = run.ticket.workspace_id.unwrap().to_string();
        assert_eq!(config.session.workspace_id, workspace);
        assert!(
            config
                .session
                .ingest_headers
                .contains(&(WORKSPACE_ID_HEADER.to_string(), workspace))
        );
        // A step held for the user keeps its terminal, and its bridge.
        step.status = StepStatus::Waiting;
        host_config(&state, &run, &step).await.unwrap();
    }

    #[tokio::test]
    async fn stderr_is_logged_capped_and_escaped_then_drained() {
        use tokio::io::AsyncWriteExt;
        let (mut container, host) = tokio::io::duplex(1024);
        let lines = Arc::new(Mutex::new(Vec::new()));
        let seen = lines.clone();
        let reading = tokio::spawn(read_stderr(host, move |line| {
            seen.lock().unwrap().push(line)
        }));
        let mut first = vec![b'x'; 3 * MAX_LINE];
        first.push(b'\n');
        container.write_all(&first).await.unwrap();
        container.write_all(b"\x1b[2Jforged\r\n").await.unwrap();
        for _ in 0..2 * MAX_LOGGED_LINES {
            container.write_all(b"again\n").await.unwrap();
        }
        // Far more than the pipe holds: the reader keeps draining.
        for _ in 0..1024 {
            container.write_all(&[b'y'; 1024]).await.unwrap();
        }
        drop(container);
        reading.await.unwrap();
        let lines = lines.lock().unwrap();
        assert_eq!(lines.len(), MAX_LOGGED_LINES);
        assert_eq!(lines[0].len(), MAX_LINE);
        assert_eq!(lines[1], "\\u{1b}[2Jforged\\r");
    }

    #[tokio::test]
    async fn keeps_a_private_key_out_of_the_logged_stderr() {
        let stderr: &[u8] =
            b"-----BEGIN PRIVATE KEY-----\r\nMIIEvQIBADAN\r\n-----END PRIVATE KEY-----\r\nready\n";
        let mut lines = Vec::new();
        read_stderr(stderr, |line| lines.push(line)).await;
        assert_eq!(
            lines,
            [
                "[redacted-token]\\r",
                "[redacted-token]",
                "[redacted-token]\\r",
                "ready"
            ]
        );
    }

    #[tokio::test]
    async fn a_container_end_that_never_says_hello_fails_the_start() {
        let (host_io, container_io) = tokio::io::duplex(1024);
        drop(container_io);
        let (read, write) = tokio::io::split(host_io);
        let state = app("{}");
        state.session_port.set(1);
        let (run, step) = run_and_step(line("local", Some("http://127.0.0.1:1".into())));
        let config = host_config(&state, &run, &step).await.unwrap();
        let error = start_on_pipe(read, write, config, None)
            .await
            .err()
            .unwrap();
        assert!(error.contains("exited before it was ready"), "{error}");
    }
}

/// Against the real `container` CLI. Start a container from the base image
/// first, with no network:
/// `container run -d --rm --name yarvis-bridge-rt --network none <base image> sleep 900`,
/// then run with `YARVIS_BRIDGE_TEST_CONTAINER=yarvis-bridge-rt` and `--ignored`.
#[cfg(test)]
mod real_container {
    use std::sync::{Arc, Mutex};

    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use serde_json::json;
    use tokio::net::TcpListener;
    use uuid::Uuid;
    use yarvis_db::Timestamp;

    use super::*;
    use crate::features::factory::steps::StepStatus;

    type Seen = Arc<Mutex<Vec<(String, String, String, String)>>>;

    /// Records (path, authorization, body, anthropic-beta) and answers `reply`.
    async fn stub(reply: &'static str) -> (u16, Seen) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen: Seen = Arc::default();
        let log = seen.clone();
        let app = axum::Router::new().fallback(move |request: Request<Body>| {
            let log = log.clone();
            async move {
                let (parts, body) = request.into_parts();
                let body = to_bytes(body, 1 << 26).await.unwrap_or_default();
                let header = |name: &str| {
                    parts
                        .headers
                        .get(name)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string()
                };
                log.lock().unwrap().push((
                    parts.uri.path().to_string(),
                    header("authorization"),
                    String::from_utf8_lossy(&body).into_owned(),
                    header("anthropic-beta"),
                ));
                reply
            }
        });
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (port, seen)
    }

    async fn sh(container: &str, script: &str) -> (bool, String) {
        let mut args = vec!["exec".to_string(), container.to_string(), "env".to_string()];
        args.extend(
            yarvis_bridge::container::session_env("ws-claude:x", "w")
                .into_iter()
                .map(|(k, v)| format!("{k}={v}")),
        );
        args.extend(["sh".into(), "-c".into(), script.into()]);
        let out = Command::new("container")
            .args(&args)
            .output()
            .await
            .unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).into_owned()
                + &String::from_utf8_lossy(&out.stderr),
        )
    }

    #[tokio::test]
    #[ignore = "needs a running container from the base image"]
    async fn a_container_reaches_yarvis_only_through_the_bridge() {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let name = std::env::var("YARVIS_BRIDGE_TEST_CONTAINER").unwrap();
        let (session, seen) = stub(r#"{"stdout":"pr 7\n","stderr":"","exitCode":0}"#).await;
        let (model, model_seen) = stub(r#"{"type":"message"}"#).await;
        let store =
            crate::store::Store::connect_lazy("postgres://localhost/unused", "yarvis_server")
                .unwrap();
        let state = crate::testing::state(crate::config::Config::default(), store);
        state.session_port.set(session);
        let workspace = Uuid::new_v4();
        let mut run = FactoryRun::for_tests();
        run.id = Uuid::new_v4();
        run.ticket.workspace_id = Some(workspace);
        run.line_config = Some(json!({
            "id": "l", "name": "L", "priority": "low", "repos": [Uuid::nil()],
            "harness": "claude", "merge": "ask",
            "inFlight": { "limit": 1, "mode": "hold" },
            "containerCredential": "local",
            "localModelUrl": format!("http://127.0.0.1:{model}"),
        }));
        let now = Timestamp(chrono::Utc::now());
        let step = FactoryStep {
            id: Uuid::new_v4(),
            run_id: run.id,
            ticket_id: Some(run.ticket.id),
            kind: "build".into(),
            status: StepStatus::Running,
            outcome: None,
            summary: None,
            data: None,
            workspace_id: Some(workspace),
            session_key: Some(format!("ws-claude:{workspace}")),
            unreported_turns: 0,
            held_turn_ended: false,
            created_at: now,
            running_since: now,
            finished_at: None,
            updated_at: now,
        };
        let handle = start(&state, &name, &run, &step).await.unwrap();

        // The builder (exec's default user) can't reach into the bridge,
        // which runs as its own user: not its pipe through /proc, not a
        // signal.
        let (_, user) = sh(&name, "id -un").await;
        assert_eq!(user.trim(), "builder");
        let find = "for p in /proc/[0-9]*; do \
                    tr '\\0' ' ' < $p/cmdline 2>/dev/null | grep -q '^/opt/yarvis/bridge serve' \
                    && echo ${p#/proc/}; done";
        let (_, pid) = sh(&name, find).await;
        let pid = pid.trim().to_string();
        assert!(!pid.is_empty() && !pid.contains('\n'), "{pid}");
        let (_, owner) = sh(&name, &format!("stat -c %U /proc/{pid}")).await;
        assert_eq!(owner.trim(), "yarvis-bridge");
        let (_, status) = sh(&name, &format!("grep -E '^(Uid|Gid):' /proc/{pid}/status")).await;
        let (uid, gid) = BRIDGE_ID.split_once(':').unwrap();
        assert_eq!(
            status,
            format!("Uid:\t{uid}\t{uid}\t{uid}\t{uid}\nGid:\t{gid}\t{gid}\t{gid}\t{gid}\n")
        );
        // The program itself is root's: the builder can't swap it.
        let (_, mode) = sh(
            &name,
            &format!("stat -L -c '%U %a' {BRIDGE_PATH} /opt/yarvis"),
        )
        .await;
        assert_eq!(mode, "root 755\nroot 755\n");
        let (writable, _) = sh(
            &name,
            &format!("test -w {BRIDGE_PATH} || test -w /opt/yarvis"),
        )
        .await;
        assert!(!writable);
        // Static: no program header asks for a loader (PT_INTERP).
        let (_, header) = sh(&name, &format!("od -An -v -tx1 -N 4096 {BRIDGE_PATH}")).await;
        let bytes: Vec<u8> = header
            .split_whitespace()
            .map(|b| u8::from_str_radix(b, 16).unwrap())
            .collect();
        let read = |at: usize, len: usize| {
            bytes[at..at + len]
                .iter()
                .rev()
                .fold(0usize, |n, b| n << 8 | usize::from(*b))
        };
        assert_eq!(bytes[..4], *b"\x7fELF");
        let (table, size, count) = (read(0x20, 8), read(0x36, 2), read(0x38, 2));
        assert!(count > 0 && table + size * count <= bytes.len());
        for i in 0..count {
            assert_ne!(read(table + i * size, 4), 3, "the bridge has a loader");
        }
        let (_, users) = sh(&name, "cat /opt/yarvis/users").await;
        assert!(users.contains("passwd:builder:") && users.contains("passwd:yarvis-bridge:"));
        for probe in [
            format!("cat /proc/{pid}/fd/0"),
            format!("ls /proc/{pid}/fd"),
            format!("kill -0 {pid}"),
        ] {
            let (ok, out) = sh(&name, &format!("{probe} </dev/null")).await;
            assert!(!ok, "{probe}: {out}");
        }

        let curl = "curl -sS -o /dev/null -w '%{http_code}' --max-time 20";
        let (_, code) = sh(
            &name,
            &format!(
                "{curl} -X POST -H 'authorization: Bearer forged' \
                 http://127.0.0.1:7480/ingest/activity -d '{{}}'"
            ),
        )
        .await;
        assert_eq!(code, "200");
        let attention = format!("Bearer {}", state.session_tokens.attention);
        assert_eq!(seen.lock().unwrap()[0].1, attention);

        let (_, code) = sh(
            &name,
            &format!("{curl} -X POST http://127.0.0.1:7480/browser/next"),
        )
        .await;
        assert_eq!(code, "403");

        let (ok, out) = sh(&name, "gh pr view 7").await;
        assert!(ok, "{out}");
        assert_eq!(out, "pr 7\n");
        assert_eq!(seen.lock().unwrap()[1].2, r#"{"args":["pr","view","7"]}"#);

        let (_, code) = sh(
            &name,
            &format!("{curl} -X POST http://127.0.0.1:7481/v1/messages -d '{{}}'"),
        )
        .await;
        assert_eq!(code, "200");
        assert_eq!(model_seen.lock().unwrap()[0].0, "/v1/messages");

        // A registry answers through the proxy; anything else is refused at
        // CONNECT, and without the proxy nothing is reachable at all.
        let (ok, out) = sh(
            &name,
            &format!("{curl} https://index.crates.io/config.json"),
        )
        .await;
        assert!(ok && out == "200", "{out}");
        let (ok, out) = sh(&name, &format!("{curl} https://github.com/")).await;
        assert!(!ok && out.contains("403"), "{out}");
        let (ok, out) = sh(&name, &format!("{curl} https://api.anthropic.com/")).await;
        assert!(!ok && out.contains("403"), "{out}");
        let (ok, out) = sh(
            &name,
            &format!("{curl} --noproxy '*' https://index.crates.io/config.json"),
        )
        .await;
        assert!(!ok, "{out}");

        // Claude Code itself: every beta it sends is on the list, and its
        // requests pass the check a line with a key applies. A Claude Code
        // update that changes either fails here.
        let (_, out) = sh(
            &name,
            "HOME=/tmp timeout 90 claude -p hi --max-turns 1 2>&1",
        )
        .await;
        let requests: Vec<_> = model_seen.lock().unwrap()[1..].to_vec();
        assert!(!requests.is_empty(), "{out}");
        for (_, _, body, betas) in requests {
            let mut sent: Vec<&str> = betas.split(',').collect();
            sent.sort_unstable();
            assert_eq!(sent, yarvis_bridge::host::ALLOWED_BETAS);
            yarvis_bridge::host::check_model_request(body.as_bytes()).unwrap();
        }

        assert!(!handle.is_finished());
        handle.stop().await;
        // Stopping takes the container end down with the CLI.
        let gone = async {
            loop {
                let (_, left) = sh(&name, find).await;
                if left.trim().is_empty() {
                    break;
                }
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(20), gone)
            .await
            .expect("the container end outlived stop");
    }
}
