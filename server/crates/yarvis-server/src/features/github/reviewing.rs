//! The "Reviewing" list: PRs the user has actually engaged with, as opposed to
//! ones merely requested of them. Two signals feed it:
//!
//! - the local `pr.viewed` event log, which records every PR opened in Yarvis;
//! - GitHub's own record of the user's comments and submitted reviews.
//!
//! The union is then split into work still owed (`in_progress`) and work that
//! has landed or been signed off (`complete`), so the UI can collapse the
//! latter.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Duration, Utc};
use serde::Serialize;
use serde_json::Value;
use sqlx::PgPool;
use yarvis_db::Timestamp;
use yarvis_forge::github::{ClientError, GithubClient, PrNumberRef};
use yarvis_forge::types::pr::{PrInvolvement, ReviewerState};

use crate::features::events::{EventType, ListEvents, list_events};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewingList {
    pub in_progress: Vec<PrInvolvement>,
    pub complete: Vec<PrInvolvement>,
}

/// Ceiling on how many viewed-but-not-otherwise-found PRs get refreshed from
/// GitHub. They all travel in one aliased GraphQL request, so this bounds that
/// request's size rather than a request count.
const MAX_VIEWED_LOOKUPS: usize = 40;

/// Upper bound on the event rows scanned for viewed PRs within the lookback.
const MAX_VIEWED_EVENTS: i64 = 500;

/// How many hits each involvement search returns.
const INVOLVEMENT_SEARCH_LIMIT: i64 = 50;

#[derive(Debug)]
pub enum ReviewingError {
    Github(ClientError),
    Db(sqlx::Error),
}

fn involvement_key(owner: &str, repo: &str, number: i64) -> String {
    format!("{owner}/{repo}#{number}")
}

/// Pulls the GitHub PR refs out of `pr.viewed` event payloads, keeping the
/// given order and dropping duplicates. Payloads are checked field by field
/// because the event log accepts any JSON object: a row written by an older
/// build (or by hand) may not carry a usable ref at all.
///
/// Azure PRs are skipped: this list is GitHub-only, since the comment and
/// review half of it has no Azure DevOps equivalent wired up.
pub fn viewed_refs_from_events<'a>(
    payloads: impl IntoIterator<Item = Option<&'a Value>>,
) -> Vec<PrNumberRef> {
    let mut seen = HashSet::new();
    let mut refs = Vec::new();
    for payload in payloads {
        let Some(r) = payload.and_then(|p| p.get("ref")) else {
            continue;
        };
        if r.get("provider").and_then(Value::as_str) != Some("github") {
            continue;
        }
        let (Some(owner), Some(repo), Some(number)) = (
            r.get("owner").and_then(Value::as_str),
            r.get("repo").and_then(Value::as_str),
            r.get("number").and_then(Value::as_i64),
        ) else {
            continue;
        };
        if seen.insert(involvement_key(owner, repo, number)) {
            refs.push(PrNumberRef {
                owner: owner.to_string(),
                repo: repo.to_string(),
                number,
            });
        }
    }
    refs
}

/// The GitHub PRs viewed in Yarvis since `since`, most recently viewed first.
pub async fn list_viewed_github_prs(
    db: &PgPool,
    since: DateTime<Utc>,
) -> sqlx::Result<Vec<PrNumberRef>> {
    let rows = list_events(
        db,
        &ListEvents {
            types: vec![EventType::PrViewed],
            since: Some(Timestamp(since)),
            limit: Some(MAX_VIEWED_EVENTS),
            ..ListEvents::default()
        },
    )
    .await?;
    Ok(viewed_refs_from_events(
        rows.iter().map(|row| row.payload.as_ref()),
    ))
}

/// A review is done when the PR is out of the author's hands (merged or
/// closed) or when the viewer's most recent verdict was an approval. Only the
/// latest verdict counts: an approval followed by a change request puts the
/// viewer back on the hook.
pub fn is_review_complete(item: &PrInvolvement) -> bool {
    if is_merged_or_closed(item) {
        return true;
    }
    item.my_review_states.last() == Some(&ReviewerState::Approved)
}

/// Out of the author's hands, whatever the viewer's review said.
pub fn is_merged_or_closed(item: &PrInvolvement) -> bool {
    item.merged || item.summary.state == "closed"
}

fn updated_at_millis(item: &PrInvolvement) -> i64 {
    DateTime::parse_from_rfc3339(&item.summary.updated_at)
        .map(|t| t.timestamp_millis())
        .unwrap_or(0)
}

/// Splits the candidate PRs into the two halves the UI renders, newest-updated
/// first, dropping the viewer's own PRs. The searches already exclude those,
/// but the viewed-event refs don't: opening your own PR in Yarvis records the
/// same `pr.viewed` event as opening anyone else's.
pub fn partition_involvement(items: Vec<PrInvolvement>, viewer_login: &str) -> ReviewingList {
    let (mut complete, mut in_progress): (Vec<_>, Vec<_>) = items
        .into_iter()
        .filter(|item| item.summary.author != viewer_login)
        .partition(is_review_complete);
    // Stable, so PRs updated at the same moment keep their order.
    in_progress.sort_by_key(|item| std::cmp::Reverse(updated_at_millis(item)));
    complete.sort_by_key(|item| std::cmp::Reverse(updated_at_millis(item)));
    ReviewingList {
        in_progress,
        complete,
    }
}

pub async fn get_reviewing_list(
    db: &PgPool,
    gh: &GithubClient,
    viewer_login: &str,
    lookback_days: i64,
    now: DateTime<Utc>,
) -> Result<ReviewingList, ReviewingError> {
    let since = now - Duration::days(lookback_days);
    // GitHub search's `updated:` qualifier takes a bare date, not a timestamp.
    let updated_since = format!("updated:>={}", since.format("%Y-%m-%d"));

    // `-author:@me` keeps the user's own PRs out: those live on the "My PRs"
    // tab, and every comment they leave on their own PR would otherwise land here.
    let commented_query = format!("is:pr -author:@me commenter:@me {updated_since}");
    let reviewed_query = format!("is:pr -author:@me reviewed-by:@me {updated_since}");
    let (commented, reviewed, viewed) = tokio::join!(
        gh.search_involvement(&commented_query, viewer_login, INVOLVEMENT_SEARCH_LIMIT),
        gh.search_involvement(&reviewed_query, viewer_login, INVOLVEMENT_SEARCH_LIMIT),
        list_viewed_github_prs(db, since),
    );
    let (commented, reviewed) = (
        commented.map_err(ReviewingError::Github)?,
        reviewed.map_err(ReviewingError::Github)?,
    );
    let viewed = viewed.map_err(ReviewingError::Db)?;

    let mut found = Found::default();
    commented
        .into_iter()
        .chain(reviewed)
        .for_each(|item| found.put(item));

    // Viewed-in-Yarvis PRs the searches didn't already cover: the user looked
    // but hasn't said anything yet, which is exactly the in-progress case.
    // Their event payload is a snapshot from view time, so refresh them.
    let missing: Vec<PrNumberRef> = viewed
        .into_iter()
        .filter(|r| !found.has(&involvement_key(&r.owner, &r.repo, r.number)))
        .take(MAX_VIEWED_LOOKUPS)
        .collect();
    if !missing.is_empty() {
        let fetched = gh
            .lookup_involvement(&missing, viewer_login)
            .await
            .map_err(ReviewingError::Github)?;
        fetched.into_iter().for_each(|item| found.put(item));
    }

    Ok(partition_involvement(found.into_items(), viewer_login))
}

/// PRs by key, keeping first-insertion order so the partition's stable sort
/// breaks ties by first appearance.
#[derive(Default)]
struct Found {
    order: Vec<String>,
    by_key: HashMap<String, PrInvolvement>,
}

impl Found {
    fn put(&mut self, item: PrInvolvement) {
        let s = &item.summary;
        let key = involvement_key(&s.owner, &s.repo, s.number);
        if !self.by_key.contains_key(&key) {
            self.order.push(key.clone());
        }
        self.by_key.insert(key, item);
    }

    fn has(&self, key: &str) -> bool {
        self.by_key.contains_key(key)
    }

    fn into_items(mut self) -> Vec<PrInvolvement> {
        self.order
            .iter()
            .filter_map(|key| self.by_key.remove(key))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use yarvis_forge::types::pr::PrSummary;

    use super::*;

    #[derive(Default)]
    struct Overrides {
        number: Option<i64>,
        author: Option<&'static str>,
        state: Option<&'static str>,
        merged: bool,
        updated_at: Option<&'static str>,
        my_review_states: Vec<ReviewerState>,
    }

    fn involvement(o: Overrides) -> PrInvolvement {
        let number = o.number.unwrap_or(1);
        PrInvolvement {
            summary: PrSummary {
                number,
                title: format!("PR {number}"),
                url: format!("https://github.com/o/r/pull/{number}"),
                owner: "o".into(),
                repo: "r".into(),
                author: o.author.unwrap_or("someone").into(),
                draft: false,
                state: o.state.unwrap_or("open").into(),
                created_at: "2026-07-01T00:00:00Z".into(),
                updated_at: o.updated_at.unwrap_or("2026-07-01T00:00:00Z").into(),
                base_ref: None,
                head_ref: None,
                closed_at: None,
            },
            merged: o.merged,
            my_review_states: o.my_review_states,
        }
    }

    fn numbers(items: &[PrInvolvement]) -> Vec<i64> {
        items.iter().map(|i| i.summary.number).collect()
    }

    fn pr(number: i64) -> PrNumberRef {
        PrNumberRef {
            owner: "o".into(),
            repo: "r".into(),
            number,
        }
    }

    #[test]
    fn keeps_github_refs_in_order_deduplicated() {
        let payloads = [
            json!({ "ref": { "provider": "github", "owner": "o", "repo": "r", "number": 2 } }),
            json!({ "ref": { "provider": "github", "owner": "o", "repo": "r", "number": 1 } }),
            json!({ "ref": { "provider": "github", "owner": "o", "repo": "r", "number": 2 } }),
        ];
        assert_eq!(
            viewed_refs_from_events(payloads.iter().map(Some)),
            vec![pr(2), pr(1)]
        );
    }

    #[test]
    fn drops_azure_refs_and_unusable_payloads() {
        let payloads = [
            Some(
                json!({ "ref": { "provider": "azure", "org": "x", "project": "p", "repo": "r", "prId": 3 } }),
            ),
            Some(Value::Null),
            None,
            Some(json!({})),
            Some(json!({ "ref": { "provider": "github", "owner": "o", "repo": "r" } })),
            Some(
                json!({ "ref": { "provider": "github", "owner": "o", "repo": "r", "number": "4" } }),
            ),
        ];
        assert!(viewed_refs_from_events(payloads.iter().map(Option::as_ref)).is_empty());
    }

    #[test]
    fn counts_merged_and_closed_prs_as_done() {
        assert!(is_review_complete(&involvement(Overrides {
            merged: true,
            state: Some("closed"),
            ..Default::default()
        })));
        assert!(is_review_complete(&involvement(Overrides {
            state: Some("closed"),
            ..Default::default()
        })));
    }

    #[test]
    fn merged_or_closed_ignores_the_viewers_approval() {
        assert!(is_merged_or_closed(&involvement(Overrides {
            merged: true,
            state: Some("closed"),
            ..Default::default()
        })));
        assert!(is_merged_or_closed(&involvement(Overrides {
            state: Some("closed"),
            ..Default::default()
        })));
        assert!(!is_merged_or_closed(&involvement(Overrides {
            my_review_states: vec![ReviewerState::Approved],
            ..Default::default()
        })));
        assert!(!is_merged_or_closed(&involvement(Overrides::default())));
    }

    #[test]
    fn counts_the_viewers_own_approval_as_done() {
        use ReviewerState::*;
        for states in [vec![Approved], vec![Commented, Approved]] {
            assert!(is_review_complete(&involvement(Overrides {
                my_review_states: states,
                ..Default::default()
            })));
        }
    }

    #[test]
    fn puts_the_viewer_back_on_the_hook_when_a_later_verdict_supersedes_an_approval() {
        assert!(!is_review_complete(&involvement(Overrides {
            my_review_states: vec![ReviewerState::Approved, ReviewerState::ChangesRequested],
            ..Default::default()
        })));
    }

    #[test]
    fn treats_an_open_pr_the_viewer_hasnt_ruled_on_as_outstanding() {
        assert!(!is_review_complete(&involvement(Overrides::default())));
        assert!(!is_review_complete(&involvement(Overrides {
            my_review_states: vec![ReviewerState::Commented],
            ..Default::default()
        })));
    }

    #[test]
    fn splits_the_two_halves_newest_updated_first() {
        let list = partition_involvement(
            vec![
                involvement(Overrides {
                    number: Some(1),
                    updated_at: Some("2026-07-01T00:00:00Z"),
                    ..Default::default()
                }),
                involvement(Overrides {
                    number: Some(2),
                    updated_at: Some("2026-07-05T00:00:00Z"),
                    ..Default::default()
                }),
                involvement(Overrides {
                    number: Some(3),
                    merged: true,
                    updated_at: Some("2026-07-02T00:00:00Z"),
                    ..Default::default()
                }),
                involvement(Overrides {
                    number: Some(4),
                    my_review_states: vec![ReviewerState::Approved],
                    updated_at: Some("2026-07-06T00:00:00Z"),
                    ..Default::default()
                }),
            ],
            "me",
        );
        assert_eq!(numbers(&list.in_progress), vec![2, 1]);
        assert_eq!(numbers(&list.complete), vec![4, 3]);
    }

    #[test]
    fn drops_the_viewers_own_prs_which_the_viewed_event_refs_can_include() {
        let list = partition_involvement(
            vec![
                involvement(Overrides {
                    number: Some(1),
                    author: Some("me"),
                    ..Default::default()
                }),
                involvement(Overrides {
                    number: Some(2),
                    author: Some("them"),
                    ..Default::default()
                }),
            ],
            "me",
        );
        assert_eq!(numbers(&list.in_progress), vec![2]);
        assert!(list.complete.is_empty());
    }
}
