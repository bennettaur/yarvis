//! The resumable start-work kick-off and pending kick-off prompt retention
//! cases.

use std::sync::Mutex;
use std::time::Duration;

use tokio::sync::Semaphore;
use tokio::sync::mpsc::UnboundedReceiver;
use yarvis_git::{GitFuture, GitRunOptions, GitRunner};
use yarvis_server::features::events::{EventType, ListEvents, list_events};
use yarvis_server::features::tasks::{NewTask, TaskScope, create_task};
use yarvis_server::features::workspaces::service::{
    ArchiveWorkspaceInput, ProvisionEvent, ProvisionOptions, provision_and_wait,
    provision_workspace, resume_kick_offs,
};

use super::*;

/// What a kick-off asked the session starter for.
#[derive(Debug, Clone)]
struct Started {
    workspace_id: String,
    cwd: String,
    remote_control: bool,
    instruction: Option<String>,
    harness: Option<String>,
}

/// `state` with a session starter that always fails, the way the core does
/// when the agent isn't logged in. Every case here sets a starter: without one
/// a kick-off would launch a real agent session through the core.
fn refusing(state: &State) -> State {
    state.with_starter(|_| Box::pin(async { Err("agent not logged in".to_string()) }))
}

/// `state` with a session starter that records each launch and succeeds.
fn recording(state: &State) -> (State, Arc<Mutex<Vec<Started>>>) {
    let started = Arc::new(Mutex::new(Vec::new()));
    let seen = started.clone();
    let state = state.with_starter(move |req| {
        seen.lock().unwrap().push(Started {
            workspace_id: req.workspace_id,
            cwd: req.cwd,
            remote_control: req.remote_control,
            instruction: req.instruction,
            harness: req.harness,
        });
        Box::pin(async { Ok(()) })
    });
    (state, started)
}

/// [`api`], with kick-off sessions that fail to start.
async fn kick_off_api() -> (Api, tempfile::TempDir) {
    let (mut api, root) = api().await;
    api.state.workspaces = refusing(&api.state.workspaces);
    (api, root)
}

async fn widget_id(api: &Api) -> Uuid {
    repo_service(api, "git@github.com:acme/widget.git", None).await
}

async fn create_with(
    api: &Api,
    name: &str,
    repo_ids: Vec<Uuid>,
    brief: Option<&str>,
    harness: Option<&str>,
) -> service::Workspace {
    service::create_workspace(
        &api.state,
        CreateWorkspaceInput {
            name: name.into(),
            repo_ids,
            existing_branches: HashMap::new(),
            task_id: None,
            brief: brief.map(str::to_string),
            harness: harness.map(str::to_string),
            denied_tools: Vec::new(),
            factory_app_builder: false,
            factory_builder_isolation: None,
            code_in_container: false,
            shaping: false,
        },
    )
    .await
    .unwrap()
}

async fn detail(api: &Api, id: Uuid) -> service::WorkspaceDetail {
    service::get_workspace(api.db(), id).await.unwrap().unwrap()
}

fn brief_file(detail: &service::WorkspaceDetail) -> PathBuf {
    Path::new(&detail.root_path)
        .join(".yarvis")
        .join("brief.md")
}

/// Polls the workspace until `done` holds, failing after a few seconds.
async fn wait_for(
    api: &Api,
    id: Uuid,
    what: &str,
    done: impl Fn(&service::WorkspaceDetail) -> bool,
) {
    for _ in 0..500 {
        if done(&detail(api, id).await) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for: {what}");
}

async fn drain(mut events: UnboundedReceiver<ProvisionEvent>) -> Vec<ProvisionEvent> {
    let mut seen = Vec::new();
    while let Some(event) = events.recv().await {
        seen.push(event);
    }
    seen
}

/// [`fake_git`], with `worktree add` held until `gate` has a permit, the way
/// a slow clone keeps a provision in flight.
struct Gated {
    inner: FakeGitRunner,
    gate: Arc<Semaphore>,
}

impl GitRunner for Gated {
    fn run(&self, args: Vec<String>, opts: GitRunOptions) -> GitFuture<'_> {
        Box::pin(async move {
            let res = self.inner.run(args.clone(), opts).await;
            if args.first().map(String::as_str) == Some("worktree")
                && args.get(1).map(String::as_str) == Some("add")
            {
                let _held = self.gate.acquire().await;
            }
            res
        })
    }
}

fn gated(api: &mut Api) -> Arc<Semaphore> {
    let gate = Arc::new(Semaphore::new(0));
    api.state.workspaces = api.state.workspaces.with_git(Arc::new(Gated {
        inner: fake_git(),
        gate: gate.clone(),
    }));
    gate
}

// describe("resumable start-work kick-off")

#[tokio::test]
async fn stores_the_kick_off_prompt_on_the_workspace_sanitized() {
    let (api, _root) = kick_off_api().await;
    let repo = widget_id(&api).await;
    // A zero-width joiner is the kind of hidden character sanitizing strips
    // before the prompt can reach an auto-approved agent session.
    let ws = create_with(
        &api,
        "kickoff",
        vec![repo],
        Some("implement\u{200d} the ticket"),
        None,
    )
    .await;
    assert_eq!(
        detail(&api, ws.id).await.pending_brief.as_deref(),
        Some("implement the ticket")
    );
}

#[tokio::test]
async fn writes_the_prompt_file_itself_so_an_absent_caller_cant_lose_the_ticket() {
    let (api, _root) = kick_off_api().await;
    let repo = widget_id(&api).await;
    let ws = create_with(
        &api,
        "writes prompt",
        vec![repo],
        Some("# Ticket\n\nimplement the ticket"),
        None,
    )
    .await;

    // Nobody follows the run: the client that started it has gone away.
    drop(provision_workspace(
        &api.state,
        ws.id,
        ProvisionOptions::default(),
    ));
    wait_for(&api, ws.id, "the provision to finish", |d| {
        d.status != WorkspaceStatus::Creating && !api.state.workspaces.is_provisioning(ws.id)
    })
    .await;

    let detail = detail(&api, ws.id).await;
    assert_eq!(detail.status, WorkspaceStatus::Active);
    assert_eq!(
        std::fs::read_to_string(brief_file(&detail)).unwrap(),
        "# Ticket\n\nimplement the ticket"
    );
    // Still pending: the prompt is dropped only once a session has it.
    assert_eq!(
        detail.pending_brief.as_deref(),
        Some("# Ticket\n\nimplement the ticket")
    );
}

#[tokio::test]
async fn leaves_no_prompt_file_for_a_workspace_that_wasnt_kicked_off_from_a_ticket() {
    let (api, _root) = kick_off_api().await;
    let repo = widget_id(&api).await;
    let ws = create_with(&api, "no ticket", vec![repo], None, None).await;
    provision_and_wait(&api.state, ws.id, ProvisionOptions::default()).await;

    assert!(!brief_file(&detail(&api, ws.id).await).exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_drive_follows_the_run_in_flight_instead_of_failing() {
    let (mut api, _root) = kick_off_api().await;
    let repo = widget_id(&api).await;
    let ws = create_with(&api, "reopened", vec![repo], None, None).await;

    // Hold the first drive open until the second has joined, the way reopening
    // a workspace mid-provision does.
    let gate = gated(&mut api);
    let first = provision_workspace(&api.state, ws.id, ProvisionOptions::default());
    wait_for(&api, ws.id, "started provisioning", |d| {
        d.repos[0].status.as_str() == "provisioning"
    })
    .await;

    let second = provision_workspace(&api.state, ws.id, ProvisionOptions::default());
    gate.add_permits(1);
    let (first_events, second_events) = tokio::join!(drain(first), drain(second));

    // The joiner sees the run through to the end, including the events it missed.
    assert!(
        second_events
            .iter()
            .any(|e| matches!(e, ProvisionEvent::RepoStart { .. }))
    );
    assert!(
        second_events
            .iter()
            .any(|e| matches!(e, ProvisionEvent::Done { .. }))
    );
    assert!(
        !second_events
            .iter()
            .any(|e| matches!(e, ProvisionEvent::Error { .. }))
    );
    // Exactly the same sequence: nothing lost or doubled across the
    // snapshot/subscribe seam, and the replay stayed ahead of the live events.
    assert_eq!(second_events, first_events);
    assert_eq!(detail(&api, ws.id).await.status, WorkspaceStatus::Active);
}

#[tokio::test]
async fn finishes_the_kick_off_even_when_the_callers_stream_throws_on_every_write() {
    // The reported bug is the user navigating away, which closes the stream.
    // A closed receiver makes every send fail; the run must shrug that off
    // rather than land a cleanly provisioned workspace on `error`.
    let (api, _root) = kick_off_api().await;
    let repo = widget_id(&api).await;
    let ws = create_with(
        &api,
        "stream closed",
        vec![repo],
        Some("implement the ticket"),
        None,
    )
    .await;

    let mut events = provision_workspace(&api.state, ws.id, ProvisionOptions::default());
    events.close();
    drop(events);
    wait_for(&api, ws.id, "the provision to finish", |d| {
        d.status != WorkspaceStatus::Creating && !api.state.workspaces.is_provisioning(ws.id)
    })
    .await;

    let detail = detail(&api, ws.id).await;
    assert_eq!(detail.status, WorkspaceStatus::Active);
    assert!(brief_file(&detail).exists());
}

#[tokio::test]
async fn keeps_the_prompt_and_offers_a_retry_when_the_prompt_file_cant_be_written() {
    let (api, _root) = kick_off_api().await;
    let repo = widget_id(&api).await;
    let ws = create_with(
        &api,
        "unwritable prompt",
        vec![repo],
        Some("implement the ticket"),
        None,
    )
    .await;
    // A file where the `.yarvis` directory needs to go, so the mkdir fails.
    std::fs::create_dir_all(&ws.root_path).unwrap();
    std::fs::write(Path::new(&ws.root_path).join(".yarvis"), "").unwrap();

    provision_and_wait(&api.state, ws.id, ProvisionOptions::default()).await;

    let detail = detail(&api, ws.id).await;
    // Never `active` without the file the agent is launched to read.
    assert_eq!(detail.status, WorkspaceStatus::Error);
    let error = detail.error.clone().unwrap_or_default();
    assert!(error.contains("brief file"), "{error}");
    assert_eq!(
        detail.pending_brief.as_deref(),
        Some("implement the ticket")
    );
}

#[tokio::test]
async fn rewrites_the_prompt_file_when_a_failed_provision_is_retried() {
    // The resume path: a kick-off that failed still carries its ticket, and the
    // retry is what gets it onto disk, including when every repo is already
    // provisioned and there is no git work left to redo.
    let (api, _root) = kick_off_api().await;
    let (status, repo) = api
        .call(
            "POST",
            "/api/repos",
            Some(json!({ "cloneUrl": "git@github.com:acme/retry.git", "setupScript": "exit 1" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{repo}");
    let ws = create_with(
        &api,
        "retried kickoff",
        vec![id(&repo)],
        Some("implement the ticket"),
        None,
    )
    .await;

    provision_and_wait(&api.state, ws.id, ProvisionOptions::default()).await;
    let failed = detail(&api, ws.id).await;
    assert_eq!(failed.status, WorkspaceStatus::Error);
    assert!(!brief_file(&failed).exists());
    assert_eq!(
        failed.pending_brief.as_deref(),
        Some("implement the ticket")
    );

    // Fix what failed, then retry the way the workspace's button does.
    let (status, _) = api
        .call(
            "PATCH",
            &format!("/api/repos/{}", id(&repo)),
            Some(json!({ "setupScript": "true" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    sqlx::query(
        "UPDATE workspace_repos SET status = 'pending', error = NULL WHERE workspace_id = $1",
    )
    .bind(ws.id)
    .execute(api.db())
    .await
    .unwrap();
    provision_and_wait(&api.state, ws.id, ProvisionOptions::default()).await;

    let detail = detail(&api, ws.id).await;
    assert_eq!(detail.status, WorkspaceStatus::Active);
    assert_eq!(
        std::fs::read_to_string(brief_file(&detail)).unwrap(),
        "implement the ticket"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stops_following_when_the_follower_goes_away_without_stopping_the_run() {
    let (mut api, _root) = kick_off_api().await;
    let repo = widget_id(&api).await;
    let ws = create_with(&api, "follower left", vec![repo], None, None).await;

    let gate = gated(&mut api);
    let first = provision_workspace(&api.state, ws.id, ProvisionOptions::default());
    wait_for(&api, ws.id, "started provisioning", |d| {
        d.repos[0].status.as_str() == "provisioning"
    })
    .await;

    let mut follower = provision_workspace(&api.state, ws.id, ProvisionOptions::default());
    let mut follower_events = Vec::new();
    while let Ok(event) = follower.try_recv() {
        follower_events.push(event);
    }
    // Going away is dropping the stream.
    drop(follower);
    let seen_before_leaving = follower_events.len();

    gate.add_permits(1);
    let first_events = drain(first).await;

    // The run finished for everyone else; the follower stopped where it left off.
    assert!(
        first_events
            .iter()
            .any(|e| matches!(e, ProvisionEvent::Done { .. }))
    );
    assert_eq!(follower_events.len(), seen_before_leaving);
    assert!(
        !follower_events
            .iter()
            .any(|e| matches!(e, ProvisionEvent::Done { .. }))
    );
    assert_eq!(detail(&api, ws.id).await.status, WorkspaceStatus::Active);
}

#[tokio::test]
async fn launches_the_session_on_the_ticket_and_drops_the_prompt_it_was_owed() {
    let (mut api, _root) = api().await;
    let (state, started) = recording(&api.state.workspaces);
    api.state.workspaces = state;
    let repo = widget_id(&api).await;
    let ws = create_with(
        &api,
        "launched",
        vec![repo],
        Some("implement the ticket"),
        None,
    )
    .await;

    provision_and_wait(&api.state, ws.id, ProvisionOptions::default()).await;

    let detail = detail(&api, ws.id).await;
    assert_eq!(detail.status, WorkspaceStatus::Active);
    // The session runs at the workspace root, where the prompt file was seeded,
    // and starts on the ticket rather than waiting to be told.
    let started = started.lock().unwrap().clone();
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].cwd, detail.root_path);
    assert!(
        started[0]
            .instruction
            .as_deref()
            .unwrap_or_default()
            .contains(".yarvis/brief.md")
    );
    // Started at the machine, so not remotely controllable.
    assert!(!started[0].remote_control);
    // Nothing owed any more.
    assert_eq!(detail.pending_brief, None);
}

#[tokio::test]
async fn keeps_the_prompt_when_the_session_fails_to_start_so_a_restart_retries() {
    let (mut api, _root) = kick_off_api().await;
    let repo = widget_id(&api).await;
    let ws = create_with(
        &api,
        "launch failed",
        vec![repo],
        Some("implement the ticket"),
        None,
    )
    .await;

    provision_and_wait(&api.state, ws.id, ProvisionOptions::default()).await;

    let failed = detail(&api, ws.id).await;
    // The workspace provisioned fine and stays usable; only the launch failed.
    assert_eq!(failed.status, WorkspaceStatus::Active);
    assert_eq!(
        failed.pending_brief.as_deref(),
        Some("implement the ticket")
    );

    // Which is exactly what the startup sweep picks up.
    let (state, started) = recording(&api.state.workspaces);
    api.state.workspaces = state;
    resume_kick_offs(api.state.clone()).await.unwrap();
    let started: Vec<String> = started
        .lock()
        .unwrap()
        .iter()
        .map(|s| s.workspace_id.clone())
        .collect();
    assert_eq!(started, vec![ws.id.to_string()]);
    assert_eq!(detail(&api, ws.id).await.pending_brief, None);
}

#[tokio::test]
async fn keeps_a_harness_only_for_a_workspace_that_has_a_kick_off_to_run() {
    let (api, _root) = kick_off_api().await;
    let repo = widget_id(&api).await;
    let plain = create_with(&api, "no brief", vec![repo], None, Some("pi")).await;
    assert_eq!(detail(&api, plain.id).await.pending_harness, None);
    let kick_off = create_with(&api, "with brief", vec![repo], Some("do it"), Some("pi")).await;
    assert_eq!(
        detail(&api, kick_off.id).await.pending_harness.as_deref(),
        Some("pi")
    );
}

#[tokio::test]
async fn create_keeps_the_picked_harness_for_the_kick_off_it_owes() {
    let (api, _root) = kick_off_api().await;
    // A harness the user saved but hasn't let the assistant start: the user's
    // own creation may still name it — a kick-off that can't run it falls back
    // to the default, the way a revoked one does.
    write_settings(&api, &pi_saved(false));
    let repo = widget(&api).await;
    let task = create_task(
        api.db(),
        NewTask::new("Ship the delete button", TaskScope::Daily),
    )
    .await
    .unwrap();

    let created = create_workspace(
        &api,
        json!({
            "name": task.title,
            "repoIds": [repo["id"]],
            "taskId": task.id,
            "startWork": true,
            "harness": "pi",
        }),
    )
    .await;

    assert_eq!(
        detail(&api, id(&created)).await.pending_harness.as_deref(),
        Some("pi")
    );
}

#[tokio::test]
async fn create_refuses_a_harness_the_user_has_never_saved() {
    let (api, _root) = kick_off_api().await;
    let repo = widget(&api).await;
    let (status, body) = api
        .call(
            "POST",
            "/api/workspaces",
            Some(json!({ "name": "explore", "repoIds": [repo["id"]], "harness": "nope" })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.to_string().contains("nope"), "{body}");
    // Refused before the workspace is built, so nothing is on the list either.
    let (_, list) = api.call("GET", "/api/workspaces", None).await;
    assert_eq!(list, json!([]), "{list}");
}

#[tokio::test]
async fn create_falls_open_when_the_settings_cannot_be_read() {
    let (api, _root) = kick_off_api().await;
    let repo = widget(&api).await;
    write_settings(&api, "{ not json");
    // The same fail-open as the kick-off's harness check: an id that can't be
    // verified is kept, and the launch path resolves it for real. With
    // readable settings this id would be refused with a 400.
    create_workspace(
        &api,
        json!({ "name": "explore", "repoIds": [repo["id"]], "harness": "pi" }),
    )
    .await;
}

/// Puts `contents` in the app's own settings file, which each test has to itself.
fn write_settings(api: &Api, contents: &str) {
    std::fs::write(api.state.settings.path(), contents).unwrap();
}

/// Settings that save Pi, opened to the assistant or not.
fn pi_saved(assistant_may_use: bool) -> String {
    json!({
        "agentHarnesses": [{
            "id": "pi",
            "name": "Pi",
            "kind": "pi",
            "command": "pi",
            "assistantMayUse": assistant_may_use,
        }]
    })
    .to_string()
}

/// The kick-off's `workspace.session_started` event.
async fn kick_off_event(api: &Api, workspace_id: Uuid) -> Value {
    let rows = list_events(
        api.db(),
        &ListEvents {
            types: vec![EventType::WorkspaceSessionStarted],
            ..ListEvents::default()
        },
    )
    .await
    .unwrap();
    rows.into_iter()
        .filter_map(|r| r.payload)
        .find(|p| p["workspaceId"] == workspace_id.to_string())
        .unwrap_or_else(|| panic!("no session_started event for {workspace_id}"))
}

/// A workspace whose kick-off on `pi` failed once, so a retry is owed.
async fn failed_pi_kick_off(api: &Api, name: &str) -> Uuid {
    let repo = widget_id(api).await;
    let ws = create_with(
        api,
        name,
        vec![repo],
        Some("implement the ticket"),
        Some("pi"),
    )
    .await;
    provision_and_wait(&api.state, ws.id, ProvisionOptions::default()).await;
    ws.id
}

/// Runs the startup sweep and returns the harness each launch asked for.
async fn retried_harnesses(api: &mut Api) -> Vec<Option<String>> {
    let (state, started) = recording(&api.state.workspaces);
    api.state.workspaces = state;
    resume_kick_offs(api.state.clone()).await.unwrap();
    started
        .lock()
        .unwrap()
        .iter()
        .map(|s| s.harness.clone())
        .collect()
}

#[tokio::test]
async fn retries_a_failed_kick_off_with_the_harness_it_was_asked_for() {
    let (mut api, _root) = kick_off_api().await;
    write_settings(&api, &pi_saved(true));
    let id = failed_pi_kick_off(&api, "harness retry").await;
    assert_eq!(
        retried_harnesses(&mut api).await,
        vec![Some("pi".to_string())]
    );
    assert_eq!(detail(&api, id).await.pending_harness, None);
}

#[tokio::test]
async fn retries_a_kick_off_on_the_default_once_its_harness_may_no_longer_be_started() {
    let (mut api, _root) = kick_off_api().await;
    write_settings(&api, &pi_saved(false));
    let id = failed_pi_kick_off(&api, "harness revoked").await;
    assert_eq!(retried_harnesses(&mut api).await, vec![None]);
    let detail = detail(&api, id).await;
    assert_eq!(detail.pending_brief, None);
    assert_eq!(detail.pending_harness, None);
    // The switch shows in the event log, not only the server's.
    let event = kick_off_event(&api, id).await;
    assert_eq!(event["harness"], Value::Null);
    assert_eq!(event["harnessFallbackFrom"], "pi");
}

#[tokio::test]
async fn keeps_a_kick_offs_harness_when_the_settings_cant_be_read() {
    // Read as empty, a broken file would look like the harness was removed.
    let (mut api, _root) = kick_off_api().await;
    write_settings(&api, "{ not json");
    let id = failed_pi_kick_off(&api, "settings unreadable").await;
    assert_eq!(
        retried_harnesses(&mut api).await,
        vec![Some("pi".to_string())]
    );
    let event = kick_off_event(&api, id).await;
    assert_eq!(event["harness"], "pi");
    assert_eq!(event["harnessFallbackFrom"], Value::Null);
}

#[tokio::test]
async fn does_not_launch_a_session_for_a_workspace_with_no_ticket() {
    let (mut api, _root) = api().await;
    let (state, started) = recording(&api.state.workspaces);
    api.state.workspaces = state;
    let repo = widget_id(&api).await;
    let ws = create_with(&api, "no ticket here", vec![repo], None, None).await;

    provision_and_wait(&api.state, ws.id, ProvisionOptions::default()).await;

    assert!(started.lock().unwrap().is_empty());
}

// describe("pending kick-off prompt retention"): the pending prompt is the
// sole record of an unfinished kick-off, so what it must never do is outlive
// one. These pin the places a copy could linger.

#[tokio::test]
async fn keeps_it_out_of_the_workspace_list_which_is_polled_for_every_workspace() {
    let (api, _root) = kick_off_api().await;
    let repo = widget_id(&api).await;
    create_with(
        &api,
        "listed",
        vec![repo],
        Some("implement the ticket"),
        None,
    )
    .await;

    let (_, rows) = api.get("/api/workspaces").await;
    let rows = rows.as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].get("pendingBrief").is_none(), "{}", rows[0]);
    // Nor does the detail route: it is the server's own bookkeeping.
    let (_, one) = api.get(&format!("/api/workspaces/{}", id(&rows[0]))).await;
    assert!(one.get("pendingBrief").is_none(), "{one}");
    // The projection is explicit, so assert the sidebar's fields survive it.
    assert_eq!(rows[0]["name"], "listed");
    assert_eq!(rows[0]["status"], "creating");
    assert_eq!(rows[0]["repoNames"], json!(["widget"]));
    assert!(rows[0].get("archivedAt").is_some(), "{}", rows[0]);
    // The open workspace is where it's wanted, and it's still there.
    assert_eq!(
        detail(&api, id(&rows[0])).await.pending_brief.as_deref(),
        Some("implement the ticket")
    );
}

#[tokio::test]
async fn drops_it_when_the_workspace_is_archived_since_no_session_can_claim_it() {
    let (api, _root) = kick_off_api().await;
    let repo = widget_id(&api).await;
    let ws = create_with(
        &api,
        "archived with prompt",
        vec![repo],
        Some("implement the ticket"),
        None,
    )
    .await;
    provision_and_wait(&api.state, ws.id, ProvisionOptions::default()).await;

    let result = service::archive_workspace(&api.state, ws.id, ArchiveWorkspaceInput::default())
        .await
        .unwrap();
    assert_eq!(result.status, WorkspaceStatus::Archived);
    assert_eq!(detail(&api, ws.id).await.pending_brief, None);
}

#[tokio::test]
async fn composes_a_linked_tasks_brief_itself_when_the_client_asks_to_start_work() {
    let (api, _root) = kick_off_api().await;
    let repo = widget(&api).await;
    let task = create_task(
        api.db(),
        NewTask {
            notes: Some("Behind the existing confirm dialog.".into()),
            ..NewTask::new("Ship the delete button", TaskScope::Daily)
        },
    )
    .await
    .unwrap();

    let created = create_workspace(
        &api,
        json!({
            "name": task.title,
            "repoIds": [repo["id"]],
            "taskId": task.id,
            "startWork": true,
        }),
    )
    .await;

    // The brief is composed here, not sent: a client can't put arbitrary text
    // in front of an auto-approved session.
    let brief = detail(&api, id(&created))
        .await
        .pending_brief
        .clone()
        .unwrap_or_default();
    assert!(brief.contains("Ship the delete button"), "{brief}");
    assert!(
        brief.contains("Behind the existing confirm dialog."),
        "{brief}"
    );
}

#[tokio::test]
async fn links_a_task_without_a_kick_off_when_the_client_doesnt_ask_to_start_work() {
    let (api, _root) = kick_off_api().await;
    let repo = widget(&api).await;
    let task = create_task(
        api.db(),
        NewTask {
            notes: Some("later".into()),
            ..NewTask::new("Poke at it", TaskScope::Daily)
        },
    )
    .await
    .unwrap();

    let created = create_workspace(
        &api,
        json!({ "name": task.title, "repoIds": [repo["id"]], "taskId": task.id }),
    )
    .await;

    let detail = detail(&api, id(&created)).await;
    assert_eq!(detail.pending_brief, None);
    let tasks: Vec<Uuid> = detail.tasks.iter().map(|t| t.id).collect();
    assert_eq!(tasks, vec![task.id]);
}

#[tokio::test]
async fn refuses_a_task_id_that_resolves_to_nothing() {
    let (api, _root) = kick_off_api().await;
    let repo = widget(&api).await;
    let (status, _) = api
        .call(
            "POST",
            "/api/workspaces",
            Some(json!({
                "name": "ghost",
                "repoIds": [repo["id"]],
                "taskId": "00000000-0000-0000-0000-000000000000",
                "startWork": true,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}
