use std::collections::HashSet;
use std::sync::atomic::Ordering;

use axum::http::StatusCode;
use chrono::Utc;
use serde_json::{Value, json};
use uuid::Uuid;
use yarvis_server::features::attention::raise::{RaisableKind, RaiseAttention, raise_attention};
use yarvis_server::features::attention::service::{
    AttentionCategory, AttentionStatus, update_attention_status,
};
use yarvis_server::features::pr::types::PrRef;
use yarvis_server::features::review_prep::archive::{UpkeepResult, run_review_prep_upkeep};
use yarvis_server::features::review_prep::service::prep_attention_key;
use yarvis_server::features::review_workspaces::service::{
    review_session_folder, review_workspace_dir,
};

use super::{GitHold, PrepEnv, github};
use crate::common::pty::{open_review_terminal, use_plain_shell};

async fn upkeep(env: &PrepEnv) -> UpkeepResult {
    run_review_prep_upkeep(&env.api.state, &env.deps(), Utc::now())
        .await
        .unwrap()
}

/// The PRs the provider says the user is done with, which also don't need their review.
fn set_done(env: &PrepEnv, refs: &[PrRef]) {
    let keys: HashSet<String> = refs.iter().map(PrRef::key).collect();
    *env.hooks.done.lock().unwrap() = Some(keys.clone());
    *env.hooks.not_needing_review.lock().unwrap() = Some(keys);
}

/// The commit every checkout in [`workspace`] was made at.
const HEAD_SHA: &str = "1111111111111111111111111111111111111111";

/// The PRs the provider says are merged or closed.
fn set_merged_or_closed(env: &PrepEnv, refs: &[PrRef]) {
    *env.hooks.merged_or_closed.lock().unwrap() = Some(refs.iter().map(PrRef::key).collect());
}

/// A workspace holding `refs`, each prepared and its item raised.
async fn workspace(
    env: &PrepEnv,
    refs: &[PrRef],
    opened_by: &str,
    checkouts: bool,
) -> (Uuid, Vec<Uuid>) {
    let (ws,): (Uuid,) = sqlx::query_as(
        "INSERT INTO review_workspaces (name, opened_by) VALUES ('r#1', $1) RETURNING id",
    )
    .bind(opened_by)
    .fetch_one(env.db())
    .await
    .unwrap();
    let mut prs = Vec::new();
    for (i, pr_ref) in refs.iter().enumerate() {
        let worktree = review_workspace_dir(env.root(), ws).join(format!("pr-{i}"));
        if checkouts {
            std::fs::create_dir_all(&worktree).unwrap();
        }
        let key = pr_ref.key();
        let (pr,): (Uuid,) = sqlx::query_as(
            "INSERT INTO review_workspace_prs \
               (workspace_id, ref_key, ref, color_index, position, worktree_path, status, \
                worktree_status, head_sha) \
             VALUES ($1, $2, $3, $4, $4, $5, 'ready', 'ready', $6) RETURNING id",
        )
        .bind(ws)
        .bind(&key)
        .bind(sqlx::types::Json(pr_ref))
        .bind(i as i32)
        .bind(worktree.to_string_lossy().as_ref())
        .bind(HEAD_SHA)
        .fetch_one(env.db())
        .await
        .unwrap();
        prs.push(pr);
        sqlx::query(
            "INSERT INTO review_preps (ref_key, ref, workspace_id, pr_id, state, attention_key) \
             VALUES ($1, $2, $3, $4, 'ready', $5)",
        )
        .bind(&key)
        .bind(sqlx::types::Json(pr_ref))
        .bind(ws)
        .bind(pr)
        .bind(prep_attention_key(&key))
        .execute(env.db())
        .await
        .unwrap();
        raise_attention(
            env.db(),
            RaiseAttention {
                dedupe_key: Some(prep_attention_key(&key)),
                ..RaiseAttention::new(
                    AttentionCategory::Review,
                    RaisableKind::Action,
                    "Ready for review",
                )
            },
        )
        .await
        .unwrap();
    }
    (ws, prs)
}

async fn pending(env: &PrepEnv) -> Vec<Value> {
    env.attention()
        .await
        .into_iter()
        .filter(|a| a["status"] == "pending")
        .collect()
}

async fn status_of(env: &PrepEnv, id: Uuid) -> String {
    let (status,): (String,) = sqlx::query_as("SELECT status FROM review_workspaces WHERE id = $1")
        .bind(id)
        .fetch_one(env.db())
        .await
        .unwrap();
    status
}

#[tokio::test]
async fn archives_a_workspace_review_prep_opened_once_every_pr_in_it_is_done_and_resolves_its_items()
 {
    let env = PrepEnv::new().await;
    let (ws, _) = workspace(&env, &[github(1), github(2)], "review-prep", false).await;
    set_done(&env, &[github(1), github(2)]);

    let result = upkeep(&env).await;
    assert_eq!(result.archived, [ws]);
    env.until("the archive", || async {
        status_of(&env, ws).await == "archived"
    })
    .await;

    // The archive finishes in the background, so the run that started it may
    // already see it archived and resolve the items; otherwise the next run does.
    let next = upkeep(&env).await;
    assert_eq!(result.resolved + next.resolved, 2);
    assert!(pending(&env).await.is_empty());
    let states: Vec<(String,)> = sqlx::query_as("SELECT state FROM review_preps")
        .fetch_all(env.db())
        .await
        .unwrap();
    assert!(states.iter().all(|(s,)| s == "done"), "{states:?}");
    assert_eq!(states.len(), 2);
}

#[tokio::test]
async fn leaves_it_while_any_pr_still_waits_on_the_user() {
    let env = PrepEnv::new().await;
    let (ws, _) = workspace(&env, &[github(1), github(2)], "review-prep", false).await;
    set_done(&env, &[github(1)]);
    let result = upkeep(&env).await;
    assert!(result.archived.is_empty());
    assert_eq!(result.released, 1);
    assert_eq!(status_of(&env, ws).await, "active");
    // PR 1's slot is freed and its item resolved; PR 2's still waits.
    let keys: Vec<Value> = pending(&env)
        .await
        .into_iter()
        .map(|a| a["session_key"].clone())
        .collect();
    assert_eq!(
        keys,
        [Value::from(format!(
            "raise:system:{}",
            prep_attention_key("gh:o/r/2")
        ))]
    );
    assert_eq!(env.state_of(&github(1)).await.as_deref(), Some("released"));
}

#[tokio::test]
async fn waits_while_a_prep_of_one_of_its_prs_is_still_running() {
    let env = PrepEnv::new().await;
    let (ws, _) = workspace(&env, &[github(1), github(2)], "review-prep", false).await;
    sqlx::query(
        "UPDATE review_preps SET state = 'verifying', updated_at = now() WHERE ref_key = 'gh:o/r/2'",
    )
    .execute(env.db())
    .await
    .unwrap();
    set_done(&env, &[github(1), github(2)]);
    let result = upkeep(&env).await;
    assert!(result.archived.is_empty() && result.asked.is_empty());
    assert_eq!(status_of(&env, ws).await, "active");
}

#[tokio::test]
async fn waits_while_a_claims_tests_are_still_running() {
    let env = PrepEnv::new().await;
    let (ws, prs) = workspace(&env, &[github(1)], "review-prep", false).await;
    sqlx::query(
        "INSERT INTO claim_proofs (workspace_id, pr_id, claims_run_id, head_sha, instance, copy_ids) \
         VALUES ($1, $2, gen_random_uuid(), $3, 'test', '{}')",
    )
    .bind(ws)
    .bind(prs[0])
    .bind(HEAD_SHA)
    .execute(env.db())
    .await
    .unwrap();
    set_done(&env, &[github(1)]);
    let result = upkeep(&env).await;
    assert!(result.archived.is_empty() && result.asked.is_empty());
    assert_eq!(status_of(&env, ws).await, "active");
}

#[tokio::test]
async fn leaves_a_workspace_the_user_opened_while_its_prs_are_only_approved() {
    let env = PrepEnv::new().await;
    let (ws, _) = workspace(&env, &[github(1)], "user", false).await;
    set_done(&env, &[github(1)]);
    let result = upkeep(&env).await;
    assert!(result.archived.is_empty() && result.asked.is_empty());
    assert_eq!(status_of(&env, ws).await, "active");
}

#[tokio::test]
async fn archives_a_workspace_the_user_opened_once_every_pr_in_it_merged_or_closed() {
    let env = PrepEnv::new().await;
    let (ws, _) = workspace(&env, &[github(1), github(2)], "user", false).await;
    set_merged_or_closed(&env, &[github(1)]);
    assert!(upkeep(&env).await.archived.is_empty());
    assert_eq!(status_of(&env, ws).await, "active");

    set_merged_or_closed(&env, &[github(1), github(2)]);
    assert_eq!(upkeep(&env).await.archived, [ws]);
    env.until("the archive", || async {
        status_of(&env, ws).await == "archived"
    })
    .await;
}

#[tokio::test]
async fn asks_instead_when_a_merged_workspace_the_user_opened_had_an_ask_claude_session() {
    let env = PrepEnv::new().await;
    let (ws, _) = workspace(&env, &[github(1)], "user", false).await;
    std::fs::create_dir_all(review_session_folder(env.root(), ws)).unwrap();
    set_merged_or_closed(&env, &[github(1)]);

    assert_eq!(upkeep(&env).await.asked, [ws]);
    assert_eq!(status_of(&env, ws).await, "active");
    let items = pending(&env).await;
    assert_eq!(
        asks(&items)[0]["body"],
        "r#1: every PR in it is merged or closed, but an Ask Claude session was started in it. Archive it from the Review tab when you're done with it."
    );
}

#[tokio::test]
async fn asks_instead_when_a_checkout_has_commits_that_arent_on_the_pr() {
    let env = PrepEnv::new().await;
    let (ws, _) = workspace(&env, &[github(1)], "user", true).await;
    *env.review.git_status.lock().unwrap() = Some(String::new());
    *env.review.git_head.lock().unwrap() = Some(format!("{}\n", "2".repeat(40)));
    set_merged_or_closed(&env, &[github(1)]);

    assert_eq!(upkeep(&env).await.asked, [ws]);
    assert_eq!(status_of(&env, ws).await, "active");
    let items = pending(&env).await;
    assert_eq!(
        asks(&items)[0]["body"],
        "r#1: every PR in it is merged or closed, but a checkout has commits that aren't on the PR. Archive it from the Review tab when you're done with it."
    );
}

#[tokio::test]
async fn asks_instead_while_the_user_has_a_terminal_open_in_a_checkout() {
    let mut env = PrepEnv::new().await;
    use_plain_shell(&mut env.api.state);
    let (ws, prs) = workspace(&env, &[github(1)], "user", true).await;
    *env.review.git_status.lock().unwrap() = Some(String::new());
    *env.review.git_head.lock().unwrap() = Some(format!("{HEAD_SHA}\n"));
    set_merged_or_closed(&env, &[github(1)]);
    let args = json!({ "workspaceId": ws, "prId": prs[0] });
    assert_eq!(
        open_review_terminal(&env.api.state, &env.api.token, args).await,
        StatusCode::NO_CONTENT
    );

    assert_eq!(upkeep(&env).await.asked, [ws]);
    assert_eq!(status_of(&env, ws).await, "active");
    let items = pending(&env).await;
    assert_eq!(
        asks(&items)[0]["body"],
        "r#1: every PR in it is merged or closed, but a terminal is open in a checkout. Archive it from the Review tab when you're done with it."
    );
    env.api.state.pty.kill_all();
}

#[tokio::test]
async fn doesnt_archive_under_a_terminal_opened_while_it_checks_the_checkouts() {
    let mut env = PrepEnv::new().await;
    use_plain_shell(&mut env.api.state);
    let (ws, prs) = workspace(&env, &[github(1)], "user", true).await;
    *env.review.git_status.lock().unwrap() = Some(String::new());
    *env.review.git_head.lock().unwrap() = Some(format!("{HEAD_SHA}\n"));
    set_merged_or_closed(&env, &[github(1)]);
    let hold = GitHold::default();
    *env.review.git_status_hold.lock().unwrap() = Some(hold.clone());

    let open = async {
        hold.reached.notified().await;
        let args = json!({ "workspaceId": ws, "prId": prs[0] });
        let opened = open_review_terminal(&env.api.state, &env.api.token, args).await;
        hold.go.notify_one();
        opened
    };
    let (result, opened) = tokio::join!(upkeep(&env), open);
    assert_eq!(opened, StatusCode::NO_CONTENT);
    assert!(result.archived.is_empty());
    // Asking would mean the first check saw it, not the one before archiving.
    assert!(result.asked.is_empty());
    assert_eq!(status_of(&env, ws).await, "active");
    let id = format!("review-shell:{}", prs[0]);
    assert!(env.api.state.pty.exists(&id));
    env.api.state.pty.kill_all();
}

#[tokio::test]
async fn archives_a_clean_checkout_still_at_the_prs_commit() {
    let env = PrepEnv::new().await;
    let (ws, _) = workspace(&env, &[github(1)], "user", true).await;
    *env.review.git_status.lock().unwrap() = Some(String::new());
    *env.review.git_head.lock().unwrap() = Some(format!("{HEAD_SHA}\n"));
    set_merged_or_closed(&env, &[github(1)]);
    assert_eq!(upkeep(&env).await.archived, [ws]);
}

#[tokio::test]
async fn doesnt_ask_again_once_the_user_dismissed_the_ask() {
    let env = PrepEnv::new().await;
    let (ws, _) = workspace(&env, &[github(1)], "user", false).await;
    std::fs::create_dir_all(review_session_folder(env.root(), ws)).unwrap();
    set_merged_or_closed(&env, &[github(1)]);
    assert_eq!(upkeep(&env).await.asked, [ws]);

    let items = pending(&env).await;
    let ask = asks(&items)[0];
    let id = Uuid::parse_str(ask["id"].as_str().unwrap()).unwrap();
    update_attention_status(env.db(), id, AttentionStatus::Dismissed)
        .await
        .unwrap();

    assert!(upkeep(&env).await.asked.is_empty());
    assert!(asks(&pending(&env).await).is_empty());
    assert_eq!(status_of(&env, ws).await, "active");
}

#[tokio::test]
async fn asks_github_about_each_kind_of_workspace_its_own_way_in_one_run() {
    let env = PrepEnv::new().await;
    let (prepped, _) = workspace(&env, &[github(1)], "review-prep", false).await;
    let (opened, _) = workspace(&env, &[github(2)], "user", false).await;
    // Both approved, neither merged: only the one review prep opened is done.
    set_done(&env, &[github(1), github(2)]);

    assert_eq!(upkeep(&env).await.archived, [prepped]);
    assert_eq!(status_of(&env, opened).await, "active");
    assert_eq!(
        *env.hooks.done_asked.lock().unwrap(),
        [vec![github(1).key()]]
    );
    assert_eq!(
        *env.hooks.merged_or_closed_asked.lock().unwrap(),
        [vec![github(2).key()]]
    );
}

#[tokio::test]
async fn leaves_a_merged_workspace_the_user_opened_in_the_last_few_minutes() {
    let env = PrepEnv::new().await;
    let (ws, _) = workspace(&env, &[github(1)], "user", false).await;
    sqlx::query("UPDATE review_workspaces SET last_opened_at = now() WHERE id = $1")
        .bind(ws)
        .execute(env.db())
        .await
        .unwrap();
    set_merged_or_closed(&env, &[github(1)]);
    assert!(upkeep(&env).await.archived.is_empty());
    assert_eq!(status_of(&env, ws).await, "active");
}

#[tokio::test]
async fn leaves_a_workspace_holding_an_azure_pr_to_the_user() {
    let env = PrepEnv::new().await;
    let azure = PrRef::Azure {
        org: "contoso".into(),
        project: "Web App".into(),
        repo: "site".into(),
        pr_id: 9,
    };
    let (ws, _) = workspace(&env, &[github(1), azure.clone()], "user", false).await;
    set_merged_or_closed(&env, &[github(1), azure]);
    assert!(upkeep(&env).await.archived.is_empty());
    assert_eq!(status_of(&env, ws).await, "active");
    assert!(env.hooks.merged_or_closed_asked.lock().unwrap().is_empty());
}

#[tokio::test]
async fn leaves_a_workspace_the_user_opened_when_github_cant_be_asked() {
    let env = PrepEnv::new().await;
    let (ws, _) = workspace(&env, &[github(1)], "user", false).await;
    *env.hooks.merged_or_closed.lock().unwrap() = None;
    assert!(upkeep(&env).await.archived.is_empty());
    assert_eq!(status_of(&env, ws).await, "active");
}

#[tokio::test]
async fn leaves_a_workspace_the_user_opened_in_the_last_few_minutes_for_the_next_run() {
    let env = PrepEnv::new().await;
    let (ws, _) = workspace(&env, &[github(1)], "review-prep", false).await;
    sqlx::query("UPDATE review_workspaces SET last_opened_at = now() WHERE id = $1")
        .bind(ws)
        .execute(env.db())
        .await
        .unwrap();
    set_done(&env, &[github(1)]);
    assert!(upkeep(&env).await.archived.is_empty());
    assert_eq!(status_of(&env, ws).await, "active");
}

fn asks(env_items: &[Value]) -> Vec<&Value> {
    env_items
        .iter()
        .filter(|a| a["title"] == "Review workspace ready to archive")
        .collect()
}

#[tokio::test]
async fn asks_instead_when_an_ask_claude_session_was_started_in_it() {
    let env = PrepEnv::new().await;
    let (ws, prs) = workspace(&env, &[github(1)], "review-prep", false).await;
    std::fs::create_dir_all(review_session_folder(env.root(), ws)).unwrap();
    set_done(&env, &[github(1)]);

    let result = upkeep(&env).await;
    assert!(result.archived.is_empty());
    assert_eq!(result.asked, [ws]);
    assert_eq!(status_of(&env, ws).await, "active");
    let items = pending(&env).await;
    let ask = asks(&items)[0];
    assert_eq!(ask["kind"], "action");
    assert_eq!(ask["category"], "review");
    assert_eq!(
        ask["body"],
        "r#1: every PR in it is approved, merged or closed, but an Ask Claude session was started in it. Archive it from the Review tab when you're done with it."
    );
    assert_eq!(ask["nav_target"]["type"], "review-workspace");
    assert_eq!(ask["nav_target"]["workspaceId"], ws.to_string());
    assert_eq!(ask["nav_target"]["prId"], prs[0].to_string());

    // Asking again on the next run updates the same item.
    upkeep(&env).await;
    assert_eq!(asks(&pending(&env).await).len(), 1);
}

#[tokio::test]
async fn asks_instead_when_a_checkout_has_uncommitted_changes() {
    let env = PrepEnv::new().await;
    let (ws, _) = workspace(&env, &[github(1)], "review-prep", true).await;
    *env.review.git_status.lock().unwrap() = Some(" M src/app.ts\n".into());
    *env.review.git_head.lock().unwrap() = Some(HEAD_SHA.into());
    set_done(&env, &[github(1)]);
    assert_eq!(upkeep(&env).await.asked, [ws]);
    assert_eq!(status_of(&env, ws).await, "active");
    let bodies: Vec<Value> = pending(&env)
        .await
        .into_iter()
        .map(|a| a["body"].clone())
        .collect();
    assert!(bodies.contains(&Value::from(
        "r#1: every PR in it is approved, merged or closed, but a checkout has uncommitted changes. Archive it from the Review tab when you're done with it."
    )));
}

#[tokio::test]
async fn resolves_the_ask_and_the_prs_items_once_the_user_archives_it_themselves() {
    let env = PrepEnv::new().await;
    let (ws, _) = workspace(&env, &[github(1)], "review-prep", false).await;
    std::fs::create_dir_all(review_session_folder(env.root(), ws)).unwrap();
    set_done(&env, &[github(1)]);
    upkeep(&env).await;
    let titles: Vec<Value> = pending(&env)
        .await
        .into_iter()
        .map(|a| a["title"].clone())
        .collect();
    assert_eq!(titles, [Value::from("Review workspace ready to archive")]);

    sqlx::query("UPDATE review_workspaces SET status = 'archived' WHERE id = $1")
        .bind(ws)
        .execute(env.db())
        .await
        .unwrap();
    upkeep(&env).await;
    assert!(pending(&env).await.is_empty());
}

#[tokio::test]
async fn does_nothing_when_github_cant_be_asked() {
    let env = PrepEnv::new().await;
    let (ws, _) = workspace(&env, &[github(1)], "review-prep", false).await;
    *env.hooks.done.lock().unwrap() = None;
    assert!(upkeep(&env).await.archived.is_empty());
    assert_eq!(status_of(&env, ws).await, "active");
}

#[tokio::test]
async fn picks_up_a_prep_a_restart_left_mid_way() {
    let env = PrepEnv::new().await;
    let (_, prs) = workspace(&env, &[github(1)], "review-prep", false).await;
    sqlx::query("UPDATE review_workspace_prs SET status = 'error'")
        .execute(env.db())
        .await
        .unwrap();
    sqlx::query(
        "UPDATE review_preps SET state = 'verifying', updated_at = now() - interval '2 hours'",
    )
    .execute(env.db())
    .await
    .unwrap();

    assert_eq!(upkeep(&env).await.requeued, 1);
    env.settled().await;
    let prep = env.prep_of(&github(1)).await.unwrap();
    // Its checkout had failed, which the requeued prep reports.
    assert_eq!(prep.state, "failed");
    assert_eq!(prep.pr_id, Some(prs[0]));
    assert!(
        prep.note
            .as_deref()
            .is_some_and(|n| n.contains("the checkout failed")),
        "{:?}",
        prep.note
    );
}

// The review stream's upkeep

async fn backlog(env: &PrepEnv, pr_ref: &PrRef, minutes_ago: i32) {
    let key = pr_ref.key();
    sqlx::query(
        "INSERT INTO review_preps (ref_key, ref, state, backlogged_at, attention_key) \
         VALUES ($1, $2, 'backlog', now() - make_interval(mins => $3), $4)",
    )
    .bind(&key)
    .bind(sqlx::types::Json(pr_ref))
    .bind(minutes_ago)
    .bind(prep_attention_key(&key))
    .execute(env.db())
    .await
    .unwrap();
}

async fn stream_env() -> PrepEnv {
    let env = PrepEnv::new().await;
    env.hooks.max_concurrent.store(1, Ordering::SeqCst);
    env.hooks.max_ready.store(1, Ordering::SeqCst);
    env
}

async fn dismiss_first_pending(env: &PrepEnv) {
    let items = pending(env).await;
    let id = Uuid::parse_str(items[0]["id"].as_str().unwrap()).unwrap();
    update_attention_status(env.db(), id, AttentionStatus::Dismissed)
        .await
        .unwrap();
}

#[tokio::test]
async fn frees_the_slot_of_a_pr_whose_item_the_user_dismissed_and_takes_up_the_backlog() {
    let env = stream_env().await;
    workspace(&env, &[github(1)], "user", false).await;
    backlog(&env, &github(2), 10).await;
    dismiss_first_pending(&env).await;
    // No workspace can be opened in this test, so the backlogged PR's repo is
    // unregistered and it leaves the backlog rather than starting.
    env.hooks.unregistered.store(true, Ordering::SeqCst);

    let result = upkeep(&env).await;
    assert_eq!(result.released, 1);
    assert_eq!(env.state_of(&github(1)).await.as_deref(), Some("released"));
    let backlogged = env.prep_of(&github(2)).await.unwrap();
    assert_eq!(backlogged.state, "done");
    assert_eq!(
        backlogged.note.as_deref(),
        Some("Its repo is no longer registered.")
    );
}

#[tokio::test]
async fn keeps_the_backlog_while_every_slot_is_in_use() {
    let env = stream_env().await;
    workspace(&env, &[github(1)], "user", false).await;
    backlog(&env, &github(2), 10).await;
    let result = upkeep(&env).await;
    assert_eq!((result.released, result.started), (0, 0));
    assert_eq!(env.state_of(&github(2)).await.as_deref(), Some("backlog"));
}

#[tokio::test]
async fn drops_backlogged_prs_that_no_longer_need_the_users_review() {
    let env = stream_env().await;
    workspace(&env, &[github(1)], "user", false).await;
    backlog(&env, &github(2), 10).await;
    backlog(&env, &github(3), 5).await;
    *env.hooks.not_needing_review.lock().unwrap() = Some(HashSet::from([github(3).key()]));
    assert_eq!(upkeep(&env).await.dropped, 1);
    assert_eq!(env.state_of(&github(2)).await.as_deref(), Some("backlog"));
    assert_eq!(env.state_of(&github(3)).await.as_deref(), Some("done"));
}

#[tokio::test]
async fn never_marks_a_backlogged_pr_done_for_having_no_workspace() {
    let env = stream_env().await;
    backlog(&env, &github(2), 10).await;
    env.hooks.max_ready.store(0, Ordering::SeqCst);
    upkeep(&env).await;
    assert_eq!(env.state_of(&github(2)).await.as_deref(), Some("backlog"));
}

#[tokio::test]
async fn frees_the_slot_of_a_pr_the_user_reviewed_and_resolves_its_item() {
    let env = stream_env().await;
    workspace(&env, &[github(1)], "user", false).await;
    set_done(&env, &[github(1)]);
    assert_eq!(upkeep(&env).await.released, 1);
    assert_eq!(env.state_of(&github(1)).await.as_deref(), Some("released"));
    assert!(pending(&env).await.is_empty());
}

#[tokio::test]
async fn doesnt_release_a_prep_for_a_dismissal_from_before_it_last_changed() {
    let env = stream_env().await;
    workspace(&env, &[github(1)], "user", false).await;
    dismiss_first_pending(&env).await;
    // Prepared again since: the old round's dismissal says nothing about this one.
    sqlx::query(
        "UPDATE review_preps SET updated_at = now() + interval '1 second' WHERE ref_key = 'gh:o/r/1'",
    )
    .execute(env.db())
    .await
    .unwrap();
    assert_eq!(upkeep(&env).await.released, 0);
    assert_eq!(env.state_of(&github(1)).await.as_deref(), Some("ready"));
}
