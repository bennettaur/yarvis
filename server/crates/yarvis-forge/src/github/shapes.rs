//! Mapping GitHub's REST and GraphQL answers onto the provider-neutral types.

use std::collections::HashMap;

use serde_json::{Map, Value, json};

use super::errors::ClientError;
use super::json::{arr, encode_uri_component, i64_or, js_string, len, opt_str, str_or, truthy};
use crate::types::issues::{IssueComment, IssueDetail, IssueLabel, IssueProvider, IssueSummary};
use crate::types::pr::{
    CheckItem, ChecksSummary, DiffSide, MergeMethod, PrDetail, PrInvolvement, PrRef, PrStatus,
    PrSummary, ReviewComment, ReviewDecision, ReviewThread, Reviewer, ReviewerState, StackEntry,
};

/// `repos/<owner>/<repo>` at the end of an API URL.
fn repo_from_api_url(url: &str) -> Option<(String, String)> {
    let mut from = 0;
    while let Some(i) = url[from..].find("repos/") {
        let rest = &url[from + i + "repos/".len()..];
        if let Some((owner, repo)) = rest.split_once('/')
            && !owner.is_empty()
            && !repo.is_empty()
            && !repo.contains('/')
        {
            return Some((owner.to_string(), repo.to_string()));
        }
        from += i + 1;
    }
    None
}

/// `github.com/<owner>/<repo>/<kind>` anywhere in a web URL.
fn repo_from_html_url(url: &str, kind: &str) -> Option<(String, String)> {
    let mut from = 0;
    while let Some(i) = url[from..].find("github.com/") {
        let rest = &url[from + i + "github.com/".len()..];
        let mut parts = rest.splitn(3, '/');
        if let (Some(owner), Some(repo), Some(tail)) = (parts.next(), parts.next(), parts.next())
            && !owner.is_empty()
            && !repo.is_empty()
            && tail.starts_with(kind)
        {
            return Some((owner.to_string(), repo.to_string()));
        }
        from += i + 1;
    }
    None
}

fn parse_repo(item: &Value, kind: &str) -> (String, String) {
    if let Some(url) = item["repository_url"].as_str().filter(|s| !s.is_empty())
        && let Some(found) = repo_from_api_url(url)
    {
        return found;
    }
    if let Some(url) = item["html_url"].as_str().filter(|s| !s.is_empty())
        && let Some(found) = repo_from_html_url(url, kind)
    {
        return found;
    }
    (String::new(), String::new())
}

pub fn to_pr_summary(item: &Value) -> PrSummary {
    let (owner, repo) = parse_repo(item, "pull");
    PrSummary {
        number: i64_or(&item["number"], 0),
        title: str_or(&item["title"], ""),
        url: str_or(&item["html_url"], ""),
        owner,
        repo,
        author: str_or(&item["user"]["login"], ""),
        draft: truthy(&item["draft"]),
        state: str_or(&item["state"], ""),
        created_at: str_or(&item["created_at"], ""),
        updated_at: str_or(&item["updated_at"], ""),
        base_ref: None,
        head_ref: None,
        closed_at: item.get("closed_at").map(opt_str),
    }
}

/// Labels come back as strings on some legacy payloads, objects otherwise.
pub(crate) fn to_issue_labels(raw: &Value) -> Vec<IssueLabel> {
    arr(raw)
        .iter()
        .map(|l| match l.as_str() {
            Some(name) => IssueLabel {
                name: name.to_string(),
                color: None,
            },
            None => IssueLabel {
                name: str_or(&l["name"], ""),
                color: opt_str(&l["color"]),
            },
        })
        .collect()
}

/// Shapes a GitHub issue (REST or Search item) into a provider-neutral
/// summary. `fallback` supplies owner and repo for endpoints that don't echo a
/// `repository_url`, where the caller already knows the repo.
pub fn to_issue_summary(item: &Value, fallback: Option<(&str, &str)>) -> IssueSummary {
    let (parsed_owner, parsed_repo) = parse_repo(item, "issues");
    let pick = |parsed: String, fallback: Option<&str>| {
        if parsed.is_empty() {
            fallback.unwrap_or("").to_string()
        } else {
            parsed
        }
    };
    let owner = pick(parsed_owner, fallback.map(|f| f.0));
    let repo = pick(parsed_repo, fallback.map(|f| f.1));
    let source_key = format!("{owner}/{repo}");
    let number = js_string(&item["number"]).unwrap_or_default();
    IssueSummary {
        provider: IssueProvider::Github,
        source_label: source_key.clone(),
        source_key,
        display_id: format!("#{number}"),
        external_id: number,
        title: str_or(&item["title"], ""),
        url: str_or(&item["html_url"], ""),
        state: str_or(&item["state"], "open"),
        author: str_or(&item["user"]["login"], ""),
        assignees: arr(&item["assignees"])
            .iter()
            .filter_map(|a| {
                a["login"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })
            .collect(),
        labels: to_issue_labels(&item["labels"]),
        created_at: str_or(&item["created_at"], ""),
        updated_at: str_or(&item["updated_at"], ""),
        comment_count: i64_or(&item["comments"], 0),
        status_name: None,
        status_category: None,
        issue_type: None,
    }
}

/// Shapes an issue plus its comments into a full detail.
pub fn to_issue_detail(
    item: &Value,
    comments: &[Value],
    fallback: Option<(&str, &str)>,
) -> IssueDetail {
    IssueDetail {
        summary: to_issue_summary(item, fallback),
        body: str_or(&item["body"], ""),
        comments: comments
            .iter()
            .map(|c| IssueComment {
                author: str_or(&c["user"]["login"], ""),
                body: str_or(&c["body"], ""),
                created_at: str_or(&c["created_at"], ""),
            })
            .collect(),
    }
}

/// Buckets REST check runs, whose vocabulary is lowercase.
pub fn summarize_checks(runs: &[Value]) -> ChecksSummary {
    let (mut success, mut failure, mut pending) = (0, 0, 0);
    for r in runs {
        if r["status"].as_str() != Some("completed") {
            pending += 1;
        } else if matches!(
            r["conclusion"].as_str(),
            Some("success" | "neutral" | "skipped")
        ) {
            success += 1;
        } else {
            failure += 1;
        }
    }
    ChecksSummary {
        total: runs.len() as i64,
        success,
        failure,
        pending,
    }
}

/// Buckets the legacy commit statuses from `GET /commits/:ref/status`. That
/// endpoint already keeps only the latest status per context, so each entry is
/// one check. `error` is a status's way of failing, like `failure`.
pub fn summarize_commit_statuses(statuses: &[Value]) -> ChecksSummary {
    let (mut success, mut failure, mut pending) = (0, 0, 0);
    for s in statuses {
        match s["state"].as_str() {
            Some("success") => success += 1,
            Some("pending") => pending += 1,
            _ => failure += 1,
        }
    }
    ChecksSummary {
        total: statuses.len() as i64,
        success,
        failure,
        pending,
    }
}

pub(crate) fn sum_check_summaries(a: ChecksSummary, b: ChecksSummary) -> ChecksSummary {
    ChecksSummary {
        total: a.total + b.total,
        success: a.success + b.success,
        failure: a.failure + b.failure,
        pending: a.pending + b.pending,
    }
}

/// Whether an author is one of the repo's own people, by GitHub's
/// `authorAssociation`. Only a reviewer who could merge the PR themselves gets
/// a say: anyone who can see a repo may approve a PR there, and an approval is
/// what turns the workspace list green.
fn is_repo_member(association: &Value) -> bool {
    matches!(
        association.as_str(),
        Some("OWNER" | "MEMBER" | "COLLABORATOR")
    )
}

/// Collapses a PR's review list into one verdict. GitHub returns every review
/// ever submitted, in submission order, so only each reviewer's latest verdict
/// counts: a comment leaves the previous one standing, while a dismissal (a
/// later push invalidating an approval) clears it. Reads the first page only:
/// a PR with more than 100 reviews falls back to an older picture rather than
/// costing the poller a second request every cycle.
pub fn summarize_review_decision(reviews: &[Value]) -> ReviewDecision {
    let mut latest_by_login: HashMap<String, String> = HashMap::new();
    for review in reviews {
        let Some(login) = review["user"]["login"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        if !is_repo_member(&review["author_association"]) {
            continue;
        }
        let state = js_string(&review["state"])
            .unwrap_or_default()
            .to_uppercase();
        if state == "DISMISSED" {
            latest_by_login.remove(login);
        } else if state == "APPROVED" || state == "CHANGES_REQUESTED" {
            latest_by_login.insert(login.to_string(), state);
        }
    }
    if latest_by_login.values().any(|v| v == "CHANGES_REQUESTED") {
        ReviewDecision::ChangesRequested
    } else if latest_by_login.values().any(|v| v == "APPROVED") {
        ReviewDecision::Approved
    } else {
        ReviewDecision::ReviewRequired
    }
}

/// Normalizes a GraphQL statusCheckRollup context into a flat check.
pub(crate) fn to_check_item(node: &Value) -> CheckItem {
    if node["__typename"].as_str() == Some("CheckRun") {
        return CheckItem {
            name: str_or(&node["name"], "check"),
            status: str_or(&node["status"], "COMPLETED"),
            conclusion: opt_str(&node["conclusion"]),
            url: opt_str(&node["detailsUrl"]),
            check_run_id: node["databaseId"].as_i64(),
        };
    }
    // StatusContext (legacy commit status): map its state onto the same shape.
    CheckItem {
        name: str_or(&node["context"], "status"),
        status: "COMPLETED".into(),
        conclusion: opt_str(&node["state"]),
        url: opt_str(&node["targetUrl"]),
        check_run_id: None,
    }
}

/// The repo-level merge settings that gate which strategies the merge and
/// auto-merge UI may offer.
pub(crate) fn allowed_merge_methods(repo: &Value) -> Vec<MergeMethod> {
    let mut methods = Vec::new();
    if truthy(&repo["mergeCommitAllowed"]) {
        methods.push(MergeMethod::Merge);
    }
    if truthy(&repo["squashMergeAllowed"]) {
        methods.push(MergeMethod::Squash);
    }
    if truthy(&repo["rebaseMergeAllowed"]) {
        methods.push(MergeMethod::Rebase);
    }
    methods
}

/// Whether branch rules hold `pr` up and GitHub says the viewer may merge past
/// them. False for anything a bypass can't fix (a draft, conflicts) or while
/// GitHub is still working mergeability out. A repo with a merge queue is left
/// out, since a direct merge there would jump the queue too.
pub(crate) fn can_bypass_rules(pr: &Value, repo: &Value) -> bool {
    truthy(&pr["viewerCanMergeAsAdmin"])
        && matches!(pr["mergeStateStatus"].as_str(), Some("BLOCKED" | "BEHIND"))
        && pr["mergeable"].as_str() == Some("MERGEABLE")
        && pr["state"].as_str() == Some("OPEN")
        && pr["isDraft"].as_bool() == Some(false)
        && pr["isMergeQueueEnabled"].as_bool() == Some(false)
        && !allowed_merge_methods(repo).is_empty()
}

/// Maps GitHub's PullRequestReviewState enum onto the shared state.
pub(crate) fn map_review_state(state: &Value) -> ReviewerState {
    match js_string(state).unwrap_or_default().to_uppercase().as_str() {
        "APPROVED" => ReviewerState::Approved,
        "CHANGES_REQUESTED" => ReviewerState::ChangesRequested,
        "COMMENTED" => ReviewerState::Commented,
        "DISMISSED" => ReviewerState::Dismissed,
        _ => ReviewerState::Pending,
    }
}

/// Merges GitHub's reviewer sources into one list: `latestReviews` (each
/// person's latest review), `latestOpinionatedReviews` (their latest approval
/// or changes request) and `reviewRequests` (still-outstanding requests). A
/// standing verdict wins over a later comment-only review, so a reply in a
/// thread doesn't hide a changes request. A request for someone who already
/// reviewed wins too: a fresh look is expected, so they read as pending.
fn to_reviewers(pr: &Value) -> Vec<Reviewer> {
    // In first-seen order, an update keeping its place, as a JavaScript Map does.
    fn put(reviewer: Reviewer, reviewers: &mut Vec<Reviewer>) {
        match reviewers.iter_mut().find(|r| r.login == reviewer.login) {
            Some(slot) => *slot = reviewer,
            None => reviewers.push(reviewer),
        }
    }
    let mut reviewers: Vec<Reviewer> = Vec::new();
    let review_nodes = arr(&pr["latestReviews"]["nodes"]).iter().chain(
        arr(&pr["latestOpinionatedReviews"]["nodes"])
            .iter()
            .filter(|node| map_review_state(&node["state"]) != ReviewerState::Commented),
    );
    for node in review_nodes {
        let Some(login) = node["author"]["login"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        put(
            Reviewer {
                login: login.to_string(),
                state: map_review_state(&node["state"]),
                is_requested: false,
                is_team: false,
                trusted: Some(is_repo_member(&node["authorAssociation"])),
                previous_state: None,
            },
            &mut reviewers,
        );
    }
    for node in arr(&pr["reviewRequests"]["nodes"]) {
        let reviewer = &node["requestedReviewer"];
        // GraphQL union: User, Mannequin and Bot carry `login`, Team carries `combinedSlug`.
        let login = if reviewer["login"].is_null() {
            &reviewer["combinedSlug"]
        } else {
            &reviewer["login"]
        };
        let Some(login) = login.as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let earlier = reviewers.iter().find(|r| r.login == login).cloned();
        put(
            Reviewer {
                login: login.to_string(),
                state: ReviewerState::Pending,
                is_requested: true,
                is_team: reviewer["__typename"].as_str() == Some("Team"),
                trusted: earlier.as_ref().and_then(|e| e.trusted),
                previous_state: earlier.map(|e| e.state),
            },
            &mut reviewers,
        );
    }
    reviewers
}

/// The viewer's own standing verdict on the PR. Read from
/// `latestOpinionatedReviews` rather than `latestReviews`, which also counts a
/// comment-only review, so replying to a thread after approving would read as
/// no approval. A pending request for the viewer wins, as in `to_reviewers`.
fn viewer_review_state(pr: &Value, viewer_login: &str) -> ReviewerState {
    let requested = arr(&pr["reviewRequests"]["nodes"])
        .iter()
        .any(|node| node["requestedReviewer"]["login"].as_str() == Some(viewer_login));
    if requested {
        return ReviewerState::Pending;
    }
    arr(&pr["latestOpinionatedReviews"]["nodes"])
        .iter()
        .find(|node| node["author"]["login"].as_str() == Some(viewer_login))
        .map(|review| map_review_state(&review["state"]))
        .unwrap_or(ReviewerState::Pending)
}

fn rollup_nodes(pr: &Value) -> &[Value] {
    arr(&pr["commits"]["nodes"][0]["commit"]["statusCheckRollup"]["contexts"]["nodes"])
}

fn non_null(nodes: &[Value]) -> impl Iterator<Item = &Value> {
    nodes.iter().filter(|n| !n.is_null())
}

/// Shapes the GraphQL `pullRequest` payload into a flat detail. `repo` is the
/// sibling `repository` node carrying the merge-method flags; without it the
/// merge buttons stay hidden. `viewer_login` is who the token belongs to.
pub fn to_pr_detail(pr: &Value, repo: Option<&Value>, viewer_login: Option<&str>) -> PrDetail {
    let comments = &pr["comments"];
    PrDetail {
        number: i64_or(&pr["number"], 0),
        title: str_or(&pr["title"], ""),
        body: str_or(&pr["body"], ""),
        state: str_or(&pr["state"], ""),
        draft: truthy(&pr["isDraft"]),
        author: str_or(&pr["author"]["login"], ""),
        author_id: None,
        base_ref: str_or(&pr["baseRefName"], ""),
        head_ref: str_or(&pr["headRefName"], ""),
        // "Cross repository" is GitHub's name for a head branch outside the repo the
        // PR targets, which for a PR is a fork of it.
        from_fork: truthy(&pr["isCrossRepository"]),
        head_sha: str_or(&pr["headRefOid"], ""),
        additions: i64_or(&pr["additions"], 0),
        deletions: i64_or(&pr["deletions"], 0),
        mergeable: str_or(&pr["mergeable"], "UNKNOWN"),
        // DIRTY is the merge state's name for conflicts, and may be reported
        // when `mergeable` isn't.
        has_conflicts: pr["mergeable"].as_str() == Some("CONFLICTING")
            || pr["mergeStateStatus"].as_str() == Some("DIRTY"),
        merge_methods: allowed_merge_methods(repo.unwrap_or(&Value::Null)),
        auto_merge_enabled: truthy(&pr["autoMergeRequest"]),
        can_enable_auto_merge: truthy(&pr["viewerCanEnableAutoMerge"]),
        can_disable_auto_merge: truthy(&pr["viewerCanDisableAutoMerge"]),
        can_bypass_rules: can_bypass_rules(pr, repo.unwrap_or(&Value::Null)),
        // A check the token may not read comes back as null.
        checks: non_null(rollup_nodes(pr)).map(to_check_item).collect(),
        checks_unavailable: None,
        review_threads: non_null(arr(&pr["reviewThreads"]["nodes"]))
            .map(to_review_thread)
            .collect(),
        review_threads_truncated: None,
        conversation: Some(
            non_null(arr(&comments["nodes"]))
                .map(|c| ReviewComment {
                    id: str_or(&c["id"], ""),
                    author: str_or(&c["author"]["login"], "ghost"),
                    author_id: None,
                    trusted: None,
                    is_bot: (c["author"]["__typename"].as_str() == Some("Bot")).then_some(true),
                    body: str_or(&c["body"], ""),
                    created_at: str_or(&c["createdAt"], ""),
                    url: opt_str(&c["url"]),
                })
                .collect(),
        ),
        conversation_truncated: Some(i64_or(&comments["totalCount"], 0) > len(&comments["nodes"])),
        reviewers: to_reviewers(pr),
        viewer_review: viewer_login
            .filter(|l| !l.is_empty())
            .map(|login| viewer_review_state(pr, login)),
    }
}

/// Shapes one GraphQL `PullRequestReviewThread`. GitHub reports `line` against
/// the current diff and nulls it once a push moves the code out from under the
/// thread, which is what `isOutdated` says too. `diffSide` names the file the
/// range ends in and `startDiffSide` the one it starts in; a range made on
/// github.com can start in the old file and end in the new one.
pub fn to_review_thread(thread: &Value) -> ReviewThread {
    let line = thread["line"].as_i64();
    let start_line = thread["startLine"].as_i64();
    let side_of = |v: &Value| {
        if v.as_str() == Some("LEFT") {
            DiffSide::Left
        } else {
            DiffSide::Right
        }
    };
    let side = side_of(&thread["diffSide"]);
    let start_side = side_of(&thread["startDiffSide"]);
    // GitHub sets `startLine` equal to `line` on some single-line threads; on
    // the other side, the same number is a different line and still a range.
    let is_range = matches!((start_line, line), (Some(s), Some(l)) if s != l || start_side != side);
    // Without an id there is nothing to address a reply or resolve to.
    let addressable = truthy(&thread["id"]);
    let comments = &thread["comments"];
    ReviewThread {
        id: str_or(&thread["id"], ""),
        path: opt_str(&thread["path"]),
        line,
        start_line: if is_range { start_line } else { None },
        start_side: is_range.then_some(start_side),
        original_line: thread["originalLine"].as_i64(),
        original_start_line: thread["originalStartLine"]
            .as_i64()
            .filter(|_| start_side == side),
        side,
        is_resolved: truthy(&thread["isResolved"]),
        is_outdated: truthy(&thread["isOutdated"]),
        can_reply: addressable && truthy(&thread["viewerCanReply"]),
        can_resolve: addressable && truthy(&thread["viewerCanResolve"]),
        can_unresolve: addressable && truthy(&thread["viewerCanUnresolve"]),
        comments_truncated: (i64_or(&comments["totalCount"], 0) > len(&comments["nodes"]))
            .then_some(true),
        comments: non_null(arr(&comments["nodes"]))
            .map(|comment| ReviewComment {
                id: str_or(&comment["id"], ""),
                author: str_or(&comment["author"]["login"], ""),
                author_id: None,
                trusted: Some(is_repo_member(&comment["authorAssociation"])),
                is_bot: (comment["author"]["__typename"].as_str() == Some("Bot")).then_some(true),
                body: str_or(&comment["body"], ""),
                created_at: str_or(&comment["createdAt"], ""),
                url: opt_str(&comment["url"]).filter(|u| !u.is_empty()),
            })
            .collect(),
    }
}

/// Aggregates already-normalized checks into the buckets a summary needs. Reads
/// the GraphQL rollup's vocabulary: uppercase enums, and a legacy StatusContext
/// whose "still running" arrives as a `PENDING` conclusion rather than as an
/// incomplete status.
pub fn summarize_check_items(items: &[CheckItem]) -> ChecksSummary {
    let (mut success, mut failure, mut pending) = (0, 0, 0);
    for item in items {
        let conclusion = item.conclusion.as_deref().unwrap_or("").to_uppercase();
        if item.status.to_uppercase() != "COMPLETED"
            || matches!(conclusion.as_str(), "PENDING" | "EXPECTED")
        {
            pending += 1;
        } else if matches!(conclusion.as_str(), "SUCCESS" | "NEUTRAL" | "SKIPPED") {
            success += 1;
        } else {
            failure += 1;
        }
    }
    ChecksSummary {
        total: items.len() as i64,
        success,
        failure,
        pending,
    }
}

/// Maps GitHub's PullRequestReviewDecision enum onto the shared verdict.
pub(crate) fn to_review_decision(value: &Value) -> Option<ReviewDecision> {
    match js_string(value).unwrap_or_default().to_uppercase().as_str() {
        "APPROVED" => Some(ReviewDecision::Approved),
        "CHANGES_REQUESTED" => Some(ReviewDecision::ChangesRequested),
        "REVIEW_REQUIRED" => Some(ReviewDecision::ReviewRequired),
        _ => None,
    }
}

/// Shapes a PullRequest node from the stack queries into one layer of a stack.
///
/// `needs_update` starts from GitHub's `mergeStateStatus`, which is only worth a
/// little: `BEHIND` is reported solely where the base branch requires branches
/// to be up to date before merging, so on an unprotected repo a badly-behind
/// layer still reads `CLEAN`. `GithubClient::pr_stack` settles the question
/// itself by comparing each pair of adjacent branches; this is the cheap signal
/// it starts from, not the answer.
pub fn to_stack_entry(node: &Value, pr_ref: PrRef, is_current: bool) -> StackEntry {
    let checks: Vec<CheckItem> = non_null(rollup_nodes(node)).map(to_check_item).collect();
    let state = js_string(&node["state"])
        .unwrap_or_else(|| "OPEN".into())
        .to_lowercase();
    StackEntry {
        pr_ref,
        number: i64_or(&node["number"], 0),
        title: str_or(&node["title"], ""),
        url: str_or(&node["url"], ""),
        base_ref: str_or(&node["baseRefName"], ""),
        head_ref: str_or(&node["headRefName"], ""),
        head_sha: str_or(&node["headRefOid"], ""),
        merged: state == "merged",
        state,
        draft: truthy(&node["isDraft"]),
        queued: truthy(&node["isInMergeQueue"]),
        checks: summarize_check_items(&checks),
        review_decision: to_review_decision(&node["reviewDecision"]),
        is_current,
        needs_update: js_string(&node["mergeStateStatus"])
            .unwrap_or_default()
            .to_uppercase()
            == "BEHIND",
        status_known: true,
    }
}

/// Shapes a GraphQL PullRequest node into an involvement row. GraphQL's
/// `PullRequestState` splits closed into CLOSED and MERGED where the REST
/// search only reports open and closed, so the extra bit moves into `merged`
/// and `state` stays on the REST vocabulary the rest of the app renders.
pub(crate) fn to_pr_involvement(node: &Value) -> PrInvolvement {
    let state = js_string(&node["state"])
        .unwrap_or_else(|| "OPEN".into())
        .to_uppercase();
    PrInvolvement {
        summary: PrSummary {
            number: i64_or(&node["number"], 0),
            title: str_or(&node["title"], ""),
            url: str_or(&node["url"], ""),
            owner: str_or(&node["repository"]["owner"]["login"], ""),
            repo: str_or(&node["repository"]["name"], ""),
            author: str_or(&node["author"]["login"], ""),
            draft: truthy(&node["isDraft"]),
            state: if state == "OPEN" { "open" } else { "closed" }.into(),
            created_at: str_or(&node["createdAt"], ""),
            updated_at: str_or(&node["updatedAt"], ""),
            base_ref: None,
            head_ref: None,
            closed_at: None,
        },
        merged: state == "MERGED",
        my_review_states: arr(&node["reviews"]["nodes"])
            .iter()
            .map(|r| map_review_state(&r["state"]))
            // A PENDING review is an unsubmitted draft only the viewer can see; it
            // says nothing about their verdict.
            .filter(|s| *s != ReviewerState::Pending)
            .collect(),
    }
}

/// The event-log `externalId` for a GitHub review, shared by the in-app submit
/// and the review sync so each recognises what the other logged.
pub fn review_external_id(node_id: &str) -> String {
    format!("github:review:{node_id}")
}

/// Encodes a repo-relative path for the contents API, refusing anything that
/// would address something other than a file inside the repository.
///
/// The traversal check is the load-bearing part. Percent-encoding leaves `.`
/// alone, so `..` survives encoding intact, and URL parsing resolves
/// dot-segments before the request goes out, which turns
/// `contents/../../../../user/repos` into `api.github.com/user/repos`, sent with
/// the user's token. The path can be chosen by a model reading an untrusted
/// pull request, so this is checked in the client as well as at the route and
/// tool boundaries: the escape is silent, and one missed caller is enough.
pub fn encode_repo_path(path: &str) -> Result<String, ClientError> {
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if segments.iter().any(|s| *s == "." || *s == "..") {
        return Err(ClientError::InvalidInput(
            "path must stay inside the repository".into(),
        ));
    }
    Ok(segments
        .iter()
        .map(|s| encode_uri_component(s))
        .collect::<Vec<_>>()
        .join("/"))
}

/// A GraphQL pull request in the REST shape `to_pr_summary` reads, so both
/// transports share one mapping. GraphQL's MERGED is REST's closed.
pub(crate) fn rest_like_pr(node: &Value) -> Value {
    let owner = str_or(&node["repository"]["owner"]["login"], "");
    let repo = str_or(&node["repository"]["name"], "");
    let mut out = json!({
        "number": node["number"],
        "title": node["title"],
        "html_url": node["url"],
        "repository_url": format!("https://api.github.com/repos/{owner}/{repo}"),
        "user": { "login": str_or(&node["author"]["login"], "") },
        "draft": truthy(&node["isDraft"]),
        "state": if node["state"].as_str() == Some("OPEN") { "open" } else { "closed" },
        "created_at": node["createdAt"],
        "updated_at": node["updatedAt"],
    });
    // A node read without `closedAt` leaves it off the summary, not null.
    if let Some(closed_at) = node.get("closedAt") {
        out["closed_at"] = closed_at.clone();
    }
    out
}

/// A GraphQL issue in the REST shape `to_issue_summary` reads.
pub(crate) fn rest_like_issue(node: &Value) -> Value {
    json!({
        "number": node["number"],
        "title": node["title"],
        "html_url": node["url"],
        "state": js_string(&node["state"]).unwrap_or_else(|| "OPEN".into()).to_lowercase(),
        "user": { "login": str_or(&node["author"]["login"], "") },
        "assignees": arr(&node["assignees"]["nodes"]).iter().map(|a| json!({ "login": a["login"] })).collect::<Vec<_>>(),
        "labels": arr(&node["labels"]["nodes"]).iter().map(|l| json!({ "name": l["name"], "color": l["color"] })).collect::<Vec<_>>(),
        "created_at": node["createdAt"],
        "updated_at": node["updatedAt"],
        "comments": i64_or(&node["comments"]["totalCount"], 0),
        "body": node["body"],
    })
}

/// REST's `mergeable`: true, false, or null while GitHub is still working it out.
fn rest_mergeable(value: &Value) -> Option<bool> {
    match value.as_str() {
        Some("MERGEABLE") => Some(true),
        Some("CONFLICTING") => Some(false),
        _ => None,
    }
}

/// A GraphQL pull request's status fields as a [`PrStatus`].
pub(crate) fn pr_status_from_node(pr: &Value) -> PrStatus {
    let contexts = rollup_nodes(pr);
    let lower = |v: &Value| js_string(v).unwrap_or_default().to_lowercase();
    let runs: Vec<Value> = contexts
        .iter()
        .filter(|c| c["__typename"].as_str() == Some("CheckRun"))
        .map(|c| {
            json!({
                "status": lower(&c["status"]),
                "conclusion": if truthy(&c["conclusion"]) { Value::String(lower(&c["conclusion"])) } else { Value::Null },
            })
        })
        .collect();
    // EXPECTED is a required status that hasn't reported yet, so it waits
    // like REST's pending rather than counting as a failure.
    let statuses: Vec<Value> = contexts
        .iter()
        .filter(|c| c["__typename"].as_str() == Some("StatusContext"))
        .map(|c| {
            let state = if c["state"].as_str() == Some("EXPECTED") {
                "pending".into()
            } else {
                lower(&c["state"])
            };
            json!({ "state": state })
        })
        .collect();
    PrStatus {
        state: if pr["state"].as_str() == Some("OPEN") {
            "open"
        } else {
            "closed"
        }
        .into(),
        merged: truthy(&pr["merged"]),
        mergeable: rest_mergeable(&pr["mergeable"]),
        mergeable_state: js_string(&pr["mergeStateStatus"])
            .unwrap_or_else(|| "unknown".into())
            .to_lowercase(),
        head_sha: opt_str(&pr["headRefOid"]),
        checks: sum_check_summaries(
            summarize_checks(&runs),
            summarize_commit_statuses(&statuses),
        ),
    }
}

/// A GraphQL pull request's reviews in the REST shape
/// `summarize_review_decision` reads, in submission order as REST gives them.
pub(crate) fn rest_like_reviews(pr: &Value) -> Vec<Value> {
    arr(&pr["reviews"]["nodes"])
        .iter()
        .map(|r| {
            json!({
                "state": r["state"],
                "author_association": r["authorAssociation"],
                "user": { "login": r["author"]["login"] },
            })
        })
        .collect()
}

/// A fork's head branch as `owner:branch`, GitHub's own label for it. Git
/// refuses `:` in a branch name, so a fork's same-named branch can never be
/// mistaken for one of the repo's own.
pub fn fork_qualified(branch: &str, is_cross_repository: bool, head_owner: Option<&str>) -> String {
    if branch.is_empty() || !is_cross_repository {
        return branch.to_string();
    }
    format!("{}:{branch}", head_owner.unwrap_or("fork"))
}

/// A JSON object of GraphQL variables.
pub(crate) fn variables(pairs: impl IntoIterator<Item = (String, Value)>) -> Value {
    Value::Object(pairs.into_iter().collect::<Map<_, _>>())
}
