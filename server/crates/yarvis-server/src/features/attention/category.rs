//! Which category an item takes from the work stream it is about.
//! Ported from `sidecar/src/attention/category.ts`.

use sqlx::PgPool;
use uuid::Uuid;

use super::service::AttentionCategory;

/// The category a work stream gives the items raised about it, or `None`
/// when the stream is closed, missing, or has none set.
pub async fn stream_category(
    db: &PgPool,
    stream_id: Option<Uuid>,
) -> sqlx::Result<Option<AttentionCategory>> {
    let Some(stream_id) = stream_id else {
        return Ok(None);
    };
    // The open statuses, as the sidecar's `OPEN_STREAM_STATUSES` lists them.
    sqlx::query_scalar(
        "SELECT category FROM work_streams
         WHERE id = $1 AND status IN ('active', 'waiting-on-user', 'waiting-on-others')",
    )
    .bind(stream_id)
    .fetch_optional(db)
    .await
    .map(Option::flatten)
}

/// The category for something a workspace's Claude session raised: that of
/// the open work stream the workspace belongs to, else `build`, since a
/// workspace is where the user's own code gets written.
pub async fn workspace_category(
    db: &PgPool,
    workspace_id: Option<Uuid>,
) -> sqlx::Result<AttentionCategory> {
    let Some(workspace_id) = workspace_id else {
        return Ok(AttentionCategory::Build);
    };
    // The link's ref key as `refKeyOf` writes it for a workspace ref. The most
    // recently updated stream wins, as `findStreamsLinkedTo` orders them.
    let ref_key = serde_json::json!(["workspace", workspace_id.to_string()]).to_string();
    let category: Option<AttentionCategory> = sqlx::query_scalar(
        "SELECT s.category FROM work_stream_links l
         JOIN work_streams s ON s.id = l.stream_id
         WHERE l.ref_key = $1 AND s.category IS NOT NULL
           AND s.status IN ('active', 'waiting-on-user', 'waiting-on-others')
         ORDER BY s.updated_at DESC LIMIT 1",
    )
    .bind(ref_key)
    .fetch_optional(db)
    .await?;
    Ok(category.unwrap_or(AttentionCategory::Build))
}
