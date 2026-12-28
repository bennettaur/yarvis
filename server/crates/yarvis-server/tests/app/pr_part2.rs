//! Tests for the PR page's routes, conflicts, check fixes and tickets.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use futures_util::FutureExt;
use uuid::Uuid;
use yarvis_git::runner::{exit, stdout};
use yarvis_git::{FakeGitRunner, GitRunResult};
use yarvis_server::AppState;
use yarvis_server::features::pr::resolve_conflicts::AgentHandOffOptions;
use yarvis_server::features::pr::testing::{FakeSource, detail};
use yarvis_server::features::pr::types::PrRef;
use yarvis_server::features::workspaces::State;
use yarvis_server::features::workspaces::agent_sessions::{
    AgentSessionStart, record_agent_session_start,
};
use yarvis_server::features::workspaces::claude_session::StartClaudeSessionInput;
use yarvis_server::features::workspaces::service::{
    self, CreateRepoInput, CreateWorkspaceInput, Workspace,
};

use crate::common::features::Api;

mod fix_checks;
mod resolve_conflicts;
mod routes;
mod workspace;

/// Answers ls-remote so the default branch is found, says no branch exists
/// yet, and makes the worktree folder the way real git would.
fn fake_git() -> FakeGitRunner {
    FakeGitRunner::new(|args| {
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
            _ => GitRunResult::default(),
        }
    })
}

/// An app whose workspaces live in a fresh temp folder and whose git is
/// [`fake_git`]. The folder goes when the returned guard drops.
async fn workspaces_api(api: Api) -> (Api, tempfile::TempDir) {
    let root = tempfile::tempdir().unwrap();
    let mut api = api;
    api.state.workspaces = State::with_root(root.path()).with_git(Arc::new(fake_git()));
    (api, root)
}

async fn api() -> (Api, tempfile::TempDir) {
    workspaces_api(Api::new().await).await
}

fn gh_ref() -> PrRef {
    PrRef::Github {
        owner: "acme".into(),
        repo: "widget".into(),
        number: 7,
    }
}

fn azure_ref() -> PrRef {
    PrRef::Azure {
        org: "acme".into(),
        project: "Shop".into(),
        repo: "web".into(),
        pr_id: 9,
    }
}

/// A source for acme/widget#7, open, from `topic` into `main`, with `change`
/// applied to its detail.
fn source_with(change: impl FnOnce(&mut FakeSource)) -> FakeSource {
    let mut source = FakeSource::new(detail(&"a".repeat(40), "Rename the API"));
    source.pr_ref = gh_ref();
    source.detail.head_ref = "topic".into();
    source.detail.base_ref = "main".into();
    change(&mut source);
    source
}

fn source() -> FakeSource {
    source_with(|_| {})
}

async fn add_repo(api: &Api, clone_url: &str) -> Uuid {
    service::create_repo(
        api.db(),
        api.state.workspaces.root(),
        CreateRepoInput {
            clone_url: clone_url.into(),
            ..CreateRepoInput::default()
        },
    )
    .await
    .unwrap()
    .id
}

async fn add_widget(api: &Api) -> Uuid {
    add_repo(api, "git@github.com:acme/widget.git").await
}

async fn workspace_on_topic(api: &Api, repo_id: Uuid, name: &str) -> Workspace {
    service::create_workspace(
        &api.state,
        CreateWorkspaceInput {
            name: name.into(),
            repo_ids: vec![repo_id],
            existing_branches: HashMap::from([(repo_id, "topic".to_string())]),
            ..CreateWorkspaceInput::default()
        },
    )
    .await
    .unwrap()
}

/// A provisioned workspace on the PR's branch, as "Start workspace" would leave it.
async fn active_workspace(api: &Api, repo_id: Uuid) -> Workspace {
    let workspace = workspace_on_topic(api, repo_id, "PR #7 · Rename the API").await;
    sqlx::query("UPDATE workspaces SET status = 'active' WHERE id = $1")
        .bind(workspace.id)
        .execute(api.db())
        .await
        .unwrap();
    workspace
}

/// Registers a live agent (this process) in the workspace's agent tab.
async fn register_agent(api: &Api, workspace_id: Uuid) {
    record_agent_session_start(
        api.db(),
        &AgentSessionStart {
            workspace_id,
            session_key: format!("ws-claude:{workspace_id}"),
            claude_session_id: "s-1".into(),
            pid: std::process::id() as i32,
            in_foreground: None,
            harness: None,
            source: Some("startup".into()),
        },
    )
    .await
    .unwrap();
}

#[derive(Debug, Clone)]
struct Sent {
    workspace_id: Uuid,
    instruction: String,
    agent_pids: Vec<u32>,
}

#[derive(Default)]
struct FakesConfig {
    send_error: Option<&'static str>,
    busy: Option<&'static str>,
    /// Sends wait for a permit, so a test can hold one in flight.
    hold: Option<Arc<tokio::sync::Semaphore>>,
}

/// Collaborators that record what they were asked to do instead of reaching
/// the core or git.
#[derive(Clone, Default)]
struct Fakes {
    sent: Arc<Mutex<Vec<Sent>>>,
    started: Arc<Mutex<Vec<StartClaudeSessionInput>>>,
    stopped: Arc<Mutex<Vec<Uuid>>>,
    kicked_off: Arc<Mutex<Vec<Uuid>>>,
    busy_asked: Arc<Mutex<usize>>,
    /// Sends that have begun, held or not.
    sends_begun: Arc<Mutex<usize>>,
}

impl Fakes {
    fn options(&self, config: FakesConfig) -> AgentHandOffOptions {
        let FakesConfig {
            send_error,
            busy,
            hold,
        } = config;
        let (sent, begun) = (self.sent.clone(), self.sends_begun.clone());
        let started = self.started.clone();
        let stopped = self.stopped.clone();
        let kicked_off = self.kicked_off.clone();
        let busy_asked = self.busy_asked.clone();
        AgentHandOffOptions {
            confirm: false,
            send: Some(Arc::new(move |workspace_id, instruction, agent_pids| {
                let (sent, begun, hold) = (sent.clone(), begun.clone(), hold.clone());
                async move {
                    *begun.lock().unwrap() += 1;
                    if let Some(hold) = hold {
                        hold.acquire().await.unwrap().forget();
                    }
                    if let Some(error) = send_error {
                        return Err(error.to_string());
                    }
                    sent.lock().unwrap().push(Sent {
                        workspace_id,
                        instruction,
                        agent_pids,
                    });
                    Ok(())
                }
                .boxed()
            })),
            start_session: Some(Arc::new(move |input| {
                started.lock().unwrap().push(input);
                async { Ok(()) }.boxed()
            })),
            stop_session: Some(Arc::new(move |id| {
                stopped.lock().unwrap().push(id);
                async {}.boxed()
            })),
            kick_off: Some(Arc::new(move |_: &AppState, id| {
                kicked_off.lock().unwrap().push(id);
            })),
            busy_reason: Some(Arc::new(move |_, _| {
                *busy_asked.lock().unwrap() += 1;
                async move { busy.map(str::to_string) }.boxed()
            })),
        }
    }

    fn sent(&self) -> Vec<Sent> {
        self.sent.lock().unwrap().clone()
    }

    fn started(&self) -> Vec<StartClaudeSessionInput> {
        self.started.lock().unwrap().clone()
    }

    fn stopped(&self) -> Vec<Uuid> {
        self.stopped.lock().unwrap().clone()
    }

    fn kicked_off(&self) -> Vec<Uuid> {
        self.kicked_off.lock().unwrap().clone()
    }

    fn busy_asked(&self) -> usize {
        *self.busy_asked.lock().unwrap()
    }

    fn sends_begun(&self) -> usize {
        *self.sends_begun.lock().unwrap()
    }
}

/// Waits for `check`, failing with `what` if it never holds.
async fn until(mut check: impl FnMut() -> bool, what: &str) {
    for _ in 0..400 {
        if check() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for {what}");
}

/// The nonce the instructions fence their data under.
fn nonce_of(text: &str) -> String {
    let start = text.find("<pr-data-").expect("a fence") + "<pr-data-".len();
    let end = start + text[start..].find('>').unwrap();
    text[start..end].to_string()
}

async fn pending_brief(api: &Api, workspace_id: Uuid) -> Option<String> {
    service::get_workspace(api.db(), workspace_id)
        .await
        .unwrap()
        .unwrap()
        .pending_brief
        .clone()
}
