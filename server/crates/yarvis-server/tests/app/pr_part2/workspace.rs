use sqlx::Row;
use yarvis_server::features::jobs::digest_scope::WorkspaceFolders;
use yarvis_server::features::pr::workspace::{
    PrWorkspaceError, PrWorkspaceOptions, PrWorkspaceResult, start_workspace_for_pr,
};
use yarvis_server::features::workspaces::service;

use super::*;

/// Records the kick-off instead of provisioning, which would run git.
fn recording() -> (Fakes, PrWorkspaceOptions) {
    let fakes = Fakes::default();
    let kick_off = fakes.options(FakesConfig::default()).kick_off;
    (
        fakes,
        PrWorkspaceOptions {
            kick_off,
            brief: None,
        },
    )
}

async fn start(api: &Api, source: &FakeSource, options: PrWorkspaceOptions) -> PrWorkspaceResult {
    start_workspace_for_pr(&api.state, source, options)
        .await
        .unwrap()
}

async fn refusal(api: &Api, source: &FakeSource) -> String {
    let (_, options) = recording();
    match start_workspace_for_pr(&api.state, source, options).await {
        Err(PrWorkspaceError::Refused(message)) => message,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[tokio::test]
async fn creates_a_workspace_on_the_pull_requests_branch_and_starts_provisioning() {
    let (api, _root) = api().await;
    let repo = add_widget(&api).await;
    let (fakes, options) = recording();

    let result = start(&api, &source(), options).await;

    assert!(!result.existing);
    assert_eq!(result.name, "PR #7 · Rename the API");
    assert_eq!(fakes.kicked_off(), vec![result.workspace_id]);

    let detail = service::get_workspace(api.db(), result.workspace_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(detail.repos.len(), 1);
    let wr = &detail.repos[0];
    assert_eq!(wr.repo_id, repo);
    assert_eq!(wr.branch, "topic");
    assert!(wr.existing_branch);
    // The transcript digest leaves these out, and knows them by their slug.
    let folders = WorkspaceFolders::load(api.db(), api.state.workspaces.root())
        .await
        .unwrap();
    assert!(!folders.contains(std::path::Path::new(&detail.root_path)));
    // Linked now, before provisioning or any poll.
    let pr = sqlx::query(
        "SELECT pr_number, head_branch, last_polled_at IS NULL AS unpolled
         FROM workspace_repo_pr WHERE workspace_repo_id = $1",
    )
    .bind(wr.id)
    .fetch_one(api.db())
    .await
    .unwrap();
    assert_eq!(pr.get::<i32, _>("pr_number"), 7);
    assert_eq!(pr.get::<String, _>("head_branch"), "topic");
    assert!(pr.get::<bool, _>("unpolled"));
}

#[tokio::test]
async fn links_the_pull_request_to_a_workspace_already_on_its_branch() {
    let (api, _root) = api().await;
    let repo = add_widget(&api).await;
    let workspace = workspace_on_topic(&api, repo, "Existing").await;
    let (_, options) = recording();

    let result = start(&api, &source(), options).await;

    assert_eq!(
        result,
        PrWorkspaceResult {
            workspace_id: workspace.id,
            name: "Existing".into(),
            existing: true
        }
    );
    let pr = sqlx::query("SELECT pr_number, head_branch FROM workspace_repo_pr")
        .fetch_one(api.db())
        .await
        .unwrap();
    assert_eq!(pr.get::<i32, _>("pr_number"), 7);
    assert_eq!(pr.get::<String, _>("head_branch"), "topic");
}

// The session the workspace opens with is a blank prompt, so nothing is
// seeded for provisioning to hand an agent.
#[tokio::test]
async fn leaves_the_workspace_without_a_kick_off_prompt() {
    let (api, _root) = api().await;
    add_widget(&api).await;
    let (_, options) = recording();
    let result = start(&api, &source(), options).await;
    assert_eq!(pending_brief(&api, result.workspace_id).await, None);
}

#[tokio::test]
async fn reuses_the_workspace_the_poller_has_already_matched_to_the_pull_request() {
    let (api, _root) = api().await;
    let repo = add_widget(&api).await;
    let workspace = workspace_on_topic(&api, repo, "Existing").await;
    sqlx::query(
        "INSERT INTO workspace_repo_pr (workspace_repo_id, pr_number)
         SELECT id, 7 FROM workspace_repos WHERE workspace_id = $1",
    )
    .bind(workspace.id)
    .execute(api.db())
    .await
    .unwrap();

    let (fakes, options) = recording();
    let result = start(&api, &source(), options).await;

    assert_eq!(
        result,
        PrWorkspaceResult {
            workspace_id: workspace.id,
            name: "Existing".into(),
            existing: true
        }
    );
    assert!(fakes.kicked_off().is_empty());
}

#[tokio::test]
async fn refuses_a_pull_request_whose_repository_is_not_registered() {
    let (api, _root) = api().await;
    assert!(refusal(&api, &source()).await.contains("not registered"));
}

// A fork's branch isn't on the registered repo's remote, so provisioning
// would only fail later with a git error.
#[tokio::test]
async fn refuses_a_pull_request_raised_from_a_fork() {
    let (api, _root) = api().await;
    add_widget(&api).await;
    let fork = source_with(|s| s.detail.from_fork = true);
    assert!(refusal(&api, &fork).await.contains("comes from a fork"));
}

// A second click lands while the first workspace is still provisioning. Git
// refuses a second worktree on a checked-out branch, so a duplicate would
// strand in `error`.
#[tokio::test]
async fn does_not_create_a_second_workspace_when_started_twice_before_the_poller_caches_the_pr() {
    let (api, _root) = api().await;
    add_widget(&api).await;
    let (fakes, options) = recording();

    let first = start(&api, &source(), options.clone()).await;
    let second = start(&api, &source(), options).await;

    assert_eq!(
        second,
        PrWorkspaceResult {
            existing: true,
            ..first.clone()
        }
    );
    assert_eq!(fakes.kicked_off(), vec![first.workspace_id]);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM workspace_repos")
        .fetch_one(api.db())
        .await
        .unwrap();
    assert_eq!(count, 1);
}

#[tokio::test]
async fn checks_out_the_branch_of_an_azure_pull_request_keyed_by_its_id() {
    let (api, _root) = api().await;
    let repo = add_repo(&api, "https://dev.azure.com/acme/Shop/_git/web").await;
    let (_, options) = recording();

    let azure = source_with(|s| s.pr_ref = azure_ref());
    let result = start(&api, &azure, options).await;

    assert_eq!(result.name, "PR #9 · Rename the API");
    let detail = service::get_workspace(api.db(), result.workspace_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(detail.repos[0].repo_id, repo);
    assert_eq!(detail.repos[0].branch, "topic");
}

#[tokio::test]
async fn picks_the_registered_repo_the_pull_request_belongs_to_not_another() {
    let (api, _root) = api().await;
    add_repo(&api, "git@github.com:acme/other.git").await;
    let widget = add_widget(&api).await;
    let (_, options) = recording();

    let result = start(&api, &source(), options).await;

    let detail = service::get_workspace(api.db(), result.workspace_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(detail.repos[0].repo_id, widget);
}

#[tokio::test]
async fn refuses_a_pull_request_whose_branch_the_provider_did_not_report() {
    let (api, _root) = api().await;
    add_widget(&api).await;
    let no_branch = source_with(|s| s.detail.head_ref = String::new());
    assert!(
        refusal(&api, &no_branch)
            .await
            .contains("could not determine")
    );
}

// The branch name comes from the provider and ends up as a git argument.
#[tokio::test]
async fn refuses_a_branch_name_git_would_read_as_a_flag() {
    let (api, _root) = api().await;
    add_widget(&api).await;
    let flag = source_with(|s| s.detail.head_ref = "--upload-pack=x".into());
    assert!(
        refusal(&api, &flag)
            .await
            .contains("unsupported branch name")
    );
}

#[tokio::test]
async fn names_a_workspace_for_a_pr_whose_title_is_empty() {
    let (api, _root) = api().await;
    add_widget(&api).await;
    let (_, options) = recording();
    let untitled = source_with(|s| s.detail.title = String::new());
    assert_eq!(start(&api, &untitled, options).await.name, "PR #7");
}
