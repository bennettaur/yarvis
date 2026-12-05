//! Saved Azure DevOps PR searches and starred PRs, persisted in Postgres.
//! Ported from `sidecar/src/azure/service.ts`.

use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_db::Timestamp;

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct AzureDevopsFilter {
    pub id: Uuid,
    pub name: String,
    /// "mine" or "review".
    pub scope: String,
    pub project: Option<String>,
    pub created_at: Timestamp,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct AzureDevopsStar {
    pub id: Uuid,
    pub org: String,
    pub project: String,
    pub repo: String,
    pub pr_id: i32,
    pub title: Option<String>,
    pub url: Option<String>,
    pub created_at: Timestamp,
}

pub async fn list_filters(db: &PgPool) -> sqlx::Result<Vec<AzureDevopsFilter>> {
    sqlx::query_as("SELECT * FROM azure_devops_filters ORDER BY created_at DESC")
        .fetch_all(db)
        .await
}

pub async fn create_filter(
    db: &PgPool,
    name: &str,
    scope: &str,
    project: Option<&str>,
) -> sqlx::Result<AzureDevopsFilter> {
    sqlx::query_as(
        "INSERT INTO azure_devops_filters (name, scope, project) VALUES ($1, $2, $3) RETURNING *",
    )
    .bind(name)
    .bind(scope)
    .bind(project)
    .fetch_one(db)
    .await
}

pub async fn delete_filter(db: &PgPool, id: Uuid) -> sqlx::Result<bool> {
    let deleted = sqlx::query("DELETE FROM azure_devops_filters WHERE id = $1")
        .bind(id)
        .execute(db)
        .await?;
    Ok(deleted.rows_affected() > 0)
}

pub async fn list_stars(db: &PgPool) -> sqlx::Result<Vec<AzureDevopsStar>> {
    sqlx::query_as("SELECT * FROM azure_devops_stars ORDER BY created_at DESC")
        .fetch_all(db)
        .await
}

pub struct StarInput<'a> {
    pub org: &'a str,
    pub project: &'a str,
    pub repo: &'a str,
    pub pr_id: i32,
    pub title: Option<&'a str>,
    pub url: Option<&'a str>,
}

/// Starring a PR twice keeps one row: the unique index on the PR absorbs it.
pub async fn add_star(db: &PgPool, input: StarInput<'_>) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO azure_devops_stars (org, project, repo, pr_id, title, url)
         VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT DO NOTHING",
    )
    .bind(input.org)
    .bind(input.project)
    .bind(input.repo)
    .bind(input.pr_id)
    .bind(input.title)
    .bind(input.url)
    .execute(db)
    .await?;
    Ok(())
}

pub async fn remove_star(
    db: &PgPool,
    org: &str,
    project: &str,
    repo: &str,
    pr_id: i32,
) -> sqlx::Result<bool> {
    let deleted = sqlx::query(
        "DELETE FROM azure_devops_stars WHERE org = $1 AND project = $2 AND repo = $3 AND pr_id = $4",
    )
    .bind(org)
    .bind(project)
    .bind(repo)
    .bind(pr_id)
    .execute(db)
    .await?;
    Ok(deleted.rows_affected() > 0)
}
