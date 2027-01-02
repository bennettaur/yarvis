//! GitHub PR dashboard routes, at `/api/github`.

use std::sync::LazyLock;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Extension, Json, Router};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use yarvis_forge::github::{ClientError, GithubClient, ReviewEvent, review_external_id};
use yarvis_forge::types::pr::{DiffSide, MergeMethod, NewComment, PrRef};

use super::config::{GithubPrConfig, get_github_pr_config, save_github_pr_config};
use super::merge_bypass::{BypassOffer, ConfirmedBypass, ordinary_merge_refusal};
use super::merge_queue::QueueEntry;
use super::reviewing::{ReviewingError, get_reviewing_list};
use super::service::{self, StarInput};
use crate::AppState;
use crate::auth::{DeviceContext, Scope};
use crate::error::{ApiError, ApiResult};
use crate::features::events::{EventType, NewEvent, emit_event};
use crate::features::factory::ship::{check_failed, factory_merge};
use crate::features::pr::guides::retire_guide;
use crate::features::pr::review_marks::{ReviewMarkSource, SeenCommits, seen_mark_input};
use crate::features::review_workspaces::review_marks::mark_reviewed;
use crate::features::{json_body, parse_uuid};

/// The most a review, comment or reply body may hold.
const MAX_BODY_CHARS: usize = 65_536;
const MAX_PATH_CHARS: usize = 1024;

/// GitHub allows letters, numbers, hyphens, underscores and dots in owner and
/// repo names, capped at 39 characters (owner) and 100 (repo). Checking them
/// before they go into `{owner}/{repo}/...` API paths blocks smuggling extra
/// path segments or a query in through a route param.
static OWNER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9-]{0,38}$").unwrap());
static REPO: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9._-]{1,100}$").unwrap());
/// A review thread's GraphQL node id. It only ever goes into a GraphQL
/// variable; the charset is what GitHub's ids use.
static THREAD_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_=-]{1,128}$").unwrap());
static FULL_SHA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9a-f]{40}$").unwrap());

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/viewer", get(viewer))
        .route("/search", get(search))
        .route("/reviewing", get(reviewing))
        .route("/merge-queue", get(merge_queue))
        .route("/merge-queue/merge", post(merge_queue_merge))
        .route("/pr/{owner}/{repo}/{number}", get(pr_status))
        .route("/pr/{owner}/{repo}/{number}/summary", get(pr_summary))
        .route("/pr/{owner}/{repo}/{number}/detail", get(pr_detail))
        .route("/pr/{owner}/{repo}/{number}/files", get(pr_files))
        .route("/pr/{owner}/{repo}/{number}/content", get(file_content))
        .route("/pr/{owner}/{repo}/{number}/ready", post(mark_ready))
        .route("/pr/{owner}/{repo}/{number}/reviews", post(submit_review))
        .route("/pr/{owner}/{repo}/{number}/merge", post(merge))
        .route(
            "/pr/{owner}/{repo}/{number}/merge-bypass",
            get(merge_bypass).post(merge_past_rules),
        )
        .route("/pr/{owner}/{repo}/{number}/close", post(close))
        .route(
            "/pr/{owner}/{repo}/{number}/auto-merge",
            post(enable_auto_merge).delete(disable_auto_merge),
        )
        .route(
            "/pr/{owner}/{repo}/{number}/viewed",
            get(list_viewed).post(set_viewed),
        )
        .route("/pr/{owner}/{repo}/{number}/comments", post(post_comment))
        .route(
            "/pr/{owner}/{repo}/{number}/threads/{thread_id}/replies",
            post(reply_to_thread),
        )
        .route(
            "/pr/{owner}/{repo}/{number}/threads/{thread_id}/resolve",
            post(resolve_thread),
        )
        .route(
            "/pr/{owner}/{repo}/{number}/threads/{thread_id}/unresolve",
            post(unresolve_thread),
        )
        .route("/config", get(get_config).put(put_config))
        .route("/filters", get(list_filters).post(create_filter))
        .route("/filters/{id}", delete(delete_filter))
        .route("/stars", get(list_stars).post(add_star))
        .route("/stars/{owner}/{repo}/{number}", delete(remove_star))
}

/// Why a GitHub route answered without a result. Each variant has a fixed
/// response shape: `{ error, reason }` for GitHub's own refusals.
enum Failure {
    Api(ApiError),
    MissingToken,
    Github(ClientError),
}

impl From<ApiError> for Failure {
    fn from(e: ApiError) -> Self {
        Self::Api(e)
    }
}

impl From<sqlx::Error> for Failure {
    fn from(e: sqlx::Error) -> Self {
        Self::Api(e.into())
    }
}

impl From<ClientError> for Failure {
    fn from(e: ClientError) -> Self {
        Self::Github(e)
    }
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        match self {
            Self::Api(e) => e.into_response(),
            Self::MissingToken => (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "github token not configured", "reason": "missing_token" })),
            )
                .into_response(),
            Self::Github(e) => github_error_response(&e),
        }
    }
}

/// `{ error, reason }` with the status the reason maps to. Anything that isn't
/// GitHub refusing is a 502 `upstream_error`.
pub fn github_error_response(e: &ClientError) -> Response {
    let (status, error, reason) = match e {
        ClientError::Github(e) => (
            e.reason.http_status(),
            e.explanation.clone(),
            e.reason.as_str(),
        ),
        other => (502, other.to_string(), "upstream_error"),
    };
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
    (status, Json(json!({ "error": error, "reason": reason }))).into_response()
}

type RouteResult = Result<Response, Failure>;

/// Logs a failed GitHub call with the route it came from.
fn logged(method: &Method, uri: &Uri, result: RouteResult) -> Response {
    match result {
        Ok(response) => response,
        Err(Failure::Github(e)) => {
            tracing::error!("[github] {method} {} failed: {e}", uri.path());
            github_error_response(&e)
        }
        Err(other) => other.into_response(),
    }
}

async fn client(state: &AppState) -> Result<GithubClient, Failure> {
    super::github_client(state)
        .await
        .map_err(|e| Failure::Api(ApiError::internal(format!("reading the GitHub token: {e}"))))?
        .ok_or(Failure::MissingToken)
}

fn db(state: &AppState) -> Result<PgPool, Failure> {
    Ok(state.db.pool().map_err(ApiError::from)?.clone())
}

/// A validated `owner/repo/number`.
struct Pr {
    owner: String,
    repo: String,
    number: i64,
}

impl Pr {
    fn parse(owner: String, repo: String, raw_number: &str) -> Result<Self, ApiError> {
        if !OWNER.is_match(&owner) {
            return Err(ApiError::bad_request("invalid github owner"));
        }
        if !REPO.is_match(&repo) {
            return Err(ApiError::bad_request("invalid github repo"));
        }
        let number =
            parse_pr_number(raw_number).ok_or_else(|| ApiError::bad_request("bad number"))?;
        Ok(Self {
            owner,
            repo,
            number,
        })
    }

    fn pr_ref(&self) -> PrRef {
        PrRef::Github {
            owner: self.owner.clone(),
            repo: self.repo.clone(),
            number: self.number,
        }
    }
}

/// A positive whole number, as `Number(raw)` read it: `"1e3"` is 1000 and
/// `"1.0"` is 1, `"abc"` and `"1.5"` aren't numbers of a PR.
pub(crate) fn parse_pr_number(raw: &str) -> Option<i64> {
    let value: f64 = raw.trim().parse().ok()?;
    (value.fract() == 0.0 && value >= 1.0 && value <= i64::MAX as f64).then_some(value as i64)
}

type PrPath = Path<(String, String, String)>;

fn pr_from(Path((owner, repo, number)): PrPath) -> Result<Pr, ApiError> {
    Pr::parse(owner, repo, &number)
}

fn thread_from(
    Path((owner, repo, number, thread_id)): Path<(String, String, String, String)>,
) -> Result<(Pr, String), ApiError> {
    let pr = Pr::parse(owner, repo, &number)?;
    if !THREAD_ID.is_match(&thread_id) {
        return Err(ApiError::bad_request("invalid thread id"));
    }
    Ok((pr, thread_id))
}

async fn emit(db: &PgPool, kind: EventType, payload: Value, external_id: Option<&str>) {
    emit_event(
        db,
        NewEvent {
            source: Some("github"),
            payload: Some(payload),
            external_id,
            ..NewEvent::new(kind)
        },
    )
    .await;
}

fn ok() -> Response {
    Json(json!({ "ok": true })).into_response()
}

fn created(body: Value) -> Response {
    (StatusCode::CREATED, Json(body)).into_response()
}

pub(crate) fn char_len_within(s: &str, min: usize, max: usize) -> bool {
    let n = s.chars().count();
    n >= min && n <= max
}

// --- Live GitHub queries (need a token) ---

async fn viewer(State(state): State<AppState>, method: Method, uri: Uri) -> Response {
    let result = async {
        let gh = client(&state).await?;
        Ok(Json(gh.viewer().await?).into_response())
    }
    .await;
    logged(&method, &uri, result)
}

#[derive(Deserialize)]
struct SearchQuery {
    q: Option<String>,
}

async fn search(
    State(state): State<AppState>,
    Query(query): Query<SearchQuery>,
    method: Method,
    uri: Uri,
) -> Response {
    let result = async {
        let gh = client(&state).await?;
        let q = query
            .q
            .filter(|q| !q.is_empty())
            .ok_or_else(|| ApiError::bad_request("missing q"))?;
        let found = gh.search(&q).await?;
        Ok(Json(gh.lookup_branches(found).await).into_response())
    }
    .await;
    logged(&method, &uri, result)
}

/// PRs the user is part-way through reviewing, split into outstanding and done.
async fn reviewing(State(state): State<AppState>, method: Method, uri: Uri) -> Response {
    let result = async {
        let gh = client(&state).await?;
        let db = db(&state)?;
        let (viewer, config) = tokio::join!(gh.viewer(), get_github_pr_config(&state.settings));
        let (viewer, config) = (viewer?, config.map_err(ApiError::from)?);
        let list = get_reviewing_list(
            &db,
            &gh,
            &viewer.login,
            config.reviewing_lookback_days,
            chrono::Utc::now(),
        )
        .await
        .map_err(|e| match e {
            ReviewingError::Github(e) => Failure::Github(e),
            ReviewingError::Db(e) => e.into(),
        })?;
        Ok(Json(list).into_response())
    }
    .await;
    logged(&method, &uri, result)
}

async fn pr_status(
    State(state): State<AppState>,
    path: PrPath,
    method: Method,
    uri: Uri,
) -> Response {
    let result = async {
        let gh = client(&state).await?;
        let pr = pr_from(path)?;
        Ok(Json(gh.pr_status(&pr.owner, &pr.repo, pr.number).await?).into_response())
    }
    .await;
    logged(&method, &uri, result)
}

/// List-row summary for one PR, so a PR named by link or by repo and number
/// can be opened without first appearing in a search result.
async fn pr_summary(
    State(state): State<AppState>,
    path: PrPath,
    method: Method,
    uri: Uri,
) -> Response {
    let result = async {
        let gh = client(&state).await?;
        let pr = pr_from(path)?;
        Ok(Json(gh.pr_summary(&pr.owner, &pr.repo, pr.number).await?).into_response())
    }
    .await;
    logged(&method, &uri, result)
}

/// Rich detail for the in-app review view: description, checks, review threads.
async fn pr_detail(
    State(state): State<AppState>,
    path: PrPath,
    method: Method,
    uri: Uri,
) -> Response {
    let result = async {
        let gh = client(&state).await?;
        let pr = pr_from(path)?;
        let detail = gh.pr_detail(&pr.owner, &pr.repo, pr.number).await?;
        // A PR closed or merged on github.com is the one ending the app never
        // sees directly. Catching it on a load the review view makes anyway
        // retires the guide without a poller watching for it.
        if !detail.state.eq_ignore_ascii_case("OPEN") {
            retire_guide(&db(&state)?, &pr.pr_ref()).await;
        }
        Ok(Json(detail).into_response())
    }
    .await;
    logged(&method, &uri, result)
}

/// Changed files with their patches, and the commit they were read at, which
/// a merge from the review view is pinned to.
async fn pr_files(
    State(state): State<AppState>,
    path: PrPath,
    method: Method,
    uri: Uri,
) -> Response {
    let result = async {
        let gh = client(&state).await?;
        let pr = pr_from(path)?;
        Ok(Json(gh.pr_files_at_head(&pr.owner, &pr.repo, pr.number).await?).into_response())
    }
    .await;
    logged(&method, &uri, result)
}

#[derive(Deserialize)]
struct ContentQuery {
    path: Option<String>,
    #[serde(rename = "ref")]
    git_ref: Option<String>,
}

impl ContentQuery {
    /// The path refuses `.` and `..` segments: percent-encoding leaves dots
    /// alone, so a traversal would survive into the upstream URL. The commit
    /// is a full sha rather than any ref, so a branch name can't carry extra
    /// path segments either.
    fn validate(self) -> Option<(String, String)> {
        let path = self.path?;
        let git_ref = self.git_ref?;
        let path_ok = char_len_within(&path, 1, MAX_PATH_CHARS)
            && !path.split('/').any(|part| part == "." || part == "..");
        (path_ok && FULL_SHA.is_match(&git_ref)).then_some((path, git_ref))
    }
}

/// A changed file's full text at a commit, so the review view can reveal the
/// unchanged code a patch leaves out. Mounted under the PR to keep one path
/// shape across both providers.
async fn file_content(
    State(state): State<AppState>,
    path: PrPath,
    Query(query): Query<ContentQuery>,
    method: Method,
    uri: Uri,
) -> Response {
    let result = async {
        let gh = client(&state).await?;
        let pr = pr_from(path)?;
        let (file, git_ref) = query
            .validate()
            .ok_or_else(|| ApiError::bad_request("invalid path or ref"))?;
        let content = gh
            .file_content(&pr.owner, &pr.repo, &file, &git_ref)
            .await?;
        Ok(Json(json!({ "content": content })).into_response())
    }
    .await;
    logged(&method, &uri, result)
}

/// Marks a draft PR as ready for review.
async fn mark_ready(
    State(state): State<AppState>,
    path: PrPath,
    method: Method,
    uri: Uri,
) -> Response {
    let result = async {
        let gh = client(&state).await?;
        let pr = pr_from(path)?;
        let db = db(&state)?;
        gh.mark_ready(&pr.owner, &pr.repo, pr.number).await?;
        let payload = json!({ "ref": pr.pr_ref().key() });
        emit(&db, EventType::PrMarkedReady, payload, None).await;
        Ok(ok())
    }
    .await;
    logged(&method, &uri, result)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReviewBody {
    event: ReviewEvent,
    body: Option<String>,
    #[serde(flatten)]
    seen: SeenCommits,
}

/// Approving and requesting changes are the outcomes the weekly review-cadence
/// read counts, so each is its own event type rather than one type carrying
/// the verdict in its payload.
fn review_event_type(event: ReviewEvent) -> EventType {
    match event {
        ReviewEvent::Approve => EventType::PrApproved,
        ReviewEvent::RequestChanges => EventType::PrChangesRequested,
        ReviewEvent::Comment => EventType::PrReviewCommented,
    }
}

/// Submits a review: approve, request changes or comment.
async fn submit_review(
    State(state): State<AppState>,
    path: PrPath,
    method: Method,
    uri: Uri,
    body: Bytes,
) -> Response {
    let result = async {
        let gh = client(&state).await?;
        let pr = pr_from(path)?;
        let review: ReviewBody = json_body(&body)?;
        review.seen.validate()?;
        let text = review.body.as_deref().unwrap_or_default();
        if text.chars().count() > MAX_BODY_CHARS {
            return Err(ApiError::bad_request("body is too long").into());
        }
        let has_body = !text.trim().is_empty();
        if review.event == ReviewEvent::RequestChanges && !has_body {
            return Err(ApiError::bad_request("request changes requires a body").into());
        }
        // With no commit named, GitHub approves the newest one, read or not.
        if review.event == ReviewEvent::Approve && review.seen.head_sha.is_none() {
            return Err(ApiError::bad_request(
                "an approval needs headSha, the commit you reviewed",
            )
            .into());
        }
        let db = db(&state)?;
        let submitted = gh
            .submit_review(
                &pr.owner,
                &pr.repo,
                pr.number,
                review.event,
                review.body.as_deref(),
                review.seen.head_sha.as_deref(),
            )
            .await?;
        let pr_ref = pr.pr_ref();
        if let Some(mark) = seen_mark_input(
            &pr_ref,
            &review.seen,
            submitted.commit_id.as_deref(),
            ReviewMarkSource::Review,
        ) {
            mark_reviewed(&state, mark).await;
        }
        // Approving or requesting changes ends the reviewer's pass over this
        // PR, so its guide has done its job. A plain comment does not.
        if review.event != ReviewEvent::Comment {
            retire_guide(&db, &pr_ref).await;
        }
        // The id the GitHub review sync matches on, so it doesn't log this
        // review a second time.
        let external_id = submitted.node_id.as_deref().map(review_external_id);
        emit(
            &db,
            review_event_type(review.event),
            json!({ "ref": pr_ref.key(), "hasBody": has_body }),
            external_id.as_deref(),
        )
        .await;
        Ok(created(json!({ "ok": true })))
    }
    .await;
    logged(&method, &uri, result)
}

/// The merge and auto-merge body. `head_sha` is the commit the user reviewed,
/// and is required: GitHub refuses the merge if the branch has moved since, and
/// a merge nobody pinned is one nobody reviewed.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MergeBody {
    method: Option<MergeMethod>,
    head_sha: String,
}

fn merge_body(body: &Bytes) -> Result<MergeBody, ApiError> {
    // An empty or `null` body is read as `{}`, which then lacks the head.
    let value: Value = if body.is_empty() {
        Value::Null
    } else {
        json_body(body)?
    };
    let value = if value.is_null() { json!({}) } else { value };
    let merge: MergeBody =
        serde_json::from_value(value).map_err(|e| ApiError::bad_request(e.to_string()))?;
    if !FULL_SHA.is_match(&merge.head_sha) {
        return Err(ApiError::bad_request("expected a commit sha"));
    }
    Ok(merge)
}

fn method_name(method: MergeMethod) -> &'static str {
    match method {
        MergeMethod::Merge => "MERGE",
        MergeMethod::Squash => "SQUASH",
        MergeMethod::Rebase => "REBASE",
    }
}

/// Refuses a merge or auto-merge of a factory PR Yarvis shouldn't merge
/// ([`factory_merge`]), and of any factory PR from a device without the
/// approve scope: merging one is the user's sign-off, as answering its
/// requests is.
async fn refuse_factory_merge(
    state: &AppState,
    device: Option<&DeviceContext>,
    pr: &Pr,
    head_sha: &str,
) -> Result<(), ApiError> {
    let db = state.db.pool()?;
    let check = factory_merge(db, &pr.owner, &pr.repo, pr.number, head_sha).await?;
    if check.belongs && !device.is_some_and(|d| d.has(Scope::Approve)) {
        return Err(ApiError::forbidden(
            "merging a factory PR needs a device with the approve scope",
        ));
    }
    if let Some(why) = check.refusal {
        return Err(ApiError::conflict(why));
    }
    Ok(())
}

/// Merges the PR now with the given strategy, a merge commit by default.
/// GitHub merges past branch rules without saying so when the viewer may, so
/// a PR they block is refused here: only [`merge_past_rules`] skips them.
async fn merge(
    State(state): State<AppState>,
    path: PrPath,
    method: Method,
    uri: Uri,
    device: Option<Extension<DeviceContext>>,
    body: Bytes,
) -> Response {
    let result = async {
        let gh = client(&state).await?;
        let pr = pr_from(path)?;
        let merge = merge_body(&body)?;
        refuse_factory_merge(&state, device.as_ref().map(|d| &d.0), &pr, &merge.head_sha).await?;
        let db = db(&state)?;
        let standing = gh.merge_bypass(&pr.owner, &pr.repo, pr.number).await?;
        if let Some(why) = ordinary_merge_refusal(&standing) {
            return Err(ApiError::conflict(why).into());
        }
        let strategy = merge.method.unwrap_or(MergeMethod::Merge);
        merge_and_record(&gh, &db, &pr, strategy, &merge.head_sha, false).await?;
        Ok(ok())
    }
    .await;
    logged(&method, &uri, result)
}

const NO_BYPASS: &str = "GitHub isn't offering to merge this pull request past its branch rules. \
                         Reload it to see where it stands.";

/// What merging the PR past its branch rules would skip, for the confirmation.
async fn merge_bypass(
    State(state): State<AppState>,
    path: PrPath,
    method: Method,
    uri: Uri,
) -> Response {
    let result = async {
        let gh = client(&state).await?;
        let pr = pr_from(path)?;
        let offer = BypassOffer::read(&gh, &pr.owner, &pr.repo, pr.number)
            .await?
            .ok_or_else(|| ApiError::conflict(NO_BYPASS))?;
        Ok(Json(offer).into_response())
    }
    .await;
    logged(&method, &uri, result)
}

/// Merges the PR past its branch rules. Only the user's own click may do
/// this, so it has no agent tool and nothing else in the server calls it.
/// GitHub is read again first: the merge goes ahead only at the commit the
/// user saw, and only if it skips nothing the confirmation didn't name.
async fn merge_past_rules(
    State(state): State<AppState>,
    path: PrPath,
    method: Method,
    uri: Uri,
    device: Option<Extension<DeviceContext>>,
    body: Bytes,
) -> Response {
    let result = async {
        let gh = client(&state).await?;
        let pr = pr_from(path)?;
        let merge: ConfirmedBypass = json_body(&body)?;
        if !FULL_SHA.is_match(&merge.head_sha) {
            return Err(ApiError::bad_request("expected a commit sha").into());
        }
        refuse_factory_merge(&state, device.as_ref().map(|d| &d.0), &pr, &merge.head_sha).await?;
        let db = db(&state)?;
        let offer = BypassOffer::read(&gh, &pr.owner, &pr.repo, pr.number)
            .await?
            .ok_or_else(|| ApiError::conflict(NO_BYPASS))?;
        offer.check_confirmed(&merge).map_err(ApiError::conflict)?;
        merge_and_record(&gh, &db, &pr, merge.method, &merge.head_sha, true).await?;
        Ok(ok())
    }
    .await;
    logged(&method, &uri, result)
}

#[derive(Deserialize, Default)]
struct CloseBody {
    comment: Option<String>,
}

/// Closes the PR without merging, posting the optional comment first.
async fn close(
    State(state): State<AppState>,
    path: PrPath,
    method: Method,
    uri: Uri,
    body: Bytes,
) -> Response {
    let result = async {
        let gh = client(&state).await?;
        let pr = pr_from(path)?;
        // An empty or `null` body is a close with no comment, as for merge.
        let value: Value = if body.is_empty() {
            Value::Null
        } else {
            json_body(&body)?
        };
        let close_body: CloseBody = if value.is_null() {
            CloseBody::default()
        } else {
            serde_json::from_value(value).map_err(|e| ApiError::bad_request(e.to_string()))?
        };
        let comment = close_body.comment.as_deref();
        if comment.is_some_and(|c| c.chars().count() > MAX_BODY_CHARS) {
            return Err(ApiError::bad_request("comment is too long").into());
        }
        let db = db(&state)?;
        gh.close_pull_request_with_optional_comment(&pr.owner, &pr.repo, pr.number, comment)
            .await?;
        retire_guide(&db, &pr.pr_ref()).await;
        Ok(ok())
    }
    .await;
    logged(&method, &uri, result)
}

/// Merges a PR pinned to `head_sha` and records it, as every merge from the
/// PRs page does. `past_rules` marks in the event that branch rules were skipped.
async fn merge_and_record(
    gh: &GithubClient,
    db: &PgPool,
    pr: &Pr,
    strategy: MergeMethod,
    head_sha: &str,
    past_rules: bool,
) -> Result<(), ClientError> {
    gh.merge_pull_request(&pr.owner, &pr.repo, pr.number, strategy, head_sha)
        .await?;
    let pr_ref = pr.pr_ref();
    retire_guide(db, &pr_ref).await;
    let mut payload = json!({ "ref": pr_ref.key(), "method": method_name(strategy) });
    if past_rules {
        payload["pastBranchRules"] = json!(true);
    }
    emit(db, EventType::PrMerged, payload, None).await;
    Ok(())
}

/// The user's open PRs, which could merge now and what holds up the rest.
async fn merge_queue(State(state): State<AppState>, method: Method, uri: Uri) -> Response {
    let result = async {
        let gh = client(&state).await?;
        Ok(Json(super::merge_queue::load(&gh).await?).into_response())
    }
    .await;
    logged(&method, &uri, result)
}

/// The most PRs one "Merge all" may name.
const MAX_QUEUE_MERGES: usize = super::merge_queue::QUEUE_LIMIT as usize;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct QueuedMerge {
    owner: String,
    repo: String,
    number: i64,
    head_sha: String,
}

#[derive(Deserialize)]
struct QueueMergeBody {
    prs: Vec<QueuedMerge>,
}

fn queue_merge_body(body: &Bytes) -> Result<Vec<(Pr, String)>, ApiError> {
    let parsed: QueueMergeBody = serde_json::from_value(json_body(body)?)
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    if parsed.prs.is_empty() || parsed.prs.len() > MAX_QUEUE_MERGES {
        return Err(ApiError::bad_request(format!(
            "expected 1 to {MAX_QUEUE_MERGES} pull requests"
        )));
    }
    let mut prs: Vec<(Pr, String)> = Vec::with_capacity(parsed.prs.len());
    for p in parsed.prs {
        if !FULL_SHA.is_match(&p.head_sha) {
            return Err(ApiError::bad_request("expected a commit sha"));
        }
        // Through `Pr::parse` for its owner and repo checks.
        let pr = Pr::parse(p.owner, p.repo, &p.number.to_string())?;
        if prs
            .iter()
            .any(|(q, _)| q.owner == pr.owner && q.repo == pr.repo && q.number == pr.number)
        {
            return Err(ApiError::bad_request("a pull request is named twice"));
        }
        prs.push((pr, p.head_sha));
    }
    Ok(prs)
}

#[derive(Serialize)]
struct QueuedRef {
    owner: String,
    repo: String,
    number: i64,
}

#[derive(Serialize)]
struct StoppedMerge {
    #[serde(flatten)]
    pr: QueuedRef,
    reason: String,
}

#[derive(Serialize)]
struct QueueMergeResult {
    merged: Vec<QueuedRef>,
    stopped: Option<StoppedMerge>,
}

/// Why `entry` may not merge at `head_sha` as the queue judged it, else the
/// method to merge it with.
fn queued_merge_method(entry: Option<&QueueEntry>, head_sha: &str) -> Result<MergeMethod, String> {
    let Some(entry) = entry else {
        return Err("It's no longer one of your open pull requests".into());
    };
    if entry.head_sha != head_sha {
        return Err("It was pushed to since the queue loaded".into());
    }
    match entry.merge_method {
        Some(method) if entry.ready => Ok(method),
        // Not ready, which a missing merge method also makes it.
        _ => Err(entry
            .blockers
            .iter()
            .map(|b| b.label.as_str())
            .collect::<Vec<_>>()
            .join("; ")),
    }
}

/// Merges the named PRs one at a time, in the order given, and stops at the
/// first that can't merge. Each is judged afresh first, so a PR that stopped
/// being ready since the page loaded — or was pushed to — isn't merged on the
/// strength of what the page showed: GitHub lets an admin merge past its rules,
/// so its refusal alone isn't enough. After the first merge, GitHub is asked
/// again about each next PR, since landing one can leave the next behind its
/// base. A factory PR is held to the same rules as in [`merge`]. Answers what
/// merged and where it stopped.
async fn merge_queue_merge(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    device: Option<Extension<DeviceContext>>,
    body: Bytes,
) -> Response {
    let result = async {
        let requested = queue_merge_body(&body)?;
        let gh = client(&state).await?;
        let db = db(&state)?;
        let queue = super::merge_queue::load(&gh).await?;
        let mut result = QueueMergeResult {
            merged: Vec::new(),
            stopped: None,
        };
        for (pr, head_sha) in requested {
            let entry = queue.entries.iter().find(|e| {
                e.summary.owner == pr.owner
                    && e.summary.repo == pr.repo
                    && e.summary.number == pr.number
            });
            let mut outcome = queued_merge_method(entry, &head_sha);
            if let (Ok(_), Some(entry), false) = (&outcome, entry, result.merged.is_empty())
                && let Some(blocker) = super::merge_queue::recheck(&gh, entry).await
            {
                outcome = Err(blocker.label);
            }
            // A failed check stops the run like a refusal, so the answer still
            // says what merged before it.
            if outcome.is_ok()
                && let Err(e) =
                    refuse_factory_merge(&state, device.as_ref().map(|d| &d.0), &pr, &head_sha)
                        .await
            {
                outcome = Err(if e.status.is_server_error() {
                    check_failed(&e)
                } else {
                    e.error
                });
            }
            let outcome = match outcome {
                Ok(strategy) => merge_and_record(&gh, &db, &pr, strategy, &head_sha, false)
                    .await
                    .map_err(|e| match e {
                        ClientError::Github(e) => e.explanation,
                        other => other.to_string(),
                    }),
                Err(reason) => Err(reason),
            };
            let key = QueuedRef {
                owner: pr.owner,
                repo: pr.repo,
                number: pr.number,
            };
            match outcome {
                Ok(()) => result.merged.push(key),
                Err(reason) => {
                    result.stopped = Some(StoppedMerge { pr: key, reason });
                    break;
                }
            }
        }
        Ok(Json(result).into_response())
    }
    .await;
    logged(&method, &uri, result)
}

/// Arms auto-merge, so GitHub merges once branch protections pass.
async fn enable_auto_merge(
    State(state): State<AppState>,
    path: PrPath,
    method: Method,
    uri: Uri,
    device: Option<Extension<DeviceContext>>,
    body: Bytes,
) -> Response {
    let result = async {
        let gh = client(&state).await?;
        let pr = pr_from(path)?;
        let merge = merge_body(&body)?;
        refuse_factory_merge(&state, device.as_ref().map(|d| &d.0), &pr, &merge.head_sha).await?;
        let strategy = merge.method.unwrap_or(MergeMethod::Merge);
        gh.enable_auto_merge(&pr.owner, &pr.repo, pr.number, strategy, &merge.head_sha)
            .await?;
        Ok(ok())
    }
    .await;
    logged(&method, &uri, result)
}

async fn disable_auto_merge(
    State(state): State<AppState>,
    path: PrPath,
    method: Method,
    uri: Uri,
) -> Response {
    let result = async {
        let gh = client(&state).await?;
        let pr = pr_from(path)?;
        gh.disable_auto_merge(&pr.owner, &pr.repo, pr.number)
            .await?;
        Ok(ok())
    }
    .await;
    logged(&method, &uri, result)
}

/// The paths the viewer has marked "viewed" on this PR.
async fn list_viewed(
    State(state): State<AppState>,
    path: PrPath,
    method: Method,
    uri: Uri,
) -> Response {
    let result = async {
        let gh = client(&state).await?;
        let pr = pr_from(path)?;
        Ok(Json(gh.list_viewed_files(&pr.owner, &pr.repo, pr.number).await?).into_response())
    }
    .await;
    logged(&method, &uri, result)
}

#[derive(Deserialize)]
struct ViewedBody {
    path: String,
    viewed: bool,
}

async fn set_viewed(
    State(state): State<AppState>,
    path: PrPath,
    method: Method,
    uri: Uri,
    body: Bytes,
) -> Response {
    let result = async {
        let gh = client(&state).await?;
        let pr = pr_from(path)?;
        let viewed: ViewedBody = json_body(&body)?;
        if !char_len_within(&viewed.path, 1, MAX_PATH_CHARS) {
            return Err(ApiError::bad_request("invalid path").into());
        }
        gh.set_file_viewed(&pr.owner, &pr.repo, pr.number, &viewed.path, viewed.viewed)
            .await?;
        Ok(ok())
    }
    .await;
    logged(&method, &uri, result)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CommentBody {
    path: String,
    line: i64,
    body: String,
    side: Option<DiffSide>,
    start_line: Option<i64>,
    start_side: Option<DiffSide>,
    #[serde(flatten)]
    seen: SeenCommits,
}

impl CommentBody {
    fn validate(&self) -> Result<(), ApiError> {
        self.seen.validate()?;
        if !char_len_within(&self.path, 1, MAX_PATH_CHARS)
            || !char_len_within(&self.body, 1, MAX_BODY_CHARS)
            || self.line < 1
            || self.start_line.is_some_and(|l| l < 1)
        {
            return Err(ApiError::bad_request("invalid comment"));
        }
        // Within one file a range runs downwards. Across the two (a range
        // starting in the old file and ending in the new) the numbers aren't
        // comparable, so only GitHub can judge it.
        if let Some(start_line) = self.start_line {
            let end_side = self.side.unwrap_or(DiffSide::Right);
            let crosses_sides = self.start_side.unwrap_or(end_side) != end_side;
            if !crosses_sides && start_line >= self.line {
                return Err(ApiError::bad_request("startLine must come before line"));
            }
        } else if self.start_side.is_some() {
            return Err(ApiError::bad_request("startSide needs a startLine"));
        }
        Ok(())
    }
}

/// Posts a review comment on one line or a range of lines, on either side.
async fn post_comment(
    State(state): State<AppState>,
    path: PrPath,
    method: Method,
    uri: Uri,
    body: Bytes,
) -> Response {
    let result = async {
        let gh = client(&state).await?;
        let pr = pr_from(path)?;
        let comment: CommentBody = json_body(&body)?;
        comment.validate()?;
        let db = db(&state)?;
        let input = NewComment {
            path: comment.path.clone(),
            line: comment.line,
            body: comment.body,
            side: comment.side,
            start_line: comment.start_line,
            start_side: comment.start_side,
        };
        let posted = gh
            .post_comment(
                &pr.owner,
                &pr.repo,
                pr.number,
                &input,
                comment.seen.head_sha.as_deref(),
            )
            .await?;
        let pr_ref = pr.pr_ref();
        if let Some(mark) = seen_mark_input(
            &pr_ref,
            &comment.seen,
            Some(&posted.commit_id),
            ReviewMarkSource::Comment,
        ) {
            mark_reviewed(&state, mark).await;
        }
        let payload = json!({ "ref": pr_ref.key(), "path": comment.path });
        emit(&db, EventType::PrCommented, payload, None).await;
        Ok(created(
            json!({ "ok": true, "placement": posted.placement }),
        ))
    }
    .await;
    logged(&method, &uri, result)
}

#[derive(Deserialize)]
struct ReplyBody {
    body: String,
}

/// Replies to an existing review thread.
async fn reply_to_thread(
    State(state): State<AppState>,
    path: Path<(String, String, String, String)>,
    method: Method,
    uri: Uri,
    body: Bytes,
) -> Response {
    let result = async {
        let gh = client(&state).await?;
        let (pr, thread_id) = thread_from(path)?;
        let reply: ReplyBody = json_body(&body)?;
        let text = reply.body.trim();
        if !char_len_within(text, 1, MAX_BODY_CHARS) {
            return Err(ApiError::bad_request("a reply needs a body").into());
        }
        let db = db(&state)?;
        gh.reply_to_thread(&thread_id, text).await?;
        let payload = json!({ "ref": pr.pr_ref().key(), "reply": true });
        emit(&db, EventType::PrCommented, payload, None).await;
        Ok(created(json!({ "ok": true })))
    }
    .await;
    logged(&method, &uri, result)
}

async fn set_thread_resolved(
    state: AppState,
    path: Path<(String, String, String, String)>,
    resolved: bool,
) -> RouteResult {
    let gh = client(&state).await?;
    let (_, thread_id) = thread_from(path)?;
    gh.set_thread_resolved(&thread_id, resolved).await?;
    Ok(ok())
}

async fn resolve_thread(
    State(state): State<AppState>,
    path: Path<(String, String, String, String)>,
    method: Method,
    uri: Uri,
) -> Response {
    logged(&method, &uri, set_thread_resolved(state, path, true).await)
}

async fn unresolve_thread(
    State(state): State<AppState>,
    path: Path<(String, String, String, String)>,
    method: Method,
    uri: Uri,
) -> Response {
    logged(&method, &uri, set_thread_resolved(state, path, false).await)
}

// --- Dashboard config ---

async fn get_config(State(state): State<AppState>) -> ApiResult<Json<GithubPrConfig>> {
    Ok(Json(get_github_pr_config(&state.settings).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConfigBody {
    review_query: String,
    reviewing_lookback_days: i64,
}

/// `reviewQuery` goes to GitHub's search as typed, so it is only
/// length-capped: GitHub rejects malformed qualifiers itself. The lookback is
/// bounded because it widens both a search and a batched PR fetch.
async fn put_config(State(state): State<AppState>, body: Bytes) -> ApiResult<Json<GithubPrConfig>> {
    let input: ConfigBody = json_body(&body)?;
    let review_query = input.review_query.trim();
    if !char_len_within(review_query, 1, 512) {
        return Err(ApiError::bad_request(
            "reviewQuery must be 1 to 512 characters",
        ));
    }
    if !(1..=365).contains(&input.reviewing_lookback_days) {
        return Err(ApiError::bad_request(
            "reviewingLookbackDays must be from 1 to 365",
        ));
    }
    let saved = save_github_pr_config(
        &state.settings,
        GithubPrConfig {
            review_query: review_query.to_string(),
            reviewing_lookback_days: input.reviewing_lookback_days,
        },
    )
    .await?;
    Ok(Json(saved))
}

// --- Saved filters ---

async fn list_filters(State(state): State<AppState>) -> ApiResult<Response> {
    let db = state.db.pool()?;
    Ok(Json(service::list_filters(db).await?).into_response())
}

#[derive(Deserialize)]
struct FilterBody {
    name: String,
    query: String,
}

async fn create_filter(State(state): State<AppState>, body: Bytes) -> ApiResult<Response> {
    let db = state.db.pool()?;
    let filter: FilterBody = json_body(&body)?;
    if filter.name.is_empty() || filter.query.is_empty() {
        return Err(ApiError::bad_request("name and query are required"));
    }
    let row = service::create_filter(db, &filter.name, &filter.query).await?;
    Ok(created(
        serde_json::to_value(row).map_err(ApiError::internal)?,
    ))
}

/// An id that isn't a UUID matches no filter.
async fn delete_filter(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    let db = state.db.pool()?;
    let deleted = match parse_uuid(&id) {
        Some(id) => service::delete_filter(db, id).await?,
        None => false,
    };
    Ok(Json(json!({ "deleted": deleted })).into_response())
}

// --- Starred PRs ---

async fn list_stars(State(state): State<AppState>) -> ApiResult<Response> {
    let db = state.db.pool()?;
    Ok(Json(service::list_stars(db).await?).into_response())
}

#[derive(Deserialize)]
struct StarBody {
    owner: String,
    repo: String,
    number: i32,
    title: Option<String>,
    url: Option<String>,
}

async fn add_star(State(state): State<AppState>, body: Bytes) -> ApiResult<Response> {
    let db = state.db.pool()?;
    let star: StarBody = json_body(&body)?;
    if !OWNER.is_match(&star.owner) || !REPO.is_match(&star.repo) {
        return Err(ApiError::bad_request("invalid github owner or repo"));
    }
    service::add_star(
        db,
        StarInput {
            owner: &star.owner,
            repo: &star.repo,
            number: star.number,
            title: star.title.as_deref(),
            url: star.url.as_deref(),
        },
    )
    .await?;
    Ok(created(json!({ "ok": true })))
}

async fn remove_star(State(state): State<AppState>, path: PrPath) -> ApiResult<Response> {
    let db = state.db.pool()?;
    let pr = pr_from(path)?;
    let number = i32::try_from(pr.number).map_err(|_| ApiError::bad_request("bad number"))?;
    let deleted = service::remove_star(db, &pr.owner, &pr.repo, number).await?;
    Ok(Json(json!({ "deleted": deleted })).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_pr_number_the_way_the_sidecar_did() {
        assert_eq!(parse_pr_number("12"), Some(12));
        assert_eq!(parse_pr_number("abc"), None);
        assert_eq!(parse_pr_number("0"), None);
        assert_eq!(parse_pr_number("1.5"), None);
    }

    #[test]
    fn refuses_owner_and_repo_names_that_carry_path_characters() {
        assert!(OWNER.is_match("octo-org"));
        assert!(!OWNER.is_match("-octo"));
        assert!(!OWNER.is_match("a/b"));
        assert!(REPO.is_match("my.repo_1"));
        assert!(!REPO.is_match("re/po"));
        assert!(!REPO.is_match("re?po"));
    }

    #[test]
    fn content_paths_refuse_dot_segments() {
        let query = |path: &str| ContentQuery {
            path: Some(path.into()),
            git_ref: Some("a".repeat(40)),
        };
        assert!(query("src/app.ts").validate().is_some());
        assert!(query("src/../secret").validate().is_none());
        assert!(query("./x").validate().is_none());
        let branch = ContentQuery {
            path: Some("x".into()),
            git_ref: Some("main".into()),
        };
        assert!(branch.validate().is_none());
    }

    #[test]
    fn merge_methods_name_githubs_vocabulary() {
        assert_eq!(method_name(MergeMethod::Squash), "SQUASH");
    }
}
