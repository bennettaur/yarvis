//! Looks into reverts of PRs the user shipped. The job finds a revert and
//! asks; a workspace and a Claude Code session start only when the user says
//! so (or `autoStart` is on). The session writes `ROOT_CAUSE_FILE`; a later
//! run of the job sees it and tells the user it is ready.

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use sqlx::types::Json;
use uuid::Uuid;
use yarvis_db::Timestamp;
use yarvis_forge::github::{BranchCommit, GithubClient, RevertPr};
use yarvis_forge::types::pr::{AllPrFiles, PrDetail, PrRef, ReviewComment};

use super::detect::{reverted_pr_number, reverted_sha_of};
use super::prompt::{
    InvestigationSeed, MAX_TEXT, PrFilePatch, PrRecord, ROOT_CAUSE_FILE, RevertKind,
    build_investigation_prompt,
};
use crate::AppState;
use crate::features::attention::nav_target::{AttentionNavTarget, pr_nav_target};
use crate::features::attention::raise::{
    RaisableKind, RaiseAttention, raise_attention, resolve_raised_attention,
};
use crate::features::attention::service::{AttentionCategory, AttentionSource};
use crate::features::work_streams::ship::{AFTER_MERGE_STAGES, stage_label};
use crate::features::work_streams::types::WorkStreamShip;
use crate::features::workspaces::files::read_worktree_file;
use crate::features::workspaces::harnesses::list_agent_harnesses;
use crate::features::workspaces::service::{
    CreateWorkspaceInput, ProvisionOptions, Repo, WorkspaceStatus, create_workspace, get_workspace,
    provision_and_wait, workspace_repo_folder,
};
use crate::harness::HarnessKind;
use crate::settings::SectionUpdate;

const SETTINGS_KEY: &str = "revertInvestigation";

/// Claude Code tools an investigation starts without: the ones that run a
/// command, reach outside the machine or start another agent, since its brief
/// quotes text anyone could have written. It keeps the read tools, and Write
/// for its findings. A write outside the workspace is left to the session's
/// permission mode, which asks by default.
const INVESTIGATOR_DENIED_TOOLS: [&str; 10] = [
    "Agent",
    "Bash",
    "Monitor",
    "NotebookEdit",
    "WebFetch",
    "WebSearch",
    "Artifact",
    "RemoteTrigger",
    "SendMessage",
    "mcp__*",
];

/// [`INVESTIGATOR_DENIED_TOOLS`], plus edits to the repo and to the session's
/// own settings. A leading `/` is the workspace root in these rules.
fn investigator_denied_tools(repo: &Repo) -> Result<Vec<String>, String> {
    let folder = workspace_repo_folder(&repo.name, &repo.owner, &Default::default())?;
    let mut denied: Vec<String> = INVESTIGATOR_DENIED_TOOLS.map(String::from).into();
    denied.push(format!("Edit(/{folder}/**)"));
    denied.push("Edit(/.claude/**)".into());
    Ok(denied)
}

/// Whether the session would honor the denied tools. Only Claude Code reads
/// them; any other harness has just the brief.
pub(crate) fn default_harness_takes_denied_tools(state: &AppState) -> bool {
    list_agent_harnesses(state)
        .iter()
        .any(|h| h.is_default && h.kind == HarnessKind::ClaudeCode)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RevertInvestigationSettings {
    /// Start the investigation on detection instead of asking first.
    pub auto_start: bool,
}

pub async fn get_revert_investigation_settings(
    state: &AppState,
) -> Result<RevertInvestigationSettings, String> {
    let stored = state
        .settings
        .read_section_async::<Value>(SETTINGS_KEY)
        .await
        .map_err(|e| e.to_string())?;
    Ok(RevertInvestigationSettings {
        auto_start: stored.is_some_and(|s| s.get("autoStart") == Some(&Value::Bool(true))),
    })
}

pub async fn save_revert_investigation_settings(
    state: &AppState,
    input: RevertInvestigationSettings,
) -> Result<RevertInvestigationSettings, crate::settings::SectionError> {
    state
        .settings
        .with_section_async::<Value, _, _>(SETTINGS_KEY, move |_| {
            (
                SectionUpdate::Save(json!({ "autoStart": input.auto_start })),
                input,
            )
        })
        .await
}

fn ask_key(id: Uuid) -> String {
    format!("revert-investigation:{id}")
}

fn ready_key(id: Uuid) -> String {
    format!("revert-investigation-ready:{id}")
}

fn repo_label(repo: &Repo) -> String {
    format!("{}/{}", repo.owner, repo.repo)
}

/// A PR as the investigation records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrHeadline {
    pub title: String,
    pub url: String,
    pub author: String,
}

/// The GitHub calls an investigation makes. The real one is the configured
/// client; tests hand in a fake.
#[async_trait]
pub trait RevertGithub: Send + Sync {
    async fn viewer_login(&self) -> Result<String, String>;
    async fn merged_revert_prs(
        &self,
        owner: &str,
        repo: &str,
        since: DateTime<Utc>,
    ) -> Result<Vec<RevertPr>, String>;
    async fn recent_commits(
        &self,
        owner: &str,
        repo: &str,
        branch: &str,
        since: DateTime<Utc>,
    ) -> Result<Vec<BranchCommit>, String>;
    async fn pr_numbers_for_commit(
        &self,
        owner: &str,
        repo: &str,
        sha: &str,
    ) -> Result<Vec<i64>, String>;
    async fn default_branch(&self, owner: &str, repo: &str) -> Result<String, String>;
    async fn commit_message(&self, owner: &str, repo: &str, sha: &str) -> Result<String, String>;
    async fn pr_body(&self, owner: &str, repo: &str, number: i64) -> Result<String, String>;
    async fn pr_headline(&self, owner: &str, repo: &str, number: i64)
    -> Result<PrHeadline, String>;
    async fn pr_record(&self, owner: &str, repo: &str, number: i64) -> Result<PrRecord, String>;
}

fn describe_comment(place: &str, comment: &ReviewComment) -> String {
    format!(
        "{} {}{place}: {}",
        comment.created_at, comment.author, comment.body
    )
}

fn record_of(detail: PrDetail, files: AllPrFiles) -> PrRecord {
    let mut incomplete = files.incomplete
        || detail.review_threads_truncated == Some(true)
        || detail.conversation_truncated == Some(true);
    let mut comments: Vec<(String, String)> = detail
        .conversation
        .iter()
        .flatten()
        .map(|c| (c.created_at.clone(), describe_comment("", c)))
        .collect();
    for thread in &detail.review_threads {
        incomplete |= thread.comments_truncated == Some(true);
        let place = match (&thread.path, thread.line) {
            (Some(path), Some(line)) => format!(" on {path}:{line}"),
            (Some(path), None) => format!(" on {path}"),
            (None, _) => String::new(),
        };
        comments.extend(
            thread
                .comments
                .iter()
                .map(|c| (c.created_at.clone(), describe_comment(&place, c))),
        );
    }
    comments.sort_by(|a, b| a.0.cmp(&b.0));
    PrRecord {
        body: detail.body,
        comments: comments.into_iter().map(|(_, text)| text).collect(),
        files: files
            .files
            .into_iter()
            .map(|f| PrFilePatch {
                name: format!("{} ({})", f.filename, f.status),
                patch: f.patch.unwrap_or_else(|| "(no patch)".into()),
            })
            .collect(),
        incomplete,
    }
}

#[async_trait]
impl RevertGithub for GithubClient {
    async fn viewer_login(&self) -> Result<String, String> {
        self.viewer()
            .await
            .map(|v| v.login)
            .map_err(|e| e.to_string())
    }

    async fn merged_revert_prs(
        &self,
        owner: &str,
        repo: &str,
        since: DateTime<Utc>,
    ) -> Result<Vec<RevertPr>, String> {
        GithubClient::merged_revert_prs(self, owner, repo, since)
            .await
            .map_err(|e| e.to_string())
    }

    async fn recent_commits(
        &self,
        owner: &str,
        repo: &str,
        branch: &str,
        since: DateTime<Utc>,
    ) -> Result<Vec<BranchCommit>, String> {
        GithubClient::recent_commits(self, owner, repo, branch, since)
            .await
            .map_err(|e| e.to_string())
    }

    async fn pr_numbers_for_commit(
        &self,
        owner: &str,
        repo: &str,
        sha: &str,
    ) -> Result<Vec<i64>, String> {
        GithubClient::pr_numbers_for_commit(self, owner, repo, sha)
            .await
            .map_err(|e| e.to_string())
    }

    async fn default_branch(&self, owner: &str, repo: &str) -> Result<String, String> {
        GithubClient::default_branch(self, owner, repo)
            .await
            .map_err(|e| e.to_string())
    }

    async fn commit_message(&self, owner: &str, repo: &str, sha: &str) -> Result<String, String> {
        GithubClient::commit_message(self, owner, repo, sha)
            .await
            .map_err(|e| e.to_string())
    }

    async fn pr_body(&self, owner: &str, repo: &str, number: i64) -> Result<String, String> {
        self.pr_detail(owner, repo, number)
            .await
            .map(|d| d.body)
            .map_err(|e| e.to_string())
    }

    async fn pr_headline(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
    ) -> Result<PrHeadline, String> {
        self.pr_summary(owner, repo, number)
            .await
            .map(|pr| PrHeadline {
                title: pr.title,
                url: pr.url,
                author: pr.author,
            })
            .map_err(|e| e.to_string())
    }

    async fn pr_record(&self, owner: &str, repo: &str, number: i64) -> Result<PrRecord, String> {
        let (detail, files) = tokio::try_join!(
            self.pr_detail(owner, repo, number),
            self.all_pr_files(owner, repo, number)
        )
        .map_err(|e| e.to_string())?;
        Ok(record_of(detail, files))
    }
}

#[derive(Clone, Default)]
pub struct StartDeps {
    /// Overrides the GitHub client built from the configured token.
    pub github: Option<Arc<dyn RevertGithub>>,
    pub remote_control: bool,
}

async fn github_for(
    state: &AppState,
    deps: &StartDeps,
) -> Result<Option<Arc<dyn RevertGithub>>, String> {
    if let Some(github) = &deps.github {
        return Ok(Some(github.clone()));
    }
    Ok(crate::features::github::github_client(state)
        .await?
        .map(|client| Arc::new(client) as Arc<dyn RevertGithub>))
}

/// What a ship stream logged about this PR after its merge, oldest first, from
/// the latest stream that logged anything. When it is too long for the brief
/// the oldest lines go, since a revert follows what was seen last.
pub async fn deploy_notes_for(
    db: &PgPool,
    repo: &Repo,
    original_number: i64,
) -> sqlx::Result<Option<String>> {
    let ships: Vec<Json<WorkStreamShip>> = sqlx::query_scalar(
        "SELECT ship FROM work_streams
         WHERE lower(ship->>'repo') = lower($1) AND ship->>'number' = $2
         ORDER BY updated_at DESC",
    )
    .bind(repo_label(repo))
    .bind(original_number.to_string())
    .fetch_all(db)
    .await?;
    Ok(ships.iter().find_map(|ship| after_merge_notes(ship)))
}

const OLDER_LEFT_OUT: &str = "(older lines left out)";

fn after_merge_notes(ship: &WorkStreamShip) -> Option<String> {
    let mut lines = Vec::new();
    let mut left = MAX_TEXT - OLDER_LEFT_OUT.len() - 1;
    for entry in ship.log.iter().rev() {
        if !AFTER_MERGE_STAGES.contains(&entry.stage) {
            continue;
        }
        let line = format!("{} {}: {}", entry.at, stage_label(entry.stage), entry.text);
        let length = line.chars().count() + 1;
        if length > left {
            lines.push(OLDER_LEFT_OUT.into());
            break;
        }
        left -= length;
        lines.push(line);
    }
    lines.reverse();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// One row of `revert_investigations`.
#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct RevertInvestigation {
    pub id: Uuid,
    pub repo_id: Uuid,
    pub original_number: i32,
    pub original_title: String,
    pub original_url: String,
    /// `pr` or `commit`.
    pub revert_kind: String,
    pub revert_ref: String,
    pub revert_title: String,
    pub revert_url: String,
    /// `detected`, `started`, `dismissed` or `ready`.
    pub status: String,
    pub workspace_id: Option<Uuid>,
    pub detected_at: Timestamp,
    pub started_at: Option<Timestamp>,
    pub ready_at: Option<Timestamp>,
}

struct Candidate {
    original_number: i64,
    kind: RevertKind,
    reference: String,
    title: String,
    url: String,
}

/// The PR's headline when the user wrote it or a workspace of theirs opened
/// it, else `None`.
async fn find_users_pr(
    db: &PgPool,
    gh: &dyn RevertGithub,
    viewer: &str,
    repo: &Repo,
    number: i64,
) -> Result<Option<PrHeadline>, String> {
    let pr = gh.pr_headline(&repo.owner, &repo.repo, number).await?;
    if pr.author.to_lowercase() == viewer.to_lowercase() {
        return Ok(Some(pr));
    }
    let shipped: bool = sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM workspace_repo_pr p
             JOIN workspace_repos r ON r.id = p.workspace_repo_id
             WHERE r.repo_id = $1 AND p.pr_number = $2)",
    )
    .bind(repo.id)
    .bind(number)
    .fetch_one(db)
    .await
    .map_err(|e| e.to_string())?;
    Ok(shipped.then_some(pr))
}

async fn find_candidates(
    gh: &dyn RevertGithub,
    repo: &Repo,
    since: DateTime<Utc>,
) -> Result<Vec<Candidate>, String> {
    let mut found: Vec<Candidate> = Vec::new();
    let known = |found: &[Candidate], n: i64| found.iter().any(|c| c.original_number == n);

    for pr in gh.merged_revert_prs(&repo.owner, &repo.repo, since).await? {
        if let Some(original) = reverted_pr_number(&pr.title, &pr.body, &repo.owner, &repo.repo)
            && original != 0
            && !known(&found, original)
        {
            found.push(Candidate {
                original_number: original,
                kind: RevertKind::Pr,
                reference: pr.number.to_string(),
                title: pr.title,
                url: pr.url,
            });
        }
    }

    let branch = match &repo.default_branch {
        Some(branch) => branch.clone(),
        None => gh.default_branch(&repo.owner, &repo.repo).await?,
    };
    for commit in gh
        .recent_commits(&repo.owner, &repo.repo, &branch, since)
        .await?
    {
        let Some(sha) = reverted_sha_of(&commit.message) else {
            continue;
        };
        let numbers = gh
            .pr_numbers_for_commit(&repo.owner, &repo.repo, &sha)
            .await?;
        if let Some(&original) = numbers.first()
            && original != 0
            && !known(&found, original)
        {
            found.push(Candidate {
                original_number: original,
                kind: RevertKind::Commit,
                reference: commit.sha,
                title: commit
                    .message
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .to_string(),
                url: commit.url,
            });
        }
    }
    Ok(found)
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct DetectResult {
    pub detected: usize,
    pub errors: Vec<String>,
}

/// Records the reverts of the user's PRs, in registered repos, merged since
/// `since`.
pub async fn detect_reverts(
    state: &AppState,
    since: DateTime<Utc>,
    deps: &StartDeps,
) -> Result<DetectResult, String> {
    let Some(gh) = github_for(state, deps).await? else {
        return Ok(DetectResult {
            detected: 0,
            errors: vec!["no GitHub token configured".into()],
        });
    };
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let login = gh.viewer_login().await?;
    let auto_start = get_revert_investigation_settings(state).await?.auto_start
        && default_harness_takes_denied_tools(state);
    let mut result = DetectResult::default();

    let repos: Vec<Repo> = sqlx::query_as("SELECT * FROM repos")
        .fetch_all(db)
        .await
        .map_err(|e| e.to_string())?;
    for repo in &repos {
        let candidates = match find_candidates(gh.as_ref(), repo, since).await {
            Ok(candidates) => candidates,
            Err(e) => {
                result.errors.push(format!("{}: {e}", repo_label(repo)));
                continue;
            }
        };
        // Per candidate, so one PR GitHub won't return doesn't hide the rest.
        for candidate in &candidates {
            match record_candidate(
                state,
                gh.as_ref(),
                &login,
                repo,
                candidate,
                auto_start,
                deps,
            )
            .await
            {
                Ok(true) => result.detected += 1,
                Ok(false) => {}
                Err(e) => result.errors.push(format!(
                    "{}#{}: {e}",
                    repo_label(repo),
                    candidate.original_number
                )),
            }
        }
    }
    Ok(result)
}

/// Records one revert and asks about it (or starts it). Returns whether it
/// was new.
async fn record_candidate(
    state: &AppState,
    gh: &dyn RevertGithub,
    login: &str,
    repo: &Repo,
    candidate: &Candidate,
    auto_start: bool,
    deps: &StartDeps,
) -> Result<bool, String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let known: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM revert_investigations
                        WHERE repo_id = $1 AND original_number = $2)",
    )
    .bind(repo.id)
    .bind(candidate.original_number)
    .fetch_one(db)
    .await
    .map_err(|e| e.to_string())?;
    if known {
        return Ok(false);
    }
    let Some(original) = find_users_pr(db, gh, login, repo, candidate.original_number).await?
    else {
        return Ok(false);
    };
    let row: Option<RevertInvestigation> = sqlx::query_as(
        "INSERT INTO revert_investigations
             (repo_id, original_number, original_title, original_url,
              revert_kind, revert_ref, revert_title, revert_url)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
         ON CONFLICT DO NOTHING
         RETURNING *",
    )
    .bind(repo.id)
    .bind(candidate.original_number)
    .bind(&original.title)
    .bind(&original.url)
    .bind(candidate.kind.as_str())
    .bind(&candidate.reference)
    .bind(&candidate.title)
    .bind(&candidate.url)
    .fetch_optional(db)
    .await
    .map_err(|e| e.to_string())?;
    let Some(row) = row else {
        return Ok(false);
    };
    let asked = async {
        let started = if auto_start {
            Some(start_investigation(state, row.id, deps).await?)
        } else {
            None
        };
        // A start that failed falls back to asking, so the revert isn't left
        // with no item.
        if !matches!(started, Some(Ok(_))) {
            ask_to_investigate(state, db, repo, &row)
                .await
                .map_err(|e| e.to_string())?;
        }
        Ok::<_, String>(())
    }
    .await;
    if let Err(e) = asked {
        // Dropped so the next run finds it again; a row with no item would be
        // skipped as known.
        let _ = sqlx::query("DELETE FROM revert_investigations WHERE id = $1")
            .bind(row.id)
            .execute(db)
            .await;
        return Err(e);
    }
    Ok(true)
}

async fn ask_to_investigate(
    state: &AppState,
    db: &PgPool,
    repo: &Repo,
    row: &RevertInvestigation,
) -> sqlx::Result<()> {
    let session = if default_harness_takes_denied_tools(state) {
        "a Claude Code session, with no shell, web or MCP tools, that writes up what was missed. Nothing is posted anywhere."
    } else {
        "a session with your default agent that writes up what was missed. That agent isn't Claude Code, so Yarvis can't limit its tools, and the brief quotes PR comments other people wrote."
    };
    raise_attention(
        db,
        RaiseAttention {
            body: Some(format!(
                "Ask Yarvis to start the revert investigation. It opens a workspace and {session}"
            )),
            nav_target: Some(pr_nav_target(&PrRef::Github {
                owner: repo.owner.clone(),
                repo: repo.repo.clone(),
                number: i64::from(row.original_number),
            })),
            dedupe_key: Some(ask_key(row.id)),
            ..RaiseAttention::new(
                AttentionCategory::Build,
                RaisableKind::Action,
                format!(
                    "Revert of {}#{} detected — start investigation?",
                    repo_label(repo),
                    row.original_number
                ),
            )
        },
    )
    .await?;
    Ok(())
}

/// Opens a workspace on the repo's default branch and starts a session
/// seeded with the investigation brief. A Claude Code session can't push or
/// comment, since it has no shell, web or MCP tools
/// ([`INVESTIGATOR_DENIED_TOOLS`]). Any other harness is only told not to.
///
/// The outer error is a database failure; the inner one is a start that was
/// refused or failed, which the user is told.
pub async fn start_investigation(
    state: &AppState,
    id: Uuid,
    deps: &StartDeps,
) -> Result<Result<Uuid, String>, String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let claimed: Option<RevertInvestigation> = sqlx::query_as(
        "UPDATE revert_investigations SET status = 'started', started_at = now()
         WHERE id = $1 AND status = 'detected' RETURNING *",
    )
    .bind(id)
    .fetch_optional(db)
    .await
    .map_err(|e| e.to_string())?;
    let Some(claimed) = claimed else {
        return Ok(Err("not found, or already started or dismissed".into()));
    };

    let started = open_investigation_workspace(state, &claimed, deps).await;
    let workspace_id = match started {
        Ok(workspace_id) => workspace_id,
        Err(e) => {
            // The workspace, if one was made, stays in the list for the user
            // to archive.
            sqlx::query(
                "UPDATE revert_investigations
                 SET status = 'detected', started_at = NULL, workspace_id = NULL
                 WHERE id = $1 AND status = 'started'",
            )
            .bind(id)
            .execute(db)
            .await
            .map_err(|e| e.to_string())?;
            return Ok(Err(e));
        }
    };
    resolve_raised_attention(db, &ask_key(id), AttentionSource::System)
        .await
        .map_err(|e| e.to_string())?;
    Ok(Ok(workspace_id))
}

async fn open_investigation_workspace(
    state: &AppState,
    claimed: &RevertInvestigation,
    deps: &StartDeps,
) -> Result<Uuid, String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let repo: Option<Repo> = sqlx::query_as("SELECT * FROM repos WHERE id = $1")
        .bind(claimed.repo_id)
        .fetch_optional(db)
        .await
        .map_err(|e| e.to_string())?;
    let repo = repo.ok_or("repo no longer registered")?;
    let kind = RevertKind::parse(&claimed.revert_kind).unwrap_or(RevertKind::Pr);
    let gh = github_for(state, deps).await?;
    let revert_text = fetch_revert_text(gh.as_deref(), &repo, kind, &claimed.revert_ref).await?;
    let original_number = i64::from(claimed.original_number);
    let original = match &gh {
        Some(gh) => Some(
            gh.pr_record(&repo.owner, &repo.repo, original_number)
                .await?,
        ),
        None => None,
    };
    let brief = build_investigation_prompt(&InvestigationSeed {
        repo: repo_label(&repo),
        original_number,
        original_title: claimed.original_title.clone(),
        original_url: claimed.original_url.clone(),
        revert_kind: kind,
        revert_ref: claimed.revert_ref.clone(),
        revert_title: claimed.revert_title.clone(),
        revert_url: claimed.revert_url.clone(),
        revert_text,
        deploy_notes: deploy_notes_for(db, &repo, original_number)
            .await
            .map_err(|e| e.to_string())?,
        original,
    });
    let workspace = create_workspace(
        state,
        CreateWorkspaceInput {
            name: format!(
                "Revert investigation: {}#{}",
                repo_label(&repo),
                claimed.original_number
            ),
            repo_ids: vec![repo.id],
            existing_branches: Default::default(),
            task_id: None,
            brief: Some(brief),
            harness: None,
            denied_tools: investigator_denied_tools(&repo)?,
            factory_app_builder: false,
            factory_builder_isolation: None,
            code_in_container: false,
            shaping: false,
        },
    )
    .await
    .map_err(|e| e.to_string())?;
    sqlx::query("UPDATE revert_investigations SET workspace_id = $2 WHERE id = $1")
        .bind(claimed.id)
        .bind(workspace.id)
        .execute(db)
        .await
        .map_err(|e| e.to_string())?;
    // Provisioning records its failure on the workspace instead of failing.
    provision_and_wait(
        state,
        workspace.id,
        ProvisionOptions {
            remote_control: deps.remote_control,
        },
    )
    .await;
    let detail = get_workspace(db, workspace.id)
        .await
        .map_err(|e| e.to_string())?;
    if detail.map(|d| d.status) != Some(WorkspaceStatus::Active) {
        return Err(format!(
            "workspace {} did not provision; archive it and try again",
            workspace.name
        ));
    }
    Ok(workspace.id)
}

/// The revert's body or message, read again so the row never stores text a
/// model will later read.
async fn fetch_revert_text(
    gh: Option<&dyn RevertGithub>,
    repo: &Repo,
    kind: RevertKind,
    reference: &str,
) -> Result<String, String> {
    let Some(gh) = gh else {
        return Ok(String::new());
    };
    match kind {
        RevertKind::Commit => gh.commit_message(&repo.owner, &repo.repo, reference).await,
        RevertKind::Pr => {
            let number = reference
                .parse()
                .map_err(|_| format!("not a PR number: {reference}"))?;
            gh.pr_body(&repo.owner, &repo.repo, number).await
        }
    }
}

pub async fn dismiss_investigation(db: &PgPool, id: Uuid) -> sqlx::Result<bool> {
    let dismissed = sqlx::query(
        "UPDATE revert_investigations SET status = 'dismissed'
         WHERE id = $1 AND status = 'detected'",
    )
    .bind(id)
    .execute(db)
    .await?
    .rows_affected()
        > 0;
    if dismissed {
        resolve_raised_attention(db, &ask_key(id), AttentionSource::System).await?;
    }
    Ok(dismissed)
}

pub async fn list_investigations(db: &PgPool) -> sqlx::Result<Vec<RevertInvestigation>> {
    sqlx::query_as("SELECT * FROM revert_investigations")
        .fetch_all(db)
        .await
}

/// A finished investigation's write-up, as its workspace holds it.
#[derive(Debug, Clone)]
pub struct WriteUp {
    pub owner: String,
    pub repo: String,
    pub original_number: i32,
    pub original_title: String,
    /// `None` when the file can't be read, such as after its workspace was
    /// archived.
    pub text: Option<String>,
}

/// The write-ups of investigations that finished since `since`, newest first.
pub async fn finished_write_ups(
    db: &PgPool,
    since: Timestamp,
    limit: i64,
) -> sqlx::Result<Vec<WriteUp>> {
    let rows: Vec<(String, String, i32, String, Option<String>)> = sqlx::query_as(
        "SELECT r.owner, r.repo, i.original_number, i.original_title, w.root_path
         FROM revert_investigations i
         JOIN repos r ON r.id = i.repo_id
         LEFT JOIN workspaces w ON w.id = i.workspace_id
         WHERE i.status = 'ready' AND i.ready_at >= $1
         ORDER BY i.ready_at DESC LIMIT $2",
    )
    .bind(since)
    .bind(limit)
    .fetch_all(db)
    .await?;
    let mut write_ups = Vec::with_capacity(rows.len());
    for (owner, repo, original_number, original_title, root_path) in rows {
        let text = match root_path {
            Some(root_path) => read_root_cause(root_path).await,
            None => None,
        };
        write_ups.push(WriteUp {
            owner,
            repo,
            original_number,
            original_title,
            text,
        });
    }
    Ok(write_ups)
}

/// The session can write its workspace folder, so the file is read the way a
/// worktree's is, which refuses a link out of the folder.
async fn read_root_cause(root_path: String) -> Option<String> {
    tokio::task::spawn_blocking(move || {
        read_worktree_file(Path::new(&root_path), ROOT_CAUSE_FILE)
            .ok()?
            .content
    })
    .await
    .ok()?
}

/// Tells the user about each started investigation whose session has written
/// its root-cause file.
pub async fn settle_finished(db: &PgPool) -> sqlx::Result<usize> {
    let started: Vec<(Uuid, i32, Uuid, String, String, String)> = sqlx::query_as(
        "SELECT i.id, i.original_number, w.id, w.root_path, r.owner, r.repo
         FROM revert_investigations i
         JOIN workspaces w ON w.id = i.workspace_id
         JOIN repos r ON r.id = i.repo_id
         WHERE i.status = 'started'",
    )
    .fetch_all(db)
    .await?;
    let mut ready = 0;
    for (id, original_number, workspace_id, root_path, owner, repo) in started {
        let file = Path::new(&root_path).join(ROOT_CAUSE_FILE);
        if !tokio::fs::try_exists(&file).await.unwrap_or(false) {
            continue;
        }
        raise_attention(
            db,
            RaiseAttention {
                body: Some(format!(
                    "The write-up is in the workspace at {ROOT_CAUSE_FILE}."
                )),
                nav_target: Some(AttentionNavTarget::Workspace {
                    workspace_id: workspace_id.to_string(),
                }),
                dedupe_key: Some(ready_key(id)),
                ..RaiseAttention::new(
                    AttentionCategory::Build,
                    RaisableKind::Message,
                    format!("Revert investigation for {owner}/{repo}#{original_number} is ready"),
                )
            },
        )
        .await?;
        sqlx::query(
            "UPDATE revert_investigations SET status = 'ready', ready_at = now()
             WHERE id = $1 AND status = 'started'",
        )
        .bind(id)
        .execute(db)
        .await?;
        ready += 1;
    }
    Ok(ready)
}

#[cfg(test)]
mod tests {
    use yarvis_forge::types::pr::PrFile;

    use super::*;

    fn comment(author: &str, at: &str, body: &str) -> Value {
        json!({ "id": at, "author": author, "body": body, "createdAt": at })
    }

    #[test]
    fn records_a_prs_conversation_and_line_comments_in_the_order_they_were_written() {
        let detail: PrDetail = serde_json::from_value(json!({
            "number": 12, "title": "Add x", "body": "Adds x", "state": "MERGED", "draft": false,
            "author": "octocat", "baseRef": "main", "headRef": "x", "fromFork": false,
            "headSha": "abc", "additions": 1, "deletions": 0, "mergeable": "UNKNOWN",
            "hasConflicts": false, "mergeMethods": [], "autoMergeEnabled": false,
            "canEnableAutoMerge": false, "canDisableAutoMerge": false, "checks": [],
            "reviewers": [],
            "conversation": [comment("bot", "2026-11-03T00:00:00Z", "Verification report")],
            "reviewThreads": [{
                "id": "t", "path": "src/x.rs", "line": 3, "side": "RIGHT", "isResolved": true,
                "isOutdated": false, "canReply": false, "canResolve": false,
                "canUnresolve": false, "commentsTruncated": true,
                "comments": [comment("amy", "2026-11-02T00:00:00Z", "is this safe?")],
            }],
        }))
        .unwrap();
        let files = AllPrFiles {
            files: vec![PrFile {
                filename: "src/x.rs".into(),
                previous_filename: None,
                status: "added".into(),
                additions: 1,
                deletions: 0,
                patch: Some("+let x = 1;".into()),
            }],
            incomplete: false,
        };
        let record = record_of(detail, files);
        assert_eq!(
            record.comments,
            [
                "2026-11-02T00:00:00Z amy on src/x.rs:3: is this safe?",
                "2026-11-03T00:00:00Z bot: Verification report",
            ]
        );
        let file = &record.files[0];
        assert_eq!(
            (file.name.as_str(), file.patch.as_str()),
            ("src/x.rs (added)", "+let x = 1;")
        );
        assert!(record.incomplete, "a cut-off thread counts as incomplete");
    }
}
