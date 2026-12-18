//! Tests for the reconcile that keeps build containers in step with their
//! runs. `container` is a fake ([`Fake`]) that lists the containers a test
//! sets up and records what is copied out and removed.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use uuid::Uuid;
use yarvis_server::features::factory::containers::State;
use yarvis_server::features::factory::containers::builder::{
    container_name, database_id, transcript_archive,
};
use yarvis_server::features::factory::containers::reconcile::reconcile;
use yarvis_server::features::factory::containers::runner::{
    ContainerRunner, Invocation, Output, Pipes, Program, RunFuture,
};

use crate::common::features::Api;
use crate::factory::{add_repo, queue};

#[derive(Default)]
struct Fake {
    /// What `container list` shows: name and labels.
    listed: Vec<(String, HashMap<String, String>)>,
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

impl ContainerRunner for Fake {
    fn run(&self, call: Invocation) -> RunFuture<'_> {
        Box::pin(async move {
            let args: Vec<&str> = call.args.iter().map(String::as_str).collect();
            match (&call.program, args.as_slice()) {
                (Program::Container, ["list", "--all", "--format", "json"]) => {
                    *self.lists.lock().unwrap() += 1;
                    let items: Vec<Value> = self
                        .listed
                        .iter()
                        .map(|(name, labels)| {
                            json!({ "configuration": { "id": name, "labels": labels }, "status": {} })
                        })
                        .collect();
                    ok(Value::Array(items).to_string())
                }
                (Program::Container, ["delete", "--force", "--", name]) => {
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
                ["exec", "--user", "1000:1000", name, "tar", ..] => {
                    let (path, _) = pipes.stdout.expect("the archive goes to a file");
                    std::fs::write(path, format!("transcripts of {name}")).unwrap();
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
        "UPDATE factory_runs SET status = $2, builder_isolation = 'container' WHERE id = $1",
    )
    .bind(run.id)
    .bind(status)
    .execute(api.db())
    .await
    .unwrap();
    run.id
}

async fn ticked(api: &Api, instance: &str, hours_ago: i32) {
    sqlx::query(
        "INSERT INTO factory_instance_ticks (instance, last_tick_at)
         VALUES ($1, now() - make_interval(hours => $2))",
    )
    .bind(instance)
    .bind(hours_ago)
    .execute(api.db())
    .await
    .unwrap();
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
    let unknown = Uuid::new_v4();
    ticked(&api, "gone", 48).await;
    ticked(&api, "dev", 1).await;
    let db_id = database_id(api.db()).await.unwrap();
    let name = |id: Uuid| container_name(id);
    let mut not_factory = labels(&building.to_string(), &own, &db_id);
    not_factory.remove("yarvis.factory");
    let fake = Arc::new(Fake {
        listed: vec![
            (name(merged), labels(&merged.to_string(), &own, &db_id)),
            (name(building), labels(&building.to_string(), &own, &db_id)),
            (name(gone), labels(&gone.to_string(), "gone", &db_id)),
            (
                name(elsewhere),
                labels(&elsewhere.to_string(), "dev", &db_id),
            ),
            (name(unknown), labels(&unknown.to_string(), &own, &db_id)),
            // Another database's container, for a run this one has ended.
            (
                "theirs".into(),
                labels(&failed.to_string(), &own, "other-db"),
            ),
            ("plain".into(), not_factory),
            // A label naming a run, on a container not named for it.
            ("impostor".into(), labels(&failed.to_string(), &own, &db_id)),
        ],
        ..Fake::default()
    });
    api.state.factory_containers = State::with_runner(fake.clone());

    let removed = reconcile(&api.state, api.db()).await.unwrap();

    let mut gone_names = fake.removed.lock().unwrap().clone();
    gone_names.sort();
    let mut expected = vec![
        name(merged),
        name(gone),
        name(unknown),
        "impostor".to_string(),
    ];
    expected.sort();
    assert_eq!(gone_names, expected);
    assert_eq!(removed, 4);
    // Transcripts come out of a container named for a known run only.
    let mut copied = fake.copied.lock().unwrap().clone();
    copied.sort();
    let mut expected_copies = vec![name(merged), name(gone)];
    expected_copies.sort();
    assert_eq!(copied, expected_copies);
    let archive = transcript_archive(&api.state, merged);
    assert_eq!(
        std::fs::read_to_string(&archive).unwrap(),
        format!("transcripts of {}", name(merged))
    );
    let last: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM factory_instance_ticks
         WHERE instance = $1 AND last_tick_at > now() - interval '1 minute'",
    )
    .bind(&own)
    .fetch_one(api.db())
    .await
    .unwrap();
    assert_eq!(last, 1, "the tick is recorded");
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
