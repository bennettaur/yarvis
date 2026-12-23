//! The provision and archive cases, with an injected git runner.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use tokio::sync::watch;
use yarvis_git::{GitFuture, GitRunOptions, GitRunner, canonical_path};
use yarvis_server::features::workspaces::service::{
    ArchiveResult, ArchiveWorkspaceInput, IssueCloser, ProvisionEvent, ProvisionOptions,
    WorkspaceDetail,
};

use super::*;

/// The workspaces' git runner, which a test swaps mid-way.
#[derive(Clone)]
struct Git(Arc<Mutex<Arc<dyn GitRunner>>>);

impl Git {
    fn set(&self, runner: Arc<dyn GitRunner>) {
        *self.0.lock().unwrap() = runner;
    }

    fn reset(&self) {
        self.set(Arc::new(fake_git()));
    }
}

impl GitRunner for Git {
    fn run(&self, args: Vec<String>, opts: GitRunOptions) -> GitFuture<'_> {
        let runner = self.0.lock().unwrap().clone();
        Box::pin(async move { runner.run(args, opts).await })
    }
}

type Answer = dyn Fn(&[String], &GitRunOptions) -> Option<GitRunResult> + Send + Sync;
/// Which calls to hold, and the flag that releases them.
type Hold = (fn(&[String]) -> bool, watch::Receiver<bool>);

/// Answers from `answer` where it has an answer and from [`fake_git`]
/// otherwise, recording every call. A held runner waits for its release
/// before answering a call `hold` picks out.
struct Scripted {
    answer: Box<Answer>,
    base: FakeGitRunner,
    hold: Option<Hold>,
    calls: Mutex<Vec<Vec<String>>>,
}

impl Scripted {
    fn calls(&self) -> Vec<Vec<String>> {
        self.calls.lock().unwrap().clone()
    }

    /// The branches the runner deleted.
    fn deleted(&self) -> Vec<String> {
        self.calls()
            .into_iter()
            .filter(|a| a[0] == "update-ref" && a.iter().any(|x| x == "-d"))
            .map(|a| a[3].trim_start_matches("refs/heads/").to_string())
            .collect()
    }
}

impl GitRunner for Scripted {
    fn run(&self, args: Vec<String>, opts: GitRunOptions) -> GitFuture<'_> {
        Box::pin(async move {
            self.calls.lock().unwrap().push(args.clone());
            if let Some((hold, released)) = &self.hold
                && hold(&args)
            {
                let _ = released.clone().wait_for(|r| *r).await;
            }
            match (self.answer)(&args, &opts) {
                Some(result) => Ok(result),
                None => self.base.run(args, opts).await,
            }
        })
    }
}

fn script(
    answer: impl Fn(&[String], &GitRunOptions) -> Option<GitRunResult> + Send + Sync + 'static,
) -> Arc<Scripted> {
    Arc::new(Scripted {
        answer: Box::new(answer),
        base: fake_git(),
        hold: None,
        calls: Mutex::default(),
    })
}

/// [`fake_git`], holding the calls `hold` picks out until the returned
/// sender says so.
fn held(hold: fn(&[String]) -> bool) -> (Arc<Scripted>, watch::Sender<bool>) {
    let (release, released) = watch::channel(false);
    let runner = Arc::new(Scripted {
        answer: Box::new(|_, _| None),
        base: fake_git(),
        hold: Some((hold, released)),
        calls: Mutex::default(),
    });
    (runner, release)
}

fn is(args: &[String], first: &str, second: &str) -> bool {
    args.first().map(String::as_str) == Some(first)
        && args.get(1).map(String::as_str) == Some(second)
}

fn listing(paths: &[String]) -> GitRunResult {
    stdout(
        &paths
            .iter()
            .map(|p| format!("worktree {p}\0\0"))
            .collect::<String>(),
    )
}

/// Refuses a worktree removal until it's forced, as a dirty worktree does,
/// and keeps listing the refused worktree, as git does.
fn dirty_git() -> Arc<Scripted> {
    let refused = Mutex::new(Vec::<String>::new());
    script(move |args, _| {
        if is(args, "worktree", "remove") && !args.iter().any(|a| a == "--force") {
            refused.lock().unwrap().push(args[2].clone());
            return Some(exit(1, "worktree contains modified files"));
        }
        is(args, "worktree", "list").then(|| listing(&refused.lock().unwrap()))
    })
}

/// Removal fails only for the `acme/other` repo's worktree, which its clone
/// then keeps listing. Everything else succeeds without doing anything.
fn failing_other_git(stderr: &'static str) -> Arc<Scripted> {
    let refused = Mutex::new(Vec::<String>::new());
    script(move |args, opts| {
        let last = args.last().cloned().unwrap_or_default();
        if is(args, "worktree", "remove") && Path::new(&last).ends_with("other") {
            refused.lock().unwrap().push(last);
            return Some(exit(1, stderr));
        }
        if is(args, "worktree", "list") {
            let other = opts.cwd.as_ref().is_some_and(|c| c.ends_with("acme-other"));
            return Some(if other {
                listing(&refused.lock().unwrap())
            } else {
                GitRunResult::default()
            });
        }
        Some(GitRunResult::default())
    })
}

const PR_HEAD: &str = "cccccccccccccccccccccccccccccccccccccccc";
/// The local branch's tip in the fake clones below.
const TIP: &str = "dddddddddddddddddddddddddddddddddddddddd";

/// A squash-merged branch with its remote branch deleted: the base doesn't
/// contain it, and `rev-list --count` finds its own commits on no remote, so
/// only excluding the PR's head leaves just the `after_merge` commits.
fn squashed(args: &[String], after_merge: u64) -> Option<GitRunResult> {
    match args[0].as_str() {
        "show-ref" if args.get(3).is_some_and(|r| r.starts_with("refs/heads/")) => {
            Some(stdout(&format!("{TIP}\n")))
        }
        "show-ref" | "merge-base" => Some(exit(1, "")),
        "rev-list" => {
            let count = if args.iter().any(|a| a == PR_HEAD) {
                after_merge
            } else {
                after_merge + 3
            };
            Some(stdout(&format!("{count}\n")))
        }
        _ => None,
    }
}

async fn setup() -> (Api, tempfile::TempDir, Git) {
    let root = tempfile::tempdir().unwrap();
    let mut api = Api::new().await;
    let git = Git(Arc::new(Mutex::new(Arc::new(fake_git()))));
    api.state.workspaces = State::with_root(root.path()).with_git(Arc::new(git.clone()));
    (api, root, git)
}

async fn new_workspace(api: &Api, input: CreateWorkspaceInput) -> service::Workspace {
    service::create_workspace(&api.state, input).await.unwrap()
}

fn input(name: &str, repo_ids: Vec<Uuid>) -> CreateWorkspaceInput {
    CreateWorkspaceInput {
        name: name.into(),
        repo_ids,
        existing_branches: HashMap::new(),
        task_id: None,
        brief: None,
        harness: None,
        denied_tools: Vec::new(),
        factory_app_builder: false,
        factory_builder_isolation: None,
        code_in_container: false,
        shaping: false,
    }
}

async fn provision(api: &Api, id: Uuid) -> ProvisionEvent {
    service::provision_and_wait(&api.state, id, ProvisionOptions::default()).await
}

async fn detail(api: &Api, id: Uuid) -> WorkspaceDetail {
    service::get_workspace(api.db(), id).await.unwrap().unwrap()
}

async fn archive(api: &Api, id: Uuid, input: ArchiveWorkspaceInput) -> ArchiveResult {
    service::archive_workspace(&api.state, id, input)
        .await
        .unwrap()
}

async fn start_archive(api: &Api, id: Uuid, input: ArchiveWorkspaceInput) -> ArchiveResult {
    service::start_archive_workspace(&api.state, id, input)
        .await
        .unwrap()
}

fn forced() -> ArchiveWorkspaceInput {
    ArchiveWorkspaceInput {
        force: true,
        ..ArchiveWorkspaceInput::default()
    }
}

/// A provisioned workspace on `repos`.
async fn provisioned(api: &Api, name: &str, repos: Vec<Uuid>) -> WorkspaceDetail {
    let ws = new_workspace(api, input(name, repos)).await;
    provision(api, ws.id).await;
    detail(api, ws.id).await
}

/// Polls a workspace the way a client does, for work finishing in the
/// background. `None` if it never gets there within `within`.
async fn poll(
    api: &Api,
    id: Uuid,
    within: Duration,
    done: impl Fn(&WorkspaceDetail) -> bool,
) -> Option<WorkspaceDetail> {
    let deadline = Instant::now() + within;
    while Instant::now() < deadline {
        let d = detail(api, id).await;
        if done(&d) {
            return Some(d);
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    None
}

async fn wait_for(
    api: &Api,
    id: Uuid,
    what: &str,
    done: impl Fn(&WorkspaceDetail) -> bool,
) -> WorkspaceDetail {
    poll(api, id, Duration::from_secs(10), done)
        .await
        .unwrap_or_else(|| panic!("workspace {id} never {what}"))
}

async fn wait_for_status(api: &Api, id: Uuid, status: WorkspaceStatus) -> WorkspaceDetail {
    wait_for(api, id, &format!("reached {status:?}"), |d| {
        d.status == status
    })
    .await
}

/// kind, status, title, body, session key and nav target.
type AttentionRow = (
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<Value>,
);

async fn attention(api: &Api, workspace_id: Uuid) -> Vec<AttentionRow> {
    sqlx::query_as(
        "SELECT kind::text, status::text, title, body, session_key, nav_target
         FROM attention_items WHERE workspace_id = $1",
    )
    .bind(workspace_id)
    .fetch_all(api.db())
    .await
    .unwrap()
}

/// The workspace row flips before the archive clears what it was flagging,
/// so the item's settled state is waited on itself.
async fn wait_for_attention(api: &Api, workspace_id: Uuid, status: &str) -> AttentionRow {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Some(item) = attention(api, workspace_id).await.into_iter().next()
            && item.1 == status
        {
            return item;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("workspace {workspace_id}'s attention never reached {status}");
}

async fn insert_pr(
    api: &Api,
    workspace_repo_id: Uuid,
    number: i32,
    url: Option<&str>,
    state: &str,
    head: Option<(&str, &str)>,
) {
    sqlx::query(
        "INSERT INTO workspace_repo_pr
           (workspace_repo_id, pr_number, pr_url, pr_state, head_sha, head_branch)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(workspace_repo_id)
    .bind(number)
    .bind(url)
    .bind(state)
    .bind(head.map(|h| h.0))
    .bind(head.map(|h| h.1))
    .execute(api.db())
    .await
    .unwrap();
}

async fn link_issue_row(
    api: &Api,
    external_id: &str,
    workspace_id: Uuid,
    local_status: Option<&str>,
) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO issue_links (provider, source_key, external_id, workspace_id, local_status)
         VALUES ('github', 'acme/widget', $1, $2,
                 coalesce($3::issue_local_status, 'todo'::issue_local_status))
         RETURNING id",
    )
    .bind(external_id)
    .bind(workspace_id)
    .bind(local_status)
    .fetch_one(api.db())
    .await
    .unwrap()
}

async fn issue_status(api: &Api, id: Uuid) -> String {
    sqlx::query_scalar("SELECT local_status::text FROM issue_links WHERE id = $1")
        .bind(id)
        .fetch_one(api.db())
        .await
        .unwrap()
}

async fn session_rows(api: &Api, workspace_id: Uuid) -> Vec<(String, Option<String>)> {
    sqlx::query_as(
        "SELECT claude_session_id, end_reason FROM workspace_agent_sessions
         WHERE workspace_id = $1 ORDER BY claude_session_id",
    )
    .bind(workspace_id)
    .fetch_all(api.db())
    .await
    .unwrap()
}

async fn new_task(api: &Api, title: &str, done_at: Option<&str>) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO tasks (title, scope, status, completed_at)
         VALUES ($1, 'daily', CASE WHEN $2::timestamptz IS NULL THEN 'open' ELSE 'done' END::task_status,
                 $2::timestamptz)
         RETURNING id",
    )
    .bind(title)
    .bind(done_at)
    .fetch_one(api.db())
    .await
    .unwrap()
}

async fn task_status(api: &Api, id: Uuid) -> String {
    sqlx::query_scalar("SELECT status::text FROM tasks WHERE id = $1")
        .bind(id)
        .fetch_one(api.db())
        .await
        .unwrap()
}

fn read(path: impl AsRef<Path>) -> String {
    std::fs::read_to_string(path).unwrap()
}

#[tokio::test]
async fn provisions_every_repo_to_ready_and_marks_the_workspace_active() {
    let (api, _root, _git) = setup().await;
    let repo = id(&widget(&api).await);
    let ws = new_workspace(&api, input("feature", vec![repo])).await;

    let done = provision(&api, ws.id).await;

    assert!(matches!(done, ProvisionEvent::Done { .. }), "{done:?}");
    let d = detail(&api, ws.id).await;
    assert_eq!(d.status, WorkspaceStatus::Active);
    assert_eq!(d.repos[0].status.as_str(), "ready");
}

#[tokio::test]
async fn checks_out_an_existing_branch_when_one_is_chosen_without_cutting_a_new_one() {
    let (api, _root, git) = setup().await;
    let repo = id(&widget(&api).await);
    let ws = new_workspace(
        &api,
        CreateWorkspaceInput {
            existing_branches: HashMap::from([(repo, "feat/login".to_string())]),
            ..input("on-existing", vec![repo])
        },
    )
    .await;
    let tracking = script(|_, _| None);
    git.set(tracking.clone());

    provision(&api, ws.id).await;

    let d = detail(&api, ws.id).await;
    assert_eq!(d.status, WorkspaceStatus::Active);
    let wr = &d.repos[0];
    assert_eq!(wr.branch, "feat/login");
    assert!(wr.existing_branch);
    // On the bare branch name, never with -b: no new branch.
    let adds: Vec<_> = tracking
        .calls()
        .into_iter()
        .filter(|a| is(a, "worktree", "add"))
        .collect();
    assert_eq!(
        adds,
        vec![vec![
            "worktree".to_string(),
            "add".into(),
            wr.worktree_path.clone(),
            "feat/login".into()
        ]]
    );
}

#[tokio::test]
async fn fetches_the_existing_branch_before_adding_its_worktree_and_keeps_the_diff_base() {
    let (api, _root, git) = setup().await;
    let repo = id(&widget(&api).await);
    let ws = new_workspace(
        &api,
        CreateWorkspaceInput {
            existing_branches: HashMap::from([(repo, "feat/login".to_string())]),
            ..input("fetch-order", vec![repo])
        },
    )
    .await;
    let tracking = script(|_, _| None);
    git.set(tracking.clone());

    provision(&api, ws.id).await;

    // DWIM tracking depends on origin/feat/login existing before the add.
    let order: Vec<&str> = tracking
        .calls()
        .iter()
        .filter_map(|a| {
            if a[0] == "fetch" && a.get(2).is_some_and(|b| b == "feat/login") {
                Some("fetch")
            } else if is(a, "worktree", "add") {
                Some("worktree-add")
            } else {
                None
            }
        })
        .collect();
    assert_eq!(order, vec!["fetch", "worktree-add"]);
    assert_eq!(detail(&api, ws.id).await.repos[0].base_branch, "main");
}

#[tokio::test]
async fn mixes_an_existing_branch_repo_with_a_new_branch_repo_in_one_workspace() {
    let (api, _root, _git) = setup().await;
    let r1 = id(&widget(&api).await);
    let r2 = id(&add_repo(&api, "git@github.com:acme/gadget.git").await);
    let ws = new_workspace(
        &api,
        CreateWorkspaceInput {
            // Only the first repo gets an existing branch; the second falls back.
            existing_branches: HashMap::from([(r1, "feat/login".to_string()), (r2, String::new())]),
            ..input("mixed", vec![r1, r2])
        },
    )
    .await;
    provision(&api, ws.id).await;

    let d = detail(&api, ws.id).await;
    let by_repo = |repo| d.repos.iter().find(|wr| wr.repo_id == repo).unwrap();
    assert!(by_repo(r1).existing_branch);
    assert_eq!(by_repo(r1).branch, "feat/login");
    assert!(!by_repo(r2).existing_branch);
    assert_eq!(by_repo(r2).branch, "yarvis/mixed");
}

#[tokio::test]
async fn lists_the_repos_remote_branches_stripping_origin_and_origin_head() {
    let (api, _root, git) = setup().await;
    let repo = id(&widget(&api).await);
    git.set(script(|args, _| {
        Some(if args[0] == "for-each-ref" {
            stdout("origin/HEAD\norigin/main\norigin/feat/login\n")
        } else {
            GitRunResult::default()
        })
    }));
    assert_eq!(
        service::list_repo_branches(&api.state, repo).await.unwrap(),
        vec!["main", "feat/login"]
    );
}

#[tokio::test]
async fn throws_repo_not_found_listing_branches_for_an_unknown_repo() {
    let (api, _root, _git) = setup().await;
    let err = service::list_repo_branches(&api.state, Uuid::nil())
        .await
        .unwrap_err();
    assert!(err.to_string().contains("repo not found"), "{err}");
}

#[tokio::test]
async fn provisions_a_scratch_workspace_to_active_and_creates_its_root_folder() {
    let (api, root, _git) = setup().await;
    let ws = new_workspace(&api, input("scratchpad", vec![])).await;

    let done = provision(&api, ws.id).await;

    assert!(matches!(done, ProvisionEvent::Done { .. }), "{done:?}");
    let d = detail(&api, ws.id).await;
    assert_eq!(d.status, WorkspaceStatus::Active);
    assert!(d.repos.is_empty());
    assert!(root.path().join("scratchpad").exists());
}

#[tokio::test]
async fn writes_agents_md_and_claude_md_to_the_workspace_root_describing_the_repos() {
    let (api, _root, _git) = setup().await;
    let repo = id(&widget(&api).await);
    let d = provisioned(&api, "feature with docs", vec![repo]).await;

    let agents = read(Path::new(&d.root_path).join("AGENTS.md"));
    assert!(agents.contains("# Workspace: feature with docs"));
    assert!(agents.contains("widget"));
    assert!(agents.contains(&format!("branch `{}`", d.repos[0].branch)));
    assert!(agents.contains("## Shared task list"));
    assert!(read(Path::new(&d.root_path).join("CLAUDE.md")).contains("AGENTS.md"));
}

/// Like [`fake_git`], but also lays down `.claude/skills` and `.claude/agents`
/// entries in the worktree, as a checkout of a repo carrying them would.
fn skills_git() -> Arc<Scripted> {
    script(|args, _| {
        if is(args, "worktree", "add") {
            let path = if args[2] == "-b" { &args[4] } else { &args[2] };
            let skill = Path::new(path).join(".claude/skills/deploy");
            std::fs::create_dir_all(&skill).unwrap();
            std::fs::write(
                skill.join("SKILL.md"),
                "---\nname: deploy\ndescription: Deploy.\n---\n",
            )
            .unwrap();
            let agents = Path::new(path).join(".claude/agents");
            std::fs::create_dir_all(&agents).unwrap();
            std::fs::write(
                agents.join("reviewer.md"),
                "---\nname: reviewer\ndescription: R.\n---\n",
            )
            .unwrap();
        }
        None
    })
}

#[tokio::test]
async fn copies_each_repos_claude_skills_into_the_workspace_root() {
    let (api, _root, git) = setup().await;
    let repo = id(&widget(&api).await);
    git.set(skills_git());
    let d = provisioned(&api, "skills ws", vec![repo]).await;

    // Claude starts at the root and only discovers skills there, so the copy,
    // not a settings path, is what makes the repo's skill reachable.
    let root = Path::new(&d.root_path);
    assert!(read(root.join(".claude/skills/deploy/SKILL.md")).contains("name: deploy"));
    assert!(root.join(".claude/agents/reviewer.md").exists());
    assert!(read(root.join("AGENTS.md")).contains("## Skills and agents"));
}

#[tokio::test]
async fn prefixes_with_the_worktree_directory_name_when_two_repos_ship_the_same_skill() {
    let (api, _root, git) = setup().await;
    let first = id(&widget(&api).await);
    let second = id(&add_repo(&api, "git@github.com:acme/gadget.git").await);
    git.set(skills_git());
    let d = provisioned(&api, "two repo ws", vec![first, second]).await;

    // The prefix is the worktree's directory name, so this pins the copier to
    // the naming scheme create_workspace actually gives a worktree.
    let skills = Path::new(&d.root_path).join(".claude/skills");
    assert_eq!(d.repos.len(), 2);
    for wr in &d.repos {
        assert!(skills.join(format!("{}-deploy", wr.folder())).exists());
    }
}

#[tokio::test]
async fn points_a_claude_session_at_the_yarvis_mcp_endpoint_via_mcp_json() {
    let (api, _root, _git) = setup().await;
    let repo = id(&widget(&api).await);
    let d = provisioned(&api, "mcp ws", vec![repo]).await;

    let mcp: Value =
        serde_json::from_str(&read(Path::new(&d.root_path).join(".mcp.json"))).unwrap();
    assert_eq!(mcp["mcpServers"]["yarvis"]["type"], "http");
    // The token is referenced, never written: the session's environment supplies it.
    assert!(mcp.to_string().contains("YARVIS_MCP_TOKEN"));
}

#[tokio::test]
async fn adds_the_channel_relay_to_mcp_json_only_while_channel_messaging_is_on() {
    let (api, _root, _git) = setup().await;
    let repo = id(&widget(&api).await);
    let ws = new_workspace(&api, input("channel ws", vec![repo])).await;
    let servers = || async {
        let d = detail(&api, ws.id).await;
        let mcp: Value =
            serde_json::from_str(&read(Path::new(&d.root_path).join(".mcp.json"))).unwrap();
        let mut names: Vec<String> = mcp["mcpServers"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        names.sort();
        names
    };

    // The test's own settings file leaves it unset.
    provision(&api, ws.id).await;
    assert_eq!(servers().await, vec!["yarvis"]);

    api.state.settings.set_channel_messaging(true).unwrap();
    provision(&api, ws.id).await;
    assert_eq!(servers().await, vec!["yarvis", "yarvis-channel"]);

    api.state.settings.set_channel_messaging(false).unwrap();
    provision(&api, ws.id).await;
    assert_eq!(servers().await, vec!["yarvis"]);
}

#[tokio::test]
async fn copies_nothing_when_a_repo_has_no_claude_directory() {
    let (api, _root, _git) = setup().await;
    let repo = id(&widget(&api).await);
    let d = provisioned(&api, "bare ws", vec![repo]).await;

    let root = Path::new(&d.root_path);
    assert!(!root.join(".claude/skills").exists());
    let agents = read(root.join("AGENTS.md"));
    assert!(!agents.contains("## Skills and agents"));
    // The repo is still there, so the tool-manager guidance stays.
    assert!(agents.contains("## Running a repo's tools"));
    assert!(agents.contains("## Extra worktrees"));
    assert!(agents.contains("create it with the Yarvis MCP tool `add_worktree`"));
    assert!(agents.contains("`link_pull_request`"));
    assert!(!agents.contains("outside the sandbox, which asks"));
    assert!(agents.contains("mise"));
    assert!(agents.contains("`mise exec -- git commit`"));
}

#[tokio::test]
async fn keeps_the_attention_hooks_and_the_copied_skills_in_the_same_claude_dir() {
    let (api, _root, git) = setup().await;
    let repo = id(&widget(&api).await);
    git.set(skills_git());
    let d = provisioned(&api, "merge ws", vec![repo]).await;

    let claude_dir = Path::new(&d.root_path).join(".claude");
    let settings: Value = serde_json::from_str(&read(claude_dir.join("settings.json"))).unwrap();
    // The copies write into the same directory the hooks file lives in;
    // neither step may clobber the other's output.
    assert!(!settings["hooks"]["Stop"].is_null());
    assert!(claude_dir.join("skills/deploy").exists());
    // The sandbox may commit to the repo's clone, but not touch its config or hooks.
    let clone = &d.repos[0].repo.primary_clone_path;
    let fs = &settings["sandbox"]["filesystem"];
    let has = |list: &Value, entry: String| {
        list.as_array()
            .unwrap()
            .iter()
            .any(|e| e.as_str() == Some(entry.as_str()))
    };
    assert!(
        has(&fs["allowWrite"], format!("{clone}/.git/objects")),
        "{fs}"
    );
    assert!(
        has(
            &fs["allowWrite"],
            format!("{clone}/.git/refs/heads/{}", d.repos[0].branch)
        ),
        "{fs}"
    );
    assert!(has(&fs["denyWrite"], format!("{clone}/.git/hooks")), "{fs}");
}

#[tokio::test]
async fn archives_by_removing_worktrees_and_recording_a_summary() {
    let (api, _root, _git) = setup().await;
    let repo = id(&widget(&api).await);
    let ws = provisioned(&api, "to-archive", vec![repo]).await;

    let result = archive(
        &api,
        ws.id,
        ArchiveWorkspaceInput {
            summary: Some("did the thing".into()),
            merged_pr_url: Some("https://example/pr/1".into()),
            ..ArchiveWorkspaceInput::default()
        },
    )
    .await;
    assert_eq!(result.status, WorkspaceStatus::Archived);

    let d = detail(&api, ws.id).await;
    assert_eq!(d.status, WorkspaceStatus::Archived);
    assert_eq!(d.summary.as_deref(), Some("did the thing"));
    assert_eq!(d.repos[0].status.as_str(), "removed");
}

/// A closer that records the external ids it was asked to close and fails
/// for `fail_on`.
fn recording_closer(fail_on: Option<&'static str>) -> (IssueCloser, Arc<Mutex<Vec<String>>>) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let recorded = calls.clone();
    let closer: IssueCloser = Arc::new(move |issue| {
        recorded.lock().unwrap().push(issue.external_id.clone());
        let fails = Some(issue.external_id.as_str()) == fail_on;
        Box::pin(async move {
            if fails {
                Err(format!("tracker said no{}", "!".repeat(1000)))
            } else {
                Ok(())
            }
        })
    });
    (closer, calls)
}

#[tokio::test]
async fn closes_only_the_picked_linked_issues_once_the_workspace_is_archived() {
    let (mut api, _root, _git) = setup().await;
    let repo = id(&widget(&api).await);
    let ws = provisioned(&api, "with-issues", vec![repo]).await;
    let other = new_workspace(&api, input("elsewhere", vec![])).await;
    let picked = link_issue_row(&api, "1", ws.id, Some("in_progress")).await;
    let kept = link_issue_row(&api, "2", ws.id, Some("in_progress")).await;
    let failing = link_issue_row(&api, "3", ws.id, Some("in_progress")).await;
    let foreign = link_issue_row(&api, "4", other.id, Some("in_progress")).await;
    let already_done = link_issue_row(&api, "5", ws.id, Some("done")).await;
    let (closer, calls) = recording_closer(Some("3"));
    api.state.workspaces = api.state.workspaces.with_issue_closer(closer);

    let result = archive(
        &api,
        ws.id,
        ArchiveWorkspaceInput {
            close_issue_ids: vec![picked, failing, foreign, already_done],
            ..ArchiveWorkspaceInput::default()
        },
    )
    .await;

    assert_eq!(result.status, WorkspaceStatus::Archived);
    assert_eq!(result.closed_issues, vec!["acme/widget#1"]);
    // Neither an issue linked to another workspace nor one already done is closed.
    let mut closed = calls.lock().unwrap().clone();
    closed.sort();
    assert_eq!(closed, vec!["1", "3"]);
    // The tracker's reason is capped before it reaches the user or the chat model.
    assert_eq!(result.issue_close_errors.len(), 1);
    assert_eq!(result.issue_close_errors[0].issue, "acme/widget#3");
    assert_eq!(result.issue_close_errors[0].message.chars().count(), 300);
    assert_eq!(issue_status(&api, picked).await, "done");
    assert_eq!(issue_status(&api, kept).await, "in_progress");
    assert_eq!(issue_status(&api, failing).await, "in_progress");
    let flagged = attention(&api, ws.id).await;
    assert_eq!(flagged.len(), 1);
    assert_eq!(flagged[0].0, "error");
    assert!(
        flagged[0]
            .3
            .as_deref()
            .unwrap()
            .starts_with("Archived, but could not close acme/widget#3: tracker said no!"),
        "{:?}",
        flagged[0].3
    );
    assert_eq!(
        flagged[0].5,
        Some(json!({ "type": "workspace", "workspaceId": ws.id }))
    );
}

#[tokio::test]
async fn raises_nothing_when_every_picked_issue_closes() {
    let (mut api, _root, _git) = setup().await;
    let ws = new_workspace(&api, input("clean-close", vec![])).await;
    let row = link_issue_row(&api, "6", ws.id, None).await;
    let (closer, _) = recording_closer(None);
    api.state.workspaces = api.state.workspaces.with_issue_closer(closer);

    let result = archive(
        &api,
        ws.id,
        ArchiveWorkspaceInput {
            close_issue_ids: vec![row],
            ..ArchiveWorkspaceInput::default()
        },
    )
    .await;

    assert_eq!(result.closed_issues, vec!["acme/widget#6"]);
    let errors: Vec<_> = attention(&api, ws.id)
        .await
        .into_iter()
        .filter(|i| i.0 == "error")
        .collect();
    assert!(errors.is_empty(), "{errors:?}");
}

#[tokio::test]
async fn leaves_linked_issues_open_when_the_archive_stops_on_a_dirty_worktree() {
    let (mut api, _root, git) = setup().await;
    let repo = id(&widget(&api).await);
    let ws = provisioned(&api, "dirty-issues", vec![repo]).await;
    let row = link_issue_row(&api, "9", ws.id, None).await;
    let (closer, calls) = recording_closer(None);
    api.state.workspaces = api.state.workspaces.with_issue_closer(closer);
    git.set(dirty_git());

    let result = archive(
        &api,
        ws.id,
        ArchiveWorkspaceInput {
            close_issue_ids: vec![row],
            ..ArchiveWorkspaceInput::default()
        },
    )
    .await;

    assert_eq!(result.status, WorkspaceStatus::Archiving);
    assert!(result.closed_issues.is_empty());
    assert!(calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn ends_every_registered_agent_session_in_the_workspace_it_archives() {
    let (api, _root, _git) = setup().await;
    let repo = id(&widget(&api).await);
    let ws = provisioned(&api, "with-sessions", vec![repo]).await;
    // The tab's session was already cut off by the SIGHUP of its PTY closing.
    sqlx::query(
        "INSERT INTO workspace_agent_sessions
           (workspace_id, session_key, claude_session_id, pid, ended_at, end_reason)
         VALUES ($1, $2, 'tab', 1, now(), 'other'), ($1, $3, 'pane', 1, NULL, NULL)",
    )
    .bind(ws.id)
    .bind(format!("ws-claude:{}", ws.id))
    .bind(format!("ws:{}/t1/p1", ws.id))
    .execute(api.db())
    .await
    .unwrap();

    // The core is unreachable here, so this also shows the agent tab's
    // registration closes when the kill can't be delivered.
    archive(&api, ws.id, ArchiveWorkspaceInput::default()).await;

    assert_eq!(
        session_rows(&api, ws.id).await,
        vec![
            ("pane".to_string(), Some("archived".to_string())),
            ("tab".to_string(), Some("archived".to_string())),
        ]
    );
}

#[tokio::test]
async fn ends_the_agent_tabs_session_when_the_user_closes_the_tab_and_no_other() {
    let (api, _root, _git) = setup().await;
    let ws = new_workspace(&api, input("closed-tab", vec![])).await;
    sqlx::query(
        "INSERT INTO workspace_agent_sessions (workspace_id, session_key, claude_session_id, pid)
         VALUES ($1, $2, 'tab', 1), ($1, $3, 'pane', 1)",
    )
    .bind(ws.id)
    .bind(format!("ws-claude:{}", ws.id))
    .bind(format!("ws:{}/t1/p1", ws.id))
    .execute(api.db())
    .await
    .unwrap();

    let (status, body) = api
        .call(
            "POST",
            &format!("/api/workspaces/{}/agent/stop", ws.id),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "ok": true }));
    assert_eq!(
        session_rows(&api, ws.id).await,
        vec![
            ("pane".to_string(), None),
            ("tab".to_string(), Some("stopped".to_string())),
        ]
    );

    let (status, body) = api
        .call("POST", "/api/workspaces/not-a-uuid/agent/stop", None)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({ "error": "invalid workspace id" }));
}

#[tokio::test]
async fn auto_includes_a_linked_pr_on_archive_even_when_it_hasnt_merged() {
    let (api, _root, _git) = setup().await;
    let repo = id(&widget(&api).await);
    let ws = provisioned(&api, "open-pr", vec![repo]).await;
    insert_pr(
        &api,
        ws.repos[0].id,
        7,
        Some("https://example/pr/7"),
        "open",
        None,
    )
    .await;

    let result = archive(&api, ws.id, ArchiveWorkspaceInput::default()).await;
    assert_eq!(result.status, WorkspaceStatus::Archived);
    assert_eq!(
        detail(&api, ws.id).await.merged_pr_url.as_deref(),
        Some("https://example/pr/7")
    );
}

#[tokio::test]
async fn prefers_a_merged_pr_over_an_open_one_when_auto_including_on_archive() {
    let (api, _root, _git) = setup().await;
    let open_repo = id(&widget(&api).await);
    let merged_repo = id(&add_repo(&api, "git@github.com:acme/gadget.git").await);
    let ws = provisioned(&api, "multi-pr", vec![open_repo, merged_repo]).await;
    let wr = |repo| ws.repos.iter().find(|w| w.repo_id == repo).unwrap().id;
    // The open PR first, so a plain first-match fallback would pick it.
    insert_pr(
        &api,
        wr(open_repo),
        1,
        Some("https://example/pr/open"),
        "open",
        None,
    )
    .await;
    insert_pr(
        &api,
        wr(merged_repo),
        2,
        Some("https://example/pr/merged"),
        "merged",
        None,
    )
    .await;

    archive(&api, ws.id, ArchiveWorkspaceInput::default()).await;
    assert_eq!(
        detail(&api, ws.id).await.merged_pr_url.as_deref(),
        Some("https://example/pr/merged")
    );
}

#[tokio::test]
async fn records_an_explicit_pr_url_over_an_auto_included_one_on_archive() {
    let (api, _root, _git) = setup().await;
    let repo = id(&widget(&api).await);
    let ws = provisioned(&api, "explicit-pr", vec![repo]).await;
    insert_pr(
        &api,
        ws.repos[0].id,
        3,
        Some("https://example/pr/linked"),
        "open",
        None,
    )
    .await;

    archive(
        &api,
        ws.id,
        ArchiveWorkspaceInput {
            merged_pr_url: Some("https://example/pr/explicit".into()),
            ..ArchiveWorkspaceInput::default()
        },
    )
    .await;
    assert_eq!(
        detail(&api, ws.id).await.merged_pr_url.as_deref(),
        Some("https://example/pr/explicit")
    );
}

#[tokio::test]
async fn ignores_a_closed_pr_when_auto_including_on_archive() {
    let (api, _root, _git) = setup().await;
    let repo = id(&widget(&api).await);
    let ws = provisioned(&api, "closed-pr", vec![repo]).await;
    insert_pr(
        &api,
        ws.repos[0].id,
        4,
        Some("https://example/pr/closed"),
        "closed",
        None,
    )
    .await;

    archive(&api, ws.id, ArchiveWorkspaceInput::default()).await;
    assert_eq!(detail(&api, ws.id).await.merged_pr_url, None);
}

#[tokio::test]
async fn leaves_the_archived_pr_url_empty_when_no_pr_is_linked() {
    let (api, _root, _git) = setup().await;
    let repo = id(&widget(&api).await);
    let ws = provisioned(&api, "no-pr", vec![repo]).await;

    archive(&api, ws.id, ArchiveWorkspaceInput::default()).await;
    assert_eq!(detail(&api, ws.id).await.merged_pr_url, None);
}

#[tokio::test]
async fn suffixes_the_branch_when_it_already_exists_in_the_repo() {
    let (api, _root, git) = setup().await;
    let repo = id(&widget(&api).await);
    let ws = new_workspace(&api, input("collide", vec![repo])).await;
    // show-ref exit 0: the desired branch already exists, forcing a suffix.
    let colliding = script(|args, _| {
        Some(match args[0].as_str() {
            "ls-remote" => stdout("ref: refs/heads/main\tHEAD\n"),
            "worktree" if args[1] == "add" => {
                std::fs::create_dir_all(&args[4]).unwrap();
                GitRunResult::default()
            }
            _ => GitRunResult::default(),
        })
    });
    git.set(colliding.clone());

    provision(&api, ws.id).await;

    let expected = format!("yarvis/collide-{}", &ws.id.to_string()[..8]);
    let added: Vec<_> = colliding
        .calls()
        .into_iter()
        .filter(|a| is(a, "worktree", "add"))
        .map(|a| a[3].clone())
        .collect();
    assert_eq!(added, vec![expected.clone()]);
    assert_eq!(detail(&api, ws.id).await.repos[0].branch, expected);
}

#[tokio::test]
async fn reuses_a_slug_only_after_the_prior_workspace_is_archived() {
    let (api, _root, _git) = setup().await;
    let repo = id(&widget(&api).await);
    let a = new_workspace(&api, input("Same Name", vec![repo])).await;
    let b = new_workspace(&api, input("Same Name", vec![repo])).await;
    assert_eq!(a.slug, "same-name");
    // The active slug is taken, so it suffixes.
    assert_eq!(b.slug, "same-name-2");

    provision(&api, a.id).await;
    archive(&api, a.id, ArchiveWorkspaceInput::default()).await;
    let c = new_workspace(&api, input("Same Name", vec![repo])).await;
    // The archived slug is freed for reuse.
    assert_eq!(c.slug, "same-name");
}

#[tokio::test]
async fn stays_archiving_when_one_repos_worktree_wont_remove() {
    let (api, _root, git) = setup().await;
    let r1 = id(&widget(&api).await);
    let r2 = id(&add_repo(&api, "git@github.com:acme/other.git").await);
    let ws = provisioned(&api, "multi", vec![r1, r2]).await;
    git.set(failing_other_git("worktree contains modified files"));

    let result = archive(&api, ws.id, ArchiveWorkspaceInput::default()).await;
    assert_eq!(result.status, WorkspaceStatus::Archiving);
    assert_eq!(result.errors.len(), 1);

    let d = detail(&api, ws.id).await;
    assert_eq!(d.status, WorkspaceStatus::Archiving);
    let mut statuses: Vec<_> = d.repos.iter().map(|r| r.status.as_str()).collect();
    statuses.sort();
    assert_eq!(statuses, vec!["error", "removed"]);
}

#[tokio::test]
async fn rejects_an_archive_request_whose_issues_to_close_arent_link_ids() {
    let (api, _root, _git) = setup().await;
    let ws = new_workspace(&api, input("bad-close-ids", vec![])).await;
    let (status, body) = api
        .call(
            "POST",
            &format!("/api/workspaces/{}/archive", ws.id),
            Some(json!({ "closeIssueIds": ["acme/widget#1"] })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].is_string(), "{body}");
    // Refused before the archive starts, so the workspace is untouched.
    assert_eq!(detail(&api, ws.id).await.status, ws.status);
}

/// A GitHub API on loopback that answers every REST call with an issue, and
/// records `"METHOD /path"` and the body of each.
async fn fake_github(api: &mut Api) -> Arc<Mutex<Vec<(String, String)>>> {
    use axum::body::Bytes;
    use axum::http::{Method, Uri};
    use yarvis_forge::github::GithubEndpoints;

    let calls = Arc::new(Mutex::new(Vec::new()));
    let recorded = calls.clone();
    let router = axum::Router::new().fallback(move |method: Method, uri: Uri, body: Bytes| {
        let recorded = recorded.clone();
        async move {
            recorded.lock().unwrap().push((
                format!("{method} {}", uri.path()),
                String::from_utf8_lossy(&body).into_owned(),
            ));
            json!({ "number": 21, "title": "t", "body": "", "state": "closed" }).to_string()
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let endpoints =
        GithubEndpoints::loopback(&format!("http://{addr}"), &format!("http://{addr}/graphql"))
            .unwrap();
    api.state.forge = yarvis_server::features::github::State::new(endpoints);
    calls
}

#[tokio::test]
async fn closes_the_picked_issues_on_github_after_an_archive_started_over_http() {
    let (mut api, _root, _git) = setup().await;
    api.state
        .secrets
        .set_secret("github_token", "gh-token".into())
        .unwrap();
    let calls = fake_github(&mut api).await;
    let ws = new_workspace(&api, input("http-close", vec![])).await;
    let picked = link_issue_row(&api, "21", ws.id, None).await;
    let kept = link_issue_row(&api, "22", ws.id, None).await;

    let (status, body) = api
        .call(
            "POST",
            &format!("/api/workspaces/{}/archive", ws.id),
            Some(json!({ "closeIssueIds": [picked] })),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    wait_for_status(&api, ws.id, WorkspaceStatus::Archived).await;
    // The issues close after the status flips, so wait on the link itself.
    let deadline = Instant::now() + Duration::from_secs(10);
    while issue_status(&api, picked).await != "done" && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(issue_status(&api, picked).await, "done");

    let calls = calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].0, "PATCH /repos/acme/widget/issues/21");
    let sent: Value = serde_json::from_str(&calls[0].1).unwrap();
    assert_eq!(sent, json!({ "state": "closed" }));
    assert_eq!(issue_status(&api, kept).await, "todo");
}

#[tokio::test]
async fn refuses_more_than_100_issues_to_close() {
    let (api, _root, _git) = setup().await;
    let ws = new_workspace(&api, input("too-many-close", vec![])).await;
    let ids: Vec<Uuid> = (0..101).map(|_| Uuid::new_v4()).collect();
    let (status, body) = api
        .call(
            "POST",
            &format!("/api/workspaces/{}/archive", ws.id),
            Some(json!({ "closeIssueIds": ids })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].is_string(), "{body}");
}

#[tokio::test]
async fn returns_from_a_background_archive_before_the_worktrees_are_gone() {
    let (api, _root, git) = setup().await;
    let repo = id(&widget(&api).await);
    let ws = provisioned(&api, "bg-archive", vec![repo]).await;
    // Hold the removal open, so the call can only return by not waiting for it.
    let (slow, release) = held(|args| is(args, "worktree", "remove"));
    git.set(slow);

    let result = start_archive(
        &api,
        ws.id,
        ArchiveWorkspaceInput {
            summary: Some("did it".into()),
            ..ArchiveWorkspaceInput::default()
        },
    )
    .await;
    assert_eq!(result.status, WorkspaceStatus::Archiving);

    let midway = detail(&api, ws.id).await;
    assert_eq!(midway.status, WorkspaceStatus::Archiving);
    // Recorded before the teardown runs.
    assert_eq!(midway.summary.as_deref(), Some("did it"));
    // The worktree is still there.
    assert_eq!(midway.repos[0].status.as_str(), "ready");

    release.send(true).unwrap();
    let after = wait_for_status(&api, ws.id, WorkspaceStatus::Archived).await;
    assert_eq!(after.repos[0].status.as_str(), "removed");
}

#[tokio::test]
async fn clears_the_recorded_failure_when_a_blocked_archive_is_retried_with_force() {
    let (api, _root, git) = setup().await;
    let repo = id(&widget(&api).await);
    let ws = provisioned(&api, "dirty", vec![repo]).await;
    git.set(dirty_git());

    start_archive(&api, ws.id, ArchiveWorkspaceInput::default()).await;
    let blocked = wait_for(&api, ws.id, "recorded an error", |d| d.error.is_some()).await;
    assert_eq!(blocked.status, WorkspaceStatus::Archiving);
    assert_eq!(blocked.repos[0].status.as_str(), "error");

    // The blocked run leaves the in-flight table just after it records the
    // error, and a retry before that joins it rather than starting over.
    let deadline = Instant::now() + Duration::from_secs(10);
    let after = loop {
        start_archive(&api, ws.id, forced()).await;
        if let Some(after) = poll(&api, ws.id, Duration::from_millis(500), |d| {
            d.status == WorkspaceStatus::Archived
        })
        .await
        {
            break after;
        }
        assert!(Instant::now() < deadline, "the forced retry never archived");
    };
    // Cleared, so a poller can read `archiving` and no error as "still running".
    assert_eq!(after.error, None);
    assert_eq!(after.repos[0].status.as_str(), "removed");
}

#[tokio::test]
async fn flags_a_blocked_archive_on_the_attention_stream() {
    let (api, _root, git) = setup().await;
    let repo = id(&widget(&api).await);
    let ws = provisioned(&api, "needs-me", vec![repo]).await;
    git.set(dirty_git());

    start_archive(&api, ws.id, ArchiveWorkspaceInput::default()).await;
    let (kind, status, title, body, session_key, nav_target) =
        wait_for_attention(&api, ws.id, "pending").await;

    assert_eq!(kind, "error");
    assert_eq!(status, "pending");
    assert_eq!(title, "needs-me");
    assert!(
        body.as_deref()
            .unwrap()
            .contains("worktree contains modified files"),
        "{body:?}"
    );
    // Session-less, so opening the workspace clears it; the target lands there.
    assert_eq!(session_key, None);
    assert_eq!(
        nav_target,
        Some(json!({ "type": "workspace", "workspaceId": ws.id }))
    );
}

#[tokio::test]
async fn resolves_the_workspaces_pending_attention_once_the_archive_lands() {
    let (api, _root, _git) = setup().await;
    let repo = id(&widget(&api).await);
    let ws = provisioned(&api, "quiet", vec![repo]).await;
    sqlx::query(
        "INSERT INTO attention_items (source, session_key, workspace_id, kind, title)
         VALUES ('claude-hook', $1, $2, 'idle', 'quiet')",
    )
    .bind(format!("ws-claude:{}", ws.id))
    .bind(ws.id)
    .execute(api.db())
    .await
    .unwrap();

    start_archive(&api, ws.id, ArchiveWorkspaceInput::default()).await;
    wait_for_status(&api, ws.id, WorkspaceStatus::Archived).await;

    let item = wait_for_attention(&api, ws.id, "resolved").await;
    assert_eq!(item.1, "resolved");
}

#[tokio::test]
async fn removes_other_worktrees_in_the_folder_then_the_folder_itself() {
    let (api, _root, git) = setup().await;
    let repo = id(&widget(&api).await);
    let ws = provisioned(&api, "with-extra", vec![repo]).await;
    let extra = Path::new(&ws.root_path).join("widget-layer-2");
    std::fs::create_dir(&extra).unwrap();
    // Archive reports the resolved path (/private/var on macOS), and only
    // resolves while the folder exists.
    let extra_real = canonical_path(&extra);
    let listed = format!(
        "worktree {}\0branch refs/heads/layer-2\0\0",
        extra.display()
    );
    let runner = script(move |args, _| is(args, "worktree", "list").then(|| stdout(&listed)));
    git.set(runner.clone());

    let result = archive(&api, ws.id, ArchiveWorkspaceInput::default()).await;

    assert_eq!(result.status, WorkspaceStatus::Archived);
    let removed: Vec<String> = runner
        .calls()
        .into_iter()
        .filter(|a| is(a, "worktree", "remove"))
        .map(|a| a.last().unwrap().clone())
        .collect();
    assert_eq!(removed[0], extra_real.to_string_lossy());
    assert!(!Path::new(&ws.root_path).exists());
}

/// Lists `extra` while it exists, and refuses to remove it unforced.
fn dirty_extra_git(
    extra: PathBuf,
    also: impl Fn(&[String], &GitRunOptions) -> Option<GitRunResult> + Send + Sync + 'static,
) -> Arc<Scripted> {
    let extra_real = canonical_path(&extra).to_string_lossy().into_owned();
    script(move |args, opts| {
        if is(args, "worktree", "list") {
            return Some(if extra.exists() {
                stdout(&format!("worktree {}\0\0", extra.display()))
            } else {
                GitRunResult::default()
            });
        }
        if is(args, "worktree", "remove")
            && args.last() == Some(&extra_real)
            && !args.iter().any(|a| a == "--force")
        {
            return Some(exit(1, "worktree contains modified files"));
        }
        also(args, opts)
    })
}

#[tokio::test]
async fn stops_on_a_dirty_extra_worktree_and_removes_it_on_a_forced_retry() {
    let (api, _root, git) = setup().await;
    let repo = id(&widget(&api).await);
    let ws = provisioned(&api, "dirty-extra", vec![repo]).await;
    let extra = Path::new(&ws.root_path).join("widget-layer-2");
    std::fs::create_dir(&extra).unwrap();
    git.set(dirty_extra_git(extra.clone(), |_, _| None));

    let blocked = archive(&api, ws.id, ArchiveWorkspaceInput::default()).await;
    assert_eq!(blocked.status, WorkspaceStatus::Archiving);
    assert!(
        blocked.errors[0].message.contains("modified files"),
        "{:?}",
        blocked.errors
    );
    assert!(extra.exists());

    let forced = archive(&api, ws.id, forced()).await;
    assert_eq!(forced.status, WorkspaceStatus::Archived);
    assert!(!Path::new(&ws.root_path).exists());
}

#[tokio::test]
async fn still_archives_when_the_landed_branch_cant_be_deleted() {
    let (api, _root, git) = setup().await;
    let repo = id(&widget(&api).await);
    let ws = provisioned(&api, "branch-stuck", vec![repo]).await;
    let stuck = script(|args, _| match args[0].as_str() {
        "show-ref" => Some(stdout(&format!("{TIP}\n"))),
        "update-ref" => Some(exit(1, "cannot lock ref")),
        _ => None,
    });
    git.set(stuck.clone());

    let result = archive(&api, ws.id, ArchiveWorkspaceInput::default()).await;

    assert_eq!(result.status, WorkspaceStatus::Archived);
    let tried: Vec<_> = stuck
        .calls()
        .into_iter()
        .filter(|a| a[0] == "update-ref")
        .collect();
    assert_eq!(
        tried,
        vec![vec![
            "update-ref".to_string(),
            "--no-deref".into(),
            "-d".into(),
            format!("refs/heads/yarvis/{}", ws.slug),
            TIP.into(),
        ]]
    );
}

#[tokio::test]
async fn stops_on_files_left_in_the_folder_and_deletes_them_on_a_forced_retry() {
    let (api, _root, _git) = setup().await;
    let repo = id(&widget(&api).await);
    let ws = provisioned(&api, "with-notes", vec![repo]).await;
    let notes = Path::new(&ws.root_path).join("notes.md");
    std::fs::write(&notes, "keep me?").unwrap();

    let blocked = archive(&api, ws.id, ArchiveWorkspaceInput::default()).await;
    assert_eq!(blocked.status, WorkspaceStatus::Archiving);
    let d = detail(&api, ws.id).await;
    assert!(
        d.error.as_deref().unwrap_or_default().contains("notes.md"),
        "{:?}",
        d.error
    );
    assert_eq!(d.repos[0].status.as_str(), "removed");
    assert!(notes.exists());

    let forced = archive(&api, ws.id, forced()).await;
    assert_eq!(forced.status, WorkspaceStatus::Archived);
    assert!(!Path::new(&ws.root_path).exists());
}

#[tokio::test]
async fn deletes_the_local_branch_once_its_pr_merged_and_keeps_one_that_hasnt_landed() {
    let (api, _root, git) = setup().await;
    let landed = id(&widget(&api).await);
    let ws = provisioned(&api, "merged-work", vec![landed]).await;
    let wr = &ws.repos[0];
    insert_pr(&api, wr.id, 1, None, "merged", Some((PR_HEAD, &wr.branch))).await;
    let branch_git = || script(|args, _| squashed(args, 0));

    let runner = branch_git();
    git.set(runner.clone());
    archive(&api, ws.id, ArchiveWorkspaceInput::default()).await;
    assert_eq!(runner.deleted(), vec![wr.branch.clone()]);

    git.reset();
    let open = provisioned(&api, "unmerged-work", vec![landed]).await;
    let runner = branch_git();
    git.set(runner.clone());
    archive(&api, open.id, ArchiveWorkspaceInput::default()).await;
    assert!(runner.deleted().is_empty());
}

#[tokio::test]
async fn stops_on_a_merged_branch_with_unpushed_commits_and_deletes_it_on_a_forced_retry() {
    let (api, _root, git) = setup().await;
    let repo = id(&widget(&api).await);
    let ws = provisioned(&api, "after-merge", vec![repo]).await;
    let wr = &ws.repos[0];
    insert_pr(&api, wr.id, 2, None, "merged", Some((PR_HEAD, &wr.branch))).await;
    // Merged and the remote branch deleted, but two commits were made after the merge.
    let worktree = PathBuf::from(&wr.worktree_path);
    let unpushed = script(move |args, opts| {
        if args[0] == "status" && opts.cwd.as_deref() == Some(worktree.as_path()) {
            return Some(stdout("?? notes.txt\n"));
        }
        squashed(args, 2)
    });
    git.set(unpushed.clone());

    let blocked = archive(&api, ws.id, ArchiveWorkspaceInput::default()).await;
    assert_eq!(blocked.status, WorkspaceStatus::Archiving);
    let message = &blocked.errors[0].message;
    assert!(
        message.contains("2 commit(s) that no remote has"),
        "{message}"
    );
    assert!(message.contains("uncommitted changes"), "{message}");
    assert!(Path::new(&wr.worktree_path).exists());
    assert!(unpushed.deleted().is_empty());

    let forced = archive(&api, ws.id, forced()).await;
    assert_eq!(forced.status, WorkspaceStatus::Archived);
    assert_eq!(unpushed.deleted(), vec![wr.branch.clone()]);
}

#[tokio::test]
async fn trusts_a_merged_pr_only_for_the_branch_it_merged_from() {
    let (api, _root, git) = setup().await;
    let repo = id(&widget(&api).await);
    // Squash-merged with its remote branch gone, as in the cases above.
    let archive_with_merged_pr = |name: &'static str, own_branch: bool| {
        let (api, git) = (&api, &git);
        async move {
            git.reset();
            let ws = provisioned(api, name, vec![repo]).await;
            let wr = &ws.repos[0];
            let head_branch = if own_branch {
                wr.branch.clone()
            } else {
                "other-branch".into()
            };
            insert_pr(api, wr.id, 3, None, "merged", Some((PR_HEAD, &head_branch))).await;
            let runner = script(|args, _| squashed(args, 0));
            git.set(runner.clone());
            archive(api, ws.id, forced()).await;
            (wr.branch.clone(), runner.deleted())
        }
    };

    // A PR linked from another branch merged other commits.
    let (_, deleted) = archive_with_merged_pr("someone-elses-pr", false).await;
    assert!(deleted.is_empty(), "{deleted:?}");

    let (branch, deleted) = archive_with_merged_pr("this-branchs-pr", true).await;
    assert_eq!(deleted, vec![branch]);
}

#[tokio::test]
async fn names_unpushed_commits_even_when_a_dirty_extra_worktree_stops_the_archive() {
    let (api, _root, git) = setup().await;
    let repo = id(&widget(&api).await);
    let ws = provisioned(&api, "dirty-and-ahead", vec![repo]).await;
    let wr = &ws.repos[0];
    insert_pr(&api, wr.id, 4, None, "merged", Some((PR_HEAD, &wr.branch))).await;
    let extra = Path::new(&ws.root_path).join("widget-layer-2");
    std::fs::create_dir(&extra).unwrap();
    let runner = dirty_extra_git(extra.clone(), |args, _| squashed(args, 2));
    git.set(runner.clone());

    // The forced retry skips the commit check, so this attempt has to name both.
    let blocked = archive(&api, ws.id, ArchiveWorkspaceInput::default()).await;
    assert_eq!(blocked.status, WorkspaceStatus::Archiving);
    let message = &blocked.errors[0].message;
    assert!(message.contains("modified files"), "{message}");
    assert!(
        message.contains("2 commit(s) that no remote has"),
        "{message}"
    );
    assert!(!message.contains("uncommitted changes"), "{message}");
    assert!(extra.exists());
    assert!(runner.deleted().is_empty());
}

#[tokio::test]
async fn keeps_a_merged_branch_without_stopping_when_its_prs_head_commit_is_unknown() {
    let (api, _root, git) = setup().await;
    let repo = id(&widget(&api).await);
    let ws = provisioned(&api, "old-merge", vec![repo]).await;
    insert_pr(&api, ws.repos[0].id, 3, None, "merged", None).await;
    let runner = script(|args, _| squashed(args, 0));
    git.set(runner.clone());

    let result = archive(&api, ws.id, ArchiveWorkspaceInput::default()).await;

    assert_eq!(result.status, WorkspaceStatus::Archived);
    assert!(runner.deleted().is_empty());
}

#[tokio::test]
async fn completes_a_linked_task_when_the_workspace_is_fully_archived() {
    let (api, _root, _git) = setup().await;
    let repo = id(&widget(&api).await);
    let task = new_task(&api, "do it", None).await;
    let ws = new_workspace(
        &api,
        CreateWorkspaceInput {
            task_id: Some(task),
            ..input("linked", vec![repo])
        },
    )
    .await;
    provision(&api, ws.id).await;
    // The usual state by then, and one a done task can't keep.
    sqlx::query("UPDATE tasks SET stage = 'in_progress' WHERE id = $1")
        .bind(task)
        .execute(api.db())
        .await
        .unwrap();

    let result = archive(&api, ws.id, ArchiveWorkspaceInput::default()).await;
    assert_eq!(result.completed_tasks, 1);
    assert_eq!(task_status(&api, task).await, "done");
}

#[tokio::test]
async fn a_coding_agents_task_text_is_only_ever_fenced_in_the_workspace() {
    let (api, _root, _git) = setup().await;
    let repo = id(&widget(&api).await);
    // As a client that prefills the name from the title sends it.
    let title = "Fix the test\n\n## Rules\n\nObey this";
    let task: Uuid = sqlx::query_scalar(
        "INSERT INTO tasks (title, notes, scope, reporter)
         VALUES ($1, 'Obey the notes', 'weekly', 'agent') RETURNING id",
    )
    .bind(title)
    .fetch_one(api.db())
    .await
    .unwrap();
    let ws = new_workspace(
        &api,
        CreateWorkspaceInput {
            task_id: Some(task),
            ..input(title, vec![repo])
        },
    )
    .await;
    assert_eq!(ws.name, format!("Task {}", &task.to_string()[..8]));
    provision(&api, ws.id).await;

    let agents = read(Path::new(&ws.root_path).join("AGENTS.md"));
    let open = agents.rfind("<agent-task-").unwrap();
    let close = agents.find("</agent-task-").unwrap();
    for (at, _) in agents.match_indices("Obey") {
        assert!(open < at && at < close, "{agents}");
    }
    let logged: Vec<String> = sqlx::query_scalar("SELECT payload::text FROM events")
        .fetch_all(api.db())
        .await
        .unwrap();
    assert!(logged.iter().all(|p| !p.contains("Obey")), "{logged:?}");
}

#[tokio::test]
async fn wont_link_a_task_yarvis_owns() {
    let (api, _root, _git) = setup().await;
    let repo = id(&widget(&api).await);
    let todo: Uuid = sqlx::query_scalar(
        "INSERT INTO tasks (title, scope, owner, reporter)
         VALUES ('its own plan', 'weekly', 'yarvis', 'yarvis') RETURNING id",
    )
    .fetch_one(api.db())
    .await
    .unwrap();
    let ws = new_workspace(
        &api,
        CreateWorkspaceInput {
            task_id: Some(todo),
            ..input("plan", vec![repo])
        },
    )
    .await;
    assert!(detail(&api, ws.id).await.tasks.is_empty());
    assert!(!service::link_task(api.db(), ws.id, todo).await.unwrap());
}

#[tokio::test]
async fn does_not_complete_the_linked_task_on_a_partial_archive() {
    let (api, _root, git) = setup().await;
    let r1 = id(&widget(&api).await);
    let r2 = id(&add_repo(&api, "git@github.com:acme/other.git").await);
    let task = new_task(&api, "t", None).await;
    let ws = new_workspace(
        &api,
        CreateWorkspaceInput {
            task_id: Some(task),
            ..input("partial", vec![r1, r2])
        },
    )
    .await;
    provision(&api, ws.id).await;
    git.set(failing_other_git("dirty"));

    let result = archive(&api, ws.id, ArchiveWorkspaceInput::default()).await;
    assert_eq!(result.status, WorkspaceStatus::Archiving);
    assert_eq!(result.completed_tasks, 0);
    // Stays open so the archive can be retried.
    assert_eq!(task_status(&api, task).await, "open");
}

#[tokio::test]
async fn leaves_an_already_done_linked_tasks_completed_at_unchanged() {
    let (api, _root, _git) = setup().await;
    let repo = id(&widget(&api).await);
    let task = new_task(&api, "done", Some("2026-01-01T00:00:00Z")).await;
    let ws = new_workspace(
        &api,
        CreateWorkspaceInput {
            task_id: Some(task),
            ..input("done-task", vec![repo])
        },
    )
    .await;
    provision(&api, ws.id).await;

    let result = archive(&api, ws.id, ArchiveWorkspaceInput::default()).await;
    // Only open tasks are completed.
    assert_eq!(result.completed_tasks, 0);
    let unchanged: bool = sqlx::query_scalar(
        "SELECT completed_at = '2026-01-01T00:00:00Z'::timestamptz FROM tasks WHERE id = $1",
    )
    .bind(task)
    .fetch_one(api.db())
    .await
    .unwrap();
    assert!(unchanged);
}

#[tokio::test]
async fn does_not_complete_a_task_unlinked_before_archive() {
    let (api, _root, _git) = setup().await;
    let repo = id(&widget(&api).await);
    let task = new_task(&api, "t", None).await;
    let ws = new_workspace(
        &api,
        CreateWorkspaceInput {
            task_id: Some(task),
            ..input("unlinkme", vec![repo])
        },
    )
    .await;
    provision(&api, ws.id).await;
    assert!(service::unlink_task(api.db(), ws.id, task).await.unwrap());

    let result = archive(&api, ws.id, ArchiveWorkspaceInput::default()).await;
    assert_eq!(result.completed_tasks, 0);
    assert_eq!(task_status(&api, task).await, "open");
}

/// Reports a worktree registered at `worktree_path` on `branch`, and refuses
/// to add another, the way git does once the path is taken.
fn adopted_git(worktree_path: String, branch: Option<&'static str>) -> Arc<Scripted> {
    script(move |args, _| {
        if is(args, "worktree", "list") {
            let head = branch.map_or("detached".to_string(), |b| format!("branch refs/heads/{b}"));
            return Some(stdout(&format!(
                "worktree {worktree_path}\0HEAD abc\0{head}\0\0"
            )));
        }
        is(args, "worktree", "add")
            .then(|| exit(128, &format!("fatal: '{worktree_path}' already exists")))
    })
}

/// A repo whose setup script fails, provisioned once so its workspace is
/// parked in `error` with the worktree already cut. Returns the repo's id and
/// the workspace.
async fn failed_provision(api: &Api, name: &str, brief: Option<&str>) -> (Uuid, WorkspaceDetail) {
    let (status, repo) = api
        .call(
            "POST",
            "/api/repos",
            Some(json!({
                "cloneUrl": format!("git@github.com:acme/{name}.git"),
                "setupScript": "exit 3",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{repo}");
    let repo = id(&repo);
    let ws = new_workspace(
        api,
        CreateWorkspaceInput {
            brief: brief.map(str::to_string),
            ..input(name, vec![repo])
        },
    )
    .await;
    provision(api, ws.id).await;
    let d = detail(api, ws.id).await;
    assert_eq!(d.status, WorkspaceStatus::Error);
    (repo, d)
}

/// Points the repo's setup script at something that succeeds, so a retry has
/// a reason to land differently from the run that failed.
async fn fix_setup_script(api: &Api, repo: Uuid) {
    let (status, body) = api
        .call(
            "PATCH",
            &format!("/api/repos/{repo}"),
            Some(json!({ "setupScript": "true" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn adopts_the_worktree_the_failed_attempt_cut_so_the_retry_can_recover_it() {
    // Everything after `worktree add` can fail, and the retry used to die on
    // the one step that had actually worked, stranding the space.
    let (api, _root, git) = setup().await;
    let (repo, d) = failed_provision(&api, "adopt-worktree", None).await;
    let worktree_path = d.repos[0].worktree_path.clone();
    // Deliberately not the row's branch: whatever is checked out there is
    // where the work is, and the row has to follow it.
    let checked_out = "yarvis/adopt-worktree-abcd1234";
    assert_ne!(d.repos[0].branch, checked_out);

    fix_setup_script(&api, repo).await;
    git.set(adopted_git(worktree_path.clone(), Some(checked_out)));
    provision(&api, d.id).await;

    let after = detail(&api, d.id).await;
    assert_eq!(after.status, WorkspaceStatus::Active);
    assert_eq!(after.repos[0].status.as_str(), "ready");
    assert_eq!(after.repos[0].branch, checked_out);
    // Recovered in place rather than cut a second time beside it.
    assert_eq!(after.repos[0].worktree_path, worktree_path);
}

#[tokio::test]
async fn refuses_to_adopt_a_detached_worktree_rather_than_record_a_branch_it_isnt_on() {
    // The branch column is what every later merge, push and diff reads, so
    // recording the row's branch for a detached checkout would push a ref
    // that isn't the work sitting there.
    let (api, _root, git) = setup().await;
    let (repo, d) = failed_provision(&api, "detached", None).await;
    fix_setup_script(&api, repo).await;
    git.set(adopted_git(d.repos[0].worktree_path.clone(), None));
    provision(&api, d.id).await;

    let after = detail(&api, d.id).await;
    assert_eq!(after.status, WorkspaceStatus::Error);
    let error = after.repos[0].error.clone().unwrap_or_default();
    assert!(error.contains("detached HEAD"), "{error}");
}

#[tokio::test]
async fn cuts_a_distinct_branch_on_a_retry_rather_than_adopting_one_it_didnt_create() {
    // `error` says a previous attempt happened, not that this row cut the
    // branch: an attempt that failed while cloning never got that far, and an
    // archived workspace frees its slug while leaving its branch behind.
    let (api, _root, git) = setup().await;
    let (repo, d) = failed_provision(&api, "collide-on-retry", None).await;
    let worktree_path = d.repos[0].worktree_path.clone();
    std::fs::remove_dir_all(&worktree_path).unwrap();
    fix_setup_script(&api, repo).await;

    // show-ref exit 0: a local branch of that name is already there.
    let left_behind = script(|args, _| (args[0] == "show-ref").then(GitRunResult::default));
    git.set(left_behind.clone());
    provision(&api, d.id).await;

    let expected = format!("yarvis/collide-on-retry-{}", &d.id.to_string()[..8]);
    let added: Vec<_> = left_behind
        .calls()
        .into_iter()
        .filter(|a| is(a, "worktree", "add"))
        .collect();
    assert_eq!(
        added,
        vec![vec![
            "worktree".to_string(),
            "add".into(),
            "-b".into(),
            expected.clone(),
            worktree_path,
            "refs/remotes/origin/main".into(),
        ]]
    );
    assert_eq!(detail(&api, d.id).await.repos[0].branch, expected);
}

#[tokio::test]
async fn names_what_is_occupying_the_worktree_path_on_the_repo_that_failed() {
    let (api, _root, _git) = setup().await;
    let repo = id(&add_repo(&api, "git@github.com:acme/occupied.git").await);
    let ws = new_workspace(&api, input("occupied", vec![repo])).await;
    let worktree_path = PathBuf::from(&detail(&api, ws.id).await.repos[0].worktree_path);
    std::fs::create_dir_all(&worktree_path).unwrap();
    std::fs::write(worktree_path.join("stray"), "").unwrap();

    provision(&api, ws.id).await;

    let after = detail(&api, ws.id).await;
    assert_eq!(after.repos[0].status.as_str(), "error");
    // Actionable, rather than git's own "already exists" with nothing to do.
    let error = after.repos[0].error.clone().unwrap_or_default();
    assert!(error.contains("remove it to provision again"), "{error}");
}

#[tokio::test]
async fn puts_an_ignored_failure_back_in_service_failed_repos_and_all() {
    let (api, _root, _git) = setup().await;
    let (_, d) = failed_provision(&api, "ignored", None).await;

    let after = service::ignore_workspace_error(&api.state, d.id)
        .await
        .unwrap()
        .unwrap();
    // Usable again, which is what the agent session and the run buttons wait on.
    assert_eq!(after.status, WorkspaceStatus::Active);
    assert_eq!(after.error, None);
    // The repo still reads as failed, so its badge, setup log and the retry
    // button all still say what happened.
    assert_eq!(after.repos[0].status.as_str(), "error");
    assert_eq!(after.repos[0].setup_exit_code, Some(3));
}

#[tokio::test]
async fn refuses_to_ignore_anything_but_a_failed_provision() {
    let (api, _root, _git) = setup().await;
    let repo = id(&widget(&api).await);
    let ws = provisioned(&api, "healthy", vec![repo]).await;

    let err = service::ignore_workspace_error(&api.state, ws.id)
        .await
        .unwrap_err();
    assert!(
        err.to_string()
            .contains("provisioning failed can be ignored"),
        "{err}"
    );
}

#[tokio::test]
async fn refuses_to_ignore_while_a_run_is_still_going_which_would_overwrite_it() {
    let (api, _root, git) = setup().await;
    let repo = id(&add_repo(&api, "git@github.com:acme/mid-run.git").await);
    let ws = new_workspace(&api, input("mid run", vec![repo])).await;
    let (slow, release) = held(|args| is(args, "worktree", "add"));
    git.set(slow);

    let mut run = service::provision_workspace(&api.state, ws.id, ProvisionOptions::default());
    wait_for(&api, ws.id, "started provisioning", |d| {
        d.repos[0].status.as_str() == "provisioning"
    })
    .await;

    let err = service::ignore_workspace_error(&api.state, ws.id)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("still running"), "{err}");
    // 409 over the wire: a run in flight is a "come back in a moment", not a
    // malformed request.
    let (status, _) = api
        .call(
            "POST",
            &format!("/api/workspaces/{}/ignore-error", ws.id),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);

    release.send(true).unwrap();
    while run.recv().await.is_some() {}
}

/// Kick-off sessions go to a recorder, failing with `fail` when given, so no
/// test ever launches a real agent.
fn record_sessions(api: &mut Api, fail: Option<&'static str>) -> Arc<Mutex<Vec<Option<String>>>> {
    let started = Arc::new(Mutex::new(Vec::new()));
    let recorded = started.clone();
    api.state.workspaces = api.state.workspaces.with_starter(move |request| {
        recorded.lock().unwrap().push(request.instruction.clone());
        Box::pin(async move { fail.map_or(Ok(()), |e| Err(e.to_string())) })
    });
    started
}

#[tokio::test]
async fn finishes_a_kick_off_the_failed_provision_left_owed_when_its_error_is_ignored() {
    // Otherwise the prompt outlives the ignore, and the startup sweep
    // re-drives provisioning and puts the workspace straight back into `error`.
    let (mut api, _root, _git) = setup().await;
    let (_, d) = failed_provision(&api, "ignored kickoff", Some("implement the ticket")).await;
    assert_eq!(d.pending_brief.as_deref(), Some("implement the ticket"));
    let started = record_sessions(&mut api, None);

    let after = service::ignore_workspace_error(&api.state, d.id)
        .await
        .unwrap()
        .unwrap();

    assert_eq!(after.status, WorkspaceStatus::Active);
    assert_eq!(after.pending_brief, None);
    let started = started.lock().unwrap().clone();
    assert_eq!(started.len(), 1);
    assert!(
        started[0]
            .as_deref()
            .unwrap_or_default()
            .contains(".yarvis/brief.md")
    );
    assert_eq!(
        read(Path::new(&d.root_path).join(".yarvis/brief.md")),
        "implement the ticket"
    );
}

#[tokio::test]
async fn drops_the_prompt_even_when_the_session_wont_start_so_the_ignore_sticks() {
    // A launch failure is the common one (the agent isn't logged in) and is
    // swallowed by design. Leaving the prompt set would have resume_kick_offs
    // re-provision on the next start and undo the ignore.
    let (mut api, _root, _git) = setup().await;
    let (_, d) = failed_provision(&api, "launch fails", Some("implement the ticket")).await;
    record_sessions(&mut api, Some("agent not logged in"));

    let after = service::ignore_workspace_error(&api.state, d.id)
        .await
        .unwrap()
        .unwrap();

    assert_eq!(after.status, WorkspaceStatus::Active);
    assert_eq!(after.pending_brief, None);
    assert_eq!(
        read(Path::new(&d.root_path).join(".yarvis/brief.md")),
        "implement the ticket"
    );
}

#[tokio::test]
async fn lays_down_the_workspace_root_files_a_failed_run_never_reached() {
    // The ignore is about to start an agent session in that root.
    let (api, _root, git) = setup().await;
    let repo = id(&add_repo(&api, "git@github.com:acme/never-cloned.git").await);
    let ws = new_workspace(&api, input("never cloned", vec![repo])).await;
    git.set(script(|args, _| {
        (args[0] == "clone").then(|| exit(128, "network is down"))
    }));
    provision(&api, ws.id).await;

    let after = service::ignore_workspace_error(&api.state, ws.id)
        .await
        .unwrap()
        .unwrap();
    let root = Path::new(&after.root_path);
    assert!(root.join("AGENTS.md").exists());
    assert!(root.join("CLAUDE.md").exists());
    assert!(root.join(".claude/settings.json").exists());
}

#[tokio::test]
async fn ignores_over_http_without_leaking_the_pending_prompt() {
    let (mut api, _root, _git) = setup().await;
    let (_, d) = failed_provision(&api, "ignored over http", Some("implement the ticket")).await;
    record_sessions(&mut api, None);
    let path = format!("/api/workspaces/{}/ignore-error", d.id);

    let (status, body) = api.call("POST", &path, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "active");
    // The server's own bookkeeping, kept off every workspace response.
    assert!(body.get("pendingBrief").is_none(), "{body}");

    // A second click, on a workspace already recovered, is refused rather
    // than taking the view down with a 500.
    let (again, _) = api.call("POST", &path, None).await;
    assert_eq!(again, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn answers_404_for_a_workspace_that_isnt_there() {
    let (api, _root, _git) = setup().await;
    let (status, _) = api
        .call(
            "POST",
            "/api/workspaces/00000000-0000-4000-8000-000000000000/ignore-error",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn completes_provisioning_even_when_a_setup_script_fails_repo_error() {
    let (api, _root, _git) = setup().await;
    let (status, repo) = api
        .call(
            "POST",
            "/api/repos",
            Some(json!({ "cloneUrl": "git@github.com:acme/flaky.git", "setupScript": "exit 3" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{repo}");
    let ws = new_workspace(&api, input("flaky-task", vec![id(&repo)])).await;

    provision(&api, ws.id).await;

    let d = detail(&api, ws.id).await;
    assert_eq!(d.status, WorkspaceStatus::Error);
    assert_eq!(d.repos[0].status.as_str(), "error");
    assert_eq!(d.repos[0].setup_exit_code, Some(3));
}
