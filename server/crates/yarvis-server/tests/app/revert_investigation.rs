//! Tests for the revert investigation service and routes. The detect and prompt
//! tests are unit tests beside their modules.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::http::StatusCode;
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use uuid::Uuid;
use yarvis_forge::github::{BranchCommit, RevertPr};
use yarvis_git::runner::{exit, stdout};
use yarvis_git::{FakeGitRunner, GitRunResult};
use yarvis_server::features::attention::service::{AttentionStatus, ListAttention, list_attention};
use yarvis_server::features::revert_investigation::prompt::{PrFilePatch, PrRecord};
use yarvis_server::features::revert_investigation::service::{
    PrHeadline, RevertGithub, RevertInvestigation, RevertInvestigationSettings, StartDeps,
    detect_reverts, dismiss_investigation, list_investigations, save_revert_investigation_settings,
    settle_finished, start_investigation,
};
use yarvis_server::features::workspaces::State;

use crate::common::features::Api;

#[derive(Clone)]
struct FakeGithub {
    author: String,
    revert_prs: Vec<RevertPr>,
    commits: Vec<BranchCommit>,
    prs_for_commit: Vec<i64>,
    record_fails: bool,
}

impl FakeGithub {
    fn by(author: &str) -> Self {
        Self {
            author: author.into(),
            revert_prs: vec![RevertPr {
                number: 15,
                title: "Revert \"Add x\"".into(),
                body: "Reverts acme/widget#12".into(),
                url: "https://github.com/acme/widget/pull/15".into(),
                merged_at: Utc::now().to_rfc3339(),
            }],
            commits: Vec::new(),
            prs_for_commit: Vec::new(),
            record_fails: false,
        }
    }
}

#[async_trait]
impl RevertGithub for FakeGithub {
    async fn viewer_login(&self) -> Result<String, String> {
        Ok("octocat".into())
    }
    async fn merged_revert_prs(
        &self,
        _: &str,
        _: &str,
        _: DateTime<Utc>,
    ) -> Result<Vec<RevertPr>, String> {
        Ok(self.revert_prs.clone())
    }
    async fn recent_commits(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: DateTime<Utc>,
    ) -> Result<Vec<BranchCommit>, String> {
        Ok(self.commits.clone())
    }
    async fn pr_numbers_for_commit(&self, _: &str, _: &str, _: &str) -> Result<Vec<i64>, String> {
        Ok(self.prs_for_commit.clone())
    }
    async fn default_branch(&self, _: &str, _: &str) -> Result<String, String> {
        Ok("main".into())
    }
    async fn commit_message(&self, _: &str, _: &str, _: &str) -> Result<String, String> {
        Ok(String::new())
    }
    async fn pr_body(&self, _: &str, _: &str, _: i64) -> Result<String, String> {
        Ok("Reverts acme/widget#12".into())
    }
    async fn pr_headline(&self, _: &str, _: &str, _: i64) -> Result<PrHeadline, String> {
        Ok(PrHeadline {
            title: "Add x".into(),
            url: "https://github.com/acme/widget/pull/12".into(),
            author: self.author.clone(),
        })
    }
    async fn pr_record(&self, owner: &str, repo: &str, number: i64) -> Result<PrRecord, String> {
        assert_eq!((owner, repo, number), ("acme", "widget", 12));
        if self.record_fails {
            return Err("GitHub is down".into());
        }
        Ok(PrRecord {
            body: "Adds x to the widget".into(),
            comments: vec!["octocat on src/x.rs:3: is this safe?".into()],
            files: vec![PrFilePatch {
                name: "src/x.rs (added)".into(),
                patch: "+let x = 1;".into(),
            }],
            incomplete: false,
        })
    }
}

fn deps(github: FakeGithub) -> StartDeps {
    StartDeps {
        github: Some(Arc::new(github)),
        remote_control: false,
    }
}

fn octocat() -> StartDeps {
    deps(FakeGithub::by("octocat"))
}

fn ok_git() -> FakeGitRunner {
    FakeGitRunner::new(|args| {
        let arg = |i: usize| args.get(i).map(String::as_str);
        match (arg(0), arg(1)) {
            (Some("ls-remote"), _) => stdout("ref: refs/heads/main\tHEAD\n"),
            (Some("show-ref"), _) => exit(1, ""),
            (Some("symbolic-ref"), _) if arg(2).is_some_and(|r| r.starts_with("refs/heads/")) => {
                exit(1, "")
            }
            (Some("rev-list"), Some("--count")) => stdout("0\n"),
            (Some("worktree"), Some("add")) => {
                let path = if arg(2) == Some("-b") { arg(4) } else { arg(2) };
                if let Some(path) = path {
                    std::fs::create_dir_all(path).unwrap();
                }
                GitRunResult::default()
            }
            _ => GitRunResult::default(),
        }
    })
}

struct Setup {
    api: Api,
    started: Arc<Mutex<Vec<String>>>,
    _root: tempfile::TempDir,
}

impl Setup {
    fn db(&self) -> &sqlx::PgPool {
        self.api.state.db.pool().unwrap()
    }

    async fn rows(&self) -> Vec<RevertInvestigation> {
        list_investigations(self.db()).await.unwrap()
    }

    async fn only_row(&self) -> RevertInvestigation {
        let rows = self.rows().await;
        assert_eq!(rows.len(), 1, "{rows:?}");
        rows.into_iter().next().unwrap()
    }

    async fn pending_attention(&self) -> Vec<Value> {
        list_attention(
            self.db(),
            &ListAttention {
                status: Some(AttentionStatus::Pending),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .into_iter()
        .map(|item| serde_json::to_value(item).unwrap())
        .collect()
    }

    fn with_git(&mut self, git: FakeGitRunner) {
        self.api.state.workspaces = self.api.state.workspaces.with_git(Arc::new(git));
    }
}

/// An app with `acme/widget` registered, fake git, and a session starter
/// that records each workspace it is asked to start.
async fn setup() -> Setup {
    let root = tempfile::tempdir().unwrap();
    let mut api = Api::new().await;
    let started = Arc::new(Mutex::new(Vec::new()));
    let seen = started.clone();
    api.state.workspaces = State::with_root(root.path())
        .with_git(Arc::new(ok_git()))
        .with_starter(move |req| {
            seen.lock().unwrap().push(req.workspace_id);
            Box::pin(async { Ok(()) })
        });
    let (status, body) = api
        .call(
            "POST",
            "/api/repos",
            Some(json!({ "cloneUrl": "https://github.com/acme/widget.git" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    Setup {
        api,
        started,
        _root: root,
    }
}

fn since() -> DateTime<Utc> {
    Utc::now() - Duration::days(1)
}

mod detect_reverts {
    use super::*;

    #[tokio::test]
    async fn asks_first_and_records_each_revert_once() {
        let s = setup().await;
        let first = detect_reverts(&s.api.state, since(), &octocat())
            .await
            .unwrap();
        let second = detect_reverts(&s.api.state, since(), &octocat())
            .await
            .unwrap();
        assert_eq!(first.detected, 1, "{:?}", first.errors);
        assert_eq!(second.detected, 0);
        assert_eq!(s.only_row().await.status, "detected");
        assert!(s.started.lock().unwrap().is_empty());
        let items = s.pending_attention().await;
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["kind"], "action");
        assert_eq!(items[0]["category"], "build");
        assert_eq!(
            items[0]["title"],
            "Revert of acme/widget#12 detected — start investigation?"
        );
    }

    #[tokio::test]
    async fn skips_a_pr_the_user_didnt_write() {
        let s = setup().await;
        let result = detect_reverts(&s.api.state, since(), &deps(FakeGithub::by("someone-else")))
            .await
            .unwrap();
        assert_eq!(result.detected, 0);
        assert!(s.rows().await.is_empty());
    }

    #[tokio::test]
    async fn counts_a_pr_a_workspace_of_the_users_opened() {
        let s = setup().await;
        let repo_id: Uuid = sqlx::query_scalar("SELECT id FROM repos")
            .fetch_one(s.db())
            .await
            .unwrap();
        let workspace_id: Uuid = sqlx::query_scalar(
            "INSERT INTO workspaces (name, slug, root_path) VALUES ('w', 'w', '/tmp/w') RETURNING id",
        )
        .fetch_one(s.db())
        .await
        .unwrap();
        let workspace_repo_id: Uuid = sqlx::query_scalar(
            "INSERT INTO workspace_repos (workspace_id, repo_id, branch, base_branch, worktree_path)
             VALUES ($1, $2, 'b', 'main', '/tmp/w/widget') RETURNING id",
        )
        .bind(workspace_id)
        .bind(repo_id)
        .fetch_one(s.db())
        .await
        .unwrap();
        sqlx::query("INSERT INTO workspace_repo_pr (workspace_repo_id, pr_number) VALUES ($1, 12)")
            .bind(workspace_repo_id)
            .execute(s.db())
            .await
            .unwrap();
        let result = detect_reverts(&s.api.state, since(), &deps(FakeGithub::by("someone-else")))
            .await
            .unwrap();
        assert_eq!(result.detected, 1, "{:?}", result.errors);
    }

    #[tokio::test]
    async fn reports_no_token_without_failing() {
        let s = setup().await;
        if crate::github::env_has_github_token() {
            return;
        }
        let result = detect_reverts(&s.api.state, since(), &StartDeps::default())
            .await
            .unwrap();
        assert_eq!(result.detected, 0);
        assert_eq!(
            result.errors,
            vec!["no GitHub token configured".to_string()]
        );
    }
}

mod start_investigation {
    use super::*;

    #[tokio::test]
    async fn opens_a_workspace_starts_a_session_and_clears_the_question() {
        let s = setup().await;
        detect_reverts(&s.api.state, since(), &octocat())
            .await
            .unwrap();
        let id = s.only_row().await.id;
        let result = start_investigation(&s.api.state, id, &octocat())
            .await
            .unwrap();
        let workspace_id = result.expect("a workspace");
        let after = s.only_row().await;
        assert_eq!(after.status, "started");
        assert_eq!(after.workspace_id, Some(workspace_id));
        assert_eq!(*s.started.lock().unwrap(), vec![workspace_id.to_string()]);
        assert!(s.pending_attention().await.is_empty());
        assert!(
            start_investigation(&s.api.state, id, &octocat())
                .await
                .unwrap()
                .is_err()
        );
    }

    #[tokio::test]
    async fn seeds_the_workspace_with_the_fenced_brief() {
        let s = setup().await;
        detect_reverts(&s.api.state, since(), &octocat())
            .await
            .unwrap();
        let id = s.only_row().await.id;
        let workspace_id = start_investigation(&s.api.state, id, &octocat())
            .await
            .unwrap()
            .unwrap();
        let (name, root): (String, String) =
            sqlx::query_as("SELECT name, root_path FROM workspaces WHERE id = $1")
                .bind(workspace_id)
                .fetch_one(s.db())
                .await
                .unwrap();
        assert_eq!(name, "Revert investigation: acme/widget#12");
        let brief = std::fs::read_to_string(format!("{root}/.yarvis/brief.md")).unwrap();
        assert!(brief.starts_with("Investigate why acme/widget#12 was reverted"));
        assert!(brief.contains("Reverts acme/widget#12"));
        assert!(brief.contains("octocat on src/x.rs:3: is this safe?"));
        assert!(brief.contains("+let x = 1;"));
    }

    #[tokio::test]
    async fn starts_the_session_without_shell_web_or_mcp_tools_or_repo_edits() {
        let s = setup().await;
        detect_reverts(&s.api.state, since(), &octocat())
            .await
            .unwrap();
        let id = s.only_row().await.id;
        let workspace_id = start_investigation(&s.api.state, id, &octocat())
            .await
            .unwrap()
            .unwrap();
        let (root, worktree): (String, String) = sqlx::query_as(
            "SELECT w.root_path, r.worktree_path
             FROM workspaces w JOIN workspace_repos r ON r.workspace_id = w.id WHERE w.id = $1",
        )
        .bind(workspace_id)
        .fetch_one(s.db())
        .await
        .unwrap();
        let settings: Value = serde_json::from_str(
            &std::fs::read_to_string(format!("{root}/.claude/settings.json")).unwrap(),
        )
        .unwrap();
        let denied: Vec<&str> = settings["permissions"]["deny"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        let folder = std::path::Path::new(&worktree).file_name().unwrap();
        let repo_edits = format!("Edit(/{}/**)", folder.to_str().unwrap());
        for rule in [
            "Agent",
            "Artifact",
            "Bash",
            "Edit(/.claude/**)",
            "Monitor",
            "NotebookEdit",
            "RemoteTrigger",
            "SendMessage",
            "WebFetch",
            "WebSearch",
            "mcp__*",
            &repo_edits,
        ] {
            assert!(denied.contains(&rule), "{rule} not in {denied:?}");
        }
        // It still has to write the root cause.
        assert!(!denied.contains(&"Write") && !denied.contains(&"Edit"));
    }

    #[tokio::test]
    async fn can_be_dismissed_instead() {
        let s = setup().await;
        detect_reverts(&s.api.state, since(), &octocat())
            .await
            .unwrap();
        let id = s.only_row().await.id;
        assert!(dismiss_investigation(s.db(), id).await.unwrap());
        assert_eq!(s.only_row().await.status, "dismissed");
        assert!(s.pending_attention().await.is_empty());
        assert!(
            start_investigation(&s.api.state, id, &octocat())
                .await
                .unwrap()
                .is_err()
        );
    }
}

mod settle_finished {
    use super::*;

    #[tokio::test]
    async fn raises_a_note_once_the_root_cause_file_exists() {
        let s = setup().await;
        detect_reverts(&s.api.state, since(), &octocat())
            .await
            .unwrap();
        let id = s.only_row().await.id;
        let workspace_id = start_investigation(&s.api.state, id, &octocat())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(settle_finished(s.db()).await.unwrap(), 0);

        let root: String = sqlx::query_scalar("SELECT root_path FROM workspaces WHERE id = $1")
            .bind(workspace_id)
            .fetch_one(s.db())
            .await
            .unwrap();
        let file = std::path::Path::new(&root).join(".yarvis/root-cause.md");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "# Root cause").unwrap();

        assert_eq!(settle_finished(s.db()).await.unwrap(), 1);
        assert_eq!(settle_finished(s.db()).await.unwrap(), 0);
        assert_eq!(s.only_row().await.status, "ready");
        let items = s.pending_attention().await;
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["kind"], "message");
        assert_eq!(items[0]["category"], "build");
        assert_eq!(
            items[0]["title"],
            "Revert investigation for acme/widget#12 is ready"
        );
    }
}

mod commit_reverts {
    use super::*;

    fn commit_github() -> FakeGithub {
        FakeGithub {
            revert_prs: Vec::new(),
            commits: vec![BranchCommit {
                sha: "abc123abc123".into(),
                message: "Revert \"Add x\"\n\nThis reverts commit 0123abcdef01.".into(),
                url: "https://github.com/acme/widget/commit/abc123abc123".into(),
            }],
            prs_for_commit: vec![12],
            ..FakeGithub::by("octocat")
        }
    }

    #[tokio::test]
    async fn records_a_revert_commit_against_the_pr_it_undid() {
        let s = setup().await;
        let result = detect_reverts(&s.api.state, since(), &deps(commit_github()))
            .await
            .unwrap();
        assert_eq!(result.detected, 1, "{:?}", result.errors);
        let row = s.only_row().await;
        assert_eq!(row.revert_kind, "commit");
        assert_eq!(row.revert_ref, "abc123abc123");
        assert_eq!(row.original_number, 12);
        assert_eq!(row.revert_title, "Revert \"Add x\"");
    }

    #[tokio::test]
    async fn records_one_row_when_a_revert_pr_and_a_revert_commit_name_the_same_pr() {
        let s = setup().await;
        let both = FakeGithub {
            commits: vec![BranchCommit {
                sha: "abc123abc123".into(),
                message: "This reverts commit 0123abcdef01.".into(),
                url: "u".into(),
            }],
            prs_for_commit: vec![12],
            ..FakeGithub::by("octocat")
        };
        detect_reverts(&s.api.state, since(), &deps(both))
            .await
            .unwrap();
        assert_eq!(s.rows().await.len(), 1);
        assert_eq!(s.only_row().await.revert_kind, "pr");
    }
}

mod auto_start {
    use super::*;

    #[tokio::test]
    async fn asks_first_when_the_default_agent_would_ignore_the_denied_tools() {
        let s = setup().await;
        let settings = json!({
            "revertInvestigation": { "autoStart": true },
            "agentHarnesses": [{ "id": "pi", "name": "Pi", "kind": "pi", "command": "pi" }],
            "defaultAgentHarness": "pi",
        });
        std::fs::write(s.api.state.settings.path(), settings.to_string()).unwrap();
        detect_reverts(&s.api.state, since(), &octocat())
            .await
            .unwrap();
        assert_eq!(s.only_row().await.status, "detected");
        assert!(s.started.lock().unwrap().is_empty());
        let items = s.pending_attention().await;
        assert_eq!(items.len(), 1);
        let body = items[0]["body"].as_str().unwrap();
        assert!(body.contains("can't limit its tools"), "{body}");
    }

    #[tokio::test]
    async fn starts_straight_away_and_raises_no_question() {
        let s = setup().await;
        save_revert_investigation_settings(
            &s.api.state,
            RevertInvestigationSettings { auto_start: true },
        )
        .await
        .unwrap();
        detect_reverts(&s.api.state, since(), &octocat())
            .await
            .unwrap();
        assert_eq!(s.only_row().await.status, "started");
        assert_eq!(s.started.lock().unwrap().len(), 1);
        assert!(s.pending_attention().await.is_empty());
    }

    #[tokio::test]
    async fn asks_instead_when_the_start_fails() {
        let mut s = setup().await;
        save_revert_investigation_settings(
            &s.api.state,
            RevertInvestigationSettings { auto_start: true },
        )
        .await
        .unwrap();
        s.with_git(FakeGitRunner::new(|_| exit(1, "boom")));
        let result = detect_reverts(&s.api.state, since(), &octocat())
            .await
            .unwrap();
        assert_eq!(result.detected, 1, "{:?}", result.errors);
        assert_eq!(s.only_row().await.status, "detected");
        assert_eq!(s.pending_attention().await.len(), 1);
    }
}

mod a_start_that_fails {
    use super::*;

    #[tokio::test]
    async fn makes_no_workspace_when_github_wont_return_the_original_pr() {
        let s = setup().await;
        detect_reverts(&s.api.state, since(), &octocat())
            .await
            .unwrap();
        let id = s.only_row().await.id;
        let failing = deps(FakeGithub {
            record_fails: true,
            ..FakeGithub::by("octocat")
        });
        let result = start_investigation(&s.api.state, id, &failing)
            .await
            .unwrap();
        assert_eq!(result, Err("GitHub is down".into()));
        assert_eq!(s.only_row().await.status, "detected");
        assert_eq!(s.pending_attention().await.len(), 1);
        let workspaces: i64 = sqlx::query_scalar("SELECT count(*) FROM workspaces")
            .fetch_one(s.db())
            .await
            .unwrap();
        assert_eq!(workspaces, 0);
    }

    #[tokio::test]
    async fn goes_back_to_detected_so_it_can_be_retried() {
        let mut s = setup().await;
        detect_reverts(&s.api.state, since(), &octocat())
            .await
            .unwrap();
        let id = s.only_row().await.id;
        s.with_git(FakeGitRunner::new(|_| exit(1, "boom")));
        let result = start_investigation(&s.api.state, id, &octocat())
            .await
            .unwrap();
        assert!(result.is_err());
        let after = s.only_row().await;
        assert_eq!(after.status, "detected");
        assert_eq!(after.workspace_id, None);
        assert_eq!(s.pending_attention().await.len(), 1);

        s.with_git(ok_git());
        assert!(
            start_investigation(&s.api.state, id, &octocat())
                .await
                .unwrap()
                .is_ok()
        );
    }
}

mod the_routes {
    use super::*;

    const BASE: &str = "/api/revert-investigations";

    #[tokio::test]
    async fn lists_the_investigations() {
        let s = setup().await;
        detect_reverts(&s.api.state, since(), &octocat())
            .await
            .unwrap();
        let (status, body) = s.api.call("GET", BASE, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let list = body["investigations"].as_array().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["originalNumber"], 12);
        assert_eq!(list[0]["revertKind"], "pr");
        assert_eq!(list[0]["status"], "detected");
    }

    #[tokio::test]
    async fn refuses_an_id_that_isnt_a_uuid() {
        let s = setup().await;
        for path in ["start", "dismiss"] {
            let (status, body) = s
                .api
                .call("POST", &format!("{BASE}/not-a-uuid/{path}"), None)
                .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
            assert_eq!(body["error"], "invalid id");
        }
    }

    #[tokio::test]
    async fn answers_409_for_a_start_it_cant_make() {
        let s = setup().await;
        let (status, body) = s
            .api
            .call("POST", &format!("{BASE}/{}/start", Uuid::new_v4()), None)
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error"], "not found, or already started or dismissed");
    }

    #[tokio::test]
    async fn dismisses_a_detected_one_and_404s_after() {
        let s = setup().await;
        detect_reverts(&s.api.state, since(), &octocat())
            .await
            .unwrap();
        let id = s.only_row().await.id;
        let path = format!("{BASE}/{id}/dismiss");
        let (status, body) = s.api.call("POST", &path, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body, json!({ "ok": true }));
        let (status, body) = s.api.call("POST", &path, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert_eq!(body["error"], "not found, or already acted on");
    }

    #[tokio::test]
    async fn saves_and_reads_the_settings() {
        let s = setup().await;
        let path = format!("{BASE}/settings");
        let (status, body) = s.api.call("GET", &path, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, json!({ "autoStart": false }));
        let (status, body) = s
            .api
            .call("PUT", &path, Some(json!({ "autoStart": true })))
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body, json!({ "autoStart": true }));
        let (_, body) = s.api.call("GET", &path, None).await;
        assert_eq!(body, json!({ "autoStart": true }));
    }

    #[tokio::test]
    async fn refuses_settings_without_a_boolean() {
        let s = setup().await;
        for bad in [json!({}), json!({ "autoStart": "yes" })] {
            let (status, _) = s
                .api
                .call("PUT", &format!("{BASE}/settings"), Some(bad))
                .await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
        }
    }

    #[tokio::test]
    async fn answers_503_without_a_database() {
        let api = Api::without_db().await;
        for (method, path) in [
            ("GET", BASE.to_string()),
            ("GET", format!("{BASE}/settings")),
            ("POST", format!("{BASE}/{}/start", Uuid::new_v4())),
        ] {
            let (status, _) = api.call(method, &path, None).await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{method} {path}");
        }
    }
}

mod the_job {
    use yarvis_server::features::jobs::registry::all_jobs;

    #[test]
    fn is_registered_hourly() {
        let job = all_jobs()
            .into_iter()
            .find(|j| j.name == "revert-investigation")
            .expect("registered");
        assert_eq!(
            serde_json::to_value(&job.schedule).unwrap(),
            serde_json::json!({ "kind": "interval", "everyMs": 3_600_000 })
        );
    }
}

mod deploy_notes {
    use yarvis_server::features::work_streams::service::{CreateStreamInput, create_stream};
    use yarvis_server::features::work_streams::ship::{initial_ship, parse_ship_pr};
    use yarvis_server::features::work_streams::types::{ShipLogEntry, ShipStage};

    use super::*;

    async fn ship_stream(s: &Setup, pr: &str, log: &[(ShipStage, String)]) {
        let mut ship = initial_ship(parse_ship_pr(pr).unwrap());
        ship.log = log
            .iter()
            .map(|(stage, text)| ShipLogEntry {
                at: "2026-11-18T00:00:00Z".into(),
                stage: *stage,
                text: text.clone(),
            })
            .collect();
        create_stream(
            s.db(),
            CreateStreamInput {
                ship: Some(ship),
                ..CreateStreamInput::new("Ship it")
            },
        )
        .await
        .unwrap();
    }

    async fn brief_of(s: &Setup) -> String {
        detect_reverts(&s.api.state, since(), &octocat())
            .await
            .unwrap();
        let id = s.only_row().await.id;
        let workspace_id = start_investigation(&s.api.state, id, &octocat())
            .await
            .unwrap()
            .unwrap();
        let root: String = sqlx::query_scalar("SELECT root_path FROM workspaces WHERE id = $1")
            .bind(workspace_id)
            .fetch_one(s.db())
            .await
            .unwrap();
        std::fs::read_to_string(format!("{root}/.yarvis/brief.md")).unwrap()
    }

    #[tokio::test]
    async fn quotes_what_the_ship_stream_logged_after_the_merge() {
        let s = setup().await;
        let log = [
            (ShipStage::Ci, "ci went green".to_string()),
            (ShipStage::Deploy, "canary at 5%".to_string()),
            (ShipStage::MonitorProduction, "errors doubled".to_string()),
        ];
        // GitHub ignores case in a repo's name.
        ship_stream(&s, "Acme/Widget#12", &log).await;
        ship_stream(
            &s,
            "acme/widget#13",
            &[(ShipStage::Deploy, "another PR".into())],
        )
        .await;
        let brief = brief_of(&s).await;
        let deploy = brief.find("Deploy: canary at 5%").unwrap();
        let watch = brief.find("Watch production: errors doubled").unwrap();
        assert!(deploy < watch);
        assert!(!brief.contains("ci went green"));
        assert!(!brief.contains("another PR"));
    }

    #[tokio::test]
    async fn keeps_the_newest_lines_of_a_long_log() {
        let s = setup().await;
        let log: Vec<_> = (0..10)
            .map(|i| {
                let text = format!("check {i} {}", "x".repeat(900));
                (ShipStage::MonitorProduction, text)
            })
            .collect();
        ship_stream(&s, "acme/widget#12", &log).await;
        let brief = brief_of(&s).await;
        assert!(brief.contains("check 9 "));
        assert!(!brief.contains("check 0 "));
    }
}
