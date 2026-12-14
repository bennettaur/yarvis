//! The GitHub App identity for factory work on repos set to `app`.
//!
//! On such a repo the yarvis GitHub App is the factory's identity, so builder
//! sessions hold no write credential and the engine does every write:
//!
//! - the builder commits locally and reports done; the engine publishes its
//!   change as one commit GitHub signs as the bot ([`publish`]) and opens the
//!   PR as the bot;
//! - the builder's `gh` is a wrapper that gets a read-only installation token
//!   on every call ([`credential`]), never the user's write token;
//! - the user's **Approve** in Yarvis submits their GitHub approval through
//!   their saved token, and the engine merges through the app once that
//!   approval, CI and the repo's rules allow it ([`approve`]).
//!
//! The app's client ID is a core setting and its private key a secret; no
//! session sees either, or any token but the read-only one. If a token can't
//! be minted, the step escalates to the user: nothing falls back to the
//! user's own login.

pub mod approve;
pub mod credential;
pub mod publish;

use std::sync::Arc;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_forge::github::app::{
    AppJwtSigner, InstallationAccess, InstallationToken, RsaPemSigner, app_jwt,
};
use yarvis_forge::github::{GithubClient, create_github_client};

use crate::AppState;
use crate::secret_blob::secret_from_root;

/// The secrets blob key holding the app's private key, as a PEM.
pub const PRIVATE_KEY_SECRET: &str = "factory_github_app_private_key";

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
            "the factory's GitHub App has no client ID: set it in Settings → Credentials".into()
        })
}

/// What signs the app's JWTs: the stored private key, or a test's signer.
async fn signer(state: &AppState) -> Result<Arc<dyn AppJwtSigner>, String> {
    if let Some(signer) = state.forge.app_signer() {
        return Ok(signer);
    }
    let root = state.secrets.read_root_async().await?;
    let pem = secret_from_root(&root, PRIVATE_KEY_SECRET).ok_or(
        "the factory's GitHub App private key isn't saved: add it in Settings → Credentials",
    )?;
    Ok(Arc::new(RsaPemSigner::from_pem(&pem)?))
}

/// Mints an installation token for `owner/repo`, limited to that repo and to
/// `access`. Each call asks GitHub afresh; the tokens last an hour.
pub async fn installation_token(
    state: &AppState,
    owner: &str,
    repo: &str,
    access: InstallationAccess,
) -> Result<InstallationToken, String> {
    let client_id = client_id(state)?;
    let signer = signer(state).await?;
    let jwt = app_jwt(&client_id, signer.as_ref(), Utc::now().timestamp())?;
    let app = create_github_client(state.forge.github_config(), &jwt);
    let installation = app.repo_installation_id(owner, repo).await.map_err(|e| {
        format!("couldn't find the GitHub App's installation on {owner}/{repo}: {e}")
    })?;
    app.create_installation_token(installation, repo, access)
        .await
        .map_err(|e| format!("GitHub refused an installation token for {owner}/{repo}: {e}"))
}

/// A client acting as the app on `owner/repo`, with the engine's write token.
pub async fn engine_client(
    state: &AppState,
    owner: &str,
    repo: &str,
) -> Result<GithubClient, String> {
    let token = installation_token(state, owner, repo, InstallationAccess::EngineWrite).await?;
    Ok(create_github_client(
        state.forge.github_config(),
        &token.token,
    ))
}

/// Records on the run the identity its repo has now and returns it. Called
/// when the build starts, so the brief and every write after it agree even if
/// the repo is switched mid-run.
pub async fn snapshot_identity(db: &PgPool, run_id: Uuid) -> sqlx::Result<GithubIdentity> {
    let identity: Option<String> = sqlx::query_scalar(
        "UPDATE factory_runs f SET github_identity = r.github_identity, updated_at = now()
         FROM repos r WHERE f.id = $1 AND r.id = f.repo_id
         RETURNING f.github_identity",
    )
    .bind(run_id)
    .fetch_optional(db)
    .await?;
    Ok(GithubIdentity::parse(identity.as_deref()))
}

/// Whether `workspace_id` is the build workspace of a run in flight that
/// builds with the app identity, so its agent session gets the read-only
/// `gh` and unsigned commits. False when it can't be told.
pub async fn builder_uses_app(state: &AppState, workspace_id: Uuid) -> bool {
    let Ok(db) = state.db.pool() else {
        return false;
    };
    match workspace_build_repo(db, workspace_id).await {
        Ok(found) => found.is_some(),
        Err(e) => {
            tracing::warn!("[factory] couldn't tell whether {workspace_id} builds as the app: {e}");
            false
        }
    }
}

/// The repo an app-identity build in `workspace_id` is for, as owner and name.
pub async fn workspace_build_repo(
    db: &PgPool,
    workspace_id: Uuid,
) -> sqlx::Result<Option<(String, String)>> {
    sqlx::query_as(
        "SELECT r.owner, r.repo FROM factory_runs f JOIN repos r ON r.id = f.repo_id
         WHERE f.workspace_id = $1 AND f.status = 'building' AND f.github_identity = 'app'
         LIMIT 1",
    )
    .bind(workspace_id)
    .fetch_optional(db)
    .await
}

/// A run building ticket o/r#7, for unit tests.
#[cfg(test)]
pub(crate) fn run_fixture() -> crate::features::factory::store::FactoryRun {
    use yarvis_db::Timestamp;
    crate::features::factory::store::FactoryRun {
        id: Uuid::nil(),
        repo_id: Uuid::nil(),
        repo_owner: "o".into(),
        repo_name: "r".into(),
        source_kind: "github_issue".into(),
        source_number: 7,
        source_title: "Fix the thing".into(),
        source_body: "It is broken.".into(),
        source_url: "https://github.com/o/r/issues/7".into(),
        line_id: None,
        line_config: None,
        line_name: None,
        status: "building".into(),
        stage: Some("build".into()),
        stage_changed_at: None,
        planning_workspace_id: None,
        criteria: None,
        refine_verdict: None,
        refine_notes: None,
        too_big: false,
        gate_a_passed_by: None,
        priority: 0,
        position: 1.0,
        workspace_id: None,
        pr_number: None,
        pr_url: None,
        error: None,
        created_at: Timestamp(Utc::now()),
        started_at: None,
        finished_at: None,
        updated_at: Timestamp(Utc::now()),
        github_identity: None,
        pr_branch: None,
        published_head_sha: None,
        approval_review_id: None,
        approval_sha: None,
        criteria_reviews: Vec::new(),
        steps: Vec::new(),
    }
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
