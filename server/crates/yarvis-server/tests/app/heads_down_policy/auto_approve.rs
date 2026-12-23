//! The precedent, the review, and auto mode in a pass's hooks.

use yarvis_server::features::heads_down::auto_approve::{
    AutoApproveCall, auto_approve_reason, user_approved_before,
};
use yarvis_server::features::heads_down::service::{
    Answerer, answered_since, last_user_activity_at, list_auto_approvals,
};

use super::*;

const TOOL: &str = "mcp:slack:post_message";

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

async fn reason(api: &Api, deps: FakeDeps, tool: &str, args: Value) -> Option<String> {
    auto_approve_reason(
        &review_context(api.db(), deps),
        &AutoApproveCall::new(tool, args),
    )
    .await
    .unwrap()
}

mod user_approved_before {
    use super::*;

    #[tokio::test]
    async fn counts_the_users_approval_of_the_same_call() {
        let api = Api::new().await;
        user_answers(api.db(), "approve", TOOL, args()).await;
        assert!(user_approved_before(api.db(), TOOL, &args()).await.unwrap());
    }

    #[tokio::test]
    async fn follows_the_users_latest_answer_to_the_same_call() {
        let api = Api::new().await;
        user_answers(api.db(), "approve", TOOL, args()).await;
        user_answers(api.db(), "deny", TOOL, args()).await;
        assert!(!user_approved_before(api.db(), TOOL, &args()).await.unwrap());
    }

    #[tokio::test]
    async fn counts_several_approvals_in_a_row_of_other_calls_to_the_tool_and_not_too_few() {
        let api = Api::new().await;
        user_answers(api.db(), "approve", TOOL, for_pr(1)).await;
        user_answers(api.db(), "approve", TOOL, for_pr(2)).await;
        assert!(!user_approved_before(api.db(), TOOL, &args()).await.unwrap());
        user_answers(api.db(), "approve", TOOL, for_pr(3)).await;
        assert!(user_approved_before(api.db(), TOOL, &args()).await.unwrap());
    }

    #[tokio::test]
    async fn doesnt_count_a_run_of_approvals_broken_by_a_denial() {
        let api = Api::new().await;
        user_answers(api.db(), "approve", TOOL, for_pr(1)).await;
        user_answers(api.db(), "deny", TOOL, for_pr(2)).await;
        user_answers(api.db(), "approve", TOOL, for_pr(3)).await;
        assert!(!user_approved_before(api.db(), TOOL, &args()).await.unwrap());
    }

    #[tokio::test]
    async fn doesnt_count_approvals_of_a_different_tool() {
        let api = Api::new().await;
        for n in 1..=3 {
            user_answers(api.db(), "approve", "mcp:slack:delete_message", for_pr(n)).await;
        }
        assert!(!user_approved_before(api.db(), TOOL, &args()).await.unwrap());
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
        assert!(!user_approved_before(api.db(), TOOL, &args()).await.unwrap());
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
        assert!(!user_approved_before(api.db(), TOOL, &args()).await.unwrap());
    }
}

mod auto_approve_reason {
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
    async fn doesnt_ask_the_decision_model_without_a_precedent() {
        let api = Api::new().await;
        let deps = FakeDeps::new(true);
        assert_eq!(reason(&api, deps.clone(), TOOL, args()).await, None);
        assert!(deps.calls().is_empty());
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
        assert!(deps.calls().is_empty());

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
            enabled: false,
            ..FakeDeps::new(true)
        };
        assert_eq!(reason(&api, off, TOOL, args()).await, None);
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

    #[tokio::test]
    async fn runs_the_call_lists_it_as_approved_on_its_own_and_doesnt_make_it_a_precedent() {
        let api = Api::new().await;
        let run = run(api.db(), Some("Ship the billing PR")).await;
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
        assert_eq!(deps.calls(), vec![merge.to_string()]);
    }

    #[tokio::test]
    async fn never_approves_a_revert_or_a_deploy_however_often_the_user_approved_the_tool() {
        let api = Api::new().await;
        let run = run(api.db(), Some("Ship the billing PR")).await;
        let deps = FakeDeps::new(true);
        let hooks = Hooks::new(&api, &run, with_review(&api, deps.clone()));
        let tools = ["mcp:deploys:revert_deploy", "mcp:deploys:trigger_deploy"];
        for (i, tool) in tools.iter().enumerate() {
            for n in 1..=3 {
                user_answers(api.db(), "approve", tool, json!({ "id": n })).await;
            }
            let id = format!("never-{i}");
            hooks.request(&id, tool, json!({ "id": 9 })).await;
            assert!(!approved(&api, &id).await, "{tool}");
        }
        assert!(deps.calls().is_empty());
        assert!(list_auto_approvals(api.db(), 10).await.unwrap().is_empty());
        let mut open: Vec<String> =
            sqlx::query_scalar("SELECT action FROM heads_down_questions WHERE status = 'open'")
                .fetch_all(api.db())
                .await
                .unwrap();
        open.sort();
        assert_eq!(open, tools.map(String::from).to_vec());

        // The same review approves a call that neither reverts nor deploys.
        user_approves_others(api.db()).await;
        hooks.request("never-control", TOOL, args()).await;
        assert!(approved(&api, "never-control").await);
        assert_eq!(deps.calls(), vec![TOOL.to_string()]);
    }

    #[tokio::test]
    async fn files_an_open_approval_question_when_the_decision_model_says_no() {
        let api = Api::new().await;
        let run = run(api.db(), Some("Ship the billing PR")).await;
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
    async fn keeps_the_decision_models_approvals_out_of_the_users_answers_and_activity() {
        let api = Api::new().await;
        let mut run = run(api.db(), None).await;
        sqlx::query("UPDATE heads_down_runs SET started_at = now() - interval '1 hour'")
            .execute(api.db())
            .await
            .unwrap();
        user_approves_others(api.db()).await;
        let epoch = chrono::DateTime::<chrono::Utc>::UNIX_EPOCH;
        let user_answer_at = answered_since(api.db(), epoch)
            .await
            .unwrap()
            .last()
            .unwrap()
            .answered_at
            .unwrap();
        let hooks = Hooks::new(&api, &run, with_review(&api, FakeDeps::new(true)));
        hooks.request("auto-2", TOOL, args()).await;
        approved(&api, "auto-2").await;

        let answerers: Vec<Option<Answerer>> = answered_since(api.db(), epoch)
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
