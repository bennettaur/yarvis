//! A `PrCodeSource` held in memory, for tests of the code that reads a pull
//! request through one: evidence, asks, tours and guided reviews.

use std::collections::HashMap;
use std::sync::Mutex;

use serde_json::json;

use super::source::{CodeHit, DirEntry, PrCodeSource, PrSourceError, SourceResult, Upstack};
use super::types::{
    CheckAnnotation, CheckItem, CheckRunOutput, PrDetail, PrFile, PrRef, ScanAlert, TicketRef,
};

type Answer<T> = Box<dyn Fn() -> Result<T, PrSourceError> + Send + Sync>;
type ById<T> = Box<dyn Fn(i64) -> Result<T, PrSourceError> + Send + Sync>;

/// Each capability answers from its field. Calls to `file_diff` and
/// `check_run_annotations` are recorded, so a test can say what was read.
pub struct FakeSource {
    pub pr_ref: PrRef,
    pub detail: PrDetail,
    pub files: Vec<PrFile>,
    /// File contents at the head, by path; a missing path reads as "".
    pub contents: HashMap<String, String>,
    /// Patches `file_diff` returns, by path. A missing path fails the read.
    pub diffs: HashMap<String, String>,
    /// The CI checks, when they differ from `detail.checks` (Azure's policies).
    pub ci_checks: Option<Vec<CheckItem>>,
    pub outputs: Answer<Option<Vec<CheckRunOutput>>>,
    pub annotations: ById<Vec<CheckAnnotation>>,
    pub alerts: Answer<Option<Vec<ScanAlert>>>,
    pub diff_reads: Mutex<Vec<String>>,
    pub annotation_reads: Mutex<Vec<i64>>,
}

/// A PR detail with nothing in it but `head_sha` and `title`.
pub fn detail(head_sha: &str, title: &str) -> PrDetail {
    serde_json::from_value(json!({
        "number": 1, "title": title, "body": "", "state": "OPEN", "draft": false,
        "author": "someone", "baseRef": "main", "headRef": "feature", "fromFork": false,
        "headSha": head_sha, "additions": 0, "deletions": 0, "mergeable": "MERGEABLE",
        "hasConflicts": false, "mergeMethods": [], "autoMergeEnabled": false,
        "canEnableAutoMerge": false, "canDisableAutoMerge": false, "checks": [],
        "reviewThreads": [], "reviewers": [],
    }))
    .expect("a PrDetail")
}

impl FakeSource {
    pub fn new(detail: PrDetail) -> Self {
        Self {
            pr_ref: PrRef::Github {
                owner: "o".into(),
                repo: "r".into(),
                number: 1,
            },
            detail,
            files: Vec::new(),
            contents: HashMap::new(),
            diffs: HashMap::new(),
            ci_checks: None,
            outputs: Box::new(|| Ok(Some(Vec::new()))),
            annotations: Box::new(|_| Ok(Vec::new())),
            alerts: Box::new(|| Ok(Some(Vec::new()))),
            diff_reads: Mutex::default(),
            annotation_reads: Mutex::default(),
        }
    }
}

fn ready<'a, T: Send + 'a>(value: Result<T, PrSourceError>) -> SourceResult<'a, T> {
    Box::pin(async move { value })
}

impl PrCodeSource for FakeSource {
    fn pr_ref(&self) -> &PrRef {
        &self.pr_ref
    }

    fn detail(&self) -> SourceResult<'_, PrDetail> {
        ready(Ok(self.detail.clone()))
    }

    fn files(&self) -> SourceResult<'_, Vec<PrFile>> {
        ready(Ok(self.files.clone()))
    }

    fn file_diff<'a>(&'a self, path: &'a str) -> SourceResult<'a, PrFile> {
        self.diff_reads.lock().unwrap().push(path.to_string());
        let found = self.diffs.get(path).map(|patch| PrFile {
            filename: path.to_string(),
            previous_filename: None,
            status: "modified".into(),
            additions: 0,
            deletions: 0,
            patch: Some(patch.clone()),
        });
        ready(found.ok_or_else(|| PrSourceError::Failed(format!("no diff for {path}"))))
    }

    fn read_file<'a>(&'a self, path: &'a str) -> SourceResult<'a, String> {
        ready(Ok(self.contents.get(path).cloned().unwrap_or_default()))
    }

    fn list_dir<'a>(&'a self, _path: &'a str) -> SourceResult<'a, Vec<DirEntry>> {
        ready(Ok(Vec::new()))
    }

    fn search_code<'a>(
        &'a self,
        _query: &'a str,
        _limit: Option<u32>,
    ) -> SourceResult<'a, Option<Vec<CodeHit>>> {
        ready(Ok(Some(Vec::new())))
    }

    fn search_scope(&self) -> &'static str {
        ""
    }

    fn ci_checks(&self) -> SourceResult<'_, Vec<CheckItem>> {
        let checks = self
            .ci_checks
            .clone()
            .unwrap_or_else(|| self.detail.checks.clone());
        ready(Ok(checks))
    }

    fn check_run_outputs<'a>(
        &'a self,
        _head_sha: &'a str,
    ) -> SourceResult<'a, Option<Vec<CheckRunOutput>>> {
        ready((self.outputs)())
    }

    fn check_run_annotations(&self, check_run_id: i64) -> SourceResult<'_, Vec<CheckAnnotation>> {
        self.annotation_reads.lock().unwrap().push(check_run_id);
        ready((self.annotations)(check_run_id))
    }

    fn code_scanning_alerts(&self) -> SourceResult<'_, Option<Vec<ScanAlert>>> {
        ready((self.alerts)())
    }

    fn linked_tickets(&self) -> SourceResult<'_, Vec<TicketRef>> {
        ready(Ok(Vec::new()))
    }

    fn upstack_layers(&self) -> SourceResult<'_, Option<Upstack>> {
        ready(Ok(None))
    }
}
