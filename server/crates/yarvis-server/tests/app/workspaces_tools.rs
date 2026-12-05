//! The chat agent's workspace tools. Ported from
//! `sidecar/src/workspaces/tools.test.ts`, whose cases are split across the
//! submodules by the tools they cover.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use uuid::Uuid;
use yarvis_git::runner::{exit, stdout};
use yarvis_git::{FakeGitRunner, GitRunResult};
use yarvis_server::features::chat::tool_family::{ToolDeps, ToolFamily, UntrustedReads};
use yarvis_server::features::workspaces::State;
use yarvis_server::features::workspaces::service::{self, CreateRepoInput, Repo, WorkspaceDetail};
use yarvis_server::features::workspaces::tools::{WorkspaceToolSeams, tools, tools_with};

use crate::common::features::Api;
use crate::issues::{assert_family_matches, run_tool};

mod messaging;
mod repos;
mod sessions;
mod status;
mod sync_archive;

/// A session start the fake starter saw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Started {
    pub workspace_id: String,
    pub cwd: String,
    pub name: String,
    pub remote_control: bool,
    pub instruction: Option<String>,
    pub harness: Option<String>,
}

/// The sidecar's `okRunner`, plus what real git would do to the filesystem:
/// finds `main` as the default branch, says no branch exists yet, and makes or
/// removes the worktree folder.
pub fn ok_git(args: &[String]) -> GitRunResult {
    let arg = |i: usize| args.get(i).map(String::as_str);
    match (arg(0), arg(1)) {
        (Some("ls-remote"), _) => stdout("ref: refs/heads/main\tHEAD\n"),
        (Some("show-ref"), _) => exit(1, ""),
        (Some("symbolic-ref"), _) if arg(2).is_some_and(|r| r.starts_with("refs/heads/")) => {
            exit(1, "")
        }
        (Some("rev-list"), Some("--count")) => stdout("0\n"),
        (Some("worktree"), Some("add")) => {
            let path = if arg(2) == Some("-b") { arg(4) } else { arg(2) };
            if let Some(path) = path {
                std::fs::create_dir_all(path).unwrap();
            }
            GitRunResult::default()
        }
        (Some("worktree"), Some("remove")) => {
            if let Some(path) = args.last() {
                let _ = std::fs::remove_dir_all(path);
            }
            GitRunResult::default()
        }
        _ => GitRunResult::default(),
    }
}

/// An app whose workspaces live in a temp folder, whose git is [`ok_git`] and
/// whose sessions start through a recording fake.
pub struct Ctx {
    pub api: Api,
    pub root: tempfile::TempDir,
    pub started: Arc<Mutex<Vec<Started>>>,
    /// Makes the fake starter fail with this message.
    pub start_error: Arc<Mutex<Option<String>>>,
    pub reads: Arc<UntrustedReads>,
}

impl Ctx {
    pub async fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let mut api = Api::new().await;
        let started: Arc<Mutex<Vec<Started>>> = Arc::default();
        let start_error: Arc<Mutex<Option<String>>> = Arc::default();
        let (seen, fail) = (started.clone(), start_error.clone());
        api.state.workspaces = State::with_root(root.path())
            .with_git(Arc::new(FakeGitRunner::new(ok_git)))
            .with_starter(move |req| {
                seen.lock().unwrap().push(Started {
                    workspace_id: req.workspace_id,
                    cwd: req.cwd,
                    name: req.name,
                    remote_control: req.remote_control,
                    instruction: req.instruction,
                    harness: req.harness,
                });
                let outcome = match fail.lock().unwrap().clone() {
                    Some(e) => Err(e),
                    None => Ok(()),
                };
                Box::pin(async move { outcome })
            });
        Self {
            api,
            root,
            started,
            start_error,
            reads: Arc::default(),
        }
    }

    /// Every git command goes to `git` from here on.
    pub fn use_git(&mut self, git: Arc<dyn yarvis_git::runner::GitRunner>) {
        self.api.state.workspaces = self.api.state.workspaces.with_git(git);
    }

    pub fn started(&self) -> Vec<Started> {
        self.started.lock().unwrap().clone()
    }

    pub fn fail_starts(&self, message: &str) {
        *self.start_error.lock().unwrap() = Some(message.to_string());
    }

    pub fn deps(&self, remote_control: bool) -> ToolDeps {
        ToolDeps {
            remote_control,
            untrusted_reads: self.reads.clone(),
            ..ToolDeps::for_metadata(&self.api.state)
        }
    }

    pub fn family(&self, seams: WorkspaceToolSeams, remote_control: bool) -> ToolFamily {
        tools_with(&self.deps(remote_control), seams)
    }

    /// Runs `name` with no collaborators replaced, from a turn at the app.
    pub async fn run(&self, name: &str, input: Value) -> Value {
        self.run_with(WorkspaceToolSeams::default(), name, input)
            .await
    }

    pub async fn run_with(&self, seams: WorkspaceToolSeams, name: &str, input: Value) -> Value {
        run_tool(&self.family(seams, false), name, input)
            .await
            .unwrap_or_else(|e| panic!("{name} failed: {e}"))
    }

    /// Runs `name` from a turn the user drove from away, with Remote Control on.
    pub async fn run_remote(&self, name: &str, input: Value) -> Value {
        run_tool(
            &self.family(WorkspaceToolSeams::default(), true),
            name,
            input,
        )
        .await
        .unwrap_or_else(|e| panic!("{name} failed: {e}"))
    }

    pub fn session_reply_read(&self) -> bool {
        self.reads.has_read_session_reply.load(Ordering::Relaxed)
    }

    pub async fn repo(&self, clone_url: &str) -> Repo {
        service::create_repo(
            self.api.db(),
            self.root.path(),
            CreateRepoInput {
                clone_url: clone_url.into(),
                ..CreateRepoInput::default()
            },
        )
        .await
        .unwrap()
    }

    pub async fn detail(&self, id: Uuid) -> WorkspaceDetail {
        service::get_workspace(self.api.db(), id)
            .await
            .unwrap()
            .unwrap()
    }

    /// A provisioned, active workspace, built through the tool the user would,
    /// and the branch provisioning settled on.
    pub async fn active_workspace(&self, name: &str, clone_urls: &[&str]) -> (Uuid, String) {
        let mut repo_ids = Vec::new();
        for url in clone_urls {
            repo_ids.push(self.repo(url).await.id.to_string());
        }
        let created = self
            .run(
                "create_workspace_session",
                json!({ "name": name, "repoIds": repo_ids, "startWork": true }),
            )
            .await;
        // A provisioning failure would otherwise surface as a confusing
        // assertion much further down: the error result has a workspaceId too.
        assert!(created.get("error").is_none(), "{created}");
        let id = id_of(&created["workspaceId"]);
        let branch = self.detail(id).await.repos[0].branch.clone();
        (id, branch)
    }

    /// One `widget` workspace from GitHub, the sidecar's default.
    pub async fn widget_workspace(&self, name: &str) -> (Uuid, String) {
        self.active_workspace(name, &["https://github.com/acme/widget.git"])
            .await
    }

    pub fn write_settings(&self, settings: Value) {
        std::fs::write(self.api.state.settings.path(), settings.to_string()).unwrap();
    }

    /// Settings with Pi and OpenCode saved and opened to the assistant, and a
    /// Claude Code harness the assistant may not start. `extra` adds keys.
    pub fn use_harness_settings(&self, extra: Value) {
        let mut settings = json!({
            "agentHarnesses": [
                { "id": "pi", "name": "Pi", "kind": "pi", "command": "pi", "assistantMayUse": true },
                {
                    "id": "opencode",
                    "name": "OpenCode",
                    "kind": "opencode",
                    "command": "opencode",
                    "assistantMayUse": true,
                },
                { "id": "locked", "name": "Locked", "kind": "claude-code", "command": "claude --yolo" },
            ],
        });
        if let (Some(base), Value::Object(extra)) = (settings.as_object_mut(), extra) {
            base.extend(extra);
        }
        self.write_settings(settings);
    }

    pub fn configure_github(&self) {
        self.api
            .state
            .secrets
            .set_secret("github_token", "ghp_test".into())
            .unwrap();
    }
}

pub fn id_of(value: &Value) -> Uuid {
    Uuid::parse_str(
        value
            .as_str()
            .unwrap_or_else(|| panic!("not an id: {value}")),
    )
    .unwrap()
}

/// A GitHub on a loopback port, as `tests/app/issues.rs` builds one. GraphQL
/// answers 502, so every read falls back to REST and `answer` alone decides
/// what GitHub says.
pub mod fake_github {
    use std::sync::{Arc, Mutex};

    use axum::body::Bytes;
    use axum::http::{Method, StatusCode, Uri};
    use axum::response::IntoResponse;
    use yarvis_forge::github::GithubEndpoints;

    use crate::common::features::Api;

    type Answer = dyn Fn(&Method, &str, &str) -> (u16, String) + Send + Sync;

    #[derive(Clone, Default)]
    pub struct Calls(Arc<Mutex<Vec<(String, String)>>>);

    impl Calls {
        /// `"METHOD /path"` for each REST call, in order.
        pub fn lines(&self) -> Vec<String> {
            self.0
                .lock()
                .unwrap()
                .iter()
                .map(|(l, _)| l.clone())
                .collect()
        }

        /// The JSON bodies sent with `method`.
        pub fn bodies(&self, method: &str) -> Vec<serde_json::Value> {
            self.0
                .lock()
                .unwrap()
                .iter()
                .filter(|(l, _)| l.starts_with(&format!("{method} ")))
                .map(|(_, b)| serde_json::from_str(b).unwrap())
                .collect()
        }
    }

    pub async fn install(
        api: &mut Api,
        answer: impl Fn(&Method, &str, &str) -> (u16, String) + Send + Sync + 'static,
    ) -> Calls {
        let calls = Calls::default();
        let answer: Arc<Answer> = Arc::new(answer);
        let recorded = calls.clone();
        let router = axum::Router::new().fallback(move |method: Method, uri: Uri, body: Bytes| {
            let answer = answer.clone();
            let recorded = recorded.clone();
            async move {
                let path = uri.path_and_query().map_or("", |p| p.as_str()).to_string();
                if path == "/graphql" {
                    return (StatusCode::BAD_GATEWAY, "graphql is down").into_response();
                }
                let body = String::from_utf8_lossy(&body).to_string();
                recorded
                    .0
                    .lock()
                    .unwrap()
                    .push((format!("{method} {path}"), body.clone()));
                let (status, reply) = answer(&method, &path, &body);
                (StatusCode::from_u16(status).unwrap(), reply).into_response()
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let endpoints =
            GithubEndpoints::loopback(&format!("http://{addr}"), &format!("http://{addr}/graphql"))
                .unwrap();
        api.state.forge = yarvis_server::features::github::State::new(endpoints);
        calls
    }
}

mod schemas {
    use super::*;

    #[tokio::test]
    async fn match_the_sidecars_schemas() {
        let api = Api::without_db().await;
        assert_family_matches(&tools(&ToolDeps::for_metadata(&api.state)), "workspaces");
    }

    #[tokio::test]
    async fn match_the_sidecars_schemas_with_remote_control() {
        let api = Api::without_db().await;
        let deps = ToolDeps {
            remote_control: true,
            ..ToolDeps::for_metadata(&api.state)
        };
        assert_family_matches(&tools(&deps), "workspaces.remoteControl");
    }
}
