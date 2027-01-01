//! The repo registry.

use std::path::Path;

use serde_json::Value;
use sqlx::types::Json;
use sqlx::{PgExecutor, PgPool};
use uuid::Uuid;
use yarvis_git::{ensure_primary_clone, fetch_remote, list_remote_branches};

use super::remote::{
    RepoRemote, assert_safe_clone_url, is_github_clone_url, parse_git_url, parse_repo_remote,
    primary_clone_path,
};
use super::{Repo, WorkspaceError, WorkspaceResult, is_unique_violation};
use crate::AppState;
use crate::factory_lines::BuilderIsolation;
use crate::features::factory::app_identity::GithubIdentity;
use crate::features::workspaces::decision_checks::{DecisionCheck, refuse_unknown_built_ins};
use crate::features::workspaces::tracker::RepoTracker;

#[derive(Debug, Clone, Default)]
pub struct CreateRepoInput {
    pub clone_url: String,
    pub name: Option<String>,
    pub setup_script: Option<String>,
    pub run_script: Option<String>,
    pub pull_issues: Option<bool>,
    pub tracker: Option<RepoTracker>,
    /// Already normalized (`playbooks::normalize_playbooks`).
    pub playbooks: Option<Value>,
    /// Verification report sections its PRs run when none are picked; `None`
    /// for the app's defaults.
    pub verification_checks: Option<Vec<String>>,
    /// Already normalized (`decision_checks::normalize_decision_checks`).
    pub decision_checks: Vec<DecisionCheck>,
    pub env: EnvSettings,
}

/// A repo's env template and how it is filled, already checked
/// (`env_template.rs`). In an edit, `None` leaves a field alone.
#[derive(Debug, Clone, Default)]
pub struct EnvSettings {
    pub template: Option<Option<String>>,
    pub path: Option<Option<String>>,
    pub ttl_minutes: Option<Option<i32>>,
}

/// A repo edit. `None` leaves a field alone; `Some(None)` clears a nullable one.
#[derive(Debug, Clone, Default)]
pub struct UpdateRepoInput {
    pub name: Option<String>,
    pub clone_url: Option<String>,
    pub setup_script: Option<Option<String>>,
    pub run_script: Option<Option<String>>,
    pub pull_issues: Option<bool>,
    pub tracker: Option<Option<RepoTracker>>,
    /// Already normalized; replaces every prompt.
    pub playbooks: Option<Value>,
    pub verification_checks: Option<Option<Vec<String>>>,
    /// Already normalized; replaces the list.
    pub decision_checks: Option<Vec<DecisionCheck>>,
    pub github_identity: Option<GithubIdentity>,
    pub min_builder_isolation: Option<Option<BuilderIsolation>>,
    pub container_builds: Option<bool>,
    /// Already normalized (`normalize_protected_paths`); replaces the list.
    pub protected_paths: Option<Vec<String>>,
    pub env: EnvSettings,
    /// Whether factory approvals on the repo need a security key's signature.
    pub require_signed_approval: Option<bool>,
}

/// What [`update_repo`] saved.
#[derive(Debug)]
pub struct UpdatedRepo {
    pub repo: Repo,
    /// The `owner/repo` whose signed-approval requirement the save changed.
    pub signing_changed_repo: Option<String>,
}

/// The paths as the review compares them: from the repo's root, with no
/// leading `./` or `/` and no trailing `/`. Blank lines are dropped.
pub fn normalize_protected_paths(paths: &[String]) -> Result<Vec<String>, String> {
    let mut kept: Vec<String> = Vec::new();
    for typed in paths {
        let typed = typed.trim();
        if typed.is_empty() {
            continue;
        }
        let path = typed.strip_prefix("./").unwrap_or(typed).trim_matches('/');
        if path.chars().any(char::is_control) {
            return Err("protectedPaths: a path can't hold control characters".into());
        }
        // These would match nothing, and the user would think they did.
        if path.contains('*') || path.split('/').any(|part| matches!(part, "" | "." | "..")) {
            return Err(format!(
                "protectedPaths: \"{typed}\" isn't a file or folder in the repo; write its path from the repo's root, with no wildcards"
            ));
        }
        if !kept.iter().any(|k| k == path) {
            kept.push(path.to_string());
        }
    }
    Ok(kept)
}

fn json_or_null<T: serde::Serialize>(value: Option<&T>) -> Option<Value> {
    value.map(|v| serde_json::to_value(v).unwrap_or(Value::Null))
}

pub async fn create_repo(
    db: &PgPool,
    root: &Path,
    input: CreateRepoInput,
) -> WorkspaceResult<Repo> {
    refuse_unknown_built_ins(&input.decision_checks, &[]).map_err(WorkspaceError::Invalid)?;
    assert_safe_clone_url(&input.clone_url).map_err(WorkspaceError::Invalid)?;
    let parsed = parse_git_url(&input.clone_url).ok_or_else(|| {
        WorkspaceError::invalid(format!(
            "could not parse owner/repo from clone URL: {}",
            input.clone_url
        ))
    })?;
    let name = input
        .name
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .unwrap_or(&parsed.repo)
        .to_string();
    let clone_path = primary_clone_path(root, &parsed.owner, &parsed.repo);
    let mut tx = registry_for_writing(db).await?;
    let row: Repo = sqlx::query_as(
        "INSERT INTO repos
           (name, owner, repo, clone_url, primary_clone_path, setup_script, run_script,
            pull_issues, tracker, playbooks, verification_checks,
            env_template, env_path, env_ttl_minutes, decision_checks)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)
         RETURNING *",
    )
    .bind(name)
    .bind(&parsed.owner)
    .bind(&parsed.repo)
    .bind(input.clone_url.trim())
    .bind(clone_path.to_string_lossy().as_ref())
    .bind(input.setup_script)
    .bind(input.run_script)
    .bind(input.pull_issues.unwrap_or(false))
    .bind(json_or_null(input.tracker.as_ref()))
    .bind(
        input
            .playbooks
            .unwrap_or_else(|| Value::Object(Default::default())),
    )
    .bind(json_or_null(input.verification_checks.as_ref()))
    .bind(input.env.template.flatten())
    .bind(input.env.path.flatten())
    .bind(input.env.ttl_minutes.flatten())
    .bind(Json(input.decision_checks))
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| {
        if is_unique_violation(&e) {
            WorkspaceError::invalid(format!(
                "{}/{} is already registered",
                parsed.owner, parsed.repo
            ))
        } else {
            e.into()
        }
    })?;
    // The unique index takes the same repo in other letter case. That entry
    // would build as the user, and those PRs merge without a signature.
    if repo_requires_signed_approval(&mut *tx, row.id).await? {
        return Err(WorkspaceError::invalid(format!(
            "{}/{} is already registered in other letter case, and requires signed approvals",
            row.owner, row.repo
        )));
    }
    tx.commit().await?;
    Ok(row)
}

pub async fn list_repos(db: impl PgExecutor<'_>) -> sqlx::Result<Vec<Repo>> {
    sqlx::query_as("SELECT * FROM repos ORDER BY name")
        .fetch_all(db)
        .await
}

/// The registered repo a clone URL names, if any. On github.com an SSH and an
/// HTTPS URL for one repo are the same repo, so owner/repo decides,
/// case-insensitively. An Azure DevOps repo is known by its organization,
/// project and name, since what it is stored under depends on the URL.
/// Elsewhere only the exact (trimmed) URL counts.
pub async fn find_registered_repo(
    db: impl PgExecutor<'_>,
    clone_url: &str,
) -> sqlx::Result<Option<Repo>> {
    let url = clone_url.trim();
    let rows = list_repos(db).await?;
    if let Some(RepoRemote::Azure { org, project, repo }) = parse_repo_remote(url) {
        let wanted = [org, project, repo];
        return Ok(rows.into_iter().find(|r| {
            matches!(parse_repo_remote(&r.clone_url), Some(RepoRemote::Azure { org, project, repo })
                if [&org, &project, &repo]
                    .iter()
                    .zip(&wanted)
                    .all(|(have, want)| have.eq_ignore_ascii_case(want)))
        }));
    }
    if !is_github_clone_url(url) {
        return Ok(rows.into_iter().find(|r| r.clone_url == url));
    }
    let Some(parsed) = parse_git_url(url) else {
        return Ok(None);
    };
    Ok(rows.into_iter().find(|r| {
        is_github_clone_url(&r.clone_url)
            && r.owner.eq_ignore_ascii_case(&parsed.owner)
            && r.repo.eq_ignore_ascii_case(&parsed.repo)
    }))
}

pub async fn get_repo(db: impl PgExecutor<'_>, id: Uuid) -> sqlx::Result<Option<Repo>> {
    sqlx::query_as("SELECT * FROM repos WHERE id = $1")
        .bind(id)
        .fetch_optional(db)
        .await
}

/// A transaction that holds off every other write to the registry, so what is
/// checked in it still stands when it is written. Reads go on.
async fn registry_for_writing(
    db: &PgPool,
) -> sqlx::Result<sqlx::Transaction<'static, sqlx::Postgres>> {
    let mut tx = db.begin().await?;
    sqlx::query("LOCK TABLE repos IN SHARE ROW EXCLUSIVE MODE")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

/// Saves an edit, its signed-approval requirement included, in one
/// transaction. `may_change_signing` says the device has a fresh `admin`
/// sign-in; without it, a save that changes the requirement is refused with
/// [`WorkspaceError::NeedsFreshSignIn`]. `None` when there is no such repo.
pub async fn update_repo(
    db: &PgPool,
    id: Uuid,
    patch: UpdateRepoInput,
    may_change_signing: bool,
) -> WorkspaceResult<Option<UpdatedRepo>> {
    let mut tx = registry_for_writing(db).await?;
    let Some(saved) = get_repo(&mut *tx, id).await? else {
        return Ok(None);
    };
    let signing_change = match patch.require_signed_approval {
        Some(required) if signing_differs(&mut *tx, &saved, required).await? => Some(required),
        _ => None,
    };
    if signing_change.is_some() && !may_change_signing {
        return Err(WorkspaceError::NeedsFreshSignIn);
    }
    // A fresh save that turns the requirement off may also move the repo.
    if signing_change != Some(false) && repo_requires_signed_approval(&mut *tx, id).await? {
        if let Some(url) = &patch.clone_url
            && !find_registered_repo(&mut *tx, url)
                .await?
                .is_some_and(|same| same.id == id)
        {
            return Err(WorkspaceError::invalid(format!(
                "this clone URL is for another repo; {REQUIRES_SIGNED_APPROVAL}"
            )));
        }
        if patch.github_identity == Some(GithubIdentity::User) {
            return Err(WorkspaceError::invalid(REQUIRES_SIGNED_APPROVAL));
        }
    }
    let builds_as_app = match patch.github_identity {
        Some(identity) => identity == GithubIdentity::App,
        None => saved.github_identity == GithubIdentity::App.as_str(),
    };
    if patch.require_signed_approval == Some(true) && !builds_as_app {
        return Err(WorkspaceError::invalid(
            "signed approvals cover factory PRs opened by the yarvis GitHub App, so set this repo to build as the app first",
        ));
    }
    if patch.github_identity == Some(GithubIdentity::App) {
        let url = patch.clone_url.as_ref().unwrap_or(&saved.clone_url);
        if matches!(parse_repo_remote(url), Some(RepoRemote::Azure { .. })) {
            return Err(WorkspaceError::invalid(
                "only a repo on GitHub can build as the GitHub App",
            ));
        }
    }
    let mut query = sqlx::QueryBuilder::new("UPDATE repos SET updated_at = now()");
    if let Some(name) = patch.name {
        query.push(", name = ").push_bind(name);
    }
    if let Some(script) = patch.setup_script {
        query.push(", setup_script = ").push_bind(script);
    }
    if let Some(script) = patch.run_script {
        query.push(", run_script = ").push_bind(script);
    }
    if let Some(pull) = patch.pull_issues {
        query.push(", pull_issues = ").push_bind(pull);
    }
    if let Some(tracker) = patch.tracker {
        query
            .push(", tracker = ")
            .push_bind(json_or_null(tracker.as_ref()));
    }
    if let Some(identity) = patch.github_identity {
        query
            .push(", github_identity = ")
            .push_bind(identity.as_str());
    }
    if let Some(floor) = patch.min_builder_isolation {
        if let Some(mode) = floor
            && !mode.is_available()
        {
            return Err(WorkspaceError::invalid(mode.unavailable_message()));
        }
        query
            .push(", min_builder_isolation = ")
            .push_bind(floor.map(BuilderIsolation::as_str));
    }
    if let Some(container_builds) = patch.container_builds {
        query
            .push(", container_builds = ")
            .push_bind(container_builds);
    }
    if let Some(paths) = patch.protected_paths {
        query.push(", protected_paths = ").push_bind(paths);
    }
    if let Some(template) = patch.env.template {
        query.push(", env_template = ").push_bind(template);
    }
    if let Some(path) = patch.env.path {
        query.push(", env_path = ").push_bind(path);
    }
    if let Some(minutes) = patch.env.ttl_minutes {
        query.push(", env_ttl_minutes = ").push_bind(minutes);
    }
    if let Some(playbooks) = patch.playbooks {
        query.push(", playbooks = ").push_bind(playbooks);
    }
    if let Some(checks) = patch.verification_checks {
        query
            .push(", verification_checks = ")
            .push_bind(json_or_null(checks.as_ref()));
    }
    if let Some(checks) = patch.decision_checks {
        refuse_unknown_built_ins(&checks, &saved.decision_checks)
            .map_err(WorkspaceError::Invalid)?;
        query.push(", decision_checks = ").push_bind(Json(checks));
    }
    if let Some(url) = patch.clone_url {
        assert_safe_clone_url(&url).map_err(WorkspaceError::Invalid)?;
        let parsed = parse_git_url(&url).ok_or_else(|| {
            WorkspaceError::invalid(format!("could not parse owner/repo from clone URL: {url}"))
        })?;
        query
            .push(", clone_url = ")
            .push_bind(url.trim().to_string());
        query.push(", owner = ").push_bind(parsed.owner);
        query.push(", repo = ").push_bind(parsed.repo);
    }
    // Turned off before the edit, so it covers the repo a new clone URL leaves.
    if signing_change == Some(false) {
        set_signing(&mut *tx, &saved, false).await?;
    }
    query
        .push(" WHERE id = ")
        .push_bind(id)
        .push(" RETURNING *");
    let mut repo: Repo = query.build_query_as().fetch_one(&mut *tx).await?;
    let moved = !(repo.owner.eq_ignore_ascii_case(&saved.owner)
        && repo.repo.eq_ignore_ascii_case(&saved.repo));
    if moved && repo_requires_signed_approval(&mut *tx, id).await? {
        refuse_unsigned_merges(&mut *tx, &repo).await?;
    }
    // Turned on after the edit, so it covers the repo a new clone URL names.
    if signing_change == Some(true) {
        set_signing(&mut *tx, &repo, true).await?;
        repo.require_signed_approval = true;
    }
    tx.commit().await?;
    let signing_changed_repo = signing_change.map(|required| {
        let named = if required { &repo } else { &saved };
        format!("{}/{}", named.owner, named.repo)
    });
    Ok(Some(UpdatedRepo {
        repo,
        signing_changed_repo,
    }))
}

/// Refuses an entry moved onto a repo that requires signed approvals when a
/// build through it could merge there without one: a PR opened as the user
/// needs no signature, and a run keeps the identity and the approval it has.
async fn refuse_unsigned_merges(db: impl PgExecutor<'_>, repo: &Repo) -> WorkspaceResult<()> {
    let refused = |why: &str| {
        Err(WorkspaceError::invalid(format!(
            "another entry requires signed approvals for {}/{}, {why}",
            repo.owner, repo.repo
        )))
    };
    if repo.github_identity != GithubIdentity::App.as_str() {
        return refused("so set this one to build as the yarvis GitHub App first");
    }
    let merges_unsigned: bool = sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM factory_tickets
             WHERE repo_id = $1 AND status IN ('build', 'pr_review', 'pr_open')
               AND (github_identity IS DISTINCT FROM 'app' OR approval_review_id IS NOT NULL))",
    )
    .bind(repo.id)
    .fetch_one(db)
    .await?;
    if merges_unsigned {
        return refused(
            "and a factory run here could still merge without one: let it finish or cancel it first",
        );
    }
    Ok(())
}

/// Said when an edit would drop a repo's signed-approval requirement.
const REQUIRES_SIGNED_APPROVAL: &str =
    "this repo requires signed approvals, so turn that off first";

/// Whether the repo requires signed approvals, by this row or another naming
/// the same repo in different letter case. Registering it again would start
/// with the setting off, so while it is on the repo can't be deleted, pointed
/// at another one, or taken off the app identity whose approvals it covers.
pub async fn repo_requires_signed_approval(
    db: impl PgExecutor<'_>,
    id: Uuid,
) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM repos r JOIN repos named
               ON lower(r.owner) = lower(named.owner) AND lower(r.repo) = lower(named.repo)
             WHERE named.id = $1 AND r.require_signed_approval)",
    )
    .bind(id)
    .fetch_one(db)
    .await
}

/// Whether any row naming the repo has another requirement than `required`.
async fn signing_differs(
    db: impl PgExecutor<'_>,
    repo: &Repo,
    required: bool,
) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM repos WHERE lower(owner) = lower($1) AND lower(repo) = lower($2)
               AND require_signed_approval <> $3)",
    )
    .bind(&repo.owner)
    .bind(&repo.repo)
    .bind(required)
    .fetch_one(db)
    .await
}

/// Sets the signed-approval requirement on every row naming the repo.
async fn set_signing(db: impl PgExecutor<'_>, repo: &Repo, required: bool) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE repos SET require_signed_approval = $3, updated_at = now()
         WHERE lower(owner) = lower($1) AND lower(repo) = lower($2)",
    )
    .bind(&repo.owner)
    .bind(&repo.repo)
    .bind(required)
    .execute(db)
    .await?;
    Ok(())
}

/// Deletes a repo, unless it requires signed approvals. A repo still used by a
/// workspace is refused by its foreign key. The caller reports both as
/// conflicts.
pub async fn delete_repo(db: &PgPool, id: Uuid) -> WorkspaceResult<bool> {
    let mut tx = registry_for_writing(db).await?;
    if repo_requires_signed_approval(&mut *tx, id).await? {
        return Err(WorkspaceError::invalid(REQUIRES_SIGNED_APPROVAL));
    }
    let deleted = sqlx::query("DELETE FROM repos WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(deleted.rows_affected() > 0)
}

/// The repo's remote branch names, so a workspace can be created on an
/// existing branch. Ensures the primary clone exists and fetches first, under
/// the repo lock so it never races a worktree add or remove.
pub async fn list_repo_branches(state: &AppState, repo_id: Uuid) -> WorkspaceResult<Vec<String>> {
    let db = state.db.pool()?;
    let repo = get_repo(db, repo_id)
        .await?
        .ok_or_else(|| WorkspaceError::not_found("repo not found"))?;
    let ws = &state.workspaces;
    let _lock = ws.repo_locks().lock(&repo.id.to_string()).await;
    let clone = Path::new(&repo.primary_clone_path);
    ensure_primary_clone(ws.git(), &repo.clone_url, clone).await?;
    fetch_remote(ws.git(), clone).await?;
    Ok(list_remote_branches(ws.git(), clone).await?)
}
