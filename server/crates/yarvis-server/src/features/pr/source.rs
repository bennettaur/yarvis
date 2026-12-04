//! Read-only access to a pull request's code, whatever hosts it. The agent
//! tools in `pr::code_tools` are written once against `PrCodeSource`, and
//! GitHub and Azure each supply an implementation.

use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde::Serialize;

use super::types::{
    CheckAnnotation, CheckItem, CheckRunOutput, EvidenceUnavailable, PrDetail, PrFile, PrRef,
    ScanAlert, TicketRef,
};
use crate::AppState;

pub type SourceResult<'a, T> = BoxFuture<'a, Result<T, PrSourceError>>;

#[derive(Debug, thiserror::Error)]
pub enum PrSourceError {
    /// The provider has this evidence but won't show it to the configured
    /// token. The message is user-facing.
    #[error(transparent)]
    Unavailable(#[from] EvidenceUnavailable),
    #[error("{0}")]
    Failed(String),
}

/// A capability a provider lacks resolves to `None`, never an error, so a
/// caller can say so. Implementations memoize `detail` and `files` for the
/// source's life, since a dozen tool calls each need them.
pub trait PrCodeSource: Send + Sync {
    fn pr_ref(&self) -> &PrRef;
    fn detail(&self) -> SourceResult<'_, PrDetail>;
    /// Patches may be absent until `file_diff`.
    fn files(&self) -> SourceResult<'_, Vec<PrFile>>;
    fn file_diff<'a>(&'a self, path: &'a str) -> SourceResult<'a, PrFile>;
    /// The file at the PR head, or "" when it isn't there.
    fn read_file<'a>(&'a self, path: &'a str) -> SourceResult<'a, String>;
    fn list_dir<'a>(&'a self, path: &'a str) -> SourceResult<'a, Vec<DirEntry>>;
    /// `None` when the provider can't search (Azure's search is an optional
    /// extension).
    fn search_code<'a>(
        &'a self,
        query: &'a str,
        limit: Option<u32>,
    ) -> SourceResult<'a, Option<Vec<CodeHit>>>;
    /// What `search_code` covers, so a caller can qualify its results.
    fn search_scope(&self) -> &'static str;
    /// CI checks only. Narrower than `detail().checks` on Azure.
    fn ci_checks(&self) -> SourceResult<'_, Vec<CheckItem>>;
    /// `None` on Azure, whose policy checks carry only a status.
    fn check_run_outputs<'a>(
        &'a self,
        head_sha: &'a str,
    ) -> SourceResult<'a, Option<Vec<CheckRunOutput>>>;
    fn check_run_annotations(&self, check_run_id: i64) -> SourceResult<'_, Vec<CheckAnnotation>>;
    /// `None` when the provider has none; `Unavailable` when it won't show them.
    fn code_scanning_alerts(&self) -> SourceResult<'_, Option<Vec<ScanAlert>>>;
    fn linked_tickets(&self) -> SourceResult<'_, Vec<TicketRef>>;
    /// `None` on Azure, which doesn't track stacks.
    fn upstack_layers(&self) -> SourceResult<'_, Option<Upstack>>;
}

#[derive(Debug, Clone, Serialize)]
pub struct DirEntry {
    pub path: String,
    /// The provider's entry type ("file", "dir", ...).
    #[serde(rename = "type")]
    pub kind: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CodeHit {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fragments: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Upstack {
    pub head_sha: String,
    pub layers: Vec<UpstackLayer>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UpstackLayer {
    pub number: i64,
    pub url: String,
    pub files: Vec<PrFile>,
    /// The provider stopped listing the layer's files before the end.
    pub incomplete: bool,
    /// Not built on this PR's current head, so its line numbers don't match.
    pub stale: bool,
}

/// Builds the source from the configured credentials. The Azure org is
/// bound from Settings, not trusted from the ref, so a ref naming another
/// org is refused. The error is a user-facing reason ("github token not
/// configured").
pub async fn pr_source_for(
    _state: &AppState,
    _pr_ref: &PrRef,
) -> Result<Arc<dyn PrCodeSource>, String> {
    unimplemented!("pr: pr_source_for")
}
