//! The precedent, the review, and auto mode in a pass's hooks.

use yarvis_llm::types::AssistantPart;
use yarvis_server::features::agent_tools::risk::ToolRisk;
use yarvis_server::features::heads_down::auto_approve::{
    AutoApproveCall, LlmReviewDeps, PassReview, review_pass_call, user_approved_before,
};
use yarvis_server::features::heads_down::service::{
    Answerer, add_stream_comment, claim_stream_comments, last_user_activity_at,
    list_auto_approvals, undelivered_replies,
};

use yarvis_server::features::work_streams::service::{
    UpdateOptions, UpdateStreamInput, update_stream,
};
use yarvis_server::features::work_streams::types::{PrProvider, WorkStreamStatus};

use super::*;

const TOOL: &str = "mcp:notion:delete_comment";
/// The definition `user_answers` answers for.
const HASH: Option<&str> = Some("h");

fn args() -> Value {
    json!({ "channel": "#billing-reviews", "text": "Could someone review acme/api#12?" })
}

fn for_pr(n: i64) -> Value {
    json!({ "channel": "#billing-reviews", "text": format!("Please review PR {n}") })
}

/// Three approvals of other calls to the tool: a run of yeses, but no grant for `args` itself.
async fn user_approves_others(db: &PgPool) {
    for n in 1..=3 {
        user_answers(db, "approve", TOOL, for_pr(n)).await;
    }
}

fn call(tool: &str, args: Value) -> AutoApproveCall {
    AutoApproveCall {
        content_hash: HASH.map(String::from),
        ..AutoApproveCall::new(tool, args)
    }
}

async fn review(api: &Api, deps: FakeDeps, tool: &str, args: Value) -> PassReview {
    review_pass_call(&review_context(api.db(), deps), &call(tool, args), true)
        .await
        .unwrap()
}

/// The reason of a call the review lets run without the user.
fn approval_reason(review: PassReview) -> Option<String> {
    review
        .outcome
        .filter(|_| review.approved)
        .map(|outcome| outcome.reason)
}

async fn reason(api: &Api, deps: FakeDeps, tool: &str, args: Value) -> Option<String> {
    approval_reason(review(api, deps, tool, args).await)
}

fn verdict(decision: ReviewDecision, reason: &str) -> Option<ToolReviewOutcome> {
    Some(ToolReviewOutcome {
        decision,
        reason: reason.into(),
    })
}

mod user_approved_before {
    use super::*;

    #[tokio::test]
    async fn counts_the_users_approval_of_the_same_call() {
        let api = Api::new().await;
        user_answers(api.db(), "approve", TOOL, args()).await;
        assert!(
            user_approved_before(api.db(), TOOL, HASH, &args())
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn follows_the_users_latest_answer_to_the_same_call() {
        let api = Api::new().await;
        user_answers(api.db(), "approve", TOOL, args()).await;
        user_answers(api.db(), "deny", TOOL, args()).await;
        assert!(
            !user_approved_before(api.db(), TOOL, HASH, &args())
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn counts_several_approvals_in_a_row_of_other_calls_to_the_tool_and_not_too_few() {
        let api = Api::new().await;
        user_answers(api.db(), "approve", TOOL, for_pr(1)).await;
        user_answers(api.db(), "approve", TOOL, for_pr(2)).await;
        assert!(
            !user_approved_before(api.db(), TOOL, HASH, &args())
                .await
                .unwrap()
        );
        user_answers(api.db(), "approve", TOOL, for_pr(3)).await;
        assert!(
            user_approved_before(api.db(), TOOL, HASH, &args())
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn doesnt_count_a_run_of_approvals_broken_by_a_denial() {
        let api = Api::new().await;
        user_answers(api.db(), "approve", TOOL, for_pr(1)).await;
        user_answers(api.db(), "deny", TOOL, for_pr(2)).await;
        user_answers(api.db(), "approve", TOOL, for_pr(3)).await;
        assert!(
            !user_approved_before(api.db(), TOOL, HASH, &args())
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn doesnt_count_approvals_from_before_the_definition_was_recorded() {
        let api = Api::new().await;
        user_answers(api.db(), "approve", TOOL, args()).await;
        user_approves_others(api.db()).await;
        sqlx::query("UPDATE heads_down_questions SET tool_hash = NULL")
            .execute(api.db())
            .await
            .unwrap();
        let approved = user_approved_before(api.db(), TOOL, HASH, &args()).await;
        assert!(!approved.unwrap());
    }

    /// A denial still counts, so changing the tool can't shake off a no.
    #[tokio::test]
    async fn doesnt_count_approvals_of_another_definition_of_the_tool() {
        let api = Api::new().await;
        user_answers(api.db(), "approve", TOOL, args()).await;
        user_approves_others(api.db()).await;
        let changed = Some("changed");
        let approved = user_approved_before(api.db(), TOOL, changed, &args()).await;
        assert!(!approved.unwrap());

        user_answers(api.db(), "deny", TOOL, args()).await;
        sqlx::query(
            "UPDATE heads_down_questions SET tool_hash = 'changed' WHERE choice = 'approve'",
        )
        .execute(api.db())
        .await
        .unwrap();
        let approved = user_approved_before(api.db(), TOOL, changed, &args()).await;
        assert!(!approved.unwrap());
    }

    #[tokio::test]
    async fn doesnt_count_approvals_of_a_different_tool() {
        let api = Api::new().await;
        for n in 1..=3 {
            user_answers(api.db(), "approve", "mcp:slack:delete_message", for_pr(n)).await;
        }
        assert!(
            !user_approved_before(api.db(), TOOL, HASH, &args())
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn doesnt_count_a_question_a_pass_asked_about_the_tool_only_approvals() {
        let api = Api::new().await;
        for n in 1..=3 {
            let asked = ask_question(
                api.db(),
                &QuestionInput {
                    action: Some(TOOL.into()),
                    options: vec!["approve".into(), "deny".into()],
                    ..QuestionInput::question(format!("Approve posting {n}?"))
                },
            )
            .await
            .unwrap();
            answer(api.db(), asked.id, "approve").await;
        }
        assert!(
            !user_approved_before(api.db(), TOOL, HASH, &args())
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn doesnt_count_a_decision_recorded_in_chat() {
        let api = Api::new().await;
        let decision = json!({
            "situation": approval_situation(TOOL, &args()),
            "question": approval_question(TOOL),
            "choice": "approve",
            "answer": null,
            "action": TOOL,
        });
        for n in 1..=3 {
            sqlx::query(
                "INSERT INTO memories (content, kind, metadata) VALUES ($1, 'decision', $2)",
            )
            .bind(format!("chat decision {n}"))
            .bind(json!({ "decision": decision }))
            .execute(api.db())
            .await
            .unwrap();
        }
        assert!(
            !user_approved_before(api.db(), TOOL, HASH, &args())
                .await
                .unwrap()
        );
    }
}

mod review_pass_call {
    use super::*;

    #[tokio::test]
    async fn approves_an_mcp_call_the_user_approved_before_when_the_decision_model_agrees() {
        let api = Api::new().await;
        user_answers(api.db(), "approve", TOOL, args()).await;
        assert_eq!(
            reason(&api, FakeDeps::new(true), TOOL, args())
                .await
                .as_deref(),
            Some("posts the review request asked for")
        );
    }

    #[tokio::test]
    async fn asks_the_user_when_the_decision_model_doesnt_agree() {
        let api = Api::new().await;
        user_answers(api.db(), "approve", TOOL, args()).await;
        assert_eq!(reason(&api, FakeDeps::new(false), TOOL, args()).await, None);
    }

    #[tokio::test]
    async fn only_shows_an_approval_that_may_not_count() {
        let api = Api::new().await;
        let shown = PassReview {
            approved: false,
            outcome: verdict(
                ReviewDecision::Approve,
                "posts the review request asked for",
            ),
        };
        let without_precedent = review(&api, FakeDeps::new(true), TOOL, args()).await;
        assert_eq!(without_precedent, shown);

        user_answers(api.db(), "approve", TOOL, args()).await;
        let trial = FakeDeps {
            mode: DecisionMode::Trial,
            ..FakeDeps::new(true)
        };
        assert_eq!(review(&api, trial, TOOL, args()).await, shown);

        let nothing_said = PassReviewContext {
            user_request: String::new(),
            ..review_context(api.db(), FakeDeps::new(true))
        };
        for (ctx, may_auto_approve) in [
            (nothing_said, true),
            (review_context(api.db(), FakeDeps::new(true)), false),
        ] {
            let found = super::review_pass_call(&ctx, &call(TOOL, args()), may_auto_approve).await;
            assert_eq!(found.unwrap(), shown);
        }
    }

    #[tokio::test]
    async fn leaves_a_tool_to_the_user_while_a_call_to_it_waits_for_them() {
        let api = Api::new().await;
        user_approves_others(api.db()).await;
        let waiting = ask_question(
            api.db(),
            &QuestionInput {
                kind: QuestionKind::Approval,
                action: Some(TOOL.into()),
                tool_args: Some(args()),
                ..QuestionInput::question(approval_question(TOOL))
            },
        )
        .await
        .unwrap();
        let deps = FakeDeps::new(true);
        // The same call again, and one that words the post differently.
        assert_eq!(reason(&api, deps.clone(), TOOL, args()).await, None);
        assert_eq!(reason(&api, deps.clone(), TOOL, for_pr(12)).await, None);

        answer(api.db(), waiting.id, "approve").await;
        assert!(reason(&api, deps, TOOL, for_pr(12)).await.is_some());
    }

    #[tokio::test]
    async fn never_settles_a_built_in_whose_answer_must_come_from_the_user() {
        let api = Api::new().await;
        let args = json!({ "workspaceId": "w1" });
        user_answers(api.db(), "approve", "archive_workspace", args.clone()).await;
        assert_eq!(
            reason(&api, FakeDeps::new(true), "archive_workspace", args).await,
            None
        );
    }

    #[tokio::test]
    async fn asks_the_user_when_the_decision_model_isnt_usable_without_asking_it() {
        let api = Api::new().await;
        user_answers(api.db(), "approve", TOOL, args()).await;
        let deps = FakeDeps {
            usable: false,
            ..FakeDeps::new(true)
        };
        assert_eq!(reason(&api, deps.clone(), TOOL, args()).await, None);
        assert!(deps.calls().is_empty());
    }

    #[tokio::test]
    async fn does_nothing_while_auto_mode_for_heads_down_is_off() {
        let api = Api::new().await;
        user_answers(api.db(), "approve", TOOL, args()).await;
        let off = FakeDeps {
            mode: DecisionMode::Off,
            ..FakeDeps::new(true)
        };
        assert_eq!(
            review(&api, off.clone(), TOOL, args()).await,
            PassReview::default()
        );
        assert!(off.calls().is_empty());
    }
}

mod stream_comments {
    use super::*;

    const PR_TOOL: &str = "mcp:github:add_pr_comment";

    fn pr_link(number: i64) -> WorkStreamLinkRef {
        WorkStreamLinkRef::Pr {
            provider: PrProvider::Github,
            url: format!("https://github.com/acme/billing/pull/{number}"),
        }
    }

    async fn stream_with_pr(db: &PgPool, number: i64) -> Uuid {
        stream_linking(db, pr_link(number), WorkStreamLinkSource::Chat).await
    }

    /// The answer for a call on PR 12, which the user has approved before.
    async fn pr_call(api: &Api, deps: &FakeDeps) -> Option<String> {
        user_answers(api.db(), "approve", PR_TOOL, pr_args(12)).await;
        reason(api, deps.clone(), PR_TOOL, pr_args(12)).await
    }

    fn objecting() -> FakeDeps {
        FakeDeps {
            comments_object: true,
            ..FakeDeps::new(true)
        }
    }

    #[tokio::test]
    async fn a_yes_never_turns_a_refusal_into_an_approval() {
        let api = Api::new().await;
        let stream = stream_with_pr(api.db(), 12).await;
        add_stream_comment(api.db(), stream, "yes, go ahead")
            .await
            .unwrap();
        let deps = FakeDeps::new(true);
        assert_eq!(reason(&api, deps.clone(), PR_TOOL, pr_args(12)).await, None);

        let deps = FakeDeps::new(false);
        assert_eq!(pr_call(&api, &deps).await, None);
        assert!(deps.checked_comments().is_empty());
    }

    #[tokio::test]
    async fn one_that_objects_stops_a_call_the_review_approved() {
        let api = Api::new().await;
        let stream = stream_with_pr(api.db(), 12).await;
        for body in ["don't post about this", "ask Sam first"] {
            add_stream_comment(api.db(), stream, body).await.unwrap();
        }
        // By the time a pass makes a call, it has read them.
        claim_stream_comments(api.db(), 20).await.unwrap();
        let deps = objecting();
        assert_eq!(pr_call(&api, &deps).await, None);
        // What the user is shown says why, not that the model approves.
        let shown = review(&api, objecting(), PR_TOOL, pr_args(12)).await;
        assert_eq!(
            shown.outcome,
            verdict(
                ReviewDecision::Ask,
                "a comment you left on its work stream may object"
            )
        );
        assert_eq!(
            deps.checked_comments(),
            [["don't post about this", "ask Sam first"]]
        );
        // One that doesn't object leaves the review's approval standing.
        assert!(pr_call(&api, &FakeDeps::new(true)).await.is_some());
    }

    #[tokio::test]
    async fn without_any_nothing_is_checked_and_the_review_decides() {
        let api = Api::new().await;
        stream_with_pr(api.db(), 12).await;
        let deps = objecting();
        assert!(pr_call(&api, &deps).await.is_some());
        user_approves_others(api.db()).await;
        assert!(reason(&api, deps.clone(), TOOL, args()).await.is_some());
        assert!(deps.checked_comments().is_empty());
    }

    #[tokio::test]
    async fn one_on_another_stream_doesnt_hold_a_call_whose_stream_is_known() {
        let api = Api::new().await;
        stream_with_pr(api.db(), 12).await;
        let other = stream_with_pr(api.db(), 13).await;
        add_stream_comment(api.db(), other, "don't post about this")
            .await
            .unwrap();
        let deps = objecting();
        assert!(pr_call(&api, &deps).await.is_some());
        assert!(deps.checked_comments().is_empty());
    }

    #[tokio::test]
    async fn any_on_a_live_stream_leaves_a_call_of_unknown_stream_to_the_user() {
        let api = Api::new().await;
        let db = api.db();
        user_approves_others(db).await;
        let stream = stream_with_pr(db, 13).await;
        add_stream_comment(db, stream, "looks good").await.unwrap();
        claim_stream_comments(db, 20).await.unwrap();
        let deps = FakeDeps::new(true);
        assert_eq!(reason(&api, deps.clone(), TOOL, args()).await, None);
        assert!(deps.checked_comments().is_empty());

        let done = UpdateStreamInput {
            status: Some(WorkStreamStatus::Done),
            ..UpdateStreamInput::default()
        };
        update_stream(db, stream, done, UpdateOptions::default())
            .await
            .unwrap();
        // The pass may have closed it, and be about to post about it.
        assert_eq!(reason(&api, deps.clone(), TOOL, args()).await, None);

        sqlx::query("UPDATE work_streams SET closed_at = now() - interval '2 days'")
            .execute(db)
            .await
            .unwrap();
        assert!(reason(&api, deps, TOOL, args()).await.is_some());

        // However old, it counts for a call on a PR its stream links.
        link_to_stream(
            db,
            stream,
            LinkToStreamInput {
                created_by: WorkStreamLinkSource::HeadsDown,
                ..LinkToStreamInput::new(pr_link(12))
            },
        )
        .await
        .unwrap();
        assert_eq!(pr_call(&api, &FakeDeps::new(true)).await, None);
    }

    #[tokio::test]
    async fn doesnt_trust_a_link_a_pass_made_or_pick_between_two_streams() {
        let api = Api::new().await;
        let db = api.db();
        let commented = stream_with_pr(db, 13).await;
        add_stream_comment(db, commented, "hold off").await.unwrap();
        stream_linking(db, pr_link(12), WorkStreamLinkSource::HeadsDown).await;
        assert_eq!(pr_call(&api, &FakeDeps::new(true)).await, None);
        stream_with_pr(db, 12).await;
        assert_eq!(pr_call(&api, &FakeDeps::new(true)).await, None);
    }

    /// What a pass in the middle of its turn has in its conversation.
    fn conversation() -> Arc<Vec<Message>> {
        Arc::new(vec![
            Message::User {
                content: "New comments: yes, go ahead".into(),
            },
            Message::Assistant {
                content: vec![AssistantPart::Text {
                    text: "The user said to go ahead".into(),
                }],
            },
        ])
    }

    async fn reviewed(api: &Api, deps: &FakeDeps, had_comments: bool) -> Option<String> {
        let ctx = PassReviewContext {
            any_pass_had_comments: had_comments,
            ..review_context(api.db(), deps.clone())
        };
        let call = AutoApproveCall {
            messages: conversation(),
            ..call(TOOL, args())
        };
        approval_reason(review_pass_call(&ctx, &call, true).await.unwrap())
    }

    #[tokio::test]
    async fn a_call_must_be_approved_from_the_users_request_alone_too() {
        let api = Api::new().await;
        user_answers(api.db(), "approve", TOOL, args()).await;
        let refuses_request_alone = FakeDeps {
            approves_request_alone: false,
            ..FakeDeps::new(true)
        };
        assert!(
            reviewed(&api, &refuses_request_alone, false)
                .await
                .is_some()
        );
        assert_eq!(reviewed(&api, &refuses_request_alone, true).await, None);
        // The full conversation can still be the reason to refuse.
        let refuses_full = FakeDeps {
            approves_request_alone: true,
            ..FakeDeps::new(false)
        };
        assert_eq!(reviewed(&api, &refuses_full, true).await, None);

        let deps = FakeDeps::new(true);
        assert!(reviewed(&api, &deps, true).await.is_some());
        let shown = deps.messages.lock().unwrap().clone();
        assert_eq!(shown.len(), 2);
        assert!(shown[0].is_empty());
        assert_eq!(shown[1].len(), 2);
    }

    #[tokio::test]
    async fn a_second_pr_in_the_arguments_makes_the_stream_unknown() {
        let api = Api::new().await;
        let db = api.db();
        let commented = stream_with_pr(db, 12).await;
        stream_with_pr(db, 13).await;
        add_stream_comment(db, commented, "don't post about this")
            .await
            .unwrap();
        let on = |extra: Value| {
            let mut args = pr_args(13);
            args.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            args
        };
        let calls = [
            (PR_TOOL, on(json!({ "body": "Ready" })), true),
            (PR_TOOL, on(json!({ "issue_number": 12 })), false),
            (PR_TOOL, on(json!({ "to": { "pull_number": 12 } })), false),
            (PR_TOOL, on(json!({ "pullRequestId": "PR_kwDO" })), false),
            (PR_TOOL, on(json!({ "body": "PR 12 shipped" })), false),
            (
                PR_TOOL,
                on(json!({ "url": "https://github.com/acme/billing/pull/12" })),
                false,
            ),
            (PR_TOOL, on(json!({ "repository": "acme/web" })), false),
            (TOOL, on(json!({ "text": "Ready" })), false),
        ];
        for (tool, args, approved) in calls {
            user_answers(db, "approve", tool, args.clone()).await;
            let found = reason(&api, FakeDeps::new(true), tool, args.clone()).await;
            assert_eq!(found.is_some(), approved, "{tool} {args}");
        }
    }

    #[tokio::test]
    async fn one_on_a_stream_linked_only_to_the_prs_workspace_makes_it_unknown() {
        let api = Api::new().await;
        let db = api.db();
        stream_with_pr(db, 12).await;
        seed_workspace(db, 0).await;
        sqlx::query(
            "WITH repo AS (
                 INSERT INTO repos (name, owner, repo, clone_url, primary_clone_path)
                 VALUES ('billing', 'acme', 'billing', 'x', '/tmp/billing') RETURNING id),
             linked AS (
                 INSERT INTO workspace_repos (workspace_id, repo_id, branch, base_branch, worktree_path)
                 SELECT $1, id, 'b', 'main', '/tmp/ws' FROM repo RETURNING id)
             INSERT INTO workspace_repo_pr (workspace_repo_id, pr_number, pr_url)
             SELECT id, 12, 'https://github.com/Acme/billing/pull/12' FROM linked",
        )
        .bind(workspace_id())
        .execute(db)
        .await
        .unwrap();
        let other = stream_linking(db, workspace_ref(), WorkStreamLinkSource::Chat).await;
        assert!(pr_call(&api, &FakeDeps::new(true)).await.is_some());
        add_stream_comment(db, other, "hold off").await.unwrap();
        assert_eq!(pr_call(&api, &FakeDeps::new(true)).await, None);
    }

    #[tokio::test]
    async fn a_check_that_cant_reach_the_model_objects() {
        let api = Api::new().await;
        let selection = ModelSelection {
            provider: "custom:gone".into(),
            model: "none".into(),
            effort: None,
        };
        let call = ReviewCall {
            id: TOOL.into(),
            description: None,
            args: args(),
            reason: None,
            messages: Arc::default(),
        };
        let objects = LlmReviewDeps(api.state.clone())
            .comments_object(
                &selection,
                &call,
                &["looks good".into()],
                CancellationToken::new(),
            )
            .await;
        assert!(objects);
    }
}

mod in_a_pass {
    use super::*;

    fn with_review(api: &Api, deps: FakeDeps) -> PassHookOptions {
        PassHookOptions {
            review: Some(review_context(api.db(), deps)),
            ..PassHookOptions::default()
        }
    }

    /// The user said the tool is no riskier than a write, so it may be reviewed.
    async fn rate_write(db: &PgPool, tool: &str) {
        list_tool(db, tool, false, Some(ToolRisk::Write)).await;
    }

    #[tokio::test]
    async fn never_approves_a_high_risk_tool_however_often_the_user_approved_it() {
        let api = Api::new().await;
        let run = run(api.db(), Some("Ship the billing PR")).await;
        user_approves_others(api.db()).await;
        let deps = FakeDeps::new(true);
        let hooks = Hooks::new(&api, &run, with_review(&api, deps.clone()));

        // Not in the registry, so nothing says it isn't high risk.
        hooks.request("high-1", TOOL, args()).await;
        assert!(!approved(&api, "high-1").await);
        // Only suggested, then confirmed by the user.
        for (i, rating) in [None, Some(ToolRisk::High)].into_iter().enumerate() {
            list_tool(api.db(), TOOL, true, rating).await;
            let id = format!("high-listed-{i}");
            hooks.request(&id, TOOL, for_pr(10 + i as i64)).await;
            assert!(!approved(&api, &id).await, "{rating:?}");
        }
        assert!(list_auto_approvals(api.db(), 10).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn neither_approves_nor_queues_a_call_when_the_pass_is_stopped_during_the_review() {
        let api = Api::new().await;
        let run = run(api.db(), Some("Ship the billing PR")).await;
        rate_write(api.db(), TOOL).await;
        user_approves_others(api.db()).await;
        for approves in [true, false] {
            let deps = FakeDeps {
                stops_the_pass: true,
                ..FakeDeps::new(approves)
            };
            let hooks = Hooks::new(&api, &run, with_review(&api, deps));
            let id = format!("stopped-{approves}");
            hooks.request(&id, TOOL, args()).await;
            assert!(!approved(&api, &id).await);
        }
        let open = "SELECT count(*) FROM heads_down_questions WHERE status = 'open'";
        assert_eq!(count(api.db(), open).await, 0);
        assert!(list_auto_approvals(api.db(), 10).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn keeps_the_verdict_with_a_question_and_reviews_a_waiting_call_once() {
        let api = Api::new().await;
        let run = run(api.db(), Some("Ship the billing PR")).await;
        let deps = FakeDeps {
            mode: DecisionMode::Trial,
            ..FakeDeps::new(true)
        };
        let hooks = Hooks::new(&api, &run, with_review(&api, deps.clone()));
        let builtin = "archive_workspace";
        for id in ["first", "again"] {
            hooks
                .request(id, builtin, json!({ "workspaceId": "w1" }))
                .await;
            assert!(!approved(&api, id).await);
        }
        assert_eq!(deps.calls(), [builtin]);

        let (_, questions) = api.get("/api/heads-down/questions").await;
        assert_eq!(questions.as_array().unwrap().len(), 1);
        assert_eq!(
            questions[0]["decisionReview"],
            json!({ "decision": "approve", "reason": "posts the review request asked for" })
        );
    }

    #[tokio::test]
    async fn runs_the_call_lists_it_as_approved_on_its_own_and_doesnt_make_it_a_precedent() {
        let api = Api::new().await;
        let run = run(api.db(), Some("Ship the billing PR")).await;
        rate_write(api.db(), TOOL).await;
        user_approves_others(api.db()).await;
        let decisions_before = count(
            api.db(),
            "SELECT count(*) FROM memories WHERE kind = 'decision'",
        )
        .await;
        let hooks = Hooks::new(&api, &run, with_review(&api, FakeDeps::new(true)));

        hooks.request("auto-1", TOOL, args()).await;

        assert!(approved(&api, "auto-1").await);
        let approvals = list_auto_approvals(api.db(), 10).await.unwrap();
        assert_eq!(approvals.len(), 1);
        assert_eq!(approvals[0].action.as_deref(), Some(TOOL));
        assert_eq!(approvals[0].answered_by, Some(Answerer::DecisionModel));
        assert_eq!(
            approvals[0].answer.as_deref(),
            Some("posts the review request asked for")
        );
        assert!(approvals[0].used_at.is_some());
        assert_eq!(
            count(
                api.db(),
                "SELECT count(*) FROM memories WHERE kind = 'decision'"
            )
            .await,
            decisions_before
        );
    }

    #[tokio::test]
    async fn alerts_the_user_when_it_approves_a_merge_but_never_approves_one_outside_working_hours()
    {
        let api = Api::new().await;
        let run = run(api.db(), Some("Ship the billing PR")).await;
        let merge = "mcp:github:merge_pull_request";
        rate_write(api.db(), merge).await;
        for n in 1..=3 {
            user_answers(api.db(), "approve", merge, pr_args(n)).await;
        }
        let deps = FakeDeps::new(true);

        let in_hours = Hooks::new(&api, &run, with_review(&api, deps.clone()));
        in_hours.request("auto-m1", merge, pr_args(12)).await;
        assert!(approved(&api, "auto-m1").await);
        let payload: Value =
            sqlx::query_scalar("SELECT payload FROM attention_items WHERE kind::text = 'info'")
                .fetch_one(api.db())
                .await
                .unwrap();
        assert_eq!(payload["headsDownMerge"]["number"], 12);
        assert_eq!(payload["headsDownMerge"]["risk"], "unknown");

        let outside = Hooks::new(
            &api,
            &run,
            PassHookOptions {
                within_working_hours: false,
                ..with_review(&api, deps.clone())
            },
        );
        outside.request("auto-m2", merge, pr_args(13)).await;
        assert!(!approved(&api, "auto-m2").await);
        // The held merge was reviewed too, only so the user sees the verdict.
        assert_eq!(deps.calls(), vec![merge.to_string(); 2]);
    }

    #[tokio::test]
    async fn never_approves_a_revert_or_a_deploy_however_often_the_user_approved_the_tool() {
        let api = Api::new().await;
        let run = run(api.db(), Some("Ship the billing PR")).await;
        let deps = FakeDeps::new(true);
        let hooks = Hooks::new(&api, &run, with_review(&api, deps.clone()));
        let tools = ["mcp:deploys:revert_deploy", "mcp:deploys:trigger_deploy"];
        for (i, tool) in tools.iter().enumerate() {
            rate_write(api.db(), tool).await;
            for n in 1..=3 {
                user_answers(api.db(), "approve", tool, json!({ "id": n })).await;
            }
            let id = format!("never-{i}");
            hooks.request(&id, tool, json!({ "id": 9 })).await;
            assert!(!approved(&api, &id).await, "{tool}");
        }
        assert!(list_auto_approvals(api.db(), 10).await.unwrap().is_empty());
        // Reviewed all the same, so each question shows what the model said.
        let open: Vec<(String, String)> = sqlx::query_as(
            "SELECT action, decision_review->>'decision' FROM heads_down_questions \
             WHERE status = 'open' ORDER BY action",
        )
        .fetch_all(api.db())
        .await
        .unwrap();
        assert_eq!(
            open,
            tools.map(|t| (t.to_string(), "approve".into())).to_vec()
        );

        // The same review approves a call that neither reverts nor deploys.
        rate_write(api.db(), TOOL).await;
        user_approves_others(api.db()).await;
        hooks.request("never-control", TOOL, args()).await;
        assert!(approved(&api, "never-control").await);
        assert_eq!(deps.calls(), [tools[0], tools[1], TOOL]);
    }

    #[tokio::test]
    async fn files_an_open_approval_question_when_the_decision_model_says_no() {
        let api = Api::new().await;
        let run = run(api.db(), Some("Ship the billing PR")).await;
        rate_write(api.db(), TOOL).await;
        user_approves_others(api.db()).await;
        let hooks = Hooks::new(&api, &run, with_review(&api, FakeDeps::new(false)));

        hooks.request("auto-3", TOOL, args()).await;

        assert!(!approved(&api, "auto-3").await);
        assert_eq!(hooks.changed(), 1);
        assert!(list_auto_approvals(api.db(), 10).await.unwrap().is_empty());
        let open: Vec<String> =
            sqlx::query_scalar("SELECT action FROM heads_down_questions WHERE status = 'open'")
                .fetch_all(api.db())
                .await
                .unwrap();
        assert_eq!(open, vec![TOOL.to_string()]);
    }

    #[tokio::test]
    async fn files_an_open_question_when_a_comment_stops_the_call() {
        let api = Api::new().await;
        let run = run(api.db(), Some("Ship the billing PR")).await;
        rate_write(api.db(), TOOL).await;
        user_approves_others(api.db()).await;
        let stream = stream_linking(api.db(), workspace_ref(), WorkStreamLinkSource::Chat).await;
        add_stream_comment(api.db(), stream, "don't post about this")
            .await
            .unwrap();
        let hooks = Hooks::new(&api, &run, with_review(&api, FakeDeps::new(true)));

        hooks.request("auto-4", TOOL, args()).await;

        assert!(!approved(&api, "auto-4").await);
        assert!(list_auto_approvals(api.db(), 10).await.unwrap().is_empty());
        let open: Vec<String> =
            sqlx::query_scalar("SELECT action FROM heads_down_questions WHERE status = 'open'")
                .fetch_all(api.db())
                .await
                .unwrap();
        assert_eq!(open, vec![TOOL.to_string()]);
    }

    #[tokio::test]
    async fn keeps_the_decision_models_approvals_out_of_the_users_answers_and_activity() {
        let api = Api::new().await;
        let mut run = run(api.db(), None).await;
        sqlx::query("UPDATE heads_down_runs SET started_at = now() - interval '1 hour'")
            .execute(api.db())
            .await
            .unwrap();
        rate_write(api.db(), TOOL).await;
        user_approves_others(api.db()).await;
        let epoch = chrono::DateTime::<chrono::Utc>::UNIX_EPOCH;
        let user_answer_at = undelivered_replies(api.db(), epoch)
            .await
            .unwrap()
            .last()
            .unwrap()
            .answered_at
            .unwrap();
        let hooks = Hooks::new(&api, &run, with_review(&api, FakeDeps::new(true)));
        hooks.request("auto-2", TOOL, args()).await;
        approved(&api, "auto-2").await;

        let answerers: Vec<Option<Answerer>> = undelivered_replies(api.db(), epoch)
            .await
            .unwrap()
            .into_iter()
            .map(|q| q.answered_by)
            .collect();
        assert_eq!(answerers, vec![Some(Answerer::User); 3]);
        run.started_at = yarvis_db::Timestamp(epoch);
        let activity = last_user_activity_at(api.db(), &run).await.unwrap();
        assert_eq!(activity, user_answer_at.0);
    }
}
