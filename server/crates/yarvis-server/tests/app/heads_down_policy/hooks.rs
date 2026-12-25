//! A pass's approval hooks, and the merge alert backstop.

use std::collections::HashSet;

use yarvis_server::features::heads_down::attention::{
    MergeAnnouncement, MergeRisk, announce_merge,
};
use yarvis_server::features::heads_down::policy::AnnouncedMerges;

use super::*;

const MERGE_TOOL: &str = "mcp:github:merge_pull_request";

fn announced(keys: &[&str]) -> PassHookOptions {
    PassHookOptions {
        announced_merges: AnnouncedMerges::new(Mutex::new(
            keys.iter().map(|k| k.to_string()).collect::<HashSet<_>>(),
        )),
        ..PassHookOptions::default()
    }
}

async fn info_items(db: &PgPool) -> i64 {
    count(
        db,
        "SELECT count(*) FROM attention_items WHERE kind::text = 'info'",
    )
    .await
}

#[tokio::test]
async fn turns_a_call_that_needs_the_user_into_an_approval_question_and_doesnt_run_it() {
    let api = Api::new().await;
    let run = run(api.db(), None).await;
    let hooks = Hooks::new(&api, &run, PassHookOptions::default());
    hooks
        .request(
            "call-1",
            "archive_workspace",
            json!({ "workspaceId": WORKSPACE_ID }),
        )
        .await;

    assert!(!approved(&api, "call-1").await);
    assert_eq!(hooks.changed(), 1);
    let (kind, action, status): (String, String, String) =
        sqlx::query_as("SELECT kind::text, action, status::text FROM heads_down_questions")
            .fetch_one(api.db())
            .await
            .unwrap();
    assert_eq!(
        (kind.as_str(), action.as_str(), status.as_str()),
        ("approval", "archive_workspace", "open")
    );
}

/// The user may not have read the waiting call, so allowing its tool must not
/// run it, and asking again must not stack a second question.
#[tokio::test]
async fn a_waiting_call_repeated_after_its_tool_is_allowed_keeps_its_one_question() {
    let api = Api::new().await;
    let run = run(api.db(), None).await;
    let hooks = Hooks::new(&api, &run, PassHookOptions::default());
    let tool = "mcp:slack:post_message";
    let waiting = json!({ "text": "hello" });
    hooks.request("post-1", tool, waiting.clone()).await;
    assert!(!approved(&api, "post-1").await);

    allow_unattended(api.db(), tool).await;
    hooks.request("post-2", tool, waiting.clone()).await;
    assert!(!approved(&api, "post-2").await);
    hooks
        .request("post-3", tool, json!({ "text": "bye" }))
        .await;
    assert!(approved(&api, "post-3").await);

    let questions: Vec<(Uuid, String)> =
        sqlx::query_as("SELECT id, status::text FROM heads_down_questions")
            .fetch_all(api.db())
            .await
            .unwrap();
    assert_eq!(questions.len(), 1);
    assert_eq!(questions[0].1, "open");
    answer(api.db(), questions[0].0, "approve").await;
    hooks.request("post-4", tool, waiting).await;
    assert!(approved(&api, "post-4").await);
    // Spent, or every later pass would be told to make the call again.
    let unspent = "SELECT count(*) FROM heads_down_questions WHERE used_at IS NULL";
    assert_eq!(count(api.db(), unspent).await, 0);
}

#[tokio::test]
async fn denying_a_waiting_call_holds_though_its_tool_was_allowed() {
    let api = Api::new().await;
    let run = run(api.db(), None).await;
    let hooks = Hooks::new(&api, &run, PassHookOptions::default());
    let tool = "mcp:slack:post_message";
    let waiting = json!({ "text": "hello" });
    hooks.request("post-1", tool, waiting.clone()).await;
    allow_unattended(api.db(), tool).await;
    let id: Uuid = sqlx::query_scalar("SELECT id FROM heads_down_questions")
        .fetch_one(api.db())
        .await
        .unwrap();
    answer(api.db(), id, "deny").await;
    hooks.request("post-2", tool, waiting).await;
    assert!(!approved(&api, "post-2").await);
    hooks
        .request("post-3", tool, json!({ "text": "bye" }))
        .await;
    assert!(approved(&api, "post-3").await);
}

#[tokio::test]
async fn raises_the_merge_alert_for_a_merge_call_the_pass_didnt_announce_once_a_pass() {
    let api = Api::new().await;
    let run = run(api.db(), None).await;
    allow_unattended(api.db(), MERGE_TOOL).await;
    let hooks = Hooks::new(&api, &run, PassHookOptions::default());
    hooks.request("merge-1", MERGE_TOOL, pr_args(12)).await;
    assert!(approved(&api, "merge-1").await);

    let items: Vec<(String, String, Value, Value)> =
        sqlx::query_as("SELECT title, kind::text, nav_target, payload FROM attention_items")
            .fetch_all(api.db())
            .await
            .unwrap();
    assert_eq!(items.len(), 1);
    let (title, kind, nav, payload) = &items[0];
    assert_eq!(title, "Heads down is merging acme/billing#12");
    assert_eq!(kind, "info");
    assert_eq!(
        nav,
        &json!({ "type": "pr", "owner": "acme", "repo": "billing", "number": 12 })
    );
    let merge = &payload["headsDownMerge"];
    assert_eq!(merge["risk"], "unknown");
    assert_eq!(merge["number"], 12);
    assert!(
        merge["why"]
            .as_str()
            .unwrap()
            .contains("Merging with merge_pull_request")
    );

    // Dismissed by the user, then retried in the same pass: no second popup.
    sqlx::query("UPDATE attention_items SET status = 'dismissed'")
        .execute(api.db())
        .await
        .unwrap();
    hooks.request("merge-2", MERGE_TOOL, pr_args(12)).await;
    assert_eq!(
        count(
            api.db(),
            "SELECT count(*) FROM attention_items WHERE status::text = 'pending'"
        )
        .await,
        0
    );
}

#[tokio::test]
async fn doesnt_alert_for_a_merge_the_pass_announced_even_when_the_call_leaves_out_the_repo() {
    let api = Api::new().await;
    let run = run(api.db(), None).await;
    // Not allowed unattended, so it becomes an approval and doesn't run.
    Hooks::new(&api, &run, PassHookOptions::default())
        .request("merge-3", MERGE_TOOL, pr_args(12))
        .await;
    assert_eq!(info_items(api.db()).await, 0);

    allow_unattended(api.db(), MERGE_TOOL).await;
    let hooks = Hooks::new(&api, &run, announced(&["acme/billing#12"]));
    hooks.request("merge-4", MERGE_TOOL, pr_args(12)).await;
    hooks
        .request("merge-5", MERGE_TOOL, json!({ "pullNumber": 12 }))
        .await;
    assert_eq!(info_items(api.db()).await, 0);
}

#[tokio::test]
async fn leaves_an_alert_an_earlier_pass_raised_for_the_pr_as_it_is() {
    let api = Api::new().await;
    let run = run(api.db(), None).await;
    allow_unattended(api.db(), MERGE_TOOL).await;
    announce_merge(
        api.db(),
        &MergeAnnouncement {
            repo: "acme/billing".into(),
            number: Some(12),
            workspace_id: None,
            title: None,
            risk: MergeRisk::High,
            why: "migration".into(),
        },
    )
    .await
    .unwrap();

    Hooks::new(&api, &run, PassHookOptions::default())
        .request("merge-6", MERGE_TOOL, pr_args(12))
        .await;
    let risks: Vec<Value> =
        sqlx::query_scalar("SELECT payload->'headsDownMerge'->'risk' FROM attention_items")
            .fetch_all(api.db())
            .await
            .unwrap();
    assert_eq!(risks, vec![json!("high")]);
}

#[tokio::test]
async fn alerts_for_a_merge_the_user_approved_on_an_earlier_pass() {
    let api = Api::new().await;
    let run = run(api.db(), None).await;
    user_answers(api.db(), "approve", MERGE_TOOL, pr_args(12)).await;

    Hooks::new(&api, &run, PassHookOptions::default())
        .request("merge-7", MERGE_TOOL, pr_args(12))
        .await;
    assert!(approved(&api, "merge-7").await);
    assert_eq!(info_items(api.db()).await, 1);
}

#[tokio::test]
async fn alerts_when_it_tells_a_session_to_merge_without_announcing_a_merge_first() {
    let api = Api::new().await;
    let run = run(api.db(), None).await;
    seed_workspace(api.db(), 60).await;
    stream_linking(api.db(), workspace_ref(), WorkStreamLinkSource::Chat).await;
    let args = json!({ "workspaceId": WORKSPACE_ID, "instruction": "Merge PR #12" });

    Hooks::new(&api, &run, announced(&["acme/billing#12"]))
        .request("ws-1", "send_workspace_instruction", args.clone())
        .await;
    assert_eq!(info_items(api.db()).await, 0);

    Hooks::new(&api, &run, PassHookOptions::default())
        .request("ws-2", "send_workspace_instruction", args)
        .await;
    let (title, nav, payload): (String, Value, Value) =
        sqlx::query_as("SELECT title, nav_target, payload FROM attention_items")
            .fetch_one(api.db())
            .await
            .unwrap();
    assert_eq!(title, "Heads down told a workspace to merge a PR");
    assert_eq!(
        nav,
        json!({ "type": "workspace", "workspaceId": WORKSPACE_ID })
    );
    let merge = &payload["headsDownMerge"];
    assert_eq!(merge["risk"], "unknown");
    assert_eq!(merge["number"], Value::Null);
    assert_eq!(merge["workspaceId"], WORKSPACE_ID);
}

#[tokio::test]
async fn tells_the_model_plainly_when_a_tool_isnt_available_without_filing_a_question() {
    let api = Api::new().await;
    let run = run(api.db(), None).await;
    let answer = Hooks::new(&api, &run, PassHookOptions::default())
        .request("call-2", "record_decision", json!({}))
        .await;

    assert!(answer.denied_message.unwrap().contains("Not available"));
    assert!(!approved(&api, "call-2").await);
    assert_eq!(
        count(api.db(), "SELECT count(*) FROM heads_down_questions").await,
        0
    );
}
