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
    database_id, remove, shown_stderr, transcript_archive,
};
use super::runner::{Invocation, Program};
use crate::AppState;
use crate::features::factory::pr_review::snapshot::{
    published_ref, run_git, snapshot_lock, snapshot_repo,
};
use crate::features::factory::store::record_event;

/// How long an instance may go unseen before its in-flight containers count
/// as orphaned. Long enough for a laptop that was shut for a night.
const ORPHAN_AFTER: chrono::Duration = chrono::Duration::hours(24);

/// Listing is read-only and quick, so a runtime that takes longer is hung.
const LIST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// A container `container list` showed.
#[derive(Debug)]
struct ListedContainer {
    name: String,
    labels: HashMap<String, String>,
}

impl ListedContainer {
    fn label(&self, key: &str) -> Option<&str> {
        self.labels.get(key).map(String::as_str)
    }

    /// The run its label names, when the label is a run id.
    fn run_id(&self) -> Option<Uuid> {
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
            Some(ListedContainer { name, labels })
        })
        .collect())
}

/// What the reconcile knows of a container's run.
#[derive(Debug, Clone)]
struct RunState {
    repo_id: Uuid,
    status: String,
    /// Whether the run's build workspace is archived or being archived.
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

/// Whether a run in `status` can still need its builder.
fn in_flight(status: &str) -> bool {
    matches!(status, "queued" | "building" | "pr_open")
}

/// Why a container of `run`, labelled with `instance`, goes, as seen by
/// `own_instance` at `now`; `None` keeps it. `last_seen` is each instance's
/// heartbeat.
fn removal_for(
    run: Option<&RunState>,
    instance: Option<&str>,
    own_instance: &str,
    last_seen: &HashMap<String, DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Option<Removal> {
    let Some(run) = run else {
        return Some(Removal::NoRun);
    };
    if !in_flight(&run.status) {
        return Some(Removal::Ended);
    }
    if run.archived {
        return Some(Removal::Archived);
    }
    let alive = match instance {
        Some(instance) if instance == own_instance => true,
        Some(instance) => last_seen
            .get(instance)
            .is_some_and(|seen| now - *seen < ORPHAN_AFTER),
        None => false,
    };
    (!alive).then_some(Removal::Orphaned)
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
    let out = state
        .factory_containers
        .runner()
        .run(Invocation {
            program: Program::Container,
            args: ["list", "--all", "--format", "json"]
                .map(String::from)
                .to_vec(),
            cwd: None,
            timeout: LIST_TIMEOUT,
        })
        .await?;
    if !out.success {
        return Err(format!(
            "couldn't list the containers: {}",
            shown_stderr(&out.stderr)
        ));
    }
    Ok(parse_list(&out.stdout)?
        .into_iter()
        .filter(|c| {
            c.label(LABEL_FACTORY) == Some("1") && c.label(LABEL_DATABASE) == Some(database)
        })
        .collect())
}

async fn load_runs(db: &PgPool, run_ids: &[Uuid]) -> Result<HashMap<Uuid, RunState>, String> {
    let rows: Vec<(Uuid, Uuid, String, bool)> = sqlx::query_as(
        "SELECT r.id, r.repo_id, r.status, COALESCE(w.status IN ('archiving', 'archived'), false)
         FROM factory_runs r LEFT JOIN workspaces w ON w.id = r.workspace_id
         WHERE r.id = ANY($1)",
    )
    .bind(run_ids)
    .fetch_all(db)
    .await
    .map_err(|e| e.to_string())?;
    Ok(rows
        .into_iter()
        .map(|(id, repo_id, status, archived)| {
            (
                id,
                RunState {
                    repo_id,
                    status,
                    archived,
                },
            )
        })
        .collect())
}

async fn load_heartbeats(db: &PgPool) -> Result<HashMap<String, DateTime<Utc>>, String> {
    let rows: Vec<(String, DateTime<Utc>)> = sqlx::query_as(
        "SELECT h.instance, h.last_seen FROM factory_instance_heartbeats h
         JOIN factory_database_id d ON d.id = h.database_id",
    )
    .fetch_all(db)
    .await
    .map_err(|e| e.to_string())?;
    Ok(rows.into_iter().collect())
}

/// Deletes run `run_id`'s published ref from the snapshot repo. A publish
/// fetches it again before reading it, so dropping it early costs a fetch.
async fn forget_published(state: &AppState, repo_id: Uuid, run_id: Uuid) -> Result<(), String> {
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
        &["update-ref", "-d", &published_ref(run_id)],
        None,
    )
    .await
    .map(|_| ())
}

/// Brings the machine's build containers in step with their runs. Returns
/// how many it removed.
pub async fn reconcile(state: &AppState, db: &PgPool) -> Result<usize, String> {
    // A database that never built in a container has nothing to look for,
    // and most machines have no `container` to ask.
    let ever_built_in_container: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM factory_runs WHERE builder_isolation = 'container')",
    )
    .fetch_one(db)
    .await
    .map_err(|e| e.to_string())?;
    if !ever_built_in_container {
        return Ok(0);
    }
    let database = database_id(db).await?;
    let containers = list_ours(state, &database).await?;
    if containers.is_empty() {
        return Ok(0);
    }
    let run_ids: Vec<Uuid> = containers
        .iter()
        .filter_map(ListedContainer::run_id)
        .collect();
    let runs = load_runs(db, &run_ids).await?;
    let last_seen = load_heartbeats(db).await?;
    let own_instance = state.instance.name.as_str();
    let now = Utc::now();
    let runner = state.factory_containers.runner();
    let mut removed = 0;
    for container in containers {
        let run_id = container.run_id();
        let run = run_id.and_then(|id| runs.get(&id));
        let instance = container.label(LABEL_INSTANCE);
        let Some(removal) = removal_for(run, instance, own_instance, &last_seen, now) else {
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
        // Transcripts are kept for a known run only, and only from the
        // container named for it, so a label can't point the copy at
        // another run's archive. One copy is enough: a container whose
        // removal keeps failing isn't copied every minute.
        let keeps_transcripts = run_id.filter(|id| {
            run.is_some()
                && container.name == container_name(*id)
                && !transcript_archive(state, *id).exists()
        });
        if let Some(run_id) = keeps_transcripts
            && let Err(e) = copy_transcripts(state, runner, run_id).await
        {
            tracing::warn!("[factory] {e}");
            let _ = record_event(db, run_id, "transcripts_not_kept", Some(&e)).await;
        }
        match remove(runner, &container.name).await {
            Ok(()) => removed += 1,
            Err(e) => tracing::warn!("[factory] {e}"),
        }
        if let (Some(run_id), Some(run)) = (run_id, run)
            && let Err(e) = forget_published(state, run.repo_id, run_id).await
        {
            tracing::warn!("[factory] couldn't drop run {run_id}'s published ref: {e}");
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn running(status: &str) -> RunState {
        RunState {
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
        let now = Utc::now();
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
        let archived = RunState {
            repo_id: Uuid::nil(),
            status: "building".into(),
            archived: true,
        };
        assert_eq!(
            removal_for(Some(&archived), Some("main"), "main", &seen, now),
            Some(Removal::Archived)
        );
        assert_eq!(
            removal_for(Some(&running("building")), Some("main"), "main", &seen, now),
            None
        );
        assert_eq!(
            removal_for(Some(&running("pr_open")), Some("main"), "main", &seen, now),
            None
        );
    }

    #[test]
    fn another_instances_container_goes_only_once_that_instance_is_gone_a_day() {
        let now = Utc::now();
        let mut seen = HashMap::new();
        seen.insert("dev".to_string(), now - chrono::Duration::hours(23));
        seen.insert("old".to_string(), now - chrono::Duration::hours(25));
        let run = running("building");
        assert_eq!(
            removal_for(Some(&run), Some("dev"), "main", &seen, now),
            None
        );
        assert_eq!(
            removal_for(Some(&run), Some("old"), "main", &seen, now),
            Some(Removal::Orphaned)
        );
        assert_eq!(
            removal_for(Some(&run), Some("never"), "main", &seen, now),
            Some(Removal::Orphaned)
        );
        assert_eq!(
            removal_for(Some(&run), None, "main", &seen, now),
            Some(Removal::Orphaned)
        );
    }
}
