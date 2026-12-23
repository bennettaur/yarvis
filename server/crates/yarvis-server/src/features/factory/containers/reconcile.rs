//! Keeps the machine's build containers in step with their runs. It runs in
//! the factory's tick, which one instance at a time holds the lease for,
//! and the first tick after a start covers what a crash left.
//!
//! A container whose run ended, whose workspace was archived, or that
//! belongs to no run is removed, after the builder's transcripts are copied
//! out. A container whose run is still in flight is kept, waiting on the
//! user or not, since its bridge and session live in the instance that made
//! it. The exception is an instance whose heartbeat ([`record_heartbeat`])
//! is older than [`ORPHAN_AFTER`]: its containers are taken as orphaned and
//! removed the same way, so a server that's gone for good doesn't leave
//! them running. Containers from another database are never touched.
//!
//! A known run's published ref in the snapshot repo goes with its
//! container. Transcript archives are kept.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use super::builder::{
    LABEL_DATABASE, LABEL_FACTORY, LABEL_INSTANCE, LABEL_RUN, container_name, copy_transcripts,
    database_id, remove, shown_stderr, sweep_partial_archives, transcript_archive,
};
use super::launch::{Seen, forget, keep_alive};
use super::runner::{Invocation, OutputFile, Pipes, Program};
use crate::AppState;
use crate::features::factory::pr_review::snapshot::{
    published_ref, run_git, snapshot_lock, snapshot_repo,
};
use crate::features::factory::store::{build_key_sql, has_ended, insert_event};

/// How long an instance may go unseen before its in-flight containers count
/// as orphaned. Long enough for a laptop that was shut for a night.
const ORPHAN_AFTER: chrono::Duration = chrono::Duration::hours(24);

/// Listing is read-only and quick, so a runtime that takes longer is hung.
const LIST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// The most `container list` may print. Each container takes a few KB of
/// JSON, so this is thousands of them.
const MAX_LIST_BYTES: u64 = 16 * 1024 * 1024;

/// A container `container list` showed.
#[derive(Debug)]
struct ListedContainer {
    name: String,
    labels: HashMap<String, String>,
    /// When the runtime made it, by the Mac's clock.
    created: Option<DateTime<Utc>>,
    /// Whether the runtime reports it running.
    running: bool,
}

impl ListedContainer {
    fn label(&self, key: &str) -> Option<&str> {
        self.labels.get(key).map(String::as_str)
    }

    /// The build its label names ([`FactoryRun::build_key`]).
    ///
    /// [`FactoryRun::build_key`]: crate::features::factory::store::FactoryRun::build_key
    fn build_key(&self) -> Option<Uuid> {
        self.label(LABEL_RUN)
            .and_then(|id| Uuid::parse_str(id).ok())
    }
}

/// Reads `container list --all --format json`.
fn parse_list(json: &str) -> Result<Vec<ListedContainer>, String> {
    let items: Vec<Value> =
        serde_json::from_str(json).map_err(|e| format!("couldn't read the container list: {e}"))?;
    Ok(items
        .iter()
        .filter_map(|item| {
            let config = item.get("configuration")?;
            let name = config.get("id")?.as_str()?.to_string();
            let labels = config
                .get("labels")
                .and_then(Value::as_object)
                .map(|labels| {
                    labels
                        .iter()
                        .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                        .collect()
                })
                .unwrap_or_default();
            let created = config
                .get("creationDate")
                .and_then(Value::as_str)
                .and_then(|date| DateTime::parse_from_rfc3339(date).ok())
                .map(|date| date.with_timezone(&Utc));
            let running = item
                .get("status")
                .and_then(|status| status.get("state"))
                .and_then(Value::as_str)
                == Some("running");
            Some(ListedContainer {
                name,
                labels,
                created,
                running,
            })
        })
        .collect())
}

/// What the reconcile knows of a container's ticket.
#[derive(Debug, Clone, sqlx::FromRow)]
struct TicketState {
    build: Uuid,
    run_id: Uuid,
    ticket_id: Uuid,
    repo_id: Uuid,
    status: String,
    /// Whether the ticket's build workspace is archived or being archived.
    archived: bool,
}

/// Why a container goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Removal {
    NoRun,
    Ended,
    Archived,
    /// Its instance hasn't been seen for [`ORPHAN_AFTER`].
    Orphaned,
}

impl Removal {
    fn reason(self) -> String {
        match self {
            Self::NoRun => "it belongs to no run".into(),
            Self::Ended => "its run ended".into(),
            Self::Archived => "its workspace was archived".into(),
            Self::Orphaned => format!(
                "the instance that made it hasn't been seen for {} hours",
                ORPHAN_AFTER.num_hours()
            ),
        }
    }
}

/// Why a container of `ticket`, labelled with `instance`, goes, as seen by
/// `own_instance`; `None` keeps it. `unseen_for` is how long since each
/// instance's heartbeat, and `age` the container's own.
fn removal_for(
    ticket: Option<&TicketState>,
    instance: Option<&str>,
    own_instance: &str,
    unseen_for: &HashMap<String, chrono::Duration>,
    age: Option<chrono::Duration>,
) -> Option<Removal> {
    let Some(ticket) = ticket else {
        return Some(Removal::NoRun);
    };
    if has_ended(&ticket.status) {
        return Some(Removal::Ended);
    }
    if ticket.archived {
        return Some(Removal::Archived);
    }
    if instance == Some(own_instance) {
        return None;
    }
    // An instance that was seen counts as gone once it went quiet for a day.
    // One never seen (its first heartbeat not written yet, or no instance
    // label) gets a day from when its container was made; with no date
    // either, the container stays.
    let quiet = match instance.and_then(|i| unseen_for.get(i)) {
        Some(unseen) => *unseen,
        None => age?,
    };
    (quiet > ORPHAN_AFTER).then_some(Removal::Orphaned)
}

/// Records that this instance is running, on this database. Every instance
/// writes it each minute, lease or not.
pub async fn record_heartbeat(state: &AppState) -> Result<(), String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    sqlx::query(
        "INSERT INTO factory_instance_heartbeats (instance, database_id, last_seen)
         SELECT $1, id, now() FROM factory_database_id
         ON CONFLICT (instance, database_id) DO UPDATE SET last_seen = EXCLUDED.last_seen",
    )
    .bind(&state.instance.name)
    .execute(db)
    .await
    .map(|_| ())
    .map_err(|e| e.to_string())
}

/// The build containers on this machine that carry this database's id.
async fn list_ours(state: &AppState, database: &str) -> Result<Vec<ListedContainer>, String> {
    // To a file: the runner keeps only the tail of what it captures, and a
    // cut list doesn't parse.
    let folder = tempfile::tempdir().map_err(|e| format!("couldn't make a temp folder: {e}"))?;
    let path = folder.path().join("list.json");
    let out = state
        .factory_containers
        .runner()
        .run_piped(
            Invocation {
                program: Program::Container,
                args: ["list", "--all", "--format", "json"]
                    .map(String::from)
                    .to_vec(),
                cwd: None,
                timeout: LIST_TIMEOUT,
            },
            Pipes {
                stdin: None,
                stdout: Some(OutputFile {
                    path: path.clone(),
                    max_bytes: MAX_LIST_BYTES,
                }),
            },
        )
        .await?;
    if !out.success {
        return Err(format!(
            "couldn't list the containers: {}",
            shown_stderr(&out.stderr)
        ));
    }
    let json = std::fs::read_to_string(&path)
        .map_err(|e| format!("couldn't read the container list: {e}"))?;
    Ok(parse_list(&json)?
        .into_iter()
        .filter(|c| {
            c.label(LABEL_FACTORY) == Some("1") && c.label(LABEL_DATABASE) == Some(database)
        })
        .collect())
}

/// The tickets `builds` name, by build key.
async fn load_tickets(db: &PgPool, builds: &[Uuid]) -> Result<HashMap<Uuid, TicketState>, String> {
    let rows: Vec<TicketState> = sqlx::query_as(concat!(
        "SELECT ",
        build_key_sql!(),
        " AS build, t.run_id, t.id AS ticket_id, t.repo_id, t.status,
                COALESCE(w.status IN ('archiving', 'archived'), false) AS archived
         FROM factory_tickets t LEFT JOIN workspaces w ON w.id = t.workspace_id
         WHERE (t.run_id = ANY($1) AND t.position = 0)
            OR (t.id = ANY($1) AND t.position > 0)"
    ))
    .bind(builds)
    .fetch_all(db)
    .await
    .map_err(|e| e.to_string())?;
    Ok(rows.into_iter().map(|t| (t.build, t)).collect())
}

/// How long since each instance's heartbeat, and the time now, both by the
/// database's clock, which every instance writes its heartbeat with.
async fn load_heartbeats(
    db: &PgPool,
) -> Result<(HashMap<String, chrono::Duration>, DateTime<Utc>), String> {
    let rows: Vec<(String, f64)> = sqlx::query_as(
        "SELECT h.instance, EXTRACT(EPOCH FROM now() - h.last_seen)::float8
         FROM factory_instance_heartbeats h
         JOIN factory_database_id d ON d.id = h.database_id",
    )
    .fetch_all(db)
    .await
    .map_err(|e| e.to_string())?;
    let now: DateTime<Utc> = sqlx::query_scalar("SELECT now()")
        .fetch_one(db)
        .await
        .map_err(|e| e.to_string())?;
    let unseen = rows
        .into_iter()
        .map(|(instance, secs)| {
            (
                instance,
                chrono::Duration::milliseconds((secs * 1000.0) as i64),
            )
        })
        .collect();
    Ok((unseen, now))
}

/// Deletes a build's published ref from the snapshot repo. A publish
/// fetches it again before reading it, so dropping it early costs a fetch.
async fn forget_published(state: &AppState, repo_id: Uuid, build: Uuid) -> Result<(), String> {
    let snapshot = snapshot_repo(state, repo_id);
    if !snapshot.join(".git").is_dir() {
        return Ok(());
    }
    let _lock = state
        .workspaces
        .repo_locks()
        .lock(&snapshot_lock(repo_id))
        .await;
    run_git(
        state.workspaces.git(),
        &snapshot,
        &["update-ref", "-d", &published_ref(build)],
        None,
    )
    .await
    .map(|_| ())
}

/// What the listing shows of each build's container. Only a container named
/// for its build counts as that build's, so a label can't make another
/// container stand in for it.
fn seen_of(containers: &[ListedContainer]) -> HashMap<Uuid, Seen> {
    containers
        .iter()
        .filter_map(|c| {
            let build = c.build_key().filter(|id| c.name == container_name(*id))?;
            Some((
                build,
                if c.running {
                    Seen::Running
                } else {
                    Seen::Stopped
                },
            ))
        })
        .collect()
}

/// What the machine's container listing shows of each build's container now.
pub(super) async fn seen_containers(
    state: &AppState,
    db: &PgPool,
) -> Result<HashMap<Uuid, Seen>, String> {
    let database = database_id(db).await?;
    Ok(seen_of(&list_ours(state, &database).await?))
}

/// Brings the machine's build containers in step with their runs. Returns
/// how many it removed.
pub async fn reconcile(state: &AppState, db: &PgPool) -> Result<usize, String> {
    // A database that never built in a container has nothing to look for,
    // and most machines have no `container` to ask.
    let ever_built_in_container: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM factory_tickets WHERE builder_isolation = 'container')",
    )
    .fetch_one(db)
    .await
    .map_err(|e| e.to_string())?;
    if !ever_built_in_container {
        return Ok(0);
    }
    sweep_partial_archives(state);
    let database = database_id(db).await?;
    let containers = list_ours(state, &database).await?;
    let seen = seen_of(&containers);
    if let Err(e) = keep_alive(state, db, &seen).await {
        tracing::warn!("[factory] couldn't check the container builds: {e}");
    }
    if containers.is_empty() {
        return Ok(0);
    }
    let builds: Vec<Uuid> = containers
        .iter()
        .filter_map(ListedContainer::build_key)
        .collect();
    let tickets = load_tickets(db, &builds).await?;
    let (unseen_for, now) = load_heartbeats(db).await?;
    let own_instance = state.instance.name.as_str();
    let runner = state.factory_containers.runner();
    let mut removed = 0;
    for container in containers {
        let build = container.build_key();
        let ticket = build.and_then(|id| tickets.get(&id));
        let instance = container.label(LABEL_INSTANCE);
        let age = container.created.map(|created| now - created);
        let Some(removal) = removal_for(ticket, instance, own_instance, &unseen_for, age) else {
            continue;
        };
        let reason = removal.reason();
        if removal == Removal::Orphaned {
            tracing::warn!(
                "[factory] removing build container {}: {reason}",
                container.name
            );
        } else {
            tracing::info!(
                "[factory] removing build container {}: {reason}",
                container.name
            );
        }
        // Transcripts are kept for a known build only, and only from the
        // container named for it, so a label can't point the copy at
        // another build's archive. One copy is enough: a container whose
        // removal keeps failing isn't copied every minute.
        let keeps_transcripts = ticket.filter(|t| {
            container.name == container_name(t.build)
                && !transcript_archive(state, t.build).exists()
        });
        if let Some(t) = keeps_transcripts
            && let Err(e) = copy_transcripts(state, runner, t.build).await
        {
            tracing::warn!("[factory] {e}");
            let _ = insert_event(
                db,
                t.run_id,
                Some(t.ticket_id),
                "transcripts_not_kept",
                Some(&e),
            )
            .await;
        }
        if let Some(build) = build {
            forget(state, build).await;
        }
        match remove(runner, &container.name).await {
            Ok(()) => removed += 1,
            Err(e) => tracing::warn!("[factory] {e}"),
        }
        if let Some(t) = ticket
            && let Err(e) = forget_published(state, t.repo_id, t.build).await
        {
            tracing::warn!(
                "[factory] couldn't drop build {}'s published ref: {e}",
                t.build
            );
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn running(status: &str) -> TicketState {
        TicketState {
            build: Uuid::nil(),
            run_id: Uuid::nil(),
            ticket_id: Uuid::nil(),
            repo_id: Uuid::nil(),
            status: status.into(),
            archived: false,
        }
    }

    #[test]
    fn the_list_keeps_each_containers_name_and_labels() {
        let json = r#"[{"configuration":{"id":"yarvis-run-1","labels":{"yarvis.factory":"1","n":2}}},
                       {"status":{}}]"#;
        let listed = parse_list(json).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "yarvis-run-1");
        assert_eq!(listed[0].labels.len(), 1);
    }

    #[test]
    fn a_container_goes_with_its_run_or_its_workspace() {
        let seen = HashMap::new();
        let now = None;
        assert_eq!(
            removal_for(None, Some("main"), "main", &seen, now),
            Some(Removal::NoRun)
        );
        for ended in ["merged", "closed", "handed_off", "failed", "cancelled"] {
            assert_eq!(
                removal_for(Some(&running(ended)), Some("main"), "main", &seen, now),
                Some(Removal::Ended),
                "{ended}"
            );
        }
        let archived = TicketState {
            archived: true,
            ..running("build")
        };
        assert_eq!(
            removal_for(Some(&archived), Some("main"), "main", &seen, now),
            Some(Removal::Archived)
        );
        assert_eq!(
            removal_for(Some(&running("build")), Some("main"), "main", &seen, now),
            None
        );
        assert_eq!(
            removal_for(Some(&running("pr_open")), Some("main"), "main", &seen, now),
            None
        );
    }

    #[test]
    fn another_instances_container_goes_only_once_that_instance_is_gone_a_day() {
        let hours = chrono::Duration::hours;
        let mut seen = HashMap::new();
        seen.insert("dev".to_string(), hours(23));
        seen.insert("old".to_string(), hours(25));
        let run = running("build");
        let young = Some(hours(1));
        let old = Some(hours(30));
        assert_eq!(
            removal_for(Some(&run), Some("dev"), "main", &seen, old),
            None
        );
        assert_eq!(
            removal_for(Some(&run), Some("old"), "main", &seen, young),
            Some(Removal::Orphaned)
        );
        // Never seen: the container's own age decides, and with none it stays.
        assert_eq!(
            removal_for(Some(&run), Some("never"), "main", &seen, young),
            None
        );
        assert_eq!(
            removal_for(Some(&run), Some("never"), "main", &seen, old),
            Some(Removal::Orphaned)
        );
        assert_eq!(
            removal_for(Some(&run), Some("never"), "main", &seen, None),
            None
        );
        assert_eq!(removal_for(Some(&run), None, "main", &seen, young), None);
        assert_eq!(
            removal_for(Some(&run), None, "main", &seen, old),
            Some(Removal::Orphaned)
        );
    }

    #[test]
    fn the_list_reads_when_each_container_was_made() {
        let json = r#"[{"configuration":{"id":"a","creationDate":"2026-12-18T18:11:17Z"}},
                       {"configuration":{"id":"b","creationDate":"yesterday"}}]"#;
        let listed = parse_list(json).unwrap();
        assert_eq!(
            listed[0].created.map(|c| c.to_rfc3339()),
            Some("2026-12-18T18:11:17+00:00".to_string())
        );
        assert_eq!(listed[1].created, None);
    }
}
