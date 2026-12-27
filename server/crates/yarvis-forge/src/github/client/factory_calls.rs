//! The calls the factory makes as the yarvis GitHub App, and the approval it
//! submits as the user. The calls behind a signed approval of any PR are here
//! too. Kept apart from the dashboard's calls so the app's write surface is in
//! one place.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::super::app::{InstallationAccess, InstallationToken};
use super::super::errors::ClientError;
use super::super::json::{arr, opt_str, str_or};
use super::super::shapes::allowed_merge_methods;
use super::{GithubClient, repo_path};
use crate::types::pr::MergeMethod;

const CREATE_COMMIT_ON_BRANCH_MUTATION: &str = "mutation($input: CreateCommitOnBranchInput!) {
  createCommitOnBranch(input: $input) { commit { oid } }
}";

/// One signed commit to publish with `createCommitOnBranch`. GitHub signs a
/// commit an app makes this way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitOnBranch {
    pub owner: String,
    pub repo: String,
    pub branch: String,
    /// The branch head this commit goes on. GitHub refuses the call when the
    /// branch has moved, so a push in between can't be overwritten.
    pub expected_head: String,
    pub headline: String,
    pub body: String,
    /// Path and full contents of each file added or changed.
    pub additions: Vec<(String, Vec<u8>)>,
    pub deletions: Vec<String>,
}

/// A pull request to open, from `head` into `base`, both branch names in the
/// same repo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewPullRequest<'a> {
    pub title: &'a str,
    /// Markdown, shown as written.
    pub body: &'a str,
    pub head: &'a str,
    pub base: &'a str,
    pub draft: bool,
}

/// A pull request GitHub has: its number and its page on github.com.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatedPr {
    pub number: i64,
    pub url: String,
}

/// A commit object as GitHub stores it: its tree and its parents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitCommit {
    pub tree: String,
    pub parents: Vec<String>,
    pub author_email: Option<String>,
    pub committer_email: Option<String>,
    /// GitHub verified the commit's signature.
    pub verified: bool,
}

/// `name` with each `/`-separated segment percent-encoded, so a branch name
/// can't change which API path is asked for.
fn encode_ref_path(name: &str) -> String {
    name.split('/')
        .map(|segment| {
            segment
                .bytes()
                .map(|b| match b {
                    b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                        (b as char).to_string()
                    }
                    _ => format!("%{b:02X}"),
                })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// An approval the user submitted, as GitHub recorded it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalReview {
    pub id: i64,
    /// The commit GitHub recorded the approval on.
    pub commit_id: String,
}

/// What the user is shown when they approve a pull request. They sign its
/// repo, head and base.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalTarget {
    /// `owner/name` as GitHub spells it.
    pub repo_full_name: String,
    pub title: String,
    pub author_login: String,
    pub url: String,
    /// Neither merged nor closed.
    pub is_open: bool,
    pub is_draft: bool,
    pub head_sha: String,
    pub base_ref: String,
}

/// One submitted review on a PR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrReviewState {
    pub id: i64,
    /// `APPROVED`, `CHANGES_REQUESTED`, `COMMENTED`, `DISMISSED` or `PENDING`.
    pub state: String,
    pub commit_id: Option<String>,
    pub author_login: Option<String>,
}

fn review_from(node: &Value) -> Option<PrReviewState> {
    Some(PrReviewState {
        id: node["id"].as_i64()?,
        state: str_or(&node["state"], ""),
        commit_id: opt_str(&node["commit_id"]),
        author_login: opt_str(&node["user"]["login"]),
    })
}

const FACTORY_PR_STATE_QUERY: &str = "query($owner:String!,$repo:String!,$number:Int!){
  repository(owner:$owner,name:$repo){
    mergeCommitAllowed squashMergeAllowed rebaseMergeAllowed
    pullRequest(number:$number){
      state merged isDraft headRefOid baseRefName mergeStateStatus isMergeQueueEnabled
      latestOpinionatedReviews(first:50){ nodes{ state } }
    }
  }
}";

const FACTORY_CHECKS_QUERY: &str = "query($owner:String!,$repo:String!,$oid:GitObjectID!){
  repository(owner:$owner,name:$repo){ object(oid:$oid){ ... on Commit {
    oid statusCheckRollup{ contexts(first:100){ nodes{
      __typename
      ... on CheckRun { status conclusion }
      ... on StatusContext { state }
    }}}
  }}}
}";

const MERGE_WITH_MESSAGE_MUTATION: &str = "mutation($id:ID!,$method:PullRequestMergeMethod!,$head:GitObjectID!,$headline:String!,$body:String!){
  mergePullRequest(input:{pullRequestId:$id, mergeMethod:$method, expectedHeadOid:$head, commitHeadline:$headline, commitBody:$body}){ clientMutationId }
}";

/// How one CI check on a PR's head ended, for the factory's merge decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckOutcome {
    Success,
    Failure,
    Pending,
    /// Skipped, neutral or stale: it didn't run to a verdict, so
    /// it proves nothing either way.
    Skipped,
}

/// What the factory reads about a PR it published before it merges it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FactoryPrState {
    /// `OPEN`, `CLOSED` or `MERGED`.
    pub state: String,
    pub merged: bool,
    pub is_draft: bool,
    pub head_sha: Option<String>,
    pub base_ref: Option<String>,
    /// GitHub's `mergeStateStatus`; `CLEAN` when the branch rules, required
    /// checks included, allow a merge.
    pub merge_state_status: Option<String>,
    /// The commit [`checks`](Self::checks) ran on: the PR's head, read by
    /// its oid.
    pub checks_sha: Option<String>,
    /// Every check run and commit status on that commit.
    pub checks: Vec<CheckOutcome>,
    /// A reviewer's last word on the PR asks for changes.
    pub changes_requested: bool,
    /// PRs into the base branch go through a merge queue.
    pub merge_queue: bool,
    /// The merge strategies the repo allows.
    pub merge_methods: Vec<MergeMethod>,
}

impl FactoryPrState {
    /// How to merge the PR: squashed when the repo allows it, or any way it
    /// does allow.
    pub fn merge_method(&self) -> MergeMethod {
        if self.merge_methods.contains(&MergeMethod::Squash) {
            return MergeMethod::Squash;
        }
        self.merge_methods
            .first()
            .copied()
            .unwrap_or(MergeMethod::Squash)
    }
}

fn check_from(node: &Value) -> Option<CheckOutcome> {
    Some(match node["__typename"].as_str()? {
        "CheckRun" if node["status"].as_str() != Some("COMPLETED") => CheckOutcome::Pending,
        "CheckRun" => match node["conclusion"].as_str() {
            Some("SUCCESS") => CheckOutcome::Success,
            // A cancelled run may be re-run, so it holds the merge like one
            // still running, until the pending grace runs out.
            Some("CANCELLED") => CheckOutcome::Pending,
            Some("SKIPPED" | "NEUTRAL" | "STALE") => CheckOutcome::Skipped,
            // FAILURE, TIMED_OUT, STARTUP_FAILURE and ACTION_REQUIRED.
            _ => CheckOutcome::Failure,
        },
        "StatusContext" => match node["state"].as_str() {
            Some("SUCCESS") => CheckOutcome::Success,
            Some("PENDING" | "EXPECTED") => CheckOutcome::Pending,
            _ => CheckOutcome::Failure,
        },
        _ => return None,
    })
}

/// `commit` is the head commit's object as [`FACTORY_CHECKS_QUERY`] reads it,
/// `Null` for a PR with no head.
fn factory_pr_state_from(repository: &Value, commit: &Value) -> FactoryPrState {
    let pr = &repository["pullRequest"];
    let contexts = &commit["statusCheckRollup"]["contexts"]["nodes"];
    FactoryPrState {
        state: str_or(&pr["state"], ""),
        merged: pr["merged"].as_bool().unwrap_or(false),
        is_draft: pr["isDraft"].as_bool().unwrap_or(false),
        head_sha: opt_str(&pr["headRefOid"]),
        base_ref: opt_str(&pr["baseRefName"]),
        merge_state_status: opt_str(&pr["mergeStateStatus"]),
        checks_sha: opt_str(&commit["oid"]),
        checks: arr(contexts).iter().filter_map(check_from).collect(),
        changes_requested: arr(&pr["latestOpinionatedReviews"]["nodes"])
            .iter()
            .any(|review| review["state"] == "CHANGES_REQUESTED"),
        merge_queue: pr["isMergeQueueEnabled"] == true,
        merge_methods: allowed_merge_methods(repository),
    }
}
impl GithubClient {
    /// The app installation on `owner/repo`. Called with the app's JWT.
    pub async fn repo_installation_id(&self, owner: &str, repo: &str) -> Result<i64, ClientError> {
        let path = format!("{}/installation", repo_path(owner, repo)?);
        let body = self.api(&path).await?;
        body["id"].as_i64().ok_or_else(|| {
            ClientError::Other(format!(
                "GitHub's answer for the app installation on {owner}/{repo} had no id"
            ))
        })
    }

    /// The slug of the app installed on `owner/repo`. Called with the app's
    /// JWT. Its bot account's login is `<slug>[bot]`.
    pub async fn repo_installation_app_slug(
        &self,
        owner: &str,
        repo: &str,
    ) -> Result<String, ClientError> {
        let path = format!("{}/installation", repo_path(owner, repo)?);
        let body = self.api(&path).await?;
        opt_str(&body["app_slug"]).ok_or_else(|| {
            ClientError::Other(format!(
                "GitHub's answer for the app installation on {owner}/{repo} had no app slug"
            ))
        })
    }

    /// Mints an installation token limited to `repo` and to `access`. Called
    /// with the app's JWT.
    pub async fn create_installation_token(
        &self,
        installation_id: i64,
        repo: &str,
        access: InstallationAccess,
    ) -> Result<InstallationToken, ClientError> {
        let path = format!("/app/installations/{installation_id}/access_tokens");
        let response = self
            .send_rest(
                &path,
                Method::POST,
                &json!({ "repositories": [repo], "permissions": access.permissions() }),
            )
            .await?;
        let body = Self::parse_json(&response, &path)?;
        match (opt_str(&body["token"]), opt_str(&body["expires_at"])) {
            (Some(token), Some(expires_at)) => Ok(InstallationToken { token, expires_at }),
            _ => Err(ClientError::Other(
                "GitHub's installation token answer had no token".into(),
            )),
        }
    }

    /// The commit `branch` points at, or `None` when it doesn't exist.
    pub async fn branch_head(
        &self,
        owner: &str,
        repo: &str,
        branch: &str,
    ) -> Result<Option<String>, ClientError> {
        let url = format!(
            "{}{}/git/ref/heads/{}",
            self.api_base(),
            repo_path(owner, repo)?,
            encode_ref_path(branch)
        );
        let response = self
            .rest_send(self.rest_request(Method::GET, url, super::JSON_MEDIA_TYPE))
            .await?;
        if response.status == 404 {
            return Ok(None);
        }
        if !response.ok() {
            return Err(self.error_from(&response, "read a branch"));
        }
        let body = Self::parse_json(&response, "read a branch")?;
        Ok(opt_str(&body["object"]["sha"]))
    }

    /// Creates `branch` at `sha`.
    pub async fn create_branch(
        &self,
        owner: &str,
        repo: &str,
        branch: &str,
        sha: &str,
    ) -> Result<(), ClientError> {
        let path = format!("{}/git/refs", repo_path(owner, repo)?);
        self.mutate(
            &path,
            Method::POST,
            &json!({ "ref": format!("refs/heads/{branch}"), "sha": sha }),
        )
        .await
    }

    /// Publishes one commit and returns its oid.
    pub async fn create_commit_on_branch(
        &self,
        commit: &CommitOnBranch,
    ) -> Result<String, ClientError> {
        let additions: Vec<Value> = commit
            .additions
            .iter()
            .map(|(path, contents)| json!({ "path": path, "contents": STANDARD.encode(contents) }))
            .collect();
        let deletions: Vec<Value> = commit
            .deletions
            .iter()
            .map(|path| json!({ "path": path }))
            .collect();
        let input = json!({
            "branch": {
                "repositoryNameWithOwner": format!("{}/{}", commit.owner, commit.repo),
                "branchName": commit.branch,
            },
            "message": { "headline": commit.headline, "body": commit.body },
            "expectedHeadOid": commit.expected_head,
            "fileChanges": { "additions": additions, "deletions": deletions },
        });
        let data = self
            .graphql_strict(CREATE_COMMIT_ON_BRANCH_MUTATION, json!({ "input": input }))
            .await?;
        opt_str(&data["createCommitOnBranch"]["commit"]["oid"]).ok_or_else(|| {
            ClientError::Other("GitHub's createCommitOnBranch answer had no commit".into())
        })
    }

    pub async fn create_pull_request(
        &self,
        owner: &str,
        repo: &str,
        pr: &NewPullRequest<'_>,
    ) -> Result<CreatedPr, ClientError> {
        let path = format!("{}/pulls", repo_path(owner, repo)?);
        let response = self
            .send_rest(
                &path,
                Method::POST,
                &json!({
                    "title": pr.title,
                    "body": pr.body,
                    "head": pr.head,
                    "base": pr.base,
                    "draft": pr.draft,
                }),
            )
            .await?;
        let body = Self::parse_json(&response, &path)?;
        match (body["number"].as_i64(), opt_str(&body["html_url"])) {
            (Some(number), Some(url)) => Ok(CreatedPr { number, url }),
            _ => Err(ClientError::Other(
                "GitHub's new pull request answer had no number".into(),
            )),
        }
    }

    /// Approves the PR as this client's user, on `commit_id` only, so the
    /// approval can't land on a commit pushed after the user looked.
    pub async fn approve_pull_request(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
        commit_id: &str,
    ) -> Result<ApprovalReview, ClientError> {
        let review = self
            .post_review(
                owner,
                repo,
                number,
                &json!({ "event": "APPROVE", "commit_id": commit_id, "body": "" }),
            )
            .await?;
        match (review["id"].as_i64(), opt_str(&review["commit_id"])) {
            (Some(id), Some(commit_id)) => Ok(ApprovalReview { id, commit_id }),
            _ => Err(ClientError::Other(
                "GitHub's answer to the approval had no review id".into(),
            )),
        }
    }

    /// One review by its id, or `None` when GitHub has no such review.
    pub async fn pull_request_review(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
        review_id: i64,
    ) -> Result<Option<PrReviewState>, ClientError> {
        let url = format!(
            "{}{}/pulls/{number}/reviews/{review_id}",
            self.api_base(),
            repo_path(owner, repo)?
        );
        let response = self
            .rest_send(self.rest_request(Method::GET, url, super::JSON_MEDIA_TYPE))
            .await?;
        if response.status == 404 {
            return Ok(None);
        }
        if !response.ok() {
            return Err(self.error_from(&response, "read a review"));
        }
        let body = Self::parse_json(&response, "read a review")?;
        Ok(review_from(&body))
    }

    /// The PR as it is now, for asking the user to approve it.
    pub async fn approval_target(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
    ) -> Result<ApprovalTarget, ClientError> {
        let path = format!("{}/pulls/{number}", repo_path(owner, repo)?);
        let pr = self.api(&path).await?;
        let target = (|| {
            Some(ApprovalTarget {
                repo_full_name: opt_str(&pr["base"]["repo"]["full_name"])?,
                title: str_or(&pr["title"], ""),
                author_login: opt_str(&pr["user"]["login"])?,
                url: str_or(&pr["html_url"], ""),
                is_open: pr["state"] == "open",
                is_draft: pr["draft"].as_bool().unwrap_or(false),
                head_sha: opt_str(&pr["head"]["sha"])?,
                base_ref: opt_str(&pr["base"]["ref"])?,
            })
        })();
        target.ok_or_else(|| {
            ClientError::Other(format!(
                "GitHub's answer for {owner}/{repo}#{number} was missing its repo, author, head or base"
            ))
        })
    }

    /// Whether the PR is still a draft.
    pub async fn pull_request_is_draft(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
    ) -> Result<bool, ClientError> {
        let path = format!("{}/pulls/{number}", repo_path(owner, repo)?);
        let body = self.api(&path).await?;
        Ok(body["draft"].as_bool().unwrap_or(false))
    }

    /// The PR's first 100 submitted reviews, oldest first.
    pub async fn pull_request_reviews(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
    ) -> Result<Vec<PrReviewState>, ClientError> {
        let path = format!(
            "{}/pulls/{number}/reviews?per_page=100",
            repo_path(owner, repo)?
        );
        let body = self.api(&path).await?;
        Ok(arr(&body).iter().filter_map(review_from).collect())
    }

    /// The open pull request the account `login` opened from `head` into
    /// `base`, if any. One anyone else opened from the same branch is left out.
    pub async fn bot_pull_request_for_head(
        &self,
        owner: &str,
        repo: &str,
        head: &str,
        base: &str,
        login: &str,
    ) -> Result<Option<CreatedPr>, ClientError> {
        let path = format!(
            "{}/pulls?state=open&per_page=100&head={}:{}&base={}",
            repo_path(owner, repo)?,
            encode_ref_path(owner),
            encode_ref_path(head),
            encode_ref_path(base)
        );
        let body = self.api(&path).await?;
        Ok(arr(&body)
            .iter()
            .filter(|pr| {
                pr["user"]["login"].as_str() == Some(login)
                    && pr["head"]["ref"].as_str() == Some(head)
                    && pr["base"]["ref"].as_str() == Some(base)
            })
            .find_map(|pr| {
                Some(CreatedPr {
                    number: pr["number"].as_i64()?,
                    url: opt_str(&pr["html_url"])?,
                })
            }))
    }

    /// The PR's state, head, base and merge state, then every check on the
    /// head commit, read by its oid so the checks are that commit's.
    pub async fn factory_pr_state(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
    ) -> Result<FactoryPrState, ClientError> {
        repo_path(owner, repo)?;
        let data = self
            .graphql_strict(
                FACTORY_PR_STATE_QUERY,
                json!({ "owner": owner, "repo": repo, "number": number }),
            )
            .await?;
        let pr = &data["repository"]["pullRequest"];
        if pr.is_null() {
            return Err(ClientError::Other(format!(
                "GitHub has no PR {owner}/{repo}#{number}"
            )));
        }
        let commit = match opt_str(&pr["headRefOid"]) {
            Some(oid) => {
                let checks = self
                    .graphql_strict(
                        FACTORY_CHECKS_QUERY,
                        json!({ "owner": owner, "repo": repo, "oid": oid }),
                    )
                    .await?;
                checks["repository"]["object"].clone()
            }
            None => Value::Null,
        };
        Ok(factory_pr_state_from(&data["repository"], &commit))
    }

    /// Merges like `merge_pull_request`, with the commit's headline and body
    /// given, so GitHub doesn't build them from the PR's title and commits.
    #[allow(clippy::too_many_arguments)]
    pub async fn merge_pull_request_with_message(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
        method: MergeMethod,
        expected_head_sha: &str,
        headline: &str,
        body: &str,
    ) -> Result<(), ClientError> {
        let id = self.resolve_pr_node_id(owner, repo, number).await?;
        self.graphql_strict(
            MERGE_WITH_MESSAGE_MUTATION,
            json!({
                "id": id,
                "method": method,
                "head": expected_head_sha,
                "headline": headline,
                "body": body,
            }),
        )
        .await
        .map(|_| ())
    }

    /// Dismisses one review, with `message` shown on the PR.
    pub async fn dismiss_review(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
        review_id: i64,
        message: &str,
    ) -> Result<(), ClientError> {
        let path = format!(
            "{}/pulls/{number}/reviews/{review_id}/dismissals",
            repo_path(owner, repo)?
        );
        self.send_rest(
            &path,
            Method::PUT,
            &json!({ "message": message, "event": "DISMISS" }),
        )
        .await
        .map(|_| ())
    }

    /// Comments `comment` on the PR, then closes it.
    pub async fn close_pull_request(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
        comment: &str,
    ) -> Result<(), ClientError> {
        let base = repo_path(owner, repo)?;
        self.send_rest(
            &format!("{base}/issues/{number}/comments"),
            Method::POST,
            &json!({ "body": comment }),
        )
        .await?;
        self.send_rest(
            &format!("{base}/pulls/{number}"),
            Method::PATCH,
            &json!({ "state": "closed" }),
        )
        .await
        .map(|_| ())
    }

    /// Whether GitHub requires a status check before a merge into `branch`,
    /// through branch protection or a ruleset. Both reads need only read
    /// access to the repo's metadata.
    pub async fn branch_requires_status_checks(
        &self,
        owner: &str,
        repo: &str,
        branch: &str,
    ) -> Result<bool, ClientError> {
        let base = repo_path(owner, repo)?;
        let branch = encode_ref_path(branch);
        let protected = self.api(&format!("{base}/branches/{branch}")).await?;
        let required = &protected["protection"]["required_status_checks"];
        if !arr(&required["contexts"]).is_empty() || !arr(&required["checks"]).is_empty() {
            return Ok(true);
        }
        let rules = self
            .api(&format!("{base}/rules/branches/{branch}?per_page=100"))
            .await?;
        Ok(arr(&rules).iter().any(|rule| {
            rule["type"] == "required_status_checks"
                && !arr(&rule["parameters"]["required_status_checks"]).is_empty()
        }))
    }

    /// Whether a ruleset on `branch` stops a new push from merging on an
    /// approval of an earlier commit: it requires a review, and either
    /// dismisses stale ones or needs the last push approved. Classic branch
    /// protection isn't seen, since reading it takes admin access.
    pub async fn branch_requires_current_approval(
        &self,
        owner: &str,
        repo: &str,
        branch: &str,
    ) -> Result<bool, ClientError> {
        let rules = self
            .api(&format!(
                "{}/rules/branches/{}?per_page=100",
                repo_path(owner, repo)?,
                encode_ref_path(branch)
            ))
            .await?;
        Ok(arr(&rules).iter().any(|rule| {
            let p = &rule["parameters"];
            rule["type"] == "pull_request"
                && p["required_approving_review_count"].as_i64().unwrap_or(0) > 0
                && (p["dismiss_stale_reviews_on_push"] == true
                    || p["require_last_push_approval"] == true)
        }))
    }

    /// The GitHub login that authored each of the PR's first 100 commits,
    /// `None` for one GitHub couldn't tie to an account.
    pub async fn pull_request_commit_authors(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
    ) -> Result<Vec<Option<String>>, ClientError> {
        let path = format!(
            "{}/pulls/{number}/commits?per_page=100",
            repo_path(owner, repo)?
        );
        let body = self.api(&path).await?;
        Ok(arr(&body)
            .iter()
            .map(|c| opt_str(&c["author"]["login"]))
            .collect())
    }

    /// The first line of each of the PR's first 100 commits, oldest first.
    pub async fn pull_request_commit_subjects(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
    ) -> Result<Vec<String>, ClientError> {
        let path = format!(
            "{}/pulls/{number}/commits?per_page=100",
            repo_path(owner, repo)?
        );
        let body = self.api(&path).await?;
        Ok(arr(&body)
            .iter()
            .filter_map(|c| c["commit"]["message"].as_str())
            .map(|m| m.lines().next().unwrap_or_default().to_string())
            .collect())
    }
    /// The commit object `sha`: its tree, parents, who wrote it and whether
    /// GitHub verified its signature.
    pub async fn git_commit(
        &self,
        owner: &str,
        repo: &str,
        sha: &str,
    ) -> Result<GitCommit, ClientError> {
        if !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ClientError::InvalidInput(format!(
                "{sha} isn't a commit id"
            )));
        }
        let path = format!("{}/git/commits/{sha}", repo_path(owner, repo)?);
        let body = self.api(&path).await?;
        let tree = opt_str(&body["tree"]["sha"])
            .ok_or_else(|| ClientError::Other("GitHub's commit had no tree".into()))?;
        let parents = arr(&body["parents"])
            .iter()
            .filter_map(|p| opt_str(&p["sha"]))
            .collect();
        Ok(GitCommit {
            tree,
            parents,
            author_email: opt_str(&body["author"]["email"]),
            committer_email: opt_str(&body["committer"]["email"]),
            verified: body["verification"]["verified"].as_bool().unwrap_or(false),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::super::super::test_support::*;
    use super::super::super::transport::{HttpRequest, HttpResponse};
    use super::*;

    type Calls = Arc<Mutex<Vec<HttpRequest>>>;

    fn fake_client(
        answer: impl Fn(&HttpRequest) -> HttpResponse + Send + Sync + 'static,
    ) -> (GithubClient, Calls) {
        let calls: Calls = Arc::default();
        let seen = calls.clone();
        let client = client(move |request| {
            let reply = answer(&request);
            seen.lock().unwrap().push(request);
            reply
        });
        (client, calls)
    }

    #[tokio::test]
    async fn a_commit_on_branch_carries_the_expected_head_and_base64_contents() {
        let (client, calls) = fake_client(|request| {
            assert!(request.url.ends_with("/graphql"));
            ok_json(&json!({ "data": { "createCommitOnBranch": { "commit": { "oid": "c2" } } } }))
        });
        let oid = client
            .create_commit_on_branch(&CommitOnBranch {
                owner: "acme".into(),
                repo: "widget".into(),
                branch: "yarvis/fix".into(),
                expected_head: "c1".into(),
                headline: "Fix the thing".into(),
                body: String::new(),
                additions: vec![("src/a.rs".into(), b"fn a() {}\n".to_vec())],
                deletions: vec!["old.txt".into()],
            })
            .await
            .unwrap();
        assert_eq!(oid, "c2");
        let sent = body_json(&calls.lock().unwrap()[0]);
        let input = &sent["variables"]["input"];
        assert_eq!(input["expectedHeadOid"], "c1");
        assert_eq!(input["branch"]["repositoryNameWithOwner"], "acme/widget");
        assert_eq!(
            input["fileChanges"]["additions"][0]["contents"],
            STANDARD.encode("fn a() {}\n")
        );
        assert_eq!(input["fileChanges"]["deletions"][0]["path"], "old.txt");
    }

    #[tokio::test]
    async fn an_installation_token_is_limited_to_one_repo() {
        let (client, calls) = fake_client(|_| {
            json_response(
                201,
                &json!({ "token": "ghs_placeholder", "expires_at": "2026-12-14T01:00:00Z" }),
            )
        });
        let token = client
            .create_installation_token(7, "widget", InstallationAccess::ReadOnly)
            .await
            .unwrap();
        assert_eq!(token.token, "ghs_placeholder");
        let request = &calls.lock().unwrap()[0];
        assert_eq!(path_of(request), "/app/installations/7/access_tokens");
        let sent = body_json(request);
        assert_eq!(sent["repositories"], json!(["widget"]));
        assert_eq!(sent["permissions"]["contents"], "read");
    }

    #[tokio::test]
    async fn an_approval_names_the_commit_it_approves() {
        let (client, calls) =
            fake_client(|_| ok_json(&json!({ "id": 99, "commit_id": "abc", "state": "APPROVED" })));
        let review = client
            .approve_pull_request("acme", "widget", 5, "abc")
            .await
            .unwrap();
        assert_eq!(
            review,
            ApprovalReview {
                id: 99,
                commit_id: "abc".into()
            }
        );
        let sent = body_json(&calls.lock().unwrap()[0]);
        assert_eq!(sent["event"], "APPROVE");
        assert_eq!(sent["commit_id"], "abc");
    }
}
