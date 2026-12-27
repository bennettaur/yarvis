//! The PR comments where the report showed nothing: the user's on the PRs they
//! decided, and everyone else's on the user's own PRs. They are read from GitHub
//! or Azure DevOps when a report is made.

use std::collections::HashMap;
use std::collections::hash_map::Entry;

use futures_util::{StreamExt, stream};
use serde::{Deserialize, Serialize};
use yarvis_db::Timestamp;
use yarvis_forge::types::pr::{DiffSide, PrRef, ReviewComment, ReviewThread};

use super::numbers::{MARK_SLACK, ReportNumbers, ReportPr};
use crate::features::attention::nav_target::pr_nav_target;
use crate::features::reflections::gather::same_spot;
use crate::features::review_workspaces::drafts::REPORT_COMMENT_MARK;
use crate::features::review_workspaces::rereview::run::RereviewDeps;
use crate::features::review_workspaces::rereview::{
    ProviderIdentity, RereviewDetail, same_identity,
};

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

/// What someone else, or a bot, wrote on one of the user's own PRs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewerComment {
    /// The PR's label.
    pub pr: String,
    pub author: String,
    pub path: String,
    pub line: Option<i64>,
    pub comment: String,
}

/// A PR that had a report, and what its comments are held against.
#[derive(Debug, Clone)]
pub struct CheckedPr {
    pub pr: PrRef,
    pub label: String,
    /// Comments up to here don't count: an earlier report had them, or the
    /// checks hadn't run yet.
    pub since: Option<Timestamp>,
    pub until: Timestamp,
    /// The path and line of every problem shown, at any commit.
    pub spots: Vec<(Option<String>, Option<i64>)>,
}

impl CheckedPr {
    fn covers(&self, written: Timestamp) -> bool {
        self.since.is_none_or(|t| written.0 > t.0 + MARK_SLACK)
            && written.0 <= self.until.0 + MARK_SLACK
    }
}

/// Adds the user's comments on `prs`, the ones they decided, to the numbers.
pub async fn add_missed_comments(
    numbers: &mut ReportNumbers,
    prs: &[CheckedPr],
    provider: &dyn RereviewDeps,
) {
    let read = read_prs(numbers, prs, provider).await;
    for (checked, read) in prs.iter().zip(read) {
        let Some(read) = read else { continue };
        // A PR read in part before is read whole again.
        numbers.missed.retain(|m| m.pr != checked.label);
        // Notes on the user's own PR are for its reviewers.
        if read.is_by_user() {
            continue;
        }
        let uncovered = read.uncovered(checked).filter(|c| read.is_user(c.comment));
        numbers.missed.extend(uncovered.map(|c| MissedComment {
            pr: checked.label.clone(),
            path: c.path.into(),
            line: c.line,
            comment: c.comment.body.clone(),
        }));
    }
}

/// Adds what other people and bots wrote on those of `prs` that are the user's
/// own to the numbers.
pub async fn add_reviewer_comments(
    numbers: &mut ReportNumbers,
    prs: &[CheckedPr],
    provider: &dyn RereviewDeps,
) {
    let read = read_prs(numbers, prs, provider).await;
    for (checked, read) in prs.iter().zip(read) {
        let Some(read) = read.filter(ReadPr::is_by_user) else {
            continue;
        };
        numbers.reviewers_found.retain(|f| f.pr != checked.label);
        if !numbers.own_prs.iter().any(|p| p.label == checked.label) {
            numbers.own_prs.push(ReportPr {
                label: checked.label.clone(),
                target: pr_nav_target(&checked.pr),
            });
        }
        let uncovered = read.uncovered(checked).filter(|c| !read.is_user(c.comment));
        numbers
            .reviewers_found
            .extend(uncovered.map(|c| ReviewerComment {
                pr: checked.label.clone(),
                author: c.comment.author.clone(),
                path: c.path.into(),
                line: c.line,
                comment: c.comment.body.clone(),
            }));
    }
}

struct ReadPr {
    viewer: ProviderIdentity,
    detail: RereviewDetail,
}

/// A thread's first comment, where no problem was shown.
struct Uncovered<'a> {
    path: &'a str,
    line: Option<i64>,
    comment: &'a ReviewComment,
}

impl ReadPr {
    fn is_by_user(&self) -> bool {
        let detail = &self.detail;
        same_identity(&detail.author, detail.author_id.as_deref(), &self.viewer)
    }

    fn is_user(&self, comment: &ReviewComment) -> bool {
        same_identity(&comment.author, comment.author_id.as_deref(), &self.viewer)
    }

    fn uncovered<'a>(&'a self, checked: &'a CheckedPr) -> impl Iterator<Item = Uncovered<'a>> {
        let threads = self.detail.review_threads.iter();
        threads.filter_map(|t| uncovered_in(t, checked))
    }
}

/// Reads each PR's comments. One that can't be read, or not whole, is named in
/// the numbers rather than failing the report: one the user lost access to
/// would hold up every later try.
async fn read_prs(
    numbers: &mut ReportNumbers,
    prs: &[CheckedPr],
    provider: &dyn RereviewDeps,
) -> Vec<Option<ReadPr>> {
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
            let viewer = viewers[&account_of(&checked.pr)].clone();
            async move {
                let viewer = viewer?;
                let detail = provider.load_detail(&checked.pr).await?;
                Ok::<_, String>(ReadPr { viewer, detail })
            }
        })
        .collect();
    let read: Vec<_> = stream::iter(reads)
        .buffered(PRS_READ_AT_ONCE)
        .collect()
        .await;
    let mut whole_or_part = Vec::new();
    for (checked, read) in prs.iter().zip(read) {
        let read = read
            .inspect_err(|e| tracing::warn!("[reflect] couldn't read a PR's comments: {e}"))
            .ok();
        let is_whole = (read.as_ref()).is_some_and(|r| !r.detail.review_threads_truncated);
        if !is_whole && !numbers.comments_unread.contains(&checked.label) {
            numbers.comments_unread.push(checked.label.clone());
        }
        whole_or_part.push(read);
    }
    whole_or_part
}

/// What the user's identity belongs to: GitHub, or one Azure organization.
fn account_of(pr: &PrRef) -> Option<&str> {
    match pr {
        PrRef::Github { .. } => None,
        PrRef::Azure { org, .. } => Some(org),
    }
}

/// A thread's first comment, when it was written in time and no problem was
/// shown there. A reply isn't a new problem.
fn uncovered_in<'a>(thread: &'a ReviewThread, checked: &CheckedPr) -> Option<Uncovered<'a>> {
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
    if is_reply || !is_in_time || is_from_report || was_shown {
        return None;
    }
    Some(Uncovered {
        path,
        line,
        comment: first,
    })
}
