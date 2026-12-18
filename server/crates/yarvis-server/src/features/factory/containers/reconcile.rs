//! Keeps the machine's build containers in step with their runs. It runs in
//! the factory's tick, which one instance at a time holds the lease for,
//! and the first tick after a start covers what a crash left.
//!
//! A container whose run ended, whose workspace was archived, or that
//! belongs to no run is removed, after the builder's transcripts are copied
//! out. A container whose run is still in flight is kept, waiting on the
//! user or not, since its bridge and session live in the instance that made
//! it. The exception is an instance that hasn't ticked for
//! [`ORPHAN_AFTER`]: its containers are taken as orphaned and removed the
//! same way, so a server that's gone for good doesn't leave them running.
//! Containers from another database are never touched.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use super::builder::{
    LABEL_DATABASE, LABEL_FACTORY, LABEL_INSTANCE, LABEL_RUN, copy_transcripts, database_id,
    remove, shown_stderr,
};
use super::runner::{Invocation, Program};
use crate::AppState;
use crate::features::factory::store::record_event;

/// How long an instance may go without a tick before its in-flight
/// containers count as orphaned. Long enough for a laptop that was shut
/// for a night.
pub const ORPHAN_AFTER: chrono::Duration = chrono::Duration::hours(24);

const LIST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// A container `container list` showed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub name: String,
    pub labels: HashMap<String, String>,
}

/// Reads `container list --all --format json`.
pub fn parse_list(json: &str) -> Result<Vec<Listed>, String> {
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
            Some(Listed { name, labels })
        })
        .collect())
}

/// What the reconcile knows of a container's run.
#[derive(Debug, Clone)]
pub struct RunState {
    pub status: String,
    /// Whether the run's build workspace is archived or being archived.
    pub archived: bool,
}

/// Why a container goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Removal {
    NoRun,
    Ended,
    Archived,
    /// Its instance hasn't ticked for [`ORPHAN_AFTER`].
    Orphaned,
}

impl Removal {
    fn reason(self) -> &'static str {
        match self {
            Self::NoRun => "it belongs to no run",
            Self::Ended => "its run ended",
            Self::Archived => "its workspace was archived",
            Self::Orphaned => "the instance that made it hasn't run for a day",
        }
    }
}

/// Whether a run in `status` can still need its builder.
fn in_flight(status: &str) -> bool {
    matches!(status, "queued" | "building" | "pr_open")
}

/// What happens to a container of `run`, labelled with `instance`, seen by
/// the instance `own` at `now`.
pub fn fate(
    run: Option<&RunState>,
    instance: Option<&str>,
    own: &str,
    ticks: &HashMap<String, DateTime<Utc>>,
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
        Some(instance) if instance == own => true,
        Some(instance) => ticks
            .get(instance)
            .is_some_and(|last| now - *last < ORPHAN_AFTER),
        None => false,
    };
    (!alive).then_some(Removal::Orphaned)
}

/// Records that `instance` ran the tick now.
async fn record_tick(db: &PgPool, instance: &str) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO factory_instance_ticks (instance, last_tick_at) VALUES ($1, now())
         ON CONFLICT (instance) DO UPDATE SET last_tick_at = EXCLUDED.last_tick_at",
    )
    .bind(instance)
    .execute(db)
    .await
    .map(|_| ())
}

/// The build containers on this machine that carry this database's id.
async fn list_ours(state: &AppState, database: &str) -> Result<Vec<Listed>, String> {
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
            c.labels.get(LABEL_FACTORY).map(String::as_str) == Some("1")
                && c.labels.get(LABEL_DATABASE).map(String::as_str) == Some(database)
        })
        .collect())
}

/// Brings the machine's build containers in step with their runs. Returns
/// how many it removed.
pub async fn reconcile(state: &AppState, db: &PgPool) -> Result<usize, String> {
    let own = state.instance.name.as_str();
    record_tick(db, own).await.map_err(|e| e.to_string())?;
    // A database that never built in a container has nothing to look for,
    // and most machines have no `container` to ask.
    let ever: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM factory_runs WHERE builder_isolation = 'container')",
    )
    .fetch_one(db)
    .await
    .map_err(|e| e.to_string())?;
    if !ever {
        return Ok(0);
    }
    let database = database_id(db).await?;
    let containers = list_ours(state, &database).await?;
    if containers.is_empty() {
        return Ok(0);
    }
    let ids: Vec<Uuid> = containers
        .iter()
        .filter_map(|c| {
            c.labels
                .get(LABEL_RUN)
                .and_then(|id| Uuid::parse_str(id).ok())
        })
        .collect();
    let rows: Vec<(Uuid, String, bool)> = sqlx::query_as(
        "SELECT r.id, r.status, COALESCE(w.status IN ('archiving', 'archived'), false)
         FROM factory_runs r LEFT JOIN workspaces w ON w.id = r.workspace_id
         WHERE r.id = ANY($1)",
    )
    .bind(&ids)
    .fetch_all(db)
    .await
    .map_err(|e| e.to_string())?;
    let runs: HashMap<Uuid, RunState> = rows
        .into_iter()
        .map(|(id, status, archived)| (id, RunState { status, archived }))
        .collect();
    let ticks: HashMap<String, DateTime<Utc>> =
        sqlx::query_as("SELECT instance, last_tick_at FROM factory_instance_ticks")
            .fetch_all(db)
            .await
            .map_err(|e| e.to_string())?
            .into_iter()
            .collect();
    let now = Utc::now();
    let runner = state.factory_containers.runner();
    let mut removed = 0;
    for container in containers {
        let run_id = container
            .labels
            .get(LABEL_RUN)
            .and_then(|id| Uuid::parse_str(id).ok());
        let run = run_id.and_then(|id| runs.get(&id));
        let instance = container.labels.get(LABEL_INSTANCE).map(String::as_str);
        let Some(removal) = fate(run, instance, own, &ticks, now) else {
            continue;
        };
        if removal == Removal::Orphaned {
            tracing::warn!(
                "[factory] removing build container {}: {}",
                container.name,
                removal.reason()
            );
        } else {
            tracing::info!(
                "[factory] removing build container {}: {}",
                container.name,
                removal.reason()
            );
        }
        // Only a container whose name is its run's gets its transcripts
        // kept, so a label can't point the copy at another run's archive.
        if let Some(run_id) = run_id
            .filter(|id| run.is_some() && container.name == super::builder::container_name(*id))
            && let Err(e) = copy_transcripts(state, runner, run_id).await
        {
            tracing::warn!("[factory] {e}");
            let _ = record_event(db, run_id, "transcripts_not_kept", Some(&e)).await;
        }
        match remove(runner, &container.name).await {
            Ok(()) => removed += 1,
            Err(e) => tracing::warn!("[factory] {e}"),
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn running(status: &str) -> RunState {
        RunState {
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
        let ticks = HashMap::new();
        let now = Utc::now();
        assert_eq!(
            fate(None, Some("main"), "main", &ticks, now),
            Some(Removal::NoRun)
        );
        for ended in ["merged", "closed", "handed_off", "failed", "cancelled"] {
            assert_eq!(
                fate(Some(&running(ended)), Some("main"), "main", &ticks, now),
                Some(Removal::Ended),
                "{ended}"
            );
        }
        let archived = RunState {
            status: "building".into(),
            archived: true,
        };
        assert_eq!(
            fate(Some(&archived), Some("main"), "main", &ticks, now),
            Some(Removal::Archived)
        );
        assert_eq!(
            fate(
                Some(&running("building")),
                Some("main"),
                "main",
                &ticks,
                now
            ),
            None
        );
        assert_eq!(
            fate(Some(&running("pr_open")), Some("main"), "main", &ticks, now),
            None
        );
    }

    #[test]
    fn another_instances_container_goes_only_once_that_instance_is_gone_a_day() {
        let now = Utc::now();
        let mut ticks = HashMap::new();
        ticks.insert("dev".to_string(), now - chrono::Duration::hours(23));
        ticks.insert("old".to_string(), now - chrono::Duration::hours(25));
        let run = running("building");
        assert_eq!(fate(Some(&run), Some("dev"), "main", &ticks, now), None);
        assert_eq!(
            fate(Some(&run), Some("old"), "main", &ticks, now),
            Some(Removal::Orphaned)
        );
        assert_eq!(
            fate(Some(&run), Some("never"), "main", &ticks, now),
            Some(Removal::Orphaned)
        );
        assert_eq!(
            fate(Some(&run), None, "main", &ticks, now),
            Some(Removal::Orphaned)
        );
    }
}
