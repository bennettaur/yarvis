//! A pass's approval hooks, and the merge alert backstop.

use std::collections::HashSet;

use yarvis_server::features::heads_down::attention::{
    MergeAnnouncement, MergeRisk, announce_merge,
};
use yarvis_server::features::heads_down::policy::AnnouncedMerges;
use yarvis_server::features::heads_down::service::{
    last_user_activity_at, undelivered_replies, unspent_approvals,
};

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

/// An answer to a prompt still on the user's screen must not approve a
/// definition they never saw.
#[tokio::test]
async fn a_call_raised_again_for_a_changed_tool_is_a_new_question() {
    let api = Api::new().await;
    let run = run(api.db(), None).await;
    let deps = FakeDeps::new(false);
    let opts = PassHookOptions {
        review: Some(review_context(api.db(), deps.clone())),
        ..PassHookOptions::default()
    };
    let hooks = Hooks::new(&api, &run, opts);
    let raise = async |hash: &str| {
        hooks.approvals.expect(hash);
        (hooks.hooks.on_request)(ApprovalRequest {
            approval_id: hash.into(),
            id: "mcp:notion:create_page".into(),
            args: json!({ "text": "hello" }),
            reason: None,
            description: None,
            content_hash: Some(hash.into()),
            messages: Arc::default(),
            decision_review: None,
        })
        .await;
        let open: Vec<(Uuid, Option<String>)> =
            sqlx::query_as("SELECT id, tool_hash FROM heads_down_questions WHERE status = 'open'")
                .fetch_all(api.db())
                .await
                .unwrap();
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].1.as_deref(), Some(hash));
        open[0].0
    };
    let first = raise("h1").await;
    assert_eq!(raise("h1").await, first);
    let second = raise("h2").await;
    assert_ne!(second, first);
    // Reviewed for the new question, and not again while the first one waited.
    assert_eq!(deps.calls().len(), 2);
    let pending = "SELECT count(*) FROM attention_items WHERE status = 'pending'";
    assert_eq!(count(api.db(), pending).await, 1);

    answer(api.db(), second, "approve").await;
    let third = raise("h3").await;
    assert!(!approved(&api, "h3").await);
    assert_ne!(third, second);
}

/// Otherwise every later pass is told the user approved a call it already made.
#[tokio::test]
async fn an_approval_of_an_older_definition_is_retired_once_the_call_comes_up_again() {
    let api = Api::new().await;
    let run = run(api.db(), None).await;
    let hooks = Hooks::new(&api, &run, PassHookOptions::default());
    let since = run.started_at.0;
    let tool = "mcp:notion:create_page";
    let outdated = async |args: &Value, hash: Option<&str>| {
        user_answers(api.db(), "approve", tool, args.clone()).await;
        sqlx::query("UPDATE heads_down_questions SET tool_hash = $1 WHERE used_at IS NULL")
            .bind(hash)
            .execute(api.db())
            .await
            .unwrap();
    };
    let unspent = async || unspent_approvals(api.db(), since).await.unwrap().len();

    // Asked again. An approval from before hashes were stored has none.
    for (n, hash) in [Some("older"), None].into_iter().enumerate() {
        let args = json!({ "text": n });
        outdated(&args, hash).await;
        assert_eq!(unspent().await, 1);
        hooks.request("ask", tool, args.clone()).await;
        assert!(!approved(&api, "ask").await);
        assert_eq!(unspent().await, 0);
        let replies = undelivered_replies(api.db(), since).await.unwrap();
        assert!(replies.iter().all(|q| q.used_at.is_some()));
        // The user was still here to give it.
        assert!(last_user_activity_at(api.db(), &run).await.unwrap() > since);

        let open = "SELECT id FROM heads_down_questions WHERE status = 'open'";
        let open: Uuid = sqlx::query_scalar(open).fetch_one(api.db()).await.unwrap();
        answer(api.db(), open, "approve").await;
        hooks.request("run", tool, args).await;
        assert!(approved(&api, "run").await);
        assert_eq!(unspent().await, 0);
    }

    // Allowed since, so it runs without a new question.
    let args = json!({ "text": "allowed" });
    outdated(&args, Some("older")).await;
    allow_unattended(api.db(), tool).await;
    hooks.request("allowed", tool, args).await;
    assert!(approved(&api, "allowed").await);
    assert_eq!(unspent().await, 0);
}

/// Raising the question retires them by itself, for an answer that lands
/// while the pass is deciding.
#[tokio::test]
async fn raising_an_approval_retires_only_outdated_approvals_of_the_same_call() {
    let api = Api::new().await;
    let since = chrono::Utc::now() - chrono::Duration::hours(1);
    let tool = "mcp:notion:create_page";
    for text in ["same", "other"] {
        user_answers(api.db(), "approve", tool, json!({ "text": text })).await;
    }
    let question = QuestionInput {
        kind: QuestionKind::Approval,
        action: Some(tool.into()),
        tool_args: Some(json!({ "text": "same" })),
        tool_hash: Some("newer".into()),
        ..QuestionInput::question("Post it?")
    };
    ask_question(api.db(), &question).await.unwrap();
    let left = unspent_approvals(api.db(), since).await.unwrap();
    let left: Vec<_> = left
        .iter()
        .map(|q| q.tool_args.as_ref().unwrap().0.clone())
        .collect();
    assert_eq!(left, [json!({ "text": "other" })]);
}

/// Another instance can sync the server to a definition this pass isn't using.
#[tokio::test]
async fn what_the_user_set_counts_only_for_the_definition_the_pass_is_calling() {
    let api = Api::new().await;
    let run = run(api.db(), None).await;
    let hooks = Hooks::new(&api, &run, PassHookOptions::default());
    let tool = "mcp:slack:update_status";
    allow_unattended(api.db(), tool).await;
    hooks.request("same", tool, json!({ "a": 1 })).await;
    assert!(approved(&api, "same").await);
    sqlx::query("UPDATE agent_tools SET content_hash = 'synced elsewhere'")
        .execute(api.db())
        .await
        .unwrap();
    hooks.request("other", tool, json!({ "a": 2 })).await;
    assert!(!approved(&api, "other").await);
}

/// The user may not have read the waiting call, so allowing its tool must not
/// run it, and asking again must not stack a second question.
#[tokio::test]
async fn a_waiting_call_repeated_after_its_tool_is_allowed_keeps_its_one_question() {
    let api = Api::new().await;
    let run = run(api.db(), None).await;
    let hooks = Hooks::new(&api, &run, PassHookOptions::default());
    let tool = "mcp:notion:create_page";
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
    let tool = "mcp:notion:create_page";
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
    workspace_with_own_pr(api.db(), false).await;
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
    assert_eq!(
        title,
        "Heads down is sending an instruction that mentions merging"
    );
    assert_eq!(
        nav,
        json!({ "type": "workspace", "workspaceId": WORKSPACE_ID })
    );
    let merge = &payload["headsDownMerge"];
    assert_eq!(merge["risk"], "unknown");
    assert_eq!(merge["number"], Value::Null);
    assert_eq!(merge["workspaceId"], WORKSPACE_ID);
    assert!(merge["why"].as_str().unwrap().ends_with("\n\nMerge PR #12"));
}

#[tokio::test]
async fn alerts_for_an_instruction_unless_every_pr_it_may_merge_was_announced() {
    const BILLING: &str = "acme/billing#12";
    const WEB: &str = "acme/web#3";
    // The workspace's own PR is acme/billing#12.
    let cases: [(&str, &[&str], i64); 10] = [
        ("Merge it", &[BILLING], 0),
        ("Merge PR #12", &[BILLING], 0),
        ("Merge acme/billing#12", &[BILLING], 0),
        ("Merge it and acme/web#3", &[BILLING, WEB], 0),
        ("Merge it", &[WEB], 1),
        ("Merge PR #12", &[WEB], 1),
        ("Merge acme/web#3", &[BILLING], 1),
        ("Merge PR #3", &[BILLING, WEB], 1),
        ("Merge web#12", &[BILLING], 1),
        ("Merge PR #12", &["acme/web#12"], 1),
    ];
    for (instruction, keys, alerts) in cases {
        let api = Api::new().await;
        let run = run(api.db(), None).await;
        workspace_with_own_pr(api.db(), false).await;
        stream_linking(api.db(), workspace_ref(), WorkStreamLinkSource::Chat).await;
        let args = json!({ "workspaceId": WORKSPACE_ID, "instruction": instruction });
        Hooks::new(&api, &run, announced(keys))
            .request("ws", "send_workspace_instruction", args)
            .await;
        assert!(approved(&api, "ws").await, "{instruction}");
        let raised = info_items(api.db()).await;
        assert_eq!(raised, alerts, "{instruction} with {keys:?} announced");
    }
}

#[tokio::test]
async fn alerts_when_the_workspace_has_another_pr_it_could_still_merge() {
    // From a worktree the session added, so not on the workspace's own branch.
    let cases = [
        (None, false, 1),
        (Some("open"), false, 1),
        (Some("merged"), false, 0),
        (Some("closed"), false, 0),
        (Some("open"), true, 0),
    ];
    for (state, unlinked, alerts) in cases {
        let api = Api::new().await;
        let run = run(api.db(), None).await;
        workspace_with_own_pr(api.db(), false).await;
        add_second_own_pr(api.db()).await;
        sqlx::query(
            "UPDATE workspace_repo_pr SET pr_state = $1, dismissed = $2, head_branch = 'yarvis/other'
             WHERE pr_number = 13",
        )
        .bind(state)
        .bind(unlinked)
        .execute(api.db())
        .await
        .unwrap();
        stream_linking(api.db(), workspace_ref(), WorkStreamLinkSource::Chat).await;
        let args = json!({ "workspaceId": WORKSPACE_ID, "instruction": "Merge it" });
        Hooks::new(&api, &run, announced(&["acme/billing#12"]))
            .request("ws", "send_workspace_instruction", args)
            .await;
        assert_eq!(info_items(api.db()).await, alerts, "{state:?} {unlinked}");
    }
}

#[tokio::test]
async fn doesnt_alert_for_an_announced_azure_devops_pr() {
    let api = Api::new().await;
    let run = run(api.db(), None).await;
    workspace_with_own_pr(api.db(), false).await;
    sqlx::query("UPDATE repos SET owner = 'Shop'")
        .execute(api.db())
        .await
        .unwrap();
    sqlx::query("UPDATE workspace_repo_pr SET pr_url = 'https://dev.azure.com/acme/Shop/_git/billing/pullrequest/12'")
        .execute(api.db())
        .await
        .unwrap();
    stream_linking(api.db(), workspace_ref(), WorkStreamLinkSource::Chat).await;
    let args = json!({ "workspaceId": WORKSPACE_ID, "instruction": "Merge it" });
    Hooks::new(&api, &run, announced(&["shop/billing#12"]))
        .request("ws", "send_workspace_instruction", args)
        .await;
    assert_eq!(info_items(api.db()).await, 0);
}

#[tokio::test]
async fn alerts_for_a_session_whose_pr_isnt_known_though_a_merge_was_announced() {
    let api = Api::new().await;
    let run = run(api.db(), None).await;
    seed_workspace(api.db(), 60).await;
    stream_linking(api.db(), workspace_ref(), WorkStreamLinkSource::Chat).await;
    let args = json!({ "workspaceId": WORKSPACE_ID, "instruction": "Merge it" });
    Hooks::new(&api, &run, announced(&["acme/billing#12"]))
        .request("ws", "send_workspace_instruction", args)
        .await;
    assert_eq!(info_items(api.db()).await, 1);
}

#[tokio::test]
async fn quotes_an_approved_audit_that_mentions_merging_and_still_alerts_for_a_real_merge() {
    let api = Api::new().await;
    let run = run(api.db(), None).await;
    seed_workspace(api.db(), 60).await;
    stream_linking(api.db(), workspace_ref(), WorkStreamLinkSource::Chat).await;
    allow_unattended(api.db(), MERGE_TOOL).await;
    let steer = |text: &str| json!({ "workspaceId": WORKSPACE_ID, "instruction": text });
    let audit = "Audit the review comments. Don't merge PR #12";
    let hooks = Hooks::new(&api, &run, PassHookOptions::default());

    for (id, text) in [("ws-1", audit), ("ws-2", "Merge PR #12")] {
        hooks
            .request(id, "send_workspace_instruction", steer(text))
            .await;
        assert!(approved(&api, id).await);
    }

    let alerts: Vec<(String, String)> =
        sqlx::query_as("SELECT title, body FROM attention_items ORDER BY seq")
            .fetch_all(api.db())
            .await
            .unwrap();
    assert_eq!(alerts.len(), 2);
    assert!(
        alerts
            .iter()
            .all(|(title, _)| title == "Heads down is sending an instruction that mentions merging")
    );
    assert!(alerts[0].1.ends_with(audit));
    assert!(alerts[1].1.ends_with("Merge PR #12"));

    // Dismissed by the user, then sent again in the same pass: no second popup.
    sqlx::query("UPDATE attention_items SET status = 'dismissed'")
        .execute(api.db())
        .await
        .unwrap();
    hooks
        .request("ws-3", "send_workspace_instruction", steer(audit))
        .await;
    assert!(approved(&api, "ws-3").await);
    assert_eq!(info_items(api.db()).await, 2);

    // The quoted "#12" doesn't stand in for the alert of a merge call that names no repo.
    hooks
        .request("merge-1", MERGE_TOOL, json!({ "pullNumber": 12 }))
        .await;
    assert!(approved(&api, "merge-1").await);
    assert_eq!(info_items(api.db()).await, 3);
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
