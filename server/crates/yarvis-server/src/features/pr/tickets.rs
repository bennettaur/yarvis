//! The tickets a pull request is for: the issues it says it closes, the work
//! items linked to it, Jira keys in its title or branch, and any the reviewer
//! names. The change map and claims checks read them alongside the
//! description.
//!
//! Every request goes to a tracker Yarvis is configured for, through the client
//! built from its settings: a link only says which ticket, never where to ask.
//! The PR's author picks what the PR links and its title, so what they can make
//! Yarvis read with the reviewer's credentials is narrowed: an issue in another
//! repository, or a Jira key on a PR from a fork, is read only when the
//! reviewer names it.

use std::collections::HashSet;
use std::sync::{Arc, LazyLock};

use futures_util::future::{BoxFuture, join_all};
use regex::Regex;
use serde::{Deserialize, Serialize};
use yarvis_forge::azure::org_from_org_url;
use yarvis_forge::types::issues::IssueDetail;
use yarvis_llm::error::redact_secrets;

use super::source::{PrCodeSource, PrSourceError, pr_source_for};
use super::types::{PrRef, TicketRef};
use crate::AppState;
use crate::features::issues::clients::TrackerCredentials;

/// Most tickets one run reads. The rest are noted, and skipped.
const MAX_TICKETS: usize = 5;
/// Most tickets a reviewer can name for one run.
pub const MAX_NAMED_TICKETS: usize = 5;
const MAX_BODY_CHARS: usize = 4000;
const MAX_COMMENTS: usize = 3;
const MAX_COMMENT_CHARS: usize = 500;

/// A ticket as read from its tracker. The title, body and comments are its
/// authors', not ours.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadedTicket {
    pub key: String,
    pub title: String,
    pub url: String,
    pub body: String,
    pub comments: Vec<TicketComment>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TicketComment {
    pub author: String,
    pub body: String,
}

/// The tickets a PR is for, and the ones named or linked but not read, with why.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkedTickets {
    pub tickets: Vec<LoadedTicket>,
    pub notes: Vec<String>,
}

/// The PR as [`load_tickets`] needs it: where its author can put ticket keys,
/// and whether it comes from a fork, whose keys aren't taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TicketedPr {
    pub title: String,
    pub head_ref: String,
    pub from_fork: bool,
}

/// One tracker read. The error is safe to show.
pub type TicketRead = BoxFuture<'static, Result<IssueDetail, String>>;
type Reader<K> = Box<dyn Fn(K) -> TicketRead + Send + Sync>;

pub struct JiraReader {
    /// The configured site's host; only links to it are read.
    pub host: String,
    pub read: Reader<String>,
}

pub struct AzureReader {
    /// The configured organization; only work item links in it are read.
    pub org: String,
    pub read: Reader<i64>,
}

/// How to read a ticket from each tracker Yarvis is configured for; `None`
/// where it isn't.
#[derive(Default)]
pub struct TicketReaders {
    pub github: Option<Reader<(String, String, i64)>>,
    pub jira: Option<JiraReader>,
    pub azure: Option<AzureReader>,
}

/// The readers for the trackers whose settings are complete and on an
/// allowed host. Each client is built once and shared by every read.
pub fn ticket_readers(state: &AppState, creds: &TrackerCredentials) -> TicketReaders {
    let github = creds.github(state).map(|client| {
        Box::new(move |(owner, repo, number): (String, String, i64)| {
            let client = client.clone();
            Box::pin(async move {
                client
                    .issue_detail(&owner, &repo, number)
                    .await
                    .map_err(|e| redact_secrets(&e.to_string()))
            }) as TicketRead
        }) as Reader<(String, String, i64)>
    });
    // A client exists only when its URL is set and allowed.
    let jira = creds.jira(state).ok().and_then(|client| {
        let host = url::Url::parse(creds.jira_base_url.as_deref()?)
            .ok()?
            .host_str()?
            .to_string();
        let client = Arc::new(client);
        Some(JiraReader {
            host,
            read: Box::new(move |key: String| {
                let client = client.clone();
                Box::pin(async move {
                    client
                        .issue_detail(&key)
                        .await
                        .map(|d| d.detail)
                        .map_err(|e| redact_secrets(&e.to_string()))
                })
            }),
        })
    });
    let azure = creds.boards(state).ok().and_then(|client| {
        let org = org_from_org_url(creds.azure_devops_org_url.as_deref()?);
        let client = Arc::new(client);
        Some(AzureReader {
            org,
            read: Box::new(move |id: i64| {
                let client = client.clone();
                Box::pin(async move {
                    client
                        .work_item_detail(id)
                        .await
                        .map(|d| d.detail)
                        .map_err(|e| redact_secrets(&e.to_string()))
                })
            }),
        })
    });
    TicketReaders {
        github,
        jira,
        azure,
    }
}

static JIRA_KEY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Z][A-Z0-9_]{1,9}-\d{1,7}$").unwrap());
static GITHUB_ISSUE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^#(\d{1,9})$").unwrap());
static WORK_ITEM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^AB#(\d{1,9})$").unwrap());
/// A GitHub owner or repository name, so a link can't carry an encoded path into the API URL.
static GITHUB_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_.-]{1,100}$").unwrap());
static ISSUE_NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d{1,9}$").unwrap());

/// How a ticket is named to the reviewer and the agents.
fn ticket_key(ticket: &TicketRef, pr: &PrRef) -> String {
    match ticket {
        TicketRef::Github {
            owner,
            repo,
            number,
        } => match pr {
            PrRef::Github {
                owner: o, repo: r, ..
            } if o == owner && r == repo => format!("#{number}"),
            _ => format!("{owner}/{repo}#{number}"),
        },
        TicketRef::Jira { key } => key.clone(),
        TicketRef::Azure { id } => format!("AB#{id}"),
    }
}

/// The Azure DevOps organization a work item link is on, from either host
/// form. Unlike `org_from_org_url`, any other host gives nothing, so a link
/// elsewhere is refused rather than read as some org.
fn azure_org_of(host: &str, parts: &[&str]) -> Option<String> {
    if host.ends_with(".visualstudio.com") {
        return host.split('.').next().map(str::to_string);
    }
    if host == "dev.azure.com" {
        return parts.first().map(|s| s.to_string());
    }
    None
}

/// A ticket the reviewer named: a GitHub issue link (on github.com, read
/// through whichever GitHub Yarvis is set up for) or `#12` on a GitHub PR, a
/// Jira key or a link on the configured Jira site, or an Azure Boards work item
/// link in the configured organization or `AB#123`. The error is a note for
/// the reviewer.
pub fn parse_ticket(input: &str, pr: &PrRef, readers: &TicketReaders) -> Result<TicketRef, String> {
    let text = input.trim();
    let refused = || {
        let shown: String = text.chars().take(80).collect();
        format!("{shown} isn't a ticket Yarvis can read.")
    };
    if let (Some(issue), PrRef::Github { owner, repo, .. }) = (GITHUB_ISSUE.captures(text), pr) {
        return Ok(TicketRef::Github {
            owner: owner.clone(),
            repo: repo.clone(),
            number: issue[1].parse().unwrap_or_default(),
        });
    }
    if let Some(item) = WORK_ITEM.captures(text) {
        return Ok(TicketRef::Azure {
            id: item[1].parse().unwrap_or_default(),
        });
    }
    if JIRA_KEY.is_match(text) {
        return Ok(TicketRef::Jira { key: text.into() });
    }

    let Ok(url) = url::Url::parse(text) else {
        return Err(refused());
    };
    if url.scheme() != "https" {
        return Err(refused());
    }
    let host = url.host_str().unwrap_or_default();
    let parts: Vec<&str> = url.path().split('/').filter(|s| !s.is_empty()).collect();
    if let [owner, repo, "issues", number, ..] = parts[..]
        && host == "github.com"
        && GITHUB_NAME.is_match(owner)
        && GITHUB_NAME.is_match(repo)
        && ISSUE_NUMBER.is_match(number)
    {
        return Ok(TicketRef::Github {
            owner: owner.into(),
            repo: repo.into(),
            number: number.parse().unwrap_or_default(),
        });
    }
    if let Some(jira) = &readers.jira
        && host == jira.host
    {
        let key = if parts.first() == Some(&"browse") {
            parts.get(1).map(|s| s.to_string())
        } else {
            url.query_pairs()
                .find(|(name, _)| name == "selectedIssue")
                .map(|(_, value)| value.into_owned())
        };
        if let Some(key) = key.filter(|k| JIRA_KEY.is_match(k)) {
            return Ok(TicketRef::Jira { key });
        }
    }
    if let Some(azure) = &readers.azure
        && let Some(at) = parts.iter().position(|p| *p == "_workitems")
        && parts.get(at + 1) == Some(&"edit")
        && let Some(org) = azure_org_of(host, &parts)
        && org.eq_ignore_ascii_case(&azure.org)
        && let Some(id) = parts
            .get(at + 2)
            .and_then(|s| s.parse::<i64>().ok())
            .filter(|id| *id > 0)
    {
        return Ok(TicketRef::Azure { id });
    }
    Err(refused())
}

/// Jira keys in the PR's title and branch, where teams put them by convention:
/// a key counts only standing on its own between separators.
pub fn jira_keys_in(texts: &[&str]) -> Vec<String> {
    let mut keys: Vec<String> = Vec::new();
    for text in texts {
        for key in keys_in(text) {
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
    }
    keys
}

/// The standalone keys in one text, in order. The match starts after a
/// character that isn't an ASCII letter or digit (or at the start), and the
/// character after it can't be one either.
fn keys_in(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let alnum = |c: char| c.is_ascii_alphanumeric();
    let mut found = Vec::new();
    // Where the last match ended; the next one's separator can't lie inside it.
    let mut after = 0;
    let mut start = 0;
    while start < chars.len() {
        let separated = start == 0 || (start > after && !alnum(chars[start - 1]));
        if separated && let Some(end) = key_at(&chars, start) {
            found.push(chars[start..end].iter().collect());
            after = end;
            start = end + 1;
            continue;
        }
        start += 1;
    }
    found
}

/// The end of a key starting at `start`, when one does and nothing
/// alphanumeric follows it.
fn key_at(chars: &[char], start: usize) -> Option<usize> {
    if !chars[start].is_ascii_uppercase() {
        return None;
    }
    let prefix = chars[start + 1..]
        .iter()
        .take_while(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || **c == '_')
        .count();
    if !(1..=9).contains(&prefix) {
        return None;
    }
    let dash = start + 1 + prefix;
    if chars.get(dash) != Some(&'-') {
        return None;
    }
    let digits = chars[dash + 1..]
        .iter()
        .take_while(|c| c.is_ascii_digit())
        .count();
    let end = dash + 1 + digits;
    let standalone = chars.get(end).is_none_or(|c| !c.is_ascii_alphanumeric());
    ((1..=7).contains(&digits) && standalone).then_some(end)
}

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() > max {
        let kept: String = text.chars().take(max - 1).collect();
        format!("{kept}…")
    } else {
        text.to_string()
    }
}

fn read_ticket(ticket: &TicketRef, readers: &TicketReaders) -> TicketRead {
    let missing = |name: &str| -> TicketRead {
        let message = format!("{name} isn't set up");
        Box::pin(async move { Err(message) })
    };
    match ticket {
        TicketRef::Github {
            owner,
            repo,
            number,
        } => match &readers.github {
            Some(read) => read((owner.clone(), repo.clone(), *number)),
            None => missing("GitHub"),
        },
        TicketRef::Jira { key } => match &readers.jira {
            Some(jira) => (jira.read)(key.clone()),
            None => missing("Jira"),
        },
        TicketRef::Azure { id } => match &readers.azure {
            Some(azure) => (azure.read)(*id),
            None => missing("Azure Boards"),
        },
    }
}

/// The PR's own links, less the ones its author could use to make Yarvis read
/// something the reviewer can see and they can't: an issue in another
/// repository. Those are noted, so the reviewer can name them.
fn own_repo_only(linked: Vec<TicketRef>, pr: &PrRef, notes: &mut Vec<String>) -> Vec<TicketRef> {
    linked
        .into_iter()
        .filter(|ticket| {
            let elsewhere = match (ticket, pr) {
                (
                    TicketRef::Github { owner, repo, .. },
                    PrRef::Github {
                        owner: o, repo: r, ..
                    },
                ) => owner != o || repo != r,
                (TicketRef::Github { .. }, _) => true,
                _ => false,
            };
            if elsewhere {
                notes.push(format!(
                    "Didn't read {}: it's in another repository. Name it to read it.",
                    ticket_key(ticket, pr)
                ));
            }
            !elsewhere
        })
        .collect()
}

/// Reads the PR's tickets: the ones the reviewer named first, then the ones the
/// PR links. A ticket that can't be read is noted rather than failing the run,
/// since the description is still worth checking.
pub async fn load_tickets(
    source: &dyn PrCodeSource,
    pr: &TicketedPr,
    named: &[String],
    readers: &TicketReaders,
) -> LinkedTickets {
    // A review before the PR exists has no links to read.
    let linked = if source.pr_ref().number() == 0 {
        Ok(Vec::new())
    } else {
        source.linked_tickets().await
    };
    load_tickets_from(source.pr_ref(), linked, pr, named, readers).await
}

/// [`load_tickets`], given the result of reading the PR's links.
pub async fn load_tickets_from(
    pr_ref: &PrRef,
    linked: Result<Vec<TicketRef>, PrSourceError>,
    pr: &TicketedPr,
    named: &[String],
    readers: &TicketReaders,
) -> LinkedTickets {
    let mut notes = Vec::new();
    let mut refs = Vec::new();
    for input in named.iter().take(MAX_NAMED_TICKETS) {
        match parse_ticket(input, pr_ref, readers) {
            Ok(ticket) => refs.push(ticket),
            Err(note) => notes.push(note),
        }
    }
    let linked = linked.unwrap_or_else(|e| {
        let message = redact_secrets(&e.to_string());
        tracing::error!("[tickets] could not read linked tickets: {message}");
        notes.push(format!("Couldn't read the PR's linked tickets: {message}"));
        Vec::new()
    });
    refs.extend(own_repo_only(linked, pr_ref, &mut notes));
    if readers.jira.is_some() {
        let keys = jira_keys_in(&[&pr.title, &pr.head_ref]);
        if pr.from_fork && !keys.is_empty() {
            // Anyone can open a PR from a fork and name any key.
            notes.push(format!(
                "Didn't look up {} from the title or branch: the PR comes from a fork. Name them to read them.",
                keys.join(", ")
            ));
        } else {
            refs.extend(keys.into_iter().map(|key| TicketRef::Jira { key }));
        }
    }

    let mut seen = HashSet::new();
    let unique: Vec<(String, TicketRef)> = refs
        .into_iter()
        .map(|ticket| (ticket_key(&ticket, pr_ref), ticket))
        .filter(|(key, _)| seen.insert(key.clone()))
        .collect();
    if unique.len() > MAX_TICKETS {
        notes.push(format!(
            "{} more linked tickets weren't read.",
            unique.len() - MAX_TICKETS
        ));
    }

    let reads = unique
        .iter()
        .take(MAX_TICKETS)
        .map(|(key, ticket)| async move { (key, read_ticket(ticket, readers).await) });
    let mut tickets = Vec::new();
    for (key, read) in join_all(reads).await {
        match read {
            Ok(detail) => {
                let skip = detail.comments.len().saturating_sub(MAX_COMMENTS);
                tickets.push(LoadedTicket {
                    key: key.clone(),
                    title: detail.summary.title,
                    url: detail.summary.url,
                    body: clip(&detail.body, MAX_BODY_CHARS),
                    comments: detail
                        .comments
                        .into_iter()
                        .skip(skip)
                        .map(|c| TicketComment {
                            author: c.author,
                            body: clip(&c.body, MAX_COMMENT_CHARS),
                        })
                        .collect(),
                });
            }
            // Noted, not returned as an error: a key found in a branch name may
            // not be a ticket at all, and the description is still worth checking.
            Err(e) => notes.push(format!("Couldn't read {key}: {e}")),
        }
    }
    LinkedTickets { tickets, notes }
}

/// The PR's tickets as a verification run reads them, from the configured
/// trackers. A PR no provider can read gives a note rather than an error. The
/// error is the secrets store failing, safe to show.
pub async fn read_pr_tickets(
    state: &AppState,
    pr_ref: &PrRef,
    pr: &TicketedPr,
    named: &[String],
) -> Result<LinkedTickets, String> {
    let source = match pr_source_for(state, pr_ref).await {
        Ok(source) => source,
        Err(e) => {
            return Ok(LinkedTickets {
                tickets: Vec::new(),
                notes: vec![format!("Couldn't read tickets: {e}")],
            });
        }
    };
    let creds = TrackerCredentials::read(state)
        .await
        .map_err(|e| redact_secrets(&e.error))?;
    let readers = ticket_readers(state, &creds);
    Ok(load_tickets(source.as_ref(), pr, named, &readers).await)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use serde_json::json;

    use super::*;

    fn pr() -> PrRef {
        PrRef::Github {
            owner: "o".into(),
            repo: "r".into(),
            number: 7,
        }
    }

    fn detail(title: &str) -> IssueDetail {
        serde_json::from_value(json!({
            "provider": "github", "sourceKey": "", "sourceLabel": "", "externalId": "",
            "displayId": "", "title": title, "url": format!("https://tracker/{title}"),
            "state": "open", "author": "", "assignees": [], "labels": [], "createdAt": "",
            "updatedAt": "", "commentCount": 0, "body": format!("Body of {title}"),
            "comments": [],
        }))
        .unwrap()
    }

    type Log = Arc<Mutex<Vec<String>>>;

    fn readers(read: &Log) -> TicketReaders {
        let gh = read.clone();
        let jira = read.clone();
        let az = read.clone();
        TicketReaders {
            github: Some(Box::new(move |(owner, repo, number)| {
                gh.lock()
                    .unwrap()
                    .push(format!("gh:{owner}/{repo}#{number}"));
                Box::pin(async move { Ok(detail(&format!("issue {number}"))) })
            })),
            jira: Some(JiraReader {
                host: "acme.atlassian.net".into(),
                read: Box::new(move |key| {
                    jira.lock().unwrap().push(format!("jira:{key}"));
                    Box::pin(async move {
                        if key == "UTF-8" {
                            Err("Issue does not exist".to_string())
                        } else {
                            Ok(detail(&key))
                        }
                    })
                }),
            }),
            azure: Some(AzureReader {
                org: "acme".into(),
                read: Box::new(move |id| {
                    az.lock().unwrap().push(format!("az:{id}"));
                    Box::pin(async move { Ok(detail(&format!("work item {id}"))) })
                }),
            }),
        }
    }

    fn quiet() -> TicketReaders {
        readers(&Log::default())
    }

    fn ticketed(title: &str, head_ref: &str, from_fork: bool) -> TicketedPr {
        TicketedPr {
            title: title.into(),
            head_ref: head_ref.into(),
            from_fork,
        }
    }

    fn gh(owner: &str, repo: &str, number: i64) -> TicketRef {
        TicketRef::Github {
            owner: owner.into(),
            repo: repo.into(),
            number,
        }
    }

    fn named(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    fn keys(linked: &LinkedTickets) -> Vec<&str> {
        linked.tickets.iter().map(|t| t.key.as_str()).collect()
    }

    // describe("naming a ticket")

    #[test]
    fn accepts_keys_and_links_on_the_trackers_yarvis_is_set_up_for() {
        let jira = |key: &str| TicketRef::Jira { key: key.into() };
        let cases = [
            ("#12", gh("o", "r", 12)),
            ("https://github.com/a/b/issues/3", gh("a", "b", 3)),
            ("ABC-12", jira("ABC-12")),
            ("https://acme.atlassian.net/browse/ABC-12", jira("ABC-12")),
            ("AB#99", TicketRef::Azure { id: 99 }),
            (
                "https://dev.azure.com/acme/Proj/_workitems/edit/99",
                TicketRef::Azure { id: 99 },
            ),
            (
                "https://acme.visualstudio.com/Proj/_workitems/edit/99/",
                TicketRef::Azure { id: 99 },
            ),
        ];
        for (input, expected) in cases {
            assert_eq!(
                parse_ticket(input, &pr(), &quiet()),
                Ok(expected),
                "{input}"
            );
        }
    }

    #[test]
    fn refuses_a_link_to_any_other_host_so_nothing_is_fetched_from_it() {
        for input in [
            "https://evil.example/browse/ABC-12",
            "https://other.atlassian.net/browse/ABC-12",
            "https://dev.azure.com/other/Proj/_workitems/edit/99",
            "http://github.com/a/b/issues/3",
            "fix the bug",
        ] {
            assert!(parse_ticket(input, &pr(), &quiet()).is_err(), "{input}");
        }
    }

    // describe("reading a PR's tickets")

    #[tokio::test]
    async fn reads_named_tickets_then_linked_ones_then_jira_keys_in_the_title_and_branch_each_once()
    {
        let read = Log::default();
        let linked = load_tickets_from(
            &pr(),
            Ok(vec![gh("o", "r", 12)]),
            &ticketed("ABC-12: rename old", "feature/ABC-12-rename", false),
            &named(&["#12", "nonsense"]),
            &readers(&read),
        )
        .await;
        assert_eq!(*read.lock().unwrap(), ["gh:o/r#12", "jira:ABC-12"]);
        let pairs: Vec<(&str, &str)> = linked
            .tickets
            .iter()
            .map(|t| (t.key.as_str(), t.title.as_str()))
            .collect();
        assert_eq!(pairs, [("#12", "issue 12"), ("ABC-12", "ABC-12")]);
        assert_eq!(linked.notes, ["nonsense isn't a ticket Yarvis can read."]);
    }

    #[tokio::test]
    async fn notes_a_ticket_that_cant_be_read_and_keeps_the_rest() {
        let linked = load_tickets_from(
            &pr(),
            Ok(vec![]),
            &ticketed("Handle UTF-8 names (ABC-3)", "main", false),
            &[],
            &quiet(),
        )
        .await;
        assert_eq!(keys(&linked), ["ABC-3"]);
        assert_eq!(linked.notes, ["Couldn't read UTF-8: Issue does not exist"]);
    }

    #[tokio::test]
    async fn reads_jira_keys_only_when_jira_is_set_up_and_at_most_five_tickets() {
        let read = Log::default();
        let mut no_jira = readers(&read);
        no_jira.jira = None;
        let linked = load_tickets_from(
            &pr(),
            Ok((1..=6).map(|n| gh("o", "r", n)).collect()),
            &ticketed("ABC-12", "", false),
            &[],
            &no_jira,
        )
        .await;
        assert_eq!(linked.tickets.len(), 5);
        assert!(!read.lock().unwrap().iter().any(|r| r.starts_with("jira")));
        assert_eq!(linked.notes, ["1 more linked tickets weren't read."]);
    }

    #[tokio::test]
    async fn still_reads_named_tickets_when_the_prs_links_cant_be_read() {
        let linked = load_tickets_from(
            &pr(),
            Err(PrSourceError::Failed("rate limited".into())),
            &ticketed("", "", false),
            &named(&["AB#4"]),
            &quiet(),
        )
        .await;
        assert_eq!(keys(&linked), ["AB#4"]);
        assert!(
            linked.notes[0].contains("Couldn't read the PR's linked tickets: rate limited"),
            "{:?}",
            linked.notes
        );
    }

    #[test]
    fn finds_keys_standing_on_their_own_not_inside_other_words() {
        assert_eq!(
            jira_keys_in(&["ABC-12 fix", "feature/XY-3-thing", "notABC-4", "ABC-55x"]),
            ["ABC-12", "XY-3"]
        );
    }

    #[test]
    fn finds_keys_side_by_side_and_skips_ones_too_long_to_be_keys() {
        assert_eq!(
            jira_keys_in(&["ABC-1-DEF-2", "ABCDEFGHIJK-1 X-1 AB-12345678 AB_C-9"]),
            ["ABC-1", "DEF-2", "AB_C-9"]
        );
    }

    // describe("what a PR's author can make Yarvis read")

    #[tokio::test]
    async fn reads_no_jira_key_from_the_title_or_branch_of_a_pr_from_a_fork_and_says_so() {
        let read = Log::default();
        let linked = load_tickets_from(
            &pr(),
            Ok(vec![]),
            &ticketed("SEC-42 tweak", "fix/HR-7", true),
            &[],
            &readers(&read),
        )
        .await;
        assert!(linked.tickets.is_empty());
        assert!(read.lock().unwrap().is_empty());
        assert_eq!(
            linked.notes,
            [
                "Didn't look up SEC-42, HR-7 from the title or branch: the PR comes from a fork. Name them to read them."
            ]
        );
    }

    #[tokio::test]
    async fn still_reads_a_key_the_reviewer_names_on_a_pr_from_a_fork() {
        let linked = load_tickets_from(
            &pr(),
            Ok(vec![]),
            &ticketed("SEC-42 tweak", "", true),
            &named(&["SEC-42"]),
            &quiet(),
        )
        .await;
        assert_eq!(keys(&linked), ["SEC-42"]);
    }

    #[tokio::test]
    async fn reads_only_the_closed_issues_in_the_prs_own_repository() {
        let read = Log::default();
        let linked = load_tickets_from(
            &pr(),
            Ok(vec![gh("o", "r", 1), gh("other", "private", 9)]),
            &ticketed("", "", false),
            &[],
            &readers(&read),
        )
        .await;
        assert_eq!(*read.lock().unwrap(), ["gh:o/r#1"]);
        assert_eq!(keys(&linked), ["#1"]);
        assert_eq!(
            linked.notes,
            ["Didn't read other/private#9: it's in another repository. Name it to read it."]
        );
    }

    // describe("naming a ticket, refused")

    #[test]
    fn refuses_an_owner_or_repo_that_isnt_a_plain_name_and_12_on_an_azure_pr() {
        assert!(parse_ticket("https://github.com/a%2F../b/issues/3", &pr(), &quiet()).is_err());
        let azure_pr = PrRef::Azure {
            org: "acme".into(),
            project: "P".into(),
            repo: "R".into(),
            pr_id: 4,
        };
        assert!(parse_ticket("#12", &azure_pr, &quiet()).is_err());
    }

    #[tokio::test]
    async fn notes_a_jira_key_when_jira_isnt_set_up() {
        let mut no_jira = quiet();
        no_jira.jira = None;
        let linked = load_tickets_from(
            &pr(),
            Ok(vec![]),
            &ticketed("", "", false),
            &named(&["ABC-1"]),
            &no_jira,
        )
        .await;
        assert!(linked.tickets.is_empty());
        assert_eq!(linked.notes, ["Couldn't read ABC-1: Jira isn't set up"]);
    }

    #[test]
    fn clips_a_long_body_to_its_limit_with_an_ellipsis() {
        assert_eq!(clip("abcdef", 4), "abc…");
        assert_eq!(clip("abcd", 4), "abcd");
    }

    // describe("the trackers Yarvis reads tickets from")

    fn app() -> AppState {
        let store =
            crate::store::Store::connect_lazy("postgres://localhost/unused", "yarvis_server")
                .unwrap();
        crate::testing::state(crate::config::Config::default(), store)
    }

    fn creds(set: impl FnOnce(&mut TrackerCredentials)) -> TrackerCredentials {
        let mut creds = TrackerCredentials::default();
        set(&mut creds);
        creds
    }

    #[tokio::test]
    async fn reads_only_from_trackers_whose_settings_are_complete_and_on_an_allowed_host() {
        let state = app();
        let none = ticket_readers(&state, &TrackerCredentials::default());
        assert!(none.github.is_none() && none.jira.is_none() && none.azure.is_none());
        let jira_off = ticket_readers(
            &state,
            &creds(|c| {
                c.jira_base_url = Some("https://evil.example".into());
                c.jira_email = Some("e".into());
                c.jira_api_token = Some("t".into());
            }),
        );
        assert!(jira_off.jira.is_none());
        let azure_off = ticket_readers(
            &state,
            &creds(|c| {
                c.azure_devops_token = Some("t".into());
                c.azure_devops_org_url = Some("https://evil.example/acme".into());
            }),
        );
        assert!(azure_off.azure.is_none());
    }

    #[tokio::test]
    async fn takes_the_jira_host_and_azure_org_from_the_configured_urls() {
        let state = app();
        let on = ticket_readers(
            &state,
            &creds(|c| {
                c.github_token = Some("g".into());
                c.jira_base_url = Some("https://acme.atlassian.net".into());
                c.jira_email = Some("e".into());
                c.jira_api_token = Some("t".into());
                c.azure_devops_token = Some("t".into());
                c.azure_devops_org_url = Some("https://legacy.visualstudio.com".into());
            }),
        );
        assert!(on.github.is_some());
        assert_eq!(
            on.jira.map(|j| j.host).as_deref(),
            Some("acme.atlassian.net")
        );
        assert_eq!(on.azure.map(|a| a.org).as_deref(), Some("legacy"));
    }
}
