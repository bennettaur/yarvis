//! Azure DevOps PR dashboard routes, at `/api/azure`.

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use yarvis_forge::azure::{AzureDevOpsClient, AzureRef, ClientError};
use yarvis_forge::types::pr::{DiffSide, NewComment, PrRef};

use super::service::{self, StarInput};
use super::{AzureGate, azure_client};
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::events::{EventType, NewEvent, emit_event};
use crate::features::github::routes::{char_len_within, parse_pr_number};
use crate::features::pr::guides::retire_guide;
use crate::features::pr::review_marks::{ReviewMarkSource, SeenCommits, seen_mark_input};
use crate::features::review_workspaces::review_marks::mark_reviewed;
use crate::features::{json_body, parse_uuid};

const MAX_BODY_CHARS: usize = 65_536;
const MAX_PATH_CHARS: usize = 1024;
/// Azure's vote values: approve, approve with suggestions, no vote, wait for
/// author, reject. Anything else is refused before it reaches Azure.
const VOTES: [i64; 5] = [-10, -5, 0, 5, 10];
const REJECT: i64 = -10;
const APPROVE: i64 = 10;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/viewer", get(viewer))
        .route("/search", get(search))
        .route("/pr/{project}/{repo}/{pr_id}", get(pr_status))
        .route("/pr/{project}/{repo}/{pr_id}/summary", get(pr_summary))
        .route("/pr/{project}/{repo}/{pr_id}/detail", get(pr_detail))
        .route("/pr/{project}/{repo}/{pr_id}/files", get(pr_files))
        .route("/pr/{project}/{repo}/{pr_id}/file", get(pr_file_diff))
        .route("/pr/{project}/{repo}/{pr_id}/content", get(file_content))
        .route("/pr/{project}/{repo}/{pr_id}/ready", post(mark_ready))
        .route("/pr/{project}/{repo}/{pr_id}/vote", post(vote))
        .route("/pr/{project}/{repo}/{pr_id}/comments", post(post_comment))
        .route(
            "/pr/{project}/{repo}/{pr_id}/threads/{thread_id}/replies",
            post(reply_to_thread),
        )
        .route(
            "/pr/{project}/{repo}/{pr_id}/threads/{thread_id}/resolve",
            post(resolve_thread),
        )
        .route(
            "/pr/{project}/{repo}/{pr_id}/threads/{thread_id}/unresolve",
            post(unresolve_thread),
        )
        .route("/filters", get(list_filters).post(create_filter))
        .route("/filters/{id}", delete(delete_filter))
        .route("/stars", get(list_stars).post(add_star))
        .route("/stars/{org}/{project}/{repo}/{pr_id}", delete(remove_star))
}

enum Failure {
    Api(ApiError),
    NotConfigured(AzureGate),
    Azure(ClientError),
}

impl From<ApiError> for Failure {
    fn from(e: ApiError) -> Self {
        Self::Api(e)
    }
}

impl From<ClientError> for Failure {
    fn from(e: ClientError) -> Self {
        Self::Azure(e)
    }
}

type RouteResult = Result<Response, Failure>;

/// Turns a failure into the API response. Azure's own error is logged in
/// full but answered with a fixed message: a 401 or 403 means Azure rejected
/// the PAT itself (expired, or missing the Code (Read) scope), which the PRs
/// page tells apart from an unconfigured one by the `reason`. The status is
/// 502 either way, never a 401: every Yarvis client reads a 401 as its own
/// device token being rejected and signs out.
fn respond(method: &Method, uri: &Uri, result: RouteResult) -> Response {
    match result {
        Ok(response) => response,
        Err(Failure::Api(e)) => e.into_response(),
        Err(Failure::NotConfigured(gate)) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "azure devops not configured", "reason": gate.as_str() })),
        )
            .into_response(),
        Err(Failure::Azure(ClientError::Refused(message))) => {
            ApiError::conflict(message).into_response()
        }
        Err(Failure::Azure(e)) => {
            tracing::error!("[azure] {method} {} failed: {e}", uri.path());
            let unauthorized =
                matches!(e, ClientError::Status { status, .. } if status == 401 || status == 403);
            let (error, reason) = if unauthorized {
                ("azure devops rejected the token", "unauthorized")
            } else {
                ("azure devops request failed", "upstream_error")
            };
            (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "error": error, "reason": reason })),
            )
                .into_response()
        }
    }
}

async fn client(state: &AppState) -> Result<AzureDevOpsClient, Failure> {
    azure_client(state)
        .await
        .map_err(|e| Failure::Api(ApiError::internal(format!("reading the Azure token: {e}"))))?
        .map_err(Failure::NotConfigured)
}

fn db(state: &AppState) -> Result<PgPool, Failure> {
    Ok(state.db.pool().map_err(ApiError::from)?.clone())
}

/// Azure DevOps project and repository names allow a wider set than GitHub's
/// (spaces included). Rather than an allowlist, refuse the characters that
/// would add path segments (`/`, `\`) or climb (`..`) once in an API path.
fn is_segment(s: &str) -> bool {
    char_len_within(s, 1, 256) && !s.contains('/') && !s.contains('\\') && !s.contains("..")
}

/// A repo-relative file path: slashes allowed, `..` segments refused.
fn is_file_path(s: &str) -> bool {
    char_len_within(s, 1, MAX_PATH_CHARS) && !s.split('/').any(|part| part == "..")
}

fn is_full_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn parse_ref(project: String, repo: String, raw_pr_id: &str) -> Result<AzureRef, ApiError> {
    if !is_segment(&project) || !is_segment(&repo) {
        return Err(ApiError::bad_request("invalid name"));
    }
    let pr_id =
        parse_pr_number(raw_pr_id).ok_or_else(|| ApiError::bad_request("bad pull request id"))?;
    Ok(AzureRef {
        project,
        repo,
        pr_id,
    })
}

type RefPath = Path<(String, String, String)>;
type ThreadPath = Path<(String, String, String, String)>;

fn ref_from(Path((project, repo, pr_id)): RefPath) -> Result<AzureRef, ApiError> {
    parse_ref(project, repo, &pr_id)
}

/// Digits only, so nothing but a plain number reaches the upstream path.
fn thread_from(
    Path((project, repo, pr_id, thread_id)): ThreadPath,
) -> Result<(AzureRef, i64), ApiError> {
    let r = parse_ref(project, repo, &pr_id)?;
    let digits = !thread_id.is_empty()
        && thread_id.len() <= 10
        && thread_id.bytes().all(|b| b.is_ascii_digit());
    match thread_id.parse::<i64>() {
        Ok(id) if digits && id >= 1 => Ok((r, id)),
        _ => Err(ApiError::bad_request("bad thread id")),
    }
}

fn pr_ref(az: &AzureDevOpsClient, r: &AzureRef) -> PrRef {
    PrRef::Azure {
        org: az.org().to_string(),
        project: r.project.clone(),
        repo: r.repo.clone(),
        pr_id: r.pr_id,
    }
}

async fn emit(db: &PgPool, kind: EventType, payload: Value) {
    emit_event(
        db,
        NewEvent {
            source: Some("azure"),
            payload: Some(payload),
            ..NewEvent::new(kind)
        },
    )
    .await;
}

/// Records where the user reviewed: the head the page said it was showing,
/// else the PR's head as Azure reports it. Azure attaches neither a vote nor a
/// thread to a commit, so the fallback is a read of its own, and a failed read
/// leaves no mark rather than failing the vote that already went through.
async fn record_azure_seen(
    state: &AppState,
    az: &AzureDevOpsClient,
    r: &AzureRef,
    seen: &SeenCommits,
    source: ReviewMarkSource,
) {
    let fallback = match seen.head_sha {
        Some(_) => None,
        None => az.head_sha(r).await.ok().flatten(),
    };
    if let Some(mark) = seen_mark_input(&pr_ref(az, r), seen, fallback.as_deref(), source) {
        mark_reviewed(state, mark).await;
    }
}

fn ok() -> Response {
    Json(json!({ "ok": true })).into_response()
}

fn created() -> Response {
    (StatusCode::CREATED, Json(json!({ "ok": true }))).into_response()
}

// --- Live Azure DevOps queries (need a token and an org URL) ---

async fn viewer(State(state): State<AppState>, method: Method, uri: Uri) -> Response {
    let result = async {
        let az = client(&state).await?;
        Ok(Json(az.viewer().await?).into_response())
    }
    .await;
    respond(&method, &uri, result)
}

#[derive(Deserialize)]
struct SearchQuery {
    scope: Option<String>,
    project: Option<String>,
}

async fn search(
    State(state): State<AppState>,
    Query(query): Query<SearchQuery>,
    method: Method,
    uri: Uri,
) -> Response {
    let result = async {
        let az = client(&state).await?;
        let scope = match query.scope.as_deref() {
            Some("review") => "review",
            _ => "mine",
        };
        let project = query.project.as_deref().filter(|p| !p.is_empty());
        Ok(Json(az.search(scope, project).await?).into_response())
    }
    .await;
    respond(&method, &uri, result)
}

async fn pr_status(
    State(state): State<AppState>,
    path: RefPath,
    method: Method,
    uri: Uri,
) -> Response {
    let result = async {
        let az = client(&state).await?;
        let r = ref_from(path)?;
        Ok(Json(az.pr_status(&r).await?).into_response())
    }
    .await;
    respond(&method, &uri, result)
}

#[derive(Deserialize)]
struct SummaryQuery {
    org: Option<String>,
}

/// List-row summary for one PR, so a PR named by link can be opened without
/// first appearing in a search result. A link names its org, but every call
/// goes to the configured org, so a link into another org is refused rather
/// than resolved against the wrong one.
async fn pr_summary(
    State(state): State<AppState>,
    path: RefPath,
    Query(query): Query<SummaryQuery>,
    method: Method,
    uri: Uri,
) -> Response {
    let result = async {
        let az = client(&state).await?;
        let r = ref_from(path)?;
        if let Some(org) = query.org.filter(|org| !org.is_empty())
            && !org.eq_ignore_ascii_case(az.org())
        {
            return Err(ApiError::bad_request(format!(
                "pull request is in the {org} organization, but Azure DevOps is set up for {}",
                az.org()
            ))
            .into());
        }
        Ok(Json(az.pr_summary(&r).await?).into_response())
    }
    .await;
    respond(&method, &uri, result)
}

async fn pr_detail(
    State(state): State<AppState>,
    path: RefPath,
    method: Method,
    uri: Uri,
) -> Response {
    let result = async {
        let az = client(&state).await?;
        let r = ref_from(path)?;
        let detail = az.pr_detail(&r).await?;
        // A PR completed or abandoned on Azure's own site is the one ending
        // the app never sees directly. Catching it on a load the review view
        // makes anyway retires the guide without a poller.
        if detail.state != "active" {
            retire_guide(&db(&state)?, &pr_ref(&az, &r)).await;
        }
        Ok(Json(detail).into_response())
    }
    .await;
    respond(&method, &uri, result)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FilesQuery {
    #[serde(default)]
    with_head: bool,
}

/// The changed files without patches; each diff loads through `/file`. Older
/// apps expect a bare list, so the commit comes only with `withHead=true`.
async fn pr_files(
    State(state): State<AppState>,
    path: RefPath,
    Query(query): Query<FilesQuery>,
    method: Method,
    uri: Uri,
) -> Response {
    let result = async {
        let az = client(&state).await?;
        let r = ref_from(path)?;
        let listed = az.pr_files_at_head(&r).await?;
        Ok(if query.with_head {
            Json(listed).into_response()
        } else {
            Json(listed.files).into_response()
        })
    }
    .await;
    respond(&method, &uri, result)
}

#[derive(Deserialize)]
struct FileQuery {
    path: Option<String>,
    #[serde(rename = "ref")]
    commit: Option<String>,
}

fn file_path_from(query: &FileQuery) -> Result<String, ApiError> {
    query
        .path
        .clone()
        .filter(|p| is_file_path(p))
        .ok_or_else(|| ApiError::bad_request("invalid path"))
}

/// One file's unified diff, computed when its diff is opened. `ref` is the
/// commit of the file list on screen; without it the PR's newest one is used.
async fn pr_file_diff(
    State(state): State<AppState>,
    path: RefPath,
    Query(query): Query<FileQuery>,
    method: Method,
    uri: Uri,
) -> Response {
    let result = async {
        let az = client(&state).await?;
        let r = ref_from(path)?;
        let file = file_path_from(&query)?;
        if query.commit.as_deref().is_some_and(|c| !is_full_sha(c)) {
            return Err(ApiError::bad_request("expected a commit sha").into());
        }
        let diff = az.pr_file_diff(&r, &file, query.commit.as_deref()).await?;
        Ok(Json(diff).into_response())
    }
    .await;
    respond(&method, &uri, result)
}

/// A changed file's full text at a commit. The commit is a full sha rather
/// than any version descriptor, so the value can't add query parameters to
/// the upstream URL.
async fn file_content(
    State(state): State<AppState>,
    path: RefPath,
    Query(query): Query<FileQuery>,
    method: Method,
    uri: Uri,
) -> Response {
    let result = async {
        let az = client(&state).await?;
        let r = ref_from(path)?;
        let file = file_path_from(&query)?;
        let commit = query
            .commit
            .filter(|c| is_full_sha(c))
            .ok_or_else(|| ApiError::bad_request("expected a commit sha"))?;
        let content = az.file_content(&r, &file, &commit).await?;
        Ok(Json(json!({ "content": content })).into_response())
    }
    .await;
    respond(&method, &uri, result)
}

/// Publishes a draft PR.
async fn mark_ready(
    State(state): State<AppState>,
    path: RefPath,
    method: Method,
    uri: Uri,
) -> Response {
    let result = async {
        let az = client(&state).await?;
        let r = ref_from(path)?;
        let db = db(&state)?;
        az.mark_ready(&r).await?;
        let payload = json!({ "ref": pr_ref(&az, &r).key() });
        emit(&db, EventType::PrMarkedReady, payload).await;
        Ok(ok())
    }
    .await;
    respond(&method, &uri, result)
}

#[derive(Deserialize)]
struct VoteBody {
    vote: i64,
    body: Option<String>,
    #[serde(flatten)]
    seen: SeenCommits,
}

/// Refuses an approving vote unless the PR is still at the commit the user
/// reviewed. An Azure vote names no commit and covers the whole PR, so it can't
/// be kept to an older one. A push between this check and the vote still gets in.
async fn check_reviewed_head(
    az: &AzureDevOpsClient,
    r: &AzureRef,
    seen: &SeenCommits,
) -> Result<(), Failure> {
    let Some(reviewed) = seen.head_sha.as_deref() else {
        return Err(
            ApiError::bad_request("an approval needs headSha, the commit you reviewed").into(),
        );
    };
    let refusal = match az.pushed_head(r).await? {
        Some(head) if head == reviewed => return Ok(()),
        Some(_) => {
            "New commits were pushed since the commit you reviewed, and an Azure DevOps vote covers the whole PR. Load and read them, then approve. If they aren't shown yet, reload in a moment."
        }
        None => {
            "Azure DevOps didn't say which commit the PR is at, so the approval wasn't sent. Try again in a moment."
        }
    };
    Err(ApiError::conflict(refusal).into())
}

/// Casts a vote (10 approves, -10 rejects). An optional `body` is posted as a
/// PR-level comment thread so the user's note isn't dropped.
async fn vote(
    State(state): State<AppState>,
    path: RefPath,
    method: Method,
    uri: Uri,
    body: Bytes,
) -> Response {
    let result = async {
        let az = client(&state).await?;
        let r = ref_from(path)?;
        let vote: VoteBody = json_body(&body)?;
        vote.seen.validate()?;
        if !VOTES.contains(&vote.vote) {
            return Err(ApiError::bad_request("invalid vote").into());
        }
        let text = vote.body.as_deref().unwrap_or_default();
        if text.chars().count() > MAX_BODY_CHARS {
            return Err(ApiError::bad_request("body is too long").into());
        }
        if vote.vote == REJECT && text.trim().is_empty() {
            return Err(ApiError::bad_request("rejecting requires a body").into());
        }
        let db = db(&state)?;
        if vote.vote > 0 {
            check_reviewed_head(&az, &r, &vote.seen).await?;
        }
        az.submit_vote(&r, vote.vote, vote.body.as_deref()).await?;
        // Resetting a vote to "no vote" isn't a review of anything.
        if vote.vote != 0 {
            record_azure_seen(&state, &az, &r, &vote.seen, ReviewMarkSource::Review).await;
        }
        // A vote either way ends the reviewer's pass over this PR. Azure has
        // no "comment without voting" here, so unlike GitHub there is no case
        // to exclude.
        let pr = pr_ref(&az, &r);
        retire_guide(&db, &pr).await;
        let kind = if vote.vote == APPROVE {
            EventType::PrApproved
        } else {
            EventType::PrChangesRequested
        };
        emit(&db, kind, json!({ "ref": pr.key(), "vote": vote.vote })).await;
        Ok(created())
    }
    .await;
    respond(&method, &uri, result)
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
        if !is_file_path(&self.path)
            || !char_len_within(&self.body, 1, MAX_BODY_CHARS)
            || self.line < 1
            || self.start_line.is_some_and(|l| l < 1)
        {
            return Err(ApiError::bad_request("invalid comment"));
        }
        // A thread's context holds one side's start and end, so a range can't
        // cross from the old file into the new one the way it can on GitHub.
        if self
            .start_side
            .is_some_and(|start| start != self.side.unwrap_or(DiffSide::Right))
        {
            return Err(ApiError::bad_request("a range must stay on one side"));
        }
        if self.start_line.is_some_and(|start| start >= self.line) {
            return Err(ApiError::bad_request("startLine must come before line"));
        }
        Ok(())
    }
}

async fn post_comment(
    State(state): State<AppState>,
    path: RefPath,
    method: Method,
    uri: Uri,
    body: Bytes,
) -> Response {
    let result = async {
        let az = client(&state).await?;
        let r = ref_from(path)?;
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
        az.post_comment(&r, &input, comment.seen.head_sha.as_deref())
            .await?;
        record_azure_seen(&state, &az, &r, &comment.seen, ReviewMarkSource::Comment).await;
        let payload = json!({ "ref": pr_ref(&az, &r).key(), "path": comment.path });
        emit(&db, EventType::PrCommented, payload).await;
        Ok(created())
    }
    .await;
    respond(&method, &uri, result)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReplyBody {
    body: String,
    /// The comment being answered; the client defaults to the thread's first.
    parent_comment_id: Option<i64>,
}

async fn reply_to_thread(
    State(state): State<AppState>,
    path: ThreadPath,
    method: Method,
    uri: Uri,
    body: Bytes,
) -> Response {
    let result = async {
        let az = client(&state).await?;
        let (r, thread_id) = thread_from(path)?;
        let reply: ReplyBody = json_body(&body)?;
        let text = reply.body.trim();
        if !char_len_within(text, 1, MAX_BODY_CHARS)
            || reply.parent_comment_id.is_some_and(|id| id < 1)
        {
            return Err(ApiError::bad_request("a reply needs a body").into());
        }
        let db = db(&state)?;
        az.reply_to_thread(&r, thread_id, text, reply.parent_comment_id)
            .await?;
        let payload = json!({ "ref": pr_ref(&az, &r).key(), "reply": true });
        emit(&db, EventType::PrCommented, payload).await;
        Ok(created())
    }
    .await;
    respond(&method, &uri, result)
}

async fn set_thread_resolved(state: &AppState, path: ThreadPath, resolved: bool) -> RouteResult {
    let az = client(state).await?;
    let (r, thread_id) = thread_from(path)?;
    az.set_thread_resolved(&r, thread_id, resolved).await?;
    Ok(ok())
}

async fn resolve_thread(
    State(state): State<AppState>,
    path: ThreadPath,
    method: Method,
    uri: Uri,
) -> Response {
    let result = set_thread_resolved(&state, path, true).await;
    respond(&method, &uri, result)
}

async fn unresolve_thread(
    State(state): State<AppState>,
    path: ThreadPath,
    method: Method,
    uri: Uri,
) -> Response {
    let result = set_thread_resolved(&state, path, false).await;
    respond(&method, &uri, result)
}

// --- Saved filters ---

async fn list_filters(State(state): State<AppState>) -> ApiResult<Response> {
    let db = state.db.pool()?;
    Ok(Json(service::list_filters(db).await?).into_response())
}

#[derive(Deserialize)]
struct FilterBody {
    name: String,
    scope: String,
    project: Option<String>,
}

async fn create_filter(State(state): State<AppState>, body: Bytes) -> ApiResult<Response> {
    let db = state.db.pool()?;
    let filter: FilterBody = json_body(&body)?;
    if filter.name.is_empty()
        || !matches!(filter.scope.as_str(), "mine" | "review")
        || filter.project.as_deref() == Some("")
    {
        return Err(ApiError::bad_request("invalid filter"));
    }
    let row =
        service::create_filter(db, &filter.name, &filter.scope, filter.project.as_deref()).await?;
    let row = serde_json::to_value(row).map_err(ApiError::internal)?;
    Ok((StatusCode::CREATED, Json(row)).into_response())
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
#[serde(rename_all = "camelCase")]
struct StarBody {
    org: String,
    project: String,
    repo: String,
    pr_id: i32,
    title: Option<String>,
    url: Option<String>,
}

async fn add_star(State(state): State<AppState>, body: Bytes) -> ApiResult<Response> {
    let db = state.db.pool()?;
    let star: StarBody = json_body(&body)?;
    if ![&star.org, &star.project, &star.repo]
        .into_iter()
        .all(|s| is_segment(s))
    {
        return Err(ApiError::bad_request("invalid name"));
    }
    service::add_star(
        db,
        StarInput {
            org: &star.org,
            project: &star.project,
            repo: &star.repo,
            pr_id: star.pr_id,
            title: star.title.as_deref(),
            url: star.url.as_deref(),
        },
    )
    .await?;
    Ok(created())
}

async fn remove_star(
    State(state): State<AppState>,
    Path((org, project, repo, pr_id)): Path<(String, String, String, String)>,
) -> ApiResult<Response> {
    let db = state.db.pool()?;
    let r = parse_ref(project, repo, &pr_id)?;
    if !is_segment(&org) {
        return Err(ApiError::bad_request("invalid name"));
    }
    let pr_id = i32::try_from(r.pr_id).map_err(|_| ApiError::bad_request("bad pull request id"))?;
    let deleted = service::remove_star(db, &org, &r.project, &r.repo, pr_id).await?;
    Ok(Json(json!({ "deleted": deleted })).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segments_refuse_separators_and_traversal() {
        assert!(is_segment("My Project"));
        assert!(!is_segment("we..b"));
        assert!(!is_segment("a/b"));
        assert!(!is_segment("a\\b"));
        assert!(!is_segment(""));
    }

    #[test]
    fn file_paths_allow_slashes_but_not_dot_dot_segments() {
        assert!(is_file_path("src/app.ts"));
        assert!(!is_file_path("../../etc/passwd"));
    }
}
