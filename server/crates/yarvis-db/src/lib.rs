//! The app's data: chat, memory, workspaces, PR caches and the rest. It lives
//! in the `public` schema of the shared Postgres, beside the server's own
//! `yarvis_server` schema.
//!
//! The schema is managed by sqlx migrations in `migrations/`. `0001_baseline`
//! is the schema Drizzle's 71 migrations had built, dumped once. A database
//! Drizzle already migrated is caught up on Drizzle's own terms first
//! ([`legacy`]), then has the baseline marked applied without running it.

pub mod legacy;
mod legacy_files;
mod time;

pub use time::Timestamp;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use sqlx::migrate::Migrator;
use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions};
use sqlx::{Connection, Executor};

/// Every route and background job shares these, and most queries are short.
/// 16 of them, plus the one yarvis-server's `db_notify` holds for as long as
/// it LISTENs.
pub const MAX_CONNECTIONS: u32 = 17;

/// A connection idle longer than this is pinged before it is handed out, in
/// case Postgres restarted under it. Pinging every one would add a round trip
/// to every query.
const PING_IF_IDLE_FOR: Duration = Duration::from_secs(30);

/// Long enough to ride out a burst, short enough that a stuck pool shows up
/// as an error rather than a hung request.
const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(10);

/// The cap on `migrate_with_retry`'s doubling delay between tries.
const MAX_RETRY_DELAY: Duration = Duration::from_secs(30);

/// The migration a schema Drizzle built is marked as having applied.
const BASELINE_VERSION: i64 = 1;

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("the database isn't available")]
    Unavailable,
    #[error("{0}")]
    Config(String),
    #[error(transparent)]
    Sqlx(#[from] sqlx::Error),
    #[error(transparent)]
    Migrate(#[from] sqlx::migrate::MigrateError),
    #[error("Drizzle migration {tag} failed: {source}")]
    Legacy {
        tag: &'static str,
        #[source]
        source: sqlx::Error,
    },
}

impl DbError {
    /// Whether this is Postgres not answering, which is worth retrying.
    pub fn is_unavailable(&self) -> bool {
        let is_connection_error =
            |e: &sqlx::Error| matches!(e, sqlx::Error::Io(_) | sqlx::Error::PoolTimedOut);
        match self {
            Self::Unavailable => true,
            Self::Sqlx(e) | Self::Legacy { source: e, .. } => is_connection_error(e),
            Self::Migrate(
                sqlx::migrate::MigrateError::Execute(e)
                | sqlx::migrate::MigrateError::ExecuteMigration(e, _),
            ) => is_connection_error(e),
            _ => false,
        }
    }
}

#[derive(Clone)]
pub struct Db {
    pool: PgPool,
    /// `None` for `public`, the production schema. Tests get a schema each.
    schema: Option<Arc<str>>,
    /// Set once the migrations have run, so nothing reads a half-made schema.
    ready: Arc<AtomicBool>,
}

impl Db {
    /// A pool on the `public` schema that connects on first use, so the
    /// server can listen before Postgres is up. Run [`Db::migrate`] before
    /// using it.
    pub fn connect_lazy(url: &str) -> Result<Self, DbError> {
        Self::connect_lazy_in(url, None)
    }

    /// A database that never becomes ready, for a server that has none yet.
    /// Every query is refused with [`DbError::Unavailable`].
    pub fn unavailable() -> Self {
        Self::connect_lazy("postgres://localhost/unconfigured").expect("a fixed, valid URL")
    }

    fn connect_lazy_in(url: &str, schema: Option<&str>) -> Result<Self, DbError> {
        let options: PgConnectOptions = url.parse().map_err(|_| {
            DbError::Config("the database URL isn't a valid postgres:// URL".into())
        })?;
        // Pinned even for `public`: the role's default path starts with
        // `"$user"`, and a role named `yarvis_server` would otherwise resolve
        // `events` to the server's own table. `public` stays on a test
        // schema's path for pgvector's type and operators.
        let set_path = match schema {
            Some(schema) => {
                check_schema_name(schema)?;
                format!("SET search_path TO \"{schema}\", public")
            }
            None => "SET search_path TO public".to_string(),
        };
        let pool = PgPoolOptions::new()
            .max_connections(MAX_CONNECTIONS)
            .acquire_timeout(ACQUIRE_TIMEOUT)
            .test_before_acquire(false)
            .before_acquire(|conn, meta| {
                Box::pin(async move {
                    if meta.idle_for > PING_IF_IDLE_FOR {
                        conn.ping().await?;
                    }
                    Ok(true)
                })
            })
            .after_connect(move |conn, _| {
                let set_path = set_path.clone();
                Box::pin(async move {
                    conn.execute(sqlx::AssertSqlSafe(set_path)).await?;
                    Ok(())
                })
            });
        Ok(Self {
            pool: pool.connect_lazy_with(options),
            schema: schema.map(Into::into),
            ready: Arc::default(),
        })
    }

    /// Migrates, retrying with backoff while Postgres is unreachable. Gives up
    /// after `limit`, or never without one. Any other failure returns at once.
    pub async fn migrate_with_retry(&self, limit: Option<Duration>) -> Result<(), DbError> {
        let deadline = limit.map(|limit| tokio::time::Instant::now() + limit);
        let mut delay = Duration::from_secs(1);
        loop {
            match self.migrate().await {
                Ok(()) => return Ok(()),
                Err(e) if e.is_unavailable() => {
                    if deadline.is_some_and(|d| tokio::time::Instant::now() + delay > d) {
                        return Err(e);
                    }
                    tracing::warn!("waiting for the database: {e}; retrying in {delay:?}");
                    tokio::time::sleep(delay).await;
                    delay = (delay * 2).min(MAX_RETRY_DELAY);
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// Brings the schema up to date. Safe to run from two processes at once.
    pub async fn migrate(&self) -> Result<(), DbError> {
        self.migrate_through(None).await
    }

    /// Runs the migrations up to and including `last`, or all of them.
    async fn migrate_through(&self, last: Option<i64>) -> Result<(), DbError> {
        // Every schema's tables use pgvector, and the extension lives in
        // `public` whichever schema the tables go in. Under the lock because
        // two concurrent `IF NOT EXISTS` creates can still collide.
        let mut tx = self.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(legacy::LOCK_KEY)
            .execute(&mut *tx)
            .await?;
        tx.execute("CREATE EXTENSION IF NOT EXISTS vector WITH SCHEMA public")
            .await?;
        tx.commit().await?;
        let mut migrator = migrator();
        if let Some(last) = last {
            let kept: Vec<_> = migrator
                .migrations
                .iter()
                .filter(|m| m.version <= last)
                .cloned()
                .collect();
            migrator.migrations = kept.into();
        }
        // Schema-qualified, so it can never resolve to the server's own
        // `yarvis_server._sqlx_migrations`.
        migrator.dangerous_set_table_name(format!("\"{}\"._sqlx_migrations", self.schema()));
        if let Some(schema) = &self.schema {
            migrator.create_schema(schema.to_string());
        } else if legacy::catch_up(&self.pool).await? {
            // Drizzle built this schema, so the baseline is already in place.
            // Two servers can both get here; `skip` takes the migrator's lock
            // and passes over a version already recorded.
            migrator.skip(&self.pool, Some(BASELINE_VERSION)).await?;
        }
        migrator.run(&self.pool).await?;
        self.ready.store(true, Ordering::Release);
        Ok(())
    }

    /// Uses the schema as it is, for a command that may run from a branch,
    /// whose own migrations must not reach the user's database. Refuses one
    /// that hasn't had the migration `needed`.
    pub async fn open_without_migrating(&self, needed: i64) -> Result<(), DbError> {
        let applied: Result<bool, sqlx::Error> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT EXISTS (SELECT 1 FROM \"{}\"._sqlx_migrations WHERE version = $1 AND success)",
            self.schema()
        )))
        .bind(needed)
        .fetch_one(&self.pool)
        .await;
        match applied {
            Ok(true) => {
                self.ready.store(true, Ordering::Release);
                Ok(())
            }
            // No migrations table at all: a database Yarvis never set up.
            Err(sqlx::Error::Database(e)) if e.code().as_deref() != Some("42P01") => {
                Err(sqlx::Error::Database(e).into())
            }
            Ok(false) | Err(sqlx::Error::Database(_)) => Err(DbError::Config(
                "this database is from an older Yarvis; start this version of the app once first"
                    .into(),
            )),
            Err(e) => Err(e.into()),
        }
    }

    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }

    /// The pool, once migrated.
    pub fn pool(&self) -> Result<&PgPool, DbError> {
        if self.is_ready() {
            Ok(&self.pool)
        } else {
            Err(DbError::Unavailable)
        }
    }

    /// The schema the tables are in, for the rare query that has to name it.
    pub fn schema(&self) -> &str {
        self.schema.as_deref().unwrap_or("public")
    }
}

/// Every file in `migrations/`, embedded at build time. The number before the
/// first `_` is the version. Append only: an applied migration's text is
/// checksummed, so editing one fails every database that ran it.
fn migrator() -> Migrator {
    sqlx::migrate!("./migrations")
}

/// The schema name goes into SQL unescaped, so only plain names are allowed.
fn check_schema_name(schema: &str) -> Result<(), DbError> {
    let plain = !schema.is_empty()
        && schema != "public"
        && !schema.starts_with("pg_")
        && schema.len() <= 63
        && schema.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
        && schema
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if plain {
        Ok(())
    } else {
        Err(DbError::Config(format!(
            "{schema:?} isn't a plain schema name"
        )))
    }
}

/// Databases for tests: most get a migrated clone of a template (see
/// [`testing::cloned_database`]), and a migration test a schema of its own in
/// `TEST_DATABASE_URL`.
/// Behind the `testing` feature so none of it ships in the server.
#[cfg(any(test, feature = "testing"))]
pub mod testing {
    mod clones;

    use super::*;

    pub use clones::cloned_database;

    pub fn now_ms() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0)
    }

    const PREFIX: &str = "yarvis_dbtest_";

    /// The app's schema in a clone. Not `public`, so code that wrongly names
    /// `public` still fails a test.
    const CLONE_SCHEMA: &str = "yarvis_dbtest";

    /// Schemas older than this are dropped when a test starts, so the ones a
    /// finished run left behind don't pile up.
    const STALE_AFTER_MS: i64 = 60 * 60 * 1000;

    pub fn test_database_url() -> String {
        std::env::var("TEST_DATABASE_URL").unwrap_or_else(|_| {
            panic!(
                "set TEST_DATABASE_URL to a Postgres database the tests may create schemas in, \
                 with a role that may create databases, such as postgres://localhost:5432/yarvis_test"
            )
        })
    }

    /// A database on a new, empty schema, migrated only up to and including
    /// `version`, for testing what a later migration does to existing rows.
    /// Call [`Db::migrate`] to run the rest.
    pub async fn db_migrated_through(version: i64) -> Db {
        let schema = new_schema().await;
        let db = Db::connect_lazy_in(&test_database_url(), Some(&schema)).unwrap();
        db.migrate_through(Some(version))
            .await
            .expect("couldn't migrate the test schema");
        db
    }

    /// A migrated, empty database of the calling test's own.
    pub async fn db() -> Db {
        let url = cloned_database(&template_contents(), async |url| {
            migrate_template(&url).await;
        })
        .await;
        db_on_clone(&url)
    }

    /// What decides what [`migrate_template`] makes, for [`cloned_database`].
    pub fn template_contents() -> Vec<Vec<u8>> {
        let mut contents = vec![CLONE_SCHEMA.as_bytes().to_vec()];
        for migration in migrator().iter() {
            contents.push(migration.version.to_le_bytes().to_vec());
            contents.push(migration.checksum.to_vec());
        }
        contents
    }

    /// Runs the app's migrations in the database at `url`.
    pub async fn migrate_template(url: &str) {
        let db = Db::connect_lazy_in(url, Some(CLONE_SCHEMA)).unwrap();
        db.migrate()
            .await
            .expect("couldn't migrate the template database");
        db.pool.close().await;
    }

    /// The app's data in a clone of a database [`migrate_template`] migrated.
    pub fn db_on_clone(url: &str) -> Db {
        let db = Db::connect_lazy_in(url, Some(CLONE_SCHEMA)).unwrap();
        db.ready.store(true, Ordering::Release);
        db
    }

    pub async fn new_schema() -> String {
        drop_stale_schemas().await;
        let suffix: String = (0..6)
            .map(|_| format!("{:02x}", rand::random::<u8>()))
            .collect();
        format!("{PREFIX}{}_{suffix}", now_ms())
    }

    /// Best effort: a schema left behind only costs space.
    async fn drop_stale_schemas() {
        let Ok(pool) = PgPool::connect(&test_database_url()).await else {
            return;
        };
        let schemas: Vec<String> = sqlx::query_scalar(
            "SELECT nspname::text FROM pg_namespace WHERE nspname LIKE 'yarvis\\_dbtest\\_%'",
        )
        .fetch_all(&pool)
        .await
        .unwrap_or_default();
        let cutoff = now_ms() - STALE_AFTER_MS;
        for schema in schemas {
            let created = schema
                .strip_prefix(PREFIX)
                .and_then(|rest| rest.split('_').next())
                .and_then(|ms| ms.parse::<i64>().ok());
            if created.is_some_and(|ms| ms < cutoff) && check_schema_name(&schema).is_ok() {
                let _ = pool
                    .execute(sqlx::AssertSqlSafe(format!(
                        "DROP SCHEMA IF EXISTS \"{schema}\" CASCADE"
                    )))
                    .await;
            }
        }
        pool.close().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn migrating_with_retry_gives_up_on_an_unreachable_database() {
        let db = Db::connect_lazy("postgres://127.0.0.1:1/x").unwrap();
        let error = db
            .migrate_with_retry(Some(Duration::from_millis(500)))
            .await
            .unwrap_err();
        assert!(error.is_unavailable(), "{error:?}");
        assert!(!db.is_ready());
    }

    #[tokio::test]
    async fn opening_without_migrating_needs_the_migration_and_applies_none() {
        let migrated = testing::db_migrated_through(168).await;
        let open = |schema: &str| Db::connect_lazy_in(&testing::test_database_url(), Some(schema));
        let older = open(migrated.schema()).unwrap();
        for db in [&older, &open(&testing::new_schema().await).unwrap()] {
            let refused = db.open_without_migrating(169).await.unwrap_err();
            assert!(refused.to_string().contains("older Yarvis"), "{refused}");
            assert!(!db.is_ready());
        }
        older.open_without_migrating(168).await.unwrap();
        let newest: i64 = sqlx::query_scalar("SELECT max(version) FROM _sqlx_migrations")
            .fetch_one(older.pool().unwrap())
            .await
            .unwrap();
        assert_eq!(newest, 168);
    }

    #[test]
    fn only_plain_schema_names_are_accepted() {
        let too_long = "a".repeat(64);
        let longest = "a".repeat(63);
        for (name, ok) in [
            ("a_1", true),
            ("_x", true),
            (longest.as_str(), true),
            ("public", false),
            ("pg_x", false),
            ("A", false),
            ("a\"b", false),
            ("1a", false),
            (too_long.as_str(), false),
            ("", false),
        ] {
            assert_eq!(check_schema_name(name).is_ok(), ok, "{name:?}");
        }
    }
}
