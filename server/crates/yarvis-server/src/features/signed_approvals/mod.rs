//! `/api/sidecar/api/signed-approvals`: approving a pull request with a
//! hardware security key.
//!
//! The key signs a [`Statement`] naming the repo, the PR, its head commit and
//! its base branch. The signed statement is posted on the PR as a comment, so
//! that something other than this server can check it. The yarvis repo's
//! `Signed approval` workflow does, against public keys committed there.
//!
//! There are two ways to use one:
//!
//! - for any PR on a repo the yarvis GitHub App is installed on, `POST /`
//!   has the bot approve it and turns on squash auto-merge;
//! - for a PR the factory opened, which the bot can't approve because it is
//!   its author, the signature goes with the answer to the run's approval
//!   request instead (`factory/app_identity/approve.rs`).
//!
//! Both start at `POST /challenge`.

pub mod statement;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Extension, Json, Router};
use chrono::{TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use yarvis_forge::github::{ApprovalTarget, ClientError, GithubClient};
use yarvis_forge::types::pr::MergeMethod;

use self::statement::Statement;
use crate::AppState;
use crate::auth::DeviceContext;
use crate::error::{ApiError, ApiResult};
use crate::features::factory::app_identity::{app_bot_login, engine_client};
use crate::features::factory::ship::factory_merge;
use crate::features::json_body;
use crate::security_keys::{
    AssertionBody, CEREMONY_TIMEOUT_MS, Ceremony, Page, begin_signing, finish_signing,
};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", post(approve))
        .route("/challenge", post(start))
}

fn github_failed(what: &str, e: impl std::fmt::Display) -> ApiError {
    ApiError::new(StatusCode::BAD_GATEWAY, format!("{what}: {e}"))
}

#[derive(Deserialize)]
struct StartBody {
    owner: String,
    repo: String,
    number: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Started {
    #[serde(flatten)]
    ceremony: Ceremony,
    /// The exact text being signed, sent back with the signature.
    statement: String,
    pull_request: PullRequest,
}

/// What the page shows beside the statement. GitHub's words, so untrusted.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PullRequest {
    title: String,
    author: String,
    url: String,
    draft: bool,
}

/// Why the factory holds back a merge of the PR at `head`, if it does. The
/// routes here already need the approve scope, the rest of what a factory
/// PR's merge asks for.
async fn factory_refusal(
    state: &AppState,
    owner: &str,
    repo: &str,
    number: i64,
    head: &str,
) -> ApiResult<Option<&'static str>> {
    let check = factory_merge(state.db.pool()?, owner, repo, number, head).await?;
    Ok(check.refusal)
}

async fn bot_login(state: &AppState, owner: &str, repo: &str) -> ApiResult<String> {
    app_bot_login(state, owner, repo)
        .await
        .map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, e))
}

/// Starts an approval of the PR's current head. Refuses a PR the factory opened
/// as the user and still holds back, before the user touches their key.
async fn start(
    State(state): State<AppState>,
    Extension(device): Extension<DeviceContext>,
    page: Page,
    body: Bytes,
) -> ApiResult<Json<Started>> {
    let StartBody {
        owner,
        repo,
        number,
    } = json_body(&body)?;
    let engine = bot_client(&state, &owner, &repo).await?;
    let target = read_open_pr(&engine, &owner, &repo, number).await?;
    // The app's own PRs are signed here too, for their factory request, which
    // has its own checks.
    if let Some(why) = factory_refusal(&state, &owner, &repo, number, &target.head_sha).await?
        && target.author_login != bot_login(&state, &owner, &repo).await?
    {
        return Err(ApiError::conflict(why));
    }
    let expires = Utc::now() + TimeDelta::milliseconds(CEREMONY_TIMEOUT_MS);
    let statement = Statement::new(&target, number, expires).to_text();
    let ceremony = begin_signing(
        &state,
        &device.device_id,
        &page,
        statement::challenge(&statement),
    )
    .await?;
    Ok(Json(Started {
        ceremony,
        statement,
        pull_request: PullRequest {
            title: target.title,
            author: target.author_login,
            url: target.url,
            draft: target.is_draft,
        },
    }))
}

/// The browser's answer to [`start`].
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignatureBody {
    challenge_id: String,
    statement: String,
    assertion: AssertionBody,
}

/// A signature together with the device and page it came from, not yet
/// checked.
pub struct UncheckedApproval {
    pub device_id: String,
    pub page: Page,
    pub body: SignatureBody,
}

/// An approval a registered key signed.
pub struct SignedApproval {
    pub statement: Statement,
    device_id: String,
    key_id: String,
    comment: String,
}

impl UncheckedApproval {
    /// Checks the signature and that it covers the statement sent with it.
    /// Uses up the challenge either way, so call it after any check that can
    /// refuse without it. [`finish_signing`] refuses an expired challenge,
    /// which is what holds the statement to its own expiry here.
    pub async fn check(self, state: &AppState) -> ApiResult<SignedApproval> {
        let body = self.body;
        let signed = finish_signing(
            state,
            &self.device_id,
            &self.page,
            &body.challenge_id,
            &body.assertion,
        )
        .await?;
        if signed.challenge != statement::challenge(&body.statement) {
            return Err(ApiError::bad_request(
                "the signature is for a different approval than the one sent",
            ));
        }
        let statement = Statement::parse(&body.statement)
            .ok_or_else(|| ApiError::bad_request("that isn't an approval of a pull request"))?;
        Ok(SignedApproval {
            comment: statement::comment(&statement, &body.statement, &body.assertion),
            statement,
            device_id: self.device_id,
            key_id: signed.key_id,
        })
    }
}

impl SignedApproval {
    /// Whether it approves exactly this commit of this PR into this branch.
    pub fn covers(&self, owner: &str, repo: &str, number: i64, head: &str, base: &str) -> bool {
        let s = &self.statement;
        s.repo.eq_ignore_ascii_case(&format!("{owner}/{repo}"))
            && s.pr == number
            && s.head == head
            && s.base == base
    }

    /// Posts it on the PR it approves, as the bot.
    pub async fn post(&self, state: &AppState, engine: &GithubClient) -> ApiResult<()> {
        let (owner, repo) = self.repo()?;
        engine
            .add_issue_comment(owner, repo, self.statement.pr, &self.comment)
            .await
            .map_err(|e| github_failed("couldn't post the signed approval", e))?;
        // Only logged: the comment is already public, and a retry would post
        // another.
        let recorded = state
            .events
            .append(
                Some(&self.device_id),
                "pull_request.approval_signed",
                json!({
                    "repo": self.statement.repo,
                    "pr": self.statement.pr,
                    "head": self.statement.head,
                    "keyId": self.key_id,
                }),
            )
            .await;
        if let Err(e) = recorded {
            tracing::warn!("[signed-approvals] couldn't record the approval: {e}");
        }
        Ok(())
    }

    fn repo(&self) -> ApiResult<(&str, &str)> {
        self.statement
            .owner_and_name()
            .ok_or_else(|| ApiError::bad_request("the approval names no repo"))
    }
}

/// What became of the merge once the bot approved.
#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(tag = "state", content = "reason", rename_all = "camelCase")]
enum Merge {
    /// GitHub merges it once the repo's rules allow.
    Armed,
    /// Nothing was left to wait for.
    Merged,
    /// The approval stands, but the PR isn't set to merge.
    Refused(String),
}

#[derive(Serialize)]
struct Approved {
    head: String,
    merge: Merge,
}

/// Approves the commit the key signed, as the bot, and sets the PR to
/// squash-merge.
async fn approve(
    State(state): State<AppState>,
    Extension(device): Extension<DeviceContext>,
    page: Page,
    body: Bytes,
) -> ApiResult<Json<Approved>> {
    let approval = UncheckedApproval {
        device_id: device.device_id,
        page,
        body: json_body(&body)?,
    }
    .check(&state)
    .await?;
    let (owner, repo) = approval.repo()?;
    let Statement { pr, head, .. } = &approval.statement;
    let engine = bot_client(&state, owner, repo).await?;
    let target = read_open_pr(&engine, owner, repo, *pr).await?;
    if !approval.covers(owner, repo, *pr, &target.head_sha, &target.base_ref) {
        return Err(ApiError::conflict(
            "the PR has a new commit or base branch since you signed: review it and approve again",
        ));
    }
    if target.author_login == bot_login(&state, owner, repo).await? {
        return Err(ApiError::bad_request(
            "the factory opened this PR: approve it from its factory request",
        ));
    }
    if let Some(why) = factory_refusal(&state, owner, repo, *pr, head).await? {
        return Err(ApiError::conflict(why));
    }
    // Posted before the bot approves, so a failure here leaves nothing
    // approved without its signature on the PR.
    approval.post(&state, &engine).await?;
    // GitHub doesn't auto-merge a draft.
    if target.is_draft {
        engine
            .mark_ready(owner, repo, *pr)
            .await
            .map_err(|e| github_failed("couldn't take the PR out of draft", e))?;
    }
    let review = engine
        .approve_pull_request(owner, repo, *pr, head)
        .await
        .map_err(|e| github_failed("GitHub refused the approval", e))?;
    if review.commit_id != *head {
        return Err(ApiError::conflict(
            "the PR moved past the commit you signed, so it wasn't set to merge",
        ));
    }
    let merge = arm_merge(&state, &engine, &approval, owner, repo, target.is_draft)
        .await
        .unwrap_or_else(|e| Merge::Refused(e.to_string()));
    Ok(Json(Approved {
        head: head.clone(),
        merge,
    }))
}

/// Turns on squash auto-merge, or merges now when GitHub says nothing is left
/// to wait for ("clean status").
///
/// GitHub checks the head only when auto-merge is turned on, so a later push
/// would merge on this approval unless the base branch's rules ask for a new
/// one. Without such a rule it stays off.
///
/// The factory's run can move on while GitHub answers, so whether it holds the
/// PR back is read again right before each of the two.
async fn arm_merge(
    state: &AppState,
    engine: &GithubClient,
    approval: &SignedApproval,
    owner: &str,
    repo: &str,
    left_draft: bool,
) -> Result<Merge, ClientError> {
    let Statement { pr, head, base, .. } = &approval.statement;
    let refused = |why: String| Ok(Merge::Refused(why));
    if !engine
        .branch_requires_current_approval(owner, repo, base)
        .await?
    {
        return refused(format!(
            "no ruleset on {base} requires a review and dismisses it when new commits are pushed, \
             so a later push could merge without your signature"
        ));
    }
    if let Some(why) = held_back(state, owner, repo, *pr, head).await {
        return refused(why);
    }
    let armed = engine
        .enable_auto_merge(owner, repo, *pr, MergeMethod::Squash, head)
        .await;
    match armed {
        Ok(()) => return Ok(Merge::Armed),
        Err(e) if e.to_string().to_lowercase().contains("clean status") => {}
        Err(e) => return Err(e),
    }
    // CI that starts when a PR leaves draft hasn't shown up yet.
    if left_draft {
        return refused("the PR only just left draft: merge it once its checks have run".into());
    }
    if !engine
        .branch_requires_status_checks(owner, repo, base)
        .await?
    {
        return refused(format!("{base} has no required status checks"));
    }
    // The merge call pins the head but not the base.
    let now = engine.approval_target(owner, repo, *pr).await?;
    if !approval.covers(owner, repo, *pr, &now.head_sha, &now.base_ref) {
        return refused("the PR changed while it was being approved".into());
    }
    if let Some(why) = held_back(state, owner, repo, *pr, head).await {
        return refused(why);
    }
    engine
        .merge_pull_request(owner, repo, *pr, MergeMethod::Squash, head)
        .await?;
    Ok(Merge::Merged)
}

/// [`factory_refusal`], with a check that failed counting as a refusal.
async fn held_back(
    state: &AppState,
    owner: &str,
    repo: &str,
    number: i64,
    head: &str,
) -> Option<String> {
    match factory_refusal(state, owner, repo, number, head).await {
        Ok(why) => why.map(str::to_string),
        Err(e) => Some(format!(
            "couldn't check whether the factory is done with it: {}",
            e.error
        )),
    }
}

async fn bot_client(state: &AppState, owner: &str, repo: &str) -> ApiResult<GithubClient> {
    engine_client(state, owner, repo)
        .await
        .map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, e))
}

async fn read_open_pr(
    engine: &GithubClient,
    owner: &str,
    repo: &str,
    number: i64,
) -> ApiResult<ApprovalTarget> {
    let target = engine
        .approval_target(owner, repo, number)
        .await
        .map_err(|e| github_failed(&format!("couldn't read PR #{number}"), e))?;
    if !target.is_open {
        return Err(ApiError::conflict("the PR is no longer open"));
    }
    Ok(target)
}
