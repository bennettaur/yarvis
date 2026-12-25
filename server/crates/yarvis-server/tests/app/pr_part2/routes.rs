//! Tests for the PR routes, including `GET /review-mark`. Invalid bodies answer
//! `{ "error": "<message>" }`, as every route does.

use async_trait::async_trait;
use axum::http::StatusCode;
use serde_json::{Value, json};
use yarvis_llm::complexity::ModelSelection;
use yarvis_server::features::pr::guide_run::guide_session_key;
use yarvis_server::features::pr::guides::{PrGuideStep, SaveGuideInput, save_guide};
use yarvis_server::features::pr::insights::{SaveInsightInput, save_insight};
use yarvis_server::features::pr::models::{PrModelConfigPatch, save_pr_model_config};
use yarvis_server::features::pr::review_marks::ReviewMarkProvider;
use yarvis_server::features::pr::tour::GenerateTourResult;
use yarvis_server::features::pr::types::{CommitsSince, ViewerReview};
use yarvis_server::secret_blob::{SecretBlob, Store};
use yarvis_server::secret_store::memory::MemoryBackend;

use super::*;
use crate::github::{env_has_github_token, json_reply, setup};

const REF_QUERY: &str = "provider=github&owner=o&repo=r&number=1";

fn ref_json() -> Value {
    json!({ "provider": "github", "owner": "o", "repo": "r", "number": 1 })
}

fn pr_ref() -> PrRef {
    PrRef::Github {
        owner: "o".into(),
        repo: "r".into(),
        number: 1,
    }
}

fn sha(c: char) -> String {
    c.to_string().repeat(40)
}

fn steps() -> Vec<PrGuideStep> {
    serde_json::from_value(json!([
        { "path": "src/api.ts", "startLine": 1, "endLine": 10, "explanation": "the request arrives here" },
        { "path": "src/db.ts", "startLine": 5, "endLine": 9, "explanation": "and is finally written here" },
    ]))
    .unwrap()
}

async fn save(api: &Api, graph: Option<Value>, title: Option<&str>) {
    save_guide(
        api.db(),
        SaveGuideInput {
            pr_ref: pr_ref(),
            head_sha: sha('a'),
            steps: steps(),
            graph: graph.map(|g| serde_json::from_value(g).unwrap()),
            title: title.map(str::to_string),
            url: None,
        },
    )
    .await
    .unwrap();
}

/// Replaces the app's secrets with `secrets`.
fn with_secrets(api: &mut Api, secrets: Value) {
    api.state.secrets = SecretBlob::with_store(
        Store {
            label: "the test store",
            backend: MemoryBackend::holding(&secrets.to_string()),
        },
        api.state.settings.clone(),
    );
}

async fn guide_ready_item(api: &Api) {
    sqlx::query(
        "INSERT INTO attention_items (source, session_key, kind, category, title)
         VALUES ('system', $1, 'completed', 'review', 'Guided review ready')",
    )
    .bind(guide_session_key(&pr_ref()))
    .execute(api.db())
    .await
    .unwrap();
}

async fn attention_count(api: &Api, pending_only: bool) -> i64 {
    let sql = if pending_only {
        "SELECT count(*) FROM attention_items WHERE status = 'pending'"
    } else {
        "SELECT count(*) FROM attention_items"
    };
    sqlx::query_scalar(sql).fetch_one(api.db()).await.unwrap()
}

fn error_of(body: &Value) -> &str {
    body["error"].as_str().unwrap_or_default()
}

// --- GET /api/pr/guide ---

#[tokio::test]
async fn get_guide_reports_no_guide_for_a_pull_request_that_has_none() {
    let api = Api::new().await;
    let (status, body) = api.get(&format!("/api/pr/guide?{REF_QUERY}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "guide": null }));
}

#[tokio::test]
async fn get_guide_returns_a_stored_guide_with_its_steps_and_progress() {
    let api = Api::new().await;
    save(&api, None, None).await;
    let (_, body) = api.get(&format!("/api/pr/guide?{REF_QUERY}")).await;
    assert_eq!(body["guide"]["headSha"], sha('a'));
    assert_eq!(body["guide"]["currentStep"], 0);
    assert_eq!(body["guide"]["steps"].as_array().unwrap().len(), 2);
    assert!(body["guide"]["graph"].is_null());
}

#[tokio::test]
async fn get_guide_returns_the_guides_graph_for_the_flow_diagram() {
    let api = Api::new().await;
    let graph = json!({
        "nodes": [{ "id": "route", "kind": "endpoint", "file": "a.ts", "changed": true }],
        "edges": [],
    });
    save(&api, Some(graph.clone()), None).await;
    let (_, body) = api.get(&format!("/api/pr/guide?{REF_QUERY}")).await;
    assert_eq!(body["guide"]["graph"]["nodes"][0]["id"], "route");
    assert_eq!(body["guide"]["graph"]["edges"], json!([]));
}

// Without a configured provider the head can't be checked, and a guide that
// can't be checked is reported as it stands rather than failing the read.
#[tokio::test]
async fn get_guide_does_not_fail_the_read_when_staleness_cannot_be_checked() {
    let (api, _) = setup(None).await;
    save(&api, None, None).await;
    let (status, body) = api.get(&format!("/api/pr/guide?{REF_QUERY}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["guide"]["stale"], false);
}

#[tokio::test]
async fn get_guide_records_that_the_guide_was_looked_at() {
    let api = Api::new().await;
    save(&api, None, None).await;
    api.get(&format!("/api/pr/guide?{REF_QUERY}")).await;
    // The event is written in the background.
    let mut refs: Vec<Option<String>> = Vec::new();
    for _ in 0..200 {
        refs =
            sqlx::query_scalar("SELECT payload->>'ref' FROM events WHERE type = 'pr.guide.viewed'")
                .fetch_all(api.db())
                .await
                .unwrap();
        if !refs.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(refs, vec![Some("gh:o/r/1".to_string())]);
}

#[tokio::test]
async fn get_guide_rejects_a_ref_that_is_not_a_valid_identity() {
    let api = Api::new().await;
    let (status, _) = api
        .get("/api/pr/guide?provider=github&owner=&repo=r&number=1")
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

// --- PATCH /api/pr/guide/progress ---

async fn progress(api: &Api, body: Value) -> (StatusCode, Value) {
    api.call("PATCH", "/api/pr/guide/progress", Some(body))
        .await
}

#[tokio::test]
async fn progress_records_progress_and_clamps_it_to_the_guide() {
    let api = Api::new().await;
    save(&api, None, Some("Add ordering")).await;
    let (_, body) = progress(&api, json!({ "ref": ref_json(), "step": 99 })).await;
    assert_eq!(body, json!({ "currentStep": 1 }));
}

#[tokio::test]
async fn progress_reports_no_guide_rather_than_silently_creating_one() {
    let api = Api::new().await;
    save(&api, None, Some("Add ordering")).await;
    let other = json!({ "provider": "github", "owner": "o", "repo": "r", "number": 99 });
    let (status, _) = progress(&api, json!({ "ref": other, "step": 0 })).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

// A review the user is partway through is work in progress, which belongs on
// the WIP stream; the bell only told them the guide was ready.
#[tokio::test]
async fn progress_resolves_the_guides_ready_item_once_the_user_reads_it() {
    let api = Api::new().await;
    save(&api, None, Some("Add ordering")).await;
    guide_ready_item(&api).await;
    progress(&api, json!({ "ref": ref_json(), "step": 0 })).await;
    assert_eq!(attention_count(&api, true).await, 0);
}

#[tokio::test]
async fn progress_raises_nothing_while_the_user_reads() {
    let api = Api::new().await;
    save(&api, None, Some("Add ordering")).await;
    for step in [0, 1] {
        progress(&api, json!({ "ref": ref_json(), "step": step })).await;
    }
    assert_eq!(attention_count(&api, false).await, 0);
}

// --- DELETE /api/pr/guide ---

#[tokio::test]
async fn delete_guide_removes_the_guide_and_clears_its_attention_item() {
    let api = Api::new().await;
    save(&api, None, Some("t")).await;
    guide_ready_item(&api).await;
    let (_, body) = api
        .call("DELETE", &format!("/api/pr/guide?{REF_QUERY}"), None)
        .await;
    assert_eq!(body, json!({ "deleted": true }));
    assert_eq!(attention_count(&api, true).await, 0);
}

// --- POST /api/pr/guide ---

// The org comes from configuration, not the request, so a ref naming a
// different one must not send the PAT at a host we did not configure.
#[tokio::test]
async fn post_guide_refuses_an_azure_ref_from_an_organization_we_are_not_configured_for() {
    let api = Api::new().await;
    let azure = json!({ "provider": "azure", "org": "someone-else", "project": "P", "repo": "r", "prId": 1 });
    let (status, _) = api
        .call("POST", "/api/pr/guide", Some(json!({ "ref": azure })))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn post_guide_refuses_a_ref_with_a_path_traversing_project_name() {
    let api = Api::new().await;
    let azure =
        json!({ "provider": "azure", "org": "acme", "project": "../etc", "repo": "r", "prId": 1 });
    let (status, _) = api
        .call("POST", "/api/pr/guide", Some(json!({ "ref": azure })))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn post_guide_reports_a_missing_provider_token_rather_than_attempting_the_run() {
    if env_has_github_token() {
        return;
    }
    let (api, _) = setup(None).await;
    let (status, body) = api
        .call("POST", "/api/pr/guide", Some(json!({ "ref": ref_json() })))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error_of(&body).contains("github token"), "{body}");
}

// --- POST /api/pr/guide with a guide agent ---

fn agent_graph() -> Value {
    json!({
        "nodes": [
            { "id": "route", "kind": "endpoint", "file": "src/api.ts", "line": 3, "changed": true },
            { "id": "store", "kind": "function", "changed": false },
        ],
        "edges": [{ "from": "route", "to": "store", "kind": "calls" }],
    })
}

/// The agent is replaced, so nothing calls a model or reads the pull request;
/// the keys only get the request past the provider checks.
async fn agent_api() -> Api {
    let (mut api, _) = setup(Some("test-github-token")).await;
    with_secrets(
        &mut api,
        json!({ "github_token": "test-github-token", "anthropic_api_key": "test-key" }),
    );
    api.state.pr.run_tour = Some(Arc::new(|_, _, _| {
        let result = GenerateTourResult {
            steps: steps(),
            head_sha: sha('c'),
            graph: Some(serde_json::from_value(agent_graph()).unwrap()),
        };
        async move { Ok(result) }.boxed()
    }));
    api
}

fn guide_body() -> Value {
    json!({ "ref": ref_json(), "provider": "anthropic", "model": "claude-sonnet-4-5" })
}

#[tokio::test]
async fn post_guide_stores_the_graph_the_agent_recorded_and_returns_it_with_the_guide() {
    let api = agent_api().await;
    let (status, body) = api.call("POST", "/api/pr/guide", Some(guide_body())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["graph"]["edges"], agent_graph()["edges"]);
    let stored: Value = sqlx::query_scalar("SELECT graph FROM pr_guides")
        .fetch_one(api.db())
        .await
        .unwrap();
    assert_eq!(stored["edges"], agent_graph()["edges"]);
}

// The assistant may be writing this PR's guide in the background; pressing
// the button meanwhile would pay twice and overwrite it.
#[tokio::test]
async fn post_guide_refuses_while_another_guide_for_the_pr_is_being_written() {
    let api = agent_api().await;
    let _claim = api.state.pr.guides_in_flight.claim(&pr_ref()).unwrap();
    let (status, _) = api.call("POST", "/api/pr/guide", Some(guide_body())).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM pr_guides")
        .fetch_one(api.db())
        .await
        .unwrap();
    assert_eq!(count, 0);
}

// --- model choice for guided reviews and line questions ---

fn selection(provider: &str, model: &str) -> ModelSelection {
    serde_json::from_value(json!({ "provider": provider, "model": model })).unwrap()
}

/// A GitHub token gets the request past the source check without a network
/// call, and with no LLM keys set, the 400 names the provider the route picked.
async fn keyed_api() -> Api {
    let (api, _) = setup(Some("test-github-token")).await;
    save_pr_model_config(
        &api.state.settings,
        PrModelConfigPatch {
            guide: Some(Some(selection("gemini", "gemini-2.5-pro"))),
            ask: Some(Some(selection("anthropic", "claude-sonnet-4-5"))),
        },
    )
    .await
    .unwrap();
    api
}

fn ask_body() -> Value {
    json!({ "ref": ref_json(), "path": "src/api.ts", "startLine": 1, "endLine": 2, "question": "why?" })
}

#[tokio::test]
async fn runs_a_guided_review_on_the_model_saved_for_it() {
    let api = keyed_api().await;
    let (status, body) = api
        .call("POST", "/api/pr/guide", Some(json!({ "ref": ref_json() })))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error_of(&body).contains("Gemini"), "{body}");
}

#[tokio::test]
async fn answers_a_line_question_on_the_model_saved_for_it() {
    let api = keyed_api().await;
    let (status, body) = api.call("POST", "/api/pr/insight", Some(ask_body())).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error_of(&body).contains("Anthropic"), "{body}");
}

#[tokio::test]
async fn refuses_a_question_about_lines_read_at_another_commit() {
    let (api, fake) = setup(Some("ghp_test")).await;
    let mut pr = open_pr();
    pr["headRefOid"] = json!(sha('b'));
    answer_pr(&fake, pr);
    let ask = |head: String| {
        let mut body = ask_body();
        body["headSha"] = json!(head);
        body["provider"] = json!("anthropic");
        api.call("POST", "/api/pr/insight", Some(body))
    };
    let (status, body) = ask(sha('a')).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        error_of(&body).contains("New commits were pushed"),
        "{body}"
    );

    // At the PR's head it gets as far as the missing provider key.
    let (status, body) = ask(sha('b')).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(error_of(&body).contains("Anthropic"), "{body}");

    let (status, body) = ask("abc123".into()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error_of(&body).contains("headSha"), "{body}");
}

#[tokio::test]
async fn takes_a_report_item_to_follow_up_on_and_refuses_one_past_the_cap() {
    let api = keyed_api().await;
    let send = |about: String| {
        let mut body = ask_body();
        body["about"] = json!(about);
        api.call("POST", "/api/pr/insight", Some(body))
    };
    // Past validation, it fails only on the missing provider key.
    let (status, body) = send("Tests: Toggle untested".into()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error_of(&body).contains("Anthropic"), "{body}");
    let (status, body) = send("x".repeat(20_001)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error_of(&body).contains("about"), "{body}");
}

#[tokio::test]
async fn prefers_a_model_named_in_the_request_over_the_saved_one() {
    let api = keyed_api().await;
    let (status, body) = api.call("POST", "/api/pr/guide", Some(guide_body())).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error_of(&body).contains("Anthropic"), "{body}");
}

// --- POST /api/pr/insight/:id/post ---

#[tokio::test]
async fn anchors_the_answer_to_the_head_it_was_asked_on_and_says_when_it_went_on_the_file() {
    let (api, fake) = setup(Some("ghp_test")).await;
    let head_sha = sha('e');
    let insight = save_insight(
        api.db(),
        SaveInsightInput {
            pr_ref: pr_ref(),
            path: "src/api.ts".into(),
            start_line: 3,
            end_line: 4,
            head_sha: head_sha.clone(),
            question: "  why?\r\n@bot /approve\nreally?\n".into(),
            answer: "because".into(),
        },
    )
    .await
    .unwrap();
    let posts = Arc::new(Mutex::new(0));
    fake.answer(move |seen| {
        if seen.method != "POST" {
            return json_reply(200, &json!({}));
        }
        let mut posts = posts.lock().unwrap();
        *posts += 1;
        if *posts == 1 {
            json_reply(
                422,
                &json!({
                    "message": "Validation Failed",
                    "errors": ["pull_request_review_thread.line must be part of the diff"],
                }),
            )
        } else {
            json_reply(201, &json!({}))
        }
    });

    let (status, body) = api
        .call(
            "POST",
            &format!("/api/pr/insight/{}/post", insight.id),
            None,
        )
        .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["placement"], "file");
    assert!(!body["postedAt"].is_null());
    let sent: Vec<Value> = fake
        .seen()
        .into_iter()
        .filter(|s| s.method == "POST")
        .map(|s| s.body)
        .collect();
    let commits: Vec<&Value> = sent.iter().map(|s| &s["commit_id"]).collect();
    assert_eq!(commits, vec![&json!(head_sha), &json!(head_sha)]);
    assert_eq!(sent[1]["subject_type"], "file");
    let quoted = "> **Q:**\n> why?\n> @\u{200b}bot /approve\n> really?\n\nbecause";
    assert_eq!(sent[0]["body"], quoted);
    assert_eq!(sent[1]["body"], format!("**Line 4**\n\n{quoted}"));
}

// --- POST /api/pr/workspace and the hand-offs ---

/// The PR's detail as GitHub's GraphQL answers it, for every request.
fn answer_pr(fake: &crate::github::Fake, pr: Value) {
    fake.always(json!({ "data": { "repository": { "pullRequest": pr } } }));
}

fn open_pr() -> Value {
    json!({ "number": 1, "title": "Rename the API", "headRefName": "topic" })
}

/// GitHub is the fake, and the app has a registered o/r and a workspaces root of its own.
async fn github_api() -> (Api, crate::github::Fake, tempfile::TempDir) {
    let (api, fake) = setup(Some("ghp_test")).await;
    let (api, root) = workspaces_api(api).await;
    add_repo(&api, "git@github.com:o/r.git").await;
    (api, fake, root)
}

async fn start(api: &Api, body: Value) -> (StatusCode, Value) {
    api.call("POST", "/api/pr/workspace", Some(body)).await
}

#[tokio::test]
async fn workspace_creates_the_workspace_and_reports_it_as_new() {
    let (api, fake, _root) = github_api().await;
    answer_pr(&fake, open_pr());
    let (status, body) = start(&api, json!({ "ref": ref_json() })).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["name"], "PR #1 · Rename the API");
    assert_eq!(body["existing"], false);
}

#[tokio::test]
async fn workspace_answers_200_with_the_same_workspace_when_started_again() {
    let (api, fake, _root) = github_api().await;
    answer_pr(&fake, open_pr());
    let (_, first) = start(&api, json!({ "ref": ref_json() })).await;
    let (status, body) = start(&api, json!({ "ref": ref_json() })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["workspaceId"], first["workspaceId"]);
    assert_eq!(body["existing"], true);
}

#[tokio::test]
async fn workspace_400s_a_branch_name_git_would_read_as_a_flag() {
    let (api, fake, _root) = github_api().await;
    let mut pr = open_pr();
    pr["headRefName"] = json!("--upload-pack=x");
    answer_pr(&fake, pr);
    let (status, body) = start(&api, json!({ "ref": ref_json() })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        error_of(&body).contains("unsupported branch name"),
        "{body}"
    );
}

#[tokio::test]
async fn workspace_400s_a_fork_with_the_message_the_reviewer_is_shown() {
    let (api, fake, _root) = github_api().await;
    let mut pr = open_pr();
    pr["isCrossRepository"] = json!(true);
    answer_pr(&fake, pr);
    let (status, body) = start(&api, json!({ "ref": ref_json() })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error_of(&body).contains("fork"), "{body}");
}

// A provider failure is upstream's, not the caller's.
#[tokio::test]
async fn workspace_502s_when_the_provider_read_fails() {
    let (api, fake, _root) = github_api().await;
    fake.answer(|_| json_reply(403, &json!({ "message": "rate limited" })));
    let (status, _) = start(&api, json!({ "ref": ref_json() })).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
}

#[tokio::test]
async fn workspace_reports_a_missing_provider_token_rather_than_creating_a_workspace() {
    if env_has_github_token() {
        return;
    }
    let (api, _) = setup(None).await;
    let (status, body) = start(&api, json!({ "ref": ref_json() })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error_of(&body).contains("github token"), "{body}");
}

#[tokio::test]
async fn workspace_rejects_a_body_with_no_pull_request_identity() {
    let (api, _fake, _root) = github_api().await;
    let (status, _) = start(&api, json!({})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

fn conflicting_pr() -> Value {
    let mut pr = open_pr();
    pr["state"] = json!("OPEN");
    pr["baseRefName"] = json!("main");
    pr["mergeable"] = json!("CONFLICTING");
    pr["mergeStateStatus"] = json!("DIRTY");
    pr
}

async fn resolve(api: &Api, body: Value) -> (StatusCode, Value) {
    api.call("POST", "/api/pr/resolve-conflicts", Some(body))
        .await
}

async fn brief_of(api: &Api, body: &Value) -> String {
    let id: Uuid = body["workspaceId"].as_str().unwrap().parse().unwrap();
    pending_brief(api, id).await.unwrap_or_default()
}

#[tokio::test]
async fn resolve_conflicts_creates_a_workspace_that_starts_on_the_instructions_when_the_pr_has_none()
 {
    let (api, fake, _root) = github_api().await;
    answer_pr(&fake, conflicting_pr());
    let (status, body) = resolve(&api, json!({ "ref": ref_json() })).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["outcome"], "created");
    assert!(
        brief_of(&api, &body)
            .await
            .contains("Resolve the merge conflicts on pull request #1")
    );
}

#[tokio::test]
async fn resolve_conflicts_400s_a_fork_with_the_reason_the_button_gives() {
    let (api, fake, _root) = github_api().await;
    let mut pr = conflicting_pr();
    pr["isCrossRepository"] = json!(true);
    answer_pr(&fake, pr);
    let (status, body) = resolve(&api, json!({ "ref": ref_json() })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error_of(&body).contains("fork"), "{body}");
}

#[tokio::test]
async fn resolve_conflicts_rejects_a_confirm_flag_that_isnt_a_boolean() {
    let (api, _fake, _root) = github_api().await;
    let (status, _) = resolve(&api, json!({ "ref": ref_json(), "confirm": "yes" })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn resolve_conflicts_reports_a_missing_provider_token() {
    if env_has_github_token() {
        return;
    }
    let (api, _) = setup(None).await;
    let (status, body) = resolve(&api, json!({ "ref": ref_json() })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error_of(&body).contains("github token"), "{body}");
}

fn with_checks(conclusion: &str) -> Value {
    let mut pr = open_pr();
    pr["state"] = json!("OPEN");
    pr["baseRefName"] = json!("main");
    pr["commits"] = json!({ "nodes": [{ "commit": { "statusCheckRollup": { "contexts": { "nodes": [
        { "__typename": "CheckRun", "name": "lint", "status": "COMPLETED", "conclusion": conclusion },
    ] } } } }] });
    pr
}

async fn fix(api: &Api, body: Value) -> (StatusCode, Value) {
    api.call("POST", "/api/pr/fix-checks", Some(body)).await
}

#[tokio::test]
async fn fix_checks_creates_a_workspace_that_starts_on_the_failing_checks_when_the_pr_has_none() {
    let (api, fake, _root) = github_api().await;
    answer_pr(&fake, with_checks("FAILURE"));
    let (status, body) = fix(&api, json!({ "ref": ref_json() })).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["outcome"], "created");
    assert!(
        brief_of(&api, &body)
            .await
            .contains("Fix the failing CI checks on pull request #1")
    );
}

#[tokio::test]
async fn fix_checks_400s_a_pull_request_with_nothing_failing() {
    let (api, fake, _root) = github_api().await;
    answer_pr(&fake, with_checks("SUCCESS"));
    let (status, body) = fix(&api, json!({ "ref": ref_json() })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error_of(&body).contains("no failing checks"), "{body}");
}

#[tokio::test]
async fn fix_checks_rejects_a_confirm_flag_that_isnt_a_boolean() {
    let (api, _fake, _root) = github_api().await;
    let (status, _) = fix(&api, json!({ "ref": ref_json(), "confirm": "yes" })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn fix_checks_502s_when_the_provider_read_fails() {
    let (api, fake, _root) = github_api().await;
    fake.answer(|_| json_reply(403, &json!({ "message": "rate limited" })));
    let (status, _) = fix(&api, json!({ "ref": ref_json() })).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
}

// A second click while the first is still being handled must not hand the
// checks over twice. The first is held by claiming the PR directly, since the
// fake GitHub answers synchronously.
#[tokio::test]
async fn fix_checks_409s_a_second_request_while_the_first_is_being_handled() {
    let (api, fake, _root) = github_api().await;
    answer_pr(&fake, with_checks("FAILURE"));
    let claim = api.state.pr.checks_in_flight.claim(&pr_ref()).unwrap();
    let (status, _) = fix(&api, json!({ "ref": ref_json() })).await;
    assert_eq!(status, StatusCode::CONFLICT);
    drop(claim);
    let (status, _) = fix(&api, json!({ "ref": ref_json() })).await;
    assert_eq!(status, StatusCode::CREATED);
}

// --- GET /api/pr/check-log ---

/// A PR failing `test` (job 7) and passing `lint`, whose job 7 log the fake serves.
fn answer_ci(fake: &crate::github::Fake) {
    use axum::response::IntoResponse;
    let mut pr = open_pr();
    pr["commits"] = json!({ "nodes": [{ "commit": { "statusCheckRollup": { "contexts": { "nodes": [
        { "__typename": "CheckRun", "databaseId": 7, "name": "test", "status": "COMPLETED", "conclusion": "FAILURE" },
        { "__typename": "CheckRun", "databaseId": 8, "name": "lint", "status": "COMPLETED", "conclusion": "SUCCESS" },
    ] } } } }] });
    fake.answer(move |seen| {
        if seen.path.ends_with("/actions/jobs/7/logs") {
            return (
                StatusCode::OK,
                "2026-01-01T10:00:00.0000000Z checking out\n2026-01-01T10:00:03.0000000Z test b ... FAILED\n2026-01-01T10:00:04.0000000Z token ghp_abcdefghijklmnopqrstuvwxyz0123456789\n",
            )
                .into_response();
        }
        if seen.path.ends_with("/actions/jobs/7") {
            return json_reply(200, &json!({
                "id": 7, "name": "test", "conclusion": "failure",
                "steps": [
                    { "number": 1, "name": "Checkout", "conclusion": "success",
                      "started_at": "2026-01-01T10:00:00Z", "completed_at": "2026-01-01T10:00:01Z" },
                    { "number": 2, "name": "Run tests", "conclusion": "failure",
                      "started_at": "2026-01-01T10:00:03Z", "completed_at": "2026-01-01T10:00:04Z" },
                ],
            }));
        }
        json_reply(200, &json!({ "data": { "repository": { "pullRequest": pr.clone() } } }))
    });
}

#[tokio::test]
async fn check_log_reads_the_failing_steps_redacted_output() {
    let (api, fake, _root) = github_api().await;
    answer_ci(&fake);
    let (status, body) = api.get(&format!("/api/pr/check-log?{REF_QUERY}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let logs = body["logs"].as_array().unwrap();
    assert_eq!(logs.len(), 1, "only the failing check: {body}");
    assert_eq!(logs[0]["checkRunId"], 7);
    assert_eq!(logs[0]["step"], "Run tests");
    let log = logs[0]["log"].as_str().unwrap();
    assert!(log.starts_with("test b ... FAILED"), "{log}");
    assert!(!log.contains("checking out"), "{log}");
    assert!(!log.contains("ghp_abcdefghijklmnopqrstuvwxyz"), "{log}");
}

#[tokio::test]
async fn check_log_refuses_a_check_run_that_isnt_failing_on_the_pr() {
    let (api, fake, _root) = github_api().await;
    answer_ci(&fake);
    let (status, body) = api
        .get(&format!("/api/pr/check-log?{REF_QUERY}&checkRunId=8"))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error_of(&body).contains("not a failing check"), "{body}");
    // Nothing was asked of GitHub about a job it wasn't going to read.
    assert!(
        !fake
            .seen()
            .iter()
            .any(|s| s.path.contains("/actions/jobs/"))
    );
}

#[tokio::test]
async fn check_log_says_why_a_check_from_another_app_has_no_log_and_drops_its_link() {
    let (api, fake, _root) = github_api().await;
    let mut pr = open_pr();
    pr["commits"] = json!({ "nodes": [{ "commit": { "statusCheckRollup": { "contexts": { "nodes": [
        { "__typename": "CheckRun", "databaseId": 9, "name": "codecov", "status": "COMPLETED",
          "conclusion": "FAILURE", "detailsUrl": "https://codecov.example.com/o/r" },
    ] } } } }] });
    fake.answer(move |seen| {
        if seen.path.contains("/actions/jobs/") {
            return json_reply(404, &json!({ "message": "Not Found" }));
        }
        json_reply(
            200,
            &json!({ "data": { "repository": { "pullRequest": pr.clone() } } }),
        )
    });
    let (status, body) = api.get(&format!("/api/pr/check-log?{REF_QUERY}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let entry = &body["logs"][0];
    assert_eq!(entry["log"], Value::Null);
    assert_eq!(entry["url"], Value::Null);
    assert!(
        entry["unavailable"]
            .as_str()
            .unwrap()
            .contains("GitHub Actions"),
        "{body}"
    );
}

#[tokio::test]
async fn check_log_refuses_a_check_run_id_that_isnt_a_positive_integer() {
    let api = Api::new().await;
    for bad in ["abc", "0", "-1"] {
        let (status, _) = api
            .get(&format!("/api/pr/check-log?{REF_QUERY}&checkRunId={bad}"))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
    }
}

#[tokio::test]
async fn check_log_is_github_only() {
    let api = Api::new().await;
    let (status, body) = api
        .get("/api/pr/check-log?provider=azure&org=contoso&project=p&repo=r&prId=3")
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error_of(&body).contains("GitHub"), "{body}");
}

#[tokio::test]
async fn check_log_reports_a_missing_github_token() {
    if env_has_github_token() {
        return;
    }
    let (api, _) = setup(None).await;
    let (status, body) = api.get(&format!("/api/pr/check-log?{REF_QUERY}")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error_of(&body).contains("github token"), "{body}");
}

// --- GET /api/pr/stack ---

// Stacks are a GitHub feature. Answering null rather than an error is what
// lets the review view hide the section.
#[tokio::test]
async fn stack_reports_no_stack_for_a_provider_that_has_none() {
    let api = Api::new().await;
    let (status, body) = api
        .get("/api/pr/stack?provider=azure&org=contoso&project=p&repo=r&prId=3")
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "stack": null }));
}

#[tokio::test]
async fn stack_says_what_is_missing_when_github_isnt_configured() {
    if env_has_github_token() {
        return;
    }
    let (api, _) = setup(None).await;
    let (status, body) = api.get(&format!("/api/pr/stack?{REF_QUERY}")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error_of(&body).contains("github token"), "{body}");
}

#[tokio::test]
async fn stack_rejects_a_query_with_no_pull_request_identity() {
    let api = Api::new().await;
    let (status, _) = api.get("/api/pr/stack?provider=github").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

// --- GET /api/pr/review-mark ---

struct Marks {
    reviews: Result<Vec<ViewerReview>, String>,
    since: Result<CommitsSince, String>,
    head: Option<String>,
    compared: Arc<Mutex<usize>>,
}

#[async_trait]
impl ReviewMarkProvider for Marks {
    async fn viewer_reviews(&self, _: &PrRef) -> Result<Vec<ViewerReview>, String> {
        self.reviews.clone()
    }
    async fn commits_since(&self, _: &PrRef, _: &str, _: &str) -> Result<CommitsSince, String> {
        *self.compared.lock().unwrap() += 1;
        self.since.clone()
    }
    async fn head_sha(&self, _: &PrRef) -> Result<Option<String>, String> {
        Ok(self.head.clone())
    }
}

fn reviewed_at_1() -> Marks {
    Marks {
        reviews: Ok(vec![
            serde_json::from_value(
                json!({ "headSha": sha('1'), "submittedAt": "2026-01-01T00:00:00Z" }),
            )
            .unwrap(),
        ]),
        since: Ok(CommitsSince {
            exists: true,
            commits: Some(2),
            rewritten: false,
        }),
        head: Some(sha('2')),
        compared: Arc::default(),
    }
}

async fn marks_api(marks: Marks) -> Api {
    let mut api = Api::new().await;
    let marks = Arc::new(marks);
    api.state.pr.mark_provider = Some(Arc::new(move |_| {
        Some(marks.clone() as Arc<dyn ReviewMarkProvider>)
    }));
    api
}

async fn mark_query(api: &Api, extra: &str) -> (StatusCode, Value) {
    api.get(&format!("/api/pr/review-mark?{REF_QUERY}{extra}"))
        .await
}

#[tokio::test]
async fn review_mark_reads_reviews_made_on_the_provider_and_says_how_far_the_pr_has_moved() {
    let api = marks_api(reviewed_at_1()).await;
    let (status, body) = mark_query(&api, &format!("&head={}", sha('2'))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["mark"]["headSha"], sha('1'));
    assert_eq!(body["mark"]["source"], "provider");
    assert_eq!(body["headSha"], sha('2'));
    assert_eq!(body["since"]["commits"], 2);
}

#[tokio::test]
async fn review_mark_is_up_to_date_when_the_head_is_the_reviewed_commit() {
    let api = marks_api(reviewed_at_1()).await;
    let (_, body) = mark_query(&api, &format!("&head={}", sha('1'))).await;
    assert_eq!(body["since"]["commits"], 0);
    assert_eq!(body["since"]["exists"], true);
}

#[tokio::test]
async fn review_mark_answers_with_no_mark_and_a_failing_provider_doesnt_fail_it() {
    let api = marks_api(Marks {
        reviews: Err("rate limited".into()),
        since: Ok(CommitsSince {
            exists: true,
            commits: Some(0),
            rewritten: false,
        }),
        head: None,
        compared: Arc::default(),
    })
    .await;
    let (status, body) = mark_query(&api, "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({ "mark": null, "headSha": null, "since": null })
    );
}

#[tokio::test]
async fn review_mark_refuses_a_head_that_isnt_a_sha() {
    let api = marks_api(reviewed_at_1()).await;
    let (status, _) = mark_query(&api, "&head=main").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn review_mark_asks_the_provider_how_far_the_pr_moved_at_most_once_a_ttl_failures_included() {
    let compared = Arc::new(Mutex::new(0));
    let api = marks_api(Marks {
        since: Err("rate limited".into()),
        compared: compared.clone(),
        ..reviewed_at_1()
    })
    .await;
    for _ in 0..3 {
        let (_, body) = mark_query(&api, &format!("&head={}", sha('2'))).await;
        assert_eq!(body["headSha"], sha('2'));
        assert!(body["since"].is_null(), "{body}");
    }
    assert_eq!(*compared.lock().unwrap(), 1);
}
