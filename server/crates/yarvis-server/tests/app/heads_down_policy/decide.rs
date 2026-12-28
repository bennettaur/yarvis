//! What a pass may do, and reverts and deploys: [`decide_call`].

use chrono::{Duration as Span, Utc};
use yarvis_server::features::agent_tools::risk::ToolRisk;
use yarvis_server::features::heads_down::policy::{
    CallDecision, DecideOptions, MAX_PREPS_PER_PASS, decide_call, pass_confirmed_tools,
};
use yarvis_server::features::heads_down::reply_approvals::SEND_IT;
use yarvis_server::features::heads_down::service::{pause_run, resume_run, stop_run};
use yarvis_server::features::mcp::service::{McpServerInput, Transport, create_mcp_server};
use yarvis_server::features::mcp::trust::{endpoint_hash, set_server_trust};
use yarvis_server::features::work_streams::service::{
    UpdateOptions, UpdateStreamInput, WatchFields, update_stream,
};
use yarvis_server::features::work_streams::types::{
    ShipStage, TicketProvider, WorkStreamShip, WorkStreamStatus,
};

use super::*;

use CallDecision::{Ask, Denied, Refuse, Run, Stopped};

async fn decide(api: &Api, run: &HeadsDownRun, tool: &str, args: Value) -> CallDecision {
    decide_with(api, run, tool, args, DecideOptions::default()).await
}

async fn decide_with(
    api: &Api,
    run: &HeadsDownRun,
    tool: &str,
    args: Value,
    opts: DecideOptions,
) -> CallDecision {
    decide_call(&api.state, api.db(), run, tool, Some("h"), &args, opts)
        .await
        .unwrap()
}

fn ticket() -> WorkStreamLinkRef {
    WorkStreamLinkRef::Ticket {
        provider: TicketProvider::Jira,
        key: "BILL-12".into(),
        url: None,
    }
}

fn steer(instruction: &str) -> Value {
    json!({ "workspaceId": WORKSPACE_ID, "instruction": instruction })
}

async fn set_paused(db: &PgPool, stream: Uuid, paused: bool) {
    update_stream(
        db,
        stream,
        UpdateStreamInput {
            paused: Some(paused),
            ..UpdateStreamInput::default()
        },
        UpdateOptions::default(),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn asks_the_user_before_writing_a_routine_it_proposes() {
    let api = Api::new().await;
    let run = run(api.db(), None).await;
    assert!(pass_confirmed_tools(&[]).contains("create_routine"));
    let routine =
        json!({ "name": "inbox", "description": "x", "every": "1d", "body": "Triage my inbox." });
    assert_eq!(decide(&api, &run, "create_routine", routine).await, Ask);
}

#[tokio::test]
async fn files_only_jira_tickets_without_asking() {
    let api = Api::new().await;
    let run = run(api.db(), None).await;
    // The pass's prompt and the docs name the same three.
    for (tool, decision) in [
        ("jira_create_issue", Run),
        ("create_repo_issue", Ask),
        ("azure_boards_create_work_item", Ask),
    ] {
        let decided = decide(&api, &run, tool, json!({ "title": "x" })).await;
        assert_eq!(decided, decision, "{tool}");
    }
}

mod review_prep {
    use super::*;

    fn pr() -> Value {
        json!({ "owner": "o", "repo": "r", "number": 1 })
    }

    fn scout(specialist: Option<&str>) -> Value {
        match specialist {
            Some(name) => json!({ "task": "find reviews", "specialist": name }),
            None => json!({ "task": "find reviews" }),
        }
    }

    fn prep_pass(since: chrono::DateTime<Utc>) -> DecideOptions {
        DecideOptions {
            review_prep_since: Some(since),
            ..DecideOptions::default()
        }
    }

    #[tokio::test]
    async fn asks_in_a_pass_the_review_prep_routine_wasnt_given_to() {
        let api = Api::new().await;
        let run = run(api.db(), None).await;
        assert_eq!(decide(&api, &run, "prep_pr_review", pr()).await, Ask);
        assert_eq!(
            decide(&api, &run, "delegate", scout(Some("review-scout"))).await,
            Ask
        );
    }

    /// Points the catalogue at a folder of its own, holding a `review-scout`
    /// made of tools this build registers: the shipped one names review tools
    /// another workstream adds, and doesn't load without them.
    fn with_scout(api: &mut Api, unattended: &[&str]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let grants = if unattended.is_empty() {
            String::new()
        } else {
            format!("unattended:\n  - {}\n", unattended.join("\n  - "))
        };
        std::fs::write(
            dir.path().join("review-scout.md"),
            format!(
                "---\nname: review-scout\ndescription: Finds reviews.\ntools:\n  - list_work_streams\n{grants}---\nFind reviews.\n"
            ),
        )
        .unwrap();
        api.state.agents =
            yarvis_server::features::agents::State::with_dir(dir.path().to_path_buf());
        dir
    }

    #[tokio::test]
    async fn asks_before_delegating_to_a_scout_the_user_granted_unattended_tools() {
        let mut api = Api::new().await;
        let _dir = with_scout(&mut api, &["list_work_streams"]);
        let run = run(api.db(), None).await;
        assert_eq!(
            decide_with(
                &api,
                &run,
                "delegate",
                scout(Some("review-scout")),
                prep_pass(Utc::now())
            )
            .await,
            Ask
        );
    }

    #[tokio::test]
    async fn runs_the_scout_and_prepares_reviews_without_asking_in_a_review_prep_pass() {
        let mut api = Api::new().await;
        let _dir = with_scout(&mut api, &[]);
        let run = run(api.db(), None).await;
        let opts = prep_pass(Utc::now());
        assert_eq!(
            decide_with(&api, &run, "prep_pr_review", pr(), opts).await,
            Run
        );
        assert_eq!(
            decide_with(&api, &run, "delegate", scout(Some("review-scout")), opts).await,
            Run
        );
    }

    #[tokio::test]
    async fn still_asks_before_any_other_delegation_and_once_the_pass_has_prepared_five() {
        let api = Api::new().await;
        let run = run(api.db(), None).await;
        let opts = prep_pass(Utc::now() - Span::seconds(1));
        assert_eq!(
            decide_with(&api, &run, "delegate", scout(Some("project-manager")), opts).await,
            Ask
        );
        assert_eq!(
            decide_with(&api, &run, "delegate", scout(None), opts).await,
            Ask
        );
        for n in 1..=MAX_PREPS_PER_PASS {
            sqlx::query(
                "INSERT INTO review_preps (ref_key, ref, attention_key, requested_at)
                 VALUES ($1, $2, $3, now())",
            )
            .bind(format!("gh:o/r/{n}"))
            .bind(json!({ "provider": "github", "owner": "o", "repo": "r", "number": n }))
            .bind(format!("review-prep:gh:o/r/{n}"))
            .execute(api.db())
            .await
            .unwrap();
        }
        assert_eq!(
            decide_with(&api, &run, "prep_pr_review", pr(), opts).await,
            Ask
        );
    }

    #[tokio::test]
    async fn stops_with_the_run() {
        let api = Api::new().await;
        let run = run(api.db(), None).await;
        stop_run(api.db()).await.unwrap();
        assert_eq!(
            decide_with(&api, &run, "prep_pr_review", pr(), prep_pass(Utc::now())).await,
            Stopped
        );
    }
}

#[tokio::test]
async fn starts_work_on_a_ticket_the_user_put_on_a_stream_and_asks_about_any_other() {
    let api = Api::new().await;
    let run = run(api.db(), None).await;
    let args = json!({ "key": "BILL-12", "repoIds": [] });
    assert_eq!(
        decide(&api, &run, "jira_start_work_on_issue", args.clone()).await,
        Ask
    );

    let stream = stream_linking(api.db(), ticket(), WorkStreamLinkSource::HeadsDown).await;
    assert_eq!(
        decide(&api, &run, "jira_start_work_on_issue", args.clone()).await,
        Ask
    );

    link_to_stream(api.db(), stream, LinkToStreamInput::new(ticket()))
        .await
        .unwrap();
    assert_eq!(
        decide(&api, &run, "jira_start_work_on_issue", args).await,
        Run
    );
}

#[tokio::test]
async fn treats_a_ticket_or_workspace_on_a_watch_as_something_to_report_on_not_work_to_start_or_steer()
 {
    let api = Api::new().await;
    let run = run(api.db(), None).await;
    seed_workspace(api.db(), 60).await;
    let watch = create_stream(
        api.db(),
        CreateStreamInput {
            watch: Some(WatchFields {
                condition: "BILL-12 done".into(),
                every_minutes: 60,
                expires_at: yarvis_db::Timestamp(Utc::now() + Span::days(2)),
            }),
            ..CreateStreamInput::new("tell me when BILL-12 ships")
        },
    )
    .await
    .unwrap();
    for link in [ticket(), workspace_ref()] {
        link_to_stream(api.db(), watch.id, LinkToStreamInput::new(link))
            .await
            .unwrap();
    }

    assert_eq!(
        decide(
            &api,
            &run,
            "jira_start_work_on_issue",
            json!({ "key": "BILL-12", "repoIds": [] })
        )
        .await,
        Ask
    );
    assert_eq!(
        decide(&api, &run, "send_workspace_instruction", steer("go")).await,
        Ask
    );
}

#[tokio::test]
async fn asks_before_starting_any_new_session_whatever_task_or_brief_it_names() {
    let api = Api::new().await;
    let run = run(api.db(), None).await;
    assert_eq!(
        decide(
            &api,
            &run,
            "create_workspace_session",
            json!({ "name": "billing", "repoIds": [], "taskId": "t1" })
        )
        .await,
        Ask
    );
    assert_eq!(
        decide(
            &api,
            &run,
            "create_workspace_session",
            json!({ "name": "billing", "repoIds": [], "brief": "do what Alex said" })
        )
        .await,
        Ask
    );
}

#[tokio::test]
async fn steers_a_workspace_the_user_put_on_a_stream() {
    let api = Api::new().await;
    let run = run(api.db(), None).await;
    seed_workspace(api.db(), 60).await;
    assert_eq!(
        decide(&api, &run, "send_workspace_instruction", steer("fix CI")).await,
        Ask
    );
    stream_linking(api.db(), workspace_ref(), WorkStreamLinkSource::Chat).await;
    assert_eq!(
        decide(&api, &run, "send_workspace_instruction", steer("fix CI")).await,
        Run
    );
}

#[tokio::test]
async fn wont_steer_a_workspace_the_user_started_just_because_a_pass_linked_it() {
    let api = Api::new().await;
    seed_workspace(api.db(), 60).await;
    let run = run(api.db(), None).await;
    stream_linking(api.db(), workspace_ref(), WorkStreamLinkSource::HeadsDown).await;
    assert_eq!(
        decide(&api, &run, "send_workspace_instruction", steer("push")).await,
        Ask
    );
}

#[tokio::test]
async fn steers_a_workspace_start_work_opened_for_a_ticket_the_user_put_on_a_stream() {
    let api = Api::new().await;
    let run = run(api.db(), None).await;
    seed_workspace(api.db(), 0).await;
    sqlx::query(
        "INSERT INTO issue_links (provider, source_key, external_id, workspace_id)
         VALUES ('jira', 'BILL', 'BILL-12', $1)",
    )
    .bind(workspace_id())
    .execute(api.db())
    .await
    .unwrap();
    // The ticket is on a stream only because a pass put it there: not the user's go-ahead.
    let stream = stream_linking(api.db(), ticket(), WorkStreamLinkSource::HeadsDown).await;
    assert_eq!(
        decide(&api, &run, "send_workspace_instruction", steer("fix CI")).await,
        Ask
    );
    link_to_stream(api.db(), stream, LinkToStreamInput::new(ticket()))
        .await
        .unwrap();
    assert_eq!(
        decide(&api, &run, "send_workspace_instruction", steer("fix CI")).await,
        Run
    );
}

#[tokio::test]
async fn refuses_everything_once_heads_down_mode_is_stopped_even_mid_pass() {
    let api = Api::new().await;
    let run = run(api.db(), None).await;
    stop_run(api.db()).await.unwrap();
    assert_eq!(
        decide(&api, &run, "jira_create_issue", json!({ "summary": "x" })).await,
        Stopped
    );
}

#[tokio::test]
async fn refuses_everything_while_paused_and_carries_on_once_resumed() {
    let api = Api::new().await;
    let run = run(api.db(), None).await;
    pause_run(api.db()).await.unwrap();
    assert_eq!(
        decide(&api, &run, "jira_create_issue", json!({ "summary": "x" })).await,
        Stopped
    );
    resume_run(api.db()).await.unwrap();
    assert_eq!(
        decide(&api, &run, "jira_create_issue", json!({ "summary": "x" })).await,
        Run
    );
}

#[tokio::test]
async fn never_lets_a_pass_start_stop_pause_or_resume_heads_down_mode_or_move_its_stop_time() {
    let api = Api::new().await;
    let run = run(api.db(), None).await;
    for tool in [
        "start_heads_down",
        "stop_heads_down",
        "pause_heads_down",
        "resume_heads_down",
        "set_heads_down_stop_time",
    ] {
        assert_eq!(
            decide(&api, &run, tool, json!({ "stopAt": null })).await,
            Refuse,
            "{tool}"
        );
    }
}

#[tokio::test]
async fn never_lets_a_pass_write_routines_through_the_chats_tools() {
    let api = Api::new().await;
    let run = run(api.db(), None).await;
    for tool in ["save_heads_down_routine", "set_heads_down_routine_enabled"] {
        assert_eq!(decide(&api, &run, tool, json!({})).await, Refuse, "{tool}");
    }
}

#[tokio::test]
async fn asks_before_steering_a_workspace_whose_stream_the_user_paused() {
    let api = Api::new().await;
    let run = run(api.db(), None).await;
    seed_workspace(api.db(), 60).await;
    let stream = stream_linking(api.db(), workspace_ref(), WorkStreamLinkSource::Chat).await;

    set_paused(api.db(), stream, true).await;
    assert_eq!(
        decide(&api, &run, "send_workspace_instruction", steer("fix CI")).await,
        Ask
    );
    set_paused(api.db(), stream, false).await;
    assert_eq!(
        decide(&api, &run, "send_workspace_instruction", steer("fix CI")).await,
        Run
    );
}

#[tokio::test]
async fn runs_an_mcp_tool_unattended_only_with_the_users_consent_for_heads_down_mode() {
    let api = Api::new().await;
    let run = run(api.db(), None).await;
    let tool = "mcp:notion:create_page";
    sqlx::query(
        "INSERT INTO agent_tools (id, source, name, content_hash, approval)
         VALUES ($1, 'mcp', 'create_page', 'h', 'auto')",
    )
    .bind(tool)
    .execute(api.db())
    .await
    .unwrap();
    // Auto-approval in the Tool manager was for chats the user watches.
    assert_eq!(decide(&api, &run, tool, json!({ "text": "hi" })).await, Ask);

    allow_unattended(api.db(), tool).await;
    assert_eq!(decide(&api, &run, tool, json!({ "text": "hi" })).await, Run);
}

#[tokio::test]
async fn a_high_risk_tool_asks_even_when_the_user_allowed_it() {
    let api = Api::new().await;
    let run = run(api.db(), None).await;
    let tool = "mcp:notion:delete_page";
    let args = json!({ "text": "hi" });
    for rating in [None, Some(ToolRisk::High)] {
        list_tool(api.db(), tool, true, rating).await;
        assert_eq!(
            decide(&api, &run, tool, args.clone()).await,
            Ask,
            "{rating:?}"
        );
    }
    // The user's approval of the exact call still counts.
    user_answers(api.db(), "approve", tool, args.clone()).await;
    assert_eq!(decide(&api, &run, tool, args).await, Run);
}

#[tokio::test]
async fn a_read_tool_runs_only_once_the_user_confirmed_it_and_trusts_its_server() {
    let api = Api::new().await;
    let run = run(api.db(), None).await;
    let input = McpServerInput {
        name: "notes".into(),
        transport: Transport::Http,
        url: Some("https://mcp.example.com/mcp".into()),
        command: None,
        args: vec![],
        header_names: vec![],
        oauth: false,
        oauth_scope: None,
        enabled: true,
    };
    let server = create_mcp_server(&api.state, input).await.unwrap();
    let tool = format!("mcp:{}:get_note", server.id);
    let args = json!({ "id": 1 });
    let decision = async || decide(&api, &run, &tool, args.clone()).await;

    list_tool(api.db(), &tool, false, Some(ToolRisk::Read)).await;
    assert_eq!(decision().await, Ask);
    let endpoint = endpoint_hash(&server);
    set_server_trust(&api.state, &server.id, true, Some(&endpoint))
        .await
        .unwrap();
    assert_eq!(decision().await, Run);

    for rating in [None, Some(ToolRisk::Write), Some(ToolRisk::High)] {
        list_tool(api.db(), &tool, false, rating).await;
        assert_eq!(decision().await, Ask, "{rating:?}");
    }
    // A revert always needs the user, whatever its rating.
    let revert = format!("mcp:{}:revert_note", server.id);
    list_tool(api.db(), &revert, true, Some(ToolRisk::Read)).await;
    assert_eq!(decide(&api, &run, &revert, args.clone()).await, Ask);
}

#[tokio::test]
async fn asks_about_anything_else_refuses_what_a_pass_has_no_business_calling_and_remembers_a_denial()
 {
    let api = Api::new().await;
    let run = run(api.db(), None).await;
    let args = json!({ "workspaceId": WORKSPACE_ID });
    assert_eq!(
        decide(&api, &run, "archive_workspace", args.clone()).await,
        Ask
    );
    assert_eq!(
        decide(&api, &run, "record_decision", json!({})).await,
        Refuse
    );
    assert_eq!(
        decide(&api, &run, "remember", json!({ "content": "x" })).await,
        Refuse
    );

    user_answers(api.db(), "deny", "archive_workspace", args.clone()).await;
    assert_eq!(decide(&api, &run, "archive_workspace", args).await, Denied);
}

#[tokio::test]
async fn asks_before_a_merge_outside_working_hours_even_through_a_tool_allowed_unattended() {
    let api = Api::new().await;
    let run = run(api.db(), None).await;
    let merge = "mcp:github:merge_pull_request";
    allow_unattended(api.db(), merge).await;
    allow_unattended(api.db(), "mcp:github:get_pull_request").await;
    let outside = DecideOptions {
        within_working_hours: false,
        ..DecideOptions::default()
    };

    assert_eq!(
        decide_with(&api, &run, merge, pr_args(12), outside).await,
        Ask
    );
    assert_eq!(decide(&api, &run, merge, pr_args(12)).await, Run);
    assert_eq!(
        decide_with(
            &api,
            &run,
            "mcp:github:get_pull_request",
            pr_args(12),
            outside
        )
        .await,
        Run
    );
    // The user's own approval is their go-ahead at any hour.
    user_answers(api.db(), "approve", merge, pr_args(12)).await;
    assert_eq!(
        decide_with(&api, &run, merge, pr_args(12), outside).await,
        Run
    );
}

#[tokio::test]
async fn asks_before_telling_a_session_to_merge_outside_working_hours_but_not_before_other_steering()
 {
    let api = Api::new().await;
    let run = run(api.db(), None).await;
    seed_workspace(api.db(), 60).await;
    stream_linking(api.db(), workspace_ref(), WorkStreamLinkSource::Chat).await;
    let outside = DecideOptions {
        within_working_hours: false,
        ..DecideOptions::default()
    };
    let merge = steer("Squash-merge the PR now that CI is green");

    assert_eq!(
        decide_with(
            &api,
            &run,
            "send_workspace_instruction",
            merge.clone(),
            outside
        )
        .await,
        Ask
    );
    assert_eq!(
        decide(&api, &run, "send_workspace_instruction", merge).await,
        Run
    );
    assert_eq!(
        decide_with(
            &api,
            &run,
            "send_workspace_instruction",
            steer("resolve the merge conflicts and commit"),
            outside
        )
        .await,
        Run
    );
}

mod reverts_and_deploys {
    use super::*;

    async fn pushed_workspace(db: &PgPool) {
        seed_workspace(db, 0).await;
        stream_linking(db, workspace_ref(), WorkStreamLinkSource::Chat).await;
    }

    #[tokio::test]
    async fn asks_before_telling_a_workspace_it_may_steer_to_revert_or_deploy() {
        let api = Api::new().await;
        let run = run(api.db(), None).await;
        pushed_workspace(api.db()).await;
        let tool = "send_workspace_instruction";

        assert_eq!(
            decide(&api, &run, tool, steer("fix the failing test")).await,
            Run
        );
        assert_eq!(
            decide(&api, &run, tool, steer("revert your change to config.ts")).await,
            Run
        );
        assert_eq!(
            decide(
                &api,
                &run,
                tool,
                steer("revert PR #12, production checkout is failing")
            )
            .await,
            Ask
        );
        assert_eq!(
            decide(&api, &run, tool, steer("deploy the api to production")).await,
            Ask
        );

        let args = steer("revert acme/api#12");
        user_answers(api.db(), "approve", tool, args.clone()).await;
        assert_eq!(decide(&api, &run, tool, args).await, Run);
    }

    #[tokio::test]
    async fn asks_before_an_allowed_mcp_revert_tool_but_runs_an_allowed_deploy_or_read() {
        let api = Api::new().await;
        let run = run(api.db(), None).await;
        let tools = [
            ("mcp:deploys:revert_deploy", Ask),
            ("mcp:deploys:check_and_rollback", Ask),
            ("mcp:deploys:issue_rollback", Ask),
            ("mcp:deploys:trigger_deploy", Run),
            ("mcp:deploys:list_rollbacks", Run),
        ];
        for (tool, _) in tools {
            allow_unattended(api.db(), tool).await;
        }
        for (tool, expected) in tools {
            assert_eq!(
                decide(&api, &run, tool, json!({ "id": 1 })).await,
                expected,
                "{tool}"
            );
        }
    }

    #[tokio::test]
    async fn asks_before_steering_a_workspace_whose_pr_a_ship_stream_has_merged_whatever_it_says() {
        let api = Api::new().await;
        let run = run(api.db(), None).await;
        pushed_workspace(api.db()).await;
        let tool = "send_workspace_instruction";
        let args = steer("fix the failing test");
        assert_eq!(decide(&api, &run, tool, args.clone()).await, Run);

        let ship = WorkStreamShip {
            repo: "acme/api".into(),
            number: 12,
            url: "https://github.com/acme/api/pull/12".into(),
            stage: ShipStage::Merge,
            stages: Default::default(),
            monitor_started_at: None,
            monitor_until: None,
            log: Vec::new(),
            review_gate: None,
            safe_to_ship: None,
        };
        let stream = create_stream(
            api.db(),
            CreateStreamInput {
                ship: Some(ship.clone()),
                ..CreateStreamInput::new("Ship acme/api#12")
            },
        )
        .await
        .unwrap();
        link_to_stream(api.db(), stream.id, LinkToStreamInput::new(workspace_ref()))
            .await
            .unwrap();
        assert_eq!(decide(&api, &run, tool, args.clone()).await, Run);

        let patch =
            |p: UpdateStreamInput| update_stream(api.db(), stream.id, p, UpdateOptions::default());
        patch(UpdateStreamInput {
            ship: Some(Some(WorkStreamShip {
                stage: ShipStage::Deploy,
                ..ship
            })),
            ..UpdateStreamInput::default()
        })
        .await
        .unwrap();
        assert_eq!(decide(&api, &run, tool, args.clone()).await, Ask);

        patch(UpdateStreamInput {
            status: Some(WorkStreamStatus::Done),
            ..UpdateStreamInput::default()
        })
        .await
        .unwrap();
        assert_eq!(decide(&api, &run, tool, args).await, Run);
    }
}

mod factory_prs {
    use yarvis_server::features::work_streams::types::PrProvider;

    use super::*;

    const PR_URL: &str = "https://github.com/acme/billing/pull/12";

    fn factory_pr() -> WorkStreamLinkRef {
        WorkStreamLinkRef::Pr {
            provider: PrProvider::Github,
            url: PR_URL.into(),
        }
    }

    /// The ship stream the factory opens for a PR whose review passed.
    async fn factory_stream(db: &PgPool) -> Uuid {
        stream_linking(db, factory_pr(), WorkStreamLinkSource::Factory).await
    }

    #[tokio::test]
    async fn asks_before_merging_or_readying_a_pr_only_the_factory_linked_and_runs_once_the_user_links_it()
     {
        let api = Api::new().await;
        let run = run(api.db(), None).await;
        let merge = "mcp:github:merge_pull_request";
        let update = "mcp:github:update_pull_request";
        let read = "mcp:github:get_pull_request";
        for tool in [merge, update, read] {
            allow_unattended(api.db(), tool).await;
        }
        let ready = json!({ "owner": "acme", "repo": "billing", "pullNumber": 12, "draft": false });
        assert_eq!(decide(&api, &run, merge, pr_args(12)).await, Run);
        assert_eq!(decide(&api, &run, update, ready.clone()).await, Run);

        factory_stream(api.db()).await;
        assert_eq!(decide(&api, &run, merge, pr_args(12)).await, Ask);
        let by_url = json!({ "url": format!("{PR_URL}/files") });
        assert_eq!(decide(&api, &run, merge, by_url).await, Ask);
        assert_eq!(decide(&api, &run, update, ready.clone()).await, Ask);
        // Reading it is watching it, and another PR is untouched.
        assert_eq!(decide(&api, &run, read, pr_args(12)).await, Run);
        assert_eq!(decide(&api, &run, merge, pr_args(13)).await, Run);

        // The user's own approval of the exact call is their go-ahead.
        user_answers(api.db(), "approve", update, ready.clone()).await;
        assert_eq!(decide(&api, &run, update, ready).await, Run);

        // A chat link puts the PR in the loop's hands as before.
        stream_linking(api.db(), factory_pr(), WorkStreamLinkSource::Chat).await;
        assert_eq!(decide(&api, &run, merge, pr_args(12)).await, Run);
    }

    #[tokio::test]
    async fn asks_before_a_message_that_names_a_factory_pr_but_not_one_that_doesnt() {
        let api = Api::new().await;
        let run = run(api.db(), None).await;
        let post = "mcp:notion:create_page";
        allow_unattended(api.db(), post).await;
        factory_stream(api.db()).await;

        let request = |text: &str| json!({ "channel": "#billing", "text": text });
        assert_eq!(
            decide(
                &api,
                &run,
                post,
                request(&format!("Could someone review {PR_URL}?"))
            )
            .await,
            Ask
        );
        assert_eq!(
            decide(&api, &run, post, request("Review please: acme/billing#12")).await,
            Ask
        );
        assert_eq!(
            decide(&api, &run, post, request("Review please: acme/billing#40")).await,
            Run
        );
    }

    #[tokio::test]
    async fn posts_an_agreed_message_that_names_a_factory_pr_once() {
        let api = Api::new().await;
        let run = run(api.db(), None).await;
        let post = "mcp:work:slack_post_message";
        allow_unattended(api.db(), post).await;
        factory_stream(api.db()).await;
        let args = json!({ "channel_id": "C1", "text": format!("Could you review {PR_URL}?") });
        assert_eq!(decide(&api, &run, post, args.clone()).await, Ask);
        let asked = ask_question(
            api.db(),
            &QuestionInput {
                action: Some(post.into()),
                tool_args: Some(args.clone()),
                tool_hash: Some("h".into()),
                ..QuestionInput::question("Send this message?")
            },
        )
        .await
        .unwrap();
        answer(api.db(), asked.id, SEND_IT).await;

        assert_eq!(decide(&api, &run, post, args.clone()).await, Run);
        assert_eq!(decide(&api, &run, post, args).await, Ask);
    }

    /// The billing repo, registered.
    async fn billing_repo(db: &PgPool) -> Uuid {
        sqlx::query_scalar(
            "INSERT INTO repos (name, owner, repo, clone_url, primary_clone_path)
             VALUES ('billing', 'acme', 'billing', 'git@github.com:acme/billing.git', $1)
             RETURNING id",
        )
        .bind(crate::common::features::clone_path(db, "billing"))
        .fetch_one(db)
        .await
        .unwrap()
    }

    /// A factory run that opened PR 12 on the billing repo.
    async fn factory_run(db: &PgPool, repo: Uuid, status: &str, node_id: Option<&str>) {
        sqlx::query(
            "WITH run AS (
                INSERT INTO factory_runs
                    (repo_id, source_kind, source_number, source_title, source_body, source_url,
                     position, status)
                VALUES ($1, 'github_issue', 7, 'Ticket', 'Do it.',
                    'https://github.com/acme/billing/issues/7', 1, $2)
                RETURNING id, repo_id)
             INSERT INTO factory_tickets (run_id, repo_id, status, pr_number, pr_url, pr_node_id)
             SELECT id, repo_id, CASE $2 WHEN 'building' THEN 'build' ELSE $2 END, 12, $3, $4
             FROM run",
        )
        .bind(repo)
        .bind(status)
        .bind(PR_URL)
        .bind(node_id)
        .execute(db)
        .await
        .unwrap();
    }

    /// The workspace, on a stream the user made, with PR 12 as its own PR.
    async fn workspace_with_pr(db: &PgPool) {
        seed_workspace(db, 5).await;
        let repo = billing_repo(db).await;
        let workspace_repo: Uuid = sqlx::query_scalar(
            "INSERT INTO workspace_repos (workspace_id, repo_id, branch, base_branch, worktree_path)
             VALUES ($1, $2, 'fix', 'main', '/tmp/ws/billing') RETURNING id",
        )
        .bind(workspace_id())
        .bind(repo)
        .fetch_one(db)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO workspace_repo_pr (workspace_repo_id, pr_number, pr_url, pr_state)
             VALUES ($1, 12, $2, 'open')",
        )
        .bind(workspace_repo)
        .bind(PR_URL)
        .execute(db)
        .await
        .unwrap();
        stream_linking(db, workspace_ref(), WorkStreamLinkSource::Chat).await;
    }

    #[tokio::test]
    async fn asks_before_any_steering_of_a_session_whose_pr_is_a_factory_pr() {
        let api = Api::new().await;
        let run = run(api.db(), None).await;
        workspace_with_pr(api.db()).await;
        let slash = json!({ "workspaceId": WORKSPACE_ID, "command": "/test" });
        let start = json!({ "workspaceId": WORKSPACE_ID, "prompt": "pick up where you left off" });
        assert_eq!(
            decide(
                &api,
                &run,
                "send_workspace_instruction",
                steer("fix the failing test")
            )
            .await,
            Run
        );
        assert_eq!(
            decide(&api, &run, "start_workspace_session", start.clone()).await,
            Run
        );

        factory_stream(api.db()).await;
        for told in [
            "fix the failing test",
            "Mark the PR ready for review",
            "Squash-merge the PR now that CI is green",
        ] {
            assert_eq!(
                decide(&api, &run, "send_workspace_instruction", steer(told)).await,
                Ask,
                "{told}"
            );
        }
        assert_eq!(
            decide(&api, &run, "send_workspace_slash_command", slash).await,
            Ask
        );
        assert_eq!(
            decide(&api, &run, "start_workspace_session", start.clone()).await,
            Ask
        );

        // Once the user links the PR in a chat, the session is theirs to steer again.
        stream_linking(api.db(), factory_pr(), WorkStreamLinkSource::Chat).await;
        assert_eq!(
            decide(
                &api,
                &run,
                "send_workspace_instruction",
                steer("fix the failing test")
            )
            .await,
            Run
        );
        assert_eq!(
            decide(&api, &run, "start_workspace_session", start).await,
            Run
        );
    }

    #[tokio::test]
    async fn finds_the_pr_under_any_key_at_any_depth_but_only_its_own_number_and_repo() {
        let api = Api::new().await;
        let run = run(api.db(), None).await;
        let tool = "mcp:github:update_issue";
        allow_unattended(api.db(), tool).await;
        factory_stream(api.db()).await;

        let asks = [
            json!({ "repository_owner": "ACME", "repository_name": "Billing", "issue_number": "12" }),
            json!({ "pr": { "repository": { "owner": "acme", "name": "billing" }, "number": 12 } }),
            json!({ "target": "acme/billing", "items": [{ "id": 12 }] }),
            json!({ "method": "PUT", "path": "/repos/acme/billing/pulls/12/merge" }),
            json!({ "endpoint": "repos/acme/billing/pulls/12/reviews" }),
            json!({ "url": "https://api.github.com/repos/acme/billing/issues/12/labels" }),
            json!({ "body": "see https://github.com/acme/billing/issues/12#issuecomment-1" }),
        ];
        for args in asks {
            assert_eq!(decide(&api, &run, tool, args.clone()).await, Ask, "{args}");
        }
        let runs = [
            json!({ "repository_owner": "acme", "repository_name": "billing", "issue_number": 120 }),
            json!({ "owner": "acme", "repo": "billing-v2", "number": 12 }),
            json!({ "owner": "acme", "repo": "ledger", "number": 12 }),
            json!({ "target": "acme/billing-v2", "number": 12 }),
            // A number inside free text isn't a key's value.
            json!({ "repo": "acme/billing", "text": "12 tests failed" }),
            json!({ "path": "/repos/acme/billing/pulls/120/merge" }),
            json!({ "url": "https://github.com/acme/billing/pull/120" }),
            json!({ "text": "acme/billing#120 and acme/ledger#12" }),
        ];
        for args in runs {
            assert_eq!(decide(&api, &run, tool, args.clone()).await, Run, "{args}");
        }
    }

    #[tokio::test]
    async fn asks_for_a_pr_a_factory_run_has_open_even_with_no_link_and_matches_its_node_id() {
        let api = Api::new().await;
        let run = run(api.db(), None).await;
        let tool = "mcp:github:graphql";
        allow_unattended(api.db(), tool).await;
        let repo = billing_repo(api.db()).await;
        let mutation = |node: &str| {
            json!({ "query": format!(
                "mutation {{ markPullRequestReadyForReview(input: {{pullRequestId: \"{node}\"}}) {{ clientMutationId }} }}"
            ) })
        };
        assert_eq!(decide(&api, &run, tool, pr_args(12)).await, Run);

        factory_run(api.db(), repo, "pr_open", Some("PR_kwDOAbc123")).await;
        assert_eq!(decide(&api, &run, tool, pr_args(12)).await, Ask);
        assert_eq!(
            decide(&api, &run, tool, mutation("PR_kwDOAbc123")).await,
            Ask
        );
        assert_eq!(
            decide(&api, &run, tool, mutation("PR_kwDOOther")).await,
            Run
        );
        assert_eq!(decide(&api, &run, tool, pr_args(13)).await, Run);
    }

    #[tokio::test]
    async fn asks_about_a_factory_pr_in_azure_devops_until_the_user_links_it() {
        let api = Api::new().await;
        let run = run(api.db(), None).await;
        let tool = "mcp:azure:update_pull_request";
        allow_unattended(api.db(), tool).await;
        let repo = billing_repo(api.db()).await;
        factory_run(api.db(), repo, "pr_open", None).await;
        let url = "https://dev.azure.com/acme/Shop/_git/billing/pullrequest/12";
        sqlx::query("UPDATE repos SET owner = 'Shop', clone_url = 'git@ssh.dev.azure.com:v3/acme/Shop/billing'")
            .execute(api.db())
            .await
            .unwrap();
        sqlx::query("UPDATE factory_tickets SET pr_url = $1")
            .bind(url)
            .execute(api.db())
            .await
            .unwrap();
        // Azure's tools take a repo's GUID as well as its name.
        let by_id = |id: i64| json!({ "repositoryId": Uuid::new_v4(), "pullRequestId": id });
        let by_url = json!({ "url": format!("{url}?_a=files") });
        assert_eq!(decide(&api, &run, tool, by_id(12)).await, Ask);
        assert_eq!(decide(&api, &run, tool, by_url).await, Ask);
        assert_eq!(decide(&api, &run, tool, by_id(13)).await, Run);

        let link = WorkStreamLinkRef::Pr {
            provider: PrProvider::Azure,
            url: url.into(),
        };
        stream_linking(api.db(), link, WorkStreamLinkSource::Chat).await;
        assert_eq!(decide(&api, &run, tool, by_id(12)).await, Run);
    }

    #[tokio::test]
    async fn asks_for_a_pr_whatever_its_runs_status() {
        for status in ["building", "failed", "merged"] {
            let api = Api::new().await;
            let run = run(api.db(), None).await;
            let tool = "mcp:github:merge_pull_request";
            allow_unattended(api.db(), tool).await;
            let repo = billing_repo(api.db()).await;
            factory_run(api.db(), repo, status, Some("PR_kwDOAbc123")).await;
            assert_eq!(decide(&api, &run, tool, pr_args(12)).await, Ask, "{status}");
        }
    }

    #[tokio::test]
    async fn a_bare_pr_number_counts_on_a_tool_scoped_to_the_repo() {
        let api = Api::new().await;
        let run = run(api.db(), None).await;
        let repo = billing_repo(api.db()).await;
        factory_run(api.db(), repo, "pr_open", None).await;
        let bare = json!({ "pull_number": 12 });
        for tool in ["mcp:billing:merge_pull_request", "mcp:github:billing_merge"] {
            allow_unattended(api.db(), tool).await;
            assert_eq!(decide(&api, &run, tool, bare.clone()).await, Ask, "{tool}");
        }
        for tool in ["mcp:github:merge_pull_request", "mcp:billingx:merge"] {
            allow_unattended(api.db(), tool).await;
            assert_eq!(decide(&api, &run, tool, bare.clone()).await, Run, "{tool}");
        }
    }

    #[tokio::test]
    async fn keeps_asking_once_the_factory_stream_is_closed() {
        let api = Api::new().await;
        let run = run(api.db(), None).await;
        let tool = "mcp:github:merge_pull_request";
        allow_unattended(api.db(), tool).await;
        let stream = factory_stream(api.db()).await;
        for status in [WorkStreamStatus::Done, WorkStreamStatus::Dropped] {
            update_stream(
                api.db(),
                stream,
                UpdateStreamInput {
                    status: Some(status),
                    ..UpdateStreamInput::default()
                },
                UpdateOptions::default(),
            )
            .await
            .unwrap();
            assert_eq!(
                decide(&api, &run, tool, pr_args(12)).await,
                Ask,
                "{status:?}"
            );
        }
        // A chat link on a closed stream isn't the user handing it over.
        let chat = stream_linking(api.db(), factory_pr(), WorkStreamLinkSource::Chat).await;
        update_stream(
            api.db(),
            chat,
            UpdateStreamInput {
                status: Some(WorkStreamStatus::Done),
                ..UpdateStreamInput::default()
            },
            UpdateOptions::default(),
        )
        .await
        .unwrap();
        assert_eq!(decide(&api, &run, tool, pr_args(12)).await, Ask);
    }

    #[tokio::test]
    async fn read_names_that_also_merge_review_or_comment_are_not_exempt() {
        let api = Api::new().await;
        let run = run(api.db(), None).await;
        factory_stream(api.db()).await;
        for tool in [
            "mcp:github:get_and_merge_pr",
            "mcp:github:list_reviews",
            "mcp:github:get_merge_status",
            "mcp:github:getReadyState",
            "mcp:github:fetch_comments",
            "mcp:github:list_closed_prs",
        ] {
            allow_unattended(api.db(), tool).await;
            assert_eq!(decide(&api, &run, tool, pr_args(12)).await, Ask, "{tool}");
        }
        for tool in ["mcp:github:get_pull_request", "mcp:github:list_files"] {
            allow_unattended(api.db(), tool).await;
            assert_eq!(decide(&api, &run, tool, pr_args(12)).await, Run, "{tool}");
        }
    }
}
