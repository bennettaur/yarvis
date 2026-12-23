//! Running a container run's build: the container, the builder's checkout
//! and home folder, the bridge, and the session, started when the build
//! starts and kept running by the factory's tick.
//!
//! Killing a `container exec` on the host leaves its command running in the
//! VM, so before a bridge or a session is started again, and whenever the
//! host ends one, what the old one left is killed inside the container
//! ([`builder::kill_user`]).

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use sqlx::PgPool;
use tokio::sync::Mutex;
use uuid::Uuid;
use yarvis_bridge::image::{BRIDGE_ID, BUILDER_ID};

use super::bridge::{self, BridgeHandle};
use super::builder::{self, Incoming, NewContainer, container_name, database_id};
use super::runner::{Invocation, Program};
use super::session::home_files;
use super::store::{get_image, repo_key};
use crate::AppState;
use crate::features::core::{Core, SpawnContainerSession};
use crate::features::factory::pr_review::snapshot::{
    FETCH_TIMEOUT, checked_branch, ensure_repo, published_ref, run_git, snapshot_lock,
    snapshot_repo,
};
use crate::features::factory::steps::live_step_for_session;
use crate::features::factory::store::{
    FactoryRun, build_key_sql, fail_ticket, get_ticket_run, record_ticket_event,
};
use crate::features::workspaces::brief::write_workspace_brief;
use crate::features::workspaces::service::{
    ProvisionEvent, ProvisionOptions, code_in_container, provision_and_wait,
};

/// How long a build waits for its repo's layer image to finish building.
const LAYER_WAIT: Duration = Duration::from_secs(90 * 60);
/// How often a build checks whether that image is ready.
const LAYER_POLL: Duration = Duration::from_secs(5);
/// How many times the tick may restart a run's bridge or session, or
/// recreate its container, within [`RESTART_WINDOW`], before it fails the
/// run instead: past that it is crashing, not recovering.
const MAX_RESTARTS: usize = 3;
const RESTART_WINDOW: Duration = Duration::from_secs(60 * 60);
/// For `container start` on a stopped container.
const START_TIMEOUT: Duration = Duration::from_secs(120);

/// The bridges this server runs, when each build was last restarted, and
/// which builds are being brought back right now. All keyed by
/// [`FactoryRun::build_key`], as the containers are named.
#[derive(Clone, Default)]
pub struct Live {
    bridges: Arc<Mutex<HashMap<Uuid, BridgeHandle>>>,
    restarts: Arc<std::sync::Mutex<HashMap<Uuid, Vec<Instant>>>>,
    recovering: Arc<std::sync::Mutex<HashSet<Uuid>>>,
    last_errors: Arc<std::sync::Mutex<HashMap<Uuid, String>>>,
}

/// Takes a build out of [`Live::recovering`] when its recovery ends, however
/// it ends.
struct Recovering {
    live: Live,
    build: Uuid,
}

impl Drop for Recovering {
    fn drop(&mut self) {
        let mut set = self
            .live
            .recovering
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        set.remove(&self.build);
    }
}

impl Live {
    fn last_error(&self, build: Uuid) -> Option<String> {
        let errors = self.last_errors.lock().unwrap_or_else(|e| e.into_inner());
        errors.get(&build).cloned()
    }

    fn set_last_error(&self, build: Uuid, error: String) {
        let mut errors = self.last_errors.lock().unwrap_or_else(|e| e.into_inner());
        errors.insert(build, error);
    }

    /// Marks `build` as recovering, or `None` when a recovery is already
    /// under way.
    fn start_recovery(&self, build: Uuid) -> Option<Recovering> {
        let mut set = self.recovering.lock().unwrap_or_else(|e| e.into_inner());
        set.insert(build).then(|| Recovering {
            live: self.clone(),
            build,
        })
    }

    /// Counts a restart of `build`, or refuses one past the cap.
    fn allow_restart(&self, build: Uuid) -> bool {
        let mut restarts = self.restarts.lock().unwrap_or_else(|e| e.into_inner());
        let times = restarts.entry(build).or_default();
        times.retain(|at| at.elapsed() < RESTART_WINDOW);
        if times.len() >= MAX_RESTARTS {
            return false;
        }
        times.push(Instant::now());
        true
    }
}

/// Where the builder's checkout comes from.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Seed {
    /// The base branch, for a new build.
    Base,
    /// The commit the engine last published, for a container recreated
    /// mid-run, or the base when nothing is published yet.
    LastPublished,
}

/// The run's repo, as its build workspace records it.
struct Checkout {
    repo: String,
    branch: String,
    base_branch: String,
    remote_url: String,
}

async fn load_checkout(db: &PgPool, run: &FactoryRun) -> Result<Checkout, String> {
    let workspace = run
        .ticket
        .workspace_id
        .ok_or("the run has no build workspace")?;
    let row: Option<(String, String, String, String)> = sqlx::query_as(
        "SELECT r.repo, wr.branch, wr.base_branch, r.clone_url
         FROM workspace_repos wr JOIN repos r ON r.id = wr.repo_id
         WHERE wr.workspace_id = $1 AND wr.repo_id = $2",
    )
    .bind(workspace)
    .bind(run.ticket.repo_id)
    .fetch_optional(db)
    .await
    .map_err(|e| e.to_string())?;
    let (repo, branch, base_branch, remote_url) =
        row.ok_or("the build workspace doesn't record the run's repo")?;
    Ok(Checkout {
        repo,
        branch,
        base_branch,
        remote_url,
    })
}

/// Starts the ticket's build in its container in the background, failing the
/// ticket if it can't.
pub fn start(state: &AppState, run: &FactoryRun, workspace_id: Uuid, brief: String) {
    let state = state.clone();
    let (build, ticket_id) = (run.build_key(), run.ticket.id);
    // Held for the whole launch, so keep_alive leaves the run alone until
    // it's up. A server that dies mid-launch drops it, and the tick then
    // brings the run back.
    let Some(guard) = state.factory_containers.live.start_recovery(build) else {
        tracing::warn!(
            "[factory] build {build} is already being brought up; not launching it again"
        );
        return;
    };
    tokio::spawn(async move {
        let _guard = guard;
        if let Err(e) = launch(&state, ticket_id, workspace_id, &brief).await {
            tracing::warn!("[factory] the container of build {build} didn't start: {e}");
            if let Ok(db) = state.db.pool() {
                let _ = fail_ticket(
                    db,
                    ticket_id,
                    &format!("the build container didn't start: {e}"),
                )
                .await;
            }
        }
    });
}

async fn launch(
    state: &AppState,
    ticket_id: Uuid,
    workspace_id: Uuid,
    brief: &str,
) -> Result<(), String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    if let ProvisionEvent::Error { message } =
        provision_and_wait(state, workspace_id, ProvisionOptions::default()).await
    {
        return Err(format!("the build workspace wasn't made: {message}"));
    }
    let root: Option<String> =
        sqlx::query_scalar("SELECT root_path FROM workspaces WHERE id = $1 AND code_in_container")
            .bind(workspace_id)
            .fetch_optional(db)
            .await
            .map_err(|e| e.to_string())?;
    let root = root.ok_or("the build workspace isn't a container build's")?;
    // Kept on the host too, for a container recreated mid-run.
    write_workspace_brief(Path::new(&root), brief)
        .await
        .map_err(|e| format!("couldn't write the brief: {e}"))?;
    // From here keep_alive can bring the run back from the host brief.
    sqlx::query("UPDATE factory_tickets SET builder_instance = $2 WHERE id = $1")
        .bind(ticket_id)
        .bind(&state.instance.name)
        .execute(db)
        .await
        .map_err(|e| e.to_string())?;
    let run = get_ticket_run(db, ticket_id)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("the run is gone")?;
    bring_up(state, db, &run, Seed::Base, brief).await?;
    start_bridge(state, db, &run).await?;
    spawn_session(state, &run, false).await
}

/// Makes the run's container and gives the builder its checkout and home
/// folder.
async fn bring_up(
    state: &AppState,
    db: &PgPool,
    run: &FactoryRun,
    seed: Seed,
    brief: &str,
) -> Result<(), String> {
    let checkout = load_checkout(db, run).await?;
    let image = layer_image(state, db, run.ticket.repo_id).await?;
    let database = database_id(db).await?;
    let runner = state.factory_containers.runner();
    set_seeded(db, run.ticket.id, false).await?;
    builder::create(
        runner,
        &NewContainer {
            build_key: run.build_key(),
            image: &image,
            instance: &state.instance.name,
            database: &database,
        },
    )
    .await?;
    seed_checkout(state, run, &checkout, seed).await?;
    let workspace = run
        .ticket
        .workspace_id
        .ok_or("the run has no build workspace")?;
    let folder = tempfile::tempdir().map_err(|e| e.to_string())?;
    for (index, (path, contents)) in home_files(workspace, brief)?.into_iter().enumerate() {
        let file = folder.path().join(index.to_string());
        std::fs::write(&file, contents).map_err(|e| e.to_string())?;
        builder::write_file(runner, run.build_key(), &path, &file).await?;
    }
    set_seeded(db, run.ticket.id, true).await
}

/// Records whether the ticket's container has its checkout and home folder.
async fn set_seeded(db: &PgPool, ticket_id: Uuid, seeded: bool) -> Result<(), String> {
    sqlx::query(
        "UPDATE factory_tickets
         SET container_seeded_at = CASE WHEN $2 THEN now() END
         WHERE id = $1",
    )
    .bind(ticket_id)
    .bind(seeded)
    .execute(db)
    .await
    .map(|_| ())
    .map_err(|e| e.to_string())
}

/// The repo's layer image once it's ready, building it first if it isn't.
async fn layer_image(state: &AppState, db: &PgPool, repo_id: Uuid) -> Result<String, String> {
    let key = repo_key(repo_id);
    let deadline = Instant::now() + LAYER_WAIT;
    let mut asked = false;
    loop {
        let row = get_image(db, &key).await.map_err(|e| e.to_string())?;
        match row.as_ref().map(|r| (r.status.as_str(), r.tag.as_deref())) {
            Some(("ready", Some(tag))) => return Ok(tag.to_string()),
            Some(("building", _)) => {}
            Some(("failed", _)) if asked => {
                return Err("the repo's container image didn't build; see Settings".into());
            }
            _ if !asked => {
                asked = true;
                match super::build::start_repo_rebuild(state, repo_id).await {
                    Ok(()) | Err(super::build::StartError::Busy) => {}
                    Err(super::build::StartError::NotReady(problems)) => {
                        return Err(format!(
                            "the container runtime can't build here: {}",
                            problems.join("; ")
                        ));
                    }
                    Err(super::build::StartError::NoRepo) => return Err("the repo is gone".into()),
                    Err(super::build::StartError::Failed(e)) => {
                        return Err(format!("couldn't build the repo's image: {e}"));
                    }
                }
            }
            _ => {}
        }
        if Instant::now() > deadline {
            return Err("the repo's container image took too long to build".into());
        }
        tokio::time::sleep(LAYER_POLL).await;
    }
}

/// Fetches what the builder starts from into the snapshot repo, bundles it
/// and seeds the container's checkout with it.
async fn seed_checkout(
    state: &AppState,
    run: &FactoryRun,
    checkout: &Checkout,
    seed: Seed,
) -> Result<(), String> {
    let base_branch = checked_branch(&checkout.base_branch)?;
    let branch = checked_branch(&checkout.branch)?;
    if checkout.remote_url.is_empty() || checkout.remote_url.starts_with('-') {
        return Err("the repo has no remote URL git can be given".into());
    }
    let published = match seed {
        Seed::LastPublished => run.ticket.published_head_sha.clone(),
        Seed::Base => None,
    };
    let local = match published {
        Some(_) => published_ref(run.build_key()),
        None => format!("refs/factory/seed/{}", run.build_key()),
    };
    let remote_branch = if published.is_some() {
        branch
    } else {
        base_branch
    };
    let runner = state.workspaces.git();
    let snapshot = snapshot_repo(state, run.ticket.repo_id);
    let folder = tempfile::tempdir().map_err(|e| e.to_string())?;
    let bundle = folder.path().join("seed.bundle");
    let bundle_path = bundle.to_str().ok_or("the temp folder's path isn't text")?;
    let commit = {
        let _lock = state
            .workspaces
            .repo_locks()
            .lock(&snapshot_lock(run.ticket.repo_id))
            .await;
        ensure_repo(runner, &snapshot).await?;
        let spec = format!("+refs/heads/{remote_branch}:{local}");
        run_git(
            runner,
            &snapshot,
            &[
                "fetch",
                "--no-tags",
                "--no-recurse-submodules",
                "--",
                &checkout.remote_url,
                &spec,
            ],
            Some(FETCH_TIMEOUT),
        )
        .await
        .map_err(|e| format!("couldn't fetch {remote_branch} from the remote: {e}"))?;
        let commit = run_git(
            runner,
            &snapshot,
            &["rev-parse", "--verify", &format!("{local}^{{commit}}")],
            None,
        )
        .await?
        .trim()
        .to_string();
        // The publish's prerequisite check trusts the seed to be the base or
        // the published head, so the branch must still be what was published.
        if let Some(published) = &published
            && *published != commit
        {
            return Err("the PR branch isn't at the commit the factory published".into());
        }
        run_git(
            runner,
            &snapshot,
            &["bundle", "create", "-q", bundle_path, &local],
            None,
        )
        .await?;
        if published.is_none() {
            let _ = run_git(runner, &snapshot, &["update-ref", "-d", &local], None).await;
        }
        commit
    };
    builder::seed(
        state.factory_containers.runner(),
        run.build_key(),
        &checkout.repo,
        Incoming {
            bundle: &bundle,
            bundle_ref: &local,
        },
        branch,
        &commit,
    )
    .await
}

/// Starts the run's bridge, after ending whatever an earlier one left in
/// the container. Needs the run's build step at work.
async fn start_bridge(state: &AppState, db: &PgPool, run: &FactoryRun) -> Result<(), String> {
    let workspace = run
        .ticket
        .workspace_id
        .ok_or("the run has no build workspace")?;
    let step = live_step_for_session(db, &format!("ws-claude:{workspace}"))
        .await
        .map_err(|e| e.to_string())?
        .ok_or("the run has no build step at work")?;
    let live = &state.factory_containers.live;
    let build = run.build_key();
    // The lock is held only to swap handles, so other runs' checks don't
    // wait on this one's container commands.
    let old = live.bridges.lock().await.remove(&build);
    if let Some(old) = old {
        old.stop().await;
    }
    builder::kill_user(state.factory_containers.runner(), build, BRIDGE_ID).await?;
    write_registry_ca(state, build).await?;
    let handle = bridge::start(state, &container_name(build), run, &step).await?;
    if let Some(stray) = live.bridges.lock().await.insert(build, handle) {
        stray.stop().await;
    }
    Ok(())
}

/// Writes the CA the bridge's read-only npm registry answers with where the
/// session's `NODE_EXTRA_CA_CERTS` points. The server makes a new one each
/// time it starts, so it is written with every bridge. The builder can
/// overwrite it, which only breaks its own installs.
async fn write_registry_ca(state: &AppState, build: Uuid) -> Result<(), String> {
    let ca = yarvis_bridge::host::RegistryCa::shared()?;
    let folder = tempfile::tempdir().map_err(|e| e.to_string())?;
    let file = folder.path().join("registry-ca.pem");
    std::fs::write(&file, ca.pem()).map_err(|e| e.to_string())?;
    builder::write_file(
        state.factory_containers.runner(),
        build,
        yarvis_bridge::container::REGISTRY_CA_PATH,
        &file,
    )
    .await
}

/// Starts the run's session, after ending whatever an earlier one left in
/// the container. Starts nothing once the user has stopped it.
async fn spawn_session(state: &AppState, run: &FactoryRun, resume: bool) -> Result<(), String> {
    let workspace = run
        .ticket
        .workspace_id
        .ok_or("the run has no build workspace")?;
    let db = state.db.pool().map_err(|e| e.to_string())?;
    // A recovery can take minutes, and the user may stop the session while
    // it runs.
    if user_stopped_at(db, run.ticket.id).await? {
        return Ok(());
    }
    // End the host's `container exec` first: while it is running, the spawn
    // below leaves it alone, and the kill would leave no session at all.
    let core = Core::new(state);
    core.kill_agent_session(&workspace.to_string())
        .await
        .map_err(|e| e.to_string())?;
    builder::kill_user(
        state.factory_containers.runner(),
        run.build_key(),
        BUILDER_ID,
    )
    .await?;
    core.spawn_container_agent_session(SpawnContainerSession {
        workspace_id: workspace,
        build_key: run.build_key(),
        resume,
    })
    .await
    .map_err(|e| e.to_string())?;
    // A stop recorded during the spawn may have killed nothing yet, so it is
    // carried out here. One recorded after this point kills the new session
    // itself.
    if user_stopped_at(db, run.ticket.id).await? {
        core.kill_agent_session(&workspace.to_string())
            .await
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Whether the user stopped the ticket's session from its agent tab.
async fn user_stopped_at(db: &PgPool, ticket_id: Uuid) -> Result<bool, String> {
    sqlx::query_scalar(
        "SELECT container_session_stopped_at IS NOT NULL FROM factory_tickets WHERE id = $1",
    )
    .bind(ticket_id)
    .fetch_one(db)
    .await
    .map_err(|e| e.to_string())
}

/// What the tick's container listing showed of a run's container.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seen {
    Running,
    Stopped,
    Missing,
}

/// A container build this instance owns, still at work.
#[derive(sqlx::FromRow)]
struct Owned {
    /// [`FactoryRun::build_key`].
    build: Uuid,
    ticket_id: Uuid,
    workspace_id: Uuid,
    /// Whether its container got its checkout and home folder.
    seeded: bool,
}

/// Keeps this instance's container builds going: for each ticket whose build
/// step is at work, a missing container is recreated from the last
/// published commit, a stopped one started, and a dead bridge or session
/// started again. Past [`MAX_RESTARTS`] in an hour the ticket fails instead.
/// `containers` maps build keys to what the reconcile listed.
///
/// Each recovery runs as its own task, one per build at a time: bringing a
/// container back can wait on a layer image or a fetch for longer than
/// the tick's deadline, which would cancel it and still spend a restart.
pub async fn keep_alive(
    state: &AppState,
    db: &PgPool,
    containers: &HashMap<Uuid, Seen>,
) -> Result<(), String> {
    let live = &state.factory_containers.live;
    for run in owned_runs(state, db, None).await? {
        let seen = containers.get(&run.build).copied().unwrap_or(Seen::Missing);
        let Some(guard) = live.start_recovery(run.build) else {
            continue;
        };
        let alive = liveness(state, &run).await;
        if seen == Seen::Running && run.seeded && alive == (true, true) {
            continue;
        }
        recover(state, db, run, seen, alive, guard, true);
    }
    Ok(())
}

/// This instance's container builds whose build step is at work and whose
/// session the user hasn't stopped; only ticket `only`'s, when given.
async fn owned_runs(
    state: &AppState,
    db: &PgPool,
    only: Option<Uuid>,
) -> Result<Vec<Owned>, String> {
    sqlx::query_as(concat!(
        "SELECT ",
        build_key_sql!(),
        " AS build, t.id AS ticket_id, t.workspace_id,
                t.container_seeded_at IS NOT NULL AS seeded
         FROM factory_tickets t
         JOIN workspaces w ON w.id = t.workspace_id
         WHERE t.builder_isolation = 'container' AND t.builder_instance = $1
           AND t.container_session_stopped_at IS NULL
           AND ($2::uuid IS NULL OR t.id = $2)
           AND w.code_in_container AND w.status NOT IN ('archiving', 'archived')
           AND EXISTS (SELECT 1 FROM factory_steps s
                       WHERE s.ticket_id = t.id AND s.kind = 'build'
                         AND s.status IN ('running', 'waiting'))"
    ))
    .bind(&state.instance.name)
    .bind(only)
    .fetch_all(db)
    .await
    .map_err(|e| e.to_string())
}

/// Brings `run` back in the background, holding `guard` until it's done.
/// `alive` is whether its bridge and session are going. `counted` spends
/// one of its [`MAX_RESTARTS`], which a user's own Start doesn't, since
/// that isn't the build crashing.
fn recover(
    state: &AppState,
    db: &PgPool,
    run: Owned,
    seen: Seen,
    alive: (bool, bool),
    guard: Recovering,
    counted: bool,
) {
    let (state, db) = (state.clone(), db.clone());
    tokio::spawn(async move {
        let _guard = guard;
        let live = &state.factory_containers.live;
        if counted && !live.allow_restart(run.build) {
            let last = live.last_error(run.build).map(|e| format!(" (last: {e})"));
            let message = format!(
                "the build container's session or bridge stopped {MAX_RESTARTS} times within an hour{}",
                last.unwrap_or_default()
            );
            tracing::warn!("[factory] build {}: {message}", run.build);
            let _ = fail_ticket(&db, run.ticket_id, &message).await;
            return;
        }
        // A failed attempt is retried on a later tick, within the cap,
        // since most failures here (a busy VM, a slow start) pass.
        let (bridge_alive, session_alive) = alive;
        if let Err(e) = keep_run_alive(&state, &db, &run, seen, bridge_alive, session_alive).await {
            tracing::warn!("[factory] couldn't keep build {} going: {e}", run.build);
            live.set_last_error(run.build, e);
        }
    });
}

/// Whether the run's bridge and session are still going.
async fn liveness(state: &AppState, owned: &Owned) -> (bool, bool) {
    let bridge_alive = state
        .factory_containers
        .live
        .bridges
        .lock()
        .await
        .get(&owned.build)
        .is_some_and(|b| !b.is_finished());
    let session_alive = state
        .pty
        .exists(&format!("ws-claude:{}", owned.workspace_id));
    (bridge_alive, session_alive)
}

async fn keep_run_alive(
    state: &AppState,
    db: &PgPool,
    owned: &Owned,
    seen: Seen,
    bridge_alive: bool,
    session_alive: bool,
) -> Result<(), String> {
    let run = get_ticket_run(db, owned.ticket_id)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("the run is gone")?;
    let runner = state.factory_containers.runner();
    let mut seen = seen;
    if seen != Seen::Missing && !owned.seeded {
        // Made but never seeded: resuming would start Claude Code with no
        // checkout, so it goes, and is made again.
        tracing::warn!(
            "[factory] removing the half-made container of build {}",
            owned.build
        );
        let old = state
            .factory_containers
            .live
            .bridges
            .lock()
            .await
            .remove(&owned.build);
        if let Some(old) = old {
            old.stop().await;
        }
        builder::remove(runner, &container_name(owned.build)).await?;
        seen = Seen::Missing;
    }
    match seen {
        Seen::Missing => {
            tracing::warn!(
                "[factory] recreating the missing container of build {}",
                owned.build
            );
            let root: String = sqlx::query_scalar("SELECT root_path FROM workspaces WHERE id = $1")
                .bind(owned.workspace_id)
                .fetch_one(db)
                .await
                .map_err(|e| e.to_string())?;
            let brief = tokio::fs::read_to_string(Path::new(&root).join(".yarvis/brief.md"))
                .await
                .map_err(|e| format!("couldn't read the run's brief: {e}"))?;
            Core::new(state)
                .kill_agent_session(&owned.workspace_id.to_string())
                .await
                .map_err(|e| e.to_string())?;
            bring_up(state, db, &run, Seed::LastPublished, &brief).await?;
            let _ = record_ticket_event(db, &run, "container_recreated", None).await;
            start_bridge(state, db, &run).await?;
            return spawn_session(state, &run, false).await;
        }
        Seen::Stopped => {
            let out = runner
                .run(Invocation {
                    program: Program::Container,
                    args: vec!["start".into(), "--".into(), container_name(owned.build)],
                    cwd: None,
                    timeout: START_TIMEOUT,
                })
                .await?;
            if !out.success {
                return Err(format!(
                    "the build container didn't start again: {}",
                    builder::shown_stderr(&out.stderr)
                ));
            }
            start_bridge(state, db, &run).await?;
            return spawn_session(state, &run, true).await;
        }
        Seen::Running => {}
    }
    if !bridge_alive {
        start_bridge(state, db, &run).await?;
    }
    if !session_alive {
        spawn_session(state, &run, true).await?;
    }
    Ok(())
}

/// Why a container build's agent tab couldn't be stopped or started.
#[derive(Debug)]
pub enum TabError {
    /// The request can't be met, such as starting an ended build's session.
    Refused(&'static str),
    /// The server couldn't do it: the database or the container failed.
    Failed(String),
}

impl TabError {
    fn failed(e: impl std::fmt::Display) -> Self {
        Self::Failed(e.to_string())
    }
}

/// The user stopped a container build's session from its agent tab: the
/// keep-alive leaves the run alone until they start it again, and the
/// builder's processes in the container end with the session. `false` when
/// `workspace_id` isn't a container build's.
pub async fn user_stopped(state: &AppState, workspace_id: Uuid) -> Result<bool, TabError> {
    let db = state.db.pool().map_err(TabError::failed)?;
    if !in_container(db, workspace_id).await? {
        return Ok(false);
    }
    // Recorded before the kill: a recovery that spawns after reading the
    // stop as unset checks it again once its session is up.
    sqlx::query(
        "UPDATE factory_tickets SET container_session_stopped_at = now()
         WHERE workspace_id = $1 AND builder_isolation = 'container'",
    )
    .bind(workspace_id)
    .execute(db)
    .await
    .map_err(TabError::failed)?;
    Core::new(state)
        .kill_agent_session(&workspace_id.to_string())
        .await
        .map_err(TabError::failed)?;
    Ok(true)
}

/// The user started a container build's session from its agent tab: the
/// keep-alive looks after it again, and brings it back now the way it
/// would on a tick, so the session carries on its conversation. `false`
/// when `workspace_id` isn't a container build's.
pub async fn user_resumed(state: &AppState, workspace_id: Uuid) -> Result<bool, TabError> {
    let db = state.db.pool().map_err(TabError::failed)?;
    if !in_container(db, workspace_id).await? {
        return Ok(false);
    }
    // Only the instance that started the build restarts it, as on a tick.
    let ticket: Option<(Uuid, Uuid)> = sqlx::query_as(concat!(
        "UPDATE factory_tickets t SET container_session_stopped_at = NULL
         WHERE workspace_id = $1 AND builder_isolation = 'container'
           AND status IN ('build', 'pr_review', 'pr_open') AND builder_instance = $2
         RETURNING t.id, ",
        build_key_sql!()
    ))
    .bind(workspace_id)
    .bind(&state.instance.name)
    .fetch_optional(db)
    .await
    .map_err(TabError::failed)?;
    let Some((ticket_id, build)) = ticket else {
        return Err(why_not_resumed(db, workspace_id).await?);
    };
    if state.pty.exists(&format!("ws-claude:{workspace_id}")) {
        return Ok(true);
    }
    let Some(guard) = state.factory_containers.live.start_recovery(build) else {
        // A recovery is already running, and it starts the session.
        return Ok(true);
    };
    let Some(run) = owned_runs(state, db, Some(ticket_id))
        .await
        .map_err(TabError::failed)?
        .pop()
    else {
        return Err(TabError::Refused(
            "this build isn't at a step its session works on, so the session can't start",
        ));
    };
    let seen = super::reconcile::seen_containers(state, db)
        .await
        .map_err(TabError::failed)?
        .get(&build)
        .copied()
        .unwrap_or(Seen::Missing);
    let alive = liveness(state, &run).await;
    recover(state, db, run, seen, alive, guard, false);
    Ok(true)
}

/// Why no run of `workspace_id` could be resumed by this instance.
async fn why_not_resumed(db: &PgPool, workspace_id: Uuid) -> Result<TabError, TabError> {
    let instance: Option<Option<String>> = sqlx::query_scalar(
        "SELECT builder_instance FROM factory_tickets
         WHERE workspace_id = $1 AND builder_isolation = 'container'
           AND status IN ('build', 'pr_review', 'pr_open')",
    )
    .bind(workspace_id)
    .fetch_optional(db)
    .await
    .map_err(TabError::failed)?;
    Ok(TabError::Refused(match instance {
        None => "this build has ended, so its session can't start again",
        Some(None) => "this build is still starting; its session starts once it's up",
        Some(Some(_)) => {
            "another Yarvis instance runs this build, so its session can only start there"
        }
    }))
}

async fn in_container(db: &PgPool, workspace_id: Uuid) -> Result<bool, TabError> {
    code_in_container(db, workspace_id)
        .await
        .map_err(TabError::failed)
}

/// Stops a build's bridge, when its container is about to go.
pub async fn forget(state: &AppState, build: Uuid) {
    let handle = state
        .factory_containers
        .live
        .bridges
        .lock()
        .await
        .remove(&build);
    if let Some(handle) = handle {
        handle.stop().await;
    }
    state
        .factory_containers
        .live
        .restarts
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&build);
    state
        .factory_containers
        .live
        .last_errors
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&build);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restarts_stop_at_the_cap() {
        let live = Live::default();
        let run = Uuid::new_v4();
        for _ in 0..MAX_RESTARTS {
            assert!(live.allow_restart(run));
        }
        assert!(!live.allow_restart(run));
        assert!(live.allow_restart(Uuid::new_v4()));
    }

    #[test]
    fn a_run_has_one_recovery_at_a_time() {
        let live = Live::default();
        let run = Uuid::new_v4();
        let first = live.start_recovery(run).expect("nothing is recovering yet");
        assert!(live.start_recovery(run).is_none());
        assert!(live.start_recovery(Uuid::new_v4()).is_some());
        drop(first);
        assert!(live.start_recovery(run).is_some());
    }
}
