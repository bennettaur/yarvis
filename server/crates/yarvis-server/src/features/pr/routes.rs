//! Provider-neutral pull-request routes: the generated review guide and the
//! reviewer's progress through it, line questions, review marks, and the
//! hand-offs to a workspace. Unlike the `/api/github` and `/api/azure` routes,
//! one path shape serves both providers: the ref is in the body (or the
//! query), and the provider only decides which client backs the exploration.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post};
use axum::{Json, Router};
use regex::Regex;
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;
use yarvis_forge::azure::AzureRef;
use yarvis_forge::github::CommentPlacement;
use yarvis_llm::error::redact_secrets;

use super::ask::{AskAboutCodeParams, ask_about_code};
use super::ci_logs::{FailedCiLogs, failed_ci_logs};
use super::fix_checks::fix_failing_checks_for_pr;
use super::guide_run::{
    WriteGuideInput, resolve_guide_attention, resolve_pr_run_model, write_guide,
};
use super::guides::{PrGuide, delete_guide, get_guide, set_guide_progress};
use super::insights::{
    SaveInsightInput, delete_insight, get_insight, list_insights, mark_insight_posted, save_insight,
};
use super::models::PrModelFeature;
use super::resolve_conflicts::{AgentHandOffOptions, AgentHandOffResult, resolve_conflicts_for_pr};
use super::review_marks::{
    ProviderComparison, ReviewMarkInput, ReviewMarkResponse, ReviewMarkSource, latest_review_mark,
    review_mark_provider,
};
use super::source::{PrCodeSource, pr_source_for};
use super::types::{CommitsSince, NewComment, PrRef, is_commit_sha};
use super::workspace::{PrWorkspaceError, PrWorkspaceOptions, start_workspace_for_pr};
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::azure::{AzureGate, azure_client};
use crate::features::events::{EventType, NewEvent, emit_event};
use crate::features::github::github_client;
use crate::features::review_workspaces::drafts::quote_unmentioned;
use crate::features::review_workspaces::review_marks::mark_reviewed;
use crate::features::{json_body, parse_uuid};

/// `/api/sidecar/api/pr`.
pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/guide",
            post(generate_guide_route)
                .get(get_guide_route)
                .delete(delete_guide_route),
        )
        .route("/stack", get(stack_route))
        .route("/guide/progress", patch(progress_route))
        .route("/insight", post(ask_route))
        .route("/insights", get(list_insights_route))
        .route("/insight/{id}/post", post(post_insight_route))
        .route("/insight/{id}", delete(delete_insight_route))
        .route("/review-mark", get(review_mark_route))
        .route("/workspace", post(workspace_route))
        .route("/resolve-conflicts", post(resolve_conflicts_route))
        .route("/fix-checks", post(fix_checks_route))
        .route("/check-log", get(check_log_route))
}

// --- request validation ---

static GITHUB_OWNER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[A-Za-z0-9](?:[A-Za-z0-9-]{0,38})$").expect("github owner pattern")
});
static GITHUB_REPO: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9._-]+$").expect("github repo pattern"));

/// How much of a report item a follow-up question carries.
const MAX_ABOUT_CHARS: usize = 4000;

fn chars(s: &str) -> usize {
    s.chars().count()
}

fn github_ref(owner: Option<&str>, repo: Option<&str>, number: Option<i64>) -> ApiResult<PrRef> {
    let owner = owner
        .filter(|o| GITHUB_OWNER.is_match(o))
        .ok_or_else(|| ApiError::bad_request("invalid github owner"))?;
    let repo = repo
        .filter(|r| chars(r) <= 100 && GITHUB_REPO.is_match(r))
        .ok_or_else(|| ApiError::bad_request("invalid github repo"))?;
    let number = number
        .filter(|n| *n >= 1)
        .ok_or_else(|| ApiError::bad_request("number must be a positive integer"))?;
    Ok(PrRef::Github {
        owner: owner.into(),
        repo: repo.into(),
        number,
    })
}

/// A project or repo name, which ends up in a provider path.
fn azure_name(name: Option<&str>, field: &str) -> ApiResult<String> {
    name.filter(|n| {
        (1..=200).contains(&chars(n)) && !n.contains('/') && !n.contains('\\') && !n.contains("..")
    })
    .map(str::to_string)
    .ok_or_else(|| ApiError::bad_request(format!("invalid azure {field}")))
}

fn azure_ref(
    org: Option<&str>,
    project: Option<&str>,
    repo: Option<&str>,
    pr_id: Option<i64>,
) -> ApiResult<PrRef> {
    let org = org
        .filter(|o| (1..=200).contains(&chars(o)))
        .ok_or_else(|| ApiError::bad_request("invalid azure org"))?;
    let project = azure_name(project, "project")?;
    let repo = azure_name(repo, "repo")?;
    let pr_id = pr_id
        .filter(|n| *n >= 1)
        .ok_or_else(|| ApiError::bad_request("prId must be a positive integer"))?;
    Ok(PrRef::Azure {
        org: org.into(),
        project,
        repo,
        pr_id,
    })
}

/// The `ref` of a request body.
fn ref_from_body(body: &Value) -> ApiResult<PrRef> {
    let Some(r) = body.get("ref").and_then(Value::as_object) else {
        return Err(ApiError::bad_request("ref is required"));
    };
    let text = |key: &str| r.get(key).and_then(Value::as_str);
    let int = |key: &str| r.get(key).and_then(Value::as_i64);
    match text("provider") {
        Some("github") => github_ref(text("owner"), text("repo"), int("number")),
        Some("azure") => azure_ref(text("org"), text("project"), text("repo"), int("prId")),
        _ => Err(ApiError::bad_request(
            "ref.provider must be \"github\" or \"azure\"",
        )),
    }
}

/// Rebuilds a ref from query parameters. GET and DELETE can't carry a body,
/// so the numeric fields arrive as strings and are parsed before the same
/// checks the bodies get.
fn ref_from_query(query: &HashMap<String, String>) -> ApiResult<PrRef> {
    let text = |key: &str| query.get(key).map(String::as_str);
    let int = |key: &str| text(key).and_then(|v| v.parse::<i64>().ok());
    if text("provider") == Some("azure") {
        azure_ref(text("org"), text("project"), text("repo"), int("prId"))
    } else {
        github_ref(text("owner"), text("repo"), int("number"))
    }
}

/// An optional string field: absent and null are `None`, anything but a
/// string is refused, and so is one outside `min..=max` characters.
fn optional_text(body: &Value, key: &str, min: usize, max: usize) -> ApiResult<Option<String>> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if (min..=max).contains(&chars(s)) => Ok(Some(s.clone())),
        Some(_) => Err(ApiError::bad_request(format!(
            "{key} must be a string of {min} to {max} characters"
        ))),
    }
}

fn required_text(body: &Value, key: &str, min: usize, max: usize) -> ApiResult<String> {
    optional_text(body, key, min, max)?
        .ok_or_else(|| ApiError::bad_request(format!("{key} is required")))
}

fn required_int(body: &Value, key: &str, min: i64) -> ApiResult<i64> {
    body.get(key)
        .and_then(Value::as_i64)
        .filter(|n| *n >= min)
        .ok_or_else(|| ApiError::bad_request(format!("{key} must be an integer of at least {min}")))
}

fn optional_confirm(body: &Value) -> ApiResult<bool> {
    match body.get("confirm") {
        None => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(ApiError::bad_request("confirm must be a boolean")),
    }
}

// --- shared pieces ---

fn bad_gateway(message: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::BAD_GATEWAY, message)
}

/// The provider's name for an event's source.
fn provider_name(pr: &PrRef) -> &'static str {
    match pr {
        PrRef::Github { .. } => "github",
        PrRef::Azure { .. } => "azure",
    }
}

async fn source_for(state: &AppState, pr: &PrRef) -> ApiResult<Arc<dyn PrCodeSource>> {
    pr_source_for(state, pr)
        .await
        .map_err(ApiError::bad_request)
}

/// Records an event without holding the response for it.
fn emit_in_background(db: &PgPool, kind: EventType, pr: &PrRef, payload: Value) {
    let db = db.clone();
    let source = provider_name(pr);
    tokio::spawn(async move {
        emit_event(
            &db,
            NewEvent {
                source: Some(source),
                payload: Some(payload),
                ..NewEvent::new(kind)
            },
        )
        .await;
    });
}

/// The shape the frontend consumes; the row's internals stay on this side.
fn guide_response(guide: &PrGuide, head_sha: &str) -> Value {
    json!({
        "headSha": guide.head_sha,
        "steps": guide.steps,
        "graph": guide.graph,
        "currentStep": guide.current_step,
        "stale": guide.is_stale(head_sha),
        "createdAt": guide.created_at,
    })
}

// --- guide ---

/// Generates (or regenerates) a guide, replacing any the PR had.
async fn generate_guide_route(
    State(state): State<AppState>,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    let db = state.db.pool()?.clone();
    let body: Value = json_body(&body)?;
    let pr = ref_from_body(&body)?;
    let title = optional_text(&body, "title", 0, 1024)?;
    let url = optional_text(&body, "url", 0, 2048)?;
    let provider = optional_text(&body, "provider", 1, usize::MAX)?;
    let model = optional_text(&body, "model", 1, usize::MAX)?;

    let source = source_for(&state, &pr).await?;
    let resolved = resolve_pr_run_model(
        &state,
        PrModelFeature::Guide,
        provider.as_deref(),
        model.as_deref(),
    )
    .await
    .map_err(ApiError::bad_request)?;

    // The assistant may already be writing this PR's guide; a second run would
    // pay twice and overwrite it.
    let Some(_claim) = state.pr.guides_in_flight.claim(&pr) else {
        return Err(ApiError::conflict(
            "a guide for this PR is already being written",
        ));
    };
    // A client that goes away drops this future, which cancels the run.
    let cancel = CancellationToken::new();
    let _cancel_on_drop = cancel.clone().drop_guard();
    let written = write_guide(
        &db,
        WriteGuideInput {
            pr_ref: pr,
            source,
            resolved,
            title,
            url,
            cancel,
            run_tour: state.pr.run_tour.clone(),
            quiet: false,
        },
    )
    .await;
    match written {
        Ok((guide, head_sha)) => Ok(Json(guide_response(&guide, &head_sha))),
        Err(e) => {
            // A provider error carries the request URL and response body,
            // which routinely echo credentials back.
            let e = redact_secrets(&e);
            tracing::error!("[pr] guide generation failed: {e}");
            Err(bad_gateway(e))
        }
    }
}

/// The stored guide for a PR, with whether the PR has moved past it.
async fn get_guide_route(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
) -> ApiResult<Json<Value>> {
    let db = state.db.pool()?;
    let pr = ref_from_query(&query)?;
    let Some(guide) = get_guide(db, &pr).await? else {
        return Ok(Json(json!({ "guide": null })));
    };

    // Staleness needs the PR's current head, which costs a provider call. A
    // guide that can't be checked is reported as it stands rather than failing
    // the read; the reviewer can still use it.
    let mut head_sha = guide.head_sha.clone();
    if let Ok(source) = pr_source_for(&state, &pr).await {
        match source.detail().await {
            Ok(detail) => head_sha = detail.head_sha,
            Err(e) => tracing::error!(
                "[pr] could not check guide staleness: {}",
                redact_secrets(&e.to_string())
            ),
        }
    }

    emit_in_background(
        db,
        EventType::PrGuideViewed,
        &pr,
        json!({ "ref": pr.key(), "title": guide.title, "step": guide.current_step }),
    );
    Ok(Json(json!({ "guide": guide_response(&guide, &head_sha) })))
}

/// Records how far the reviewer has read.
async fn progress_route(State(state): State<AppState>, body: Bytes) -> ApiResult<Json<Value>> {
    let db = state.db.pool()?;
    let body: Value = json_body(&body)?;
    let pr = ref_from_body(&body)?;
    let step = required_int(&body, "step", 0)?;
    let Some(guide) = set_guide_progress(db, &pr, step).await? else {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "no guide for this pull request",
        ));
    };
    // Reading the guide resolves its "ready" item: the review is now work in progress.
    resolve_guide_attention(db, &pr).await?;
    Ok(Json(json!({ "currentStep": guide.current_step })))
}

async fn delete_guide_route(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
) -> ApiResult<Json<Value>> {
    let db = state.db.pool()?;
    let pr = ref_from_query(&query)?;
    let deleted = delete_guide(db, &pr).await?;
    resolve_guide_attention(db, &pr).await?;
    Ok(Json(json!({ "deleted": deleted })))
}

/// The stack this pull request sits in, or null when the provider has no
/// notion of one. Azure DevOps doesn't, so it answers null rather than an
/// error, and the review view hides the section. A lone pull request comes
/// back as a one-entry stack: "this PR is not stacked" is an answer too.
async fn stack_route(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
) -> ApiResult<Json<Value>> {
    state.db.pool()?;
    let pr = ref_from_query(&query)?;
    let PrRef::Github {
        owner,
        repo,
        number,
    } = &pr
    else {
        return Ok(Json(json!({ "stack": null })));
    };
    let Some(client) = github_client(&state).await.map_err(ApiError::internal)? else {
        return Err(ApiError::bad_request("github token not configured"));
    };
    match client.pr_stack(owner, repo, *number).await {
        Ok(stack) => Ok(Json(json!({ "stack": stack }))),
        Err(e) => {
            let e = redact_secrets(&e.to_string());
            tracing::error!("[pr] could not read the stack: {e}");
            Err(bad_gateway(e))
        }
    }
}

// --- insights ---

/// Asks about specific lines. The answer is stored beside the code it is
/// about and stays local until the reviewer chooses to post it.
async fn ask_route(State(state): State<AppState>, body: Bytes) -> ApiResult<Json<Value>> {
    let db = state.db.pool()?.clone();
    let body: Value = json_body(&body)?;
    let pr = ref_from_body(&body)?;
    let path = required_text(&body, "path", 1, 1024)?;
    let start_line = required_int(&body, "startLine", 1)?;
    let end_line = required_int(&body, "endLine", 1)?;
    let selection = optional_text(&body, "selection", 0, 60_000)?.unwrap_or_default();
    let question = required_text(&body, "question", 1, 2000)?;
    let viewed_head = optional_text(&body, "headSha", 1, 64)?;
    if viewed_head.as_deref().is_some_and(|h| !is_commit_sha(h)) {
        return Err(ApiError::bad_request("headSha must be a full commit sha"));
    }
    // Model-written, so it is fenced downstream. Clipped rather than refused,
    // since its length is the model's.
    let about = optional_text(&body, "about", 0, 20_000)?.map(|about| {
        if chars(&about) > MAX_ABOUT_CHARS {
            format!(
                "{}…",
                about.chars().take(MAX_ABOUT_CHARS).collect::<String>()
            )
        } else {
            about
        }
    });
    let provider = optional_text(&body, "provider", 1, usize::MAX)?;
    let model = optional_text(&body, "model", 1, usize::MAX)?;
    if end_line < start_line {
        return Err(ApiError::bad_request("endLine must not precede startLine"));
    }
    // Insight rows hold the lines as 32-bit integers.
    let (Ok(start), Ok(end)) = (i32::try_from(start_line), i32::try_from(end_line)) else {
        return Err(ApiError::bad_request("line numbers are out of range"));
    };

    let source = source_for(&state, &pr).await?;
    // The agent reads the newest commit and the answer is kept, and may be
    // posted, on that commit's lines. Lines read at another one would be wrong.
    if let Some(viewed_head) = viewed_head {
        let detail = source
            .detail()
            .await
            .map_err(|e| bad_gateway(redact_secrets(&e.to_string())))?;
        if detail.head_sha != viewed_head {
            return Err(ApiError::conflict(
                "New commits were pushed since these lines were loaded. Copy your question, refresh the pull request, then ask it.",
            ));
        }
    }
    let resolved = resolve_pr_run_model(
        &state,
        PrModelFeature::Ask,
        provider.as_deref(),
        model.as_deref(),
    )
    .await
    .map_err(ApiError::bad_request)?;

    let cancel = CancellationToken::new();
    let _cancel_on_drop = cancel.clone().drop_guard();
    let asked = ask_about_code(AskAboutCodeParams {
        model: resolved.model,
        source,
        path: path.clone(),
        start_line,
        end_line,
        selection,
        question: question.clone(),
        about,
        cancel,
    })
    .await;
    let answered = match asked {
        Ok(answered) => answered,
        Err(e) => {
            let e = redact_secrets(&e);
            tracing::error!("[pr] insight failed: {e}");
            return Err(bad_gateway(e));
        }
    };
    let saved = save_insight(
        &db,
        SaveInsightInput {
            pr_ref: pr.clone(),
            path: path.clone(),
            start_line: start,
            end_line: end,
            head_sha: answered.head_sha,
            question,
            answer: answered.answer,
        },
    )
    .await;
    let insight = match saved {
        Ok(insight) => insight,
        Err(e) => {
            tracing::error!("[pr] insight failed: {e}");
            return Err(bad_gateway(redact_secrets(&e.to_string())));
        }
    };
    emit_in_background(
        &db,
        EventType::PrInsightCreated,
        &pr,
        json!({ "ref": pr.key(), "path": path, "startLine": start_line, "endLine": end_line }),
    );
    Ok(Json(
        serde_json::to_value(insight).map_err(ApiError::internal)?,
    ))
}

/// Every insight recorded against a pull request.
async fn list_insights_route(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
) -> ApiResult<Json<Value>> {
    let db = state.db.pool()?;
    let pr = ref_from_query(&query)?;
    let insights = list_insights(db, &pr).await?;
    if !insights.is_empty() {
        emit_in_background(
            db,
            EventType::PrInsightViewed,
            &pr,
            json!({ "ref": pr.key(), "count": insights.len() }),
        );
    }
    Ok(Json(json!({ "insights": insights })))
}

/// An insight as the author reads it: without the question, the answer has
/// nothing to be an answer to. The question is quoted with its mentions broken,
/// so quoting it back notifies no one and addresses no bot. The answer is
/// posted as written.
fn insight_comment_body(question: &str, answer: &str) -> String {
    format!(
        "> **Q:**\n{}\n\n{answer}",
        quote_unmentioned(question.trim())
    )
}

/// Shares an insight with the pull request's author as a line comment.
///
/// The stamp is written only after the provider accepts the comment: marking
/// it first and having the post fail would leave the reviewer believing the
/// author had seen something they never did.
async fn post_insight_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let db = state.db.pool()?;
    let id = parse_uuid(&id).ok_or_else(|| ApiError::bad_request("invalid insight id"))?;
    let Some(insight) = get_insight(db, id).await? else {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "no such insight"));
    };
    if insight.posted_at.is_some() {
        return Err(ApiError::conflict("already posted"));
    }
    let Some(pr) = PrRef::parse_key(&insight.ref_key) else {
        return Err(ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "insight has an unreadable pull request identity",
        ));
    };

    // The answer's line numbers are the head it was asked on, so the comment is anchored there.
    let asked_on = is_commit_sha(&insight.head_sha).then_some(insight.head_sha.as_str());
    let comment = NewComment {
        path: insight.path.clone(),
        line: i64::from(insight.end_line),
        body: insight_comment_body(&insight.question, &insight.answer),
        side: None,
        start_line: None,
        start_side: None,
    };
    let placement = match post_comment(&state, &pr, &comment, asked_on).await {
        Ok(placement) => placement,
        Err(e) => {
            let e = redact_secrets(&e);
            tracing::error!("[pr] posting an insight failed: {e}");
            return Err(bad_gateway(e));
        }
    };
    // The answer was asked about, and posted on, the head the insight records.
    if let Some(head_sha) = asked_on {
        mark_reviewed(
            &state,
            ReviewMarkInput {
                pr_ref: pr.clone(),
                head_sha: head_sha.to_string(),
                base_sha: None,
                merge_base_sha: None,
                source: ReviewMarkSource::Comment,
            },
        )
        .await;
    }
    // The comment is already on the provider here. If the row went away
    // underneath us the stamp has nowhere to land, and a null body would have
    // the client splice it into its list.
    let Some(stamped) = mark_insight_posted(db, insight.id).await? else {
        return Err(ApiError::conflict("the insight was deleted while posting"));
    };
    let mut body = match serde_json::to_value(stamped).map_err(ApiError::internal)? {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    if let Some(placement) = placement {
        body.insert("placement".into(), json!(placement));
    }
    Ok(Json(Value::Object(body)))
}

async fn delete_insight_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let db = state.db.pool()?;
    let id = parse_uuid(&id).ok_or_else(|| ApiError::bad_request("invalid insight id"))?;
    Ok(Json(json!({ "deleted": delete_insight(db, id).await? })))
}

/// Posts a line comment through whichever provider owns the pull request.
/// `File` when GitHub put it on the whole file because the line isn't part of
/// the diff; Azure takes any line, so it answers `None`.
async fn post_comment(
    state: &AppState,
    pr: &PrRef,
    comment: &NewComment,
    viewed_head: Option<&str>,
) -> Result<Option<CommentPlacement>, String> {
    match pr {
        PrRef::Github {
            owner,
            repo,
            number,
        } => {
            let Some(client) = github_client(state).await? else {
                return Err("github token not configured".into());
            };
            let posted = client
                .post_comment(owner, repo, *number, comment, viewed_head)
                .await
                .map_err(|e| e.to_string())?;
            Ok(Some(posted.placement))
        }
        PrRef::Azure {
            org,
            project,
            repo,
            pr_id,
        } => {
            let client = match azure_client(state).await? {
                Ok(client) => client,
                Err(AzureGate::InvalidOrgUrl) => return Err("invalid azure org url".into()),
                Err(_) => return Err("azure devops not configured".into()),
            };
            // The ref is rebuilt from a stored row, which may have been written
            // under a different configuration. Without this, an insight quoting
            // one organization's private code could be posted into another's.
            if client.org() != org {
                return Err("insight belongs to a different azure organization".into());
            }
            let target = AzureRef {
                project: project.clone(),
                repo: repo.clone(),
                pr_id: *pr_id,
            };
            client
                .post_comment(&target, comment, viewed_head)
                .await
                .map_err(|e| e.to_string())?;
            Ok(None)
        }
    }
}

// --- review marks ---

/// The user's last review of a pull request, recorded through Yarvis or read
/// back from the provider, and how far the PR has moved on since, for the
/// classic page's "new commits since your review" note. `head` is the head
/// the page has loaded; without it the provider is asked. `since` is null
/// when the provider couldn't say.
async fn review_mark_route(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
) -> ApiResult<Json<Value>> {
    let db = state.db.pool()?;
    let pr = ref_from_query(&query)?;
    let head = query.get("head").cloned();
    if head.as_deref().is_some_and(|h| !is_commit_sha(h)) {
        return Err(ApiError::bad_request("head must be a full commit sha"));
    }
    let provider = match &state.pr.mark_provider {
        Some(provider_for) => provider_for(&pr),
        None => review_mark_provider(&state, &pr).await,
    };
    state
        .pr
        .provider_marks
        .sync(db, &pr, provider.as_deref())
        .await;
    let Some(mark) = latest_review_mark(db, &pr).await? else {
        return Ok(Json(
            json!({ "mark": null, "headSha": head, "since": null }),
        ));
    };

    let mark_sha = mark.head_sha.clone();
    let at_mark = move |sha: Option<&str>| {
        (sha == Some(mark_sha.as_str())).then_some(CommitsSince {
            exists: true,
            commits: Some(0),
            rewritten: false,
        })
    };
    let response = ReviewMarkResponse::from(&mark);
    let Some(provider) = provider.filter(|_| head.as_deref() != Some(mark.head_sha.as_str()))
    else {
        return Ok(Json(json!({
            "mark": response,
            "headSha": head,
            "since": at_mark(head.as_deref()),
        })));
    };
    // Throttled like the sync above: the page asks again on every poll.
    let key = format!(
        "{}:{}:{}",
        pr.key(),
        mark.head_sha,
        head.as_deref().unwrap_or("-")
    );
    let compared = state
        .pr
        .provider_comparisons
        .get(
            &key,
            || async {
                let head_sha = match head.clone() {
                    Some(head) => Some(head),
                    None => provider.head_sha(&pr).await?,
                };
                let since = match (at_mark(head_sha.as_deref()), &head_sha) {
                    (Some(since), _) => Some(since),
                    (None, Some(head_sha)) => Some(
                        provider
                            .commits_since(&pr, &mark.head_sha, head_sha)
                            .await?,
                    ),
                    (None, None) => None,
                };
                Ok(ProviderComparison { head_sha, since })
            },
            "[pr] could not compare against the last review",
        )
        .await;
    let (head_sha, since) = match compared {
        Some(c) => (c.head_sha.or(head), c.since),
        None => (head, None),
    };
    Ok(Json(
        json!({ "mark": response, "headSha": head_sha, "since": since }),
    ))
}

// --- workspaces and hand-offs ---

fn hand_off_error(e: PrWorkspaceError, what: &str) -> ApiError {
    tracing::error!("[pr] could not {what}: {e}");
    // A refusal names something the reviewer can fix; anything else is the
    // provider or the database failing, which the rest of this file answers
    // 502 for.
    match e {
        PrWorkspaceError::Refused(m) => ApiError::bad_request(m),
        PrWorkspaceError::InFlight(m) => ApiError::conflict(m),
        PrWorkspaceError::Failed(m) => bad_gateway(m),
    }
}

/// Opens a workspace on this pull request's branch. Answers as soon as the
/// workspace row exists, with provisioning running in the background, and
/// reuses a workspace already on that branch rather than creating a second
/// one, which 200 rather than 201 reports.
async fn workspace_route(State(state): State<AppState>, body: Bytes) -> ApiResult<Response> {
    state.db.pool()?;
    let body: Value = json_body(&body)?;
    let pr = ref_from_body(&body)?;
    let source = source_for(&state, &pr).await?;
    let result = start_workspace_for_pr(&state, &*source, PrWorkspaceOptions::default())
        .await
        .map_err(|e| hand_off_error(e, "open a workspace for the pull request"))?;
    let status = if result.existing {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    Ok((status, Json(result)).into_response())
}

fn hand_off_response(result: AgentHandOffResult) -> Response {
    let status = if matches!(result, AgentHandOffResult::Created { .. }) {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    (status, Json(result)).into_response()
}

/// Hands the pull request's merge conflicts to a coding agent: typed at the
/// prompt of the agent already running in its workspace, or as the brief of a
/// session started there, or of a workspace created for it. An agent that
/// looks busy is not interrupted unless `confirm` is set; the answer says so
/// with `needs_confirm`. 201 means a workspace was created.
async fn resolve_conflicts_route(
    State(state): State<AppState>,
    body: Bytes,
) -> ApiResult<Response> {
    state.db.pool()?;
    let body: Value = json_body(&body)?;
    let pr = ref_from_body(&body)?;
    let confirm = optional_confirm(&body)?;
    let source = source_for(&state, &pr).await?;
    let options = AgentHandOffOptions {
        confirm,
        ..AgentHandOffOptions::default()
    };
    let result = resolve_conflicts_for_pr(&state, &*source, options)
        .await
        .map_err(|e| hand_off_error(e, "hand the conflicts to an agent"))?;
    Ok(hand_off_response(result))
}

/// Hands the pull request's failing CI checks to a coding agent, by the same
/// routes and with the same `confirm` and status codes as `/resolve-conflicts`.
async fn fix_checks_route(State(state): State<AppState>, body: Bytes) -> ApiResult<Response> {
    state.db.pool()?;
    let body: Value = json_body(&body)?;
    let pr = ref_from_body(&body)?;
    let confirm = optional_confirm(&body)?;
    let source = source_for(&state, &pr).await?;
    let options = AgentHandOffOptions {
        confirm,
        ..AgentHandOffOptions::default()
    };
    let result = fix_failing_checks_for_pr(&state, &*source, options)
        .await
        .map_err(|e| hand_off_error(e, "hand the failing checks to an agent"))?;
    Ok(hand_off_response(result))
}

/// The failing steps' output of the PR's failed GitHub Actions jobs, or of
/// the one `checkRunId` names, which must be a failing check of this PR. It
/// is read with the user's token, so it shows what that token may read.
async fn check_log_route(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
) -> ApiResult<Json<FailedCiLogs>> {
    let pr = ref_from_query(&query)?;
    let PrRef::Github {
        owner,
        repo,
        number,
    } = &pr
    else {
        return Err(ApiError::bad_request(
            "CI logs can only be read from GitHub pull requests",
        ));
    };
    let only = query
        .get("checkRunId")
        .map(|raw| {
            raw.parse::<i64>()
                .ok()
                .filter(|id| *id > 0)
                .ok_or_else(|| ApiError::bad_request("checkRunId must be a positive integer"))
        })
        .transpose()?;
    let client = github_client(&state)
        .await
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::bad_request("github token not configured"))?;
    let detail = client
        .pr_detail(owner, repo, *number)
        .await
        .map_err(|e| bad_gateway(redact_secrets(&e.to_string())))?;
    let logs = failed_ci_logs(&client, &pr, &detail.checks, only)
        .await
        .map_err(ApiError::bad_request)?;
    Ok(Json(logs))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn reads_a_github_ref_from_the_query() {
        let pr = ref_from_query(&query(&[
            ("provider", "github"),
            ("owner", "o"),
            ("repo", "r"),
            ("number", "1"),
        ]))
        .unwrap();
        assert_eq!(pr.key(), "gh:o/r/1");
    }

    #[test]
    fn refuses_refs_that_could_reach_another_path() {
        for (owner, repo, number) in [
            ("", "r", "1"),
            ("-o", "r", "1"),
            ("o", "r/x", "1"),
            ("o", "r", "0"),
        ] {
            assert!(
                ref_from_query(&query(&[
                    ("owner", owner),
                    ("repo", repo),
                    ("number", number)
                ]))
                .is_err(),
                "{owner}/{repo}#{number}"
            );
        }
        let azure = |project: &str| {
            ref_from_body(&json!({ "ref": {
                "provider": "azure", "org": "acme", "project": project, "repo": "r", "prId": 1
            }}))
        };
        assert!(azure("Shop").is_ok());
        for project in ["../etc", "a/b", "a\\b", ""] {
            assert!(azure(project).is_err(), "{project}");
        }
    }

    #[test]
    fn takes_only_a_boolean_confirm() {
        assert!(!optional_confirm(&json!({})).unwrap());
        assert!(optional_confirm(&json!({ "confirm": true })).unwrap());
        assert!(optional_confirm(&json!({ "confirm": "yes" })).is_err());
    }
}
