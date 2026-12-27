//! Files a run's tickets as items in its line's tracker, GitHub issues or
//! Azure Boards work items, and keeps them in step: each gets a link to its
//! PR, and is closed when the PR merges.
//!
//! The factory builds from its own tickets and never reads these back, so a
//! tracker that is down or set up wrong holds nothing up. Filing and linking
//! are each tried once per ticket, since a write whose reply was lost may still
//! have worked and a second try would repeat it.
//!
//! [`sync`] runs as a job, whose lease keeps two from running at once.

use sqlx::PgPool;
use uuid::Uuid;
use yarvis_forge::azure_boards::types::BoardsStateCategory;
use yarvis_forge::azure_boards::{AzureBoardsClient, NewWorkItem};
use yarvis_forge::github::{GithubClient, IssueUpdate};

use super::app_identity::publish::{fenced, pr_title};
use super::created_issues::{IssueOrigin, record_created_issue, record_pending_create};
use super::forge::is_azure;
use super::publish_scan::{HeldSecrets, scan};
use super::store::{FactoryRun, get_ticket_run, record_event, record_ticket_event};
use crate::AppState;
use crate::factory_lines::Tracker;
use crate::features::issues::clients::TrackerCredentials;

/// How long after a ticket or run last moved Yarvis keeps trying to link or
/// close its item. Past that, the user's tracker is left as it is.
const RETRY_FOR: &str = "1 hour";

const GITHUB: &str = "github";
const AZURE_BOARDS: &str = "azureBoards";

/// The state a finished work item goes to, in order of preference: Azure
/// counts "Removed" as done too.
const FINISHED_STATES: [&str; 3] = ["Closed", "Done", "Completed"];

/// The clients of the trackers the user has set up.
struct Clients {
    github: Option<GithubClient>,
    boards: Option<AzureBoardsClient>,
}

impl Clients {
    async fn read(state: &AppState) -> Result<Self, String> {
        let credentials = TrackerCredentials::read(state)
            .await
            .map_err(|_| "couldn't read the trackers' credentials".to_string())?;
        Ok(Self {
            github: credentials.github(state),
            boards: credentials.boards(state).ok(),
        })
    }

    fn github(&self) -> Result<&GithubClient, String> {
        self.github
            .as_ref()
            .ok_or_else(|| "GitHub isn't connected".into())
    }

    fn boards(&self) -> Result<&AzureBoardsClient, String> {
        self.boards
            .as_ref()
            .ok_or_else(|| "Azure DevOps isn't set up in Settings".into())
    }
}

struct Filed {
    kind: &'static str,
    number: i64,
    url: String,
}

/// An item to link or close, with what that takes.
#[derive(sqlx::FromRow)]
struct TrackedTicket {
    id: Uuid,
    tracker_kind: String,
    tracker_number: i64,
    owner: String,
    repo: String,
    pr_url: Option<String>,
}

/// Files, links and closes whatever is due. Returns how many items it wrote to
/// or tried to.
pub async fn sync(state: &AppState) -> Result<usize, String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let text = |e: sqlx::Error| e.to_string();
    let to_file = tickets_to_file(db).await.map_err(text)?;
    let to_link = tracked(db, "a.pr_url IS NOT NULL AND a.tracker_linked_at IS NULL")
        .await
        .map_err(text)?;
    let to_close = tracked(db, "a.status = 'merged' AND a.tracker_closed_at IS NULL")
        .await
        .map_err(text)?;
    let parents = parents_to_close(db).await.map_err(text)?;
    let due = to_file.len() + to_link.len() + to_close.len() + parents.len();
    if due == 0 {
        return Ok(0);
    }

    let clients = Clients::read(state).await?;
    for ticket in to_file {
        file_ticket(state, db, &clients, ticket)
            .await
            .map_err(text)?;
    }
    for item in to_link {
        mark(db, "tracker_linked_at", item.id).await.map_err(text)?;
        if let Err(e) = link(&clients, &item).await {
            tracing::warn!("[factory] couldn't link a tracker item to its PR: {e}");
        }
    }
    for item in to_close {
        match close(&clients, &item).await {
            Ok(()) => mark(db, "tracker_closed_at", item.id).await.map_err(text)?,
            Err(e) => tracing::warn!("[factory] couldn't close a tracker item: {e}"),
        }
    }
    for (run, parent) in parents {
        let closed = match clients.boards() {
            Ok(boards) => finish_work_item(boards, parent).await,
            Err(e) => Err(e),
        };
        match closed {
            Ok(()) => {
                sqlx::query(
                    "UPDATE factory_runs SET tracker_parent_closed_at = now() WHERE id = $1",
                )
                .bind(run)
                .execute(db)
                .await
                .map_err(text)?;
            }
            Err(e) => tracing::warn!("[factory] couldn't close a run's tracker item: {e}"),
        }
    }
    Ok(due)
}

/// Tickets past planning on a line with a tracker, not tried yet. A run that
/// builds one issue in one PR has that issue already.
async fn tickets_to_file(db: &PgPool) -> sqlx::Result<Vec<Uuid>> {
    sqlx::query_scalar(
        "SELECT a.id FROM factory_tickets a JOIN factory_runs f ON f.id = a.run_id
         WHERE jsonb_typeof(f.line_config -> 'tracker') = 'object'
           AND a.tracker_tried_at IS NULL AND a.replaced_at IS NULL
           AND a.status IN ('build_queued', 'build', 'pr_review', 'pr_open')
           AND (f.source_kind <> 'github_issue'
                OR (SELECT COUNT(*) FROM factory_tickets o
                    WHERE o.run_id = f.id AND o.replaced_at IS NULL) > 1)
         ORDER BY f.created_at, a.position",
    )
    .fetch_all(db)
    .await
}

/// Filed tickets that match `due`, a condition on `factory_tickets a`, and
/// moved lately.
async fn tracked(db: &PgPool, due: &'static str) -> sqlx::Result<Vec<TrackedTicket>> {
    let query = format!(
        "SELECT a.id, a.tracker_kind, a.tracker_number, r.owner, r.repo, a.pr_url
         FROM factory_tickets a JOIN repos r ON r.id = a.repo_id
         WHERE a.tracker_number IS NOT NULL AND a.replaced_at IS NULL
           AND a.status_changed_at > now() - $1::interval AND {due}"
    );
    sqlx::query_as(sqlx::AssertSqlSafe(query))
        .bind(RETRY_FOR)
        .fetch_all(db)
        .await
}

async fn parents_to_close(db: &PgPool) -> sqlx::Result<Vec<(Uuid, i64)>> {
    sqlx::query_as(
        "SELECT id, tracker_parent FROM factory_runs
         WHERE status = 'merged' AND tracker_parent IS NOT NULL
           AND tracker_parent_closed_at IS NULL AND finished_at > now() - $1::interval",
    )
    .bind(RETRY_FOR)
    .fetch_all(db)
    .await
}

async fn mark(db: &PgPool, column: &'static str, ticket: Uuid) -> sqlx::Result<()> {
    let query = format!("UPDATE factory_tickets SET {column} = now() WHERE id = $1");
    sqlx::query(sqlx::AssertSqlSafe(query))
        .bind(ticket)
        .execute(db)
        .await?;
    Ok(())
}

/// Files one ticket, if this caller is the first to try.
async fn file_ticket(
    state: &AppState,
    db: &PgPool,
    clients: &Clients,
    ticket: Uuid,
) -> sqlx::Result<()> {
    let claimed = sqlx::query(
        "UPDATE factory_tickets SET tracker_tried_at = now()
         WHERE id = $1 AND tracker_tried_at IS NULL",
    )
    .bind(ticket)
    .execute(db)
    .await?
    .rows_affected()
        == 1;
    if !claimed {
        return Ok(());
    }
    let Some(run) = get_ticket_run(db, ticket).await? else {
        return Ok(());
    };
    let Some(tracker) = run.line().and_then(|line| line.tracker) else {
        return Ok(());
    };
    let filed = match HeldSecrets::read(state, &run).await {
        Ok(held) => file_in(db, clients, &run, tracker, &held).await,
        Err(e) => Err(e),
    };
    match filed {
        Ok(filed) => {
            sqlx::query(
                "UPDATE factory_tickets
                 SET tracker_kind = $2, tracker_number = $3, tracker_url = $4, updated_at = now()
                 WHERE id = $1",
            )
            .bind(ticket)
            .bind(filed.kind)
            .bind(filed.number)
            .bind(&filed.url)
            .execute(db)
            .await?;
            record_ticket_event(db, &run, "tracker_filed", Some(&filed.url)).await
        }
        Err(e) => {
            tracing::warn!("[factory] couldn't file a ticket in its tracker: {e}");
            record_ticket_event(db, &run, "tracker_failed", Some(&e)).await
        }
    }
}

async fn file_in(
    db: &PgPool,
    clients: &Clients,
    run: &FactoryRun,
    tracker: Tracker,
    held: &HeldSecrets,
) -> Result<Filed, String> {
    match tracker {
        Tracker::Github => file_github(db, clients, run, held).await,
        Tracker::AzureBoards {
            project,
            item_type,
            area_path,
        } => {
            let target = BoardsTarget {
                project,
                item_type,
                area_path,
            };
            file_boards(db, clients, run, &target, held).await
        }
    }
}

/// Refuses text holding a credential, as every other factory publish does.
fn check(title: &str, text: &str, held: &HeldSecrets) -> Result<(), String> {
    [("the item's title", title), ("the item's text", text)]
        .into_iter()
        .find_map(|(place, text)| scan(place, text.as_bytes(), held))
        .map_or(Ok(()), |finding| Err(finding.message()))
}

async fn file_github(
    db: &PgPool,
    clients: &Clients,
    run: &FactoryRun,
    held: &HeldSecrets,
) -> Result<Filed, String> {
    if is_azure(&run.ticket.repo_clone_url) {
        return Err(
            "the repo is in Azure DevOps, which has no GitHub issues; set the line to file in Azure Boards"
                .into(),
        );
    }
    let github = clients.github()?;
    let (owner, repo) = (&run.ticket.repo_owner, &run.ticket.repo_name);
    let title = ticket_title(run);
    // A public repo's issue holds no more than its PR will. The rest may
    // describe the run's private repos or carry the user's own note.
    let private: Option<bool> =
        sqlx::query_scalar("SELECT repo_private FROM factory_tickets WHERE id = $1")
            .bind(run.ticket.id)
            .fetch_one(db)
            .await
            .map_err(|e| e.to_string())?;
    let text = if private == Some(true) {
        ticket_text(run)
    } else {
        criteria_text(run)
    };
    check(&title, &text, held)?;
    let mut body = String::new();
    // Naming an issue of another repo would tell this one's readers about it.
    if let Some(number) = run
        .source_number
        .filter(|_| run.repo_id == run.ticket.repo_id)
    {
        body = format!("Part of #{number}.\n\n");
    }
    body.push_str(&format!(
        "Filed by the Yarvis factory, which is building it.\n\n{}",
        fenced(&text)
    ));

    // Before the create, so a feeder never takes the issue for the user's own
    // and builds it a second time.
    let origin = IssueOrigin::Factory;
    let github_id = github.repo_database_id(owner, repo).await.ok().flatten();
    let pending = record_pending_create(db, run.ticket.repo_id, github_id, origin, &title)
        .await
        .map_err(|e| e.to_string())?;
    let issue = github
        .create_issue(owner, repo, &title, Some(&body))
        .await
        .map_err(|e| e.to_string())?;
    let number: i64 = issue
        .external_id
        .parse()
        .map_err(|_| "GitHub returned an issue with no number".to_string())?;
    record_created_issue(db, run.ticket.repo_id, github_id, number, origin, pending)
        .await
        .map_err(|e| e.to_string())?;
    Ok(Filed {
        kind: GITHUB,
        number,
        url: issue.url,
    })
}

struct BoardsTarget {
    project: String,
    item_type: String,
    area_path: Option<String>,
}

async fn file_boards(
    db: &PgPool,
    clients: &Clients,
    run: &FactoryRun,
    target: &BoardsTarget,
    held: &HeldSecrets,
) -> Result<Filed, String> {
    let boards = clients.boards()?;
    let (title, text) = (ticket_title(run), ticket_text(run));
    check(&title, &text, held)?;
    let parent = if run.has_many_tickets() {
        parent_item(db, boards, run, target, held)
            .await
            .map_err(|e| e.to_string())?
    } else {
        None
    };
    let item = NewWorkItem {
        title,
        description: Some(text),
        area_path: target.area_path.clone(),
        parent,
        ..NewWorkItem::default()
    };
    create_item(boards, target, &item).await
}

async fn create_item(
    boards: &AzureBoardsClient,
    target: &BoardsTarget,
    item: &NewWorkItem,
) -> Result<Filed, String> {
    let created = boards
        .create_work_item(&target.project, &target.item_type, item)
        .await
        .map_err(|e| e.to_string())?;
    Ok(Filed {
        kind: AZURE_BOARDS,
        number: created
            .external_id
            .parse()
            .map_err(|_| "Azure returned a work item with no id".to_string())?,
        url: created.url,
    })
}

/// The run's own work item, filed by the first of its tickets to need it.
/// `None` when that failed: the tickets are then filed without a parent.
async fn parent_item(
    db: &PgPool,
    boards: &AzureBoardsClient,
    run: &FactoryRun,
    target: &BoardsTarget,
    held: &HeldSecrets,
) -> sqlx::Result<Option<i64>> {
    let first = sqlx::query(
        "UPDATE factory_runs SET tracker_parent_tried_at = now()
         WHERE id = $1 AND tracker_parent_tried_at IS NULL",
    )
    .bind(run.id)
    .execute(db)
    .await?
    .rows_affected()
        == 1;
    if !first {
        return sqlx::query_scalar("SELECT tracker_parent FROM factory_runs WHERE id = $1")
            .bind(run.id)
            .fetch_one(db)
            .await;
    }
    let item = NewWorkItem {
        title: run.source_title.clone(),
        description: Some(run.source_body.clone()),
        area_path: target.area_path.clone(),
        ..NewWorkItem::default()
    };
    let created = match check(&run.source_title, &run.source_body, held) {
        Ok(()) => create_item(boards, target, &item).await,
        Err(e) => Err(e),
    };
    match created {
        Ok(filed) => {
            sqlx::query("UPDATE factory_runs SET tracker_parent = $2 WHERE id = $1")
                .bind(run.id)
                .bind(filed.number)
                .execute(db)
                .await?;
            Ok(Some(filed.number))
        }
        Err(e) => {
            tracing::warn!("[factory] couldn't file a run's parent item: {e}");
            record_event(db, run.id, "tracker_failed", Some(&e)).await?;
            Ok(None)
        }
    }
}

/// The ticket's title, with its repo when the plan's title is all it has and
/// the run's other tickets share it.
fn ticket_title(run: &FactoryRun) -> String {
    let title = pr_title(run);
    if run.ticket.title.is_none() && run.has_many_tickets() {
        return format!("{title} ({})", run.ticket.repo_name);
    }
    title
}

/// What the ticket covers and its criteria, as plain text.
fn ticket_text(run: &FactoryRun) -> String {
    let about = match &run.ticket.scope {
        Some(scope) => scope,
        None if run.has_many_tickets() => "",
        None => &run.source_body,
    };
    format!("{}\n\n{}", about.trim_end(), criteria_text(run))
        .trim()
        .to_string()
}

fn criteria_text(run: &FactoryRun) -> String {
    let criteria: String = (1..)
        .zip(run.criteria())
        .map(|(n, c)| format!("\n{n}. {c}"))
        .collect();
    if criteria.is_empty() {
        return String::new();
    }
    format!("Acceptance criteria:{criteria}")
}

async fn link(clients: &Clients, item: &TrackedTicket) -> Result<(), String> {
    let Some(pr_url) = &item.pr_url else {
        return Ok(());
    };
    if item.tracker_kind == GITHUB {
        clients
            .github()?
            .add_issue_comment(
                &item.owner,
                &item.repo,
                item.tracker_number,
                &format!("Built in {pr_url}."),
            )
            .await
            .map_err(|e| e.to_string())
    } else {
        clients
            .boards()?
            .add_hyperlink(item.tracker_number, pr_url, "Pull request")
            .await
            .map_err(|e| e.to_string())
    }
}

async fn close(clients: &Clients, item: &TrackedTicket) -> Result<(), String> {
    if item.tracker_kind != GITHUB {
        return finish_work_item(clients.boards()?, item.tracker_number).await;
    }
    let closed = IssueUpdate {
        state: Some("closed".into()),
        ..IssueUpdate::default()
    };
    clients
        .github()?
        .update_issue(&item.owner, &item.repo, item.tracker_number, &closed)
        .await
        .map_err(|e| e.to_string())
}

/// Moves a work item to its type's finished state, unless it is in one.
async fn finish_work_item(boards: &AzureBoardsClient, id: i64) -> Result<(), String> {
    let info = boards.state_info(id).await.map_err(|e| e.to_string())?;
    let done = |name: &str| {
        info.states
            .iter()
            .any(|s| s.name == name && s.category == BoardsStateCategory::Done)
    };
    if done(&info.state) {
        return Ok(());
    }
    let finished = FINISHED_STATES
        .into_iter()
        .find(|name| done(name))
        .ok_or("its type has no finished state Yarvis knows")?;
    boards
        .set_state(id, finished)
        .await
        .map_err(|e| e.to_string())
}
