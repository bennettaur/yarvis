//! The fixed list of narrow calls the feature code may make into PTY
//! sessions and the secret store.
//!
//! Each method's narrowing is in its signature: a spawn
//! has no resume field, a resume needs a `ResumeGrant` only the startup sweep
//! can build, and the token savers write one key each.

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::Value;

use crate::AppState;
use crate::features::factory::app_identity::workspace_factory_builder;
use crate::features::factory::containers::runner::{ContainerRunner, container_program};
use crate::features::factory::containers::{builder, session as container_session};
use crate::features::workspaces::agent_sessions::ResumeGrant;
use crate::features::workspaces::service::AGENT_KICKOFF_INSTRUCTION;
use crate::harness::HarnessKind;
use crate::pty::{FactoryBuilder, PtyManager, review_session_id, review_shell_id};
use crate::secret_blob::SecretBlob;

/// How long `spawn_review_session`, `kill_review_session` and
/// `kill_review_shell` wait, since removals wait on them.
pub const REVIEW_SESSION_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error("{0}")]
    Refused(String),
    #[error("the core took too long to answer")]
    Timeout,
}

/// Every method runs PTY and secrets work on the blocking pool, since it can
/// wait on the secrets lock or a store prompt.
#[derive(Clone)]
pub struct Core {
    pty: PtyManager,
    secrets: SecretBlob,
    /// Read for whether a workspace builds as the factory's GitHub App, which
    /// the core decides itself rather than taking from a caller.
    db: yarvis_db::Db,
    /// Runs the kill that ends a container session inside its container.
    containers: std::sync::Arc<dyn ContainerRunner>,
}

impl Core {
    pub fn new(state: &AppState) -> Self {
        // The PTY manager's own blob, so the secrets the harness reads and the
        // ones these methods write are always the same store, even when a test
        // swaps the manager out.
        Self {
            pty: state.pty.clone(),
            secrets: state.pty.secrets().clone(),
            containers: state.factory_containers.runner_arc(),
            db: state.db.clone(),
        }
    }

    /// Starts a workspace's agent session. Always runs the assistant-harness
    /// gate: the harness id may come from a model that read it in an issue.
    pub async fn spawn_agent_session(&self, req: SpawnAgentSession) -> Result<(), CoreError> {
        validate_workspace_id(&req.workspace_id).map_err(CoreError::Refused)?;
        self.refuse_container_workspace(&req.workspace_id).await?;
        let builder = self.factory_builder(&req.workspace_id).await?;
        self.blocking(move |pty, _| {
            pty.check_feature_harness(req.harness.as_deref(), false)?;
            pty.spawn_claude_session(
                &req.workspace_id,
                req.cwd,
                &req.name,
                req.remote_control,
                None,
                req.instruction.as_deref(),
                req.harness.as_deref(),
                builder,
            )
        })
        .await
    }

    /// Relaunches a session a restart cut off, with `--resume`. Only the
    /// startup sweep has a `ResumeGrant`; never expose this to a tool.
    ///
    /// Without Remote Control: the restart happened at the machine, and the
    /// session can turn it on from inside.
    ///
    /// A factory builder that comes back after a restart still gets only the
    /// read-only `gh`.
    pub async fn resume_agent_session(&self, grant: ResumeGrant) -> Result<(), CoreError> {
        validate_workspace_id(grant.workspace_id()).map_err(CoreError::Refused)?;
        self.refuse_container_workspace(grant.workspace_id())
            .await?;
        let builder = self.factory_builder(grant.workspace_id()).await?;
        self.blocking(move |pty, _| {
            pty.check_feature_harness(Some(grant.harness()), true)?;
            pty.spawn_claude_session(
                grant.workspace_id(),
                grant.root_path().to_string(),
                grant.workspace_name(),
                false,
                Some(grant.claude_session_id()),
                None,
                Some(grant.harness()),
                builder,
            )
        })
        .await
    }

    /// Whether a session in this workspace is a factory builder on the app
    /// identity, whose `gh` is the read-only wrapper and whose commits go
    /// unsigned, and whether it is a locked one. Refuses when that can't be
    /// told, rather than hand a builder the user's `gh` or an unlocked launch.
    async fn factory_builder(&self, workspace_id: &str) -> Result<FactoryBuilder, CoreError> {
        let id = uuid::Uuid::parse_str(workspace_id)
            .map_err(|_| CoreError::Refused("the workspace id isn't a UUID".into()))?;
        workspace_factory_builder(&self.db, id)
            .await
            .map_err(CoreError::Refused)
    }

    /// Starts a container build's Claude Code in its container, as the
    /// PTY's own child: `container exec` by absolute path, as argv with no
    /// shell, with only the bridge's placeholder environment. The caller
    /// names only the build; the core checks the workspace is that build's
    /// container build and builds the command itself.
    ///
    /// The foreground check is weaker for these sessions. The host sees only
    /// `container exec`, so a send passes while that process holds the PTY,
    /// even when something Claude started holds the foreground inside the
    /// container. SessionStart pids are the VM's and aren't used.
    pub async fn spawn_container_agent_session(
        &self,
        req: SpawnContainerSession,
    ) -> Result<(), CoreError> {
        let pool = self
            .db
            .pool()
            .map_err(|e| CoreError::Refused(e.to_string()))?;
        let is_its_build: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM factory_tickets t JOIN workspaces w ON w.id = t.workspace_id
                            WHERE CASE WHEN t.position = 0 THEN t.run_id ELSE t.id END = $1
                              AND t.workspace_id = $2
                              AND t.builder_isolation = 'container' AND w.code_in_container)",
        )
        .bind(req.build_key)
        .bind(req.workspace_id)
        .fetch_one(pool)
        .await
        .map_err(|e| CoreError::Refused(e.to_string()))?;
        if !is_its_build {
            return Err(CoreError::Refused(
                "the workspace isn't that run's container build".into(),
            ));
        }
        let program = container_program()
            .ok_or_else(|| CoreError::Refused("`container` isn't installed".into()))?;
        let argv = container_session::claude_argv(
            &program,
            req.build_key,
            req.workspace_id,
            req.resume,
            AGENT_KICKOFF_INSTRUCTION,
        );
        let workspace_id = req.workspace_id.to_string();
        self.blocking(move |pty, _| {
            pty.spawn_container_claude_session(&workspace_id, argv, req.resume)
        })
        .await
    }

    /// Refuses a host session in a container build's workspace: its code is
    /// in the container, and a host session would run with the user's tools.
    async fn refuse_container_workspace(&self, workspace_id: &str) -> Result<(), CoreError> {
        if self.container_build(workspace_id).await?.is_some() {
            return Err(CoreError::Refused(
                "this build's code lives in its container, so it has no session on this Mac".into(),
            ));
        }
        Ok(())
    }

    /// For a container build's workspace, `Some` with its build key, if a build
    /// is recorded; `None` for any other workspace.
    async fn container_build(
        &self,
        workspace_id: &str,
    ) -> Result<Option<Option<uuid::Uuid>>, CoreError> {
        let refused = |e: String| CoreError::Refused(e);
        let id = uuid::Uuid::parse_str(workspace_id)
            .map_err(|_| refused("the workspace id isn't a UUID".into()))?;
        let pool = self.db.pool().map_err(|e| refused(e.to_string()))?;
        let found: Option<(Option<uuid::Uuid>,)> = sqlx::query_as(
            "SELECT (SELECT CASE WHEN t.position = 0 THEN t.run_id ELSE t.id END
                     FROM factory_tickets t WHERE t.workspace_id = w.id
                     AND t.builder_isolation = 'container' LIMIT 1)
             FROM workspaces w WHERE w.id = $1 AND w.code_in_container",
        )
        .bind(id)
        .fetch_optional(pool)
        .await
        .map_err(|e| refused(e.to_string()))?;
        Ok(found.map(|(build,)| build))
    }

    /// Ends a workspace's agent session. For a container build, what the
    /// session left inside the container is killed too, since killing
    /// `container exec` on the host doesn't reach it.
    pub async fn kill_agent_session(&self, workspace_id: &str) -> Result<(), CoreError> {
        validate_workspace_id(workspace_id).map_err(CoreError::Refused)?;
        let id = format!("ws-claude:{workspace_id}");
        self.blocking(move |pty, _| {
            pty.kill(&id);
            Ok(())
        })
        .await?;
        // Best-effort past the PTY: a lookup that fails leaves the kill done.
        let build = match self.container_build(workspace_id).await {
            Ok(build) => build,
            Err(e) => {
                tracing::warn!(
                    "[factory] couldn't tell if {workspace_id} builds in a container: {e}"
                );
                None
            }
        };
        if let Some(Some(build)) = build
            && let Err(e) = builder::kill_user(
                self.containers.as_ref(),
                build,
                yarvis_bridge::image::BUILDER_ID,
            )
            .await
        {
            // The container may already be gone, which ended it anyway.
            tracing::info!("[factory] ending the builder's processes in its container: {e}");
        }
        Ok(())
    }

    /// Gives up after [`REVIEW_SESSION_TIMEOUT`]. A start that timed out may
    /// still land, so the caller ends it.
    pub async fn spawn_review_session(&self, req: SpawnReviewSession) -> Result<(), CoreError> {
        validate_workspace_id(&req.workspace_id).map_err(CoreError::Refused)?;
        let spawn = self.blocking(move |pty, _| {
            pty.spawn_review_claude_session(
                &req.workspace_id,
                req.cwd,
                &req.add_dirs,
                &req.settings,
                &req.context,
                req.load_repo_config,
            )
        });
        tokio::time::timeout(REVIEW_SESSION_TIMEOUT, spawn)
            .await
            .map_err(|_| CoreError::Timeout)?
    }

    pub async fn kill_review_session(&self, workspace_id: &str) -> Result<(), CoreError> {
        validate_workspace_id(workspace_id).map_err(CoreError::Refused)?;
        let id = review_session_id(workspace_id);
        let kill = self.blocking(move |pty, _| {
            pty.kill(&id);
            Ok(())
        });
        tokio::time::timeout(REVIEW_SESSION_TIMEOUT, kill)
            .await
            .map_err(|_| CoreError::Timeout)?
    }

    /// Ends the user's terminal in a PR's checkout, before the checkout goes.
    /// Nothing here starts one or types into it: only the user does.
    pub async fn kill_review_shell(&self, pr_id: uuid::Uuid) -> Result<(), CoreError> {
        let kill = self.blocking(move |pty, _| {
            pty.kill(&review_shell_id(pr_id));
            Ok(())
        });
        tokio::time::timeout(REVIEW_SESSION_TIMEOUT, kill)
            .await
            .map_err(|_| CoreError::Timeout)?
    }

    /// Whether the user has a terminal running in a PR's checkout.
    pub fn review_shell_is_running(&self, pr_id: uuid::Uuid) -> bool {
        self.pty.exists(&review_shell_id(pr_id))
    }

    /// Delivery only: the agent may have been showing a dialog the text answers.
    pub async fn send_instruction(
        &self,
        workspace_id: &str,
        instruction: &str,
        agent_pids: &[u32],
    ) -> Result<(), CoreError> {
        validate_workspace_id(workspace_id).map_err(CoreError::Refused)?;
        let workspace_id = workspace_id.to_string();
        let instruction = instruction.to_string();
        let pids = agent_pids.to_vec();
        self.blocking(move |pty, _| {
            pty.send_session_instruction(&workspace_id, &instruction, &pids)
        })
        .await
    }

    pub async fn send_slash_command(
        &self,
        workspace_id: &str,
        command: &str,
        arguments: Option<&str>,
        agent_pids: &[u32],
    ) -> Result<(), CoreError> {
        validate_workspace_id(workspace_id).map_err(CoreError::Refused)?;
        let workspace_id = workspace_id.to_string();
        let command = command.to_string();
        let arguments = arguments.map(str::to_string);
        let pids = agent_pids.to_vec();
        self.blocking(move |pty, _| {
            pty.send_session_slash_command(&workspace_id, &command, arguments.as_deref(), &pids)
        })
        .await
    }

    /// Stores (or with `None` forgets) one MCP server's OAuth bundle. Can
    /// write nothing outside that server's `oauth` subtree.
    pub async fn save_mcp_oauth(
        &self,
        server_id: &str,
        oauth: Option<Value>,
    ) -> Result<(), CoreError> {
        let server_id = server_id.to_string();
        self.blocking(move |_, secrets| crate::mcp::store_oauth(secrets, &server_id, oauth))
            .await
    }

    /// Stores the device-flow token in `github_token` and nowhere else.
    pub async fn save_github_token(&self, token: &str) -> Result<(), CoreError> {
        let token = token.to_string();
        self.blocking(move |_, secrets| secrets.store_github_token(&token))
            .await
    }

    /// One saved harness's kind, program and environment, secrets included,
    /// for a verification run. Never log or store the result.
    pub async fn harness_run_env(&self, harness_id: &str) -> Result<HarnessRunEnv, CoreError> {
        // `resolve` reads a blank id as "the default", which this never means.
        if !crate::harness::is_valid_id(harness_id) {
            return Err(CoreError::Refused("invalid harness id".into()));
        }
        let harness_id = harness_id.to_string();
        self.blocking(move |pty, _| {
            let run = pty.headless_harness(&harness_id)?;
            Ok(HarnessRunEnv {
                kind: run.kind,
                program: run.program,
                env: run.env.into_iter().collect(),
            })
        })
        .await
    }

    async fn blocking<T: Send + 'static>(
        &self,
        work: impl FnOnce(&PtyManager, &SecretBlob) -> Result<T, String> + Send + 'static,
    ) -> Result<T, CoreError> {
        let pty = self.pty.clone();
        let secrets = self.secrets.clone();
        tokio::task::spawn_blocking(move || work(&pty, &secrets))
            .await
            .map_err(|e| CoreError::Refused(e.to_string()))?
            .map_err(CoreError::Refused)
    }
}

pub struct SpawnAgentSession {
    pub workspace_id: String,
    pub cwd: String,
    pub name: String,
    /// Off unless the caller asks, so code that doesn't know about it can't
    /// opt in.
    pub remote_control: bool,
    /// What the session starts on (issue "Start work"); `None` for a session
    /// the user drives.
    pub instruction: Option<String>,
    /// A saved harness id; `None` is the user's default. Never a command.
    pub harness: Option<String>,
}

pub struct SpawnContainerSession {
    pub workspace_id: uuid::Uuid,
    /// What the build's container is named by: the run's id for its first
    /// ticket, else the ticket's own.
    pub build_key: uuid::Uuid,
    /// Continue the conversation the container already holds, for a session
    /// started again after it stopped.
    pub resume: bool,
}

pub struct SpawnReviewSession {
    pub workspace_id: String,
    pub cwd: String,
    pub add_dirs: Vec<String>,
    /// JSON text for the file `--settings` reads.
    pub settings: String,
    /// Which PR is checked out where, appended to the guardrail.
    pub context: String,
    pub load_repo_config: bool,
}

pub struct HarnessRunEnv {
    pub kind: HarnessKind,
    pub program: String,
    pub env: BTreeMap<String, String>,
}

/// Workspace ids are UUIDs; reject anything else so the value can't smuggle a
/// surprising character into the session key.
pub fn validate_workspace_id(id: &str) -> Result<(), String> {
    let ok = !id.is_empty()
        && id.len() <= 64
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    if ok {
        Ok(())
    } else {
        Err("invalid workspaceId".into())
    }
}
