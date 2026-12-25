//! Shipping a PR the user marked safe to ship: [`is_safe_to_ship_call`] and
//! what still waits for them.

use yarvis_server::features::heads_down::policy::{
    CallDecision, DecideOptions, decide_call, is_safe_to_ship_call,
};
use yarvis_server::features::work_streams::service::{
    UpdateOptions, UpdateStreamInput, get_stream, update_stream,
};
use yarvis_server::features::work_streams::ship::{PrState, PrStateCheck, ShipPr, initial_ship};
use yarvis_server::features::work_streams::types::{
    PrProvider, SafeToShip, ShipStage, WorkStreamShip, WorkStreamStatus,
};

use super::*;

const MERGE_TOOL: &str = "mcp:github:merge_pull_request";
const PR_URL: &str = "https://github.com/acme/billing/pull/12";

fn head_at(sha: &str) -> PrStateCheck {
    let sha = sha.to_string();
    Arc::new(move |_, _| {
        let head_sha = sha.clone();
        Box::pin(async move {
            Ok(PrState {
                merged: false,
                head_sha,
            })
        })
    })
}

fn unreadable() -> PrStateCheck {
    Arc::new(|_, _| Box::pin(async { Err("no token".to_string()) }))
}

fn steer(instruction: &str) -> Value {
    json!({ "workspaceId": WORKSPACE_ID, "instruction": instruction })
}

/// A ship stream for acme/billing#12 at `stage`, marked safe to ship at abc123.
async fn marked_stream(db: &PgPool, stage: ShipStage) -> Uuid {
    let ship = WorkStreamShip {
        stage,
        safe_to_ship: Some(SafeToShip {
            head_sha: "abc123".into(),
            at: "2026-11-23T10:00:00.000Z".into(),
        }),
        ..initial_ship(ShipPr {
            repo: "acme/billing".into(),
            number: 12,
            url: PR_URL.into(),
        })
    };
    create_stream(
        db,
        CreateStreamInput {
            ship: Some(ship),
            ..CreateStreamInput::new("Ship acme/billing#12")
        },
    )
    .await
    .unwrap()
    .id
}

async fn is_safe(api: &Api, check: PrStateCheck, tool: &str, args: Value) -> bool {
    is_safe_to_ship_call(api.db(), &check, tool, &args)
        .await
        .unwrap()
}

async fn mark_of(api: &Api, id: Uuid) -> Option<SafeToShip> {
    get_stream(api.db(), id)
        .await
        .unwrap()
        .unwrap()
        .stream
        .ship
        .unwrap()
        .safe_to_ship
}

/// The workspace, with acme/billing#12 opened from its own branch.
async fn workspace_with_own_pr(db: &PgPool, dismissed: bool) {
    seed_workspace(db, 60).await;
    sqlx::query(
        "WITH repo AS (
             INSERT INTO repos (name, owner, repo, clone_url, primary_clone_path)
             VALUES ('billing', 'acme', 'billing', 'git@github.com:acme/billing.git', '/tmp/billing')
             RETURNING id),
         wr AS (
             INSERT INTO workspace_repos (workspace_id, repo_id, branch, base_branch, worktree_path)
             SELECT $1, id, 'yarvis/billing', 'main', '/tmp/ws/billing' FROM repo
             RETURNING id)
         INSERT INTO workspace_repo_pr (workspace_repo_id, pr_number, pr_url, head_branch, dismissed)
         SELECT id, 12, $2, 'yarvis/billing', $3 FROM wr",
    )
    .bind(workspace_id())
    .bind(PR_URL)
    .bind(dismissed)
    .execute(db)
    .await
    .unwrap();
}

#[tokio::test]
async fn counts_a_merge_of_the_marked_pr_at_its_merge_stage_and_nothing_else() {
    let api = Api::new().await;
    marked_stream(api.db(), ShipStage::Merge).await;
    assert!(is_safe(&api, head_at("abc123"), MERGE_TOOL, pr_args(12)).await);
    assert!(!is_safe(&api, head_at("abc123"), MERGE_TOOL, pr_args(13)).await);
    let other_repo = json!({ "owner": "acme", "repo": "api", "pullNumber": 12 });
    assert!(!is_safe(&api, head_at("abc123"), MERGE_TOOL, other_repo).await);
    // No repo named, so it can't be shown to be this PR.
    let bare = json!({ "pullNumber": 12 });
    assert!(!is_safe(&api, head_at("abc123"), MERGE_TOOL, bare).await);
    // Not a merge, so not a call the mark is for.
    let read = "mcp:github:get_pull_request";
    assert!(!is_safe(&api, head_at("abc123"), read, pr_args(12)).await);
}

#[tokio::test]
async fn drops_the_mark_once_the_pr_has_a_new_head_and_keeps_it_when_github_cant_say() {
    let api = Api::new().await;
    let id = marked_stream(api.db(), ShipStage::Merge).await;
    assert!(!is_safe(&api, unreadable(), MERGE_TOOL, pr_args(12)).await);
    assert!(mark_of(&api, id).await.is_some());

    assert!(!is_safe(&api, head_at("def456"), MERGE_TOOL, pr_args(12)).await);
    assert_eq!(mark_of(&api, id).await, None);
    assert!(!is_safe(&api, head_at("abc123"), MERGE_TOOL, pr_args(12)).await);
}

#[tokio::test]
async fn leaves_the_stages_before_the_merge_to_the_usual_rules() {
    let api = Api::new().await;
    marked_stream(api.db(), ShipStage::Ci).await;
    workspace_with_own_pr(api.db(), false).await;
    assert!(!is_safe(&api, head_at("abc123"), MERGE_TOOL, pr_args(12)).await);
    let tool = "send_workspace_instruction";
    assert!(!is_safe(&api, head_at("abc123"), tool, steer("Squash-merge PR #12")).await);
    assert!(!is_safe(&api, head_at("abc123"), tool, steer("fix the failing test")).await);
}

#[tokio::test]
async fn merges_through_the_prs_workspace_only_at_the_merge_stage_and_deploys_only_after() {
    let api = Api::new().await;
    let id = marked_stream(api.db(), ShipStage::Merge).await;
    workspace_with_own_pr(api.db(), false).await;
    let tool = "send_workspace_instruction";
    let safe = async |args: Value| is_safe(&api, head_at("abc123"), tool, args).await;
    assert!(safe(steer("Squash-merge PR #12")).await);
    assert!(!safe(steer("deploy the billing service")).await);

    let ship = get_stream(api.db(), id)
        .await
        .unwrap()
        .unwrap()
        .stream
        .ship
        .unwrap();
    update_stream(
        api.db(),
        id,
        UpdateStreamInput {
            ship: Some(Some(WorkStreamShip {
                stage: ShipStage::Deploy,
                ..ship
            })),
            ..UpdateStreamInput::default()
        },
        UpdateOptions::default(),
    )
    .await
    .unwrap();
    assert!(safe(steer("deploy the billing service")).await);
    assert!(!safe(steer("Squash-merge PR #12")).await);
}

#[tokio::test]
async fn counts_instructions_to_the_prs_workspace_that_name_no_other_pr_or_change_its_code() {
    let api = Api::new().await;
    marked_stream(api.db(), ShipStage::Deploy).await;
    workspace_with_own_pr(api.db(), false).await;
    let tool = "send_workspace_instruction";
    let safe = async |args: Value| is_safe(&api, head_at("abc123"), tool, args).await;
    assert!(safe(steer("deploy the billing service")).await);
    assert!(safe(steer("check acme/billing#12 rolled out")).await);
    assert!(!safe(steer("look at acme/api#5 too")).await);
    assert!(!safe(steer("check #12 and #13")).await);
    assert!(!safe(steer("fix the config, push it, then deploy")).await);
    assert!(!safe(steer("commit the hotfix")).await);
    let elsewhere = json!({
        "workspaceId": "22222222-2222-4222-8222-222222222222",
        "instruction": "deploy the billing service",
    });
    assert!(!safe(elsewhere).await);
    let start = json!({ "workspaceId": WORKSPACE_ID });
    assert!(is_safe(&api, head_at("abc123"), "start_workspace_session", start).await);
}

#[tokio::test]
async fn finds_the_prs_workspace_by_its_own_branch_not_by_a_link() {
    let api = Api::new().await;
    let id = marked_stream(api.db(), ShipStage::Deploy).await;
    seed_workspace(api.db(), 60).await;
    link_to_stream(api.db(), id, LinkToStreamInput::new(workspace_ref()))
        .await
        .unwrap();
    let args = steer("deploy the billing service");
    let tool = "send_workspace_instruction";
    assert!(!is_safe(&api, head_at("abc123"), tool, args).await);
}

#[tokio::test]
async fn doesnt_count_a_pr_the_user_unlinked_from_the_workspace() {
    let api = Api::new().await;
    marked_stream(api.db(), ShipStage::Deploy).await;
    workspace_with_own_pr(api.db(), true).await;
    let args = steer("deploy the billing service");
    assert!(!is_safe(&api, head_at("abc123"), "send_workspace_instruction", args).await);
}

#[tokio::test]
async fn doesnt_count_a_workspace_with_another_pr_of_its_own() {
    let api = Api::new().await;
    marked_stream(api.db(), ShipStage::Deploy).await;
    workspace_with_own_pr(api.db(), false).await;
    let args = steer("deploy the billing service");
    let tool = "send_workspace_instruction";
    assert!(is_safe(&api, head_at("abc123"), tool, args.clone()).await);
    sqlx::query(
        "INSERT INTO workspace_repo_pr (workspace_repo_id, pr_number, pr_url, head_branch)
         SELECT id, 13, 'https://github.com/acme/billing/pull/13', branch FROM workspace_repos",
    )
    .execute(api.db())
    .await
    .unwrap();
    assert!(!is_safe(&api, head_at("abc123"), tool, args).await);
}

#[tokio::test]
async fn ignores_a_paused_or_closed_stream() {
    let api = Api::new().await;
    let id = marked_stream(api.db(), ShipStage::Merge).await;
    let patch = async |p: UpdateStreamInput| {
        update_stream(api.db(), id, p, UpdateOptions::default())
            .await
            .unwrap();
    };
    patch(UpdateStreamInput {
        paused: Some(true),
        ..UpdateStreamInput::default()
    })
    .await;
    assert!(!is_safe(&api, head_at("abc123"), MERGE_TOOL, pr_args(12)).await);
    patch(UpdateStreamInput {
        paused: Some(false),
        status: Some(WorkStreamStatus::Dropped),
        ..UpdateStreamInput::default()
    })
    .await;
    assert!(!is_safe(&api, head_at("abc123"), MERGE_TOOL, pr_args(12)).await);
}

mod what_still_asks {
    use super::*;

    fn safe() -> DecideOptions {
        DecideOptions {
            safe_to_ship: true,
            ..DecideOptions::default()
        }
    }

    async fn decide(api: &Api, tool: &str, args: Value, opts: DecideOptions) -> CallDecision {
        let run = run(api.db(), None).await;
        decide_call(&api.state, api.db(), &run, tool, Some("h"), &args, opts)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn runs_a_deploy_instruction_that_would_otherwise_ask() {
        let api = Api::new().await;
        let args = steer("deploy the billing service");
        let tool = "send_workspace_instruction";
        assert_eq!(
            decide(&api, tool, args.clone(), DecideOptions::default()).await,
            CallDecision::Ask
        );
        assert_eq!(decide(&api, tool, args, safe()).await, CallDecision::Run);
        assert_eq!(
            decide(&api, MERGE_TOOL, pr_args(12), safe()).await,
            CallDecision::Run
        );
    }

    #[tokio::test]
    async fn merges_with_a_tool_rated_high_which_otherwise_always_asks() {
        let api = Api::new().await;
        list_tool(api.db(), MERGE_TOOL, true, Some(ToolRisk::High)).await;
        assert_eq!(
            decide(&api, MERGE_TOOL, pr_args(12), DecideOptions::default()).await,
            CallDecision::Ask
        );
        assert_eq!(
            decide(&api, MERGE_TOOL, pr_args(12), safe()).await,
            CallDecision::Run
        );
    }

    #[tokio::test]
    async fn asks_before_a_revert_by_instruction_or_tool() {
        let api = Api::new().await;
        let revert = steer("revert PR #12 on main");
        assert_eq!(
            decide(&api, "send_workspace_instruction", revert, safe()).await,
            CallDecision::Ask
        );
        let tool = "mcp:deploys:revert_deploy";
        assert_eq!(
            decide(&api, tool, json!({ "id": 1 }), safe()).await,
            CallDecision::Ask
        );
    }

    #[tokio::test]
    async fn asks_before_a_merge_out_of_hours_or_held_for_feedback() {
        let api = Api::new().await;
        let off_hours = DecideOptions {
            within_working_hours: false,
            ..safe()
        };
        assert_eq!(
            decide(&api, MERGE_TOOL, pr_args(12), off_hours).await,
            CallDecision::Ask
        );
        let held = DecideOptions {
            merge_held: true,
            ..safe()
        };
        assert_eq!(
            decide(&api, MERGE_TOOL, pr_args(12), held).await,
            CallDecision::Ask
        );
    }

    #[tokio::test]
    async fn asks_about_a_factory_pr_until_the_user_links_it_in_a_chat() {
        let api = Api::new().await;
        workspace_with_own_pr(api.db(), false).await;
        let tool = "send_workspace_instruction";
        let deploy = steer("deploy the billing service");
        let pr = || WorkStreamLinkRef::Pr {
            provider: PrProvider::Github,
            url: PR_URL.into(),
        };
        stream_linking(api.db(), pr(), WorkStreamLinkSource::Factory).await;
        assert_eq!(
            decide(&api, MERGE_TOOL, pr_args(12), safe()).await,
            CallDecision::Ask
        );
        assert_eq!(
            decide(&api, tool, deploy.clone(), safe()).await,
            CallDecision::Ask
        );

        stream_linking(api.db(), pr(), WorkStreamLinkSource::Chat).await;
        assert_eq!(
            decide(&api, MERGE_TOOL, pr_args(12), safe()).await,
            CallDecision::Run
        );
        assert_eq!(decide(&api, tool, deploy, safe()).await, CallDecision::Run);
    }

    #[tokio::test]
    async fn still_refuses_what_a_pass_never_runs() {
        let api = Api::new().await;
        assert_eq!(
            decide(&api, "remember", json!({ "text": "x" }), safe()).await,
            CallDecision::Refuse
        );
    }
}

#[tokio::test]
async fn a_pass_merges_the_marked_pr_without_asking_while_it_is_at_the_marked_commit() {
    let api = Api::new().await;
    let run = run(api.db(), None).await;
    let id = marked_stream(api.db(), ShipStage::Merge).await;
    let questions = async || count(api.db(), "SELECT count(*) FROM heads_down_questions").await;

    let unchecked = Hooks::new(&api, &run, PassHookOptions::default());
    unchecked.request("m1", MERGE_TOOL, pr_args(12)).await;
    assert!(!approved(&api, "m1").await);
    assert_eq!(questions().await, 1);

    let at = |sha: &str| {
        Hooks::new(
            &api,
            &run,
            PassHookOptions {
                check_pr: Some(head_at(sha)),
                ..PassHookOptions::default()
            },
        )
    };
    at("abc123").request("m2", MERGE_TOOL, pr_args(12)).await;
    assert!(approved(&api, "m2").await);
    at("abc123").request("m3", MERGE_TOOL, pr_args(13)).await;
    assert!(!approved(&api, "m3").await);

    at("def456").request("m4", MERGE_TOOL, pr_args(12)).await;
    assert!(!approved(&api, "m4").await);
    assert_eq!(mark_of(&api, id).await, None);
}
