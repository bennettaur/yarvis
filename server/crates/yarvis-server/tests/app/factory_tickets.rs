//! A run's ticket: what migrations 0155 and 0156 move off the run, and the ticket's
//! status beside the run's.

use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_server::features::factory::app_identity::claim_ticket;
use yarvis_server::features::factory::steps::lock_run;

use crate::common::features::Api;
use crate::common::until;
use crate::factory::{add_repo, no_background_ticks, queue, tick_to_build};
use crate::issues::offline_workspaces;

/// The rows of `sql`, whose one column is JSON.
async fn rows(pool: &PgPool, sql: &'static str) -> Vec<Value> {
    sqlx::query_scalar(sql).fetch_all(pool).await.unwrap()
}

async fn id_of(pool: &PgPool, sql: &'static str) -> Uuid {
    sqlx::query_scalar(sql).fetch_one(pool).await.unwrap()
}

/// Waits until `count` other connections of the test wait on a lock.
pub(crate) async fn until_waiting(db: &PgPool, count: i64) {
    until("the calls to wait on the lock", async || {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity
             WHERE datname = current_database() AND wait_event_type = 'Lock'",
        )
        .fetch_one(db)
        .await
        .unwrap();
        (waiting >= count).then_some(())
    })
    .await;
}

/// Every status and stage a run can be in when the migration runs, and its
/// ticket's status after it.
const CASES: [(&str, Option<&str>, &str); 14] = [
    ("queued", None, "waiting"),
    ("building", Some("refine"), "waiting"),
    ("building", Some("criteria_review"), "waiting"),
    ("building", Some("gate_a"), "waiting"),
    ("building", None, "waiting"),
    ("building", Some("build_queued"), "build_queued"),
    ("building", Some("build"), "build"),
    ("building", Some("pr_review"), "pr_review"),
    ("pr_open", None, "pr_open"),
    ("merged", None, "merged"),
    ("closed", None, "closed"),
    ("handed_off", None, "handed_off"),
    ("failed", None, "failed"),
    ("cancelled", None, "cancelled"),
];

#[tokio::test]
async fn the_migration_gives_each_run_one_ticket_holding_its_pr_state() {
    let db = yarvis_db::testing::db_migrated_through(154).await;
    let pool = db.pool().unwrap().clone();
    let repo = id_of(
        &pool,
        "INSERT INTO repos (name, owner, repo, clone_url, primary_clone_path)
         VALUES ('widget', 'acme', 'widget', 'git@github.com:acme/widget.git', '/tmp/widget')
         RETURNING id",
    )
    .await;
    let workspace = id_of(
        &pool,
        "INSERT INTO workspaces (name, slug, root_path) VALUES ('w', 'w', '/tmp/w') RETURNING id",
    )
    .await;
    let stream = id_of(
        &pool,
        "INSERT INTO work_streams (title) VALUES ('Ship it') RETURNING id",
    )
    .await;
    for (n, (status, stage, _)) in CASES.into_iter().enumerate() {
        // Every column the migration moves is set, so a dropped one shows.
        sqlx::query(
            "INSERT INTO factory_runs
                (repo_id, source_kind, source_number, source_title, source_body, source_url,
                 position, status, stage, stage_changed_at, workspace_id, pr_number, pr_url,
                 github_identity, builder_isolation, builder_instance, container_seeded_at,
                 container_session_stopped_at, pr_node_id, pr_branch, published_head_sha,
                 shipped_head_sha, shipped_base_ref, pr_checked_at, pr_ready_at,
                 approval_review_id, approval_sha, approved_at, app_claimed_until,
                 work_stream_id, work_stream_owned, ship_stage, ship_stage_changed_at, criteria,
                 repo_private,
                 paused_at, error, created_at, updated_at, finished_at)
             VALUES ($1, 'github_issue', $2, 't', 'b', 'u', $2, $3, $4,
                 now() - interval '1 hour', $5, $2, 'https://github.com/acme/widget/pull/1',
                 'app', 'container', 'primary', now() - interval '2 hours',
                 now() - interval '3 hours', 'PR_1', 'factory-7', 'published', 'shipped', 'main',
                 now() - interval '4 hours', now() - interval '5 hours', 9, 'approved',
                 now() - interval '6 hours', now() - interval '7 hours', $6, true, 'ci',
                 now() - interval '8 hours', '[\"It works\"]', false, now(), 'why',
                 now() - make_interval(days => 20 + $2), now() - make_interval(days => $2),
                 CASE WHEN $7 THEN now() - make_interval(mins => $2) END)",
        )
        .bind(repo)
        .bind(n as i32 + 1)
        .bind(status)
        .bind(stage)
        .bind(workspace)
        .bind(stream)
        .bind(!matches!(status, "queued" | "building" | "pr_open"))
        .execute(&pool)
        .await
        .unwrap();
    }
    let run_rows = "SELECT to_jsonb(f) FROM factory_runs f ORDER BY source_number";
    let before = rows(&pool, run_rows).await;
    db.migrate().await.unwrap();

    let after = rows(&pool, run_rows).await;
    let tickets = rows(
        &pool,
        "SELECT to_jsonb(t) FROM factory_tickets t JOIN factory_runs f ON f.id = t.run_id
         ORDER BY f.source_number",
    )
    .await;
    assert_eq!((after.len(), tickets.len()), (CASES.len(), CASES.len()));
    for (n, (status, stage, want)) in CASES.into_iter().enumerate() {
        let (before, after, ticket) = (&before[n], &after[n], &tickets[n]);
        let moved_stage = matches!(stage, Some("build_queued" | "build" | "pr_review"));
        assert_eq!(ticket["status"], want, "a {status} run at {stage:?}");
        assert_eq!(ticket["repo_id"], json!(repo));
        let changed = match &before["finished_at"] {
            Value::Null => &before["stage_changed_at"],
            finished => finished,
        };
        assert_eq!(&ticket["status_changed_at"], changed);
        assert_eq!(ticket["created_at"], before["created_at"]);
        assert_eq!(ticket["updated_at"], before["updated_at"]);
        let mut moved = 0;
        for (column, value) in before.as_object().unwrap() {
            match after.get(column) {
                Some(now) if column == "stage" && moved_stage => assert_eq!(now, &Value::Null),
                // A pause holds PRs that ship, so a stale one is lifted.
                Some(now) if column == "paused_at" && !matches!(status, "queued" | "building") => {
                    assert_eq!(now, &Value::Null, "the pause of a {status} run");
                }
                Some(now) => assert_eq!(now, value, "{column} of a {status} run"),
                None => {
                    moved += 1;
                    assert!(!value.is_null(), "the test sets no {column}");
                    assert_eq!(&ticket[column], value, "{column} of a {status} run");
                }
            }
        }
        assert_eq!(moved, 25);
    }
}

#[tokio::test]
async fn the_migration_ties_what_is_about_the_pr_to_its_ticket() {
    let db = yarvis_db::testing::db_migrated_through(154).await;
    let pool = db.pool().unwrap().clone();
    let run = id_of(
        &pool,
        "WITH repo AS (
            INSERT INTO repos (name, owner, repo, clone_url, primary_clone_path)
            VALUES ('widget', 'acme', 'widget', 'git@github.com:acme/widget.git', '/tmp/widget')
            RETURNING id)
         INSERT INTO factory_runs
            (repo_id, source_kind, source_number, source_title, source_body, source_url,
             position, status)
         SELECT id, 'github_issue', 7, 't', 'b', 'u', 1, 'pr_open' FROM repo RETURNING id",
    )
    .await;
    for kind in ["refine", "criteria_review", "build", "pr_review"] {
        // Each step gets a request of its own, named for it.
        sqlx::query(
            "WITH step AS (
                INSERT INTO factory_steps (run_id, kind, status) VALUES ($1, $2, 'done')
                RETURNING id)
             INSERT INTO factory_requests (run_id, step_id, kind, title, purpose, status)
             SELECT $1, id, 'question', $2, 'question', 'answered' FROM step",
        )
        .bind(run)
        .bind(kind)
        .execute(&pool)
        .await
        .unwrap();
    }
    let about_the_pr = [
        "app_checks_failed",
        "app_head_moved",
        "app_merge_blocked",
        "app_merge_refused",
        "app_pr_unpublished",
        "approve_pr",
        "pr_closed",
        "pr_head_changed",
        "ship_stalled",
        "stream_dropped",
    ];
    for purpose in about_the_pr.into_iter().chain(["fed_confirm", "gate"]) {
        sqlx::query(
            "INSERT INTO factory_requests (run_id, kind, title, purpose, status)
             VALUES ($1, 'escalation', $2, $2, 'answered')",
        )
        .bind(run)
        .bind(purpose)
        .execute(&pool)
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO factory_pr_reviews (run_id, step_id, round, pr_number, criteria)
         SELECT run_id, id, 1, 41, '[]' FROM factory_steps WHERE kind = 'pr_review'",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO factory_events (run_id, kind) VALUES ($1, 'pr_retired'), ($1, 'queued')",
    )
    .bind(run)
    .execute(&pool)
    .await
    .unwrap();

    db.migrate().await.unwrap();

    let ticket = id_of(&pool, "SELECT id FROM factory_tickets").await;
    let tied = async |sql: &'static str| -> Vec<(String, Option<Uuid>)> {
        sqlx::query_as(sql).fetch_all(&pool).await.unwrap()
    };
    let named = |name: &str, id: Option<Uuid>| (name.to_string(), id);
    assert_eq!(
        tied("SELECT kind, ticket_id FROM factory_steps ORDER BY kind").await,
        [
            named("build", Some(ticket)),
            named("criteria_review", None),
            named("pr_review", Some(ticket)),
            named("refine", None),
        ]
    );
    let mut requests: Vec<_> = about_the_pr
        .into_iter()
        .chain(["build", "pr_review"])
        .map(|title| named(title, Some(ticket)))
        .chain(["criteria_review", "fed_confirm", "gate", "refine"].map(|title| named(title, None)))
        .collect();
    requests.sort();
    let mut found = tied("SELECT title, ticket_id FROM factory_requests").await;
    found.sort();
    assert_eq!(found, requests);
    assert_eq!(
        tied("SELECT 'review', ticket_id FROM factory_pr_reviews").await,
        [named("review", Some(ticket))]
    );
    assert_eq!(
        tied("SELECT kind, ticket_id FROM factory_events ORDER BY kind").await,
        [named("pr_retired", Some(ticket)), named("queued", None)]
    );
}

#[tokio::test]
async fn migration_0156_moves_what_a_run_of_one_ticket_holds_onto_its_ticket() {
    let db = yarvis_db::testing::db_migrated_through(155).await;
    let pool = db.pool().unwrap().clone();
    // One failed, with everything set, and one still queued, with nothing.
    sqlx::query(
        "WITH repo AS (
            INSERT INTO repos (name, owner, repo, clone_url, primary_clone_path)
            VALUES ('widget', 'acme', 'widget', 'git@github.com:acme/widget.git', '/tmp/widget')
            RETURNING id),
         runs AS (
            INSERT INTO factory_runs
                (repo_id, source_kind, source_number, source_title, source_body, source_url,
                 position, status, error, criteria, repo_private, notes_read_through)
            SELECT id, 'github_issue', n, 't', 'b', 'u', n, status, error, criteria, private, read
            FROM repo, (VALUES
                (1, 'failed', 'it broke', '[\"It works\"]'::jsonb, true,
                 '2026-12-01T10:00:00Z'::timestamptz),
                (2, 'queued', 'an old note', NULL, NULL, NULL))
                AS v(n, status, error, criteria, private, read)
            RETURNING id, repo_id, status)
         INSERT INTO factory_tickets (run_id, repo_id, status)
         SELECT id, repo_id, CASE status WHEN 'queued' THEN 'waiting' ELSE status END FROM runs",
    )
    .execute(&pool)
    .await
    .unwrap();

    db.migrate().await.unwrap();

    let tickets = rows(
        &pool,
        "SELECT jsonb_build_array(t.error, t.criteria, t.repo_private,
                                  t.notes_read_through = '2026-12-01T10:00:00Z',
                                  t.position, t.replaced_at)
         FROM factory_tickets t JOIN factory_runs f ON f.id = t.run_id ORDER BY f.source_number",
    )
    .await;
    assert_eq!(
        tickets,
        [
            json!(["it broke", ["It works"], true, true, 0, null]),
            // Only a failed ticket has a reason, and an unknown visibility
            // stays unknown.
            json!([null, null, null, null, 0, null]),
        ]
    );
}

#[tokio::test]
async fn a_runs_reply_lists_its_ticket_beside_the_fields_it_always_had() {
    let mut api = Api::new().await;
    let _root = offline_workspaces(&mut api);
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    let queued = queue(&api, repo, 7).await;
    let path = format!("/api/factory/runs/{}", queued.id);

    let (_, body) = api.call("GET", &path, None).await;
    let run = &body["run"];
    assert_eq!(run["status"], "queued", "{body}");
    assert_eq!(run["tickets"].as_array().unwrap().len(), 1, "{body}");
    assert_eq!(run["tickets"][0]["status"], "waiting");
    assert_eq!(run["tickets"][0]["workspaceId"], Value::Null);

    let workspace = tick_to_build(&api, queued.id).await;
    let (_, body) = api.call("GET", &path, None).await;
    let run = &body["run"];
    assert_eq!(
        (&run["status"], &run["stage"]),
        (&json!("building"), &json!("build"))
    );
    assert_eq!(run["workspaceId"], json!(workspace));
    assert_eq!(run["repoId"], json!(repo));
    let ticket = &run["tickets"][0];
    assert_eq!(ticket["status"], "build", "{body}");
    assert_eq!(ticket["workspaceId"], json!(workspace));
    assert_eq!(ticket["repoId"], json!(repo));
}

#[tokio::test]
async fn a_claim_that_waited_on_a_pause_or_a_cancel_is_refused() {
    for change in [
        "UPDATE factory_runs SET paused_at = now()",
        "UPDATE factory_runs SET status = 'cancelled'",
    ] {
        let mut api = Api::new().await;
        let _root = offline_workspaces(&mut api);
        no_background_ticks(&mut api);
        let repo = add_repo(&api).await;
        let queued = queue(&api, repo, 7).await;
        let (run, ticket) = (queued.id, queued.ticket.id);
        tick_to_build(&api, run).await;

        let mut tx = api.db().begin().await.unwrap();
        lock_run(&mut tx, run).await.unwrap();
        let pool = api.db().clone();
        let claim = tokio::spawn(async move { claim_ticket(&pool, ticket, "build", 60).await });
        until_waiting(api.db(), 1).await;
        sqlx::query(change).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(claim.await.unwrap().unwrap(), None, "{change}");
    }
}

#[tokio::test]
async fn a_run_an_older_server_queued_gets_its_ticket_and_starts() {
    let mut api = Api::new().await;
    let _root = offline_workspaces(&mut api);
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    let run = queue(&api, repo, 7).await.id;
    sqlx::query("DELETE FROM factory_tickets")
        .execute(api.db())
        .await
        .unwrap();
    tick_to_build(&api, run).await;
}

#[tokio::test]
async fn a_ticket_and_its_run_each_take_one_live_step_and_one_open_request() {
    let mut api = Api::new().await;
    let _root = offline_workspaces(&mut api);
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    queue(&api, repo, 7).await;
    for insert in [
        "INSERT INTO factory_steps (run_id, kind) SELECT id, 'refine' FROM factory_runs",
        "INSERT INTO factory_steps (run_id, ticket_id, kind)
         SELECT run_id, id, 'build' FROM factory_tickets",
        "INSERT INTO factory_requests (run_id, kind, title, purpose)
         SELECT id, 'escalation', 't', 'gate' FROM factory_runs",
        "INSERT INTO factory_requests (run_id, ticket_id, kind, title, purpose)
         SELECT run_id, id, 'escalation', 't', 'approve_pr' FROM factory_tickets",
    ] {
        sqlx::query(insert).execute(api.db()).await.unwrap();
        let second = sqlx::query(insert).execute(api.db()).await.unwrap_err();
        let second = second.into_database_error().unwrap();
        assert!(second.is_unique_violation(), "{insert}: {second}");
    }
}
