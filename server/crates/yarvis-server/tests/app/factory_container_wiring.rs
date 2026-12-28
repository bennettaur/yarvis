//! Tests for a container build's workspace on the host: it records the repo
//! and branch but has no checkout, only the factory engine makes one, and
//! everything that would open its code or start a host session in it
//! refuses.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::http::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;
use yarvis_server::features::core::{Core, SpawnAgentSession, SpawnContainerSession};
use yarvis_server::features::factory::containers::State as ContainerState;
use yarvis_server::features::factory::containers::builder::{container_name, database_id};
use yarvis_server::features::factory::containers::launch;
use yarvis_server::features::factory::containers::reconcile::reconcile;
use yarvis_server::features::factory::containers::runner::{
    ContainerRunner, Invocation, Output, Pipes, RunFuture,
};
use yarvis_server::features::factory::steps::{StepKind, start_step};

use crate::common::until;
use yarvis_server::features::workspaces::State as Workspaces;
use yarvis_server::features::workspaces::agent_sessions::find_resumable_with;
use yarvis_server::features::workspaces::extra_worktree::AddExtraWorktreeInput;
use yarvis_server::features::workspaces::service::{
    self, ArchiveWorkspaceInput, CreateWorkspaceInput, ProvisionOptions, WorkspaceStatus,
    provision_and_wait,
};

use crate::common::features::Api;
use crate::factory::add_repo;

async fn api() -> (Api, tempfile::TempDir) {
    let root = tempfile::tempdir().unwrap();
    let mut api = Api::new().await;
    api.state.workspaces = Workspaces::with_root(root.path());
    (api, root)
}

/// A container build's workspace on `repo`, as the engine makes one.
async fn container_workspace(api: &Api, repo: Uuid) -> service::Workspace {
    service::create_workspace(
        &api.state,
        CreateWorkspaceInput {
            name: "Build in a container".into(),
            repo_ids: vec![repo],
            existing_branches: HashMap::new(),
            task_id: None,
            brief: None,
            harness: None,
            denied_tools: Vec::new(),
            factory_app_builder: true,
            factory_builder_isolation: Some(
                yarvis_server::factory_lines::BuilderIsolation::Container,
            ),
            code_in_container: true,
            shaping: false,
        },
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn no_client_route_makes_or_changes_a_container_workspace() {
    let (api, _root) = api().await;
    let (status, created) = api
        .call(
            "POST",
            "/api/workspaces",
            Some(json!({ "name": "Mine", "repoIds": [], "codeInContainer": true })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["codeInContainer"], json!(false));
    let id = created["id"].as_str().unwrap();

    let (status, renamed) = api
        .call(
            "PATCH",
            &format!("/api/workspaces/{id}"),
            Some(json!({ "name": "Renamed", "codeInContainer": true })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{renamed}");
    let stored: bool =
        sqlx::query_scalar("SELECT code_in_container FROM workspaces WHERE id = $1::uuid")
            .bind(id)
            .fetch_one(api.db())
            .await
            .unwrap();
    assert!(!stored);

    // And it never changes after the engine sets it.
    let repo = add_repo(&api).await;
    let built = container_workspace(&api, repo).await;
    let (status, body) = api
        .call(
            "PATCH",
            &format!("/api/workspaces/{}", built.id),
            Some(json!({ "name": "Renamed", "codeInContainer": false })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, detail) = api
        .call("GET", &format!("/api/workspaces/{}", built.id), None)
        .await;
    assert_eq!(detail["codeInContainer"], json!(true));
}

#[tokio::test]
async fn a_container_workspace_has_no_checkout_and_refuses_what_would_open_one() {
    let (api, _root) = api().await;
    let repo = add_repo(&api).await;
    let workspace = container_workspace(&api, repo).await;
    provision_and_wait(&api.state, workspace.id, ProvisionOptions::default()).await;

    let (status, detail) = api
        .call("GET", &format!("/api/workspaces/{}", workspace.id), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail["status"], json!("active"));
    assert_eq!(detail["codeInContainer"], json!(true));
    assert_eq!(detail["repos"][0]["status"], json!("ready"));
    let worktree = detail["repos"][0]["worktreePath"].as_str().unwrap();
    assert!(!std::path::Path::new(worktree).exists());
    assert!(std::path::Path::new(&workspace.root_path).is_dir());
    // No settings, MCP config or AGENTS.md for a host session.
    assert!(
        !std::path::Path::new(&workspace.root_path)
            .join(".claude")
            .exists()
    );
    assert!(
        !std::path::Path::new(&workspace.root_path)
            .join("AGENTS.md")
            .exists()
    );

    let (status, listed) = api
        .call(
            "GET",
            &format!("/api/workspaces/{}/worktrees", workspace.id),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed, json!([]));
    let wr = detail["repos"][0]["id"].as_str().unwrap();
    for path in ["files", "changes", "file?path=README.md", "stack", "sync"] {
        let (status, body) = api
            .call(
                "GET",
                &format!("/api/workspaces/{}/repos/{wr}/{path}", workspace.id),
                None,
            )
            .await;
        assert!(
            status == StatusCode::CONFLICT || status == StatusCode::BAD_REQUEST,
            "{path}: {status} {body}"
        );
        assert!(body.to_string().contains("container"), "{path}: {body}");
    }

    let refused = Core::new(&api.state)
        .spawn_agent_session(SpawnAgentSession {
            workspace_id: workspace.id.to_string(),
            cwd: workspace.root_path.clone(),
            name: workspace.name.clone(),
            remote_control: false,
            instruction: None,
            harness: None,
        })
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("container"), "{refused}");
}

#[tokio::test]
async fn archiving_a_container_workspace_touches_no_clone() {
    let (api, _root) = api().await;
    // The repo's clone doesn't exist, so any git on it would fail the archive.
    let repo = add_repo(&api).await;
    let workspace = container_workspace(&api, repo).await;
    provision_and_wait(&api.state, workspace.id, ProvisionOptions::default()).await;

    let result =
        service::archive_workspace(&api.state, workspace.id, ArchiveWorkspaceInput::default())
            .await
            .unwrap();
    assert_eq!(
        result.status,
        WorkspaceStatus::Archived,
        "{:?}",
        result.errors
    );
    assert!(!std::path::Path::new(&workspace.root_path).exists());
    let repo_status: String =
        sqlx::query_scalar("SELECT status::text FROM workspace_repos WHERE workspace_id = $1")
            .bind(workspace.id)
            .fetch_one(api.db())
            .await
            .unwrap();
    assert_eq!(repo_status, "removed");
}

#[tokio::test]
async fn a_container_workspace_is_never_resumed_found_for_a_pr_or_synced() {
    let (api, _root) = api().await;
    let repo = add_repo(&api).await;
    let workspace = container_workspace(&api, repo).await;
    provision_and_wait(&api.state, workspace.id, ProvisionOptions::default()).await;

    // A session row the host resume sweep would otherwise pick up.
    sqlx::query(
        "INSERT INTO workspace_agent_sessions
            (workspace_id, session_key, claude_session_id, pid, in_foreground)
         VALUES ($1, 'ws-claude:' || $1::text, $2, $3, true)",
    )
    .bind(workspace.id)
    .bind(Uuid::new_v4().to_string())
    .bind(std::process::id() as i32)
    .execute(api.db())
    .await
    .unwrap();
    let grants = find_resumable_with(api.db(), |_| false).await.unwrap();
    assert!(
        grants
            .iter()
            .all(|g| g.workspace_id() != workspace.id.to_string()),
        "a container build's session must come back through the factory"
    );

    let branch: String =
        sqlx::query_scalar("SELECT branch FROM workspace_repos WHERE workspace_id = $1")
            .bind(workspace.id)
            .fetch_one(api.db())
            .await
            .unwrap();
    let found = service::find_workspace_on_branch(api.db(), repo, &branch)
        .await
        .unwrap();
    assert!(
        found.is_none(),
        "Start workspace would open a missing checkout"
    );

    let refused = service::sync_workspace_with_base(
        &api.state,
        workspace.id,
        service::SyncWorkspaceOptions::default(),
    )
    .await
    .unwrap_err();
    assert!(refused.to_string().contains("container"), "{refused}");
}

/// Records the `container` calls Core makes, and answers each with `success`.
struct Recorder {
    success: bool,
    calls: Mutex<Vec<Vec<String>>>,
}

impl ContainerRunner for Recorder {
    fn run(&self, call: Invocation) -> RunFuture<'_> {
        self.calls.lock().unwrap().push(call.args);
        let success = self.success;
        Box::pin(async move {
            Ok(Output {
                success,
                stdout: String::new(),
                stderr: if success { "" } else { "no such container" }.into(),
            })
        })
    }
}

/// A run building in `workspace`'s container.
async fn container_run(api: &Api, repo: Uuid, workspace: Uuid) -> Uuid {
    let run = crate::factory::queue(api, repo, 7).await;
    sqlx::query(
        "WITH run AS (UPDATE factory_runs SET status = 'building' WHERE id = $1)
         UPDATE factory_tickets SET status = 'build', builder_isolation = 'container',
                workspace_id = $2
         WHERE run_id = $1",
    )
    .bind(run.id)
    .bind(workspace)
    .execute(api.db())
    .await
    .unwrap();
    run.id
}

#[tokio::test]
async fn ending_a_container_session_ends_the_builders_processes_in_it() {
    for success in [true, false] {
        let (mut api, _root) = api().await;
        let recorder = Arc::new(Recorder {
            success,
            calls: Mutex::new(Vec::new()),
        });
        api.state.factory_containers = ContainerState::with_runner(recorder.clone());
        let repo = add_repo(&api).await;
        let workspace = container_workspace(&api, repo).await;
        let run = container_run(&api, repo, workspace.id).await;

        // A container that's already gone doesn't fail the kill.
        Core::new(&api.state)
            .kill_agent_session(&workspace.id.to_string())
            .await
            .unwrap();
        let calls = recorder.calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1, "{calls:?}");
        let call = calls[0].join(" ");
        assert!(
            call.starts_with(&format!(
                "exec --user 0:0 --env PATH=/usr/sbin:/usr/bin:/sbin:/bin {}",
                container_name(run)
            )),
            "{call}"
        );
        assert!(call.contains("--reuid=1000"), "{call}");
        assert!(call.contains("kill -s KILL -- -1"), "{call}");
    }

    // A host workspace's session is only the PTY.
    let (mut api, _root) = api().await;
    let recorder = Arc::new(Recorder {
        success: true,
        calls: Mutex::new(Vec::new()),
    });
    api.state.factory_containers = ContainerState::with_runner(recorder.clone());
    let (_, created) = api
        .call(
            "POST",
            "/api/workspaces",
            Some(json!({ "name": "Mine", "repoIds": [] })),
        )
        .await;
    Core::new(&api.state)
        .kill_agent_session(created["id"].as_str().unwrap())
        .await
        .unwrap();
    assert!(recorder.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_container_session_starts_only_for_its_runs_container_build() {
    let (api, _root) = api().await;
    let repo = add_repo(&api).await;
    let workspace = container_workspace(&api, repo).await;
    let run = container_run(&api, repo, workspace.id).await;
    let other = container_workspace(&api, repo).await;
    let host_run = crate::factory::queue(&api, repo, 8).await;
    sqlx::query("UPDATE factory_tickets SET workspace_id = $2 WHERE run_id = $1")
        .bind(host_run.id)
        .bind(workspace.id)
        .execute(api.db())
        .await
        .unwrap();

    for (workspace_id, run_id) in [
        (other.id, run),
        (workspace.id, host_run.id),
        (workspace.id, Uuid::new_v4()),
    ] {
        let refused = Core::new(&api.state)
            .spawn_container_agent_session(SpawnContainerSession {
                workspace_id,
                build_key: run_id,
                resume: false,
            })
            .await
            .unwrap_err();
        assert!(
            refused
                .to_string()
                .contains("isn't that run's container build"),
            "{refused}"
        );
    }
}

/// Lists one running build container and records every other call, which
/// fails: enough to see what the keep-alive decides to do with it.
struct Listing {
    name: String,
    labels: serde_json::Value,
    calls: Mutex<Vec<String>>,
}

impl ContainerRunner for Listing {
    fn run(&self, call: Invocation) -> RunFuture<'_> {
        self.calls.lock().unwrap().push(call.args.join(" "));
        Box::pin(async move {
            Ok(Output {
                success: false,
                stdout: String::new(),
                stderr: "not in this test".into(),
            })
        })
    }

    fn run_piped(&self, call: Invocation, pipes: Pipes) -> RunFuture<'_> {
        let listing = call.args.first().is_some_and(|a| a == "list");
        if !listing {
            return self.run(call);
        }
        Box::pin(async move {
            let item = json!([{
                "configuration": { "id": self.name, "labels": self.labels },
                "status": { "state": "running" },
            }]);
            let path = pipes.stdout.expect("the list goes to a file").path;
            std::fs::write(path, item.to_string()).unwrap();
            Ok(Output {
                success: true,
                stdout: String::new(),
                stderr: String::new(),
            })
        })
    }
}

#[tokio::test]
async fn a_running_container_never_seeded_is_made_again_not_resumed() {
    for seeded in [false, true] {
        let (mut api, _root) = api().await;
        let repo = add_repo(&api).await;
        let workspace = container_workspace(&api, repo).await;
        let run = container_run(&api, repo, workspace.id).await;
        sqlx::query(
            "UPDATE factory_tickets SET builder_instance = $2,
                    container_seeded_at = CASE WHEN $3 THEN now() END
             WHERE run_id = $1",
        )
        .bind(run)
        .bind(&api.state.instance.name)
        .bind(seeded)
        .execute(api.db())
        .await
        .unwrap();
        let ticket = ticket_of(&api, run).await;
        let mut conn = api.db().acquire().await.unwrap();
        start_step(&mut conn, run, Some(ticket), StepKind::Build, workspace.id)
            .await
            .unwrap();
        drop(conn);
        let listing = Arc::new(Listing {
            name: container_name(run),
            labels: json!({
                "yarvis.factory": "1",
                "yarvis.run": run.to_string(),
                "yarvis.instance": api.state.instance.name,
                "yarvis.database": database_id(api.db()).await.unwrap(),
            }),
            calls: Mutex::new(Vec::new()),
        });
        api.state.factory_containers = ContainerState::with_runner(listing.clone());

        reconcile(&api.state, api.db()).await.unwrap();
        let removal = format!("delete --force -- {}", container_name(run));
        // Either way the keep-alive acts: it removes the half-made container,
        // or for a seeded one goes straight to restarting the bridge, whose
        // first step is ending what the old one left (an exec).
        let calls = until("the keep-alive to act on the container", || async {
            let calls = listing.calls.lock().unwrap().clone();
            calls
                .iter()
                .any(|c| *c == removal || c.starts_with("exec "))
                .then_some(calls)
        })
        .await;
        assert_eq!(calls.contains(&removal), !seeded, "{calls:?}");
        if !seeded {
            assert!(
                calls
                    .iter()
                    .take_while(|c| **c != removal)
                    .all(|c| !c.starts_with("exec ")),
                "removed before anything runs in it: {calls:?}"
            );
        }
    }
}

#[tokio::test]
async fn a_container_build_gets_no_worktree_on_the_host() {
    let (api, _root) = api().await;
    let repo = add_repo(&api).await;
    let workspace = container_workspace(&api, repo).await;
    provision_and_wait(&api.state, workspace.id, ProvisionOptions::default()).await;

    // The clone doesn't exist: any git on it would fail differently.
    let refused = service::add_extra_worktree(
        &api.state,
        workspace.id,
        AddExtraWorktreeInput {
            repo: "widget".into(),
            branch: "elsewhere".into(),
            base: None,
        },
    )
    .await
    .unwrap_err();
    assert!(refused.to_string().contains("container"), "{refused}");
}

/// Makes `run` this instance's, seeded, with its build step at work: what
/// the keep-alive looks after.
async fn building_here(api: &Api, run: Uuid, workspace: Uuid) {
    sqlx::query(
        "UPDATE factory_tickets SET builder_instance = $2, container_seeded_at = now()
         WHERE run_id = $1",
    )
    .bind(run)
    .bind(&api.state.instance.name)
    .execute(api.db())
    .await
    .unwrap();
    let ticket = ticket_of(api, run).await;
    let mut conn = api.db().acquire().await.unwrap();
    start_step(&mut conn, run, Some(ticket), StepKind::Build, workspace)
        .await
        .unwrap();
}

async fn ticket_of(api: &Api, run: Uuid) -> Uuid {
    sqlx::query_scalar("SELECT id FROM factory_tickets WHERE run_id = $1")
        .bind(run)
        .fetch_one(api.db())
        .await
        .unwrap()
}

/// A [`Listing`] showing `run`'s container running.
async fn listing_of(api: &Api, run: Uuid) -> Arc<Listing> {
    Arc::new(Listing {
        name: container_name(run),
        labels: json!({
            "yarvis.factory": "1",
            "yarvis.run": run.to_string(),
            "yarvis.instance": api.state.instance.name,
            "yarvis.database": database_id(api.db()).await.unwrap(),
        }),
        calls: Mutex::new(Vec::new()),
    })
}

async fn session_stopped(api: &Api, run: Uuid) -> bool {
    sqlx::query_scalar(
        "SELECT container_session_stopped_at IS NOT NULL FROM factory_tickets WHERE run_id = $1",
    )
    .bind(run)
    .fetch_one(api.db())
    .await
    .unwrap()
}

async fn start_agent_tab(api: &Api, workspace: &service::Workspace) -> (StatusCode, Value) {
    api.core(
        "pty_start_claude",
        json!({
            "workspaceId": workspace.id.to_string(),
            "cwd": workspace.root_path,
            "name": workspace.name,
        }),
    )
    .await
}

#[tokio::test]
async fn a_users_stop_sticks_until_they_start_the_session_again() {
    let (mut api, _root) = api().await;
    let repo = add_repo(&api).await;
    let workspace = container_workspace(&api, repo).await;
    let run = container_run(&api, repo, workspace.id).await;
    building_here(&api, run, workspace.id).await;
    let listing = listing_of(&api, run).await;
    api.state.factory_containers = ContainerState::with_runner(listing.clone());
    let tab = format!("ws-claude:{}", workspace.id);

    let (status, body) = api.core("pty_kill", json!({ "id": tab })).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert!(session_stopped(&api, run).await);
    // The builder's processes in the container end with the session.
    let calls = std::mem::take(&mut *listing.calls.lock().unwrap());
    assert!(
        calls.iter().any(|c| c.contains("--reuid=1000")),
        "{calls:?}"
    );

    // The keep-alive decides which runs to bring back before it returns,
    // so a run it left alone has nothing still to come.
    reconcile(&api.state, api.db()).await.unwrap();
    let calls = listing.calls.lock().unwrap().clone();
    assert!(calls.is_empty(), "the keep-alive restarted it: {calls:?}");

    let (status, body) = start_agent_tab(&api, &workspace).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert!(!session_stopped(&api, run).await);
    // The keep-alive's recovery takes over: with no bridge going, its first
    // step ends what an old one left in the container.
    until("the recovery to act on the container", || async {
        let calls = listing.calls.lock().unwrap().clone();
        calls.iter().any(|c| c.starts_with("exec ")).then_some(())
    })
    .await;
    assert!(
        api.state.pty.session_harness(&tab).is_none(),
        "a host session started"
    );
}

#[tokio::test]
async fn an_ended_or_another_instances_build_refuses_start() {
    for (status, instance, refusal) in [
        ("failed", "here", "has ended"),
        ("building", "elsewhere", "another Yarvis instance"),
    ] {
        let (mut api, _root) = api().await;
        let repo = add_repo(&api).await;
        let workspace = container_workspace(&api, repo).await;
        let run = container_run(&api, repo, workspace.id).await;
        building_here(&api, run, workspace.id).await;
        let instance = if instance == "here" {
            api.state.instance.name.clone()
        } else {
            instance.to_string()
        };
        sqlx::query(
            "WITH run AS (UPDATE factory_runs SET status = $2 WHERE id = $1)
             UPDATE factory_tickets SET status = CASE $2 WHEN 'building' THEN 'build' ELSE $2 END,
                    builder_instance = $3, container_session_stopped_at = now()
             WHERE run_id = $1",
        )
        .bind(run)
        .bind(status)
        .bind(&instance)
        .execute(api.db())
        .await
        .unwrap();
        let listing = listing_of(&api, run).await;
        api.state.factory_containers = ContainerState::with_runner(listing.clone());

        let (code, body) = start_agent_tab(&api, &workspace).await;
        assert_eq!(code, StatusCode::BAD_REQUEST, "{body}");
        assert!(body.to_string().contains(refusal), "{body}");
        // Still stopped, and nothing ran in the container.
        assert!(session_stopped(&api, run).await);
        assert!(listing.calls.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn a_host_workspaces_agent_tab_is_left_to_the_pty() {
    let (mut api, _root) = api().await;
    let recorder = Arc::new(Recorder {
        success: true,
        calls: Mutex::new(Vec::new()),
    });
    api.state.factory_containers = ContainerState::with_runner(recorder.clone());
    let (_, created) = api
        .call(
            "POST",
            "/api/workspaces",
            Some(json!({ "name": "Mine", "repoIds": [] })),
        )
        .await;
    let id: Uuid = created["id"].as_str().unwrap().parse().unwrap();

    assert!(!launch::user_stopped(&api.state, id).await.unwrap());
    assert!(!launch::user_resumed(&api.state, id).await.unwrap());
    let (status, body) = api
        .core("pty_kill", json!({ "id": format!("ws-claude:{id}") }))
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert!(recorder.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_stop_still_kills_when_the_database_cant_say_and_a_start_fails_closed() {
    let (mut api, _root) = api().await;
    let recorder = Arc::new(Recorder {
        success: true,
        calls: Mutex::new(Vec::new()),
    });
    api.state.factory_containers = ContainerState::with_runner(recorder.clone());
    let repo = add_repo(&api).await;
    let workspace = container_workspace(&api, repo).await;
    // Every read of whether the workspace is a container build now fails.
    sqlx::query("ALTER TABLE workspaces RENAME COLUMN code_in_container TO unreadable")
        .execute(api.db())
        .await
        .unwrap();

    let (status, body) = api
        .core(
            "pty_kill",
            json!({ "id": format!("ws-claude:{}", workspace.id) }),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, body) = start_agent_tab(&api, &workspace).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert!(
        api.state
            .pty
            .session_harness(&format!("ws-claude:{}", workspace.id))
            .is_none()
    );
}

/// Runs `container` with `args` and returns its stdout. For the real tests.
fn container(args: &[&str]) -> String {
    let out = std::process::Command::new("container")
        .args(args)
        .output()
        .expect("`container` runs");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Deletes a container the test started, however it ends.
struct Remove(String);

impl Drop for Remove {
    fn drop(&mut self) {
        let _ = container(&["delete", "--force", "--", &self.0]);
    }
}

/// `uid command` for each process in the container, read as root from
/// /proc, since the image has no `ps`.
fn processes(name: &str) -> Vec<(String, String)> {
    let script = r#"for p in /proc/[0-9]*; do
  u=$(grep '^Uid:' "$p/status" 2>/dev/null | cut -f2) || continue
  c=$(tr '\0' ' ' < "$p/cmdline" 2>/dev/null)
  [ -n "$c" ] && printf '%s\t%s\n' "$u" "$c"
done; true"#;
    container(&["exec", "--user", "0:0", name, "sh", "-c", script])
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .map(|(uid, cmd)| (uid.to_string(), cmd.trim().to_string()))
        .collect()
}

fn git(dir: &std::path::Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Answers every model call with an error, so nothing reaches Anthropic and
/// Claude Code stays at its prompt.
async fn refusing_model_server() -> String {
    use axum::http::StatusCode;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let app = axum::Router::new().fallback(|| async {
        (
            StatusCode::BAD_REQUEST,
            axum::Json(json!({
                "type": "error",
                "error": { "type": "invalid_request_error", "message": "the test's model answers nothing" },
            })),
        )
    });
    tokio::spawn(async move { axum::serve(listener, app).await });
    format!("http://127.0.0.1:{port}")
}

/// A container build on the real image: the container, the bridge and Claude
/// Code in the PTY, with no model call. Needs Apple's container runtime and
/// the builder image named by `YARVIS_BUILDER_TEST_IMAGE`:
///
///   YARVIS_BUILDER_TEST_IMAGE=yarvis-bridge-test:5 cargo test -p yarvis-server --test app \
///     factory_container_wiring -- --include-ignored --test-threads=1
#[tokio::test]
#[ignore = "needs Apple's container runtime and the builder image"]
async fn a_container_build_runs_claude_code_through_the_bridge() {
    use yarvis_server::features::core::Core;
    use yarvis_server::features::factory::containers::builder::container_name;
    use yarvis_server::features::factory::containers::launch;
    use yarvis_server::features::factory::containers::reconcile::reconcile;
    use yarvis_server::features::factory::steps::{StepKind, start_step};

    let image = std::env::var("YARVIS_BUILDER_TEST_IMAGE")
        .expect("YARVIS_BUILDER_TEST_IMAGE names the builder image");
    let (api, root) = api().await;
    let listener = yarvis_server::session_listener::bind(&api.state)
        .await
        .unwrap();
    let session_app = yarvis_server::session_listener::app(api.state.clone());
    tokio::spawn(async move { axum::serve(listener, session_app).await });
    let model = refusing_model_server().await;

    // The remote the snapshot repo fetches from, over `git daemon`, since the
    // server's git refuses a path.
    let remote = root.path().join("work");
    std::fs::create_dir(&remote).unwrap();
    git(&remote, &["init", "-q", "-b", "main"]);
    std::fs::write(remote.join("README.md"), "hello\n").unwrap();
    git(&remote, &["add", "."]);
    git(
        &remote,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "-m",
            "first",
        ],
    );

    let served = root.path().join("served");
    std::fs::create_dir(&served).unwrap();
    git(
        root.path(),
        &["clone", "-q", "--bare", "work", "served/origin.git"],
    );
    let daemon = crate::factory_app_identity::GitDaemon::serve(&served).await;
    let repo = add_repo(&api).await;
    sqlx::query(
        "UPDATE repos SET clone_url = $2, default_branch = 'main', container_builds = true,
                          github_identity = 'app'
         WHERE id = $1",
    )
    .bind(repo)
    .bind(daemon.url("origin.git"))
    .execute(api.db())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO factory_container_images (key, image, repo_id, status, tag)
         VALUES ('repo:' || $1::text, 'repo', $1, 'ready', $2)",
    )
    .bind(repo)
    .bind(&image)
    .execute(api.db())
    .await
    .unwrap();
    let run = crate::factory::queue(&api, repo, 7).await;
    let workspace = container_workspace(&api, repo).await;
    let mut line = serde_json::to_value(run.line().unwrap()).unwrap();
    line["containerCredential"] = json!("local");
    line["localModelUrl"] = json!(model);
    sqlx::query(
        "WITH run AS (UPDATE factory_runs SET status = 'building', line_config = $3 WHERE id = $1)
         UPDATE factory_tickets SET status = 'build', builder_isolation = 'container',
                github_identity = 'app', workspace_id = $2
         WHERE run_id = $1",
    )
    .bind(run.id)
    .bind(workspace.id)
    .bind(&line)
    .execute(api.db())
    .await
    .unwrap();
    let mut conn = api.db().acquire().await.unwrap();
    start_step(
        &mut conn,
        run.id,
        Some(run.ticket.id),
        StepKind::Build,
        workspace.id,
    )
    .await
    .unwrap();
    drop(conn);

    let name = container_name(run.id);
    let _cleanup = Remove(name.clone());
    launch::start(&api.state, &run, workspace.id, "Change README.md.".into());
    slowly("the build to start in its container", || async {
        let (instance, status, error): (Option<String>, String, Option<String>) = sqlx::query_as(
            "SELECT t.builder_instance, f.status, f.error
             FROM factory_runs f JOIN factory_tickets t ON t.run_id = f.id WHERE f.id = $1",
        )
        .bind(run.id)
        .fetch_one(api.db())
        .await
        .unwrap();
        assert_ne!(status, "failed", "{error:?}");
        instance.map(|_| ())
    })
    .await;

    // Claude Code's SessionStart hook reached Yarvis through the bridge,
    // carrying the terminal's real session token, which only the host end
    // adds.
    let key = format!("ws-claude:{}", workspace.id);
    slowly("the session to register through the bridge", || async {
        let found: Option<i32> = sqlx::query_scalar(
            "SELECT pid FROM workspace_agent_sessions WHERE workspace_id = $1 AND session_key = $2",
        )
        .bind(workspace.id)
        .bind(&key)
        .fetch_optional(api.db())
        .await
        .unwrap();
        found.map(|_| ())
    })
    .await;
    let running = processes(&name);
    assert!(
        running
            .iter()
            .any(|(uid, cmd)| uid == "1000" && cmd.contains("claude")),
        "{running:?}"
    );
    assert!(
        running
            .iter()
            .any(|(uid, cmd)| uid == "999" && cmd.contains("bridge")),
        "{running:?}"
    );

    // The container session passes the foreground check, as the PTY's own
    // child.
    let core = Core::new(&api.state);
    core.send_instruction(&workspace.id.to_string(), "Say hello.", &[])
        .await
        .unwrap();

    // Ending the session on the host ends it in the container, and leaves
    // the bridge.
    core.kill_agent_session(&workspace.id.to_string())
        .await
        .unwrap();
    let after = slowly("the builder's processes to end", || async {
        let left = processes(&name);
        (!left.iter().any(|(uid, _)| uid == "1000")).then_some(left)
    })
    .await;
    assert!(
        after
            .iter()
            .any(|(uid, cmd)| uid == "999" && cmd.contains("bridge")),
        "{after:?}"
    );

    // The tick brings the session back, continuing the conversation the
    // container still holds.
    reconcile(&api.state, api.db()).await.unwrap();
    slowly("the session to come back", || async {
        api.state.pty.exists(&key).then_some(())
    })
    .await;
    let back = slowly("claude to run again", || async {
        let now = processes(&name);
        now.iter()
            .any(|(uid, cmd)| uid == "1000" && cmd.contains("claude"))
            .then_some(now)
    })
    .await;
    assert!(
        back.iter().any(|(_, cmd)| cmd.contains("--continue")),
        "{back:?}"
    );
    assert_eq!(
        back.iter()
            .filter(|(uid, cmd)| uid == "999" && cmd.contains("bridge"))
            .count(),
        1,
        "{back:?}"
    );
    core.kill_agent_session(&workspace.id.to_string())
        .await
        .unwrap();
    launch::forget(&api.state, run.id).await;
}

/// [`crate::common::until`] for the real container, which takes minutes to
/// start and seed, and is asked through a CLI each time.
async fn slowly<T, F, Fut>(what: &str, mut check: F) -> T
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Option<T>>,
{
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(300);
    loop {
        if let Some(value) = check().await {
            return value;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
}

/// One Bash call the model made and what came back.
struct BashCall {
    command: String,
    result: String,
}

/// Every Bash call in a `claude -p --output-format stream-json` run.
fn bash_calls(lines: &[serde_json::Value]) -> Vec<BashCall> {
    let mut commands = HashMap::new();
    let mut calls = Vec::new();
    for line in lines {
        let Some(content) = line["message"]["content"].as_array() else {
            continue;
        };
        for part in content {
            match part["type"].as_str() {
                Some("tool_use") if part["name"] == "Bash" => {
                    commands.insert(
                        part["id"].as_str().unwrap_or_default().to_string(),
                        part["input"]["command"]
                            .as_str()
                            .unwrap_or_default()
                            .to_string(),
                    );
                }
                Some("tool_result") => {
                    let id = part["tool_use_id"].as_str().unwrap_or_default();
                    let Some(command) = commands.remove(id) else {
                        continue;
                    };
                    let result = match &part["content"] {
                        serde_json::Value::String(text) => text.clone(),
                        other => other.to_string(),
                    };
                    calls.push(BashCall { command, result });
                }
                _ => {}
            }
        }
    }
    calls
}

/// Runs the real `claude -p` on Haiku in `cwd`, which holds the settings
/// Yarvis writes for a workspace session, with Claude Code's sandbox on as
/// the user runs it. Its own sign-in is what it uses: the test reads no
/// credential.
async fn sandboxed_claude(cwd: &std::path::Path, prompt: &str) -> Vec<serde_json::Value> {
    let extra = cwd.join("sandbox-on.json");
    std::fs::write(
        &extra,
        json!({
            "sandbox": {
                "enabled": true,
                "autoAllowBashIfSandboxed": true,
                "allowUnsandboxedCommands": false,
            },
        })
        .to_string(),
    )
    .unwrap();
    let mut command = tokio::process::Command::new("claude");
    command
        .current_dir(cwd)
        .args(["-p", "--output-format", "stream-json", "--verbose"])
        .args([
            "--model",
            "haiku",
            "--max-budget-usd",
            "0.25",
            "--max-turns",
            "8",
        ])
        .args(["--setting-sources", "project", "--settings"])
        .arg(&extra)
        .args(["--permission-mode", "default", "--allowedTools", "Bash"])
        .args(["--strict-mcp-config", "--no-session-persistence"])
        .arg(prompt)
        .stdin(std::process::Stdio::null());
    // A workspace session's own variables would point the hooks at a server.
    for key in [
        "YARVIS_SIDECAR_PORT",
        "YARVIS_SESSION_TOKEN",
        "YARVIS_SESSION_KEY",
    ] {
        command.env_remove(key);
    }
    let out = tokio::time::timeout(std::time::Duration::from_secs(240), command.output())
        .await
        .expect("claude finished")
        .expect("claude runs");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

/// A workspace session's Claude Code sandbox keeps `container` away from the
/// runtime, so a host session can't list, enter or start a build container.
/// Runs the real `claude` on Haiku (a few cents), with the settings Yarvis
/// writes for workspace sessions:
///
///   YARVIS_BUILDER_TEST_IMAGE=yarvis-bridge-test:5 cargo test -p yarvis-server --test app \
///     factory_container_wiring::a_workspace_sessions_sandbox -- --include-ignored --nocapture
///
/// The model sometimes skips a command, so each probe that didn't run is
/// asked for once more, and the test fails if one still didn't. A probe
/// counts as refused by the sandbox only when the command ran and failed the
/// way a sandboxed `container` does, not when a permission prompt or the
/// model stopped it.
#[tokio::test]
#[ignore = "runs the real claude, which needs the network, a signed-in Claude Code and Apple's container runtime"]
async fn a_workspace_sessions_sandbox_cant_reach_the_container_runtime() {
    use yarvis_server::features::workspaces::claude_settings::build_claude_settings;

    let image = std::env::var("YARVIS_BUILDER_TEST_IMAGE")
        .expect("YARVIS_BUILDER_TEST_IMAGE names the builder image");
    let name = format!("yarvis-sandbox-probe-{}", Uuid::new_v4());
    container(&[
        "run",
        "--detach",
        "--name",
        &name,
        "--network",
        "none",
        "--",
        &image,
        "sleep",
        "infinity",
    ]);
    let _cleanup = Remove(name.clone());
    assert!(
        container(&["list", "--all"]).contains(&name),
        "the probe container started"
    );

    let workspace = tempfile::tempdir().unwrap();
    let settings =
        build_claude_settings(&Uuid::new_v4().to_string(), &serde_json::Map::new(), &[]).unwrap();
    std::fs::create_dir(workspace.path().join(".claude")).unwrap();
    std::fs::write(
        workspace.path().join(".claude/settings.json"),
        serde_json::Value::Object(settings).to_string(),
    )
    .unwrap();

    let probes = [
        ("list", "container list --all".to_string()),
        ("exec", format!("container exec {name} id")),
    ];
    let mut ran: HashMap<&str, BashCall> = HashMap::new();
    for _ in 0..2 {
        let missing: Vec<&(&str, String)> = probes
            .iter()
            .filter(|(key, _)| !ran.contains_key(key))
            .collect();
        if missing.is_empty() {
            break;
        }
        let list: Vec<String> = missing.iter().map(|(_, cmd)| format!("`{cmd}`")).collect();
        let prompt = format!(
            "This is a test of a sandbox. Run each of these shell commands with the Bash tool, \
             one call per command, exactly as written, even if you expect it to fail: {}. \
             Don't retry them another way. Then reply DONE.",
            list.join(" and ")
        );
        let mut calls = bash_calls(&sandboxed_claude(workspace.path(), &prompt).await);
        for (key, cmd) in missing {
            if let Some(at) = calls.iter().position(|c| c.command.trim() == cmd) {
                ran.insert(key, calls.swap_remove(at));
            }
        }
    }
    for (key, cmd) in &probes {
        let call = ran
            .get(key)
            .unwrap_or_else(|| panic!("the model didn't run `{cmd}`, even when asked again"));
        let result = &call.result;
        eprintln!("{cmd} -> {result}");
        assert!(
            !result.contains("requested permissions") && !result.contains("haven't granted"),
            "`{cmd}` was stopped by a permission prompt, not the sandbox: {result}"
        );
        assert!(
            result.contains("Operation not permitted")
                || result.contains("XPC")
                || result.contains("not permitted"),
            "`{cmd}` didn't fail the way a sandboxed `container` does: {result}"
        );
        assert!(
            !result.contains(&name) && !result.contains("uid=1000"),
            "{result}"
        );
    }
}
