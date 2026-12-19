//! sync_workspaces_with_base, archive_workspace and list_workspace_issues.

use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex};

use futures_util::FutureExt;
use serde_json::{Value, json};
use uuid::Uuid;
use yarvis_git::runner::{exit, stdout};
use yarvis_git::{FakeGitRunner, GitRunResult};
use yarvis_server::features::workspaces::service::{IssueToClose, WorkspaceStatus};

use super::{Ctx, ok_git};

const NO_WORKSPACE: &str = "00000000-0000-0000-0000-000000000000";

/// How the sync's git answers for one worktree. The defaults describe a
/// clean worktree on the workspace's branch that merges and has commits to
/// push.
#[derive(Clone, Default)]
struct SyncScript {
    /// NUL-separated `git status --porcelain -z` entries.
    dirty: &'static str,
    /// What `symbolic-ref HEAD` reports; the workspace's branch when unset.
    head_branch: Option<&'static str>,
    /// A sequencer ref that reports as present, such as "MERGE_HEAD".
    in_progress_ref: Option<&'static str>,
    conflicts: Option<Vec<String>>,
    /// Commits the branch is ahead by, which decides whether a push happens.
    ahead: Option<u32>,
    fetch_fails: bool,
    /// What a rejected push says; the push succeeds when unset.
    push_rejected: Option<&'static str>,
    /// The integrity check's `for-each-ref` fails, as on a corrupt clone.
    refs_unreadable: bool,
    /// Remote-branch commits the checkout lacks.
    behind: Option<u32>,
    /// The checkout has commits the remote branch lacks as well, so the two
    /// can't be fast-forwarded.
    diverged: bool,
    /// A `.gitattributes` routes files through Git LFS.
    lfs: bool,
    /// The branch has no remote-tracking branch yet.
    unpushed: bool,
}

/// Git scripted for the sync. `per_worktree` keys a script by a fragment of
/// the worktree path (the repo's folder name), so the repos of one workspace
/// can be given different outcomes; `fallback` covers the rest.
fn sync_git(
    branch: &str,
    fallback: SyncScript,
    per_worktree: Vec<(&'static str, SyncScript)>,
) -> Arc<FakeGitRunner> {
    let branch = branch.to_string();
    Arc::new(FakeGitRunner::with_options(move |all_args, opts| {
        // Leading `-c key=value` pairs (hooks off) don't change which
        // command this is.
        let mut skip = 0;
        while all_args.get(skip).map(String::as_str) == Some("-c") {
            skip += 2;
        }
        let args = &all_args[skip.min(all_args.len())..];
        let cwd = opts
            .cwd
            .as_deref()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        let script = per_worktree
            .iter()
            .find(|(fragment, _)| cwd.contains(fragment))
            .map_or(&fallback, |(_, script)| script);
        let arg = |i: usize| args.get(i).map(String::as_str).unwrap_or_default();
        let fail = |stderr: &str| exit(1, stderr);
        match arg(0) {
            "fetch" if script.fetch_fails => fail("could not read from remote"),
            "for-each-ref" if script.refs_unreadable => fail("fatal: bad object"),
            "status" => stdout(script.dirty),
            "symbolic-ref" => stdout(&format!("{}\n", script.head_branch.unwrap_or(&branch))),
            // No rebase directory.
            "rev-parse" if arg(1) == "--git-path" => stdout(""),
            // `rev-parse --verify --quiet <ref>` answers two questions: is a
            // sequencer operation open (a bare name), and has the branch been
            // pushed (a refs/remotes/ ref).
            "rev-parse" => {
                let wanted = arg(3);
                if (wanted.starts_with("refs/remotes/") && !script.unpushed)
                    || Some(wanted) == script.in_progress_ref
                {
                    stdout("abc123\n")
                } else {
                    fail("")
                }
            }
            // `merge-base --is-ancestor <a> <b>`: is the remote branch in the
            // checkout (nothing to pull), and is the checkout in the remote
            // branch (a fast-forward can bring it up).
            "merge-base" if arg(2) == "HEAD" => {
                if script.diverged {
                    fail("")
                } else {
                    GitRunResult::default()
                }
            }
            "merge-base" => {
                if script.behind.unwrap_or(0) > 0 {
                    fail("")
                } else {
                    GitRunResult::default()
                }
            }
            "grep" => {
                if script.lfs {
                    GitRunResult::default()
                } else {
                    fail("")
                }
            }
            "merge" if arg(1) == "--ff-only" => GitRunResult::default(),
            "merge" => match &script.conflicts {
                Some(_) => fail("Automatic merge failed"),
                None => stdout("Merge made by the 'ort' strategy.\n"),
            },
            "diff" => stdout(&format!(
                "{}\n",
                script.conflicts.clone().unwrap_or_default().join("\n")
            )),
            "rev-list" if arg(2) == format!("HEAD..refs/remotes/origin/{branch}") => {
                stdout(&format!("{}\n", script.behind.unwrap_or(0)))
            }
            "rev-list" => stdout(&format!("{}\n", script.ahead.unwrap_or(2))),
            "push" => match script.push_rejected {
                Some(stderr) => exit(128, stderr),
                None => GitRunResult::default(),
            },
            _ => GitRunResult::default(),
        }
    }))
}

fn script() -> SyncScript {
    SyncScript::default()
}

async fn sync(ctx: &mut Ctx, git: &Arc<FakeGitRunner>, input: Value) -> Value {
    ctx.use_git(git.clone());
    ctx.run("sync_workspaces_with_base", input).await
}

/// The first call of `command`, past any leading `-c key=value` pairs.
fn call_with(git: &FakeGitRunner, command: &str) -> Option<Vec<String>> {
    git.calls().into_iter().find(|c| {
        let mut i = 0;
        while c.get(i).map(String::as_str) == Some("-c") {
            i += 2;
        }
        c.get(i).map(String::as_str) == Some(command)
    })
}

fn any_call(git: &FakeGitRunner, command: &str) -> bool {
    call_with(git, command).is_some()
}

/// The one repo of the one workspace a sync reported on.
fn only_repo(result: &Value) -> &Value {
    &result["workspaces"][0]["repos"][0]
}

fn note(repo: &Value) -> &str {
    repo["note"].as_str().unwrap_or_default()
}

mod sync {
    use super::*;

    #[tokio::test]
    async fn merges_the_base_in_and_pushes_the_branch() {
        let mut ctx = Ctx::new().await;
        let (id, branch) = ctx.widget_workspace("Sync me").await;
        let git = sync_git(&branch, script(), vec![]);

        let result = sync(
            &mut ctx,
            &git,
            json!({ "workspaceIds": [id], "push": true }),
        )
        .await;

        assert_eq!(only_repo(&result)["merge"], "merged", "{result}");
        assert_eq!(only_repo(&result)["pushed"], true);
        // The base is merged from the remote-tracking ref, after a fetch.
        assert!(any_call(&git, "fetch"));
        assert!(git.calls().iter().any(|c| {
            c.iter().any(|a| a == "merge")
                && c.last().is_some_and(|a| a == "refs/remotes/origin/main")
        }));
        assert!(any_call(&git, "push"));
    }

    #[tokio::test]
    async fn skips_a_repo_that_uses_git_lfs_since_its_hooks_are_off() {
        let mut ctx = Ctx::new().await;
        let (id, branch) = ctx.widget_workspace("Large files").await;
        let git = sync_git(
            &branch,
            SyncScript {
                lfs: true,
                ..script()
            },
            vec![],
        );

        let result = sync(
            &mut ctx,
            &git,
            json!({ "workspaceIds": [id], "push": true }),
        )
        .await;

        let repo = only_repo(&result);
        assert_eq!(repo["merge"], "skipped", "{result}");
        assert!(note(repo).contains("Git LFS"), "{result}");
        assert!(!any_call(&git, "merge") && !any_call(&git, "push"));
    }

    #[tokio::test]
    async fn leaves_a_conflicted_merge_in_place_and_skips_the_push() {
        let mut ctx = Ctx::new().await;
        let (id, branch) = ctx.widget_workspace("Conflicted").await;
        let git = sync_git(
            &branch,
            SyncScript {
                conflicts: Some(vec!["src/app.ts".into()]),
                ..script()
            },
            vec![],
        );

        let result = sync(
            &mut ctx,
            &git,
            json!({ "workspaceIds": [id], "push": true }),
        )
        .await;

        let repo = only_repo(&result);
        assert_eq!(repo["merge"], "conflict", "{result}");
        assert_eq!(repo["conflicts"], json!(["src/app.ts"]));
        assert_eq!(repo["conflictCount"], 1);
        assert_eq!(repo["pushed"], false);
        // The conflict is what the workspace's agent needs to resolve it.
        assert!(!git.calls().iter().any(|c| c.iter().any(|a| a == "--abort")));
        assert!(!any_call(&git, "push"));
    }

    #[tokio::test]
    async fn wont_merge_or_push_when_the_integrity_check_cant_read_the_clone() {
        let mut ctx = Ctx::new().await;
        let (id, branch) = ctx.widget_workspace("Unchecked").await;
        let clone = ctx.detail(id).await.repos[0]
            .repo
            .primary_clone_path
            .clone();
        // A git folder with nothing in it to find, so only the failing read
        // can stop the sync.
        std::fs::create_dir_all(Path::new(&clone).join(".git")).unwrap();
        let git = sync_git(
            &branch,
            SyncScript {
                refs_unreadable: true,
                ..script()
            },
            vec![],
        );

        let result = sync(
            &mut ctx,
            &git,
            json!({ "workspaceIds": [id], "push": true }),
        )
        .await;

        let repo = only_repo(&result);
        assert_eq!(repo["merge"], "skipped", "{result}");
        assert!(note(repo).contains("couldn't check the refs"), "{result}");
        assert!(!any_call(&git, "merge") && !any_call(&git, "push"));
    }

    #[tokio::test]
    async fn wont_merge_or_push_for_a_clone_whose_git_data_was_tampered_with() {
        let mut ctx = Ctx::new().await;
        let (id, branch) = ctx.widget_workspace("Tampered").await;
        let clone = ctx.detail(id).await.repos[0]
            .repo
            .primary_clone_path
            .clone();
        // A commondir in the clone's own git folder points every git run there
        // elsewhere.
        let git_dir = Path::new(&clone).join(".git");
        std::fs::create_dir_all(&git_dir).unwrap();
        std::fs::write(git_dir.join("commondir"), "/somewhere/else").unwrap();
        let git = sync_git(&branch, script(), vec![]);

        let result = sync(
            &mut ctx,
            &git,
            json!({ "workspaceIds": [id], "push": true }),
        )
        .await;

        let repo = only_repo(&result);
        assert_eq!(repo["merge"], "skipped", "{result}");
        assert!(note(repo).contains("commondir"));
        assert!(!any_call(&git, "merge") && !any_call(&git, "push"));
        let (kind, body): (String, Option<String>) =
            sqlx::query_as("SELECT kind::text, body FROM attention_items WHERE session_key = $1")
                .bind(format!("workspace-integrity:{id}"))
                .fetch_one(ctx.api.db())
                .await
                .unwrap();
        assert_eq!(kind, "error");
        assert!(body.unwrap().contains("won't push or merge"));
    }

    #[tokio::test]
    async fn skips_a_worktree_with_uncommitted_changes() {
        let mut ctx = Ctx::new().await;
        let (id, branch) = ctx.widget_workspace("Dirty").await;
        let git = sync_git(
            &branch,
            SyncScript {
                dirty: " M src/app.ts\0",
                ..script()
            },
            vec![],
        );

        let result = sync(
            &mut ctx,
            &git,
            json!({ "workspaceIds": [id], "push": true }),
        )
        .await;

        assert_eq!(only_repo(&result)["merge"], "skipped", "{result}");
        assert!(note(only_repo(&result)).contains("uncommitted changes"));
        assert!(!any_call(&git, "merge"));
    }

    #[tokio::test]
    async fn skips_a_worktree_part_way_through_a_rebase() {
        let mut ctx = Ctx::new().await;
        let (id, branch) = ctx.widget_workspace("Mid rebase").await;
        let git = sync_git(
            &branch,
            SyncScript {
                in_progress_ref: Some("REBASE_HEAD"),
                ..script()
            },
            vec![],
        );

        let result = sync(
            &mut ctx,
            &git,
            json!({ "workspaceIds": [id], "push": true }),
        )
        .await;

        assert_eq!(only_repo(&result)["merge"], "skipped", "{result}");
        assert!(note(only_repo(&result)).contains("rebase is already in progress"));
        assert!(!any_call(&git, "merge"));
    }

    #[tokio::test]
    async fn refuses_a_worktree_checked_out_on_another_branch() {
        // The merge would land somewhere the push that follows wouldn't publish.
        let mut ctx = Ctx::new().await;
        let (id, branch) = ctx.widget_workspace("Wandered off").await;
        let git = sync_git(
            &branch,
            SyncScript {
                head_branch: Some("some-other-branch"),
                ..script()
            },
            vec![],
        );

        let result = sync(
            &mut ctx,
            &git,
            json!({ "workspaceIds": [id], "push": true }),
        )
        .await;

        assert_eq!(only_repo(&result)["merge"], "skipped", "{result}");
        assert!(note(only_repo(&result)).contains("some-other-branch"));
        assert!(!any_call(&git, "merge"));
    }

    #[tokio::test]
    async fn still_reports_the_merge_when_the_push_is_rejected() {
        let mut ctx = Ctx::new().await;
        let (id, branch) = ctx.widget_workspace("Rejected push").await;
        let git = sync_git(
            &branch,
            SyncScript {
                push_rejected: Some("! [rejected] fetch first"),
                ..script()
            },
            vec![],
        );

        let result = sync(
            &mut ctx,
            &git,
            json!({ "workspaceIds": [id], "push": true }),
        )
        .await;

        // The worktree carries a merge commit now; "skipped" would say the
        // opposite of what happened.
        let repo = only_repo(&result);
        assert_eq!(repo["merge"], "merged", "{result}");
        assert_eq!(repo["pushed"], false);
        assert!(note(repo).contains("the push failed"));
    }

    #[tokio::test]
    async fn caps_the_conflict_list_but_reports_the_true_count() {
        let mut ctx = Ctx::new().await;
        let (id, branch) = ctx.widget_workspace("Many conflicts").await;
        let conflicts = (0..25).map(|i| format!("src/file{i}.ts")).collect();
        let git = sync_git(
            &branch,
            SyncScript {
                conflicts: Some(conflicts),
                ..script()
            },
            vec![],
        );

        let result = sync(
            &mut ctx,
            &git,
            json!({ "workspaceIds": [id], "push": true }),
        )
        .await;

        // A sync over every workspace would otherwise pour a whole tree of
        // paths into the model's context.
        let repo = only_repo(&result);
        assert_eq!(repo["conflicts"].as_array().unwrap().len(), 20, "{result}");
        assert_eq!(repo["conflictCount"], 25);
    }

    #[tokio::test]
    async fn strips_credentials_out_of_what_git_said() {
        let mut ctx = Ctx::new().await;
        let (id, branch) = ctx.widget_workspace("Auth failed").await;
        // A clone URL's userinfo can reach the model through a push failure.
        let git = sync_git(
            &branch,
            SyncScript {
                push_rejected: Some(
                    "fatal: Authentication failed for 'https://user:ghp_secret@github.com/acme/widget.git/'",
                ),
                ..script()
            },
            vec![],
        );

        let result = sync(
            &mut ctx,
            &git,
            json!({ "workspaceIds": [id], "push": true }),
        )
        .await;

        let note = note(only_repo(&result));
        assert!(note.contains("the push failed"), "{result}");
        assert!(!note.contains("ghp_secret"));
        assert!(note.contains("https://github.com/acme/widget.git"));
    }

    #[tokio::test]
    async fn skips_a_repo_whose_worktree_never_provisioned() {
        let mut ctx = Ctx::new().await;
        let (id, branch) = ctx.widget_workspace("Half built").await;
        sqlx::query(
            "UPDATE workspace_repos SET status = 'error', error = 'clone failed' WHERE workspace_id = $1",
        )
        .bind(id)
        .execute(ctx.api.db())
        .await
        .unwrap();
        let git = sync_git(&branch, script(), vec![]);

        let result = sync(
            &mut ctx,
            &git,
            json!({ "workspaceIds": [id], "push": true }),
        )
        .await;

        assert_eq!(only_repo(&result)["merge"], "skipped", "{result}");
        assert!(note(only_repo(&result)).contains("not ready"));
        // Nothing is even fetched for a worktree that may not exist.
        assert!(git.calls().is_empty(), "{:?}", git.calls());
    }

    #[tokio::test]
    async fn reports_a_fetch_failure_as_a_skip() {
        let mut ctx = Ctx::new().await;
        let (id, branch) = ctx.widget_workspace("Offline").await;
        let git = sync_git(
            &branch,
            SyncScript {
                fetch_fails: true,
                ..script()
            },
            vec![],
        );

        let result = sync(
            &mut ctx,
            &git,
            json!({ "workspaceIds": [id], "push": true }),
        )
        .await;

        assert_eq!(only_repo(&result)["merge"], "skipped", "{result}");
        assert!(note(only_repo(&result)).contains("could not read from remote"));
        assert!(!any_call(&git, "merge"));
    }

    #[tokio::test]
    async fn skips_the_push_when_the_remote_is_already_current() {
        // What keeps a bulk run from a network call per workspace for nothing.
        let mut ctx = Ctx::new().await;
        let (id, branch) = ctx.widget_workspace("Nothing to push").await;
        let git = sync_git(
            &branch,
            SyncScript {
                ahead: Some(0),
                ..script()
            },
            vec![],
        );

        let result = sync(
            &mut ctx,
            &git,
            json!({ "workspaceIds": [id], "push": true }),
        )
        .await;

        assert_eq!(only_repo(&result)["merge"], "merged", "{result}");
        assert_eq!(only_repo(&result)["note"], "nothing to push");
        assert!(!any_call(&git, "push"));
    }

    #[tokio::test]
    async fn merges_without_pushing_when_push_is_off() {
        let mut ctx = Ctx::new().await;
        let (id, branch) = ctx.widget_workspace("Merge only").await;
        let git = sync_git(&branch, script(), vec![]);

        let result = sync(
            &mut ctx,
            &git,
            json!({ "workspaceIds": [id], "push": false }),
        )
        .await;

        assert_eq!(only_repo(&result)["merge"], "merged", "{result}");
        assert_eq!(only_repo(&result)["pushed"], false);
        assert!(!any_call(&git, "push"));
    }

    #[tokio::test]
    async fn reports_each_repo_of_a_workspace_on_its_own() {
        // One repo conflicting must not stop the other.
        let mut ctx = Ctx::new().await;
        let (id, branch) = ctx
            .active_workspace(
                "Two repos",
                &[
                    "https://github.com/acme/widget.git",
                    "https://github.com/acme/gadget.git",
                ],
            )
            .await;
        let git = sync_git(
            &branch,
            script(),
            vec![(
                "widget",
                SyncScript {
                    conflicts: Some(vec!["src/app.ts".into()]),
                    ..script()
                },
            )],
        );

        let result = sync(
            &mut ctx,
            &git,
            json!({ "workspaceIds": [id], "push": true }),
        )
        .await;

        let repo = |name: &str| {
            result["workspaces"][0]["repos"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["repo"] == name)
                .unwrap()
                .clone()
        };
        assert_eq!(repo("widget")["merge"], "conflict", "{result}");
        assert_eq!(repo("widget")["pushed"], false);
        assert_eq!(repo("gadget")["merge"], "merged");
        assert_eq!(repo("gadget")["pushed"], true);
    }

    #[tokio::test]
    async fn covers_active_workspaces_not_archived_ones_when_given_no_ids() {
        let mut ctx = Ctx::new().await;
        let (_, branch) = ctx.widget_workspace("First").await;
        ctx.active_workspace("Second", &["https://github.com/acme/gadget.git"])
            .await;
        let (gone, _) = ctx
            .active_workspace("Archived", &["https://github.com/acme/gizmo.git"])
            .await;
        ctx.run(
            "archive_workspace",
            json!({ "workspaceId": gone, "force": true }),
        )
        .await;
        let git = sync_git(&branch, script(), vec![]);

        let result = sync(&mut ctx, &git, json!({ "push": true })).await;

        let mut names: Vec<&str> = result["workspaces"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| w["name"].as_str().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, ["First", "Second"]);
    }

    #[tokio::test]
    async fn reports_one_bad_id_without_losing_the_rest() {
        let mut ctx = Ctx::new().await;
        let (id, branch) = ctx.widget_workspace("Good one").await;
        let git = sync_git(&branch, script(), vec![]);

        let result = sync(
            &mut ctx,
            &git,
            json!({ "workspaceIds": [NO_WORKSPACE, id], "push": true }),
        )
        .await;

        // Both entries carry the same fields, so a failure can't be reported
        // as a bare id or quietly dropped.
        let workspaces = &result["workspaces"];
        assert!(
            workspaces[0]["error"]
                .as_str()
                .unwrap()
                .contains("not found"),
            "{result}"
        );
        assert_eq!(workspaces[0]["repos"], json!([]));
        assert_eq!(workspaces[1]["error"], Value::Null);
        assert_eq!(workspaces[1]["repos"][0]["merge"], "merged");
    }
}

/// Git whose `worktree remove` refuses unless forced, as real git does for a
/// worktree with uncommitted changes. git still lists a refused worktree.
fn refuses_unless_forced() -> Arc<FakeGitRunner> {
    let refused: Arc<Mutex<HashSet<String>>> = Arc::default();
    Arc::new(FakeGitRunner::new(move |args| {
        let arg = |i: usize| args.get(i).map(String::as_str);
        match (arg(0), arg(1)) {
            (Some("worktree"), Some("remove")) if !args.iter().any(|a| a == "--force") => {
                refused.lock().unwrap().insert(args.last().unwrap().clone());
                exit(1, "worktree contains modified files")
            }
            (Some("worktree"), Some("list")) => {
                let listed: String = refused
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|path| format!("worktree {path}\0\0"))
                    .collect();
                stdout(&listed)
            }
            _ => ok_git(args),
        }
    }))
}

mod archive {
    use super::*;

    #[tokio::test]
    async fn tears_down_a_workspace() {
        let ctx = Ctx::new().await;
        let (id, _) = ctx.widget_workspace("Archive Me").await;

        let result = ctx
            .run(
                "archive_workspace",
                json!({ "workspaceId": id, "force": false }),
            )
            .await;

        assert!(result.get("error").is_none(), "{result}");
        assert_eq!(result["status"], "archived");
        assert_eq!(result["errors"], json!([]));
    }

    #[tokio::test]
    async fn refuses_uncommitted_work_then_succeeds_with_force() {
        let mut ctx = Ctx::new().await;
        let (id, _) = ctx.widget_workspace("Dirty WS").await;
        ctx.use_git(refuses_unless_forced());

        let refused = ctx
            .run(
                "archive_workspace",
                json!({ "workspaceId": id, "force": false }),
            )
            .await;
        assert_eq!(refused["status"], "archiving", "{refused}");
        assert_eq!(refused["errors"].as_array().unwrap().len(), 1);
        assert!(refused["note"].as_str().unwrap().contains("force=true"));

        let forced = ctx
            .run(
                "archive_workspace",
                json!({ "workspaceId": id, "force": true }),
            )
            .await;
        assert_eq!(forced["status"], "archived", "{forced}");
        assert_eq!(forced["errors"], json!([]));
    }

    #[tokio::test]
    async fn errors_on_an_unknown_workspace() {
        let ctx = Ctx::new().await;
        let result = ctx
            .run(
                "archive_workspace",
                json!({ "workspaceId": NO_WORKSPACE, "force": false }),
            )
            .await;
        assert!(
            result["error"].as_str().unwrap().contains("not found"),
            "{result}"
        );
    }
}

mod linked_issues {
    use super::*;

    /// Links issues to the workspace, one per `(external id, local status)`.
    async fn link_issues(ctx: &Ctx, workspace_id: Uuid, issues: &[(&str, &str)]) -> Vec<Uuid> {
        let mut ids = Vec::new();
        for (external_id, status) in issues {
            ids.push(
                sqlx::query_scalar(
                    "INSERT INTO issue_links (provider, source_key, external_id, title, workspace_id, local_status)
                     VALUES ('github', 'acme/widget', $1, $2, $3, $4::issue_local_status) RETURNING id",
                )
                .bind(external_id)
                .bind(format!("Issue {external_id}"))
                .bind(workspace_id)
                .bind(status)
                .fetch_one(ctx.api.db())
                .await
                .unwrap(),
            );
        }
        ids
    }

    async fn local_status(ctx: &Ctx, id: Uuid) -> String {
        sqlx::query_scalar("SELECT local_status::text FROM issue_links WHERE id = $1")
            .bind(id)
            .fetch_one(ctx.api.db())
            .await
            .unwrap()
    }

    type Closed = Arc<Mutex<Vec<String>>>;

    /// Closes issues through a fake tracker that records them, or refuses
    /// with `refusal`.
    fn close_with(ctx: &mut Ctx, refusal: Option<&'static str>) -> Closed {
        let closed = Closed::default();
        let seen = closed.clone();
        ctx.api.state.workspaces =
            ctx.api
                .state
                .workspaces
                .with_issue_closer(Arc::new(move |issue: IssueToClose| {
                    seen.lock().unwrap().push(issue.external_id);
                    let outcome = refusal.map_or(Ok(()), |r| Err(r.to_string()));
                    async move { outcome }.boxed()
                }));
        closed
    }

    fn tag(warning: &Value, prefix: &str) -> String {
        let warning = warning.as_str().unwrap();
        let rest = warning.split(&format!("<{prefix}-")).nth(1).unwrap();
        format!("{prefix}-{}", rest.split('>').next().unwrap())
    }

    #[tokio::test]
    async fn list_workspace_issues_lists_the_workspaces_linked_issues() {
        let ctx = Ctx::new().await;
        let (id, _) = ctx.widget_workspace("Linked").await;
        link_issues(&ctx, id, &[("5", "in_progress")]).await;

        let result = ctx
            .run("list_workspace_issues", json!({ "workspaceId": id }))
            .await;

        let tag = tag(&result["warning"], "linked-issue");
        let issues = result["issues"].as_array().unwrap();
        assert_eq!(issues.len(), 1, "{result}");
        assert_eq!(issues[0]["key"], "acme/widget#5");
        assert_eq!(issues[0]["title"], format!("<{tag}>\nIssue 5\n</{tag}>"));
        assert_eq!(issues[0]["status"], "in_progress");
    }

    #[tokio::test]
    async fn closes_every_unfinished_linked_issue_except_the_ones_kept_open() {
        let mut ctx = Ctx::new().await;
        let (id, _) = ctx.widget_workspace("Closing").await;
        let links = link_issues(
            &ctx,
            id,
            &[("1", "in_progress"), ("2", "todo"), ("3", "done")],
        )
        .await;
        let closed = close_with(&mut ctx, None);

        let result = ctx
            .run(
                "archive_workspace",
                json!({ "workspaceId": id, "force": false, "keepOpenIssueIds": [links[1]] }),
            )
            .await;

        assert_eq!(result["status"], "archived", "{result}");
        assert_eq!(result["closedIssues"], json!(["acme/widget#1"]));
        // Already done locally, so it isn't sent to the tracker again.
        assert_eq!(*closed.lock().unwrap(), ["1"]);
        assert_eq!(local_status(&ctx, links[0]).await, "done");
        assert_eq!(local_status(&ctx, links[1]).await, "todo");
    }

    #[tokio::test]
    async fn closes_every_unfinished_linked_issue_when_none_are_kept_open() {
        let mut ctx = Ctx::new().await;
        let (id, _) = ctx.widget_workspace("Close all").await;
        link_issues(&ctx, id, &[("1", "in_progress"), ("2", "todo")]).await;
        let closed = close_with(&mut ctx, None);

        ctx.run(
            "archive_workspace",
            json!({ "workspaceId": id, "force": false }),
        )
        .await;

        let mut closed = closed.lock().unwrap().clone();
        closed.sort();
        assert_eq!(closed, ["1", "2"]);
    }

    #[tokio::test]
    async fn refuses_a_keep_open_id_that_isnt_linked_to_the_workspace_before_archiving() {
        let mut ctx = Ctx::new().await;
        let (id, _) = ctx.widget_workspace("Mistyped").await;
        link_issues(&ctx, id, &[("1", "todo")]).await;
        let closed = close_with(&mut ctx, None);

        let result = ctx
            .run(
                "archive_workspace",
                json!({ "workspaceId": id, "force": false, "keepOpenIssueIds": [Uuid::new_v4()] }),
            )
            .await;

        assert!(
            result["error"]
                .as_str()
                .unwrap()
                .contains("not linked to this workspace"),
            "{result}"
        );
        assert!(closed.lock().unwrap().is_empty());
        assert_eq!(ctx.detail(id).await.status, WorkspaceStatus::Active);
    }

    #[tokio::test]
    async fn closes_nothing_while_a_dirty_worktree_holds_up_the_archive() {
        let mut ctx = Ctx::new().await;
        let (id, _) = ctx.widget_workspace("Dirty").await;
        let links = link_issues(&ctx, id, &[("1", "todo")]).await;
        ctx.use_git(refuses_unless_forced());
        let closed = close_with(&mut ctx, None);

        let result = ctx
            .run(
                "archive_workspace",
                json!({ "workspaceId": id, "force": false }),
            )
            .await;

        assert_eq!(result["status"], "archiving", "{result}");
        assert_eq!(result["closedIssues"], json!([]));
        assert!(closed.lock().unwrap().is_empty());
        assert_eq!(local_status(&ctx, links[0]).await, "todo");
    }

    #[tokio::test]
    async fn reports_the_issues_the_tracker_refused_to_close() {
        let mut ctx = Ctx::new().await;
        let (id, _) = ctx.widget_workspace("Refused").await;
        link_issues(&ctx, id, &[("7", "todo")]).await;
        close_with(&mut ctx, Some("tracker said no"));

        let result = ctx
            .run(
                "archive_workspace",
                json!({ "workspaceId": id, "force": false, "keepOpenIssueIds": [] }),
            )
            .await;

        assert_eq!(result["closedIssues"], json!([]), "{result}");
        let tag = tag(&result["issueCloseErrorsWarning"], "tracker-error");
        assert_eq!(
            result["issueCloseErrors"],
            json!([{ "issue": "acme/widget#7", "message": format!("<{tag}>\ntracker said no\n</{tag}>") }])
        );
    }
}

/// These check the tools hand 2H's service results back in the tools' shapes.
mod revert_investigations {
    use super::*;

    async fn detected(ctx: &Ctx) -> Uuid {
        let repo = ctx.repo("https://github.com/acme/widget.git").await;
        sqlx::query_scalar(
            "INSERT INTO revert_investigations
                 (repo_id, original_number, original_title, original_url, revert_kind, revert_ref, revert_title, revert_url)
             VALUES ($1, 12, 'Add caching', 'https://github.com/acme/widget/pull/12', 'pr', '13',
                     'Revert \"Add caching\"', 'https://github.com/acme/widget/pull/13')
             RETURNING id",
        )
        .bind(repo.id)
        .fetch_one(ctx.api.db())
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn lists_each_investigation_with_its_prs_and_status() {
        let ctx = Ctx::new().await;
        let id = detected(&ctx).await;

        let result = ctx.run("list_revert_investigations", json!({})).await;

        assert_eq!(
            result,
            json!({ "investigations": [{
                "id": id,
                "originalPr": 12,
                "originalUrl": "https://github.com/acme/widget/pull/12",
                "revertUrl": "https://github.com/acme/widget/pull/13",
                "status": "detected",
                "workspaceId": null,
            }] })
        );
    }

    #[tokio::test]
    async fn dismisses_a_detected_one_once() {
        let ctx = Ctx::new().await;
        let id = detected(&ctx).await;

        let first = ctx
            .run("dismiss_revert_investigation", json!({ "id": id }))
            .await;
        let again = ctx
            .run("dismiss_revert_investigation", json!({ "id": id }))
            .await;

        assert_eq!(first, json!({ "ok": true }));
        assert_eq!(again, json!({ "error": "not found or already acted on" }));
    }

    #[tokio::test]
    async fn returns_a_refused_start_as_an_error() {
        let ctx = Ctx::new().await;
        let id = detected(&ctx).await;
        ctx.run("dismiss_revert_investigation", json!({ "id": id }))
            .await;

        let result = ctx
            .run("start_revert_investigation", json!({ "id": id }))
            .await;

        assert!(result["error"].is_string(), "{result}");
        assert!(result.get("workspaceId").is_none());
    }
}

/// The buttons beside a workspace repo's push/pull counts.
mod repo_actions {
    use axum::http::StatusCode;

    use super::*;

    async fn act(
        ctx: &mut Ctx,
        git: &Arc<FakeGitRunner>,
        id: Uuid,
        action: &str,
    ) -> (StatusCode, Value) {
        ctx.use_git(git.clone());
        let wr = ctx.detail(id).await.repos[0].id;
        ctx.api
            .call(
                "POST",
                &format!("/api/workspaces/{id}/repos/{wr}/{action}"),
                None,
            )
            .await
    }

    fn hooks_off(call: &[String]) -> bool {
        call.windows(2)
            .any(|w| w[0] == "-c" && w[1] == "core.hooksPath=/dev/null")
    }

    #[tokio::test]
    async fn pull_fast_forwards_to_the_remote_branch_with_hooks_off() {
        let mut ctx = Ctx::new().await;
        let (id, branch) = ctx.widget_workspace("Pull me").await;
        let git = sync_git(
            &branch,
            SyncScript {
                behind: Some(3),
                ..script()
            },
            vec![],
        );

        let (status, body) = act(&mut ctx, &git, id, "pull").await;

        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["message"],
            format!("Pulled 3 commits from origin/{branch}")
        );
        assert!(any_call(&git, "fetch"));
        let merge = call_with(&git, "merge").unwrap();
        assert!(hooks_off(&merge), "{merge:?}");
        let tail: Vec<&str> = merge.iter().rev().take(2).map(String::as_str).collect();
        let remote = format!("refs/remotes/origin/{branch}");
        assert_eq!(tail, [remote.as_str(), "--ff-only"]);
    }

    #[tokio::test]
    async fn pull_refuses_a_branch_that_has_diverged_from_its_remote() {
        let mut ctx = Ctx::new().await;
        let (id, branch) = ctx.widget_workspace("Diverged").await;
        let git = sync_git(
            &branch,
            SyncScript {
                behind: Some(1),
                diverged: true,
                ..script()
            },
            vec![],
        );

        let (status, body) = act(&mut ctx, &git, id, "pull").await;

        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        let error = body["error"].as_str().unwrap();
        assert!(error.contains("can't be fast-forwarded"), "{error}");
        assert!(
            error.contains("2 commits here, 1 commit on the remote"),
            "{error}"
        );
        assert!(call_with(&git, "merge").is_none());
    }

    #[tokio::test]
    async fn pull_leaves_uncommitted_changes_alone() {
        let mut ctx = Ctx::new().await;
        let (id, branch) = ctx.widget_workspace("Dirty").await;
        let git = sync_git(
            &branch,
            SyncScript {
                dirty: " M src/app.ts\0",
                behind: Some(1),
                ..script()
            },
            vec![],
        );

        let (status, body) = act(&mut ctx, &git, id, "pull").await;

        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(
            body["error"]
                .as_str()
                .unwrap()
                .contains("uncommitted changes")
        );
        assert!(call_with(&git, "merge").is_none());
    }

    #[tokio::test]
    async fn pull_merge_and_push_refuse_a_repo_that_uses_git_lfs() {
        let mut ctx = Ctx::new().await;
        let (id, branch) = ctx.widget_workspace("Large files").await;
        let git = sync_git(
            &branch,
            SyncScript {
                behind: Some(1),
                lfs: true,
                ..script()
            },
            vec![],
        );

        for action in ["pull", "merge-base", "push"] {
            let (status, body) = act(&mut ctx, &git, id, action).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{action}: {body}");
            assert!(
                body["error"].as_str().unwrap().contains("Git LFS"),
                "{action}: {body}"
            );
        }
        assert!(call_with(&git, "merge").is_none());
        assert!(call_with(&git, "push").is_none());
    }

    #[tokio::test]
    async fn merge_base_reports_conflicts_it_left_in_the_worktree_without_pushing() {
        let mut ctx = Ctx::new().await;
        let (id, branch) = ctx.widget_workspace("Conflicted").await;
        let git = sync_git(
            &branch,
            SyncScript {
                conflicts: Some(vec!["src/app.ts".into()]),
                ..script()
            },
            vec![],
        );

        let (status, body) = act(&mut ctx, &git, id, "merge-base").await;

        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["conflicts"], json!(["src/app.ts"]));
        assert_eq!(body["conflictCount"], 1);
        assert!(
            body["message"]
                .as_str()
                .unwrap()
                .contains("left conflicts in 1 file")
        );
        let merge = call_with(&git, "merge").unwrap();
        assert!(hooks_off(&merge), "{merge:?}");
        assert!(merge.iter().any(|a| a == "refs/remotes/origin/main"));
        assert!(call_with(&git, "push").is_none());
    }

    #[tokio::test]
    async fn push_publishes_the_branch_with_hooks_off() {
        let mut ctx = Ctx::new().await;
        let (id, branch) = ctx.widget_workspace("Push me").await;
        let git = sync_git(&branch, script(), vec![]);

        let (status, body) = act(&mut ctx, &git, id, "push").await;

        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["message"],
            format!("Pushed 2 commits to origin/{branch}")
        );
        let push = call_with(&git, "push").unwrap();
        assert!(hooks_off(&push), "{push:?}");
        assert_eq!(push.last(), Some(&branch));
    }

    #[tokio::test]
    async fn push_answers_with_gits_reason_when_the_remote_rejects_it() {
        let mut ctx = Ctx::new().await;
        let (id, branch) = ctx.widget_workspace("Rejected").await;
        let git = sync_git(
            &branch,
            SyncScript {
                push_rejected: Some("! [rejected] (fetch first)"),
                ..script()
            },
            vec![],
        );

        let (status, body) = act(&mut ctx, &git, id, "push").await;

        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        let error = body["error"].as_str().unwrap();
        assert!(error.contains("fetch first"), "{error}");
    }

    #[tokio::test]
    async fn push_does_nothing_when_the_remote_has_every_commit() {
        let mut ctx = Ctx::new().await;
        let (id, branch) = ctx.widget_workspace("Pushed").await;
        let git = sync_git(
            &branch,
            SyncScript {
                ahead: Some(0),
                ..script()
            },
            vec![],
        );

        let (status, body) = act(&mut ctx, &git, id, "push").await;

        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["message"], "Nothing to push");
        assert!(call_with(&git, "push").is_none());
    }

    #[tokio::test]
    async fn push_wont_run_when_the_integrity_check_cant_read_the_clone() {
        let mut ctx = Ctx::new().await;
        let (id, branch) = ctx.widget_workspace("Unchecked").await;
        let clone = ctx.detail(id).await.repos[0]
            .repo
            .primary_clone_path
            .clone();
        std::fs::create_dir_all(Path::new(&clone).join(".git")).unwrap();
        let git = sync_git(
            &branch,
            SyncScript {
                refs_unreadable: true,
                ..script()
            },
            vec![],
        );

        let (status, body) = act(&mut ctx, &git, id, "push").await;

        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(
            body["error"]
                .as_str()
                .unwrap()
                .contains("won't pull, merge or push")
        );
        assert!(call_with(&git, "push").is_none());
    }

    #[tokio::test]
    async fn pull_says_there_is_nothing_to_pull_for_a_branch_never_pushed() {
        let mut ctx = Ctx::new().await;
        let (id, branch) = ctx.widget_workspace("Unpushed").await;
        let git = sync_git(
            &branch,
            SyncScript {
                unpushed: true,
                ..script()
            },
            vec![],
        );

        let (status, body) = act(&mut ctx, &git, id, "pull").await;

        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(
            body["error"]
                .as_str()
                .unwrap()
                .contains("hasn't been pushed yet")
        );
        assert!(call_with(&git, "merge").is_none());
    }

    #[tokio::test]
    async fn pull_and_merge_wont_run_when_the_integrity_check_cant_read_the_clone() {
        let mut ctx = Ctx::new().await;
        let (id, branch) = ctx.widget_workspace("Unchecked pull").await;
        let clone = ctx.detail(id).await.repos[0]
            .repo
            .primary_clone_path
            .clone();
        std::fs::create_dir_all(Path::new(&clone).join(".git")).unwrap();
        let git = sync_git(
            &branch,
            SyncScript {
                refs_unreadable: true,
                behind: Some(1),
                ..script()
            },
            vec![],
        );

        for action in ["pull", "merge-base"] {
            let (status, body) = act(&mut ctx, &git, id, action).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{action}: {body}");
            assert!(
                body["error"]
                    .as_str()
                    .unwrap()
                    .contains("won't pull, merge or push"),
                "{action}: {body}"
            );
        }
        assert!(call_with(&git, "merge").is_none());
    }

    #[tokio::test]
    async fn push_refuses_a_worktree_checked_out_on_another_branch() {
        let mut ctx = Ctx::new().await;
        let (id, branch) = ctx.widget_workspace("Elsewhere").await;
        let git = sync_git(
            &branch,
            SyncScript {
                head_branch: Some("scratch"),
                ..script()
            },
            vec![],
        );

        let (status, body) = act(&mut ctx, &git, id, "push").await;

        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(
            body["error"]
                .as_str()
                .unwrap()
                .contains("worktree is on scratch")
        );
        assert!(call_with(&git, "push").is_none());
    }

    #[tokio::test]
    async fn refuses_a_workspace_that_isnt_active() {
        let mut ctx = Ctx::new().await;
        let (id, branch) = ctx.widget_workspace("Archiving").await;
        sqlx::query("UPDATE workspaces SET status = 'archiving' WHERE id = $1")
            .bind(id)
            .execute(ctx.api.db())
            .await
            .unwrap();
        let git = sync_git(&branch, script(), vec![]);

        let (status, body) = act(&mut ctx, &git, id, "push").await;

        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body["error"].as_str().unwrap().contains("not active"));
        assert!(!any_call(&git, "fetch"));
    }

    #[tokio::test]
    async fn refuses_a_repo_of_another_workspace() {
        let mut ctx = Ctx::new().await;
        let (id, branch) = ctx.widget_workspace("Mine").await;
        let (other, _) = ctx
            .active_workspace("Theirs", &["https://github.com/acme/gadget.git"])
            .await;
        let git = sync_git(&branch, script(), vec![]);
        ctx.use_git(git.clone());
        let theirs = ctx.detail(other).await.repos[0].id;

        let (status, _) = ctx
            .api
            .call(
                "POST",
                &format!("/api/workspaces/{id}/repos/{theirs}/push"),
                None,
            )
            .await;

        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(call_with(&git, "push").is_none());
    }
}
