//! Accepting a shaped plan: the one way from a session the user watches into
//! builds that run without them. The session drafts the plan in a file. The
//! user reviews it beside the requirements doc, can change it, and sends back
//! the hash of what they were shown, so a session that is still writing can't
//! change what gets built. Repos Yarvis doesn't know yet are registered, and
//! one build run gets a ticket per repo, with the criteria the user accepted
//! for it.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::{ShapingDoc, ShapingRun, ShapingStatus, read_doc_file, read_session_file};
use crate::AppState;
use crate::error::ApiError;
use crate::factory_lines::FactoryLine;
use crate::features::factory::engine::tick_soon;
use crate::features::factory::forge::repo_privacy;
use crate::features::factory::lines::{DEFAULT_LINE_ID, current_lines};
use crate::features::factory::queue::{
    DescriptionCopy, MAX_DESCRIPTION_BODY_CHARS, QueueError, description_run, line_for,
};
use crate::features::factory::steps::RefineData;
use crate::features::factory::store::{NewRun, NewTicket, enqueue_in};
use crate::features::workspaces::playbooks::{PlaybookInput, normalize_playbooks};
use crate::features::workspaces::service::{
    CreateRepoInput, Repo, RepoRemote, WorkspaceStatus, create_repo, find_registered_repo,
    parse_git_url, parse_repo_remote, primary_clone_path,
};

/// Where the session drafts the plan, in its workspace.
pub const PLAN_PATH: &str = "docs/plan.json";

/// Each repo is a ticket of its own, and every ticket of a run has to fit in
/// the factory's [`MAX_FACTORY_IN_FLIGHT`] at once.
///
/// [`MAX_FACTORY_IN_FLIGHT`]: crate::features::factory::store::MAX_FACTORY_IN_FLIGHT
pub const MAX_REPOS: usize = 10;

/// The GitHub clone URLs a plan may name, whole. Anything looser could read as
/// github.com here and as another host to git, or carry a password.
static GITHUB_REPO: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(https://github\.com/|git@github\.com:|ssh://git@github\.com/)([A-Za-z0-9][A-Za-z0-9_-]*)/([A-Za-z0-9_.-]+?)(\.git)?/?$",
    )
    .expect("the GitHub clone URL pattern compiles")
});

/// The Azure DevOps ones, held to the same.
static AZURE_REPO: LazyLock<Regex> = LazyLock::new(|| {
    let name = "[A-Za-z0-9](?:[A-Za-z0-9._-]|%20)*";
    Regex::new(&format!(
        r"^(?:https://(?:[A-Za-z0-9-]+@)?dev\.azure\.com/{name}/{name}/_git/{name}|git@ssh\.dev\.azure\.com:v3/{name}/{name}/{name})/?$"
    ))
    .expect("the Azure clone URL pattern compiles")
});

/// The plan as the session drafts it.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct PlanDraft {
    title: String,
    repos: Vec<RepoPlan>,
}

/// One repo's part of the plan, as drafted and as accepted.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RepoPlan {
    pub clone_url: String,
    pub criteria: Vec<String>,
    /// Playbook text for a repo that isn't registered yet. A registered one
    /// keeps its own.
    pub build_and_test: String,
    pub tooling: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewedRepo {
    #[serde(flatten)]
    pub plan: RepoPlan,
    /// The registered repo's `owner/name`.
    pub registered: Option<String>,
}

/// A line the plan can go on. `repos` lists what it builds in, as
/// `owner/name`; `None` for the built-in line, which takes any.
#[derive(Debug, Clone, Serialize)]
pub struct LineChoice {
    pub id: String,
    pub name: String,
    pub repos: Option<Vec<String>>,
}

/// What the user reviews.
#[derive(Debug, Clone, Serialize)]
pub struct PlanReview {
    /// Names exactly this doc and draft. `None` when there is no doc to build.
    pub hash: Option<String>,
    pub doc: Option<String>,
    pub title: String,
    pub repos: Vec<ReviewedRepo>,
    pub lines: Vec<LineChoice>,
    /// What stops the plan being accepted, or is wrong with the draft.
    pub problem: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcceptPlan {
    /// [`PlanReview::hash`] of what the user was shown.
    pub hash: String,
    pub title: String,
    pub line_id: String,
    pub repos: Vec<RepoPlan>,
}

/// One repo's build in a run started from a plan.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct PlanBuild {
    /// The run's.
    pub id: Uuid,
    pub repo: String,
    /// In a run's words: its own while the plan or this repo's part is worked
    /// on, then how this part ended.
    pub status: String,
}

pub async fn plan_builds(db: &PgPool, shaping_run_id: Uuid) -> sqlx::Result<Vec<PlanBuild>> {
    sqlx::query_as(
        "SELECT f.id, r.owner || '/' || r.repo AS repo,
                CASE WHEN t.status IN ('waiting', 'build_queued', 'build', 'pr_review')
                     THEN f.status ELSE t.status END AS status
         FROM factory_runs f
         JOIN factory_tickets t ON t.run_id = f.id AND t.replaced_at IS NULL
         JOIN repos r ON r.id = t.repo_id
         WHERE f.shaping_run_id = $1 ORDER BY f.created_at, f.position, t.position",
    )
    .bind(shaping_run_id)
    .fetch_all(db)
    .await
}

/// The two files a plan is made of, as they are now.
struct Files {
    doc: ShapingDoc,
    draft: ShapingDoc,
}

impl Files {
    async fn read(run: &ShapingRun) -> Result<Self, ApiError> {
        let (Some(root), ShapingStatus::Active) = (&run.root_path, run.status) else {
            return Err(ApiError::conflict("the run is finished"));
        };
        if run.workspace_status == Some(WorkspaceStatus::Archiving) {
            return Err(ApiError::conflict("the run is being finished"));
        }
        Ok(Self {
            doc: read_doc_file(root).await,
            draft: read_session_file(root, PLAN_PATH).await,
        })
    }

    fn doc(&self) -> Option<&str> {
        self.doc.content.as_deref().filter(|d| !d.trim().is_empty())
    }

    /// `None` when there is no doc to build from.
    fn hash(&self) -> Option<String> {
        // As JSON, so text can't move from one file to the other unnoticed.
        let both = json!([self.doc()?, self.draft.content, self.draft.problem]);
        Some(crate::features::hex(&Sha256::digest(both.to_string())))
    }

    fn draft(&self) -> Result<PlanDraft, String> {
        if let Some(problem) = &self.draft.problem {
            return Err(format!("{PLAN_PATH} can't be read: {problem}"));
        }
        match &self.draft.content {
            Some(text) => {
                serde_json::from_str(text).map_err(|e| format!("{PLAN_PATH} isn't a plan: {e}"))
            }
            None => Ok(PlanDraft::default()),
        }
    }
}

/// A clone URL a plan may name.
struct PlanUrl {
    clone_url: String,
    /// `owner/name`, or `project/name` on Azure DevOps.
    name: String,
    /// The owner and name its clone folder is made from.
    folder: (String, String),
}

impl PlanUrl {
    fn parse(url: &str) -> Option<Self> {
        let url = url.trim();
        if let Some(parts) = GITHUB_REPO.captures(url) {
            let (owner, repo) = (&parts[2], &parts[3]);
            return (!matches!(repo, "." | "..")).then(|| Self {
                clone_url: format!("{}{owner}/{repo}.git", &parts[1]),
                name: format!("{owner}/{repo}"),
                folder: (owner.into(), repo.into()),
            });
        }
        AZURE_REPO.captures(url)?;
        // Azure's own clone button puts the organization in front of the host
        // as a user name.
        let clone_url = match url.strip_prefix("https://").and_then(|u| u.split_once('@')) {
            Some((_, rest)) => format!("https://{rest}"),
            None => url.to_string(),
        };
        let clone_url = clone_url.trim_end_matches('/').to_string();
        let RepoRemote::Azure { project, repo, .. } = parse_repo_remote(&clone_url)? else {
            return None;
        };
        let folder = parse_git_url(&clone_url)?;
        Some(Self {
            name: format!("{project}/{repo}"),
            folder: (folder.owner, folder.repo),
            clone_url,
        })
    }
}

pub async fn read_plan(state: &AppState, run: &ShapingRun) -> Result<PlanReview, ApiError> {
    let db = state.db.pool()?;
    let files = Files::read(run).await?;
    let (draft, draft_problem) = match files.draft() {
        Ok(draft) => (draft, None),
        Err(problem) => (PlanDraft::default(), Some(problem)),
    };
    let mut repos = Vec::new();
    let too_many = draft.repos.len() > MAX_REPOS;
    for mut plan in draft.repos {
        // A URL accepting would refuse stays as drafted, for the user to fix.
        let registered = match PlanUrl::parse(&plan.clone_url) {
            Some(url) => {
                plan.clone_url = url.clone_url;
                find_registered_repo(db, &plan.clone_url)
                    .await?
                    .map(|r| format!("{}/{}", r.owner, r.repo))
            }
            None => None,
        };
        repos.push(ReviewedRepo { plan, registered });
    }
    let title = if draft.title.trim().is_empty() {
        run.title.clone()
    } else {
        draft.title
    };
    let problem = match (&files.doc.problem, files.doc()) {
        (Some(problem), _) => Some(problem.clone()),
        (None, None) => Some("there is no requirements doc yet".into()),
        (None, Some(doc)) if doc.chars().count() > MAX_DESCRIPTION_BODY_CHARS => Some(too_long()),
        _ if too_many => Some(format!(
            "the plan names more than {MAX_REPOS} repos; drop some, or split the work"
        )),
        _ => draft_problem,
    };
    Ok(PlanReview {
        hash: files.hash(),
        doc: files.doc.content.clone(),
        title,
        repos,
        lines: line_choices(db, &current_lines(state)).await?,
        problem,
    })
}

async fn line_choices(db: &PgPool, lines: &[FactoryLine]) -> sqlx::Result<Vec<LineChoice>> {
    let mut choices = vec![LineChoice {
        id: DEFAULT_LINE_ID.into(),
        name: "Default".into(),
        repos: None,
    }];
    for line in lines {
        let repos = sqlx::query_scalar(
            "SELECT owner || '/' || repo FROM repos WHERE id = ANY($1) ORDER BY owner, repo",
        )
        .bind(&line.repos)
        .fetch_all(db)
        .await?;
        choices.push(LineChoice {
            id: line.id.clone(),
            name: line.name.clone(),
            repos: Some(repos),
        });
    }
    Ok(choices)
}

/// Azure DevOps repos of the same name in two projects are stored under the
/// same owner by their HTTPS URLs, and under their projects by their SSH ones.
const SHARED_FOLDER_FIX: &str = "give this one's SSH clone URL instead";

/// A repo of the accepted plan, checked before anything is registered.
struct CheckedRepo {
    clone_url: String,
    /// As [`PlanUrl::name`], for messages.
    name: String,
    /// Where its clone is, or will be.
    folder: PathBuf,
    criteria: Vec<String>,
    playbooks: serde_json::Value,
    existing: Option<Repo>,
}

/// Queues one run with a ticket per repo from the version the user reviewed,
/// registering the repos that are new.
pub async fn accept_plan(
    state: &AppState,
    run: &ShapingRun,
    input: AcceptPlan,
) -> Result<Vec<PlanBuild>, ApiError> {
    let db = state.db.pool()?;
    let files = Files::read(run).await?;
    let doc = files
        .doc()
        .ok_or_else(|| ApiError::conflict("there is no requirements doc to build from"))?;
    if files.hash().as_deref() != Some(input.hash.as_str()) {
        return Err(ApiError::conflict(
            "the session changed the plan while you were reviewing it; review it again",
        ));
    }
    if input.repos.is_empty() || input.repos.len() > MAX_REPOS {
        return Err(ApiError::bad_request(format!(
            "a plan needs 1 to {MAX_REPOS} repos"
        )));
    }
    if doc.chars().count() > MAX_DESCRIPTION_BODY_CHARS {
        return Err(ApiError::bad_request(too_long()));
    }
    // One live run per plan, however often it is accepted.
    let key = format!("shaping:{}", run.id);
    let copy = DescriptionCopy::checked(&input.title, doc, Some(&key)).map_err(refused)?;
    if is_building(&mut *db.acquire().await?, &key).await? {
        return Err(already_building());
    }
    let mut checked: Vec<CheckedRepo> = Vec::new();
    for (i, repo) in input.repos.into_iter().enumerate() {
        let repo = check_repo(state, db, i + 1, repo).await?;
        if checked
            .iter()
            .any(|c| c.name.eq_ignore_ascii_case(&repo.name))
        {
            return Err(ApiError::bad_request(format!(
                "{} is in the plan twice",
                repo.name
            )));
        }
        // Azure repos of the same name in two projects share one.
        if let Some(other) = checked.iter().find(|c| c.folder == repo.folder) {
            return Err(ApiError::bad_request(format!(
                "{} and {} would share one clone folder; {SHARED_FOLDER_FIX}",
                other.name, repo.name
            )));
        }
        // Before anything is registered, so a line that can't take one of the
        // repos leaves nothing behind.
        if input.line_id != DEFAULT_LINE_ID {
            let Some(existing) = &repo.existing else {
                return Err(ApiError::bad_request(format!(
                    "{} isn't registered yet, so only the Default line can build in it",
                    repo.name
                )));
            };
            line_for(state, &input.line_id, existing.id, None).map_err(refused)?;
        }
        checked.push(repo);
    }

    let mut ready = Vec::new();
    for repo in checked {
        let row = match repo.existing {
            Some(row) => row,
            None => register(state, db, &repo.clone_url, repo.playbooks).await?,
        };
        let private = repo_privacy(state, &row)
            .await
            .map_err(ApiError::internal)?;
        let (line, priority) = line_for(state, &input.line_id, row.id, None).map_err(refused)?;
        let ticket = NewTicket {
            repo_id: row.id,
            criteria: repo.criteria,
            repo_private: private,
        };
        ready.push((row, line, priority, ticket));
    }
    let mut ready = ready.into_iter();
    let Some((first, mut line, priority, ticket)) = ready.next() else {
        return Err(ApiError::internal("an accepted plan has no repos"));
    };
    let more: Vec<NewTicket> = ready.map(|(_, _, _, ticket)| ticket).collect();
    // The Default line is made for one repo; this run's snapshot takes them all.
    for ticket in &more {
        if !line.repos.contains(&ticket.repo_id) {
            line.repos.push(ticket.repo_id);
        }
    }

    let mut tx = db.begin().await?;
    lock_plan(&mut tx, run.id).await?;
    if is_building(&mut tx, &key).await? {
        return Err(already_building());
    }
    let new = NewRun {
        shaping_run_id: Some(run.id),
        accepted: Some(&ticket.criteria),
        more_tickets: &more,
        ..description_run(&line, &first, &copy, priority, ticket.repo_private)
    };
    if enqueue_in(&mut tx, &new).await?.is_none() {
        return Err(already_building());
    }
    tx.commit().await?;
    tick_soon(state);
    Ok(plan_builds(db, run.id).await?)
}

fn too_long() -> String {
    format!("the requirements doc is over {MAX_DESCRIPTION_BODY_CHARS} characters; shorten it")
}

fn already_building() -> ApiError {
    ApiError::conflict("this plan is already being built; wait for its run to end, or cancel it")
}

/// Holds off anything else that would start a run of this plan until the
/// transaction ends. Taken before any run's lock.
pub async fn lock_plan(conn: &mut PgConnection, shaping_run_id: Uuid) -> sqlx::Result<()> {
    sqlx::query("SELECT 1 FROM factory_shaping_runs WHERE id = $1 FOR UPDATE")
        .bind(shaping_run_id)
        .execute(conn)
        .await?;
    Ok(())
}

/// Whether the plan `key` names has a run that hasn't ended.
async fn is_building(conn: &mut PgConnection, key: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM factory_runs
         WHERE source_key = $1 AND status IN ('queued', 'building', 'pr_open'))",
    )
    .bind(key)
    .fetch_one(conn)
    .await
}

fn refused(e: QueueError) -> ApiError {
    match e {
        QueueError::Refused(why) | QueueError::AlreadyQueued(why) => ApiError::bad_request(why),
        QueueError::Internal(why) => ApiError::internal(why),
    }
}

async fn check_repo(
    state: &AppState,
    db: &PgPool,
    place: usize,
    repo: RepoPlan,
) -> Result<CheckedRepo, ApiError> {
    // The URL itself could hold a password, so the refusal names its place.
    let url = PlanUrl::parse(&repo.clone_url).ok_or_else(|| {
        ApiError::bad_request(format!(
            "repo {place}'s clone URL isn't a plain GitHub or Azure DevOps one, such as \
             https://github.com/owner/name or https://dev.azure.com/org/project/_git/name"
        ))
    })?;
    let PlanUrl {
        clone_url,
        name,
        folder: (owner, repo_name),
    } = url;
    let folder = primary_clone_path(state.workspaces.root(), &owner, &repo_name);
    // The rules refine's own criteria are held to.
    let criteria = RefineData::parse(&json!({
        "verdict": "complete",
        "criteria": repo.criteria,
    }))
    .map_err(|e| ApiError::bad_request(format!("{name}'s criteria: {e}")))?
    .criteria;
    let playbooks: PlaybookInput = serde_json::from_value(json!({
        "buildAndTest": repo.build_and_test,
        "tooling": repo.tooling,
    }))
    .map_err(|e| ApiError::bad_request(e.to_string()))?;
    playbooks
        .validate()
        .map_err(|e| ApiError::bad_request(format!("{name}: {e}")))?;
    let existing = find_registered_repo(db, &clone_url).await?;
    if existing.is_some() && normalize_playbooks(&playbooks) != json!({}) {
        return Err(ApiError::bad_request(format!(
            "{name} is already in Yarvis and keeps its own settings; clear its build notes here, \
             and change them in Settings if they need it"
        )));
    }
    if existing.is_none() {
        let taken: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM repos WHERE owner = $1 AND repo = $2)",
        )
        .bind(&owner)
        .bind(&repo_name)
        .fetch_one(db)
        .await?;
        if taken {
            return Err(ApiError::conflict(format!(
                "{name} would share one clone folder with a repo Yarvis already has; \
                 {SHARED_FOLDER_FIX}"
            )));
        }
        // A folder already there would be taken for this repo's clone.
        if folder_exists(&folder).await {
            return Err(ApiError::conflict(format!(
                "{name} would be cloned to {}, which already exists; move it, then try again",
                folder.display()
            )));
        }
        yarvis_git::remote_exists(state.workspaces.git(), &clone_url)
            .await
            .map_err(|e| {
                ApiError::bad_request(format!("{name} can't be reached with your git login: {e}"))
            })?;
    }
    Ok(CheckedRepo {
        clone_url,
        folder,
        name,
        criteria,
        playbooks: normalize_playbooks(&playbooks),
        existing,
    })
}

async fn folder_exists(path: &Path) -> bool {
    tokio::fs::symlink_metadata(path).await.is_ok()
}

async fn register(
    state: &AppState,
    db: &PgPool,
    clone_url: &str,
    playbooks: serde_json::Value,
) -> Result<Repo, ApiError> {
    create_repo(
        db,
        state.workspaces.root(),
        CreateRepoInput {
            clone_url: clone_url.to_string(),
            playbooks: Some(playbooks),
            ..CreateRepoInput::default()
        },
    )
    .await
    .map_err(|e| ApiError::bad_request(e.to_string()))
}
