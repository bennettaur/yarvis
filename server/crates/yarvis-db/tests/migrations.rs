//! Needs `TEST_DATABASE_URL`, with a role that may create databases: the
//! Drizzle tests need a `public` schema of their own.

use sqlx::Executor;
use sqlx::postgres::PgPool;
use yarvis_db::{Db, testing};

/// Every table's columns, indexes, constraints, enums, sequences, triggers and
/// functions, schema names stripped, sorted, so two schemas built different
/// ways can be compared.
async fn describe(pool: &PgPool, schema: &str) -> Vec<String> {
    let columns: Vec<(String, String, String, String, Option<String>)> = sqlx::query_as(
        "SELECT table_name::text, column_name::text, udt_name::text, is_nullable::text, \
                column_default::text \
         FROM information_schema.columns WHERE table_schema = $1",
    )
    .bind(schema)
    .fetch_all(pool)
    .await
    .unwrap();
    let indexes: Vec<String> =
        sqlx::query_scalar("SELECT indexdef::text FROM pg_indexes WHERE schemaname = $1")
            .bind(schema)
            .fetch_all(pool)
            .await
            .unwrap();
    let constraints: Vec<(String, String)> = sqlx::query_as(
        "SELECT conrelid::regclass::text, pg_get_constraintdef(c.oid) \
         FROM pg_constraint c JOIN pg_namespace n ON n.oid = c.connamespace \
         WHERE n.nspname = $1",
    )
    .bind(schema)
    .fetch_all(pool)
    .await
    .unwrap();
    let enums: Vec<(String, String)> = sqlx::query_as(
        "SELECT t.typname::text, e.enumlabel::text \
         FROM pg_enum e JOIN pg_type t ON t.oid = e.enumtypid \
         JOIN pg_namespace n ON n.oid = t.typnamespace \
         WHERE n.nspname = $1 ORDER BY t.typname, e.enumsortorder",
    )
    .bind(schema)
    .fetch_all(pool)
    .await
    .unwrap();
    let sequences: Vec<(String, String, String, String, String, String)> = sqlx::query_as(
        "SELECT sequence_name::text, data_type::text, start_value::text, minimum_value::text, \
                maximum_value::text, increment::text \
         FROM information_schema.sequences WHERE sequence_schema = $1",
    )
    .bind(schema)
    .fetch_all(pool)
    .await
    .unwrap();
    let triggers: Vec<(String, String)> = sqlx::query_as(
        "SELECT tgrelid::regclass::text, pg_get_triggerdef(t.oid) \
         FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = $1 AND NOT t.tgisinternal",
    )
    .bind(schema)
    .fetch_all(pool)
    .await
    .unwrap();
    let functions: Vec<String> = sqlx::query_scalar(
        "SELECT pg_get_functiondef(p.oid) FROM pg_proc p \
         JOIN pg_namespace n ON n.oid = p.pronamespace \
         WHERE n.nspname = $1 AND p.prokind IN ('f', 'p')",
    )
    .bind(schema)
    .fetch_all(pool)
    .await
    .unwrap();
    let strip = |s: &str| {
        s.replace(&format!("\"{schema}\"."), "")
            .replace(&format!("{schema}."), "")
    };
    // Labels stay in sort order: a reordered enum changes how it compares.
    let mut enum_labels: Vec<(String, Vec<String>)> = Vec::new();
    for (name, label) in enums {
        match enum_labels.last_mut() {
            Some((last, labels)) if *last == name => labels.push(label),
            _ => enum_labels.push((name, vec![label])),
        }
    }
    let mut all: Vec<String> = columns
        .into_iter()
        .filter(|(table, ..)| table != "_sqlx_migrations")
        .map(|(t, c, ty, null, default)| strip(&format!("column {t}.{c} {ty} {null} {default:?}")))
        .chain(indexes.iter().map(|i| strip(&format!("index {i}"))))
        .chain(
            constraints
                .iter()
                .map(|(t, c)| strip(&format!("constraint {t} {c}"))),
        )
        .chain(
            enum_labels
                .iter()
                .map(|(name, labels)| strip(&format!("enum {name} {labels:?}"))),
        )
        .chain(sequences.iter().map(|(name, ty, start, min, max, inc)| {
            strip(&format!("sequence {name} {ty} {start} {min} {max} {inc}"))
        }))
        .chain(
            triggers
                .iter()
                .map(|(t, def)| strip(&format!("trigger {t} {def}"))),
        )
        .chain(functions.iter().map(|f| strip(&format!("function {f}"))))
        .filter(|line| !line.contains("_sqlx_migrations"))
        .collect();
    all.sort();
    all
}

/// A new, empty database, for tests that need `public` to themselves.
struct TestDatabase {
    admin: PgPool,
    name: String,
    url: String,
}

impl TestDatabase {
    async fn new() -> Self {
        let admin = PgPool::connect(&testing::test_database_url())
            .await
            .unwrap();
        let name = format!(
            "yarvis_dbtest_db_{}_{:08x}",
            yarvis_db::testing::now_ms(),
            rand::random::<u32>()
        );
        admin
            .execute(sqlx::AssertSqlSafe(format!("CREATE DATABASE \"{name}\"")))
            .await
            .unwrap();
        let mut url = url::Url::parse(&testing::test_database_url()).unwrap();
        url.set_path(&name);
        Self {
            admin,
            name,
            url: url.to_string(),
        }
    }

    /// Drops the database, closing whatever pools are still open on it.
    async fn cleanup(self) {
        let _ = self
            .admin
            .execute(sqlx::AssertSqlSafe(format!(
                "DROP DATABASE IF EXISTS \"{}\" WITH (FORCE)",
                self.name
            )))
            .await;
        self.admin.close().await;
    }
}

/// Builds `public` the way the sidecar did, up to and including migration
/// `through`: Drizzle's statements, recorded in Drizzle's table.
async fn migrate_like_drizzle(pool: &PgPool, through: usize) {
    pool.execute(
        "CREATE EXTENSION IF NOT EXISTS vector; CREATE SCHEMA IF NOT EXISTS drizzle; \
         CREATE TABLE IF NOT EXISTS drizzle.__drizzle_migrations \
         (id SERIAL PRIMARY KEY, hash text NOT NULL, created_at bigint)",
    )
    .await
    .unwrap();
    for (when, _, sql) in &yarvis_db::legacy::LEGACY_MIGRATIONS[..=through] {
        for statement in sql.split(yarvis_db::legacy::BREAKPOINT) {
            sqlx::raw_sql(sqlx::AssertSqlSafe(statement))
                .execute(pool)
                .await
                .unwrap();
        }
        sqlx::query("INSERT INTO drizzle.__drizzle_migrations (hash, created_at) VALUES ('', $1)")
            .bind(*when)
            .execute(pool)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn a_new_schema_gets_the_baseline_and_migrating_again_is_a_no_op() {
    let db = testing::db().await;
    let pool = db.pool().unwrap();
    let tables: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.tables \
         WHERE table_schema = $1 AND table_name <> '_sqlx_migrations'",
    )
    .bind(db.schema())
    .fetch_one(pool)
    .await
    .unwrap();
    // The baseline's table count. Update it when a migration adds a table.
    assert_eq!(tables, 65);
    let triggers: Vec<String> = sqlx::query_scalar(
        "SELECT t.tgname::text FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = $1 AND NOT t.tgisinternal",
    )
    .bind(db.schema())
    .fetch_all(pool)
    .await
    .unwrap();
    // Catalog order isn't defined.
    let mut triggers = triggers;
    triggers.sort();
    assert_eq!(
        triggers,
        ["alarms_notify_change", "attention_items_notify_change"]
    );
    db.migrate().await.unwrap();
}

/// A migrated database with nothing from Drizzle, to compare the others to.
async fn fresh_schema() -> (TestDatabase, Db, Vec<String>) {
    let database = TestDatabase::new().await;
    let db = Db::connect_lazy(&database.url).unwrap();
    db.migrate().await.unwrap();
    let description = describe(db.pool().unwrap(), "public").await;
    assert!(!description.is_empty());
    (database, db, description)
}

/// A database Drizzle migrated through `cutoff` (an index into the legacy
/// migrations), with the pool it was built on.
async fn drizzle_database(cutoff: usize) -> (TestDatabase, PgPool) {
    let database = TestDatabase::new().await;
    let pool = PgPool::connect(&database.url).await.unwrap();
    migrate_like_drizzle(&pool, cutoff).await;
    (database, pool)
}

async fn count(pool: &PgPool, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(pool).await.unwrap()
}

#[tokio::test]
async fn a_new_database_matches_one_drizzle_fully_migrated() {
    let (fresh_database, fresh, want) = fresh_schema().await;
    let (drizzle_database, legacy_pool) =
        drizzle_database(yarvis_db::legacy::LEGACY_MIGRATIONS.len() - 1).await;
    let legacy = Db::connect_lazy(&drizzle_database.url).unwrap();
    legacy.migrate().await.unwrap();

    let got = describe(legacy.pool().unwrap(), "public").await;
    assert_eq!(got, want);

    legacy_pool.close().await;
    drop(fresh);
    drop(legacy);
    fresh_database.cleanup().await;
    drizzle_database.cleanup().await;
}

#[tokio::test]
async fn a_database_partway_through_drizzle_is_caught_up_to_the_baseline() {
    let total = yarvis_db::legacy::LEGACY_MIGRATIONS.len();
    let (fresh_database, fresh, want) = fresh_schema().await;
    for cutoff in [0, 36, 50, 59, total - 2] {
        let (database, legacy_pool) = drizzle_database(cutoff).await;
        let legacy = Db::connect_lazy(&database.url).unwrap();
        legacy.migrate().await.unwrap();
        // A second start finds the baseline recorded and applies nothing.
        legacy.migrate().await.unwrap();

        let got = describe(legacy.pool().unwrap(), "public").await;
        assert_eq!(got, want, "caught up from migration {cutoff}");
        let recorded = count(
            &legacy_pool,
            "SELECT count(*) FROM drizzle.__drizzle_migrations",
        )
        .await;
        assert_eq!(recorded as usize, total, "from migration {cutoff}");

        legacy_pool.close().await;
        drop(legacy);
        database.cleanup().await;
    }
    drop(fresh);
    fresh_database.cleanup().await;
}

#[tokio::test]
async fn two_servers_starting_together_on_a_database_partway_through_drizzle() {
    let total = yarvis_db::legacy::LEGACY_MIGRATIONS.len();
    let (fresh_database, fresh, want) = fresh_schema().await;
    let (database, legacy_pool) = drizzle_database(30).await;
    let (a, b) = (
        Db::connect_lazy(&database.url).unwrap(),
        Db::connect_lazy(&database.url).unwrap(),
    );
    let (first, second) = tokio::join!(a.migrate(), b.migrate());
    first.unwrap();
    second.unwrap();

    assert_eq!(describe(a.pool().unwrap(), "public").await, want);
    let recorded = count(
        &legacy_pool,
        "SELECT count(*) FROM drizzle.__drizzle_migrations",
    )
    .await;
    assert_eq!(recorded as usize, total);
    assert_each_migration_recorded_once(&legacy_pool).await;

    legacy_pool.close().await;
    drop((a, b, fresh));
    database.cleanup().await;
    fresh_database.cleanup().await;
}

#[tokio::test]
async fn two_servers_starting_together_on_an_empty_database() {
    let (fresh_database, fresh, want) = fresh_schema().await;
    let database = TestDatabase::new().await;
    let (a, b) = (
        Db::connect_lazy(&database.url).unwrap(),
        Db::connect_lazy(&database.url).unwrap(),
    );
    let (first, second) = tokio::join!(a.migrate(), b.migrate());
    first.unwrap();
    second.unwrap();

    assert_eq!(describe(a.pool().unwrap(), "public").await, want);
    assert_each_migration_recorded_once(a.pool().unwrap()).await;

    drop((a, b, fresh));
    database.cleanup().await;
    fresh_database.cleanup().await;
}

/// Every migration in `migrations/` is recorded, each once, and nothing else.
async fn assert_each_migration_recorded_once(pool: &PgPool) {
    let recorded: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM public._sqlx_migrations ORDER BY version")
            .fetch_all(pool)
            .await
            .unwrap();
    assert_eq!(recorded, migration_versions());
}

/// The versions of the files in `migrations/`, from their `NNNN_` prefixes.
fn migration_versions() -> Vec<i64> {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/migrations");
    let mut versions: Vec<i64> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|entry| {
            let name = entry.unwrap().file_name().into_string().unwrap();
            let (version, _) = name.strip_suffix(".sql")?.split_once('_')?;
            version.parse().ok()
        })
        .collect();
    versions.sort();
    versions
}

#[tokio::test]
async fn a_failed_catch_up_rolls_back_every_migration_it_applied() {
    // 0065 creates `pr_update_watches` and then `stall_reminders`, both with a
    // plain CREATE TABLE. With the second already there, the migration fails
    // after the first exists, and the whole catch-up must undo it.
    let cutoff = 64;
    let (_, next_tag, _) = yarvis_db::legacy::LEGACY_MIGRATIONS[cutoff + 1];
    assert!(next_tag.starts_with("0065_"), "{next_tag}");
    let (database, pool) = drizzle_database(cutoff).await;
    pool.execute("CREATE TABLE stall_reminders (id int)")
        .await
        .unwrap();
    let before = count(&pool, "SELECT count(*) FROM drizzle.__drizzle_migrations").await;

    let db = Db::connect_lazy(&database.url).unwrap();
    let error = db.migrate().await.unwrap_err();
    assert!(error.to_string().contains(next_tag), "{error}");
    assert!(!db.is_ready());

    assert_eq!(
        count(&pool, "SELECT count(*) FROM drizzle.__drizzle_migrations").await,
        before
    );
    assert!(
        !sqlx::query_scalar::<_, bool>(
            "SELECT to_regclass('public.pr_update_watches') IS NOT NULL"
        )
        .fetch_one(&pool)
        .await
        .unwrap(),
        "the table the failed migration made first is gone"
    );
    let table_exists: bool =
        sqlx::query_scalar("SELECT to_regclass('public._sqlx_migrations') IS NOT NULL")
            .fetch_one(&pool)
            .await
            .unwrap();
    let handed_over = table_exists
        && count(
            &pool,
            "SELECT count(*) FROM public._sqlx_migrations WHERE version = 1",
        )
        .await
            > 0;
    assert!(!handed_over, "the baseline isn't marked applied");

    pool.close().await;
    drop(db);
    database.cleanup().await;
}

/// The server skips the sidecar's Drizzle migrations in production, so one
/// added there and not here would never run. A new schema change is a sqlx
/// migration; this keeps `sidecar/drizzle` from growing without one.
#[test]
fn the_frozen_drizzle_migrations_match_the_sidecars() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../sidecar/drizzle");
    let mut on_disk: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|entry| entry.unwrap().file_name().into_string().ok())
        .filter_map(|name| name.strip_suffix(".sql").map(str::to_string))
        .collect();
    on_disk.sort();
    let frozen: Vec<String> = yarvis_db::legacy::LEGACY_MIGRATIONS
        .iter()
        .map(|(_, tag, _)| tag.to_string())
        .collect();
    assert_eq!(
        on_disk, frozen,
        "sidecar/drizzle gained or lost a migration"
    );
    for (_, tag, sql) in yarvis_db::legacy::LEGACY_MIGRATIONS {
        let theirs = std::fs::read_to_string(dir.join(format!("{tag}.sql"))).unwrap();
        assert_eq!(&theirs, sql, "{tag} differs from sidecar/drizzle");
    }
}
