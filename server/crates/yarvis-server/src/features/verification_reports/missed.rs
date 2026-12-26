//! The user's own PR comments where the report showed nothing, read from
//! GitHub or Azure DevOps when a report is made.

use std::collections::HashMap;
use std::collections::hash_map::Entry;

use futures_util::{StreamExt, stream};
use serde::{Deserialize, Serialize};
use yarvis_db::Timestamp;
use yarvis_forge::types::pr::{DiffSide, PrRef, ReviewThread};

use super::numbers::{MARK_SLACK, ReportNumbers};
use crate::features::reflections::gather::same_spot;
use crate::features::review_workspaces::drafts::REPORT_COMMENT_MARK;
use crate::features::review_workspaces::rereview::run::RereviewDeps;
use crate::features::review_workspaces::rereview::{ProviderIdentity, same_identity};

/// Both providers limit how much is asked at once.
const PRS_READ_AT_ONCE: usize = 4;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MissedComment {
    /// The PR's label.
    pub pr: String,
    pub path: String,
    pub line: Option<i64>,
    pub comment: String,
}

/// A decided PR that had a report, and what its comments are held against.
#[derive(Debug, Clone)]
pub struct CheckedPr {
    pub pr: PrRef,
    pub label: String,
    /// The decision before this one. An earlier report had the comments up to it.
    pub since: Option<Timestamp>,
    pub decided_at: Timestamp,
    /// The path and line of every problem shown, at any commit.
    pub spots: Vec<(Option<String>, Option<i64>)>,
}

impl CheckedPr {
    fn covers(&self, written: Timestamp) -> bool {
        self.since.is_none_or(|t| written.0 > t.0 + MARK_SLACK)
            && written.0 <= self.decided_at.0 + MARK_SLACK
    }
}

/// Adds the comments on `prs` to the numbers. A PR that can't be read is
/// named rather than failing the report: one the user lost access to would
/// hold up every later try.
pub async fn add_missed_comments(
    numbers: &mut ReportNumbers,
    prs: &[CheckedPr],
    provider: &dyn RereviewDeps,
) {
    let mut viewers: HashMap<Option<&str>, Result<ProviderIdentity, String>> = HashMap::new();
    for checked in prs {
        if let Entry::Vacant(entry) = viewers.entry(account_of(&checked.pr)) {
            entry.insert(provider.viewer(&checked.pr).await);
        }
    }
    for (account, viewer) in &viewers {
        let name = account.map_or("GitHub", |_| "Azure DevOps");
        if viewer.is_err() && !numbers.accounts_unread.iter().any(|a| a == name) {
            numbers.accounts_unread.push(name.into());
        }
    }
    numbers.accounts_unread.sort();
    let reads: Vec<_> = (prs.iter())
        .map(|checked| {
            let viewer = viewers[&account_of(&checked.pr)].as_ref();
            missed_on(checked, viewer, provider)
        })
        .collect();
    let read: Vec<_> = stream::iter(reads)
        .buffered(PRS_READ_AT_ONCE)
        .collect()
        .await;
    for (checked, read) in prs.iter().zip(read) {
        let is_whole = match read {
            Ok((missed, is_whole)) => {
                // A PR read in part before is read whole again.
                numbers.missed.retain(|m| m.pr != checked.label);
                numbers.missed.extend(missed);
                is_whole
            }
            Err(e) => {
                tracing::warn!("[reflect] couldn't read a PR's comments: {e}");
                false
            }
        };
        if !is_whole {
            numbers.comments_unread.push(checked.label.clone());
        }
    }
}

/// What the user's identity belongs to: GitHub, or one Azure organization.
fn account_of(pr: &PrRef) -> Option<&str> {
    match pr {
        PrRef::Github { .. } => None,
        PrRef::Azure { org, .. } => Some(org),
    }
}

/// The user's comments the report missed on one PR, and whether every thread
/// was read.
async fn missed_on(
    checked: &CheckedPr,
    viewer: Result<&ProviderIdentity, &String>,
    provider: &dyn RereviewDeps,
) -> Result<(Vec<MissedComment>, bool), String> {
    let viewer = viewer.map_err(String::clone)?;
    let detail = provider.load_detail(&checked.pr).await?;
    // Notes on the user's own PR are for its reviewers.
    if same_identity(&detail.author, detail.author_id.as_deref(), viewer) {
        return Ok((Vec::new(), true));
    }
    let threads = detail.review_threads.iter();
    let missed = threads.filter_map(|t| missed_in(t, checked, viewer));
    Ok((missed.collect(), !detail.review_threads_truncated))
}

/// A thread's first comment, when the user wrote it and no problem was shown
/// there. A reply isn't a new problem.
fn missed_in(
    thread: &ReviewThread,
    checked: &CheckedPr,
    viewer: &ProviderIdentity,
) -> Option<MissedComment> {
    let path = thread.path.as_deref()?;
    let first = thread.comments.first()?;
    // Azure numbers a thread's comments from 1, so this is a reply to one that
    // was deleted.
    let is_reply = matches!(checked.pr, PrRef::Azure { .. }) && first.id != "1";
    // The old file's lines aren't the ones a report names.
    let is_new_side = thread.side == DiffSide::Right;
    let line = thread.line.filter(|_| is_new_side);
    // Code pushed since moves a thread, but not what the report said then.
    let (start, end) = match thread.original_line {
        Some(end) => (thread.original_start_line, Some(end)),
        None => {
            let starts_new = thread.start_side != Some(DiffSide::Left);
            (thread.start_line.filter(|_| starts_new), thread.line)
        }
    };
    let end = end.filter(|_| is_new_side);
    let is_theirs = same_identity(&first.author, first.author_id.as_deref(), viewer);
    let is_in_time = Timestamp::parse(&first.created_at).is_some_and(|at| checked.covers(at));
    // Posted from the report, whose line can have moved since.
    let is_from_report = first.body.contains(REPORT_COMMENT_MARK);
    let was_shown = checked.spots.iter().any(|(shown_path, shown_line)| {
        let nearest = match (start, end, *shown_line) {
            (Some(start), Some(end), Some(shown)) if start <= end => Some(shown.clamp(start, end)),
            _ => end,
        };
        same_spot((shown_path.as_deref(), *shown_line), (Some(path), nearest))
    });
    if is_reply || !is_theirs || !is_in_time || is_from_report || was_shown {
        return None;
    }
    Some(MissedComment {
        pr: checked.label.clone(),
        path: path.into(),
        line,
        comment: first.body.clone(),
    })
}
