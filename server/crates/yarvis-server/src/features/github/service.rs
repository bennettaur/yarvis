//! Saved PR search filters and starred PRs, persisted in Postgres.
//! Ported from `sidecar/src/github/service.ts`.

use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_db::Timestamp;

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct GithubFilter {
    pub id: Uuid,
    pub name: String,
    pub query: String,
    pub created_at: Timestamp,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct GithubStar {
    pub id: Uuid,
    pub owner: String,
    pub repo: String,
    pub number: i32,
    pub title: Option<String>,
    pub url: Option<String>,
    pub created_at: Timestamp,
}

pub async fn list_filters(db: &PgPool) -> sqlx::Result<Vec<GithubFilter>> {
    sqlx::query_as("SELECT * FROM github_filters ORDER BY created_at DESC")
        .fetch_all(db)
        .await
}

pub async fn create_filter(db: &PgPool, name: &str, query: &str) -> sqlx::Result<GithubFilter> {
    sqlx::query_as("INSERT INTO github_filters (name, query) VALUES ($1, $2) RETURNING *")
        .bind(name)
        .bind(query)
        .fetch_one(db)
        .await
}

pub async fn delete_filter(db: &PgPool, id: Uuid) -> sqlx::Result<bool> {
    let deleted = sqlx::query("DELETE FROM github_filters WHERE id = $1")
        .bind(id)
        .execute(db)
        .await?;
    Ok(deleted.rows_affected() > 0)
}

pub async fn list_stars(db: &PgPool) -> sqlx::Result<Vec<GithubStar>> {
    sqlx::query_as("SELECT * FROM github_stars ORDER BY created_at DESC")
        .fetch_all(db)
        .await
}

pub struct StarInput<'a> {
    pub owner: &'a str,
    pub repo: &'a str,
    pub number: i32,
    pub title: Option<&'a str>,
    pub url: Option<&'a str>,
}

/// Starring a PR twice keeps one row: the unique index on the PR absorbs it.
pub async fn add_star(db: &PgPool, input: StarInput<'_>) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO github_stars (owner, repo, number, title, url)
         VALUES ($1, $2, $3, $4, $5) ON CONFLICT DO NOTHING",
    )
    .bind(input.owner)
    .bind(input.repo)
    .bind(input.number)
    .bind(input.title)
    .bind(input.url)
    .execute(db)
    .await?;
    Ok(())
}

pub async fn remove_star(db: &PgPool, owner: &str, repo: &str, number: i32) -> sqlx::Result<bool> {
    let deleted =
        sqlx::query("DELETE FROM github_stars WHERE owner = $1 AND repo = $2 AND number = $3")
            .bind(owner)
            .bind(repo)
            .bind(number)
            .execute(db)
            .await?;
    Ok(deleted.rows_affected() > 0)
}
