//! `factory_container_images`: one row per image, which a build claims
//! before it starts so only one build runs per image across instances.

use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_db::Timestamp;
use yarvis_llm::error::redact_secrets;

/// How much of a build's output a row keeps: its end, where an error is.
pub const OUTPUT_TAIL_BYTES: usize = 8 * 1024;

pub const BASE_KEY: &str = "base";

pub fn repo_key(repo_id: Uuid) -> String {
    format!("repo:{repo_id}")
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct ImageRow {
    pub key: String,
    pub image: String,
    pub repo_id: Option<Uuid>,
    pub status: String,
    pub tag: Option<String>,
    pub base_commit: Option<String>,
    pub started_at: Option<Timestamp>,
    pub finished_at: Option<Timestamp>,
    pub output: String,
    pub error: Option<String>,
}

pub async fn list_images(db: &PgPool) -> sqlx::Result<Vec<ImageRow>> {
    sqlx::query_as(
        "SELECT key, image, repo_id, status, tag, base_commit, started_at, finished_at,
                output, error
         FROM factory_container_images ORDER BY image, key",
    )
    .fetch_all(db)
    .await
}

pub async fn get_image(db: &PgPool, key: &str) -> sqlx::Result<Option<ImageRow>> {
    sqlx::query_as(
        "SELECT key, image, repo_id, status, tag, base_commit, started_at, finished_at,
                output, error
         FROM factory_container_images WHERE key = $1",
    )
    .bind(key)
    .fetch_optional(db)
    .await
}

/// Claims the image for a new build and returns the build's id, or `None`
/// while another build holds it. A claim an hour old is taken over: no
/// build runs that long, so its server stopped before finishing.
pub async fn claim(db: &PgPool, key: &str, repo_id: Option<Uuid>) -> sqlx::Result<Option<Uuid>> {
    let build_id = Uuid::new_v4();
    let image = if repo_id.is_some() { "repo" } else { "base" };
    let claimed: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO factory_container_images (key, image, repo_id, status, build_id, started_at)
         VALUES ($1, $2, $3, 'building', $4, now())
         ON CONFLICT (key) DO UPDATE
             SET status = 'building', build_id = $4, started_at = now(), finished_at = NULL,
                 output = '', error = NULL
             WHERE factory_container_images.status <> 'building'
                OR factory_container_images.started_at < now() - interval '1 hour'
         RETURNING build_id",
    )
    .bind(key)
    .bind(image)
    .bind(repo_id)
    .bind(build_id)
    .fetch_optional(db)
    .await?;
    Ok(claimed)
}

/// The end of `output`, redacted, on a character boundary.
pub fn output_tail(output: &str) -> String {
    let redacted = redact_secrets(output);
    if redacted.len() <= OUTPUT_TAIL_BYTES {
        return redacted;
    }
    let mut start = redacted.len() - OUTPUT_TAIL_BYTES;
    while !redacted.is_char_boundary(start) {
        start += 1;
    }
    redacted[start..].to_string()
}

/// Records a finished build, if it still holds the claim. A build whose
/// claim was taken over writes nothing.
pub async fn finish(
    db: &PgPool,
    key: &str,
    build_id: Uuid,
    result: Result<(String, Option<String>), String>,
    output: &str,
) -> sqlx::Result<()> {
    let output = output_tail(output);
    match result {
        Ok((tag, base_commit)) => {
            sqlx::query(
                "UPDATE factory_container_images
                 SET status = 'ready', tag = $3, base_commit = $4, finished_at = now(),
                     output = $5, error = NULL, build_id = NULL
                 WHERE key = $1 AND build_id = $2",
            )
            .bind(key)
            .bind(build_id)
            .bind(tag)
            .bind(base_commit)
            .bind(output)
            .execute(db)
            .await?;
        }
        Err(error) => {
            sqlx::query(
                "UPDATE factory_container_images
                 SET status = 'failed', finished_at = now(), output = $3, error = $4,
                     build_id = NULL
                 WHERE key = $1 AND build_id = $2",
            )
            .bind(key)
            .bind(build_id)
            .bind(output)
            .bind(redact_secrets(&error))
            .execute(db)
            .await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_output_keeps_its_end_within_the_cap() {
        let long = format!("{}é{}", "a".repeat(OUTPUT_TAIL_BYTES), "end");
        let tail = output_tail(&long);
        assert!(tail.len() <= OUTPUT_TAIL_BYTES);
        assert!(tail.ends_with("éend"));
    }
}
