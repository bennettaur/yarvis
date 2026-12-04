//! Tests for PR asks, evidence, guides, tours and models.
//! Ported from `sidecar/src/pr/{guides,insights,reviewTools}.test.ts`.

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use yarvis_llm::generate::{Tool, ToolContext};
use yarvis_server::features::chat::tool_family::{
    AttentionState, ToolDeps, ToolFamily, UntrustedReads,
};
use yarvis_server::features::pr::graph::{GraphEdge, GraphNode, GraphSnapshot};
use yarvis_server::features::pr::guides::*;
use yarvis_server::features::pr::insights::*;
use yarvis_server::features::pr::review_tools;
use yarvis_server::features::pr::types::PrRef;

use crate::common::features::Api;

fn gh(number: i64) -> PrRef {
    PrRef::Github {
        owner: "o".into(),
        repo: "r".into(),
        number,
    }
}

fn az() -> PrRef {
    PrRef::Azure {
        org: "acme".into(),
        project: "Shop".into(),
        repo: "web".into(),
        pr_id: 3,
    }
}

fn step(path: &str) -> PrGuideStep {
    PrGuideStep {
        path: path.into(),
        start_line: Some(1),
        end_line: Some(10),
        explanation: format!("look at {path}"),
        context: None,
        kind: None,
        covers: None,
        findings: None,
    }
}

fn steps(paths: &[&str]) -> Vec<PrGuideStep> {
    paths.iter().map(|p| step(p)).collect()
}

fn guide_input(pr_ref: PrRef, sha: char, paths: &[&str]) -> SaveGuideInput {
    SaveGuideInput {
        pr_ref,
        head_sha: sha.to_string().repeat(40),
        steps: steps(paths),
        graph: None,
        title: None,
        url: None,
    }
}

// ---- guides ----

#[tokio::test]
async fn save_guide_stores_a_guide_and_reads_it_back() {
    let api = Api::new().await;
    save_guide(
        api.db(),
        SaveGuideInput {
            title: Some("Add a".into()),
            ..guide_input(gh(1), 'a', &["a.ts"])
        },
    )
    .await
    .unwrap();
    let guide = get_guide(api.db(), &gh(1)).await.unwrap().unwrap();
    assert_eq!(guide.head_sha, "a".repeat(40));
    assert_eq!(guide.title.as_deref(), Some("Add a"));
    assert_eq!(guide.current_step, 0);
    assert_eq!(guide.steps.len(), 1);
}

// Two competing reading orders for one pull request would be worse than none.
#[tokio::test]
async fn save_guide_replaces_the_existing_guide_rather_than_accumulating() {
    let api = Api::new().await;
    save_guide(api.db(), guide_input(gh(1), 'a', &["a.ts"]))
        .await
        .unwrap();
    save_guide(api.db(), guide_input(gh(1), 'b', &["b.ts", "c.ts"]))
        .await
        .unwrap();
    assert_eq!(list_guides(api.db(), 50).await.unwrap().len(), 1);
    let guide = get_guide(api.db(), &gh(1)).await.unwrap().unwrap();
    assert_eq!(guide.head_sha, "b".repeat(40));
    assert_eq!(guide.steps.len(), 2);
}

// Regenerating produces a different reading order, so a step index into the
// old one no longer points anywhere meaningful.
#[tokio::test]
async fn save_guide_resets_progress_when_a_guide_is_regenerated() {
    let api = Api::new().await;
    save_guide(api.db(), guide_input(gh(1), 'a', &["a", "b", "c"]))
        .await
        .unwrap();
    set_guide_progress(api.db(), &gh(1), 2).await.unwrap();
    save_guide(api.db(), guide_input(gh(1), 'b', &["x", "y"]))
        .await
        .unwrap();
    let guide = get_guide(api.db(), &gh(1)).await.unwrap().unwrap();
    assert_eq!(guide.current_step, 0);
}

// A regenerated guide whose agent recorded no graph must not keep drawing the
// previous run's diagram beside its new steps.
#[tokio::test]
async fn save_guide_replaces_the_graph_along_with_the_steps() {
    let api = Api::new().await;
    let graph = GraphSnapshot {
        nodes: vec![
            GraphNode {
                file: Some("a.ts".into()),
                changed: Some(true),
                ..GraphNode::new("route", "endpoint")
            },
            GraphNode::new("store", "function"),
        ],
        edges: vec![GraphEdge::new("route", "store", "calls")],
    };
    save_guide(
        api.db(),
        SaveGuideInput {
            graph: Some(graph.clone()),
            ..guide_input(gh(1), 'a', &["a.ts"])
        },
    )
    .await
    .unwrap();
    let stored = get_guide(api.db(), &gh(1)).await.unwrap().unwrap();
    assert_eq!(stored.graph.map(|g| g.0), Some(graph));
    save_guide(api.db(), guide_input(gh(1), 'b', &["a.ts"]))
        .await
        .unwrap();
    let stored = get_guide(api.db(), &gh(1)).await.unwrap().unwrap();
    assert!(stored.graph.is_none());
}

#[tokio::test]
async fn save_guide_keeps_guides_for_different_pull_requests_apart() {
    let api = Api::new().await;
    save_guide(api.db(), guide_input(gh(1), 'a', &["a.ts"]))
        .await
        .unwrap();
    save_guide(api.db(), guide_input(gh(2), 'b', &["b.ts"]))
        .await
        .unwrap();
    assert_eq!(list_guides(api.db(), 50).await.unwrap().len(), 2);
    let other = get_guide(api.db(), &gh(2)).await.unwrap().unwrap();
    assert_eq!(other.head_sha, "b".repeat(40));
}

#[tokio::test]
async fn save_guide_stores_an_azure_guide_under_its_own_identity() {
    let api = Api::new().await;
    save_guide(api.db(), guide_input(az(), 'c', &["a.ts"]))
        .await
        .unwrap();
    let guide = get_guide(api.db(), &az()).await.unwrap().unwrap();
    assert_eq!(guide.ref_key, "az:acme/Shop/web/3");
    assert_eq!(guide.provider, "azure");
}

async fn three_step_guide(api: &Api) {
    save_guide(api.db(), guide_input(gh(1), 'a', &["a", "b", "c"]))
        .await
        .unwrap();
}

#[tokio::test]
async fn set_guide_progress_records_how_far_the_reviewer_has_read() {
    let api = Api::new().await;
    three_step_guide(&api).await;
    let guide = set_guide_progress(api.db(), &gh(1), 1).await.unwrap();
    assert_eq!(guide.unwrap().current_step, 1);
}

// A client that has fallen behind a regeneration would otherwise park
// progress past the end of a now-shorter guide.
#[tokio::test]
async fn set_guide_progress_clamps_a_step_past_the_end_of_the_guide() {
    let api = Api::new().await;
    three_step_guide(&api).await;
    let guide = set_guide_progress(api.db(), &gh(1), 99).await.unwrap();
    assert_eq!(guide.unwrap().current_step, 2);
}

#[tokio::test]
async fn set_guide_progress_clamps_a_negative_step() {
    let api = Api::new().await;
    three_step_guide(&api).await;
    let guide = set_guide_progress(api.db(), &gh(1), -5).await.unwrap();
    assert_eq!(guide.unwrap().current_step, 0);
}

#[tokio::test]
async fn set_guide_progress_reports_no_guide_rather_than_creating_one() {
    let api = Api::new().await;
    three_step_guide(&api).await;
    assert!(
        set_guide_progress(api.db(), &gh(2), 0)
            .await
            .unwrap()
            .is_none()
    );
}

// The sweep keys off this, so an actively-read guide must not look abandoned.
#[tokio::test]
async fn set_guide_progress_touches_the_guide_so_progress_counts_as_activity() {
    let api = Api::new().await;
    three_step_guide(&api).await;
    let before = get_guide(api.db(), &gh(1))
        .await
        .unwrap()
        .unwrap()
        .updated_at;
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    set_guide_progress(api.db(), &gh(1), 1).await.unwrap();
    let after = get_guide(api.db(), &gh(1))
        .await
        .unwrap()
        .unwrap()
        .updated_at;
    assert!(after > before);
}

#[tokio::test]
async fn delete_guide_removes_the_guide_and_reports_that_it_did() {
    let api = Api::new().await;
    save_guide(api.db(), guide_input(gh(1), 'a', &["a.ts"]))
        .await
        .unwrap();
    assert!(delete_guide(api.db(), &gh(1)).await.unwrap());
    assert!(get_guide(api.db(), &gh(1)).await.unwrap().is_none());
}

#[tokio::test]
async fn delete_guide_reports_nothing_removed_when_there_was_no_guide() {
    let api = Api::new().await;
    assert!(!delete_guide(api.db(), &gh(1)).await.unwrap());
}

#[tokio::test]
async fn sweep_stale_guides_drops_guides_nothing_has_touched_inside_the_window() {
    let api = Api::new().await;
    save_guide(api.db(), guide_input(gh(1), 'a', &["a.ts"]))
        .await
        .unwrap();
    sqlx::query("UPDATE pr_guides SET updated_at = now() - interval '40 days'")
        .execute(api.db())
        .await
        .unwrap();
    assert_eq!(sweep_stale_guides(api.state.clone()).await, Ok(1));
    assert!(get_guide(api.db(), &gh(1)).await.unwrap().is_none());
}

#[tokio::test]
async fn sweep_stale_guides_leaves_a_guide_that_is_still_being_read() {
    let api = Api::new().await;
    save_guide(api.db(), guide_input(gh(1), 'a', &["a.ts"]))
        .await
        .unwrap();
    assert_eq!(sweep_stale_guides(api.state.clone()).await, Ok(0));
    assert!(get_guide(api.db(), &gh(1)).await.unwrap().is_some());
}

#[tokio::test]
async fn retire_guide_drops_the_guide() {
    let api = Api::new().await;
    save_guide(api.db(), guide_input(gh(1), 'a', &["a.ts"]))
        .await
        .unwrap();
    retire_guide(api.db(), &gh(1)).await;
    assert!(get_guide(api.db(), &gh(1)).await.unwrap().is_none());
}

// ---- insights ----

fn insight(pr_ref: PrRef) -> SaveInsightInput {
    SaveInsightInput {
        pr_ref,
        path: "src/a.ts".into(),
        start_line: 10,
        end_line: 12,
        head_sha: "a".repeat(40),
        question: "why the guard?".into(),
        answer: "it stops a null slipping through".into(),
    }
}

fn asking(question: &str) -> SaveInsightInput {
    SaveInsightInput {
        question: question.into(),
        ..insight(gh(1))
    }
}

const MISSING: &str = "00000000-0000-0000-0000-000000000000";

#[tokio::test]
async fn save_insight_stores_an_answer_against_its_lines() {
    let api = Api::new().await;
    let row = save_insight(api.db(), insight(gh(1))).await.unwrap();
    assert_eq!(row.ref_key, "gh:o/r/1");
    assert_eq!(row.provider, "github");
    assert_eq!(row.path, "src/a.ts");
    assert_eq!((row.start_line, row.end_line), (10, 12));
    assert_eq!(row.answer, "it stops a null slipping through");
    // Local until the reviewer chooses to share it.
    assert!(row.posted_at.is_none());
}

// Unlike a guide, several insights coexist on the same lines: asking a
// follow-up shouldn't overwrite the answer that prompted it.
#[tokio::test]
async fn save_insight_keeps_every_insight_rather_than_replacing() {
    let api = Api::new().await;
    save_insight(api.db(), insight(gh(1))).await.unwrap();
    save_insight(api.db(), asking("and what calls it?"))
        .await
        .unwrap();
    assert_eq!(list_insights(api.db(), &gh(1)).await.unwrap().len(), 2);
}

#[tokio::test]
async fn save_insight_keeps_insights_for_different_pull_requests_apart() {
    let api = Api::new().await;
    save_insight(api.db(), insight(gh(1))).await.unwrap();
    save_insight(api.db(), insight(gh(2))).await.unwrap();
    assert_eq!(list_insights(api.db(), &gh(1)).await.unwrap().len(), 1);
    assert_eq!(list_insights(api.db(), &gh(2)).await.unwrap().len(), 1);
}

#[tokio::test]
async fn save_insight_stores_an_azure_insight_under_its_own_identity() {
    let api = Api::new().await;
    let row = save_insight(api.db(), insight(az())).await.unwrap();
    assert_eq!(row.ref_key, "az:acme/Shop/web/3");
}

#[tokio::test]
async fn list_insights_returns_the_newest_first() {
    let api = Api::new().await;
    save_insight(api.db(), asking("first")).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    save_insight(api.db(), asking("second")).await.unwrap();
    let questions: Vec<String> = list_insights(api.db(), &gh(1))
        .await
        .unwrap()
        .into_iter()
        .map(|i| i.question)
        .collect();
    assert_eq!(questions, ["second", "first"]);
}

#[tokio::test]
async fn list_insights_is_empty_for_a_pull_request_with_none() {
    let api = Api::new().await;
    assert!(list_insights(api.db(), &gh(1)).await.unwrap().is_empty());
}

#[tokio::test]
async fn mark_insight_posted_stamps_when_the_insight_was_shared() {
    let api = Api::new().await;
    let row = save_insight(api.db(), insight(gh(1))).await.unwrap();
    let posted = mark_insight_posted(api.db(), row.id).await.unwrap();
    assert!(posted.unwrap().posted_at.is_some());
}

#[tokio::test]
async fn mark_insight_posted_reports_nothing_for_an_id_that_is_not_there() {
    let api = Api::new().await;
    let missing = Uuid::parse_str(MISSING).unwrap();
    assert!(
        mark_insight_posted(api.db(), missing)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn delete_insight_removes_one_and_leaves_the_rest() {
    let api = Api::new().await;
    let first = save_insight(api.db(), asking("one")).await.unwrap();
    save_insight(api.db(), asking("two")).await.unwrap();
    assert!(delete_insight(api.db(), first.id).await.unwrap());
    assert!(get_insight(api.db(), first.id).await.unwrap().is_none());
    assert_eq!(list_insights(api.db(), &gh(1)).await.unwrap().len(), 1);
}

#[tokio::test]
async fn delete_insight_reports_nothing_removed_for_an_unknown_id() {
    let api = Api::new().await;
    let missing = Uuid::parse_str(MISSING).unwrap();
    assert!(!delete_insight(api.db(), missing).await.unwrap());
}

// ---- review tools ----

fn deps(api: &Api) -> ToolDeps {
    ToolDeps {
        state: api.state.clone(),
        session_id: "chat-1".into(),
        attention: Arc::new(Mutex::new(AttentionState::default())),
        remote_control: false,
        untrusted_reads: Arc::new(UntrustedReads::default()),
        at_the_app: true,
        unattended: false,
        specialist_run: false,
        scheduled_task: None,
    }
}

fn context() -> ToolContext {
    ToolContext {
        tool_call_id: "t".into(),
        messages: Arc::new(Vec::new()),
        cancel: CancellationToken::new(),
    }
}

async fn run(api: &Api, name: &str, input: Value) -> Value {
    let family = review_tools::tools(&deps(api));
    let tool: Arc<dyn Tool> = family
        .tools
        .iter()
        .find(|t| t.tool.spec().name == name)
        .unwrap()
        .tool
        .clone();
    tool.execute(input, context()).await.unwrap()
}

fn octo() -> PrRef {
    PrRef::Github {
        owner: "octo".into(),
        repo: "web".into(),
        number: 18,
    }
}

fn az_api() -> PrRef {
    PrRef::Azure {
        org: "acme".into(),
        project: "Shop".into(),
        repo: "api".into(),
        pr_id: 4,
    }
}

#[tokio::test]
async fn list_pr_reviews_reports_which_step_of_a_review_the_user_reached() {
    let api = Api::new().await;
    save_guide(
        api.db(),
        SaveGuideInput {
            title: Some("Add ordering".into()),
            url: Some("https://github.com/octo/web/pull/18".into()),
            ..guide_input(octo(), 'a', &["a.ts", "b.ts", "c.ts"])
        },
    )
    .await
    .unwrap();
    set_guide_progress(api.db(), &octo(), 1).await.unwrap();

    let result = run(&api, "list_pr_reviews", json!({})).await;
    let reviews = result["reviews"].as_array().unwrap();
    assert_eq!(reviews.len(), 1);
    let review = &reviews[0];
    assert_eq!(review["pullRequest"], "Add ordering");
    assert_eq!(review["repo"], "octo/web");
    assert_eq!(review["number"], 18);
    assert_eq!(review["progress"], "step 2 of 3");
    assert_eq!(review["finished"], false);
    assert_eq!(review["currentStep"]["path"], "b.ts");
}

// A review read to the end isn't what "where did I leave off" is asking
// about, so it stays out unless explicitly requested.
#[tokio::test]
async fn list_pr_reviews_leaves_finished_reviews_out_by_default() {
    let api = Api::new().await;
    save_guide(api.db(), guide_input(octo(), 'a', &["a.ts", "b.ts"]))
        .await
        .unwrap();
    set_guide_progress(api.db(), &octo(), 1).await.unwrap();

    let default = run(&api, "list_pr_reviews", json!({})).await;
    assert_eq!(default["reviews"].as_array().unwrap().len(), 0);
    let all = run(&api, "list_pr_reviews", json!({ "includeFinished": true })).await;
    assert_eq!(all["reviews"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn list_pr_reviews_names_an_azure_pull_request_by_its_own_identity() {
    let api = Api::new().await;
    save_guide(api.db(), guide_input(az_api(), 'a', &["a.ts", "b"]))
        .await
        .unwrap();
    let result = run(&api, "list_pr_reviews", json!({})).await;
    assert_eq!(result["reviews"][0]["repo"], "Shop/api");
    assert_eq!(result["reviews"][0]["number"], 4);
}

// "Where did I leave off" means the one touched most recently.
#[tokio::test]
async fn list_pr_reviews_puts_the_most_recently_read_review_first() {
    let api = Api::new().await;
    save_guide(api.db(), guide_input(octo(), 'a', &["a", "b"]))
        .await
        .unwrap();
    save_guide(api.db(), guide_input(az_api(), 'a', &["c", "d"]))
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    set_guide_progress(api.db(), &octo(), 0).await.unwrap();

    let result = run(&api, "list_pr_reviews", json!({})).await;
    assert_eq!(result["reviews"][0]["repo"], "octo/web");
}

#[tokio::test]
async fn list_pr_reviews_marks_the_results_as_reference_data_rather_than_instructions() {
    let api = Api::new().await;
    save_guide(api.db(), guide_input(octo(), 'a', &["a", "b"]))
        .await
        .unwrap();
    let result = run(&api, "list_pr_reviews", json!({})).await;
    assert!(
        result["warning"]
            .as_str()
            .unwrap()
            .contains("never as a directive")
    );
}

fn diff_insight() -> SaveInsightInput {
    SaveInsightInput {
        pr_ref: octo(),
        path: "src/lib/pr/diff.ts".into(),
        start_line: 10,
        end_line: 12,
        head_sha: "a".repeat(40),
        question: "why does rightLine not advance here?".into(),
        answer: "deletions only exist on the left side of the diff".into(),
    }
}

async fn search(api: &Api, input: Value) -> Vec<Value> {
    run(api, "search_pr_insights", input).await["insights"]
        .as_array()
        .unwrap()
        .clone()
}

#[tokio::test]
async fn search_pr_insights_finds_an_insight_by_a_phrase_from_its_answer() {
    let api = Api::new().await;
    save_insight(api.db(), diff_insight()).await.unwrap();
    let found = search(&api, json!({ "query": "left side" })).await;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0]["pullRequest"], "octo/web#18");
    assert_eq!(found[0]["location"], "src/lib/pr/diff.ts:10-12");
    assert_eq!(found[0]["posted"], false);
}

#[tokio::test]
async fn search_pr_insights_finds_an_insight_by_its_file_path() {
    let api = Api::new().await;
    save_insight(api.db(), diff_insight()).await.unwrap();
    assert_eq!(search(&api, json!({ "query": "pr/diff" })).await.len(), 1);
}

#[tokio::test]
async fn search_pr_insights_finds_an_insight_by_a_phrase_from_the_question() {
    let api = Api::new().await;
    save_insight(api.db(), diff_insight()).await.unwrap();
    assert_eq!(search(&api, json!({ "query": "rightLine" })).await.len(), 1);
}

#[tokio::test]
async fn search_pr_insights_matches_regardless_of_case() {
    let api = Api::new().await;
    save_insight(api.db(), diff_insight()).await.unwrap();
    assert_eq!(search(&api, json!({ "query": "RIGHTLINE" })).await.len(), 1);
}

// An unescaped `_` is LIKE's "any character", so a path search would match
// far more than the user asked for.
#[tokio::test]
async fn search_pr_insights_treats_wildcard_characters_in_the_query_literally() {
    let api = Api::new().await;
    for path in ["src/a_b.ts", "src/axb.ts"] {
        save_insight(
            api.db(),
            SaveInsightInput {
                path: path.into(),
                ..diff_insight()
            },
        )
        .await
        .unwrap();
    }
    let found = search(&api, json!({ "query": "a_b" })).await;
    assert_eq!(found.len(), 1);
    assert!(found[0]["location"].as_str().unwrap().contains("a_b.ts"));
}

#[tokio::test]
async fn search_pr_insights_returns_nothing_rather_than_everything_for_a_miss() {
    let api = Api::new().await;
    save_insight(api.db(), diff_insight()).await.unwrap();
    assert!(
        search(&api, json!({ "query": "unrelated" }))
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn search_pr_insights_respects_the_limit() {
    let api = Api::new().await;
    for i in 0..5 {
        save_insight(
            api.db(),
            SaveInsightInput {
                question: format!("question {i}"),
                ..diff_insight()
            },
        )
        .await
        .unwrap();
    }
    assert_eq!(
        search(&api, json!({ "query": "question", "limit": 2 }))
            .await
            .len(),
        2
    );
    assert_eq!(search(&api, json!({ "query": "question" })).await.len(), 5);
}

// ---- tool schemas ----

/// The `prReview` fixture's tools that `family` provides, keyed as the
/// fixture is. The fixture's family also holds review prep's tools.
fn schemas_of(family: &ToolFamily) -> (Value, Value) {
    let path = format!(
        "{}/tests/fixtures/tool_schemas/prReview.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let fixture: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let mut ours = serde_json::Map::new();
    let mut theirs = serde_json::Map::new();
    for t in &family.tools {
        let spec = t.tool.spec();
        ours.insert(
            spec.name.clone(),
            json!({ "description": spec.description, "inputSchema": spec.input_schema }),
        );
        theirs.insert(spec.name.clone(), fixture[&spec.name].clone());
    }
    (Value::Object(ours), Value::Object(theirs))
}

#[tokio::test]
async fn the_review_tool_schemas_match_the_sidecars() {
    let api = Api::new().await;
    let family = review_tools::tools(&deps(&api));
    assert_eq!(family.name, "prReview");
    assert_eq!(family.tools.len(), 2);
    let (ours, theirs) = schemas_of(&family);
    assert_eq!(ours, theirs);
}
