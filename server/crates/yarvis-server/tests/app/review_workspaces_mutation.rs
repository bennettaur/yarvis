//! Tests for mutation testing: the passes' routes, the copy sweep and the
//! settings routes. The provider and Claude Code are faked, and so is the
//! sandboxed test runner; git and the copies are real.

// The core tests keep their fixture private, so this file loads its own copy.
#[allow(clippy::duplicate_mod)]
#[path = "review_workspaces_core/fixture.rs"]
mod fixture;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio::sync::watch;
use tower::ServiceExt;
use uuid::Uuid;
use yarvis_server::features::agent_runs::service::RunDeps;
use yarvis_server::features::pr::types::PrRef;
use yarvis_server::features::review_workspaces::State as ReviewState;
use yarvis_server::features::review_workspaces::git::{
    GitCredentials, ReviewGit, ReviewGitOptions, review_git,
};
use yarvis_server::features::review_workspaces::mutant_copy::{
    CopiedPr, mutant_copy_path, sweep_mutant_copies,
};
use yarvis_server::features::review_workspaces::mutation_config::MutationTestingConfig;
use yarvis_server::features::review_workspaces::mutation_executor::ExecutorDeps;
use yarvis_server::features::review_workspaces::mutation_testing::{
    MutationTestingDeps, fail_interrupted_mutation_runs,
};
use yarvis_server::features::review_workspaces::service::{PrMeta, ReviewDeps, ReviewResult};
use yarvis_server::features::review_workspaces::test_sandbox::{
    SandboxError, SandboxRunner, SandboxedCommand, SandboxedRun,
};
use yarvis_server::features::workspaces::State as WorkspacesState;

use crate::common::features::Api;
use fixture::TestRemote;

// ---------------------------------------------------------------------------
// Fakes
// ---------------------------------------------------------------------------

/// The plan the fake planner answers with. The test remote's PR changes
/// src/a.ts to "export const a = 2;\nexport const b = 3;\n".
fn plan() -> Value {
    json!({
        "testCommands": [{ "id": "unit", "argv": ["bun", "test", "test/a.test.ts"], "testFiles": [] }],
        "positiveControls": [{
            "path": "src/a.ts", "line": 2, "oldText": "b = 3", "newText": "b = 30",
            "description": "blatant", "testCommandId": "unit",
        }],
        "mutants": [
            {
                "id": "m1", "path": "src/a.ts", "line": 1, "oldText": "a = 2", "newText": "a = 20",
                "description": "changed a", "rationale": "a is new", "testCommandId": "unit",
                "testFiles": ["test/a.test.ts"], "likelyEquivalent": false,
            },
            {
                "id": "m2", "path": "src/a.ts", "line": 2, "oldText": "b = 3", "newText": "b = 4",
                "description": "changed b", "rationale": "b is new", "testCommandId": "unit",
                "testFiles": ["test/a.test.ts"], "likelyEquivalent": false,
            },
        ],
        "notes": "",
    })
}

fn findings() -> Value {
    json!({
        "findings": [{
            "mutantId": "m1",
            "title": "a is never asserted",
            "detail": "No test reads a.",
            "severity": "medium",
            "suggestion": "expect(a).toBe(2)",
        }],
    })
}

static DISPATCHER: LazyLock<PathBuf> = LazyLock::new(|| {
    let body = "#!/bin/sh\nexec /bin/sh \"$0.sh\" \"$@\"\n";
    let path = std::env::temp_dir().join("yarvis-mutation-fake-dispatch-v1");
    if std::fs::read_to_string(&path).ok().as_deref() != Some(body) {
        use std::os::unix::fs::PermissionsExt;
        let temp = path.with_extension(format!("{}.tmp", std::process::id()));
        std::fs::write(&temp, body).unwrap();
        std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::rename(&temp, &path).unwrap();
    }
    path
});

fn result_line(output: &Value, cost: f64) -> Value {
    json!({
        "type": "result",
        "subtype": "success",
        "is_error": false,
        "result": "done",
        "total_cost_usd": cost,
        "duration_ms": 1000,
        "session_id": "session-1",
        "structured_output": output,
    })
}

/// How the fake test runner behaves, and what it saw.
#[derive(Default)]
struct Runner {
    calls: Vec<SandboxedCommand>,
    /// Mutants whose source holds this text block until the pass is cancelled.
    block_on: Option<String>,
    /// When set, a mutant's test run swaps src/a.ts for a link to this file.
    swap_on_mutant: Option<PathBuf>,
}

/// Stands in for the sandboxed test runner: the control is caught, `a = 20`
/// survives, `b = 4` is caught.
fn fake_runner(knobs: Arc<Mutex<Runner>>) -> SandboxRunner {
    Arc::new(move |command: SandboxedCommand| {
        let knobs = knobs.clone();
        Box::pin(async move {
            let file = command.cwd.join("src/a.ts");
            let source = std::fs::read_to_string(&file).unwrap_or_default();
            let (block_on, swap) = {
                let mut k = knobs.lock().unwrap();
                k.calls.push(command.clone());
                (k.block_on.clone(), k.swap_on_mutant.clone())
            };
            if let Some(target) = swap
                && source.contains("a = 20")
            {
                std::fs::remove_file(&file).unwrap();
                std::os::unix::fs::symlink(target, &file).unwrap();
            }
            if block_on.is_some_and(|b| source.contains(&b)) {
                command.cancel.cancelled().await;
                return Ok(SandboxedRun {
                    exit_code: Some(143),
                    aborted: true,
                    duration_ms: 1,
                    ..SandboxedRun::default()
                });
            }
            let caught = source.contains("b = 30") || source.contains("b = 4");
            Ok(SandboxedRun {
                exit_code: Some(if caught { 1 } else { 0 }),
                output: if caught {
                    " 1 pass\n 1 fail\nRan 2 tests across 1 file.".into()
                } else {
                    " 2 pass\n 0 fail\nRan 2 tests across 1 file.".into()
                },
                duration_ms: 50,
                ..SandboxedRun::default()
            })
        })
    })
}

/// A gate a fake dependency waits on until the test opens it.
#[derive(Clone)]
struct Gate(Arc<watch::Sender<bool>>);

impl Gate {
    fn new() -> Self {
        Self(Arc::new(watch::channel(false).0))
    }

    fn open(&self) {
        self.0.send_replace(true);
    }

    async fn wait(&self) {
        let mut rx = self.0.subscribe();
        let _ = rx.wait_for(|open| *open).await;
    }
}

struct FakeDeps {
    remote_url: String,
    /// When set, loading the PR waits on it, holding a refresh open.
    load_gate: Arc<Mutex<Option<Gate>>>,
    setup_script: Arc<Mutex<Option<String>>>,
}

#[async_trait]
impl ReviewDeps for FakeDeps {
    async fn load_pr(&self, _pr_ref: &PrRef) -> ReviewResult<PrMeta> {
        let gate = self.load_gate.lock().unwrap().clone();
        if let Some(gate) = gate {
            gate.wait().await;
        }
        Ok(PrMeta {
            title: "Feature work".into(),
            author: "octocat".into(),
            head_ref: "feature".into(),
            base_ref: "main".into(),
            from_fork: true,
        })
    }

    async fn remote_url_for(&self, _pr_ref: &PrRef) -> ReviewResult<String> {
        Ok(self.remote_url.clone())
    }

    async fn credentials_for(&self, _pr_ref: &PrRef) -> Option<GitCredentials> {
        None
    }

    async fn setup_script_for(&self, _pr_ref: &PrRef) -> ReviewResult<Option<String>> {
        Ok(self.setup_script.lock().unwrap().clone())
    }

    fn git(&self, _options: &ReviewGitOptions) -> ReviewGit {
        review_git(&ReviewGitOptions {
            allow_file_protocol: true,
            ..ReviewGitOptions::default()
        })
    }

    async fn end_claude_session(&self, _workspace_id: Uuid) -> Result<(), String> {
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Environment
// ---------------------------------------------------------------------------

struct Env {
    api: Api,
    root: tempfile::TempDir,
    remote: TestRemote,
    _bin_dir: tempfile::TempDir,
    bin: PathBuf,
    log_dir: PathBuf,
    runner: Arc<Mutex<Runner>>,
    load_gate: Arc<Mutex<Option<Gate>>>,
    setup_script: Arc<Mutex<Option<String>>>,
}

struct ReadyPr {
    ws: String,
    pr: String,
    base: String,
    head_sha: String,
}

fn settings() -> MutationTestingConfig {
    MutationTestingConfig {
        planning_model: Some("haiku".into()),
        planning_budget_usd: Some(0.5),
        explanation_model: Some("sonnet".into()),
        explanation_budget_usd: Some(0.25),
        max_mutants: 5,
        test_timeout_cap_seconds: 60,
    }
}

impl Env {
    async fn new() -> Self {
        let root = tempfile::Builder::new()
            .prefix("yarvis-mutation-root-")
            .tempdir()
            .unwrap();
        let remote = TestRemote::new();
        let bin_dir = tempfile::Builder::new()
            .prefix("yarvis-mutation-bin-")
            .tempdir()
            .unwrap();
        let bin = std::fs::canonicalize(bin_dir.path()).unwrap();
        let log_dir = bin.join("log");
        let runner = Arc::new(Mutex::new(Runner::default()));
        let load_gate = Arc::new(Mutex::new(None));
        let setup_script = Arc::new(Mutex::new(Some("true".to_string())));
        let mut env = Self {
            api: Api::new().await,
            root,
            remote,
            _bin_dir: bin_dir,
            bin,
            log_dir,
            runner,
            load_gate,
            setup_script,
        };
        env.write_answers(&plan(), &findings());
        let program = env.fake_claude();
        env.api.state.workspaces = WorkspacesState::with_root(env.root.path());
        env.api.state.review_workspaces = ReviewState::default()
            .with_review_deps(Arc::new(FakeDeps {
                remote_url: env.remote.url.clone(),
                load_gate: env.load_gate.clone(),
                setup_script: env.setup_script.clone(),
            }))
            .with_mutation_deps(MutationTestingDeps {
                run: RunDeps {
                    program: Some(program),
                    instance: Some("test".into()),
                    ..RunDeps::default()
                },
                exec: ExecutorDeps {
                    runner: Some(fake_runner(env.runner.clone())),
                    check_sandbox: Some(Arc::new(|_, _, _| Box::pin(async { Ok(()) }))),
                    kill_strays: Some(Arc::new(|_, _| Box::pin(async { Vec::new() }))),
                    make_temp_dir: None,
                    preflight: Some(Arc::new(|| Ok(Vec::new()))),
                },
                config: Some(settings()),
                ..MutationTestingDeps::default()
            });
        env
    }

    /// Stands in for `claude`: tells the planning run from the explanation
    /// run by the schema it was handed, records what each was asked and with
    /// which flags, and holds the planning run while `GATED` exists.
    fn fake_claude(&self) -> String {
        let (bin, log) = (self.bin.display(), self.log_dir.display());
        let body = [
            format!("mkdir -p \"{log}\""),
            "case \"$*\" in".into(),
            "  *testCommands*) role=plan ;;".into(),
            "  *) role=explain ;;".into(),
            "esac".into(),
            format!("pwd > \"{log}/$role.cwd\""),
            format!("cat > \"{log}/$role.prompt\""),
            format!("printf '%s\\n' \"$@\" > \"{log}/$role.args\""),
            format!(
                "if [ \"$role\" = plan ] && [ -f \"{bin}/GATED\" ]; then while [ ! -f \"{bin}/RELEASE\" ]; do sleep 0.05; done; fi"
            ),
            format!("cat \"{bin}/$role.jsonl\""),
        ]
        .join("\n");
        std::fs::write(self.bin.join("claude.sh"), format!("{body}\n")).unwrap();
        let path = self.bin.join("claude");
        std::os::unix::fs::symlink(&*DISPATCHER, &path).unwrap();
        path.to_string_lossy().into_owned()
    }

    fn write_answers(&self, plan: &Value, explanation: &Value) {
        let init = json!({ "type": "system", "subtype": "init", "model": "m" });
        std::fs::write(
            self.bin.join("plan.jsonl"),
            format!("{init}\n{}\n", result_line(plan, 0.01)),
        )
        .unwrap();
        std::fs::write(
            self.bin.join("explain.jsonl"),
            format!("{init}\n{}\n", result_line(explanation, 0.02)),
        )
        .unwrap();
    }

    fn mutation_deps(&mut self) -> &mut MutationTestingDeps {
        &mut self.api.state.review_workspaces.mutation.deps
    }

    fn root(&self) -> &Path {
        self.root.path()
    }

    async fn call(&self, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        self.api
            .call(method, &format!("/api/review-workspaces{path}"), body)
            .await
    }

    /// An SSE stream's events, read to its end.
    async fn stream(&self, path: &str) -> Vec<Value> {
        let request = Request::builder()
            .method("GET")
            .uri(format!("/api/sidecar/api/review-workspaces{path}"))
            .header("host", "localhost")
            .header("authorization", format!("Bearer {}", self.api.token))
            .body(Body::empty())
            .unwrap();
        let response = yarvis_server::app(self.api.state.clone())
            .oneshot(request)
            .await
            .unwrap();
        let bytes = tokio::time::timeout(Duration::from_secs(60), response.into_body().collect())
            .await
            .expect("the stream ends")
            .unwrap()
            .to_bytes();
        String::from_utf8_lossy(&bytes)
            .lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .map(|data| serde_json::from_str::<Value>(data.trim()).unwrap())
            .filter(|event| event["type"] != "ping")
            .collect()
    }

    async fn wait_for_progress(&self, ws: &str, pr: &str) -> Vec<Value> {
        self.stream(&format!("/{ws}/prs/{pr}/progress")).await
    }

    async fn pr_row(&self, pr: &str) -> (Option<String>, String, String) {
        sqlx::query_as(
            "SELECT head_sha, worktree_status, worktree_path FROM review_workspace_prs WHERE id = $1::uuid",
        )
        .bind(pr)
        .fetch_one(self.api.db())
        .await
        .unwrap()
    }

    /// A workspace holding the PR, cloned and checked out.
    async fn ready_pr(&self) -> ReadyPr {
        let (status, ws) = self
            .call(
                "POST",
                "",
                Some(json!({
                    "name": "Review",
                    "refs": [{ "provider": "github", "owner": "o", "repo": "r", "number": 1 }],
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{ws}");
        let ws_id = ws["id"].as_str().unwrap().to_string();
        let pr = ws["prs"][0]["id"].as_str().unwrap().to_string();
        self.wait_for_progress(&ws_id, &pr).await;
        let (head_sha, worktree_status, _) = self.pr_row(&pr).await;
        assert_eq!(worktree_status, "ready");
        ReadyPr {
            base: format!("/{ws_id}/prs/{pr}"),
            ws: ws_id,
            pr,
            head_sha: head_sha.unwrap(),
        }
    }

    fn set_setup_script(&self, script: Option<&str>) {
        *self.setup_script.lock().unwrap() = script.map(str::to_string);
    }

    /// Grants setup consent for the current head and waits for the script, if any.
    async fn consent(&self, p: &ReadyPr) {
        let (head_sha, _, _) = self.pr_row(&p.pr).await;
        let script = self.setup_script.lock().unwrap().clone();
        let (status, body) = self
            .call(
                "POST",
                &format!("{}/setup", p.base),
                Some(json!({ "grant": true, "script": script, "headSha": head_sha })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        if script.is_some() {
            self.wait_for_progress(&p.ws, &p.pr).await;
        }
    }

    async fn pass_row(&self, id: &str) -> Value {
        let (row,): (Value,) =
            sqlx::query_as("SELECT to_jsonb(r) FROM mutation_runs r WHERE id = $1::uuid")
                .bind(id)
                .fetch_one(self.api.db())
                .await
                .unwrap();
        row
    }

    async fn pass_count(&self) -> i64 {
        let (n,): (i64,) = sqlx::query_as("SELECT count(*) FROM mutation_runs")
            .fetch_one(self.api.db())
            .await
            .unwrap();
        n
    }

    async fn until<F, Fut>(&self, what: &str, mut check: F)
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = bool>,
    {
        for _ in 0..400 {
            if check().await {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("timed out waiting for {what}");
    }

    /// Mutant copies currently in the workspace's folder.
    fn copies_in(&self, ws: &str) -> Vec<String> {
        std::fs::read_dir(self.root().join(".review").join(ws))
            .unwrap()
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .filter(|name| name.contains("-mutants-"))
            .collect()
    }

    async fn finished(&self, run_id: &str) -> Value {
        self.until("the pass to finish", || async {
            self.pass_row(run_id).await["status"] != "running"
        })
        .await;
        let id = Uuid::parse_str(run_id).unwrap();
        let mutation = &self.api.state.review_workspaces.mutation;
        self.until("the copy to be released", || async {
            !mutation.copies_in_use().contains(&id)
        })
        .await;
        self.pass_row(run_id).await
    }

    async fn start(&self, base: &str, head_sha: &str, extra: Value) -> (StatusCode, Value) {
        let mut body = json!({ "headSha": head_sha });
        for (k, v) in extra.as_object().unwrap() {
            body[k] = v.clone();
        }
        self.call("POST", &format!("{base}/mutation-testing"), Some(body))
            .await
    }

    fn log(&self, name: &str) -> String {
        std::fs::read_to_string(self.log_dir.join(name)).unwrap()
    }

    fn release(&self) {
        std::fs::write(self.bin.join("RELEASE"), "").unwrap();
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        // Let a gated fake or refresh a failed test left waiting finish.
        if let Some(gate) = self.load_gate.lock().unwrap().take() {
            gate.open();
        }
        let _ = std::fs::write(self.bin.join("RELEASE"), "");
    }
}

fn run_id(body: &Value) -> String {
    body["runId"].as_str().expect("a run id").to_string()
}

// ---------------------------------------------------------------------------
// When a pass may start
// ---------------------------------------------------------------------------

mod when_a_pass_may_start {
    use super::*;

    #[tokio::test]
    async fn refuses_until_setup_consent_is_granted_for_the_current_head_and_setup_succeeded() {
        let env = Env::new().await;
        let p = env.ready_pr().await;
        let (status, body) = env.start(&p.base, &p.head_sha, json!({})).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(
            body["error"].as_str().unwrap().contains("consent"),
            "{body}"
        );

        env.set_setup_script(Some("exit 1"));
        env.consent(&p).await;
        let (status, body) = env.start(&p.base, &p.head_sha, json!({})).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(
            body["error"].as_str().unwrap().contains("setup failed"),
            "{body}"
        );

        // A push picked up by a refresh moves the head; the old consent doesn't carry over.
        env.set_setup_script(Some("true"));
        env.consent(&p).await;
        env.remote.push_to_pr("src/a.ts", "export const a = 5;\n");
        env.call("POST", &format!("{}/refresh", p.base), None).await;
        env.wait_for_progress(&p.ws, &p.pr).await;
        let (moved, _, _) = env.pr_row(&p.pr).await;
        let moved = moved.unwrap();
        assert_ne!(moved, p.head_sha);
        let (status, body) = env.start(&p.base, &moved, json!({})).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(
            body["error"].as_str().unwrap().contains("earlier commit"),
            "{body}"
        );
        assert_eq!(env.pass_count().await, 0);
        assert!(env.copies_in(&p.ws).is_empty());
    }

    #[tokio::test]
    async fn needs_the_tests_confirmed_when_there_is_no_setup_script() {
        let env = Env::new().await;
        env.set_setup_script(None);
        let p = env.ready_pr().await;
        env.consent(&p).await;
        let (_, state) = env
            .call("GET", &format!("{}/mutation-testing", p.base), None)
            .await;
        assert_eq!(state["blocked"]["needsTestConfirmation"], true);
        assert_eq!(
            env.start(&p.base, &p.head_sha, json!({})).await.0,
            StatusCode::CONFLICT
        );
        let (status, body) = env
            .start(&p.base, &p.head_sha, json!({ "confirmRunTests": true }))
            .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        env.finished(&run_id(&body)).await;
    }

    #[tokio::test]
    async fn refuses_a_head_the_pr_has_moved_on_from_and_a_malformed_one() {
        let env = Env::new().await;
        let p = env.ready_pr().await;
        env.consent(&p).await;
        assert_eq!(
            env.start(&p.base, &"b".repeat(40), json!({})).await.0,
            StatusCode::CONFLICT
        );
        assert_eq!(
            env.start(&p.base, "HEAD", json!({})).await.0,
            StatusCode::BAD_REQUEST
        );
    }

    #[tokio::test]
    async fn refuses_while_a_refresh_is_moving_the_checkout() {
        let env = Env::new().await;
        let p = env.ready_pr().await;
        env.consent(&p).await;
        let gate = Gate::new();
        *env.load_gate.lock().unwrap() = Some(gate.clone());
        assert_eq!(
            env.call("POST", &format!("{}/refresh", p.base), None)
                .await
                .0,
            StatusCode::ACCEPTED
        );
        let (status, body) = env.start(&p.base, &p.head_sha, json!({})).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(
            body["error"].as_str().unwrap().contains("being updated"),
            "{body}"
        );
        gate.open();
        env.wait_for_progress(&p.ws, &p.pr).await;
        assert!(env.copies_in(&p.ws).is_empty());
    }

    #[tokio::test]
    async fn refuses_in_an_archived_workspace() {
        let env = Env::new().await;
        let p = env.ready_pr().await;
        env.consent(&p).await;
        assert_eq!(
            env.call("POST", &format!("/{}/archive", p.ws), None)
                .await
                .0,
            StatusCode::ACCEPTED
        );
        assert_eq!(
            env.start(&p.base, &p.head_sha, json!({})).await.0,
            StatusCode::CONFLICT
        );
        assert_eq!(env.pass_count().await, 0);
    }

    #[tokio::test]
    async fn answers_404_for_a_pr_that_isnt_in_the_workspace() {
        let env = Env::new().await;
        let p = env.ready_pr().await;
        let (status, _) = env
            .call(
                "GET",
                &format!(
                    "/{}/prs/00000000-0000-4000-8000-000000000000/mutation-testing",
                    p.ws
                ),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
}

// ---------------------------------------------------------------------------
// A pass
// ---------------------------------------------------------------------------

mod a_pass {
    use super::*;

    #[tokio::test]
    async fn plans_runs_the_mutants_itself_explains_the_survivors_and_removes_the_copy() {
        let env = Env::new().await;
        let p = env.ready_pr().await;
        env.consent(&p).await;
        let (_, _, worktree) = env.pr_row(&p.pr).await;
        let worktree = PathBuf::from(worktree);
        let original = std::fs::read_to_string(worktree.join("src/a.ts")).unwrap();

        let (status, body) = env.start(&p.base, &p.head_sha, json!({})).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        let id = run_id(&body);
        let row = env.finished(&id).await;

        assert_eq!(row["status"], "succeeded", "{row}");
        assert_eq!(row["phase"], "done");
        assert_eq!(row["head_sha"], p.head_sha);
        assert_eq!(row["error"], Value::Null);
        assert_eq!(row["plan"], plan());
        let execution = &row["execution"];
        assert_eq!(execution["baselines"][0]["passed"], true);
        assert_eq!(execution["baselines"][0]["testCount"], 2);
        let pairs = |list: &Value| -> Vec<(String, String)> {
            list.as_array()
                .unwrap()
                .iter()
                .map(|m| {
                    (
                        m["id"].as_str().unwrap().to_string(),
                        m["outcome"].as_str().unwrap().to_string(),
                    )
                })
                .collect()
        };
        assert_eq!(
            pairs(&execution["positiveControls"]),
            [("control-unit".to_string(), "killed".to_string())]
        );
        assert_eq!(
            pairs(&execution["mutants"]),
            [
                ("m1".to_string(), "survived".to_string()),
                ("m2".to_string(), "killed".to_string())
            ]
        );
        // Two valid mutants are too few for a verdict, whatever the rate.
        let summary = &row["summary"];
        assert_eq!(
            (
                &summary["killed"],
                &summary["survived"],
                &summary["valid"],
                &summary["killRate"],
                &summary["verdict"]
            ),
            (
                &json!(1),
                &json!(1),
                &json!(2),
                &json!(0.5),
                &json!("inconclusive")
            )
        );
        let mut finding = findings()["findings"][0].clone();
        finding["path"] = json!("src/a.ts");
        finding["line"] = json!(1);
        assert_eq!(row["findings"], json!([finding]));
        assert!((row["cost_usd"].as_f64().unwrap() - 0.03).abs() < 1e-9);

        // Both Claude Code runs are agent runs of their own, read-only, in the copy.
        let runs: Vec<(Uuid, String)> =
            sqlx::query_as("SELECT id, kind FROM agent_runs ORDER BY kind")
                .fetch_all(env.api.db())
                .await
                .unwrap();
        let kinds: Vec<_> = runs.iter().map(|r| r.1.as_str()).collect();
        assert_eq!(kinds, ["mutation-explain", "mutation-plan"]);
        let mut ids: Vec<String> = runs.iter().map(|r| r.0.to_string()).collect();
        ids.sort();
        let mut recorded = vec![
            row["plan_run_id"].as_str().unwrap().to_string(),
            row["explain_run_id"].as_str().unwrap().to_string(),
        ];
        recorded.sort();
        assert_eq!(recorded, ids);
        let cwd = PathBuf::from(env.log("plan.cwd").trim());
        assert_eq!(
            std::fs::canonicalize(cwd.parent().unwrap()).unwrap(),
            std::fs::canonicalize(worktree.parent().unwrap()).unwrap()
        );
        assert!(cwd.to_string_lossy().ends_with(&format!("-mutants-{id}")));
        for role in ["plan", "explain"] {
            let args: Vec<String> = env
                .log(&format!("{role}.args"))
                .lines()
                .map(str::to_string)
                .collect();
            let at = |flag: &str| args.iter().position(|a| a == flag).unwrap();
            assert_eq!(
                &args[at("--allowedTools") + 1..at("--disallowedTools")],
                ["Read(./**)", "Grep(./**)", "Glob(./**)"],
                "{role}: {args:?}"
            );
            assert!(args.iter().any(|a| a == "Bash"));
            assert!(args.iter().any(|a| a == "Edit"));
            // The budget only warns, so nothing caps the run's spend.
            assert!(!args.iter().any(|a| a == "--max-budget-usd"));
        }
        let plan_args: Vec<String> = env.log("plan.args").lines().map(str::to_string).collect();
        let model_at = plan_args.iter().position(|a| a == "--model").unwrap();
        assert_eq!(plan_args[model_at + 1], "haiku");

        // The planner sees the changed files fenced, and the cap.
        let prompt = env.log("plan.prompt");
        assert!(prompt.contains("at most 5 mutants"));
        let fence = regex::Regex::new(
            r"<changed-files-([0-9a-f]{12})>\n((?s).*)\n</changed-files-([0-9a-f]{12})>",
        )
        .unwrap();
        let fenced = fence.captures(&prompt).expect("a fence")[2].to_string();
        assert!(
            fenced
                .lines()
                .any(|l| l == "src/a.ts (modified, +2 -1, changed lines 1-2)"),
            "{fenced}"
        );
        // The explainer sees only the survivor.
        let explain_prompt = env.log("explain.prompt");
        assert!(explain_prompt.contains("Mutant m1"));
        assert!(!explain_prompt.contains("Mutant m2"));

        // The tests ran in the copy, and neither it nor the checkout kept a mutant.
        let calls = env.runner.lock().unwrap().calls.clone();
        assert!(
            calls
                .iter()
                .all(|c| c.cwd.to_string_lossy().ends_with(&format!("-mutants-{id}")))
        );
        assert_eq!(
            std::fs::read_to_string(worktree.join("src/a.ts")).unwrap(),
            original
        );
        assert!(env.copies_in(&p.ws).is_empty());

        let (_, state) = env
            .call("GET", &format!("{}/mutation-testing", p.base), None)
            .await;
        assert_eq!(state["run"]["id"], id);
        assert_eq!(state["run"]["isCurrentHead"], true);
        assert_eq!(state["run"]["live"], false);
        assert_eq!(state["blocked"], Value::Null);
        assert!(
            state["sandboxNotes"]
                .as_str()
                .unwrap()
                .contains("second line of defence")
        );
    }

    #[tokio::test]
    async fn wont_run_a_build_or_a_linter() {
        let env = Env::new().await;
        let mut building = plan();
        building["testCommands"][0]["argv"] = json!(["cargo", "build"]);
        env.write_answers(&building, &findings());
        let p = env.ready_pr().await;
        env.consent(&p).await;
        let (_, body) = env.start(&p.base, &p.head_sha, json!({})).await;
        let row = env.finished(&run_id(&body)).await;
        let problem = row["execution"]["baselines"][0]["problem"].to_string();
        assert!(problem.contains("is not an allowed test runner"), "{row}");
        assert!(env.runner.lock().unwrap().calls.is_empty());
    }

    #[tokio::test]
    async fn skips_the_explanation_when_nothing_survives() {
        let env = Env::new().await;
        let mut only_m2 = plan();
        only_m2["mutants"] = json!([plan()["mutants"][1]]);
        env.write_answers(&only_m2, &findings());
        let p = env.ready_pr().await;
        env.consent(&p).await;
        let (_, body) = env.start(&p.base, &p.head_sha, json!({})).await;
        let row = env.finished(&run_id(&body)).await;
        assert_eq!(row["status"], "succeeded");
        assert_eq!(row["explain_run_id"], Value::Null);
        assert_eq!(row["findings"], json!([]));
        assert!(!env.log_dir.join("explain.args").exists());
    }

    #[tokio::test]
    async fn answers_with_the_pass_already_going_and_streams_its_progress() {
        let env = Env::new().await;
        let p = env.ready_pr().await;
        env.consent(&p).await;
        std::fs::write(env.bin.join("GATED"), "").unwrap();

        let (status, first) = env.start(&p.base, &p.head_sha, json!({})).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        let (status, again) = env.start(&p.base, &p.head_sha, json!({})).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(again, json!({ "runId": first["runId"], "existing": true }));
        env.until("planning to start", || async {
            env.log_dir.join("plan.args").exists()
        })
        .await;

        let path = format!("{}/mutation-testing/progress", p.base);
        let (events, ()) = tokio::join!(env.stream(&path), async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            env.release();
        });
        let types: Vec<String> = events
            .iter()
            .map(|e| {
                if e["type"] == "phase" {
                    format!("phase:{}", e["phase"].as_str().unwrap())
                } else {
                    e["type"].as_str().unwrap().to_string()
                }
            })
            .collect();
        assert!(types.contains(&"phase:planning".to_string()), "{types:?}");
        assert!(types.contains(&"baseline".to_string()), "{types:?}");
        assert_eq!(
            types.iter().filter(|t| *t == "mutant").count(),
            3,
            "{types:?}"
        );
        assert_eq!(types.last().map(String::as_str), Some("done"));
        env.finished(&run_id(&first)).await;
    }

    #[tokio::test]
    async fn keeps_the_results_so_far_when_cancelled_and_removes_the_copy() {
        let env = Env::new().await;
        let p = env.ready_pr().await;
        env.consent(&p).await;
        env.runner.lock().unwrap().block_on = Some("b = 4".into());
        let (_, body) = env.start(&p.base, &p.head_sha, json!({})).await;
        let id = run_id(&body);
        env.until("the first mutant's result", || async {
            env.pass_row(&id).await["execution"]["mutants"]
                .as_array()
                .is_some_and(|m| m.len() == 1)
        })
        .await;
        env.until("the second mutant to start", || async {
            env.runner.lock().unwrap().calls.len() == 4
        })
        .await;

        let (status, _) = env
            .call("POST", &format!("{}/mutation-testing/cancel", p.base), None)
            .await;
        assert_eq!(status, StatusCode::ACCEPTED);
        let row = env.finished(&id).await;
        assert_eq!(row["status"], "cancelled");
        let ids: Vec<_> = row["execution"]["mutants"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].clone())
            .collect();
        assert_eq!(ids, [json!("m1")]);
        let notes: Vec<String> = row["summary"]["notes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n.as_str().unwrap().to_string())
            .collect();
        assert!(notes.join(" ").contains("partial results"), "{notes:?}");
        assert!(env.copies_in(&p.ws).is_empty());
        assert_eq!(
            env.call("POST", &format!("{}/mutation-testing/cancel", p.base), None)
                .await
                .0,
            StatusCode::CONFLICT
        );
    }

    #[tokio::test]
    async fn answers_before_copying_and_can_be_cancelled_while_copying() {
        let mut env = Env::new().await;
        let p = env.ready_pr().await;
        env.consent(&p).await;
        let copying = Gate::new();
        env.mutation_deps().copy.cp = Some(Arc::new({
            let copying = copying.clone();
            move |args| {
                let copying = copying.clone();
                Box::pin(async move {
                    std::fs::create_dir(args.last().unwrap()).unwrap();
                    copying.open();
                    std::future::pending().await
                })
            }
        }));

        let started = tokio::time::timeout(
            Duration::from_secs(10),
            env.start(&p.base, &p.head_sha, json!({})),
        );
        let (status, body) = started.await.expect("an answer before the copy is made");
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        copying.wait().await;
        assert_eq!(env.copies_in(&p.ws).len(), 1);
        // Nothing may move the checkout while it is copied.
        let (status, _) = env.call("POST", &format!("{}/refresh", p.base), None).await;
        assert_eq!(status, StatusCode::CONFLICT);
        let (status, _) = env
            .call("POST", &format!("{}/mutation-testing/cancel", p.base), None)
            .await;
        assert_eq!(status, StatusCode::ACCEPTED);
        let row = env.finished(&run_id(&body)).await;
        assert_eq!(row["status"], "cancelled");
        assert_eq!(row["error"], Value::Null);
        assert!(env.copies_in(&p.ws).is_empty());

        // The PR is free again.
        env.mutation_deps().copy.cp = None;
        let (status, body) = env.start(&p.base, &p.head_sha, json!({})).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        let row = env.finished(&run_id(&body)).await;
        assert_eq!(row["status"], "succeeded", "{row}");
    }

    #[tokio::test]
    async fn records_a_failed_copy_and_frees_the_pr_when_the_client_leaves() {
        let mut env = Env::new().await;
        let p = env.ready_pr().await;
        env.consent(&p).await;
        let copying = Gate::new();
        let gate = Gate::new();
        env.mutation_deps().copy.cp = Some(Arc::new({
            let (copying, gate) = (copying.clone(), gate.clone());
            move |_| {
                let (copying, gate) = (copying.clone(), gate.clone());
                Box::pin(async move {
                    copying.open();
                    gate.wait().await;
                    Err("disk full".into())
                })
            }
        }));

        // Dropped as soon as the copy is under way, as a closed connection drops it.
        tokio::select! {
            biased;
            () = copying.wait() => {}
            () = async {
                let (status, body) = env.start(&p.base, &p.head_sha, json!({})).await;
                assert_eq!(status, StatusCode::ACCEPTED, "{body}");
                std::future::pending().await
            } => {}
        }
        gate.open();

        let (id,): (Uuid,) = sqlx::query_as("SELECT id FROM mutation_runs")
            .fetch_one(env.api.db())
            .await
            .unwrap();
        let row = env.finished(&id.to_string()).await;
        assert_eq!(row["status"], "failed");
        assert!(
            row["error"].as_str().unwrap().contains("disk full"),
            "{row}"
        );

        env.mutation_deps().copy.cp = None;
        let (status, body) = env.start(&p.base, &p.head_sha, json!({})).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        let row = env.finished(&run_id(&body)).await;
        assert_eq!(row["status"], "succeeded", "{row}");
    }

    #[tokio::test]
    async fn finishes_the_pass_when_the_client_leaves_before_it_is_recorded() {
        let env = Env::new().await;
        let p = env.ready_pr().await;
        env.consent(&p).await;
        let progress = &env.api.state.review_workspaces.progress;
        tokio::select! {
            biased;
            () = async {
                while !progress.is_running(&p.pr) {
                    tokio::task::yield_now().await;
                }
            } => {}
            (status, body) = env.start(&p.base, &p.head_sha, json!({})) => {
                panic!("answered before the request was dropped: {status} {body}")
            }
        }

        env.until("the pass to be recorded", || async {
            env.pass_count().await == 1
        })
        .await;
        let (id,): (Uuid,) = sqlx::query_as("SELECT id FROM mutation_runs")
            .fetch_one(env.api.db())
            .await
            .unwrap();
        let row = env.finished(&id.to_string()).await;
        assert_eq!(row["status"], "succeeded", "{row}");
    }

    #[tokio::test]
    async fn frees_the_pr_when_the_pass_cant_be_prepared() {
        let env = Env::new().await;
        let p = env.ready_pr().await;
        env.consent(&p).await;
        let set_merge_base = async |sha: Option<String>| {
            let (old,): (Option<String>,) = sqlx::query_as(
                "UPDATE review_workspace_prs r SET merge_base_sha = $2 \
                 FROM review_workspace_prs o WHERE r.id = $1::uuid AND o.id = r.id \
                 RETURNING o.merge_base_sha",
            )
            .bind(&p.pr)
            .bind(sha)
            .fetch_one(env.api.db())
            .await
            .unwrap();
            old
        };
        let merge_base = set_merge_base(None).await;
        let (status, body) = env.start(&p.base, &p.head_sha, json!({})).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(env.pass_count().await, 0);

        set_merge_base(merge_base).await;
        let (status, body) = env.start(&p.base, &p.head_sha, json!({})).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        env.finished(&run_id(&body)).await;
    }

    #[tokio::test]
    async fn fails_the_pass_and_ends_its_processes_when_running_the_tests_panics() {
        let mut env = Env::new().await;
        let p = env.ready_pr().await;
        env.consent(&p).await;
        let panicked = Arc::new(Mutex::new(false));
        let killed_after = Arc::new(Mutex::new(false));
        let exec = &mut env.mutation_deps().exec;
        exec.runner = Some(Arc::new({
            let panicked = panicked.clone();
            move |_| {
                *panicked.lock().unwrap() = true;
                Box::pin(async { panic!("a fake runner's panic") })
            }
        }));
        exec.kill_strays = Some(Arc::new({
            let killed_after = killed_after.clone();
            move |_, _| {
                if *panicked.lock().unwrap() {
                    *killed_after.lock().unwrap() = true;
                }
                Box::pin(async { Vec::new() })
            }
        }));
        let (_, body) = env.start(&p.base, &p.head_sha, json!({})).await;
        let row = env.finished(&run_id(&body)).await;
        assert_eq!(row["status"], "failed");
        assert!(
            row["error"]
                .as_str()
                .unwrap()
                .contains("Yarvis hit an error"),
            "{row}"
        );
        assert!(*killed_after.lock().unwrap());
        assert!(env.copies_in(&p.ws).is_empty());
    }

    #[tokio::test]
    async fn fails_the_pass_when_a_step_outside_the_tests_panics() {
        let mut env = Env::new().await;
        let p = env.ready_pr().await;
        env.consent(&p).await;
        env.mutation_deps().exec.make_temp_dir = Some(Arc::new(|| panic!("a fake panic")));
        let (_, body) = env.start(&p.base, &p.head_sha, json!({})).await;
        let row = env.finished(&run_id(&body)).await;
        assert_eq!(row["status"], "failed");
        assert!(env.copies_in(&p.ws).is_empty());
    }

    #[tokio::test]
    async fn fails_on_a_plan_that_doesnt_match_the_schema_and_removes_the_copy() {
        let env = Env::new().await;
        env.write_answers(&json!({ "mutants": "lots" }), &findings());
        let p = env.ready_pr().await;
        env.consent(&p).await;
        let (_, body) = env.start(&p.base, &p.head_sha, json!({})).await;
        let row = env.finished(&run_id(&body)).await;
        assert_eq!(row["status"], "failed");
        assert!(
            row["error"].as_str().unwrap().contains("planning failed"),
            "{row}"
        );
        assert_eq!(row["execution"], Value::Null);
        assert!(env.runner.lock().unwrap().calls.is_empty());
        assert!(env.copies_in(&p.ws).is_empty());
    }

    /// A program that can't start is a recorded agent run that failed, and the
    /// pass fails with its reason.
    #[tokio::test]
    async fn fails_leaving_no_copy_when_the_planning_run_cant_start() {
        let mut env = Env::new().await;
        let p = env.ready_pr().await;
        env.consent(&p).await;
        let missing = env.bin.join("no-such-claude");
        env.mutation_deps().run.program = Some(missing.to_string_lossy().into_owned());
        let (_, body) = env.start(&p.base, &p.head_sha, json!({})).await;
        let row = env.finished(&run_id(&body)).await;
        assert_eq!(row["status"], "failed");
        assert!(
            row["error"]
                .as_str()
                .unwrap()
                .contains("could not start Claude Code"),
            "{row}"
        );
        assert!(env.copies_in(&p.ws).is_empty());
        assert!(
            env.api
                .state
                .review_workspaces
                .mutation
                .copies_in_use()
                .is_empty()
        );
        // The PR is free for the next sync.
        assert_eq!(
            env.call("POST", &format!("{}/refresh", p.base), None)
                .await
                .0,
            StatusCode::ACCEPTED
        );
        env.wait_for_progress(&p.ws, &p.pr).await;
    }

    #[tokio::test]
    async fn fails_the_pass_and_still_removes_the_copy_when_the_tests_swap_a_file_for_a_link() {
        let env = Env::new().await;
        let p = env.ready_pr().await;
        env.consent(&p).await;
        let target = env.bin.join("outside-target.ts");
        std::fs::write(&target, "outside\n").unwrap();
        env.runner.lock().unwrap().swap_on_mutant = Some(target.clone());
        let (_, body) = env.start(&p.base, &p.head_sha, json!({})).await;
        let row = env.finished(&run_id(&body)).await;
        assert_eq!(row["status"], "failed");
        let error = row["error"].as_str().unwrap();
        assert!(
            regex::Regex::new(r"could not restore .*src/a\.ts after a mutant")
                .unwrap()
                .is_match(error),
            "{error}"
        );
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "outside\n");
        assert!(env.copies_in(&p.ws).is_empty());
    }

    #[tokio::test]
    async fn marks_this_instances_interrupted_passes_failed_at_startup_and_no_one_elses() {
        let env = Env::new().await;
        let p = env.ready_pr().await;
        let before = chrono::Utc::now() - chrono::Duration::seconds(60);
        let later = chrono::Utc::now() + chrono::Duration::seconds(60);
        for (instance, started_at) in [("test", before), ("other", before), ("test", later)] {
            sqlx::query(
                "INSERT INTO mutation_runs (workspace_id, pr_id, ref_key, head_sha, status, instance, started_at) \
                 VALUES ($1::uuid, $2::uuid, 'gh:o/r/1', $3, 'running', $4, $5)",
            )
            .bind(&p.ws)
            .bind(&p.pr)
            .bind(&p.head_sha)
            .bind(instance)
            .bind(started_at)
            .execute(env.api.db())
            .await
            .unwrap();
        }
        assert_eq!(
            fail_interrupted_mutation_runs(env.api.db(), "test", chrono::Utc::now())
                .await
                .unwrap(),
            1
        );
        let mut rows: Vec<(String, String, Option<String>)> =
            sqlx::query_as("SELECT instance, status, error FROM mutation_runs")
                .fetch_all(env.api.db())
                .await
                .unwrap();
        rows.sort();
        let pairs: Vec<_> = rows
            .iter()
            .map(|(i, s, _)| (i.as_str(), s.as_str()))
            .collect();
        assert_eq!(
            pairs,
            [
                ("other", "running"),
                ("test", "failed"),
                ("test", "running")
            ]
        );
        let failed = rows.iter().find(|r| r.1 == "failed").unwrap();
        assert!(failed.2.as_deref().unwrap().contains("interrupted"));
    }

    #[tokio::test]
    async fn reports_the_latest_pass_as_stale_after_a_push() {
        let env = Env::new().await;
        let p = env.ready_pr().await;
        env.consent(&p).await;
        let (_, body) = env.start(&p.base, &p.head_sha, json!({})).await;
        env.finished(&run_id(&body)).await;
        env.remote.push_to_pr("src/a.ts", "export const a = 9;\n");
        env.call("POST", &format!("{}/refresh", p.base), None).await;
        env.wait_for_progress(&p.ws, &p.pr).await;
        let (_, state) = env
            .call("GET", &format!("{}/mutation-testing", p.base), None)
            .await;
        assert_eq!(state["run"]["headSha"], p.head_sha);
        assert_eq!(state["run"]["isCurrentHead"], false);
        assert!(
            state["blocked"]["reason"]
                .as_str()
                .unwrap()
                .contains("earlier commit")
        );
    }
}

// ---------------------------------------------------------------------------
// Sweeping leftover copies (from mutantCopy.test.ts)
// ---------------------------------------------------------------------------

mod sweeping_leftover_copies {
    use super::*;

    #[tokio::test]
    async fn removes_copies_whose_run_is_over_or_never_existed_and_keeps_the_rest() {
        let env = Env::new().await;
        let p = env.ready_pr().await;
        let (_, _, worktree) = env.pr_row(&p.pr).await;
        let pr = CopiedPr {
            workspace_id: Uuid::parse_str(&p.ws).unwrap(),
            worktree_path: PathBuf::from(&worktree),
        };
        let id = |n: u128| Uuid::from_u128(n);
        let finished = id(0x33333333_3333_4333_8333_333333333333);
        let succeeded = id(0x88888888_8888_4888_8888_888888888888);
        let cancelled = id(0x99999999_9999_4999_8999_999999999999);
        let running = id(0x44444444_4444_4444_8444_444444444444);
        let old_orphan = id(0x55555555_5555_4555_8555_555555555555);
        let young_orphan = id(0x66666666_6666_4666_8666_666666666666);
        let in_use = id(0x77777777_7777_4777_8777_777777777777);
        let all = [
            finished,
            succeeded,
            cancelled,
            running,
            old_orphan,
            young_orphan,
            in_use,
        ];
        for copy in all {
            std::fs::create_dir(mutant_copy_path(env.root(), &pr, copy)).unwrap();
        }
        let two_hours_ago = SystemTime::now() - Duration::from_secs(2 * 60 * 60);
        std::fs::File::open(mutant_copy_path(env.root(), &pr, old_orphan))
            .unwrap()
            .set_modified(two_hours_ago)
            .unwrap();
        for (copy, status) in [
            (finished, "failed"),
            (succeeded, "succeeded"),
            (cancelled, "cancelled"),
            (running, "running"),
        ] {
            sqlx::query(
                "INSERT INTO mutation_runs (id, workspace_id, pr_id, ref_key, head_sha, status, instance) \
                 VALUES ($1, $2::uuid, $3::uuid, 'gh:o/r/1', $4, $5, 'test')",
            )
            .bind(copy)
            .bind(&p.ws)
            .bind(&p.pr)
            .bind("a".repeat(40))
            .bind(status)
            .execute(env.api.db())
            .await
            .unwrap();
        }

        let removed = sweep_mutant_copies(
            env.api.db(),
            env.root(),
            &HashSet::from([in_use]),
            SystemTime::now(),
        )
        .await
        .unwrap();
        assert_eq!(removed, 4);
        for gone in [finished, succeeded, cancelled, old_orphan] {
            assert!(!mutant_copy_path(env.root(), &pr, gone).exists(), "{gone}");
        }
        for kept in [running, young_orphan, in_use] {
            assert!(mutant_copy_path(env.root(), &pr, kept).exists(), "{kept}");
        }
        assert!(Path::new(&worktree).exists());
    }

    #[tokio::test]
    async fn does_nothing_when_there_is_no_review_folder() {
        let env = Env::new().await;
        assert_eq!(
            sweep_mutant_copies(
                env.api.db(),
                &env.root().join("nowhere"),
                &HashSet::new(),
                SystemTime::now()
            )
            .await
            .unwrap(),
            0
        );
    }
}

// ---------------------------------------------------------------------------
// Settings (from mutationConfig.test.ts)
// ---------------------------------------------------------------------------

mod mutation_testing_settings {
    use super::*;

    const CONFIG: &str = "/api/mutation-testing-config";

    fn defaults() -> Value {
        json!(MutationTestingConfig::default())
    }

    fn with(mut base: Value, fields: Value) -> Value {
        for (k, v) in fields.as_object().unwrap() {
            base[k] = v.clone();
        }
        base
    }

    async fn patch(api: &Api, body: Value) -> (StatusCode, Value) {
        api.call("PATCH", CONFIG, Some(body)).await
    }

    #[tokio::test]
    async fn starts_from_the_defaults() {
        let api = Api::new().await;
        assert_eq!(api.get(CONFIG).await, (StatusCode::OK, defaults()));
    }

    #[tokio::test]
    async fn saves_one_field_at_a_time_leaving_the_others_and_the_rest_of_the_file() {
        let api = Api::new().await;
        let file = api.state.settings.path().to_path_buf();
        std::fs::write(&file, json!({ "other": 1 }).to_string()).unwrap();
        assert_eq!(
            patch(&api, json!({ "maxMutants": 5 })).await,
            (StatusCode::OK, with(defaults(), json!({ "maxMutants": 5 })))
        );
        let saved = with(
            defaults(),
            json!({
                "maxMutants": 5,
                "explanationModel": null,
                "planningBudgetUsd": 1.5,
                "testTimeoutCapSeconds": 120,
            }),
        );
        assert_eq!(
            patch(
                &api,
                json!({ "explanationModel": null, "planningBudgetUsd": 1.5, "testTimeoutCapSeconds": 120 })
            )
            .await,
            (StatusCode::OK, saved.clone())
        );
        let stored: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(stored["other"], 1);
        assert_eq!(stored["mutationTesting"], saved);
    }

    #[tokio::test]
    async fn takes_budgets_of_any_size_since_they_only_warn() {
        let api = Api::new().await;
        let (status, body) = patch(
            &api,
            json!({ "planningBudgetUsd": 100, "explanationBudgetUsd": 50 }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            (&body["planningBudgetUsd"], &body["explanationBudgetUsd"]),
            (&json!(100.0), &json!(50.0))
        );
        // 0 goes back to no budget.
        let (status, body) = patch(&api, json!({ "planningBudgetUsd": 0 })).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            (&body["planningBudgetUsd"], &body["explanationBudgetUsd"]),
            (&json!(0.0), &json!(50.0))
        );
    }

    #[tokio::test]
    async fn takes_full_model_ids_as_well_as_aliases() {
        let api = Api::new().await;
        for model in [
            "claude-opus-4-1[1m]",
            "us.anthropic.claude-sonnet-4-5-v1:0",
            "opus",
        ] {
            let (status, body) = patch(
                &api,
                json!({ "planningModel": model, "explanationModel": model }),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{model}");
            assert_eq!(
                (&body["planningModel"], &body["explanationModel"]),
                (&json!(model), &json!(model))
            );
        }
    }

    #[tokio::test]
    async fn refuses_values_outside_the_limits_unknown_keys_and_model_names_that_could_be_flags() {
        let api = Api::new().await;
        for body in [
            json!({ "maxMutants": 0 }),
            json!({ "maxMutants": 31 }),
            json!({ "maxMutants": 2.5 }),
            json!({ "planningBudgetUsd": 0.05 }),
            json!({ "explanationBudgetUsd": 0.01 }),
            json!({ "testTimeoutCapSeconds": 10 }),
            json!({ "testTimeoutCapSeconds": 7_200 }),
            json!({ "planningModel": "--dangerously-skip-permissions" }),
            json!({ "explanationModel": "son net" }),
            json!({ "model": "sonnet" }),
        ] {
            assert_eq!(
                patch(&api, body.clone()).await.0,
                StatusCode::BAD_REQUEST,
                "{body}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// A repo verification's commands (the direct `runRepoCommands` cases in
// routes.test.ts; the rest of that test drives the verification route)
// ---------------------------------------------------------------------------

mod repo_commands {
    use yarvis_server::features::review_workspaces::repo_commands::{
        CommandRequest, CommandStatus, CommandsRun, run_repo_commands,
    };

    use super::*;

    fn bun_test() -> Vec<CommandRequest> {
        vec![CommandRequest {
            argv: vec!["bun".into(), "test".into()],
            why: "tests".into(),
        }]
    }

    fn commands_run(p: &ReadyPr, head_sha: &str) -> CommandsRun {
        CommandsRun {
            id: Uuid::new_v4().to_string(),
            workspace_id: p.ws.clone(),
            pr_id: p.pr.clone(),
            head_sha: head_sha.into(),
            user_asked: true,
        }
    }

    #[tokio::test]
    async fn fails_a_command_that_exits_zero_having_run_no_tests_and_removes_the_copy() {
        let mut env = Env::new().await;
        let p = env.ready_pr().await;
        env.consent(&p).await;
        env.mutation_deps().exec.runner = Some(Arc::new(|_| {
            Box::pin(async {
                Ok(SandboxedRun {
                    exit_code: Some(0),
                    output: " 0 pass\n 0 fail\nRan 0 tests across 1 file.".into(),
                    duration_ms: 10,
                    ..SandboxedRun::default()
                })
            })
        }));
        let run = commands_run(&p, &p.head_sha);
        let results = run_repo_commands(
            &env.api.state,
            &run,
            &bun_test(),
            tokio_util::sync::CancellationToken::new(),
        )
        .await;
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].status, CommandStatus::Failed, "{results:?}");
        assert_eq!(results[0].reason.as_deref(), Some("it ran no tests"));
        assert!(env.copies_in(&p.ws).is_empty());
        assert!(
            env.api
                .state
                .review_workspaces
                .mutation
                .copies_in_use()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn runs_nothing_on_a_head_other_than_the_one_the_check_read() {
        let env = Env::new().await;
        let p = env.ready_pr().await;
        env.consent(&p).await;
        let run = commands_run(&p, &"0".repeat(40));
        let results = run_repo_commands(
            &env.api.state,
            &run,
            &bun_test(),
            tokio_util::sync::CancellationToken::new(),
        )
        .await;
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].status, CommandStatus::NotRun);
        assert_eq!(
            results[0].reason.as_deref(),
            Some("the PR has moved to a new commit since the check read it")
        );
        assert!(env.runner.lock().unwrap().calls.is_empty());
    }

    #[tokio::test]
    async fn runs_nothing_without_setup_consent() {
        let env = Env::new().await;
        let p = env.ready_pr().await;
        let run = commands_run(&p, &p.head_sha);
        let results = run_repo_commands(
            &env.api.state,
            &run,
            &bun_test(),
            tokio_util::sync::CancellationToken::new(),
        )
        .await;
        assert_eq!(results[0].status, CommandStatus::NotRun);
        assert!(
            results[0].reason.as_deref().unwrap().contains("consent"),
            "{results:?}"
        );
        assert!(env.runner.lock().unwrap().calls.is_empty());
    }

    async fn run_commands(env: &Env, p: &ReadyPr, argvs: &[&[&str]]) -> Vec<Value> {
        let requested: Vec<CommandRequest> = argvs
            .iter()
            .map(|argv| CommandRequest {
                argv: argv.iter().map(|a| a.to_string()).collect(),
                why: "AGENTS.md".into(),
            })
            .collect();
        let results = run_repo_commands(
            &env.api.state,
            &commands_run(p, &p.head_sha),
            &requested,
            tokio_util::sync::CancellationToken::new(),
        )
        .await;
        results.iter().map(|r| json!(r)).collect()
    }

    /// A runner answering every command with this exit code and output.
    fn answering(exit_code: i32, output: &'static str) -> SandboxRunner {
        Arc::new(move |_| {
            Box::pin(async move {
                Ok(SandboxedRun {
                    exit_code: Some(exit_code),
                    output: output.into(),
                    duration_ms: 10,
                    ..SandboxedRun::default()
                })
            })
        })
    }

    async fn without_setup_script() -> (Env, ReadyPr) {
        let env = Env::new().await;
        env.set_setup_script(None);
        let p = env.ready_pr().await;
        (env, p)
    }

    #[tokio::test]
    async fn runs_tests_and_checks_unasked_in_the_copy_when_there_is_no_setup_script() {
        let (env, p) = without_setup_script().await;
        let argvs: &[&[&str]] = &[&["bun", "test"], &["bun", "run", "lint"]];
        run_commands(&env, &p, argvs).await;
        let calls = env.runner.lock().unwrap().calls.clone();
        let ran: Vec<&[String]> = calls.iter().map(|c| c.argv.as_slice()).collect();
        assert_eq!(ran, argvs);
        assert!(
            calls
                .iter()
                .all(|c| c.cwd.to_string_lossy().contains("-mutants-")),
            "{calls:?}",
            calls = calls.iter().map(|c| &c.cwd).collect::<Vec<_>>()
        );
        assert!(env.copies_in(&p.ws).is_empty());
    }

    #[tokio::test]
    async fn keeps_the_session_listener_out_of_reach() {
        let (env, p) = without_setup_script().await;
        env.api.state.session_port.set(50123);
        run_commands(&env, &p, &[&["bun", "test"]]).await;
        let calls = env.runner.lock().unwrap().calls.clone();
        assert!(calls[0].sandbox.extra_blocked_ports.contains(&50123));
    }

    #[tokio::test]
    async fn runs_nothing_when_the_sandbox_check_fails() {
        let (mut env, p) = without_setup_script().await;
        env.mutation_deps().exec.check_sandbox = Some(Arc::new(|_, _, _| {
            Box::pin(async { Err(SandboxError::Unavailable("a write got out".into())) })
        }));
        let results = run_commands(&env, &p, &[&["bun", "test"]]).await;
        assert_eq!(results[0]["status"], "not-run", "{results:?}");
        assert!(
            results[0]["reason"]
                .as_str()
                .unwrap()
                .contains("a write got out")
        );
        assert!(env.runner.lock().unwrap().calls.is_empty());
    }

    #[tokio::test]
    async fn runs_nothing_without_the_sandbox_and_blocks_the_ports_in_use() {
        let (mut env, p) = without_setup_script().await;
        env.mutation_deps().exec.preflight = Some(Arc::new(|| {
            Err(SandboxError::Unavailable("sandbox-exec not found".into()))
        }));
        let results = run_commands(&env, &p, &[&["bun", "test"]]).await;
        assert_eq!(results[0]["status"], "not-run", "{results:?}");
        assert!(env.runner.lock().unwrap().calls.is_empty());

        env.mutation_deps().exec.preflight = Some(Arc::new(|| Ok(vec![51234])));
        run_commands(&env, &p, &[&["bun", "test"]]).await;
        let calls = env.runner.lock().unwrap().calls.clone();
        assert!(calls[0].sandbox.extra_blocked_ports.contains(&51234));
    }

    #[tokio::test]
    async fn runs_nothing_for_a_run_review_prep_started() {
        let (env, p) = without_setup_script().await;
        let run = CommandsRun {
            user_asked: false,
            ..commands_run(&p, &p.head_sha)
        };
        let results = run_repo_commands(
            &env.api.state,
            &run,
            &[CommandRequest {
                argv: vec!["bun".into(), "test".into()],
                why: "AGENTS.md".into(),
            }],
            tokio_util::sync::CancellationToken::new(),
        )
        .await;
        let result = json!(results[0]);
        assert_eq!(result["status"], "not-run", "{result}");
        assert!(result["reason"].as_str().unwrap().contains("review prep"));
        assert!(env.runner.lock().unwrap().calls.is_empty());
    }

    #[tokio::test]
    async fn runs_nothing_once_the_user_declined_the_prs_code() {
        let (env, p) = without_setup_script().await;
        sqlx::query(
            "UPDATE review_workspace_prs SET setup_consent = 'declined' WHERE id = $1::uuid",
        )
        .bind(&p.pr)
        .execute(env.api.db())
        .await
        .unwrap();
        let results = run_commands(&env, &p, &[&["bun", "test"]]).await;
        assert_eq!(results[0]["status"], "not-run", "{results:?}");
        assert!(env.runner.lock().unwrap().calls.is_empty());
    }

    #[tokio::test]
    async fn a_tool_that_isnt_installed_couldnt_run() {
        let (mut env, p) = without_setup_script().await;
        env.mutation_deps().exec.runner = Some(answering(
            127,
            "$ eslint .\nsh: eslint: command not found\n",
        ));
        let argvs: &[&[&str]] = &[
            &["bun", "run", "lint"],
            &["npx", "prettier", "--check", "."],
        ];
        let results = run_commands(&env, &p, argvs).await;
        assert_eq!(results[0]["status"], "couldnt-run");
        assert_eq!(results[0]["reason"], "`eslint` isn't installed");
        assert_eq!(results[1]["status"], "couldnt-run");
        assert!(
            results[1]["reason"]
                .as_str()
                .unwrap()
                .contains("prettier isn't installed")
        );
    }

    #[tokio::test]
    async fn a_failing_pr_that_prints_a_missing_module_message_never_passes() {
        let (mut env, p) = without_setup_script().await;
        let printed = "sh: bun: command not found\n";
        env.mutation_deps().exec.runner = Some(answering(1, printed));
        let results = run_commands(&env, &p, &[&["bun", "test"]]).await;
        assert_eq!(results[0]["status"], "couldnt-run");
        assert!(
            results[0]["output"]
                .as_str()
                .unwrap()
                .contains(printed.trim())
        );
        // With tests that passed beside it, the message explains nothing.
        env.mutation_deps().exec.runner = Some(answering(
            1,
            "sh: bun: command not found\n 2 pass\n 1 fail\nRan 3 tests across 1 file.",
        ));
        let results = run_commands(&env, &p, &[&["bun", "test"]]).await;
        assert_eq!(results[0]["status"], "failed");
    }

    #[tokio::test]
    async fn a_command_stopped_by_its_limits_fails_even_if_it_exits_zero() {
        let (mut env, p) = without_setup_script().await;
        for stopped in [
            SandboxedRun {
                timed_out: true,
                ..SandboxedRun::default()
            },
            SandboxedRun {
                over_limit: Some("it was stopped for using too much memory".into()),
                ..SandboxedRun::default()
            },
        ] {
            env.mutation_deps().exec.runner = Some(Arc::new(move |_| {
                let run = SandboxedRun {
                    exit_code: Some(0),
                    duration_ms: 10,
                    output: " 3 pass\nRan 3 tests across 1 file.".into(),
                    ..stopped.clone()
                };
                Box::pin(async move { Ok(run) })
            }));
            let results = run_commands(&env, &p, &[&["bun", "test"]]).await;
            assert_eq!(results[0]["status"], "failed", "{results:?}");
        }
    }

    #[tokio::test]
    async fn a_command_that_breaks_the_sandbox_session_doesnt_hide_an_earlier_failure() {
        let (mut env, p) = without_setup_script().await;
        env.mutation_deps().exec.runner = Some(Arc::new(|command: SandboxedCommand| {
            Box::pin(async move {
                if command.argv.contains(&"build".to_string()) {
                    return Err(SandboxError::Unavailable("the helper stopped".into()));
                }
                Ok(SandboxedRun {
                    exit_code: Some(1),
                    duration_ms: 10,
                    ..SandboxedRun::default()
                })
            })
        }));
        let argvs: &[&[&str]] = &[&["bun", "test"], &["bun", "run", "build"], &["go", "vet"]];
        let results = run_commands(&env, &p, argvs).await;
        assert_eq!(results[0]["status"], "failed", "{results:?}");
        // The one that ended the session isn't excused as never started.
        assert_eq!(results[1]["status"], "failed", "{results:?}");
        assert_eq!(results[2]["status"], "not-run", "{results:?}");
    }
}

mod claim_proof {
    use super::*;
    use yarvis_server::features::review_workspaces::claim_proof::fail_interrupted_proofs;
    use yarvis_server::features::review_workspaces::mutant_copy::MutantCopyDeps;

    const TEST: &str =
        "import { test } from 'bun:test';\ntest('has b', () => {});\ntest('has c', () => {});\n";

    /// Each command run, whether src/a.ts had the PR's change there, and
    /// whether the PR's test was there.
    type Seen = Arc<Mutex<Vec<(Vec<String>, bool, bool)>>>;

    /// A bun where `passes` says how each run goes, from its command, whether the
    /// PR's change is there and how many ran before it. `None` goes on until stopped.
    fn bun(
        passes: impl Fn(&str, bool, usize) -> Option<bool> + Send + Sync + 'static,
    ) -> (SandboxRunner, Seen) {
        let seen = Seen::default();
        let ran = seen.clone();
        let runner: SandboxRunner = Arc::new(move |command: SandboxedCommand| {
            let source = std::fs::read_to_string(command.cwd.join("src/a.ts")).unwrap();
            let changed = source.contains("b = 3");
            let has_test = command.cwd.join("src/a.test.ts").exists();
            let mut ran = ran.lock().unwrap();
            let result = passes(&command.argv.join(" "), changed, ran.len());
            ran.push((command.argv.clone(), changed, has_test));
            Box::pin(async move {
                let Some(passed) = result else {
                    command.cancel.cancelled().await;
                    return Ok(SandboxedRun {
                        exit_code: Some(143),
                        aborted: true,
                        duration_ms: 1,
                        ..SandboxedRun::default()
                    });
                };
                let (exit_code, output) = if passed {
                    (0, " 1 pass\n 0 fail\nRan 1 test across 1 file.")
                } else {
                    (1, " 0 pass\n 1 fail\nRan 1 test across 1 file.")
                };
                Ok(SandboxedRun {
                    exit_code: Some(exit_code),
                    output: output.into(),
                    duration_ms: 10,
                    ..SandboxedRun::default()
                })
            })
        });
        (runner, seen)
    }

    fn claim(claim: &str, test: &str, keeps_behaviour: bool) -> Value {
        json!({
            "claim": claim, "source": "title", "status": "verified", "support": "tested",
            "evidence": "e", "path": "src/a.ts", "line": 2,
            "test": { "path": "src/a.test.ts", "line": if test == "has b" { 2 } else { 3 } },
            "proofTest": { "name": test, "reason": "Needs b", "keepsBehaviour": keeps_behaviour },
        })
    }

    async fn claims_run(env: &Env, p: &ReadyPr, items: &[Value]) -> Uuid {
        let (ref_key,): (String,) =
            sqlx::query_as("SELECT ref_key FROM review_workspace_prs WHERE id = $1::uuid")
                .bind(&p.pr)
                .fetch_one(env.api.db())
                .await
                .unwrap();
        let result = json!({ "claims": { "items": items, "gaps": [] } });
        let meta = json!({
            "refKey": ref_key, "headSha": p.head_sha, "sections": ["claims"], "format": 2,
        });
        let (id,): (Uuid,) = sqlx::query_as(
            "INSERT INTO agent_runs (kind, target_key, status, instance, result, meta) \
             VALUES ('verification-report', $1, 'succeeded', 'test', $2, $3) RETURNING id",
        )
        .bind(&ref_key)
        .bind(result)
        .bind(meta)
        .fetch_one(env.api.db())
        .await
        .unwrap();
        id
    }

    /// A PR with a test for b and one for c, and a ledger of `items`.
    async fn ready(items: &[Value]) -> (Env, ReadyPr, Uuid) {
        let env = Env::new().await;
        env.remote.push_to_pr("src/a.test.ts", TEST);
        let p = env.ready_pr().await;
        let run = claims_run(&env, &p, items).await;
        (env, p, run)
    }

    fn two_tests() -> [Value; 2] {
        [
            claim("Adds b", "has b", false),
            claim("Adds c", "has c", false),
        ]
    }

    async fn prove(env: &Env, p: &ReadyPr, run: Uuid) -> (StatusCode, Value) {
        let body = json!({ "headSha": p.head_sha, "claimsRunId": run });
        env.call("POST", &format!("{}/claim-proofs", p.base), Some(body))
            .await
    }

    async fn stop(env: &Env, p: &ReadyPr) -> StatusCode {
        env.call("POST", &format!("{}/claim-proofs/cancel", p.base), None)
            .await
            .0
    }

    async fn checklist(env: &Env, p: &ReadyPr) -> Value {
        env.call("GET", &format!("{}/verification", p.base), None)
            .await
            .1
    }

    /// The checklist once the run has ended and its copies are gone.
    async fn finished(env: &Env, p: &ReadyPr) -> Value {
        let mutation = &env.api.state.review_workspaces.mutation;
        env.until("the proof run to end", || async {
            checklist(env, p).await["claimProof"]["status"] != "running"
                && mutation.copies_in_use().is_empty()
        })
        .await;
        assert!(env.copies_in(&p.ws).is_empty());
        checklist(env, p).await
    }

    /// The run's status, then each claim's outcome.
    fn outcomes(list: &Value) -> Vec<&str> {
        let items = list["report"]["claims"]["items"].as_array().unwrap();
        std::iter::once(&list["claimProof"]["status"])
            .chain(items.iter().map(|item| &item["proof"]["outcome"]))
            .map(|v| v.as_str().unwrap_or("none"))
            .collect()
    }

    async fn ran(env: &Env, seen: &Seen, count: usize) {
        env.until("the tests to start", || async {
            seen.lock().unwrap().len() == count
        })
        .await;
    }

    #[tokio::test]
    async fn proves_a_claim_whose_test_fails_on_the_base_and_passes_on_the_head() {
        let (mut env, p, run) = ready(&[
            claim("Adds b", "has b", false),
            claim("Changes nothing", "has b", true),
        ])
        .await;
        let (runner, seen) = bun(|_, changed, _| Some(changed));
        env.mutation_deps().exec.runner = Some(runner);
        env.consent(&p).await;
        let (status, body) = prove(&env, &p, run).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        let list = finished(&env, &p).await;

        // The second is said to be a refactor, but the same test fails without the change.
        assert_eq!(
            outcomes(&list),
            ["succeeded", "proved", "not-proved"],
            "{list}"
        );
        let items = &list["report"]["claims"]["items"];
        assert_eq!(items[0]["proof"]["current"], true);

        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 4, "the test both claims share, twice a side");
        assert!(seen.iter().all(|(_, _, has_test)| *has_test), "{seen:?}");
        assert_eq!(seen.iter().filter(|(_, changed, _)| *changed).count(), 2);
        assert_eq!(
            seen[0].0,
            ["bun", "test", "./src/a.test.ts", "-t", "(^| )has b$"]
        );
        let checkout = PathBuf::from(env.pr_row(&p.pr).await.2);
        let source = std::fs::read_to_string(checkout.join("src/a.ts")).unwrap();
        assert!(source.contains("b = 3"), "the checkout is untouched");

        // Stale once the PR moves.
        sqlx::query("UPDATE review_workspace_prs SET head_sha = $2 WHERE id = $1::uuid")
            .bind(&p.pr)
            .bind("0".repeat(40))
            .execute(env.api.db())
            .await
            .unwrap();
        let list = checklist(&env, &p).await;
        assert_eq!(list["claimProof"]["current"], false);
        assert_eq!(
            list["report"]["claims"]["items"][0]["proof"]["current"],
            false
        );

        // Another ledger's claims were never run.
        claims_run(&env, &p, &two_tests()).await;
        let list = checklist(&env, &p).await;
        assert_eq!(outcomes(&list), ["none", "none", "none"], "{list}");
    }

    #[tokio::test]
    async fn stopping_keeps_what_was_settled_and_leaves_the_rest_not_run() {
        let (mut env, p, run) = ready(&two_tests()).await;
        // The fourth is the second test's second run.
        let (runner, seen) = bun(|_, _, before| (before < 3).then_some(false));
        env.mutation_deps().exec.runner = Some(runner);
        env.consent(&p).await;
        prove(&env, &p, run).await;
        ran(&env, &seen, 4).await;
        assert_eq!(stop(&env, &p).await, StatusCode::ACCEPTED);
        let list = finished(&env, &p).await;
        assert_eq!(
            outcomes(&list),
            ["cancelled", "failed", "not-run"],
            "{list}"
        );
        assert_eq!(seen.lock().unwrap().len(), 4, "nothing more ran");
        assert_eq!(stop(&env, &p).await, StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn stopping_during_the_base_runs_leaves_only_what_they_had_to_settle() {
        let (mut env, p, run) = ready(&two_tests()).await;
        let (runner, seen) = bun(|command, changed, _| changed.then(|| command.contains("has b")));
        env.mutation_deps().exec.runner = Some(runner);
        env.consent(&p).await;
        prove(&env, &p, run).await;
        ran(&env, &seen, 5).await;
        assert_eq!(stop(&env, &p).await, StatusCode::ACCEPTED);
        let list = finished(&env, &p).await;
        assert_eq!(
            outcomes(&list),
            ["cancelled", "not-run", "failed"],
            "{list}"
        );
    }

    #[tokio::test]
    async fn answers_before_copying_starts_one_run_and_can_be_stopped_while_copying() {
        let (mut env, p, run) = ready(&two_tests()).await;
        let copying = MutantCopyDeps {
            cp: Some(Arc::new(|_| Box::pin(std::future::pending()))),
            ..MutantCopyDeps::default()
        };
        env.mutation_deps().copy = copying;
        env.consent(&p).await;
        let (status, first) = prove(&env, &p, run).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{first}");
        let (status, second) = prove(&env, &p, run).await;
        assert_eq!(status, StatusCode::OK, "{second}");
        assert_eq!(second["runId"], first["runId"]);
        assert_eq!(second["existing"], true);

        assert_eq!(stop(&env, &p).await, StatusCode::ACCEPTED);
        let list = finished(&env, &p).await;
        assert_eq!(
            outcomes(&list),
            ["cancelled", "not-run", "not-run"],
            "{list}"
        );
        assert!(env.runner.lock().unwrap().calls.is_empty());
        // The PR is free again.
        env.mutation_deps().copy = MutantCopyDeps::default();
        let (status, body) = prove(&env, &p, run).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        finished(&env, &p).await;
    }

    #[tokio::test]
    async fn running_again_clears_no_result_when_it_is_stopped_or_cant_run() {
        let (mut env, p, run) = ready(&two_tests()).await;
        let (runner, _) = bun(|_, changed, _| Some(changed));
        env.mutation_deps().exec.runner = Some(runner);
        env.consent(&p).await;
        prove(&env, &p, run).await;
        let list = finished(&env, &p).await;
        assert_eq!(outcomes(&list), ["succeeded", "proved", "proved"], "{list}");

        let (runner, seen) = bun(|_, _, _| None);
        env.mutation_deps().exec.runner = Some(runner);
        prove(&env, &p, run).await;
        ran(&env, &seen, 1).await;
        stop(&env, &p).await;
        let list = finished(&env, &p).await;
        assert_eq!(outcomes(&list), ["cancelled", "proved", "proved"], "{list}");

        env.mutation_deps().exec.check_sandbox = Some(Arc::new(|_, _, _| {
            Box::pin(async { Err(SandboxError::Unavailable("a write got out".into())) })
        }));
        prove(&env, &p, run).await;
        let list = finished(&env, &p).await;
        assert_eq!(outcomes(&list), ["failed", "proved", "proved"], "{list}");
        let error = list["claimProof"]["error"].as_str().unwrap();
        assert!(error.contains("a write got out"), "{error}");
    }

    #[tokio::test]
    async fn a_sandbox_that_fails_on_the_base_keeps_what_the_head_settled() {
        let (mut env, p, run) = ready(&two_tests()).await;
        let (runner, _) = bun(|command, _, _| Some(command.contains("has b")));
        let exec = &mut env.mutation_deps().exec;
        exec.runner = Some(runner);
        let checks = Arc::new(Mutex::new(0));
        exec.check_sandbox = Some(Arc::new(move |_, _, _| {
            let mut checks = checks.lock().unwrap();
            *checks += 1;
            let holds = *checks == 1;
            Box::pin(async move {
                if holds {
                    Ok(())
                } else {
                    Err(SandboxError::Unavailable("a write got out".into()))
                }
            })
        }));
        env.consent(&p).await;
        prove(&env, &p, run).await;
        let list = finished(&env, &p).await;
        assert_eq!(
            outcomes(&list),
            ["succeeded", "couldnt-run", "failed"],
            "{list}"
        );
    }

    #[tokio::test]
    async fn a_pr_of_only_tests_has_nothing_to_compare() {
        let (mut env, p, run) = ready(&two_tests()).await;
        let parent = fixture::sh(&env.remote.work, &["rev-parse", "feature~1"]);
        sqlx::query("UPDATE review_workspace_prs SET merge_base_sha = $2 WHERE id = $1::uuid")
            .bind(&p.pr)
            .bind(parent.trim())
            .execute(env.api.db())
            .await
            .unwrap();
        let (runner, seen) = bun(|command, _, _| Some(command.contains("has b")));
        env.mutation_deps().exec.runner = Some(runner);
        env.consent(&p).await;
        prove(&env, &p, run).await;
        let list = finished(&env, &p).await;
        assert_eq!(
            outcomes(&list),
            ["succeeded", "couldnt-run", "failed"],
            "{list}"
        );
        let reason = &list["report"]["claims"]["items"][0]["proof"]["reason"];
        assert!(
            reason.as_str().unwrap().contains("changes only tests"),
            "{reason}"
        );
        assert_eq!(seen.lock().unwrap().len(), 4, "the head's runs alone");
    }

    #[tokio::test]
    async fn runs_nothing_without_consent_or_on_claims_or_commits_the_user_didnt_see() {
        let (env, p, run) = ready(&two_tests()).await;
        let (status, body) = prove(&env, &p, run).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(
            body["error"].as_str().unwrap().contains("consent"),
            "{body}"
        );

        env.consent(&p).await;
        let (status, _) = prove(&env, &p, Uuid::new_v4()).await;
        assert_eq!(status, StatusCode::CONFLICT);
        let moved = ReadyPr {
            head_sha: "0".repeat(40),
            ws: p.ws.clone(),
            pr: p.pr.clone(),
            base: p.base.clone(),
        };
        let (status, _) = prove(&env, &moved, run).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(env.runner.lock().unwrap().calls.is_empty());
        assert!(checklist(&env, &p).await.get("claimProof").is_none());
    }

    #[tokio::test]
    async fn a_repo_with_no_setup_script_needs_a_yes_to_run_its_tests() {
        let mut env = Env::new().await;
        env.set_setup_script(None);
        env.remote.push_to_pr("src/a.test.ts", TEST);
        let p = env.ready_pr().await;
        let run = claims_run(&env, &p, &two_tests()).await;
        let (runner, seen) = bun(|_, changed, _| Some(changed));
        env.mutation_deps().exec.runner = Some(runner);
        env.consent(&p).await;
        let (status, body) = prove(&env, &p, run).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert!(seen.lock().unwrap().is_empty());

        let body = json!({ "headSha": p.head_sha, "claimsRunId": run, "confirmRunTests": true });
        let (status, body) = env
            .call("POST", &format!("{}/claim-proofs", p.base), Some(body))
            .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        let list = finished(&env, &p).await;
        assert_eq!(outcomes(&list), ["succeeded", "proved", "proved"], "{list}");
    }

    #[tokio::test]
    async fn a_restart_fails_this_instances_runs_and_removes_only_their_copies() {
        let (env, p, run) = ready(&two_tests()).await;
        let state = &env.api.state;
        let worktree = env.pr_row(&p.pr).await.2;
        let pr = CopiedPr {
            workspace_id: Uuid::parse_str(&p.ws).unwrap(),
            worktree_path: PathBuf::from(worktree),
        };
        let mut copies = Vec::new();
        for instance in [state.instance.name.as_str(), "other"] {
            let ids = [Uuid::new_v4(), Uuid::new_v4()];
            for id in ids {
                let copy = mutant_copy_path(env.root(), &pr, id);
                std::fs::create_dir(&copy).unwrap();
                copies.push(copy);
            }
            sqlx::query(
                "INSERT INTO claim_proofs \
                   (workspace_id, pr_id, claims_run_id, head_sha, instance, copy_ids, started_at) \
                 VALUES ($1::uuid, $2::uuid, $3, $4, $5, $6, now() - interval '1 minute')",
            )
            .bind(&p.ws)
            .bind(&p.pr)
            .bind(run)
            .bind(&p.head_sha)
            .bind(instance)
            .bind(&ids[..])
            .execute(env.api.db())
            .await
            .unwrap();
        }
        assert_eq!(
            fail_interrupted_proofs(state, chrono::Utc::now())
                .await
                .unwrap(),
            1
        );
        let removed =
            sweep_mutant_copies(env.api.db(), env.root(), &HashSet::new(), SystemTime::now())
                .await
                .unwrap();
        assert_eq!(removed, 2);
        let kept: Vec<bool> = copies.iter().map(|copy| copy.exists()).collect();
        assert_eq!(kept, [false, false, true, true]);
    }
}
