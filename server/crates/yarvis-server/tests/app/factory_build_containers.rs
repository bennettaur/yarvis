//! Tests for the reconcile that keeps build containers in step with their
//! runs, and the heartbeat it reads. `container` is a fake ([`Fake`]) that
//! lists the containers a test sets up and records what is copied out and
//! removed.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use uuid::Uuid;
use yarvis_git::HardenedGitRunner;
use yarvis_server::features::factory::containers::State;
use yarvis_server::features::factory::containers::builder::{
    container_name, database_id, transcript_archive,
};
use yarvis_server::features::factory::containers::reconcile::{reconcile, record_heartbeat};
use yarvis_server::features::factory::containers::runner::{
    ContainerRunner, Invocation, Output, OutputFile, Pipes, Program, RunFuture,
};
use yarvis_server::features::workspaces::State as Workspaces;

use crate::common::features::Api;
use crate::factory::{add_repo, add_repo_named, queue};

#[derive(Default)]
struct Fake {
    /// What `container list` shows: name and labels.
    listed: Vec<(String, HashMap<String, String>)>,
    /// Containers whose transcript copy fails.
    tar_fails: HashSet<String>,
    /// Containers whose removal fails.
    delete_fails: HashSet<String>,
    /// When some containers were made, as `container list` prints it.
    created: HashMap<String, String>,
    lists: Mutex<usize>,
    removed: Mutex<Vec<String>>,
    /// Containers whose transcripts were copied out.
    copied: Mutex<Vec<String>>,
}

fn ok(stdout: String) -> Result<Output, String> {
    Ok(Output {
        success: true,
        stdout,
        stderr: String::new(),
    })
}

fn failed(stderr: &str) -> Result<Output, String> {
    Ok(Output {
        success: false,
        stdout: String::new(),
        stderr: stderr.into(),
    })
}

impl ContainerRunner for Fake {
    fn run(&self, call: Invocation) -> RunFuture<'_> {
        Box::pin(async move {
            let args: Vec<&str> = call.args.iter().map(String::as_str).collect();
            match (&call.program, args.as_slice()) {
                (Program::Container, ["delete", "--force", "--", name]) => {
                    if self.delete_fails.contains(*name) {
                        return failed("the runtime is busy");
                    }
                    self.removed.lock().unwrap().push(name.to_string());
                    ok(String::new())
                }
                other => panic!("unexpected program: {other:?}"),
            }
        })
    }

    fn run_piped(&self, call: Invocation, pipes: Pipes) -> RunFuture<'_> {
        Box::pin(async move {
            let args: Vec<&str> = call.args.iter().map(String::as_str).collect();
            match args.as_slice() {
                ["list", "--all", "--format", "json"] => {
                    *self.lists.lock().unwrap() += 1;
                    let items: Vec<Value> = self
                        .listed
                        .iter()
                        .map(|(name, labels)| {
                            // Padded as the real list is, a few KB each.
                            json!({
                                "configuration": {
                                    "id": name,
                                    "labels": labels,
                                    "creationDate": self.created.get(name),
                                    "initProcess": { "environment": ["X".repeat(2000)] },
                                },
                                "status": {},
                            })
                        })
                        .collect();
                    let OutputFile { path, .. } = pipes.stdout.expect("the list goes to a file");
                    std::fs::write(path, Value::Array(items).to_string()).unwrap();
                    ok(String::new())
                }
                [
                    "exec",
                    "--user",
                    "1000:1000",
                    "--env",
                    _,
                    name,
                    "/usr/bin/timeout",
                    "-s",
                    "KILL",
                    _,
                    "tar",
                    ..,
                ] => {
                    let OutputFile { path, .. } = pipes.stdout.expect("the archive goes to a file");
                    std::fs::write(path, format!("transcripts of {name}")).unwrap();
                    if self.tar_fails.contains(*name) {
                        return failed("tar: projects: Cannot stat");
                    }
                    self.copied.lock().unwrap().push(name.to_string());
                    ok(String::new())
                }
                other => panic!("unexpected piped program: {other:?}"),
            }
        })
    }
}

fn labels(run: &str, instance: &str, database: &str) -> HashMap<String, String> {
    HashMap::from([
        ("yarvis.factory".to_string(), "1".to_string()),
        ("yarvis.run".to_string(), run.to_string()),
        ("yarvis.instance".to_string(), instance.to_string()),
        ("yarvis.database".to_string(), database.to_string()),
    ])
}

/// A run built in a container, in `status`.
async fn container_run(api: &Api, repo: Uuid, number: i32, status: &str) -> Uuid {
    let run = queue(api, repo, number).await;
    sqlx::query(
        "WITH run AS (UPDATE factory_runs SET status = $2 WHERE id = $1)
         UPDATE factory_tickets SET builder_isolation = 'container',
                status = CASE $2 WHEN 'building' THEN 'build' ELSE $2 END
         WHERE run_id = $1",
    )
    .bind(run.id)
    .bind(status)
    .execute(api.db())
    .await
    .unwrap();
    run.id
}

/// Gives `run` a build workspace in `status`.
async fn with_workspace(api: &Api, run: Uuid, status: &str) {
    let workspace = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO workspaces (id, name, slug, status, root_path)
         VALUES ($1, 'build', $1::text, $2::workspace_status, '/tmp/build')",
    )
    .bind(workspace)
    .bind(status)
    .execute(api.db())
    .await
    .unwrap();
    sqlx::query("UPDATE factory_tickets SET workspace_id = $2 WHERE run_id = $1")
        .bind(run)
        .bind(workspace)
        .execute(api.db())
        .await
        .unwrap();
}

async fn seen(api: &Api, instance: &str, hours_ago: i32) {
    sqlx::query(
        "INSERT INTO factory_instance_heartbeats (instance, database_id, last_seen)
         SELECT $1, id, now() - make_interval(hours => $2) FROM factory_database_id",
    )
    .bind(instance)
    .bind(hours_ago)
    .execute(api.db())
    .await
    .unwrap();
}

fn sorted(mut names: Vec<String>) -> Vec<String> {
    names.sort();
    names
}

#[tokio::test]
async fn the_reconcile_removes_the_containers_whose_runs_are_done_with_them() {
    let mut api = Api::new().await;
    let repo = add_repo(&api).await;
    let own = api.state.instance.name.clone();
    let merged = container_run(&api, repo, 1, "merged").await;
    let building = container_run(&api, repo, 2, "building").await;
    let gone = container_run(&api, repo, 3, "building").await;
    let elsewhere = container_run(&api, repo, 4, "pr_open").await;
    let failed = container_run(&api, repo, 5, "failed").await;
    let archived = container_run(&api, repo, 6, "building").await;
    let archiving = container_run(&api, repo, 7, "building").await;
    let live_workspace = container_run(&api, repo, 8, "building").await;
    with_workspace(&api, archived, "archived").await;
    with_workspace(&api, archiving, "archiving").await;
    with_workspace(&api, live_workspace, "active").await;
    let unknown = Uuid::new_v4();
    seen(&api, "gone", 48).await;
    seen(&api, "dev", 1).await;
    let db_id = database_id(api.db()).await.unwrap();
    let ours = |run: Uuid, instance: &str| {
        (
            container_name(run),
            labels(&run.to_string(), instance, &db_id),
        )
    };
    let mut not_factory = labels(&building.to_string(), &own, &db_id);
    not_factory.remove("yarvis.factory");
    let fake = Arc::new(Fake {
        listed: vec![
            ours(merged, &own),
            ours(building, &own),
            ours(gone, "gone"),
            ours(elsewhere, "dev"),
            ours(unknown, &own),
            ours(archived, &own),
            ours(archiving, &own),
            ours(live_workspace, &own),
            // Another database's container, for a run this one has ended.
            (
                "theirs".into(),
                labels(&failed.to_string(), &own, "other-db"),
            ),
            ("plain".into(), not_factory),
            // A label naming a run, on a container not named for it.
            ("impostor".into(), labels(&failed.to_string(), &own, &db_id)),
            ("garbled".into(), labels("not-a-run", &own, &db_id)),
        ],
        ..Fake::default()
    });
    api.state.factory_containers = State::with_runner(fake.clone());

    let removed = reconcile(&api.state, api.db()).await.unwrap();

    assert_eq!(
        sorted(fake.removed.lock().unwrap().clone()),
        sorted(vec![
            container_name(merged),
            container_name(gone),
            container_name(unknown),
            container_name(archived),
            container_name(archiving),
            "impostor".into(),
            "garbled".into(),
        ])
    );
    assert_eq!(removed, 7);
    // Transcripts come out of a container named for a known run only.
    assert_eq!(
        sorted(fake.copied.lock().unwrap().clone()),
        sorted(vec![
            container_name(merged),
            container_name(gone),
            container_name(archived),
            container_name(archiving),
        ])
    );
    let archive = transcript_archive(&api.state, merged);
    assert_eq!(
        std::fs::read_to_string(&archive).unwrap(),
        format!("transcripts of {}", container_name(merged))
    );
}

#[tokio::test]
async fn a_later_ticket_has_a_container_of_its_own_and_loses_only_that() {
    let mut api = Api::new().await;
    let repo = add_repo(&api).await;
    let gadget = add_repo_named(&api, "gadget").await;
    let own = api.state.instance.name.clone();
    let run = container_run(&api, repo, 1, "building").await;
    let failed: Uuid = sqlx::query_scalar(
        "INSERT INTO factory_tickets (run_id, repo_id, position, status, builder_isolation)
         VALUES ($1, $2, 1, 'failed', 'container') RETURNING id",
    )
    .bind(run)
    .bind(gadget)
    .fetch_one(api.db())
    .await
    .unwrap();
    let db_id = database_id(api.db()).await.unwrap();
    // The run's first ticket keeps the name every one-ticket run's has.
    let ours = |build: Uuid| {
        (
            container_name(build),
            labels(&build.to_string(), &own, &db_id),
        )
    };
    let fake = Arc::new(Fake {
        listed: vec![ours(run), ours(failed)],
        ..Fake::default()
    });
    api.state.factory_containers = State::with_runner(fake.clone());

    assert_eq!(reconcile(&api.state, api.db()).await.unwrap(), 1);

    assert_eq!(*fake.removed.lock().unwrap(), vec![container_name(failed)]);
    assert!(transcript_archive(&api.state, failed).exists());
}

#[tokio::test]
async fn a_rebuilt_first_ticket_loses_only_its_old_container() {
    let mut api = Api::new().await;
    let repo = add_repo(&api).await;
    let own = api.state.instance.name.clone();
    let run = container_run(&api, repo, 1, "building").await;
    sqlx::query("UPDATE factory_tickets SET status = 'failed', replaced_at = now()")
        .execute(api.db())
        .await
        .unwrap();
    let again: Uuid = sqlx::query_scalar(
        "INSERT INTO factory_tickets (run_id, repo_id, position, status, builder_isolation)
         VALUES ($1, $2, 1, 'build', 'container') RETURNING id",
    )
    .bind(run)
    .bind(repo)
    .fetch_one(api.db())
    .await
    .unwrap();
    let db_id = database_id(api.db()).await.unwrap();
    let ours = |build: Uuid| {
        (
            container_name(build),
            labels(&build.to_string(), &own, &db_id),
        )
    };
    let fake = Arc::new(Fake {
        listed: vec![ours(run), ours(again)],
        ..Fake::default()
    });
    api.state.factory_containers = State::with_runner(fake.clone());

    assert_eq!(reconcile(&api.state, api.db()).await.unwrap(), 1);

    assert_eq!(*fake.removed.lock().unwrap(), vec![container_name(run)]);
}

#[tokio::test]
async fn a_failed_copy_or_removal_is_recorded_and_the_rest_go_on() {
    let mut api = Api::new().await;
    let repo = add_repo(&api).await;
    let own = api.state.instance.name.clone();
    let lost = container_run(&api, repo, 1, "merged").await;
    let stuck = container_run(&api, repo, 2, "merged").await;
    let fine = container_run(&api, repo, 3, "merged").await;
    let db_id = database_id(api.db()).await.unwrap();
    let ours = |run: Uuid| (container_name(run), labels(&run.to_string(), &own, &db_id));
    let fake = Arc::new(Fake {
        listed: vec![ours(lost), ours(stuck), ours(fine)],
        tar_fails: HashSet::from([container_name(lost)]),
        delete_fails: HashSet::from([container_name(stuck)]),
        ..Fake::default()
    });
    api.state.factory_containers = State::with_runner(fake.clone());

    assert_eq!(reconcile(&api.state, api.db()).await.unwrap(), 2);

    assert_eq!(
        sorted(fake.removed.lock().unwrap().clone()),
        sorted(vec![container_name(lost), container_name(fine)])
    );
    // The failed copy leaves no archive, half-written or not.
    assert!(!transcript_archive(&api.state, lost).exists());
    let leftovers: Vec<_> =
        std::fs::read_dir(transcript_archive(&api.state, lost).parent().unwrap())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".partial"))
            .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
    let events: Vec<Uuid> =
        sqlx::query_scalar("SELECT run_id FROM factory_events WHERE kind = 'transcripts_not_kept'")
            .fetch_all(api.db())
            .await
            .unwrap();
    assert_eq!(events, [lost]);

    // The container that wouldn't go is tried again, but not copied again.
    reconcile(&api.state, api.db()).await.unwrap();
    let copies = fake.copied.lock().unwrap().clone();
    assert_eq!(
        copies
            .iter()
            .filter(|n| **n == container_name(stuck))
            .count(),
        1
    );
}

#[tokio::test]
async fn every_instance_writes_its_own_heartbeat() {
    let api = Api::new().await;
    let own = api.state.instance.name.clone();
    seen(&api, &own, 48).await;

    record_heartbeat(&api.state).await.unwrap();

    let fresh: bool = sqlx::query_scalar(
        "SELECT last_seen > now() - interval '1 minute' FROM factory_instance_heartbeats
         WHERE instance = $1",
    )
    .bind(&own)
    .fetch_one(api.db())
    .await
    .unwrap();
    assert!(fresh, "the old heartbeat is replaced");
}

#[tokio::test]
async fn a_database_that_never_built_in_a_container_asks_container_nothing() {
    let mut api = Api::new().await;
    let repo = add_repo(&api).await;
    queue(&api, repo, 1).await;
    let fake = Arc::new(Fake::default());
    api.state.factory_containers = State::with_runner(fake.clone());

    assert_eq!(reconcile(&api.state, api.db()).await.unwrap(), 0);
    assert_eq!(*fake.lists.lock().unwrap(), 0);
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args([
            "-c",
            "user.name=Tester",
            "-c",
            "user.email=tester@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

#[tokio::test]
async fn an_ended_runs_published_ref_goes_with_its_container() {
    let mut api = Api::new().await;
    let repo = add_repo(&api).await;
    let own = api.state.instance.name.clone();
    let merged = container_run(&api, repo, 1, "merged").await;
    let building = container_run(&api, repo, 2, "building").await;
    let root = tempfile::tempdir().unwrap();
    api.state.workspaces = Workspaces::with_root(root.path())
        .with_git(Arc::new(HardenedGitRunner::with_env(Default::default())));
    let snapshot = api
        .state
        .settings
        .path()
        .parent()
        .unwrap()
        .join("factory/snapshots")
        .join(repo.to_string());
    std::fs::create_dir_all(&snapshot).unwrap();
    git(&snapshot, &["init", "-q"]);
    git(&snapshot, &["commit", "-q", "--allow-empty", "-m", "base"]);
    for run in [merged, building] {
        git(
            &snapshot,
            &[
                "update-ref",
                &format!("refs/factory/published/{run}"),
                "HEAD",
            ],
        );
    }
    let db_id = database_id(api.db()).await.unwrap();
    let ours = |run: Uuid| (container_name(run), labels(&run.to_string(), &own, &db_id));
    let fake = Arc::new(Fake {
        listed: vec![ours(merged), ours(building)],
        ..Fake::default()
    });
    api.state.factory_containers = State::with_runner(fake.clone());

    assert_eq!(reconcile(&api.state, api.db()).await.unwrap(), 1);

    let refs = git(
        &snapshot,
        &["for-each-ref", "--format=%(refname)", "refs/factory/"],
    );
    assert_eq!(refs, format!("refs/factory/published/{building}"));
    // The archive stays: how long to keep transcripts is the user's call.
    assert!(transcript_archive(&api.state, merged).exists());
}

#[tokio::test]
async fn a_list_longer_than_any_capture_still_reads_whole() {
    let mut api = Api::new().await;
    let repo = add_repo(&api).await;
    container_run(&api, repo, 1, "merged").await;
    let own = api.state.instance.name.clone();
    let db_id = database_id(api.db()).await.unwrap();
    let listed: Vec<_> = (0..100)
        .map(|_| {
            let run = Uuid::new_v4();
            (container_name(run), labels(&run.to_string(), &own, &db_id))
        })
        .collect();
    let fake = Arc::new(Fake {
        listed,
        ..Fake::default()
    });
    api.state.factory_containers = State::with_runner(fake.clone());

    assert_eq!(reconcile(&api.state, api.db()).await.unwrap(), 100);
}

#[tokio::test]
async fn an_instance_never_seen_gets_a_day_from_when_its_container_was_made() {
    let mut api = Api::new().await;
    let repo = add_repo(&api).await;
    let young = container_run(&api, repo, 1, "building").await;
    let old = container_run(&api, repo, 2, "building").await;
    let undated = container_run(&api, repo, 3, "building").await;
    let db_id = database_id(api.db()).await.unwrap();
    let ours = |run: Uuid| {
        (
            container_name(run),
            labels(&run.to_string(), "laptop", &db_id),
        )
    };
    let made = |hours: i64| (chrono::Utc::now() - chrono::Duration::hours(hours)).to_rfc3339();
    let fake = Arc::new(Fake {
        listed: vec![ours(young), ours(old), ours(undated)],
        created: HashMap::from([
            (container_name(young), made(2)),
            (container_name(old), made(30)),
        ]),
        ..Fake::default()
    });
    api.state.factory_containers = State::with_runner(fake.clone());

    reconcile(&api.state, api.db()).await.unwrap();

    assert_eq!(*fake.removed.lock().unwrap(), [container_name(old)]);
}

#[tokio::test]
async fn a_stray_partial_archive_is_swept_once_no_copy_can_own_it() {
    let mut api = Api::new().await;
    let repo = add_repo(&api).await;
    container_run(&api, repo, 1, "merged").await;
    let folder = transcript_archive(&api.state, Uuid::nil())
        .parent()
        .unwrap()
        .to_path_buf();
    std::fs::create_dir_all(&folder).unwrap();
    let stale = folder.join(".a.b.partial");
    let fresh = folder.join(".c.d.partial");
    let kept = folder.join("e.tar");
    for path in [&stale, &fresh, &kept] {
        std::fs::write(path, "x").unwrap();
    }
    let hour_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    for path in [&stale, &kept] {
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(hour_ago)
            .unwrap();
    }
    api.state.factory_containers = State::with_runner(Arc::new(Fake::default()));

    reconcile(&api.state, api.db()).await.unwrap();

    assert!(!stale.exists());
    assert!(fresh.exists(), "a copy in progress keeps its file");
    assert!(kept.exists(), "archives are kept");
}
