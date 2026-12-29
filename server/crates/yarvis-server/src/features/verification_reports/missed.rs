//! The PR comments where the report showed nothing: the user's on the PRs they
//! decided, and everyone else's on the user's own PRs. They are read from GitHub
//! or Azure DevOps when a report is made.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap};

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

/// A PR linked to a workspace, which can be someone else's.
#[derive(Debug, Clone)]
pub struct LinkedPr {
    pub checked: CheckedPr,
    /// Whether a check finished on it in the period.
    pub ran: bool,
}

impl CheckedPr {
    fn covers(&self, written: Timestamp) -> bool {
        self.since.is_none_or(|t| written.0 > t.0 + MARK_SLACK)
            && written.0 <= self.until.0 + MARK_SLACK
    }
}

/// Adds the comments to the numbers: the user's on the `decided` PRs, and
/// everyone else's on those of the `linked` ones that are the user's own.
pub async fn add_comments(
    numbers: &mut ReportNumbers,
    decided: &[CheckedPr],
    linked: &[LinkedPr],
    provider: &dyn RereviewDeps,
) {
    let linked_prs = linked.iter().map(|l| &l.checked);
    let all: BTreeMap<String, &CheckedPr> = (decided.iter().chain(linked_prs))
        .map(|checked| (key_of(&checked.pr), checked))
        .collect();
    let read = read_prs(numbers, all, provider).await;
    for checked in decided {
        let Some(read) = read.get(&key_of(&checked.pr)) else {
            continue;
        };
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
    for LinkedPr { checked, ran } in linked {
        let read = read.get(&key_of(&checked.pr));
        let Some(read) = read.filter(|read| read.is_by_user()) else {
            continue;
        };
        let found: Vec<ReviewerComment> = read
            .uncovered(checked)
            .filter(|c| !read.is_user(c.comment))
            .map(|c| ReviewerComment {
                pr: checked.label.clone(),
                author: c.comment.author.clone(),
                path: c.path.into(),
                line: c.line,
                comment: c.comment.body.clone(),
            })
            .collect();
        numbers.own_prs.retain(|p| p.label != checked.label);
        numbers.reviewers_found.retain(|f| f.pr != checked.label);
        if *ran || !found.is_empty() {
            numbers.own_prs.push(ReportPr {
                label: checked.label.clone(),
                target: pr_nav_target(&checked.pr),
            });
        }
        numbers.reviewers_found.extend(found);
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
    prs: BTreeMap<String, &CheckedPr>,
    provider: &dyn RereviewDeps,
) -> HashMap<String, ReadPr> {
    let mut viewers: HashMap<Option<&str>, Result<ProviderIdentity, String>> = HashMap::new();
    for checked in prs.values() {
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
    let reads: Vec<_> = (prs.values())
        .map(|checked| {
            let viewer = viewers[&account_of(&checked.pr)].clone();
            async move {
                let viewer = viewer?;
                let detail = provider.load_detail(&checked.pr).await?;
                Ok::<_, String>(ReadPr { viewer, detail })
            }
        })
        .collect();
    let results: Vec<_> = stream::iter(reads)
        .buffered(PRS_READ_AT_ONCE)
        .collect()
        .await;
    let mut read = HashMap::new();
    for ((key, checked), result) in prs.iter().zip(results) {
        let is_whole = match result {
            Ok(pr) => {
                let is_whole = !pr.detail.review_threads_truncated;
                read.insert(key.clone(), pr);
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
    read
}

/// The PR's key in lower case, since a repo can be registered with other
/// capitals than its checks ran with.
pub(super) fn key_of(pr: &PrRef) -> String {
    pr.key().to_lowercase()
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
