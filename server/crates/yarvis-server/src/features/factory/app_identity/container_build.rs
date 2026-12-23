//! Publishing a run built in a container. The quarantine repo is filled as
//! for a host build, but nothing comes from the shared clone: the base and
//! the published head come from the snapshot repo, which the server fetches
//! from the remote and no session can write, and the builder's work comes
//! from a bundle read out of its container and checked before it is fetched
//! ([`bundle::fetch_build`]). After a publish the builder's branch is moved
//! onto GitHub's commit inside the container.

use sqlx::PgPool;
use uuid::Uuid;
use yarvis_git::git_pinned_bytes;

use super::publish::{PublishError, Target, failed, fresh_quarantine, rev_parse};
use crate::AppState;
use crate::features::factory::containers::builder::{self, Incoming, ReadError};
use crate::features::factory::containers::bundle;
use crate::features::factory::pr_review::snapshot::{
    FETCH_TIMEOUT, checked_branch, ensure_repo, published_ref, run_git, snapshot_lock,
    snapshot_repo,
};
use crate::features::factory::store::{FactoryRun, record_ticket_event};

/// What a container run's publish reads besides the target.
pub struct ContainerSource {
    pub repo_id: Uuid,
    /// The remote the snapshot repo fetches from.
    pub remote_url: String,
}

/// Where the snapshot repo keeps the base branch, as the PR reviewer does.
fn base_ref(base_branch: &str) -> String {
    format!("refs/factory/base/{base_branch}")
}

/// Fetches `refspecs` from the remote into the snapshot repo, under the
/// lock the layer builds and the reviewer take.
async fn fetch_snapshot(
    state: &AppState,
    source: &ContainerSource,
    refspecs: &[String],
) -> Result<(), PublishError> {
    if source.remote_url.is_empty() || source.remote_url.starts_with('-') {
        return Err(failed("the repo has no remote URL git can be given"));
    }
    let runner = state.workspaces.git();
    let snapshot = snapshot_repo(state, source.repo_id);
    let _lock = state
        .workspaces
        .repo_locks()
        .lock(&snapshot_lock(source.repo_id))
        .await;
    ensure_repo(runner, &snapshot).await.map_err(failed)?;
    let mut args = vec![
        "fetch",
        "--no-tags",
        "--no-recurse-submodules",
        "--",
        source.remote_url.as_str(),
    ];
    args.extend(refspecs.iter().map(String::as_str));
    run_git(runner, &snapshot, &args, Some(FETCH_TIMEOUT))
        .await
        .map(|_| ())
        .map_err(|e| failed(format!("couldn't fetch from the remote: {e}")))
}

/// Fills the quarantine repo for a container run and returns the builder's
/// head: `refs/factory/base` and, once the run has published,
/// `refs/factory/published` from the snapshot repo, then
/// `refs/factory/build` from the builder's bundle.
pub(super) async fn fill_quarantine(
    state: &AppState,
    target: &Target,
    source: &ContainerSource,
    run: &FactoryRun,
) -> Result<String, PublishError> {
    let base_branch = checked_branch(&target.base_branch).map_err(failed)?;
    let branch = checked_branch(&target.branch).map_err(failed)?;
    let published = run.ticket.published_head_sha.is_some();
    let mut snapshot_refspecs = vec![format!(
        "+refs/heads/{base_branch}:{}",
        base_ref(base_branch)
    )];
    if published {
        snapshot_refspecs.push(format!(
            "+refs/heads/{branch}:{}",
            published_ref(run.build_key())
        ));
    }
    fetch_snapshot(state, source, &snapshot_refspecs).await?;

    let dir = &target.quarantine;
    fresh_quarantine(dir).await?;
    let snapshot_git = snapshot_repo(state, source.repo_id).join(".git");
    let snapshot_git = snapshot_git
        .to_str()
        .filter(|path| path.starts_with('/'))
        .ok_or_else(|| failed("the snapshot repo's path can't be given to git"))?;
    let mut quarantine_refspecs = vec![format!("+{}:refs/factory/base", base_ref(base_branch))];
    if published {
        quarantine_refspecs.push(format!(
            "+{}:refs/factory/published",
            published_ref(run.build_key())
        ));
    }
    let mut args = vec![
        "-c",
        "protocol.file.allow=always",
        "fetch",
        "--no-tags",
        "--no-recurse-submodules",
        "--no-write-fetch-head",
        "--",
        snapshot_git,
    ];
    args.extend(quarantine_refspecs.iter().map(String::as_str));
    git_pinned_bytes(dir, &args, None, Some(FETCH_TIMEOUT))
        .await
        .map_err(|e| failed(format!("couldn't fill the quarantine repo: {e}")))?;

    // Everything past the commit the seed left, which the container always
    // has: the published commits a follow brought in come along, so a
    // follow that failed doesn't stop the next publish. The prerequisites
    // are checked against the quarantine repo, not taken on the builder's
    // word.
    let since = "refs/yarvis/base";
    let incoming = dir.join("incoming.bundle");
    match builder::read_build(
        state.factory_containers.runner(),
        run.build_key(),
        &target.repo,
        branch,
        since,
        &incoming,
    )
    .await
    {
        Ok(()) => {}
        Err(ReadError::NothingNew) => return Err(PublishError::NothingNew),
        Err(ReadError::Failed(e)) => return Err(failed(e)),
    }
    let mut known = vec!["refs/factory/base"];
    if published {
        known.push("refs/factory/published");
    }
    let fetched = bundle::fetch_build(dir, &incoming, branch, &known).await;
    let _ = std::fs::remove_file(&incoming);
    fetched.map_err(|e| PublishError::Refused(format!("the builder's work was refused: {e}")))?;
    rev_parse(dir, "refs/factory/build^{commit}").await
}

/// Moves the builder's branch in its container from `built` onto
/// `published`, GitHub's commit, as the clone's branch is moved for a host
/// build. Logged and recorded when it can't: the next hand-off then fails
/// its ancestry check and asks the user.
pub(super) async fn follow_published(
    state: &AppState,
    db: &PgPool,
    target: &Target,
    source: &ContainerSource,
    run: &FactoryRun,
    built: &str,
    published: &str,
) {
    if let Err(e) = move_branch(state, target, source, run, built, published).await {
        tracing::warn!(
            "[factory] couldn't move the builder's branch in its container to the published commit: {e}"
        );
        let _ = record_ticket_event(db, run, "local_sync_failed", Some(&e)).await;
    }
}

async fn move_branch(
    state: &AppState,
    target: &Target,
    source: &ContainerSource,
    run: &FactoryRun,
    built: &str,
    published: &str,
) -> Result<(), String> {
    let base_branch = checked_branch(&target.base_branch)?;
    let branch = checked_branch(&target.branch)?;
    let local = published_ref(run.build_key());
    fetch_snapshot(state, source, &[format!("+refs/heads/{branch}:{local}")])
        .await
        .map_err(|e| e.message())?;
    let runner = state.workspaces.git();
    let snapshot = snapshot_repo(state, source.repo_id);
    let fetched = run_git(runner, &snapshot, &["rev-parse", "--verify", &local], None).await?;
    if fetched.trim() != published {
        return Err("the fetched branch isn't the published commit".into());
    }
    // Every published commit since the builder's branch left the base, all
    // of which sit on the commit the seed gave it. A container that missed
    // an earlier follow then still gets each one.
    let fork = run_git(
        runner,
        &snapshot,
        &["merge-base", &local, &base_ref(base_branch)],
        None,
    )
    .await?;
    let folder = tempfile::tempdir().map_err(|e| e.to_string())?;
    let bundle = folder.path().join("published.bundle");
    let bundle_path = bundle.to_str().ok_or("the temp folder's path isn't text")?;
    let exclude = format!("^{}", fork.trim());
    run_git(
        runner,
        &snapshot,
        &["bundle", "create", "-q", bundle_path, &local, &exclude],
        None,
    )
    .await?;
    builder::follow_published(
        state.factory_containers.runner(),
        run.build_key(),
        &target.repo,
        Incoming {
            bundle: &bundle,
            bundle_ref: &local,
        },
        branch,
        built,
        published,
    )
    .await
}
