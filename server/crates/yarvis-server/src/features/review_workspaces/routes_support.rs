//! Request checks the since-review, re-review and feedback routes share with
//! `routes.rs`.

use uuid::Uuid;

use super::service::ReviewWorkspaceError;
use crate::error::{ApiError, ApiResult};
use crate::features::QueryPairs;
use crate::features::parse_uuid;
use crate::features::pr::types::is_commit_sha;

/// Both ids of a PR path, checked as uuids so a malformed one is a 400 rather
/// than a Postgres cast error.
pub fn pr_ids(raw_ws: &str, raw_pr: &str) -> ApiResult<(Uuid, Uuid)> {
    let ws =
        parse_uuid(raw_ws).ok_or_else(|| ApiError::bad_request("invalid review workspace id"))?;
    let pr = parse_uuid(raw_pr).ok_or_else(|| ApiError::bad_request("invalid pull request id"))?;
    Ok((ws, pr))
}

pub fn fail(e: ReviewWorkspaceError) -> ApiError {
    if e.status().is_none() {
        tracing::error!("[review-workspaces] {e}");
    }
    e.into()
}

/// `?from=`, which has to be a full commit sha when given.
pub fn from_query(query: &QueryPairs) -> ApiResult<Option<String>> {
    match query.get("from") {
        None => Ok(None),
        Some(from) if is_commit_sha(from) => Ok(Some(from.to_string())),
        Some(_) => Err(ApiError::bad_request("from must be a full commit sha")),
    }
}
