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
const SHA: &str = "abc1230000000000000000000000000000000000";
const NEW_SHA: &str = "def4560000000000000000000000000000000000";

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

/// A ship stream for acme/billing#12 at `stage`, marked safe to ship at
/// [`SHA`], with a merge tool that takes the expected head as GitHub's does.
async fn marked_stream(db: &PgPool, stage: ShipStage) -> Uuid {
    let ship = WorkStreamShip {
        stage,
        safe_to_ship: Some(SafeToShip {
            head_sha: SHA.into(),
            at: "2026-11-23T10:00:00.000Z".into(),
        }),
        ..initial_ship(ShipPr {
            repo: "acme/billing".into(),
            number: 12,
            url: PR_URL.into(),
        })
    };
    list_merge_tool(db, MERGE_TOOL, &["expectedHeadSha"]).await;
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

/// Registers an MCP tool whose schema declares `declared`.
async fn list_merge_tool(db: &PgPool, tool: &str, declared: &[&str]) {
    let properties: serde_json::Map<String, Value> = declared
        .iter()
        .map(|key| (key.to_string(), json!({ "type": "string" })))
        .collect();
    list_tool(db, tool, false, None).await;
    sqlx::query("UPDATE agent_tools SET input_schema = $2 WHERE id = $1")
        .bind(tool)
        .bind(json!({ "type": "object", "properties": properties }))
        .execute(db)
        .await
        .unwrap();
}

fn with_arg(mut args: Value, key: &str, value: impl Into<Value>) -> Value {
    args[key] = value.into();
    args
}

/// A merge of acme/billing's PR `number` at the marked commit.
fn merge_args(number: i64) -> Value {
    with_arg(pr_args(number), "expectedHeadSha", SHA)
}

fn merge_command(flags: &str) -> Value {
    steer(&format!("gh pr merge 12 --squash {flags}"))
}

fn match_head_flag() -> String {
    format!("--match-head-commit {SHA}")
}

async fn is_safe(api: &Api, check: PrStateCheck, tool: &str, args: Value) -> bool {
    is_safe_to_ship_call(api.db(), &check, tool, Some("h"), &args)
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

#[tokio::test]
async fn counts_a_merge_of_the_marked_pr_at_its_merge_stage_and_nothing_else() {
    let api = Api::new().await;
    marked_stream(api.db(), ShipStage::Merge).await;
    assert!(is_safe(&api, head_at(SHA), MERGE_TOOL, merge_args(12)).await);
    assert!(!is_safe(&api, head_at(SHA), MERGE_TOOL, merge_args(13)).await);
    let other_repo = json!({
        "owner": "acme", "repo": "api", "pullNumber": 12, "expectedHeadSha": SHA,
    });
    assert!(!is_safe(&api, head_at(SHA), MERGE_TOOL, other_repo).await);
    // No repo named, so it can't be shown to be this PR.
    let bare = json!({ "pullNumber": 12, "expectedHeadSha": SHA });
    assert!(!is_safe(&api, head_at(SHA), MERGE_TOOL, bare).await);
    // Not a merge, so not a call the mark is for.
    let read = "mcp:github:get_pull_request";
    assert!(!is_safe(&api, head_at(SHA), read, merge_args(12)).await);
}

#[tokio::test]
async fn drops_the_mark_once_the_pr_has_a_new_head_and_keeps_it_when_github_cant_say() {
    let api = Api::new().await;
    let id = marked_stream(api.db(), ShipStage::Merge).await;
    assert!(!is_safe(&api, unreadable(), MERGE_TOOL, merge_args(12)).await);
    assert!(mark_of(&api, id).await.is_some());

    assert!(!is_safe(&api, head_at(NEW_SHA), MERGE_TOOL, merge_args(12)).await);
    assert_eq!(mark_of(&api, id).await, None);
    assert!(!is_safe(&api, head_at(SHA), MERGE_TOOL, merge_args(12)).await);
}

#[tokio::test]
async fn leaves_the_stages_before_the_merge_to_the_usual_rules() {
    let api = Api::new().await;
    marked_stream(api.db(), ShipStage::Ci).await;
    workspace_with_own_pr(api.db(), false).await;
    assert!(!is_safe(&api, head_at(SHA), MERGE_TOOL, merge_args(12)).await);
    let tool = "send_workspace_instruction";
    assert!(!is_safe(&api, head_at(SHA), tool, merge_command(&match_head_flag())).await);
    assert!(!is_safe(&api, head_at(SHA), tool, steer("fix the failing test")).await);
}

#[tokio::test]
async fn merges_through_the_prs_workspace_only_at_the_merge_stage_and_deploys_only_after() {
    let api = Api::new().await;
    let id = marked_stream(api.db(), ShipStage::Merge).await;
    workspace_with_own_pr(api.db(), false).await;
    let tool = "send_workspace_instruction";
    let safe = async |args: Value| is_safe(&api, head_at(SHA), tool, args).await;
    assert!(safe(merge_command(&match_head_flag())).await);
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
    assert!(!safe(merge_command(&match_head_flag())).await);
}

#[tokio::test]
async fn counts_instructions_to_the_prs_workspace_that_name_no_other_pr_or_change_its_code() {
    let api = Api::new().await;
    marked_stream(api.db(), ShipStage::Deploy).await;
    workspace_with_own_pr(api.db(), false).await;
    let tool = "send_workspace_instruction";
    let safe = async |args: Value| is_safe(&api, head_at(SHA), tool, args).await;
    assert!(safe(steer("deploy the billing service")).await);
    assert!(safe(steer("check acme/billing#12 rolled out")).await);
    assert!(!safe(steer("look at acme/api#5 too")).await);
    assert!(!safe(steer("check #12 and #13")).await);
    assert!(!safe(steer("fix the config, push it, then deploy")).await);
    for text in [
        "commit the hotfix",
        "finish committing the hotfix, then deploy",
        "deploy after pushing the config fix",
        "deploy once the fix is pushed",
        "try amending the config, then deploy",
        "deploy after rebasing",
        "deploy after cherry-picking the fix",
        "try resetting to the last release, then deploy",
        "start by merging the release branch, then deploy",
        "merge the release branch, then deploy",
        "amend the config, then deploy",
        "rebase, then deploy",
        "cherry-pick the fix, then deploy",
        "reset to the last release, then deploy",
        "get the release branch merged, then deploy",
        "get the release-1.2 branch merged, then deploy",
        "get these in: the release and hotfix branches merged, then deploy",
        "land the hotfix, then deploy",
        "deploy web#12",
    ] {
        assert!(!safe(steer(text)).await, "{text}");
    }
    let slash = json!({ "workspaceId": WORKSPACE_ID, "command": "/merge-default-branch" });
    assert!(!is_safe(&api, head_at(SHA), "send_workspace_slash_command", slash).await);
    let elsewhere = json!({
        "workspaceId": "22222222-2222-4222-8222-222222222222",
        "instruction": "deploy the billing service",
    });
    assert!(!safe(elsewhere).await);
    let start = json!({ "workspaceId": WORKSPACE_ID });
    assert!(is_safe(&api, head_at(SHA), "start_workspace_session", start).await);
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
    assert!(!is_safe(&api, head_at(SHA), tool, args).await);
}

#[tokio::test]
async fn doesnt_count_a_pr_the_user_unlinked_from_the_workspace() {
    let api = Api::new().await;
    marked_stream(api.db(), ShipStage::Deploy).await;
    workspace_with_own_pr(api.db(), true).await;
    let args = steer("deploy the billing service");
    assert!(!is_safe(&api, head_at(SHA), "send_workspace_instruction", args).await);
}

#[tokio::test]
async fn doesnt_count_a_workspace_with_another_pr_of_its_own() {
    let api = Api::new().await;
    marked_stream(api.db(), ShipStage::Deploy).await;
    workspace_with_own_pr(api.db(), false).await;
    let args = steer("deploy the billing service");
    let tool = "send_workspace_instruction";
    assert!(is_safe(&api, head_at(SHA), tool, args.clone()).await);
    add_second_own_pr(api.db()).await;
    assert!(!is_safe(&api, head_at(SHA), tool, args).await);
}

#[tokio::test]
async fn doesnt_count_a_workspace_that_gains_another_pr_while_the_head_is_read() {
    let api = Api::new().await;
    marked_stream(api.db(), ShipStage::Deploy).await;
    workspace_with_own_pr(api.db(), false).await;
    let args = steer("deploy the billing service");
    let tool = "send_workspace_instruction";
    let untouched = head_after(api.db(), |_| async {});
    assert!(is_safe(&api, untouched, tool, args.clone()).await);
    let linked = head_after(api.db(), |db| async move { add_second_own_pr(&db).await });
    assert!(!is_safe(&api, linked, tool, args).await);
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
    assert!(!is_safe(&api, head_at(SHA), MERGE_TOOL, merge_args(12)).await);
    patch(UpdateStreamInput {
        paused: Some(false),
        ..UpdateStreamInput::default()
    })
    .await;
    assert!(is_safe(&api, head_at(SHA), MERGE_TOOL, merge_args(12)).await);

    // Closing through `update_stream` clears the mark, so this is a stream
    // closed with it still on.
    sqlx::query("UPDATE work_streams SET status = 'dropped', closed_at = now() WHERE id = $1")
        .bind(id)
        .execute(api.db())
        .await
        .unwrap();
    assert!(mark_of(&api, id).await.is_some());
    assert!(!is_safe(&api, head_at(SHA), MERGE_TOOL, merge_args(12)).await);
}

/// Reads the marked head, but only after `change` has run on the database, as
/// when the user acts while GitHub is answering.
fn head_after<F>(db: &PgPool, change: impl Fn(PgPool) -> F + Send + Sync + 'static) -> PrStateCheck
where
    F: Future<Output = ()> + Send + 'static,
{
    let db = db.clone();
    Arc::new(move |_, _| {
        let changed = change(db.clone());
        Box::pin(async move {
            changed.await;
            Ok(PrState {
                merged: false,
                head_sha: SHA.into(),
            })
        })
    })
}

#[tokio::test]
async fn doesnt_count_a_stream_the_user_changed_while_the_head_was_read() {
    type Patch = fn(WorkStreamShip) -> UpdateStreamInput;
    let patches: [(&str, Patch); 5] = [
        ("unmarked", |ship| UpdateStreamInput {
            ship: Some(Some(WorkStreamShip {
                safe_to_ship: None,
                ..ship
            })),
            ..UpdateStreamInput::default()
        }),
        ("marked at another commit", |ship| UpdateStreamInput {
            ship: Some(Some(WorkStreamShip {
                safe_to_ship: Some(SafeToShip {
                    head_sha: NEW_SHA.into(),
                    at: "2026-11-23T10:05:00.000Z".into(),
                }),
                ..ship
            })),
            ..UpdateStreamInput::default()
        }),
        ("paused", |_| UpdateStreamInput {
            paused: Some(true),
            ..UpdateStreamInput::default()
        }),
        ("closed", |_| UpdateStreamInput {
            status: Some(WorkStreamStatus::Dropped),
            ..UpdateStreamInput::default()
        }),
        ("moved to another stage", |ship| UpdateStreamInput {
            ship: Some(Some(WorkStreamShip {
                stage: ShipStage::Feedback,
                ..ship
            })),
            ..UpdateStreamInput::default()
        }),
    ];
    let mut still_counted = Vec::new();
    for (name, patch) in patches {
        let api = Api::new().await;
        let id = marked_stream(api.db(), ShipStage::Merge).await;
        let untouched = head_after(api.db(), |_| async {});
        assert!(
            is_safe(&api, untouched, MERGE_TOOL, merge_args(12)).await,
            "{name}: counts before the change"
        );
        let check = head_after(api.db(), move |db| async move {
            let ship = get_stream(&db, id).await.unwrap().unwrap().stream.ship;
            update_stream(&db, id, patch(ship.unwrap()), UpdateOptions::default())
                .await
                .unwrap();
        });
        if is_safe(&api, check, MERGE_TOOL, merge_args(12)).await {
            still_counted.push(name);
        }
    }
    assert_eq!(still_counted, Vec::<&str>::new());
}

#[tokio::test]
async fn asks_about_an_instruction_to_ship_or_land_the_pr_after_its_merge() {
    let api = Api::new().await;
    marked_stream(api.db(), ShipStage::Deploy).await;
    workspace_with_own_pr(api.db(), false).await;
    let tool = "send_workspace_instruction";
    let safe = async |args: Value| is_safe(&api, head_at(SHA), tool, args).await;
    assert!(safe(steer("deploy PR #12")).await);
    assert!(safe(steer("now that PR #12 is merged, deploy it")).await);
    for text in ["get PR #12 merged", "land PR #12", "ship PR #12"] {
        assert!(!safe(steer(text)).await, "{text}");
    }
}

#[tokio::test]
async fn covers_a_merge_tool_only_when_it_names_the_marked_commit() {
    let api = Api::new().await;
    marked_stream(api.db(), ShipStage::Merge).await;
    let safe = async |tool: &str, args: Value| is_safe(&api, head_at(SHA), tool, args).await;
    assert!(safe(MERGE_TOOL, merge_args(12)).await);

    let bare = pr_args(12);
    assert!(!safe(MERGE_TOOL, bare.clone()).await);
    let named = |sha: &str| with_arg(bare.clone(), "expectedHeadSha", sha);
    assert!(!safe(MERGE_TOOL, named(NEW_SHA)).await);
    assert!(!safe(MERGE_TOOL, named(&SHA[..7])).await);
    assert!(!safe(MERGE_TOOL, named("")).await);
    for key in ["commit_title", "commit_message", "head"] {
        let tool = format!("mcp:{key}:merge_pull_request");
        list_merge_tool(api.db(), &tool, &[key]).await;
        assert!(
            !safe(&tool, with_arg(bare.clone(), key, SHA)).await,
            "{key}"
        );
    }
    // GitHub's server doesn't take `sha`, so it would merge any head.
    assert!(!safe(MERGE_TOOL, with_arg(bare.clone(), "sha", SHA)).await);

    for key in ["sha", "expected_head_sha"] {
        let tool = format!("mcp:{key}:merge_pull_request");
        assert!(
            !safe(&tool, with_arg(bare.clone(), key, SHA)).await,
            "{key}"
        );
        list_merge_tool(api.db(), &tool, &[key]).await;
        assert!(safe(&tool, with_arg(bare.clone(), key, SHA)).await, "{key}");
        assert!(
            !safe(&tool, with_arg(bare.clone(), key, NEW_SHA)).await,
            "{key}"
        );
    }
}

#[tokio::test]
async fn doesnt_cover_a_merge_whose_arguments_name_two_commits() {
    let api = Api::new().await;
    marked_stream(api.db(), ShipStage::Merge).await;
    list_merge_tool(api.db(), MERGE_TOOL, &["expectedHeadSha", "sha"]).await;
    let safe = async |args: Value| is_safe(&api, head_at(SHA), MERGE_TOOL, args).await;
    assert!(safe(with_arg(merge_args(12), "sha", SHA)).await);
    assert!(!safe(with_arg(merge_args(12), "sha", NEW_SHA)).await);
}

#[tokio::test]
async fn doesnt_trust_a_merge_tool_whose_definition_changed() {
    let api = Api::new().await;
    marked_stream(api.db(), ShipStage::Merge).await;
    let merges = async |hash| {
        is_safe_to_ship_call(api.db(), &head_at(SHA), MERGE_TOOL, hash, &merge_args(12))
            .await
            .unwrap()
    };
    assert!(merges(Some("h")).await);
    assert!(!merges(Some("other")).await);
    assert!(!merges(None).await);
}

#[tokio::test]
async fn doesnt_cover_a_tool_that_merges_later() {
    let api = Api::new().await;
    marked_stream(api.db(), ShipStage::Merge).await;
    let safe = async |tool: &str, args: Value| is_safe(&api, head_at(SHA), tool, args).await;
    for name in [
        "enable_auto_merge",
        "enablePullRequestAutoMerge",
        "add_to_merge_queue",
        "enqueue_pull_request",
        "merge_when_ready",
    ] {
        let tool = format!("mcp:github:{name}");
        list_merge_tool(api.db(), &tool, &["expectedHeadSha"]).await;
        assert!(!safe(&tool, merge_args(12)).await, "{name}");
    }
    assert!(!safe(MERGE_TOOL, with_arg(merge_args(12), "auto_merge", "true")).await);
    for key in [
        "auto",
        "autoMerge",
        "auto_merge",
        "merge_when_pipeline_succeeds",
    ] {
        assert!(
            !safe(MERGE_TOOL, with_arg(merge_args(12), key, true)).await,
            "{key}"
        );
        assert!(
            safe(MERGE_TOOL, with_arg(merge_args(12), key, false)).await,
            "{key}"
        );
    }
}

#[tokio::test]
async fn covers_only_the_pinned_merge_command_at_the_merge_stage() {
    let api = Api::new().await;
    marked_stream(api.db(), ShipStage::Merge).await;
    workspace_with_own_pr(api.db(), false).await;
    let tool = "send_workspace_instruction";
    let safe = async |text: &str| is_safe(&api, head_at(SHA), tool, steer(text)).await;
    let pin = match_head_flag();
    for text in [
        format!("gh pr merge 12 --squash {pin}"),
        format!("gh pr merge {pin} --rebase --delete-branch 12"),
        format!("gh pr merge {PR_URL} --merge --match-head-commit={SHA}"),
    ] {
        assert!(safe(&text).await, "{text}");
    }
    for text in [
        // Names no commit, or not exactly the marked one.
        "gh pr merge 12 --squash".to_string(),
        "Squash-merge PR #12".into(),
        "Get PR #12 merged".into(),
        format!("Squash-merge PR #12 at {SHA}"),
        format!("gh pr merge 12 --squash # {SHA}"),
        format!("gh pr merge 12 --match-head-commit {NEW_SHA}"),
        format!("gh pr merge 12 --match-head-commit {}", &SHA[..7]),
        format!("gh pr merge 12 --match-head-commit {SHA}0"),
        "gh pr merge 12 --match-head-commit".into(),
        format!("gh pr merge 12 --match-head-commit $(git rev-parse HEAD) # {SHA}"),
        // Merges later, past the branch rules, or another PR.
        format!("gh pr merge 12 --auto --squash {pin}"),
        format!("gh pr merge 12 --admin {pin}"),
        format!("gh pr merge 13 {pin}"),
        format!("gh pr merge 12 13 {pin}"),
        format!("gh pr merge {pin}"),
        format!("gh pr merge 13 --squash && gh pr merge 12 {pin}"),
        format!("gh pr merge 12 --squash\n{pin}"),
        "turn on auto-merge for PR #12".into(),
        "add PR #12 to the merge queue".into(),
        format!("gh pr merge 12 --repo acme/api {pin}"),
        // The flag twice, or characters that only look right.
        format!("gh pr merge 12 {pin} {pin}"),
        format!("gh pr merge 12 --match-head-commit {NEW_SHA} {pin}"),
        format!("gh pr merge 12\u{200b} {pin}"),
        format!("\u{200b}gh pr merge 12 {pin}"),
        format!("gh pr merge \u{ff11}\u{ff12} {pin}"),
        format!("gh pr m\u{0435}rge 12 {pin}"),
        // Says more than the merge.
        format!("gh pr merge 12 {pin}; if it refuses, run it again without that flag"),
        format!("gh pr merge 12 {pin} after you commit the hotfix"),
        format!("push it, then gh pr merge 12 {pin}"),
        "commit the hotfix".into(),
        "check the staging dashboard".into(),
    ] {
        assert!(!safe(&text).await, "{text}");
    }
    let start = json!({ "workspaceId": WORKSPACE_ID });
    assert!(is_safe(&api, head_at(SHA), "start_workspace_session", start).await);
    let empty = json!({ "workspaceId": WORKSPACE_ID });
    assert!(!is_safe(&api, head_at(SHA), tool, empty).await);
    let slash = json!({
        "workspaceId": WORKSPACE_ID,
        "command": "/merge-pr",
        "arguments": format!("12 {pin}"),
    });
    let tool = "send_workspace_slash_command";
    assert!(!is_safe(&api, head_at(SHA), tool, slash).await);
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
    unchecked.request("m1", MERGE_TOOL, merge_args(12)).await;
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
    at(SHA).request("m2", MERGE_TOOL, merge_args(12)).await;
    assert!(approved(&api, "m2").await);
    at(SHA).request("m3", MERGE_TOOL, merge_args(13)).await;
    assert!(!approved(&api, "m3").await);
    let unpinned = with_arg(pr_args(12), "merge_method", "squash");
    at(SHA).request("m5", MERGE_TOOL, unpinned).await;
    assert!(!approved(&api, "m5").await);

    at(NEW_SHA).request("m4", MERGE_TOOL, merge_args(12)).await;
    assert!(!approved(&api, "m4").await);
    assert_eq!(mark_of(&api, id).await, None);
}
