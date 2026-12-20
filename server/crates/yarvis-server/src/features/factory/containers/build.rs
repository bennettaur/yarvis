//! Building the factory's images with `container build`, and checking
//! whether the image a repo would run from is current. Builds run in the
//! background; their outcome lands on the image's row for Settings to show.
//!
//! A repo layer runs the user's container setup script inside the build VM
//! with the network on, and fetching its dependencies can run code from the
//! default branch too: a `.cargo/config` credential provider, a path in
//! `rust-toolchain`, or a registry hook in `bunfig.toml` or `.npmrc`. That
//! is the user's own trunk, so it is trusted as their work is; a PR's code
//! never reaches an image build.

use std::path::Path;
use std::time::Duration;

use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

use super::detect::{ROSETTA_PROBLEM, RuntimeStatus, detect};
use super::images::{
    BASE_CONTAINERFILE, BRIDGE_SOURCES, FETCH_DEPS_SCRIPT, base_tag, bridge_file,
    layer_containerfile, layer_inputs, repo_tag,
};
use super::runner::{ContainerRunner, Invocation, Program};
use super::store::{BASE_KEY, claim, finish, get_image, is_building, repo_key, touch};
use crate::AppState;
use crate::features::agent_runs::service::configured_claude_program;
use crate::features::factory::pr_review::snapshot::{
    FETCH_TIMEOUT, checked_branch, ensure_repo, export, run_git, snapshot_repo,
};

/// Past this a build is stopped. Part of the sum behind
/// [`super::store::TAKEOVER_AFTER_SECS`].
const BUILD_TIMEOUT: Duration = Duration::from_secs(50 * 60);
const INSPECT_TIMEOUT: Duration = Duration::from_secs(30);

/// What the builder VM prints when `container` is set to use Rosetta, its
/// default, and Rosetta isn't installed.
const ROSETTA_MISSING: &str = "Rosetta is not installed";

/// Why a rebuild or a check didn't start.
#[derive(Debug)]
pub enum StartError {
    /// The runtime can't build here; the problems say why.
    NotReady(Vec<String>),
    /// Another build of the image is running.
    Busy,
    NoRepo,
    Failed(String),
}

impl From<sqlx::Error> for StartError {
    fn from(e: sqlx::Error) -> Self {
        Self::Failed(e.to_string())
    }
}

/// The repo fields a layer needs.
struct LayerRepo {
    id: Uuid,
    clone_url: String,
    default_branch: Option<String>,
    setup: String,
}

async fn load_repo(db: &PgPool, repo_id: Uuid) -> Result<LayerRepo, StartError> {
    let row: Option<(String, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT clone_url, default_branch, playbooks->>'containerSetup' FROM repos WHERE id = $1",
    )
    .bind(repo_id)
    .fetch_optional(db)
    .await?;
    let (clone_url, default_branch, setup) = row.ok_or(StartError::NoRepo)?;
    Ok(LayerRepo {
        id: repo_id,
        clone_url,
        default_branch,
        setup: setup.unwrap_or_default(),
    })
}

/// The runtime's state, checked at most every few seconds.
pub async fn runtime_status(state: &AppState) -> RuntimeStatus {
    let containers = &state.factory_containers;
    if let Some(status) = containers.cached_runtime().await {
        return status;
    }
    let program = configured_claude_program(state).await;
    let rosetta_installed = containers.rosetta_dir().exists();
    let status = detect(containers.runner(), program, rosetta_installed).await;
    containers.cache_runtime(&status).await;
    status
}

/// The host's Claude Code version once the runtime can build.
async fn ready_version(state: &AppState) -> Result<String, StartError> {
    let status = runtime_status(state).await;
    match status.claude_version.clone() {
        Some(version) if status.ready() => Ok(version),
        _ => Err(StartError::NotReady(status.problems)),
    }
}

/// Runs `container build` on `context`, whose `Containerfile` it builds.
/// Returns the build's output, stdout then stderr, either way.
async fn container_build(
    runner: &dyn ContainerRunner,
    tag: &str,
    context: &Path,
    build_args: &[(&str, &str)],
) -> (Result<(), String>, String) {
    let mut args = vec![
        "build".to_string(),
        "--tag".to_string(),
        tag.to_string(),
        "--file".to_string(),
        context.join("Containerfile").to_string_lossy().into_owned(),
    ];
    for (key, value) in build_args {
        args.push("--build-arg".to_string());
        args.push(format!("{key}={value}"));
    }
    args.push(context.to_string_lossy().into_owned());
    let result = runner
        .run(Invocation {
            program: Program::Container,
            args,
            cwd: Some(context.to_path_buf()),
            timeout: BUILD_TIMEOUT,
        })
        .await;
    match result {
        Ok(out) => {
            let output = format!("{}{}", out.stdout, out.stderr);
            if out.success {
                (Ok(()), output)
            } else if output.contains(ROSETTA_MISSING) {
                (Err(ROSETTA_PROBLEM.into()), output)
            } else {
                (
                    Err("`container build` failed; its output is below".into()),
                    output,
                )
            }
        }
        Err(e) => (Err(e), String::new()),
    }
}

async fn image_exists(runner: &dyn ContainerRunner, tag: &str) -> bool {
    runner
        .run(Invocation {
            program: Program::Container,
            args: vec!["image".into(), "inspect".into(), tag.into()],
            cwd: None,
            timeout: INSPECT_TIMEOUT,
        })
        .await
        .is_ok_and(|out| out.success)
}

fn write(path: &Path, text: &str) -> Result<(), String> {
    std::fs::write(path, text).map_err(|e| format!("couldn't write {}: {e}", path.display()))
}

/// The Containerfile, and the bridge's sources under `bridge/`.
fn write_base_context(dir: &Path) -> Result<(), String> {
    write(&dir.join("Containerfile"), BASE_CONTAINERFILE)?;
    for (path, text) in &BRIDGE_SOURCES {
        let target = dir.join("bridge").join(path);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("couldn't make {}: {e}", parent.display()))?;
        }
        write(&target, &bridge_file(path, text))?;
    }
    Ok(())
}

async fn build_base(
    runner: &dyn ContainerRunner,
    version: &str,
) -> (Result<String, String>, String) {
    let tag = base_tag(version);
    let context = match tempfile::Builder::new().prefix("yarvis-image-").tempdir() {
        Ok(dir) => dir,
        Err(e) => {
            return (
                Err(format!("couldn't make the build folder: {e}")),
                String::new(),
            );
        }
    };
    if let Err(e) = write_base_context(context.path()) {
        return (Err(e), String::new());
    }
    let (result, output) = container_build(
        runner,
        &tag,
        context.path(),
        &[("CLAUDE_CODE_VERSION", version)],
    )
    .await;
    (result.map(|()| tag), output)
}

/// Claims the base image and builds it in the background.
pub async fn start_base_rebuild(state: &AppState) -> Result<(), StartError> {
    let db = state
        .db
        .pool()
        .map_err(|e| StartError::Failed(e.to_string()))?
        .clone();
    let version = ready_version(state).await?;
    let build_id = claim(&db, BASE_KEY, None).await?.ok_or(StartError::Busy)?;
    let runner = state.factory_containers.runner_arc();
    tokio::spawn(async move {
        let (result, output) = build_base(runner.as_ref(), &version).await;
        record(
            &db,
            BASE_KEY,
            build_id,
            result.map(|tag| (tag, None)),
            &output,
        )
        .await;
    });
    Ok(())
}

/// Builds the repo's layer in the background, building the base image first
/// when it's missing or out of date. The layer is claimed only once the base
/// is ready, so its claim never waits out a base build.
pub async fn start_repo_rebuild(state: &AppState, repo_id: Uuid) -> Result<(), StartError> {
    let db = state
        .db
        .pool()
        .map_err(|e| StartError::Failed(e.to_string()))?
        .clone();
    let repo = load_repo(&db, repo_id).await?;
    let version = ready_version(state).await?;
    let key = repo_key(repo_id);
    if is_building(&db, &key).await? {
        return Err(StartError::Busy);
    }
    let state = state.clone();
    tokio::spawn(async move {
        let base = ensure_base(state.factory_containers.runner(), &db, &version).await;
        let Some(build_id) = claim_or_log(&db, &key, repo_id).await else {
            return;
        };
        let (result, output) = match base {
            Ok(base) => build_layer(&state, &db, &repo, &base, &key, build_id).await,
            Err(e) => (Err(e), String::new()),
        };
        record(&db, &key, build_id, result, &output).await;
    });
    Ok(())
}

/// Claims the repo's layer, or logs why not: another rebuild of it can start
/// while this one waits on the base.
async fn claim_or_log(db: &PgPool, key: &str, repo_id: Uuid) -> Option<Uuid> {
    match claim(db, key, Some(repo_id)).await {
        Ok(Some(build_id)) => Some(build_id),
        Ok(None) => {
            tracing::info!("[factory] another build of the {key} image is running");
            None
        }
        Err(e) => {
            tracing::warn!("[factory] couldn't claim the {key} image: {e}");
            None
        }
    }
}

/// Keeps the claim alive between a layer build's steps.
async fn heartbeat(db: &PgPool, key: &str, build_id: Uuid) {
    if let Err(e) = touch(db, key, build_id).await {
        tracing::warn!("[factory] couldn't refresh the {key} image's claim: {e}");
    }
}

async fn record(
    db: &PgPool,
    key: &str,
    build_id: Uuid,
    result: Result<(String, Option<String>), String>,
    output: &str,
) {
    if let Err(e) = &result {
        tracing::warn!("[factory] building the {key} image failed: {e}");
    }
    if let Err(e) = finish(db, key, build_id, result, output).await {
        tracing::warn!("[factory] couldn't record the {key} image build: {e}");
    }
}

/// Makes sure the base image at `version` exists, building it if not.
async fn ensure_base(
    runner: &dyn ContainerRunner,
    db: &PgPool,
    version: &str,
) -> Result<String, String> {
    let tag = base_tag(version);
    let row = get_image(db, BASE_KEY).await.map_err(|e| e.to_string())?;
    if row.is_some_and(|r| r.tag.as_deref() == Some(tag.as_str()))
        && image_exists(runner, &tag).await
    {
        return Ok(tag);
    }
    let build_id = claim(db, BASE_KEY, None)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("The base image is being built. Rebuild this repo once it's ready.")?;
    let (result, output) = build_base(runner, version).await;
    let failed = result.as_ref().err().cloned();
    record(
        db,
        BASE_KEY,
        build_id,
        result.map(|tag| (tag, None)),
        &output,
    )
    .await;
    match failed {
        None => Ok(tag),
        Some(e) => Err(format!("The base image didn't build: {e}")),
    }
}

/// The default branch's head in the snapshot repo, fetched now, and its
/// tree listing.
async fn fetch_default_branch(
    state: &AppState,
    repo: &LayerRepo,
) -> Result<(String, String), String> {
    let branch = repo
        .default_branch
        .as_deref()
        .ok_or("The repo has no default branch recorded.")?;
    let branch = checked_branch(branch)
        .map_err(|_| "The repo's default branch has a name git can't be given.".to_string())?;
    if repo.clone_url.is_empty() || repo.clone_url.starts_with('-') {
        return Err("The repo has no remote URL git can be given.".into());
    }
    let runner = state.workspaces.git();
    let snapshot = snapshot_repo(state, repo.id);
    let local = format!("refs/factory/layer/{branch}");
    {
        let _lock = state
            .workspaces
            .repo_locks()
            .lock(&format!("factory-snapshot:{}", repo.id))
            .await;
        ensure_repo(runner, &snapshot).await?;
        let spec = format!("+refs/heads/{branch}:{local}");
        run_git(
            runner,
            &snapshot,
            &[
                "fetch",
                "--no-tags",
                "--no-recurse-submodules",
                "--",
                &repo.clone_url,
                &spec,
            ],
            Some(FETCH_TIMEOUT),
        )
        .await
        .map_err(|e| format!("couldn't fetch {branch} from the remote: {e}"))?;
    }
    let commit = run_git(
        runner,
        &snapshot,
        &["rev-parse", "--verify", &format!("{local}^{{commit}}")],
        None,
    )
    .await
    .map_err(|e| format!("couldn't read {branch}'s head: {e}"))?
    .trim()
    .to_string();
    let listing = run_git(runner, &snapshot, &["ls-tree", "-r", "-z", &commit], None)
        .await
        .map_err(|e| format!("couldn't list {branch}'s files: {e}"))?;
    Ok((commit, listing))
}

async fn build_layer(
    state: &AppState,
    db: &PgPool,
    repo: &LayerRepo,
    base: &str,
    key: &str,
    build_id: Uuid,
) -> (Result<(String, Option<String>), String>, String) {
    let runner = state.factory_containers.runner();
    let (commit, listing) = match fetch_default_branch(state, repo).await {
        Ok(found) => found,
        Err(e) => return (Err(e), String::new()),
    };
    heartbeat(db, key, build_id).await;
    let inputs = layer_inputs(&listing);
    let tag = repo_tag(repo.id, base, &repo.setup, &inputs);
    let context = match tempfile::Builder::new().prefix("yarvis-image-").tempdir() {
        Ok(dir) => dir,
        Err(e) => {
            return (
                Err(format!("couldn't make the build folder: {e}")),
                String::new(),
            );
        }
    };
    let prepared = async {
        export(
            state.workspaces.git(),
            &snapshot_repo(state, repo.id),
            &commit,
            context.path(),
        )
        .await?;
        let layer = context.path().join("layer");
        std::fs::create_dir(&layer).map_err(|e| format!("couldn't make the layer folder: {e}"))?;
        write(&layer.join("setup.sh"), &repo.setup)?;
        write(&layer.join("fetch-deps.sh"), FETCH_DEPS_SCRIPT)?;
        write(&layer.join("cargo-dirs"), &lines(&inputs.cargo_dirs))?;
        write(&layer.join("bun-dirs"), &lines(&inputs.bun_dirs))?;
        write(
            &context.path().join("Containerfile"),
            &layer_containerfile(base, repo.id, !repo.setup.is_empty()),
        )
    }
    .await;
    if let Err(e) = prepared {
        return (Err(e), String::new());
    }
    heartbeat(db, key, build_id).await;
    let (result, output) = container_build(runner, &tag, context.path(), &[]).await;
    (result.map(|()| (tag, Some(commit))), output)
}

fn lines(items: &[String]) -> String {
    items.iter().map(|item| format!("{item}\n")).collect()
}

/// Whether an image is the one a build would make now.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Freshness {
    /// `current`, `stale` (built from older inputs), `missing` (built, but
    /// the runtime no longer has it) or `not_built`.
    pub state: &'static str,
    pub expected_tag: String,
    /// The default branch commit a layer would build from now.
    pub commit: Option<String>,
}

async fn freshness(
    runner: &dyn ContainerRunner,
    db: &PgPool,
    key: &str,
    expected_tag: String,
    commit: Option<String>,
) -> Result<Freshness, StartError> {
    let built = get_image(db, key).await?.and_then(|row| row.tag);
    let state = match built {
        None => "not_built",
        Some(tag) if tag != expected_tag => "stale",
        Some(_) if image_exists(runner, &expected_tag).await => "current",
        Some(_) => "missing",
    };
    Ok(Freshness {
        state,
        expected_tag,
        commit,
    })
}

pub async fn check_base(state: &AppState) -> Result<Freshness, StartError> {
    let db = state
        .db
        .pool()
        .map_err(|e| StartError::Failed(e.to_string()))?;
    let version = ready_version(state).await?;
    freshness(
        state.factory_containers.runner(),
        db,
        BASE_KEY,
        base_tag(&version),
        None,
    )
    .await
}

/// Fetches the default branch to see what the layer would build from now.
pub async fn check_repo(state: &AppState, repo_id: Uuid) -> Result<Freshness, StartError> {
    let db = state
        .db
        .pool()
        .map_err(|e| StartError::Failed(e.to_string()))?;
    let repo = load_repo(db, repo_id).await?;
    let version = ready_version(state).await?;
    let (commit, listing) = fetch_default_branch(state, &repo)
        .await
        .map_err(StartError::Failed)?;
    let tag = repo_tag(
        repo.id,
        &base_tag(&version),
        &repo.setup,
        &layer_inputs(&listing),
    );
    freshness(
        state.factory_containers.runner(),
        db,
        &repo_key(repo_id),
        tag,
        Some(commit),
    )
    .await
}
