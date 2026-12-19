//! Shipping a PR the user marked safe to ship: [`is_safe_to_ship_call`] and
//! what still waits for them.

use yarvis_server::features::heads_down::policy::{
    CallDecision, DecideOptions, decide_call, is_safe_to_ship_call,
};
use yarvis_server::features::work_streams::service::{
    UpdateOptions, UpdateStreamInput, get_stream, update_stream,
};
use yarvis_server::features::work_streams::ship::{PrState, PrStateCheck, ShipPr, initial_ship};
use yarvis_server::features::work_streams::types::{SafeToShip, ShipStage, WorkStreamShip};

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

/// [`marked_stream`], with the workspace linked to it in a chat.
async fn marked_stream_with_workspace(db: &PgPool, stage: ShipStage) -> Uuid {
    let id = marked_stream(db, stage).await;
    link_to_stream(db, id, LinkToStreamInput::new(workspace_ref()))
        .await
        .unwrap();
    id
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
    assert!(
        !is_safe(
            &api,
            head_at("abc123"),
            MERGE_TOOL,
            json!({ "pullNumber": 12 })
        )
        .await
    );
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
async fn waits_for_the_merge_stage_before_a_merge() {
    let api = Api::new().await;
    marked_stream_with_workspace(api.db(), ShipStage::Ci).await;
    assert!(!is_safe(&api, head_at("abc123"), MERGE_TOOL, pr_args(12)).await);
    let tool = "send_workspace_instruction";
    assert!(!is_safe(&api, head_at("abc123"), tool, steer("Squash-merge PR #12")).await);
    assert!(is_safe(&api, head_at("abc123"), tool, steer("fix the failing test")).await);
}

#[tokio::test]
async fn counts_instructions_to_the_prs_workspace_that_name_no_other_pr() {
    let api = Api::new().await;
    marked_stream_with_workspace(api.db(), ShipStage::Deploy).await;
    let tool = "send_workspace_instruction";
    let safe = async |args: Value| is_safe(&api, head_at("abc123"), tool, args).await;
    assert!(safe(steer("deploy the billing service")).await);
    assert!(safe(steer("check acme/billing#12 rolled out")).await);
    assert!(!safe(steer("look at acme/api#5 too")).await);
    assert!(!safe(steer("check #13")).await);
    let elsewhere = json!({
        "workspaceId": "22222222-2222-4222-8222-222222222222",
        "instruction": "deploy the billing service",
    });
    assert!(!safe(elsewhere).await);
    let start = json!({ "workspaceId": WORKSPACE_ID });
    assert!(is_safe(&api, head_at("abc123"), "start_workspace_session", start).await);
}

#[tokio::test]
async fn finds_the_prs_workspace_by_its_own_branch_or_a_link_the_user_made() {
    let api = Api::new().await;
    let id = marked_stream(api.db(), ShipStage::Deploy).await;
    let tool = "send_workspace_instruction";
    let args = steer("deploy the billing service");
    // A link a pass made doesn't count.
    link_to_stream(
        api.db(),
        id,
        LinkToStreamInput {
            created_by: WorkStreamLinkSource::HeadsDown,
            ..LinkToStreamInput::new(workspace_ref())
        },
    )
    .await
    .unwrap();
    assert!(!is_safe(&api, head_at("abc123"), tool, args.clone()).await);

    workspace_with_own_pr(api.db(), false).await;
    assert!(is_safe(&api, head_at("abc123"), tool, args).await);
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
async fn ignores_a_paused_stream() {
    let api = Api::new().await;
    let id = marked_stream(api.db(), ShipStage::Merge).await;
    update_stream(
        api.db(),
        id,
        UpdateStreamInput {
            paused: Some(true),
            ..UpdateStreamInput::default()
        },
        UpdateOptions::default(),
    )
    .await
    .unwrap();
    assert!(!is_safe(&api, head_at("abc123"), MERGE_TOOL, pr_args(12)).await);
}

#[tokio::test]
async fn still_asks_before_a_revert_or_a_merge_out_of_hours_or_held_for_feedback() {
    let api = Api::new().await;
    let run = run(api.db(), None).await;
    let decide = async |tool: &str, args: Value, opts: DecideOptions| {
        decide_call(&api.state, api.db(), &run, tool, &args, opts)
            .await
            .unwrap()
    };
    let safe = DecideOptions {
        safe_to_ship: true,
        ..DecideOptions::default()
    };
    let tool = "send_workspace_instruction";
    // Deploying asks on any workspace, even one the loop is pushing.
    assert_eq!(
        decide(
            tool,
            steer("deploy the billing service"),
            DecideOptions::default()
        )
        .await,
        CallDecision::Ask
    );
    assert_eq!(
        decide(tool, steer("deploy the billing service"), safe).await,
        CallDecision::Run
    );
    assert_eq!(
        decide(MERGE_TOOL, pr_args(12), safe).await,
        CallDecision::Run
    );
    assert_eq!(
        decide(tool, steer("revert PR #12 on main"), safe).await,
        CallDecision::Ask
    );
    let off_hours = DecideOptions {
        within_working_hours: false,
        ..safe
    };
    assert_eq!(
        decide(MERGE_TOOL, pr_args(12), off_hours).await,
        CallDecision::Ask
    );
    let held = DecideOptions {
        merge_held: true,
        ..safe
    };
    assert_eq!(
        decide(MERGE_TOOL, pr_args(12), held).await,
        CallDecision::Ask
    );
}

#[tokio::test]
async fn a_pass_merges_the_marked_pr_without_asking() {
    let api = Api::new().await;
    let run = run(api.db(), None).await;
    marked_stream(api.db(), ShipStage::Merge).await;

    let unchecked = Hooks::new(&api, &run, PassHookOptions::default());
    unchecked.request("m1", MERGE_TOOL, pr_args(12)).await;
    assert!(!approved(&api, "m1").await);

    let hooks = Hooks::new(
        &api,
        &run,
        PassHookOptions {
            check_pr: Some(head_at("abc123")),
            ..PassHookOptions::default()
        },
    );
    hooks.request("m2", MERGE_TOOL, pr_args(12)).await;
    assert!(approved(&api, "m2").await);
    hooks.request("m3", MERGE_TOOL, pr_args(13)).await;
    assert!(!approved(&api, "m3").await);
}

#[tokio::test]
async fn doesnt_count_a_workspace_with_another_pr_of_its_own() {
    let api = Api::new().await;
    marked_stream_with_workspace(api.db(), ShipStage::Deploy).await;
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
