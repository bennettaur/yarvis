//! The GitHub App identity for factory work on repos set to `app`.
//!
//! On such a repo the yarvis GitHub App is the factory's identity, and the
//! engine makes every write to GitHub:
//!
//! - the builder commits locally and reports done; the engine publishes its
//!   change as one commit GitHub signs as the bot ([`publish`]) and opens the
//!   PR as the bot;
//! - the builder's `gh` holds no token: it sends allowlisted reads to the
//!   server, which runs them with a read-only installation token
//!   ([`crate::features::factory::gh_read`]);
//! - the user's **Approve** in Yarvis submits their GitHub approval through
//!   their saved token, and the engine merges through the app once that
//!   approval, CI and the repo's rules allow it ([`approve`]).
//!
//! What this protects is the merge, not the session. Only the approval
//! Yarvis submitted, pinned to the commit the engine published, lets the
//! engine merge, and the merge names that commit. The builder still runs as
//! the user, so it starts with what Yarvis can take away gone: no SSH agent,
//! an empty `gh` config, no git credential helper, and its sandbox denied
//! the credential files ([`BUILDER_DENIED_READS`]). That doesn't make it
//! unable to act as the user. Claude Code's sandbox lets a builder read the
//! login Keychain (`gh`'s stored login, git's osxkeychain helper), and a
//! socket the user's own settings allow, such as the 1Password SSH agent,
//! still reaches their keys. The user-side mitigation for the second is
//! 1Password's "approve each use" setting for SSH keys. A real boundary needs
//! the builder to run as another OS user, in a container or in a VM.
//!
//! The app's client ID is a core setting and its private key a secret; no
//! session sees either, or any app token but the read-only one. If a token
//! can't be minted, the step escalates to the user: nothing falls back to
//! the user's own login.

pub mod approve;
mod container_build;
pub mod publish;

use std::sync::Arc;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_forge::github::app::{
    AppJwtSigner, InstallationAccess, InstallationToken, RsaPemSigner, app_jwt,
};
use yarvis_forge::github::{GithubClient, create_github_client};

use crate::AppState;
use crate::factory_lines::BuilderIsolation;
use crate::pty::{FactoryBuilder, LockedWorkspace, LockedWorktree};
use crate::secret_blob::secret_from_root;

/// The secrets blob key holding the app's private key, as a PEM.
pub const PRIVATE_KEY_SECRET: &str = "factory_github_app_private_key";

/// Where the user sets the app's client ID and private key, for messages.
const WHERE_TO_SET_UP: &str = "Settings → Credentials (\"Factory GitHub App client ID\", and the \
     secret \"Factory GitHub App private key\", stored as factory_github_app_private_key)";

/// The user's GitHub and git credential stores, denied to an app builder's
/// Read tool and, through the workspace settings, to its sandbox. Only holds
/// where the user runs Claude Code with its sandbox on.
pub const BUILDER_DENIED_READS: [&str; 9] = [
    "Read(~/.config/gh)",
    "Read(~/.config/gh/**)",
    "Read(~/.git-credentials)",
    "Read(~/.config/git/credentials)",
    "Read(~/.netrc)",
    "Read(~/.ssh)",
    "Read(~/.ssh/**)",
    "Read(~/.gnupg)",
    "Read(~/.gnupg/**)",
];

/// How long before an installation token expires it stops being reused.
const TOKEN_REUSE_MARGIN_MINUTES: i64 = 5;

/// How factory sessions reach GitHub on a repo.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GithubIdentity {
    /// The user's own `gh` login, like every workspace session.
    User,
    /// The yarvis GitHub App.
    App,
}

impl GithubIdentity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::App => "app",
        }
    }

    /// Anything but `app` is `user`, the default.
    pub fn parse(raw: Option<&str>) -> Self {
        match raw {
            Some("app") => Self::App,
            _ => Self::User,
        }
    }
}

/// The app's client ID from Settings.
fn client_id(state: &AppState) -> Result<String, String> {
    state
        .settings
        .snapshot()
        .factory_github_app_client_id
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty())
        .ok_or_else(|| {
            format!("the factory's GitHub App has no client ID: set it in {WHERE_TO_SET_UP}")
        })
}

/// What signs the app's JWTs: the stored private key, or a test's signer.
async fn signer(state: &AppState) -> Result<Arc<dyn AppJwtSigner>, String> {
    if let Some(signer) = state.forge.app_signer() {
        return Ok(signer);
    }
    let root = state.secrets.read_root_async().await?;
    let pem = secret_from_root(&root, PRIVATE_KEY_SECRET).ok_or_else(|| {
        format!("the factory's GitHub App private key isn't saved: add it in {WHERE_TO_SET_UP}")
    })?;
    Ok(Arc::new(RsaPemSigner::from_pem(&pem)?))
}

/// An installation token for `owner/repo`, limited to that repo and to
/// `access`. Tokens last an hour, so one is reused under `cache_key` until a
/// few minutes before it expires.
pub async fn installation_token(
    state: &AppState,
    owner: &str,
    repo: &str,
    access: InstallationAccess,
    cache_key: &str,
) -> Result<InstallationToken, String> {
    let margin = chrono::Duration::minutes(TOKEN_REUSE_MARGIN_MINUTES);
    if let Some(token) = state.forge.cached_app_token(cache_key, margin) {
        return Ok(token);
    }
    let client_id = client_id(state)?;
    let signer = signer(state).await?;
    let jwt = app_jwt(&client_id, signer.as_ref(), Utc::now().timestamp())?;
    let app_client = create_github_client(state.forge.github_config(), &jwt);
    let installation = app_client
        .repo_installation_id(owner, repo)
        .await
        .map_err(|e| {
            format!("couldn't find the GitHub App's installation on {owner}/{repo}: {e}")
        })?;
    let token = app_client
        .create_installation_token(installation, repo, access)
        .await
        .map_err(|e| format!("GitHub refused an installation token for {owner}/{repo}: {e}"))?;
    state
        .forge
        .cache_app_token(cache_key.to_string(), token.clone());
    Ok(token)
}

/// The login of the app's bot account on `owner/repo`, `<slug>[bot]`: the
/// author the engine's own commits and PRs carry.
pub async fn app_bot_login(state: &AppState, owner: &str, repo: &str) -> Result<String, String> {
    let client_id = client_id(state)?;
    let signer = signer(state).await?;
    let jwt = app_jwt(&client_id, signer.as_ref(), Utc::now().timestamp())?;
    let app_client = create_github_client(state.forge.github_config(), &jwt);
    let slug = app_client
        .repo_installation_app_slug(owner, repo)
        .await
        .map_err(|e| {
            format!("couldn't read the GitHub App's installation on {owner}/{repo}: {e}")
        })?;
    Ok(format!("{slug}[bot]"))
}

/// A client acting as the app on `owner/repo`, with the engine's write token.
pub async fn engine_client(
    state: &AppState,
    owner: &str,
    repo: &str,
) -> Result<GithubClient, String> {
    let token = installation_token(
        state,
        owner,
        repo,
        InstallationAccess::EngineWrite,
        &format!("engine:{owner}/{repo}"),
    )
    .await?;
    Ok(create_github_client(
        state.forge.github_config(),
        &token.token,
    ))
}

/// Records on the ticket the identity its repo has, and returns it. Called when
/// the build starts, so the brief and every write after it agree even if the
/// repo is switched mid-run. Waits for a save of the repo under way, which has
/// already looked for runs building as the user.
pub async fn snapshot_identity(db: &PgPool, ticket_id: Uuid) -> sqlx::Result<GithubIdentity> {
    let identity: Option<String> = sqlx::query_scalar(
        "UPDATE factory_tickets t SET github_identity = r.github_identity, updated_at = now()
         FROM (SELECT id, github_identity FROM repos
               WHERE id = (SELECT repo_id FROM factory_tickets WHERE id = $1)
               FOR SHARE) r
         WHERE t.id = $1 AND r.id = t.repo_id
         RETURNING t.github_identity",
    )
    .bind(ticket_id)
    .fetch_optional(db)
    .await?;
    Ok(GithubIdentity::parse(identity.as_deref()))
}

/// Whether `workspace_id` is the build workspace of a run that builds with
/// the app identity, whatever the run's status, so every agent session in it
/// gets the read-only `gh` and unsigned commits. An error when it can't be
/// told, so the caller refuses to launch rather than hand a builder the
/// user's `gh`.
pub async fn builder_uses_app(state: &AppState, workspace_id: Uuid) -> Result<bool, String> {
    workspace_builder_kind(&state.db, workspace_id)
        .await
        .map(|kind| kind != BuilderKind::No)
}

/// How an agent session in `workspace_id` launches, as [`FactoryBuilder`]
/// says, without what a locked launch reads from the workspace's rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuilderKind {
    No,
    App,
    Locked,
}

/// The [`BuilderKind`] of `workspace_id`. It reads both the workspace's own
/// columns, set when the factory creates it, and any run that built there,
/// and refuses when it can't be told, or when the recorded isolation is one
/// this build can't launch, rather than start a builder less isolated than
/// its run. On the database alone, for the core, which holds no `AppState`.
pub async fn workspace_builder_kind(
    db: &yarvis_db::Db,
    workspace_id: Uuid,
) -> Result<BuilderKind, String> {
    let refused =
        |e: String| format!("couldn't tell how this workspace's factory builder launches: {e}");
    let db = db.pool().map_err(|e| refused(e.to_string()))?;
    let (app, modes): (bool, Vec<String>) = sqlx::query_as(
        "SELECT
             EXISTS (SELECT 1 FROM workspaces WHERE id = $1 AND factory_app_builder)
               OR EXISTS (SELECT 1 FROM factory_tickets
                          WHERE workspace_id = $1 AND github_identity = 'app'),
             ARRAY(SELECT factory_builder_isolation FROM workspaces
                   WHERE id = $1 AND factory_builder_isolation IS NOT NULL
                   UNION
                   SELECT builder_isolation FROM factory_tickets
                   WHERE workspace_id = $1 AND builder_isolation IS NOT NULL)",
    )
    .bind(workspace_id)
    .fetch_one(db)
    .await
    .map_err(|e| refused(e.to_string()))?;
    let mut kind = if app {
        BuilderKind::App
    } else {
        BuilderKind::No
    };
    for mode in &modes {
        match BuilderIsolation::parse(mode) {
            Some(BuilderIsolation::Host) => {}
            // Locked replaces App: `isolation::resolve` refuses a locked
            // build on a repo that doesn't build as the app.
            Some(BuilderIsolation::Locked) => kind = BuilderKind::Locked,
            // A container build's session runs in its container, which the
            // core starts itself; it never gets one on this Mac.
            Some(BuilderIsolation::Container) => {
                return Err(
                    "this workspace's builder isolation is \"container\": its session runs in \
                     its container, never on this Mac"
                        .into(),
                );
            }
            None => {
                return Err(format!(
                    "this workspace's builder isolation \"{mode}\" isn't one this build knows"
                ));
            }
        }
    }
    Ok(kind)
}

/// How an agent session in `workspace_id` launches: as the user's own, as an
/// app builder, or as a locked one, with what the locked launch reads from
/// the workspace's rows. Refused as [`workspace_builder_kind`] refuses.
pub async fn workspace_factory_builder(
    db: &yarvis_db::Db,
    workspace_id: Uuid,
) -> Result<FactoryBuilder, String> {
    Ok(match workspace_builder_kind(db, workspace_id).await? {
        BuilderKind::No => FactoryBuilder::No,
        BuilderKind::App => FactoryBuilder::App,
        BuilderKind::Locked => {
            let pool = db.pool().map_err(|e| {
                format!("couldn't tell how this workspace's factory builder launches: {e}")
            })?;
            FactoryBuilder::Locked(locked_workspace(pool, workspace_id).await?)
        }
    })
}

/// What a locked launch needs from the workspace's rows: its repos' clones,
/// skipping removed repos as the sandbox grants do, and what
/// Yarvis would write into its settings file.
async fn locked_workspace(
    db: &sqlx::PgPool,
    workspace_id: Uuid,
) -> Result<LockedWorkspace, String> {
    let detail = crate::features::workspaces::service::get_workspace(db, workspace_id)
        .await
        .map_err(|e| format!("couldn't read the locked builder's workspace: {e}"))?
        .ok_or("the locked builder's workspace doesn't exist")?;
    let view = crate::features::workspaces::service::session_side::settings_view(&detail);
    let settings =
        crate::features::workspaces::claude_settings::yarvis_workspace_settings(&view)
            .map_err(|e| format!("couldn't build the locked builder's workspace settings: {e}"))?;
    let repos: Vec<_> = view
        .repos
        .into_iter()
        .filter(|repo| repo.status != "removed")
        .collect();
    let worktrees: Vec<LockedWorktree> = repos
        .iter()
        .flat_map(|repo| {
            std::iter::once(&repo.worktree_path)
                .chain(
                    repo.extra_worktrees
                        .iter()
                        .map(|extra| &extra.worktree_path),
                )
                .map(|path| LockedWorktree {
                    clone: repo.primary_clone_path.clone(),
                    path: path.clone(),
                })
        })
        .collect();
    let mut clone_paths: Vec<std::path::PathBuf> = repos
        .into_iter()
        .map(|repo| repo.primary_clone_path)
        .collect();
    clone_paths.sort();
    clone_paths.dedup();
    Ok(LockedWorkspace {
        clone_paths,
        worktrees,
        settings,
    })
}

/// Claims a ticket while it is in `status`, for at most `seconds`, so only
/// one server publishes its build or moves its PR on at a time. The claim's
/// expiry, or `None` when another holds it or the run is paused. Released by
/// [`release_ticket`]; a claim that isn't lapses.
pub async fn claim_ticket(
    db: &PgPool,
    ticket_id: Uuid,
    status: &str,
    seconds: i32,
) -> sqlx::Result<Option<DateTime<Utc>>> {
    // Locking the run makes a claim that waited on a cancel or a pause see it.
    sqlx::query_scalar(
        "WITH run AS MATERIALIZED (
             SELECT id FROM factory_runs
             WHERE id = (SELECT run_id FROM factory_tickets WHERE id = $1)
               AND status IN ('building', 'pr_open')
               AND paused_at IS NULL
             FOR UPDATE)
         UPDATE factory_tickets t SET app_claimed_until = now() + make_interval(secs => $3)
         FROM run
         WHERE t.id = $1 AND t.run_id = run.id AND t.status = $2
           AND (t.app_claimed_until IS NULL OR t.app_claimed_until < now())
         RETURNING t.app_claimed_until",
    )
    .bind(ticket_id)
    .bind(status)
    .bind(f64::from(seconds))
    .fetch_optional(db)
    .await
}

/// Gives up a claim from [`claim_ticket`]. `until` is the claim's own expiry,
/// so a holder that outlived its claim can't release the next holder's.
pub(super) async fn release_ticket(db: &PgPool, ticket_id: Uuid, until: DateTime<Utc>) {
    let released = sqlx::query(
        "UPDATE factory_tickets SET app_claimed_until = NULL
         WHERE id = $1 AND app_claimed_until = $2",
    )
    .bind(ticket_id)
    .bind(until)
    .execute(db)
    .await;
    if let Err(e) = released {
        tracing::warn!("[factory] couldn't release the claim on ticket {ticket_id}: {e}");
    }
}

/// The app-identity ticket built or reviewed in `workspace_id`: its id and its
/// repo's owner and name.
pub async fn workspace_build_ticket(
    db: &PgPool,
    workspace_id: Uuid,
) -> sqlx::Result<Option<(Uuid, String, String)>> {
    sqlx::query_as(
        "SELECT t.id, r.owner, r.repo FROM factory_tickets t JOIN repos r ON r.id = t.repo_id
         WHERE t.workspace_id = $1 AND t.github_identity = 'app'
           AND t.status IN ('build', 'pr_review')
         LIMIT 1",
    )
    .bind(workspace_id)
    .fetch_optional(db)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anything_but_app_is_the_users_identity() {
        assert_eq!(GithubIdentity::parse(Some("app")), GithubIdentity::App);
        assert_eq!(GithubIdentity::parse(Some("user")), GithubIdentity::User);
        assert_eq!(GithubIdentity::parse(None), GithubIdentity::User);
        assert_eq!(GithubIdentity::parse(Some("App")), GithubIdentity::User);
    }
}
