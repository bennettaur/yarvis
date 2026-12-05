//! The PR and stack route cases of `sidecar/src/workspaces/routes.test.ts`,
//! and the worktree cases 1B's `workspaces_sessions` tests don't cover. The
//! stack's own cases belong with `stack.rs`.

use tokio::sync::Semaphore;
use yarvis_git::{GitFuture, GitRunOptions, GitRunner};
use yarvis_server::features::workspaces::service::{ProvisionOptions, provision_and_wait};

use super::*;

/// A workspace with one repo, provisioned with [`fake_git`].
struct Provisioned {
    workspace_id: Uuid,
    wr_id: Uuid,
    branch: String,
}

async fn provisioned(api: &Api, name: &str) -> Provisioned {
    let repo = widget(api).await;
    let ws = create_workspace(api, json!({ "name": name, "repoIds": [repo["id"]] })).await;
    let workspace_id = id(&ws);
    provision_and_wait(&api.state, workspace_id, ProvisionOptions::default()).await;
    let detail = service::get_workspace(api.db(), workspace_id)
        .await
        .unwrap()
        .unwrap();
    let wr = &detail.repos[0];
    Provisioned {
        workspace_id,
        wr_id: wr.id,
        branch: wr.branch.clone(),
    }
}

#[tokio::test]
async fn refuses_to_read_a_worktree_while_its_archive_is_still_running() {
    let (api, _root) = api().await;
    let ws = provisioned(&api, "archiving").await;
    sqlx::query("UPDATE workspaces SET status = 'archiving', error = NULL WHERE id = $1")
        .bind(ws.workspace_id)
        .execute(api.db())
        .await
        .unwrap();

    let (status, body) = api
        .get(&format!(
            "/api/workspaces/{}/repos/{}/changes",
            ws.workspace_id, ws.wr_id
        ))
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body, json!({ "error": "workspace is being archived" }));
}

#[tokio::test]
#[ignore = "needs poller::lookup_branch_pr (2F)"]
async fn answers_the_pr_route_with_no_pr_when_no_provider_is_configured() {
    let (api, _root) = api().await;
    let ws = provisioned(&api, "pr route").await;
    // The fake-provisioned clone can't be listed, so this resolves to the
    // primary worktree, and no provider token is configured.
    let (status, body) = api
        .get(&format!(
            "/api/workspaces/{}/repos/{}/pr",
            ws.workspace_id, ws.wr_id
        ))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({ "branch": ws.branch, "pr": null }));
}

#[tokio::test]
async fn rejects_a_malformed_id_or_worktree_on_the_pr_route() {
    let (api, _root) = api().await;
    let ws = provisioned(&api, "pr route").await;
    let (bad_id, _) = api
        .get(&format!(
            "/api/workspaces/{}/repos/not-a-uuid/pr",
            ws.workspace_id
        ))
        .await;
    let (bad_worktree, _) = api
        .get(&format!(
            "/api/workspaces/{}/repos/{}/pr?worktree=relative/path",
            ws.workspace_id, ws.wr_id
        ))
        .await;
    assert_eq!(
        [bad_id, bad_worktree],
        [StatusCode::BAD_REQUEST, StatusCode::BAD_REQUEST]
    );
}

#[tokio::test]
#[ignore = "needs poller::link_workspace_pr (2F)"]
async fn refuses_to_link_a_pr_when_no_provider_can_read_the_repo() {
    let (api, _root) = api().await;
    let ws = provisioned(&api, "linking").await;
    let path = format!("/api/workspaces/{}/repos/{}/prs", ws.workspace_id, ws.wr_id);
    let (bad_number, _) = api.call("POST", &path, Some(json!({ "number": -1 }))).await;
    let (no_provider, body) = api.call("POST", &path, Some(json!({ "number": 42 }))).await;
    assert_eq!(
        [bad_number, no_provider],
        [StatusCode::BAD_REQUEST, StatusCode::BAD_REQUEST]
    );
    assert!(body["error"].as_str().unwrap().contains("token"), "{body}");
}

#[tokio::test]
async fn refuses_a_pr_number_that_isnt_one_before_linking() {
    let (api, _root) = api().await;
    let ws = provisioned(&api, "linking").await;
    let path = format!("/api/workspaces/{}/repos/{}/prs", ws.workspace_id, ws.wr_id);
    for number in [json!(-1), json!(0), json!(1.5), json!(2_147_483_648_i64)] {
        let (status, _) = api
            .call("POST", &path, Some(json!({ "number": number })))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{number}");
    }
}

#[tokio::test]
#[ignore = "needs poller::unlink_workspace_pr (2F)"]
async fn unlinks_a_pr_and_answers_404_for_one_the_repo_doesnt_have() {
    let (api, _root) = api().await;
    let ws = provisioned(&api, "unlinking").await;
    cache_pr(&api, ws.wr_id, 7).await;
    let unlink = async |number: &str| {
        api.call(
            "DELETE",
            &format!(
                "/api/workspaces/{}/repos/{}/prs/{number}",
                ws.workspace_id, ws.wr_id
            ),
            None,
        )
        .await
        .0
    };
    assert_eq!(unlink("7").await, StatusCode::OK);
    assert_eq!(unlink("8").await, StatusCode::NOT_FOUND);
    assert_eq!(unlink("x").await, StatusCode::BAD_REQUEST);
    let detail = service::get_workspace(api.db(), ws.workspace_id)
        .await
        .unwrap()
        .unwrap();
    assert!(detail.repos[0].prs.is_empty());
}

#[tokio::test]
async fn refuses_an_unlink_whose_pr_number_isnt_one() {
    let (api, _root) = api().await;
    let ws = provisioned(&api, "unlinking").await;
    let (status, _) = api
        .call(
            "DELETE",
            &format!(
                "/api/workspaces/{}/repos/{}/prs/x",
                ws.workspace_id, ws.wr_id
            ),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
#[ignore = "needs poller::detect_workspace_prs (2F)"]
async fn detects_nothing_when_no_provider_is_configured() {
    let (api, _root) = api().await;
    let ws = provisioned(&api, "detecting").await;
    let (status, body) = api
        .call(
            "POST",
            &format!("/api/workspaces/{}/prs/detect", ws.workspace_id),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({ "repos": [] }));
}

// describe("workspace stack"): the route-level guards.

#[tokio::test]
async fn rejects_a_merge_body_with_no_plan_to_check_against() {
    let (api, _root) = api().await;
    let ws = provisioned(&api, "stacked").await;
    let (status, _) = api
        .call(
            "POST",
            &format!(
                "/api/workspaces/{}/repos/{}/stack/merge",
                ws.workspace_id, ws.wr_id
            ),
            Some(json!({ "upTo": 2 })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn rejects_ids_that_are_not_uuids_before_they_reach_a_query() {
    let (api, _root) = api().await;
    let (status, _) = api.get("/api/workspaces/x/repos/not-a-uuid/stack").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

// describe("addRepoToWorkspace")

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn add_repo_refuses_while_a_provision_is_running() {
    let (mut api, root) = api().await;
    let first = repo_service(&api, "git@github.com:acme/widget.git", None).await;
    let ws = workspace_service(&api, "busy", vec![first]).await;
    // Stands in for a first provision that failed, which a retry may follow.
    sqlx::query("UPDATE workspaces SET status = 'error' WHERE id = $1")
        .bind(ws.id)
        .execute(api.db())
        .await
        .unwrap();

    // Holds the retry inside `worktree add` until the test lets it go.
    let gate = Arc::new(Semaphore::new(0));
    let slow = Gated {
        inner: fake_git(),
        gate: gate.clone(),
    };
    api.state.workspaces = State::with_root(root.path()).with_git(Arc::new(slow));
    let retry = service::provision_workspace(&api.state, ws.id, ProvisionOptions::default());
    assert!(api.state.workspaces.is_provisioning(ws.id));

    let repo = repo_service(&api, "git@github.com:acme/gadget.git", None).await;
    let err = service::add_repo_to_workspace(&api.state, ws.id, repo)
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("provisioning is still running"),
        "{err}"
    );
    gate.add_permits(1);
    let mut retry = retry;
    while retry.recv().await.is_some() {}
}

/// [`fake_git`], with `worktree add` held until `gate` has a permit.
struct Gated {
    inner: FakeGitRunner,
    gate: Arc<Semaphore>,
}

impl GitRunner for Gated {
    fn run(&self, args: Vec<String>, opts: GitRunOptions) -> GitFuture<'_> {
        Box::pin(async move {
            if args.first().map(String::as_str) == Some("worktree")
                && args.get(1).map(String::as_str) == Some("add")
            {
                let _held = self.gate.acquire().await;
            }
            self.inner.run(args, opts).await
        })
    }
}
