//! Databases Drizzle migrated, before the switch to sqlx.
//!
//! An install can be on any of Drizzle's 71 migrations. [`catch_up`] applies
//! the ones it is missing exactly as Drizzle's migrator would, so every such
//! database reaches the schema `0001_baseline` describes before the baseline
//! is marked applied. Drizzle's tracking table is left in place and never
//! written again.

use sha2::{Digest, Sha256};
use sqlx::postgres::PgPool;

pub use crate::legacy_files::LEGACY_MIGRATIONS;
use crate::{BASELINE_VERSION, DbError};

/// Held while creating the extension and catching up, so two servers starting
/// together don't both apply the same change. Any constant no other lock uses.
pub(crate) const LOCK_KEY: i64 = 0x7961_7276_6973_6462;

/// Drizzle splits a migration file into statements on this marker.
pub const BREAKPOINT: &str = "--> statement-breakpoint";

/// Applies the Drizzle migrations a Drizzle-built `public` schema is missing.
/// Answers whether the schema was built by Drizzle and hasn't been handed to
/// sqlx yet, in which case the caller marks the baseline applied.
///
/// One transaction does it all, under a transaction-scoped lock: a failure
/// leaves nothing applied or recorded, and the lock can't outlive it on a
/// pooled connection.
pub async fn catch_up(pool: &PgPool) -> Result<bool, DbError> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(LOCK_KEY)
        .execute(&mut *tx)
        .await?;
    let (has_drizzle_table, has_sqlx_table): (bool, bool) = sqlx::query_as(
        "SELECT to_regclass('drizzle.__drizzle_migrations') IS NOT NULL, \
                to_regclass('public._sqlx_migrations') IS NOT NULL",
    )
    .fetch_one(&mut *tx)
    .await?;
    if !has_drizzle_table {
        return Ok(false);
    }
    if has_sqlx_table {
        let handed_over: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM public._sqlx_migrations WHERE version = $1)",
        )
        .bind(BASELINE_VERSION)
        .fetch_one(&mut *tx)
        .await?;
        if handed_over {
            return Ok(false);
        }
    }
    // Drizzle's own rule: anything newer than the newest recorded migration.
    let last: Option<i64> =
        sqlx::query_scalar("SELECT max(created_at) FROM drizzle.__drizzle_migrations")
            .fetch_one(&mut *tx)
            .await?;
    let pending: Vec<_> = LEGACY_MIGRATIONS
        .iter()
        .filter(|(when, _, _)| last.is_none_or(|last| last < *when))
        .collect();
    if !pending.is_empty() {
        tracing::info!(
            "applying {} Drizzle migrations before switching to sqlx",
            pending.len()
        );
    }
    for (when, tag, sql) in pending {
        for statement in sql.split(BREAKPOINT) {
            sqlx::raw_sql(sqlx::AssertSqlSafe(statement))
                .execute(&mut *tx)
                .await
                .map_err(|source| DbError::Legacy { tag, source })?;
        }
        sqlx::query("INSERT INTO drizzle.__drizzle_migrations (hash, created_at) VALUES ($1, $2)")
            .bind(drizzle_hash(sql))
            .bind(*when)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(true)
}

/// What Drizzle records for a file: the hex SHA-256 of its whole text.
fn drizzle_hash(sql: &str) -> String {
    Sha256::digest(sql.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
