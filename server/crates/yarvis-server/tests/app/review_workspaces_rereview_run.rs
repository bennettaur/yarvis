//! The "What's changed" re-review routes, ported from the "re-review summary"
//! tests in `sidecar/src/reviewWorkspaces/routes.test.ts`. `claude` is a shell
//! script that answers once the test writes `release`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::{Extension, Router};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use yarvis_server::features::agent_runs::service::RunDeps;
use yarvis_server::features::pr::models::{RereviewRunConfig, VerificationModel};
use yarvis_server::features::pr::types::PrRef;
use yarvis_server::features::review_workspaces::patch_files::{
    PatchLimits, WriteOptions, write_patch_files,
};
use yarvis_server::features::review_workspaces::rereview::run::{self, RereviewDeps};
use yarvis_server::features::review_workspaces::rereview::{ProviderIdentity, RereviewDetail};
use yarvis_server::features::review_workspaces::service::review_deps;
use yarvis_server::features::review_workspaces::since_reads::{
    review_since_review, review_since_sources,
};

use super::fixture::{sh, write};
use super::{Env, ReadyPr};
use crate::common::until;

/// The one executable the fakes link to, as in `agent_runs.rs`: a Mac scans a
/// freshly written executable on its first run, so only this one is ever new.
static DISPATCHER: LazyLock<PathBuf> = LazyLock::new(|| {
    let body = "#!/bin/sh\nexec /bin/sh \"$0.sh\" \"$@\"\n";
    let path = std::env::temp_dir().join("yarvis-agent-runs-fake-dispatch-v1");
    if std::fs::read_to_string(&path).ok().as_deref() != Some(body) {
        use std::os::unix::fs::PermissionsExt;
        let temp = path.with_extension(format!("{}.tmp", std::process::id()));
        std::fs::write(&temp, body).unwrap();
        std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::rename(&temp, &path).unwrap();
    }
    path
});

fn fake_claude(dir: &Path, body: &str) -> String {
    let path = dir.join("claude");
    std::fs::write(dir.join("claude.sh"), format!("{body}\n")).unwrap();
    std::os::unix::fs::symlink(&*DISPATCHER, &path).unwrap();
    path.to_string_lossy().into_owned()
}

fn answer() -> Value {
    json!({
        "summary": "Changed a. Nothing else.",
        "verdict": "ready_to_approve",
        "verdictReason": "All addressed.",
        "comments": [{
            "threadId": "T1",
            "verdict": "addressed",
            "evidence": { "path": "src/a.ts", "line": 1, "note": "a is 5 now." },
        }],
        "newChanges": [],
    })
}

fn detail() -> RereviewDetail {
    let thread = |id: &str, line: i64, comment: Value| {
        serde_json::from_value(json!({
            "id": id,
            "path": "src/a.ts",
            "line": line,
            "side": "RIGHT",
            "isResolved": false,
            "isOutdated": false,
            "canReply": true,
            "canResolve": true,
            "canUnresolve": true,
            "comments": [comment],
        }))
        .unwrap()
    };
    RereviewDetail {
        title: "Feature work".into(),
        body: "Changes a.".into(),
        author: "octocat".into(),
        review_threads: vec![
            thread(
                "PRRT_mine",
                1,
                json!({ "id": "c1", "author": "me", "body": "Make a 5.", "createdAt": "2026-10-01T00:00:00Z" }),
            ),
            thread(
                "PRRT_theirs",
                2,
                json!({ "id": "c2", "author": "bob", "body": "Rename b.", "createdAt": "2026-10-01T00:00:00Z" }),
            ),
        ],
        ..RereviewDetail::default()
    }
}

/// The provider and settings faked, `claude` a script in `dir`.
struct FakeRereview {
    dir: tempfile::TempDir,
    program: String,
    viewer: Mutex<String>,
    detail_fails: AtomicBool,
}

#[async_trait]
impl RereviewDeps for FakeRereview {
    async fn load_detail(&self, _pr_ref: &PrRef) -> Result<RereviewDetail, String> {
        if self.detail_fails.load(Ordering::SeqCst) {
            return Err("provider is down".into());
        }
        Ok(detail())
    }

    async fn viewer(&self, _pr_ref: &PrRef) -> Result<ProviderIdentity, String> {
        Ok(ProviderIdentity::login(&self.viewer.lock().unwrap()))
    }

    async fn settings(&self) -> Result<RereviewRunConfig, String> {
        Ok(RereviewRunConfig {
            model: VerificationModel::Haiku,
            max_budget_usd: 0.5,
            auto_start: false,
        })
    }

    fn run_deps(&self) -> RunDeps {
        RunDeps {
            program: Some(self.program.clone()),
            instance: Some("test".into()),
            ..RunDeps::default()
        }
    }

    /// Small, so the sizing test can go past it without pushing a huge file.
    fn reader_budget_bytes(&self) -> usize {
        16 * 1024
    }
}

impl FakeRereview {
    fn new() -> Arc<Self> {
        let dir = tempfile::Builder::new()
            .prefix("yarvis-rereview-fake-")
            .tempdir()
            .unwrap();
        let fake = dir.path().to_string_lossy().into_owned();
        let result = json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "result": "done",
            "total_cost_usd": 0.01,
            "duration_ms": 1000,
            "session_id": "session-1",
            "structured_output": answer(),
        });
        std::fs::write(dir.path().join("result.jsonl"), format!("{result}\n")).unwrap();
        // The agent reads a.ts's interdiff, the one file changed since the review.
        let read = json!({
            "type": "assistant",
            "parent_tool_use_id": null,
            "message": {
                "id": "msg_read",
                "content": [{
                    "type": "tool_use",
                    "id": "toolu_read",
                    "name": "Read",
                    "input": { "file_path": "CONTEXT/patches/src/a.ts.diff" },
                }],
            },
        });
        // Records are moved into place whole, so a test never reads one half written.
        let program = fake_claude(
            dir.path(),
            &format!(
                r#"cat > "{fake}/stdin.tmp" && mv "{fake}/stdin.tmp" "{fake}/stdin.txt"
printf '%s\n' "$@" > "{fake}/args.tmp" && mv "{fake}/args.tmp" "{fake}/args.txt"
ctx=""; prev=""
for a in "$@"; do [ "$prev" = "--add-dir" ] && ctx="$a"; prev="$a"; done
while [ -d "{fake}" ] && [ ! -f "{fake}/release" ]; do sleep 0.02; done
printf '%s\n' '{read}' | sed "s#CONTEXT#$ctx#"
cat "{fake}/result.jsonl""#
            ),
        );
        Arc::new(Self {
            dir,
            program,
            viewer: Mutex::new("me".into()),
            detail_fails: AtomicBool::new(false),
        })
    }

    fn file(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn release(&self) {
        std::fs::write(self.file("release"), "").unwrap();
    }

    fn set_viewer(&self, login: &str) {
        *self.viewer.lock().unwrap() = login.into();
    }
}

impl Drop for FakeRereview {
    fn drop(&mut self) {
        let _ = std::fs::write(self.file("release"), "");
    }
}

/// Sends a request to the re-review routes, with `fake` standing in for the
/// provider and `claude`.
async fn rereview(
    env: &Env,
    fake: &Arc<FakeRereview>,
    method: &str,
    ready: &ReadyPr,
    from: Option<&str>,
) -> (StatusCode, Value) {
    let deps: Arc<dyn RereviewDeps> = fake.clone();
    let routes = Router::new()
        .nest(
            "/api/review-workspaces",
            run::router().layer(Extension(deps)),
        )
        .with_state(env.api.state.clone());
    let query = from.map(|f| format!("?from={f}")).unwrap_or_default();
    let request = Request::builder()
        .method(method)
        .uri(format!("{}/rereview{query}", ready.base()))
        .body(Body::empty())
        .unwrap();
    let response = routes.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn latest(env: &Env, fake: &Arc<FakeRereview>, ready: &ReadyPr, from: Option<&str>) -> Value {
    let (status, body) = rereview(env, fake, "GET", ready, from).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

async fn run_count(env: &Env) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM agent_runs")
        .fetch_one(env.api.db())
        .await
        .unwrap()
}

async fn ref_key(env: &Env, pr: &str) -> String {
    sqlx::query_scalar("SELECT ref_key FROM review_workspace_prs WHERE id = $1::uuid")
        .bind(pr)
        .fetch_one(env.api.db())
        .await
        .unwrap()
}

/// A PR reviewed at its first head and pushed to since.
struct Reviewed {
    ready: ReadyPr,
    reviewed: String,
    head: String,
}

async fn reviewed_then_pushed(env: &Env) -> Reviewed {
    let ready = env.ready_pr().await;
    let reviewed = ready.head_sha.clone();
    env.mark_here(&ready).await;
    env.remote.push_to_pr("src/a.ts", "export const a = 5;\n");
    env.refresh(&ready).await;
    let head = env.head_of(&ready.pr).await;
    Reviewed {
        ready,
        reviewed,
        head,
    }
}

#[tokio::test]
async fn notes_the_tab_was_opened_for_the_pr_update_jobs_limit_on_its_own_runs() {
    let env = Env::new().await;
    let fake = FakeRereview::new();
    let Reviewed { ready, .. } = reviewed_then_pushed(&env).await;
    let key = ref_key(&env, &ready.pr).await;
    sqlx::query(
        "INSERT INTO pr_update_watches (ref_key, seen_head_sha, seen_at) VALUES ($1, 'abc', now())",
    )
    .bind(&key)
    .execute(env.api.db())
    .await
    .unwrap();
    latest(&env, &fake, &ready, None).await;
    let opened: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("SELECT tab_opened_at FROM pr_update_watches WHERE ref_key = $1")
            .bind(&key)
            .fetch_one(env.api.db())
            .await
            .unwrap();
    assert!(opened.is_some());
}

#[tokio::test]
async fn starts_one_run_per_range_judging_only_the_viewers_comments() {
    let env = Env::new().await;
    let fake = FakeRereview::new();
    let Reviewed {
        ready,
        reviewed,
        head,
    } = reviewed_then_pushed(&env).await;
    let before = latest(&env, &fake, &ready, None).await;
    assert_eq!(before["run"], Value::Null);
    assert_eq!(before["fromHeadSha"], reviewed.as_str());
    assert_eq!(before["headSha"], head.as_str());
    assert_eq!(before["current"], false);

    let (a, b) = tokio::join!(
        rereview(&env, &fake, "POST", &ready, None),
        rereview(&env, &fake, "POST", &ready, None),
    );
    let mut statuses = [a.0.as_u16(), b.0.as_u16()];
    statuses.sort();
    assert_eq!(statuses, [200, 202], "{} {}", a.1, b.1);
    assert_eq!(a.1["runId"], b.1["runId"]);
    assert_eq!(a.1["fromHeadSha"], reviewed.as_str());
    assert_eq!(a.1["toHeadSha"], head.as_str());
    assert_eq!(run_count(&env).await, 1);

    // The run is the rereviewer agent, reading the prepared context.
    let args_file = fake.file("args.txt");
    until("the fake's argv", || async {
        args_file.exists().then_some(())
    })
    .await;
    let args_text = std::fs::read_to_string(&args_file).unwrap();
    let args: Vec<&str> = args_text.split('\n').collect();
    let after = |flag: &str| args[args.iter().position(|a| *a == flag).unwrap() + 1];
    assert_eq!(after("--agent"), "yarvis-review:rereviewer");
    assert!(!args.contains(&"--max-budget-usd"));
    let allowed = args.iter().position(|a| *a == "--allowedTools").unwrap();
    let disallowed = args.iter().position(|a| *a == "--disallowedTools").unwrap();
    assert_eq!(args[allowed + 1..disallowed], ["Read", "Grep", "Glob"]);
    let context_dir = PathBuf::from(after("--add-dir"));
    let context = std::fs::read_to_string(context_dir.join("rereview.md")).unwrap();
    assert!(context.contains("Make a 5."));
    assert!(!context.contains("Rename b."));
    assert!(
        std::fs::read_to_string(context_dir.join("patches/src/a.ts.diff"))
            .unwrap()
            .contains("diff --git a/src/a.ts b/src/a.ts")
    );
    let index = std::fs::read_to_string(context_dir.join("index.md")).unwrap();
    assert!(
        index.contains("- src/a.ts (changed again, +1 -2): patches/src/a.ts.diff ("),
        "{index}"
    );
    let stdin_file = fake.file("stdin.txt");
    until("the fake's stdin", || async {
        stdin_file.exists().then_some(())
    })
    .await;
    assert!(
        std::fs::read_to_string(&stdin_file)
            .unwrap()
            .contains("COMMENT_IDS=T1\n")
    );

    let running = latest(&env, &fake, &ready, None).await;
    assert_eq!(running["run"]["status"], "running");
    assert_eq!(running["current"], true);
    assert_eq!(
        running["run"]["targetKey"],
        format!("gh:o/r/1@{reviewed}..{head}")
    );

    fake.release();
    let done = until("the run", || async {
        let body = latest(&env, &fake, &ready, None).await;
        (body["run"]["status"] == "succeeded").then_some(body)
    })
    .await;
    let result = &done["run"]["result"];
    assert_eq!(result["verdict"], "ready_to_approve");
    assert_eq!(
        result["coverage"],
        json!({ "examined": 1, "total": 1, "skimmed": [], "notExamined": [], "laneGaps": [] })
    );
    let comments: Vec<(&Value, &Value)> = result["comments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (&c["threadId"], &c["providerId"]))
        .collect();
    assert_eq!(comments, [(&json!("T1"), &json!("PRRT_mine"))]);
    assert_eq!(done["lastSucceeded"]["run"]["id"], done["run"]["id"]);
    assert_eq!(done["lastSucceeded"]["current"], true);
    until("the context folder to go", || async {
        (!context_dir.exists()).then_some(())
    })
    .await;

    // From another review head, the same run doesn't cover the range.
    assert_eq!(
        latest(&env, &fake, &ready, Some(&head)).await["current"],
        false
    );
}

#[tokio::test]
async fn keeps_the_last_good_summary_in_view_when_a_re_run_fails() {
    let env = Env::new().await;
    let fake = FakeRereview::new();
    let Reviewed {
        ready,
        reviewed,
        head,
    } = reviewed_then_pushed(&env).await;
    let insert = |kind: &'static str, status: &'static str, minutes_ago: i32, target: String| {
        let meta = json!({ "refKey": "gh:o/r/1", "fromHeadSha": reviewed, "toHeadSha": head });
        let db = env.api.db().clone();
        async move {
            sqlx::query_scalar::<_, uuid::Uuid>(
                "INSERT INTO agent_runs (kind, target_key, status, instance, meta, started_at) \
                 VALUES ($1, $2, $3, 'test', $4, now() - make_interval(mins => $5)) RETURNING id",
            )
            .bind(kind)
            .bind(target)
            .bind(status)
            .bind(meta)
            .bind(minutes_ago)
            .fetch_one(&db)
            .await
            .unwrap()
        }
    };
    let target = format!("gh:o/r/1@{reviewed}..{head}");
    let good = insert("pr-rereview", "succeeded", 30, target.clone()).await;
    let failed = insert("pr-rereview", "failed", 5, target).await;
    // A verification run for the same PR is another kind.
    insert(
        "verification-report",
        "succeeded",
        0,
        format!("gh:o/r/1@{head}"),
    )
    .await;

    let body = latest(&env, &fake, &ready, None).await;
    assert_eq!(body["run"]["id"], failed.to_string());
    assert_eq!(body["run"]["status"], "failed");
    assert_eq!(body["run"]["fromHeadSha"], reviewed.as_str());
    assert_eq!(body["run"]["toHeadSha"], head.as_str());
    assert_eq!(body["current"], true);
    assert_eq!(body["lastSucceeded"]["run"]["id"], good.to_string());
    assert_eq!(body["lastSucceeded"]["current"], true);
}

#[tokio::test]
async fn sizes_the_re_review_and_refuses_one_too_big_for_its_one_agent_before_running() {
    let env = Env::new().await;
    let fake = FakeRereview::new();
    let Reviewed { ready, .. } = reviewed_then_pushed(&env).await;
    let size = &latest(&env, &fake, &ready, None).await["size"];
    assert_eq!(size["files"], 1, "{size}");
    assert_eq!(size["overAgentBudget"], false);
    assert_eq!(size["budgetUsd"], 0.5);
    // ~32 KB of new code since the review: past the test's 16 KB reader budget.
    env.remote.push_to_pr(
        "src/big.ts",
        &"export const value = 1234567890;\n".repeat(1_000),
    );
    env.refresh(&ready).await;
    assert_eq!(
        latest(&env, &fake, &ready, None).await["size"]["overAgentBudget"],
        true
    );
    let (status, body) = rereview(&env, &fake, "POST", &ready, None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("too much for one agent")
    );
    assert_eq!(run_count(&env).await, 0);
}

#[tokio::test]
async fn refuses_what_it_cant_judge_starting_nothing() {
    let env = Env::new().await;
    let fake = FakeRereview::new();
    let Reviewed {
        ready,
        reviewed,
        head,
    } = reviewed_then_pushed(&env).await;
    let post = |from: Option<String>| {
        let (env, fake, ready) = (&env, &fake, &ready);
        async move { rereview(env, fake, "POST", ready, from.as_deref()).await }
    };
    assert_eq!(
        post(Some("not-a-sha".into())).await.0,
        StatusCode::BAD_REQUEST
    );
    // Only a commit a review was recorded at.
    assert_eq!(post(Some(head.clone())).await.0, StatusCode::BAD_REQUEST);
    fake.detail_fails.store(true, Ordering::SeqCst);
    let (status, body) = post(None).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert!(body["error"].as_str().unwrap().contains("provider is down"));
    fake.detail_fails.store(false, Ordering::SeqCst);
    fake.set_viewer("");
    let (status, body) = post(Some(reviewed)).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert!(body["error"].as_str().unwrap().contains("who you are"));
    // Nothing changed since a review at the head.
    fake.set_viewer("me");
    env.mark_here(&ready).await;
    assert_eq!(post(None).await.0, StatusCode::CONFLICT);
    assert_eq!(run_count(&env).await, 0);
}

#[tokio::test]
async fn writes_every_changed_files_interdiff_cutting_only_a_huge_one_and_reads_the_new_commits_messages()
 {
    let env = Env::new().await;
    let Reviewed { ready, .. } = reviewed_then_pushed(&env).await;
    let remote = &env.remote;
    remote.push_to_pr("src/b.ts", &"export const big = 1;\n".repeat(200));
    let work = &remote.work;
    sh(work, &["checkout", "-q", "feature"]);
    write(work, "src/c.ts", "export const c = 1;\n");
    sh(work, &["add", "-A"]);
    sh(
        work,
        &["commit", "-q", "-m", "Add c\n\nBecause the cache needs it."],
    );
    let bare = remote.bare.to_string_lossy().into_owned();
    sh(
        work,
        &["push", "-q", &bare, "feature:refs/pull/1/head", "--force"],
    );
    sh(work, &["checkout", "-q", "main"]);
    env.refresh(&ready).await;

    let state = &env.api.state;
    let deps = review_deps(state);
    let (ws, pr) = (ready.ws.parse().unwrap(), ready.pr.parse().unwrap());
    let since = review_since_review(state, ws, pr, deps.as_ref(), None)
        .await
        .unwrap();
    let sources = review_since_sources(state, ws, pr, deps.as_ref(), (&since).into())
        .await
        .unwrap();
    let paths: Vec<String> = sources.sources.iter().map(|s| s.path.clone()).collect();
    let context_dir = tempfile::Builder::new()
        .prefix("yarvis-rereview-patches-test-")
        .tempdir()
        .unwrap();
    let header = |path: &str| format!("diff --git a/{path} b/{path}");
    let mut options = WriteOptions::new("interdiff");
    options.header = Some(&header);
    // A cap small enough that b.ts's 200-line interdiff goes over it.
    options.limits = PatchLimits {
        max_patch_bytes: 2_000,
        truncated_bytes: 500,
    };
    let index = write_patch_files(context_dir.path(), sources.sources, options)
        .await
        .unwrap();
    assert_eq!(
        index.iter().map(|e| e.path.clone()).collect::<Vec<_>>(),
        paths
    );
    let by_path: HashMap<&str, _> = index.iter().map(|e| (e.path.as_str(), e)).collect();
    assert!(by_path["src/b.ts"].truncated);
    assert_eq!(by_path["src/b.ts"].additions, 200);
    let read = |path: &str| {
        let file = by_path[path].patch_file.as_deref().unwrap();
        std::fs::read_to_string(context_dir.path().join(file)).unwrap()
    };
    assert!(read("src/a.ts").contains("+     1  export const a = 5;"));
    assert!(read("src/a.ts").contains("diff --git a/src/a.ts b/src/a.ts"));
    assert!(read("src/b.ts").contains("it is cut off here"));
    // Nothing is left out for room: c.ts, after the big file, is there whole.
    assert!(!by_path["src/c.ts"].truncated);
    assert_eq!(by_path["src/c.ts"].additions, 1);
    assert!(read("src/c.ts").contains("export const c = 1;"));

    let fresh: Vec<_> = since.commits.iter().filter(|c| c.is_new).collect();
    assert_eq!(fresh.len(), 3);
    let added = fresh.iter().find(|c| c.subject == "Add c").unwrap();
    assert_eq!(
        sources.messages.get(&added.sha).map(String::as_str),
        Some("Add c\n\nBecause the cache needs it.")
    );
    assert_eq!(sources.messages.len(), 3);
}
