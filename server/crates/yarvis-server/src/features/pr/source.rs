//! Read-only access to a pull request's code, whatever hosts it. The agent
//! tools in `pr::code_tools` are written once against `PrCodeSource`, and
//! GitHub and Azure each supply an implementation.

use std::sync::Arc;

use futures_util::future::{BoxFuture, try_join_all};
use serde::Serialize;
use tokio::sync::OnceCell;
use yarvis_forge::azure::{AzureDevOpsClient, AzureRef};
use yarvis_forge::github::{ClientError, GithubClient};
use yarvis_forge::types::pr::AllPrFiles;

use super::types::{
    CheckAnnotation, CheckItem, CheckRunOutput, EvidenceUnavailable, NO_PULL_REQUEST, PrDetail,
    PrFile, PrRef, ScanAlert, StackEntry, TicketRef,
};
use crate::AppState;
use crate::features::azure::{AzureGate, azure_client};
use crate::features::github::github_client;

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
    /// Every changed file, flagged when the provider cut the list short.
    /// Patches may be absent until `file_diff`.
    fn files(&self) -> SourceResult<'_, AllPrFiles>;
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
    state: &AppState,
    pr_ref: &PrRef,
) -> Result<Arc<dyn PrCodeSource>, String> {
    match pr_ref {
        PrRef::Github { .. } => {
            let client = github_client(state)
                .await?
                .ok_or_else(|| "github token not configured".to_string())?;
            Ok(Arc::new(GithubPrSource::new(client, pr_ref.clone())?))
        }
        PrRef::Azure { org, .. } => {
            let client = azure_client(state).await?.map_err(|gate| match gate {
                AzureGate::InvalidOrgUrl => "invalid azure org url".to_string(),
                AzureGate::MissingToken | AzureGate::MissingOrgUrl => {
                    "azure devops not configured".to_string()
                }
            })?;
            if client.org() != org {
                return Err("pull request belongs to a different azure organization".into());
            }
            Ok(Arc::new(AzurePrSource::new(client, pr_ref.clone())?))
        }
    }
}

/// Caches a fetch for the life of a source, failure included.
struct Memo<T>(OnceCell<Result<T, String>>);

impl<T: Clone> Memo<T> {
    fn new() -> Self {
        Self(OnceCell::new())
    }

    async fn get<F, E>(&self, load: F) -> Result<T, PrSourceError>
    where
        F: Future<Output = Result<T, E>>,
        E: std::fmt::Display,
    {
        self.0
            .get_or_init(|| async { load.await.map_err(|e| e.to_string()) })
            .await
            .clone()
            .map_err(PrSourceError::Failed)
    }
}

fn failed(e: impl std::fmt::Display) -> PrSourceError {
    PrSourceError::Failed(e.to_string())
}

fn github_status(e: &ClientError) -> Option<u16> {
    match e {
        ClientError::Github(e) => Some(e.status),
        _ => None,
    }
}

pub struct GithubPrSource {
    client: GithubClient,
    pr_ref: PrRef,
    owner: String,
    repo: String,
    number: i64,
    detail: Memo<PrDetail>,
    // The listing carries every changed file's full patch, so re-fetching it
    // per `read_diff` would pull the whole PR diff once per tool call.
    files: Memo<AllPrFiles>,
}

impl GithubPrSource {
    pub fn new(client: GithubClient, pr_ref: PrRef) -> Result<Self, String> {
        let PrRef::Github {
            owner,
            repo,
            number,
        } = &pr_ref
        else {
            return Err("expected a github ref".into());
        };
        Ok(Self {
            owner: owner.clone(),
            repo: repo.clone(),
            number: *number,
            client,
            pr_ref,
            detail: Memo::new(),
            files: Memo::new(),
        })
    }

    async fn head(&self) -> Result<String, PrSourceError> {
        Ok(self.load_detail().await?.head_sha)
    }

    async fn load_detail(&self) -> Result<PrDetail, PrSourceError> {
        self.detail
            .get(self.client.pr_detail(&self.owner, &self.repo, self.number))
            .await
    }

    async fn load_files(&self) -> Result<AllPrFiles, PrSourceError> {
        self.files
            .get(async {
                // Checks the list against the PR's own file count, since a PR
                // of exactly 3,000 files looks like a cut-off list otherwise.
                let listed = self
                    .client
                    .pr_files_at_head(&self.owner, &self.repo, self.number)
                    .await?;
                Ok::<_, ClientError>(AllPrFiles {
                    files: listed.files,
                    incomplete: listed.incomplete,
                })
            })
            .await
    }
}

impl PrCodeSource for GithubPrSource {
    fn pr_ref(&self) -> &PrRef {
        &self.pr_ref
    }

    fn detail(&self) -> SourceResult<'_, PrDetail> {
        Box::pin(self.load_detail())
    }

    fn files(&self) -> SourceResult<'_, AllPrFiles> {
        Box::pin(self.load_files())
    }

    /// GitHub returns every patch in the file listing, so the diff is a
    /// lookup rather than a request.
    fn file_diff<'a>(&'a self, path: &'a str) -> SourceResult<'a, PrFile> {
        Box::pin(async move {
            let listed = self.load_files().await?;
            let missing = if listed.incomplete {
                "is not in the file list, which GitHub cut short, so its diff can't be read"
            } else {
                "is not changed by this pull request"
            };
            listed
                .files
                .into_iter()
                .find(|f| f.filename == path)
                .ok_or_else(|| failed(format!("{path} {missing}")))
        })
    }

    fn read_file<'a>(&'a self, path: &'a str) -> SourceResult<'a, String> {
        Box::pin(async move {
            let head = self.head().await?;
            self.client
                .file_content(&self.owner, &self.repo, path, &head)
                .await
                .map_err(failed)
        })
    }

    fn list_dir<'a>(&'a self, path: &'a str) -> SourceResult<'a, Vec<DirEntry>> {
        Box::pin(async move {
            let head = self.head().await?;
            let entries = self
                .client
                .list_dir(&self.owner, &self.repo, path, &head)
                .await
                .map_err(failed)?;
            Ok(entries
                .into_iter()
                .map(|e| DirEntry {
                    path: e.path,
                    kind: e.kind,
                })
                .collect())
        })
    }

    fn search_code<'a>(
        &'a self,
        query: &'a str,
        limit: Option<u32>,
    ) -> SourceResult<'a, Option<Vec<CodeHit>>> {
        Box::pin(async move {
            let hits = self
                .client
                .search_code(&self.owner, &self.repo, query, limit.unwrap_or(10).into())
                .await
                .map_err(failed)?;
            Ok(Some(
                hits.into_iter()
                    .map(|h| CodeHit {
                        path: h.path,
                        fragments: Some(h.fragments),
                    })
                    .collect(),
            ))
        })
    }

    fn search_scope(&self) -> &'static str {
        "the repository's default branch (not this pull request's head)"
    }

    fn ci_checks(&self) -> SourceResult<'_, Vec<CheckItem>> {
        Box::pin(async move { Ok(self.load_detail().await?.checks) })
    }

    fn check_run_outputs<'a>(
        &'a self,
        head_sha: &'a str,
    ) -> SourceResult<'a, Option<Vec<CheckRunOutput>>> {
        Box::pin(async move {
            match self
                .client
                .commit_check_runs(&self.owner, &self.repo, head_sha)
                .await
            {
                Ok(runs) => Ok(Some(runs)),
                // A fine-grained token can't be granted the Checks permission.
                Err(e) if github_status(&e) == Some(403) => Err(EvidenceUnavailable(
                    "The configured GitHub token can't read check runs, so their annotations aren't shown.".into(),
                )
                .into()),
                Err(e) => Err(failed(e)),
            }
        })
    }

    fn check_run_annotations(&self, check_run_id: i64) -> SourceResult<'_, Vec<CheckAnnotation>> {
        Box::pin(async move {
            self.client
                .check_run_annotations(&self.owner, &self.repo, check_run_id)
                .await
                .map_err(failed)
        })
    }

    fn code_scanning_alerts(&self) -> SourceResult<'_, Option<Vec<ScanAlert>>> {
        Box::pin(async move {
            match self
                .client
                .pr_code_scanning_alerts(&self.owner, &self.repo, self.number)
                .await
            {
                Ok(alerts) => Ok(Some(alerts)),
                Err(e) => Err(match github_status(&e) {
                    Some(403) => EvidenceUnavailable(
                        "The configured GitHub token can't read code scanning alerts. A classic token needs the repo or security_events scope, a fine-grained one \"Code scanning alerts: Read\".".into(),
                    )
                    .into(),
                    // GitHub answers 404 when code scanning isn't set up.
                    Some(404) => EvidenceUnavailable(
                        "Code scanning isn't set up for this repository.".into(),
                    )
                    .into(),
                    _ => failed(e),
                }),
            }
        })
    }

    fn linked_tickets(&self) -> SourceResult<'_, Vec<TicketRef>> {
        Box::pin(async move {
            let issues = self
                .client
                .pr_closing_issues(&self.owner, &self.repo, self.number)
                .await
                .map_err(failed)?;
            Ok(issues
                .into_iter()
                .map(|i| TicketRef::Github {
                    owner: i.owner,
                    repo: i.repo,
                    number: i.number,
                })
                .collect())
        })
    }

    fn upstack_layers(&self) -> SourceResult<'_, Option<Upstack>> {
        Box::pin(async move {
            let (detail, stack) = tokio::try_join!(self.load_detail(), async {
                self.client
                    .pr_stack(&self.owner, &self.repo, self.number)
                    .await
                    .map_err(failed)
            })?;
            let above = layers_above(stack.entries, &detail.head_ref);
            let layers = try_join_all(above.into_iter().map(|e| async move {
                let all = self
                    .client
                    .all_pr_files(&self.owner, &self.repo, e.number)
                    .await
                    .map_err(failed)?;
                Ok::<_, PrSourceError>(UpstackLayer {
                    number: e.number,
                    url: e.url,
                    files: all.files,
                    incomplete: all.incomplete,
                    stale: e.needs_update,
                })
            }))
            .await?;
            Ok(Some(Upstack {
                head_sha: detail.head_sha,
                layers,
            }))
        })
    }
}

/// The open PRs stacked directly on a PR: the ones targeting its head branch.
fn layers_above(entries: Vec<StackEntry>, head_ref: &str) -> Vec<StackEntry> {
    entries
        .into_iter()
        .filter(|e| e.base_ref == head_ref && e.state == "open" && e.number != NO_PULL_REQUEST)
        .collect()
}

pub struct AzurePrSource {
    client: AzureDevOpsClient,
    pr_ref: PrRef,
    // The client already holds the org, so its ref is the rest of the triple.
    az_ref: AzureRef,
    detail: Memo<PrDetail>,
}

impl AzurePrSource {
    pub fn new(client: AzureDevOpsClient, pr_ref: PrRef) -> Result<Self, String> {
        let PrRef::Azure {
            project,
            repo,
            pr_id,
            ..
        } = &pr_ref
        else {
            return Err("expected an azure ref".into());
        };
        Ok(Self {
            az_ref: AzureRef {
                project: project.clone(),
                repo: repo.clone(),
                pr_id: *pr_id,
            },
            client,
            pr_ref,
            detail: Memo::new(),
        })
    }

    async fn load_detail(&self) -> Result<PrDetail, PrSourceError> {
        self.detail.get(self.client.pr_detail(&self.az_ref)).await
    }

    async fn head(&self) -> Result<String, PrSourceError> {
        Ok(self.load_detail().await?.head_sha)
    }
}

impl PrCodeSource for AzurePrSource {
    fn pr_ref(&self) -> &PrRef {
        &self.pr_ref
    }

    fn detail(&self) -> SourceResult<'_, PrDetail> {
        Box::pin(self.load_detail())
    }

    fn files(&self) -> SourceResult<'_, AllPrFiles> {
        Box::pin(async move { self.client.pr_files(&self.az_ref).await.map_err(failed) })
    }

    fn file_diff<'a>(&'a self, path: &'a str) -> SourceResult<'a, PrFile> {
        Box::pin(async move {
            self.client
                .pr_file_diff(&self.az_ref, path, None)
                .await
                .map_err(failed)
        })
    }

    fn read_file<'a>(&'a self, path: &'a str) -> SourceResult<'a, String> {
        Box::pin(async move {
            let head = self.head().await?;
            self.client
                .file_content(&self.az_ref, path, &head)
                .await
                .map_err(failed)
        })
    }

    fn list_dir<'a>(&'a self, path: &'a str) -> SourceResult<'a, Vec<DirEntry>> {
        Box::pin(async move {
            let head = self.head().await?;
            let entries = self
                .client
                .list_dir(&self.az_ref, path, &head)
                .await
                .map_err(failed)?;
            Ok(entries
                .into_iter()
                .map(|e| DirEntry {
                    path: e.path,
                    kind: e.kind,
                })
                .collect())
        })
    }

    fn search_code<'a>(
        &'a self,
        query: &'a str,
        limit: Option<u32>,
    ) -> SourceResult<'a, Option<Vec<CodeHit>>> {
        Box::pin(async move {
            let hits = self
                .client
                .search_code(&self.az_ref, query, limit.map(|l| l as usize))
                .await
                .map_err(failed)?;
            Ok(hits.map(|hits| {
                hits.into_iter()
                    .map(|h| CodeHit {
                        path: h.path,
                        fragments: None,
                    })
                    .collect()
            }))
        })
    }

    fn search_scope(&self) -> &'static str {
        "the repository, via Azure DevOps code search"
    }

    /// A minimum-reviewers policy reads as rejected until someone approves,
    /// which isn't CI failing, so this skips reviewer policies.
    fn ci_checks(&self) -> SourceResult<'_, Vec<CheckItem>> {
        Box::pin(async move {
            self.client
                .pr_ci_checks_for(&self.az_ref)
                .await
                .map_err(failed)
        })
    }

    fn check_run_outputs<'a>(
        &'a self,
        _head_sha: &'a str,
    ) -> SourceResult<'a, Option<Vec<CheckRunOutput>>> {
        Box::pin(async { Ok(None) })
    }

    /// Never asked, since there are no check runs to annotate.
    fn check_run_annotations(&self, _check_run_id: i64) -> SourceResult<'_, Vec<CheckAnnotation>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn code_scanning_alerts(&self) -> SourceResult<'_, Option<Vec<ScanAlert>>> {
        Box::pin(async { Ok(None) })
    }

    fn linked_tickets(&self) -> SourceResult<'_, Vec<TicketRef>> {
        Box::pin(async move {
            let ids = self
                .client
                .pr_work_item_ids(&self.az_ref)
                .await
                .map_err(failed)?;
            Ok(ids.into_iter().map(|id| TicketRef::Azure { id }).collect())
        })
    }

    fn upstack_layers(&self) -> SourceResult<'_, Option<Upstack>> {
        Box::pin(async { Ok(None) })
    }
}

#[cfg(test)]
mod tests {
    use yarvis_forge::types::pr::ChecksSummary;

    use super::*;

    fn entry(number: i64, base_ref: &str, state: &str) -> StackEntry {
        StackEntry {
            pr_ref: PrRef::Github {
                owner: "o".into(),
                repo: "r".into(),
                number,
            },
            number,
            title: String::new(),
            url: format!("u{number}"),
            base_ref: base_ref.into(),
            head_ref: format!("b{number}"),
            head_sha: String::new(),
            state: state.into(),
            merged: false,
            draft: false,
            queued: false,
            checks: ChecksSummary {
                total: 0,
                success: 0,
                failure: 0,
                pending: 0,
            },
            review_decision: None,
            is_current: false,
            needs_update: number == 5,
            status_known: true,
        }
    }

    #[test]
    fn takes_the_layers_above_from_the_open_prs_that_target_this_ones_head_branch() {
        let entries = vec![
            entry(1, "main", "open"),
            entry(5, "feature", "open"),
            entry(6, "feature", "closed"),
            entry(0, "feature", "open"),
            entry(7, "b5", "open"),
        ];
        let above = layers_above(entries, "feature");
        assert_eq!(above.iter().map(|e| e.number).collect::<Vec<_>>(), [5]);
        assert!(above[0].needs_update);
    }
}
