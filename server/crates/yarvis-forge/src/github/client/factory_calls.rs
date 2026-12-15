//! The calls the factory makes as the yarvis GitHub App, and the approval it
//! submits as the user. Kept apart from the dashboard's calls so the app's
//! write surface is in one place.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::super::app::{InstallationAccess, InstallationToken};
use super::super::errors::ClientError;
use super::super::json::{arr, opt_str, str_or};
use super::{GithubClient, repo_path};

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

    /// The open pull request a bot opened from `head` into `base`, if any.
    /// One a person opened from the same branch is left out.
    pub async fn bot_pull_request_for_head(
        &self,
        owner: &str,
        repo: &str,
        head: &str,
        base: &str,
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
                pr["user"]["type"].as_str() == Some("Bot")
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

    /// The commit object `sha`: its tree and parents.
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
        Ok(GitCommit { tree, parents })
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
