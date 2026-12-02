//! Needs `TEST_DATABASE_URL`, with a role that may create databases: the
//! Drizzle tests need a `public` schema of their own.

use sqlx::Executor;
use sqlx::postgres::PgPool;
use yarvis_db::{Db, testing};

/// Every table's columns and every index, schema names stripped, sorted, so
/// two schemas built different ways can be compared.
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
    let strip = |s: &str| {
        s.replace(&format!("\"{schema}\"."), "")
            .replace(&format!("{schema}."), "")
    };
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
        .filter(|line| !line.contains("_sqlx_migrations"))
        .collect();
    all.sort();
    all
}

/// A new, empty database, for tests that need `public` to themselves.
async fn fresh_database() -> (PgPool, String, String) {
    let admin = PgPool::connect(&testing::test_database_url())
        .await
        .unwrap();
    let name = format!(
        "yarvis_dbtest_db_{}_{:08x}",
        yarvis_db::now_ms(),
        rand::random::<u32>()
    );
    admin
        .execute(sqlx::AssertSqlSafe(format!("CREATE DATABASE \"{name}\"")))
        .await
        .unwrap();
    let mut url = url::Url::parse(&testing::test_database_url()).unwrap();
    url.set_path(&name);
    (admin, name, url.to_string())
}

async fn drop_database(admin: &PgPool, name: &str) {
    let _ = admin
        .execute(sqlx::AssertSqlSafe(format!(
            "DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"
        )))
        .await;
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
        for statement in sql.split("--> statement-breakpoint") {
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
    assert_eq!(tables, 65);
    db.migrate().await.unwrap();
}

#[tokio::test]
async fn a_new_database_matches_one_drizzle_fully_migrated() {
    let (admin, fresh_name, fresh_url) = fresh_database().await;
    let (_, drizzle_name, drizzle_url) = fresh_database().await;

    let fresh = Db::connect_lazy(&fresh_url).unwrap();
    fresh.migrate().await.unwrap();

    let legacy_pool = PgPool::connect(&drizzle_url).await.unwrap();
    migrate_like_drizzle(&legacy_pool, yarvis_db::legacy::LEGACY_MIGRATIONS.len() - 1).await;
    let legacy = Db::connect_lazy(&drizzle_url).unwrap();
    legacy.migrate().await.unwrap();

    let want = describe(fresh.pool().unwrap(), "public").await;
    let got = describe(legacy.pool().unwrap(), "public").await;
    assert!(!want.is_empty());
    assert_eq!(got, want);

    legacy_pool.close().await;
    drop(fresh);
    drop(legacy);
    drop_database(&admin, &fresh_name).await;
    drop_database(&admin, &drizzle_name).await;
}

#[tokio::test]
async fn a_database_partway_through_drizzle_is_caught_up_to_the_baseline() {
    let (admin, fresh_name, fresh_url) = fresh_database().await;
    let (_, drizzle_name, drizzle_url) = fresh_database().await;

    let fresh = Db::connect_lazy(&fresh_url).unwrap();
    fresh.migrate().await.unwrap();

    let legacy_pool = PgPool::connect(&drizzle_url).await.unwrap();
    migrate_like_drizzle(&legacy_pool, 40).await;
    let legacy = Db::connect_lazy(&drizzle_url).unwrap();
    legacy.migrate().await.unwrap();
    // A second start finds the baseline recorded and applies nothing.
    legacy.migrate().await.unwrap();

    let want = describe(fresh.pool().unwrap(), "public").await;
    let got = describe(legacy.pool().unwrap(), "public").await;
    assert_eq!(got, want);
    let recorded: i64 = sqlx::query_scalar("SELECT count(*) FROM drizzle.__drizzle_migrations")
        .fetch_one(&legacy_pool)
        .await
        .unwrap();
    assert_eq!(
        recorded as usize,
        yarvis_db::legacy::LEGACY_MIGRATIONS.len()
    );

    legacy_pool.close().await;
    drop(fresh);
    drop(legacy);
    drop_database(&admin, &fresh_name).await;
    drop_database(&admin, &drizzle_name).await;
}
