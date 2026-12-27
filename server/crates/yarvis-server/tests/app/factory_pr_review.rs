//! Tests for the PR reviewer, its fix rounds, and shipping: the read-only
//! Claude Code run that reviews a built PR against the criteria, then the
//! ship stream the run follows. A fake `claude`, set as the agent command,
//! records its argv, prompt and diff and prints the answers each test queues,
//! one per run. Started as a blind reader it says what the test set, or that
//! the code does nothing. A fake git answers the diff the reviewer reads.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::http::StatusCode;
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use uuid::Uuid;
use yarvis_forge::azure::{ClientError, Request, Response, Transport};
use yarvis_forge::github::GithubEndpoints;
use yarvis_git::FakeGitRunner;
use yarvis_git::runner::{exit, stdout};
use yarvis_server::auth::Scope;
use yarvis_server::features::factory::engine::tick;
use yarvis_server::features::factory::pr_review::{BUILD_WORKSPACE_GONE, advance};
use yarvis_server::features::factory::protocol::ticket_heading;
use yarvis_server::features::factory::report::{
    AskInput, CompleteInput, ReportError, ask_human, complete_step,
};
use yarvis_server::features::factory::requests::{FAILED_BY_USER, RequestOption};
use yarvis_server::features::factory::steps::{StepOutcome, bound_step};
use yarvis_server::features::factory::store::FactoryRun;
use yarvis_server::features::github::State as ForgeState;
use yarvis_server::features::work_streams::service::{
    CreateStreamInput, LinkToStreamInput, create_stream_with_links,
};
use yarvis_server::features::work_streams::ship::{ShipPr, initial_ship};
use yarvis_server::features::work_streams::types::{
    PrProvider, WorkStreamLinkRef, WorkStreamStatus,
};
use yarvis_server::features::workspaces::State;

use crate::agent_runs::{fake_claude, lines, result_line};
use crate::azure_boards;
use crate::common::features::Api;
use crate::common::until;
use crate::factory::{
    add_repo, issue_json, no_background_ticks, queue, run, tick_to_build, until_run,
};
use crate::github::{Fake, json_reply, setup};
use crate::mcp_server::Mcp;

/// The start of a fake `claude`: what it does as a blind reader, keeping what
/// it was given in `dir`. It opens every patch and answers with
/// `behaviours.jsonl`, or no behaviours, and when asked for the rest with
/// `rest.jsonl`, if there is one.
pub(crate) fn fake_blind_reader(dir: &std::path::Path) -> String {
    format!(
        r#"case "$*" in *yarvis-review:behaviour-reader*)
  input=$(cat); ctx=$(printf '%s\n' "$input" | sed -n 's/^REVIEW_CONTEXT=//p')
  printf '%s\n' "$input" > "{d}/reader.$$"; mv "{d}/reader.$$" "{d}/reader-prompt.txt"
  find . "$ctx" -type f > "{d}/reader.$$"; mv "{d}/reader.$$" "{d}/reader-files.txt"
  group=$(printf '%s\n' "$input" | sed -n 's/^GROUP=//p')
  [ -e "{d}/reader-crash" ] && exit 1
  [ -e "{d}/reader-crash-$group" ] && exit 1
  case "$input" in *"You already gave"*) [ -e "{d}/rest.jsonl" ] && cat "{d}/rest.jsonl" && exit 0 ;; esac
  [ -e "{d}/reader-skips" ] || find "$ctx/patches" -name '*.diff' | while read -r p; do
    printf '{{"type":"assistant","parent_tool_use_id":null,"message":{{"id":"msg_%s","content":[{{"type":"tool_use","id":"toolu_%s","name":"Read","input":{{"file_path":"%s","limit":1000000}}}}]}}}}\n' "$p" "$p" "$p"
  done
  if [ -e "{d}/behaviours.jsonl" ]; then cat "{d}/behaviours.jsonl"; else printf '%s\n' '{none}'; fi
  exit 0 ;;
esac"#,
        d = dir.display(),
        none = result_line(json!({ "structured_output": { "behaviours": [] } })),
    )
}

/// What a reviewer run answers.
enum Reply {
    Answer(Value),
    /// Exits 1 with nothing printed, as a crash does.
    Crash,
    /// Answers only once the test calls [`Review::release`] for its run.
    Gated(Value),
}

fn pass() -> Reply {
    Reply::Answer(answer("pass", json!([]), false))
}

fn fix() -> Reply {
    Reply::Answer(answer(
        "fix",
        json!([{ "criterion": 1, "kind": "unmet", "location": "src/a.rs:3", "detail": "The page doesn't list devices." }]),
        false,
    ))
}

fn answer(verdict: &str, findings: Value, needs_human: bool) -> Value {
    json!({
        "verdict": verdict,
        "needsHuman": needs_human,
        "needsHumanReason": needs_human.then_some("It edits the CI workflow."),
        "findings": findings,
        "criteria": [{ "n": 1, "met": verdict == "pass", "evidence": "src/a.rs" }],
    })
}

/// The PR's head commit as the fake GitHub first reports it.
pub(crate) const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
const NEW_HEAD: &str = "89abcdef0123456789abcdef0123456789abcdef";
/// The PR's base commit as GitHub reports it.
const BASE: &str = "fedcba9876543210fedcba9876543210fedcba98";

/// `git diff --raw -z` for name-status lines. A status ending in `G` is a
/// submodule entry.
fn raw_from_names(names: &str) -> String {
    let mut raw = String::new();
    for line in names.lines() {
        let mut parts = line.split('\t');
        let status = parts.next().unwrap();
        let mode = if status.ends_with('G') {
            "160000"
        } else {
            "100644"
        };
        let status = status.trim_end_matches('G');
        raw.push_str(&format!(":{mode} {mode} aaaaaaa bbbbbbb {status}\0"));
        for path in parts {
            raw.push_str(path);
            raw.push('\0');
        }
    }
    raw
}

/// One git call: its args and the folder it ran in.
type GitCall = (Vec<String>, Option<PathBuf>);

/// What the fake git and GitHub answer, which a test can change.
#[derive(Clone)]
pub(crate) struct Forge {
    /// The PR head GitHub reports, which the fetch then has.
    head: Arc<Mutex<String>>,
    /// `git diff --name-status`'s answer.
    names: Arc<Mutex<String>>,
    /// Whether GitHub reports the PR merged.
    merged: Arc<Mutex<bool>>,
    /// What `ls-tree -r -l -z` lists for the head.
    tree: Arc<Mutex<String>>,
    /// The PR's base branch on GitHub.
    base_ref: Arc<Mutex<String>>,
    /// Whether GitHub reports the PR closed without merging.
    closed: Arc<Mutex<bool>>,
    /// Whether GitHub fails every read of the PR.
    down: Arc<Mutex<bool>>,
    /// The PR's diff body, as `git diff` gives it.
    diff: Arc<Mutex<String>>,
    /// One file's diff, when it isn't `diff`.
    file_diff: Arc<Mutex<Option<String>>>,
    /// The PR's description on GitHub.
    body: Arc<Mutex<String>>,
    /// The reviewer's git calls and the folder each ran in.
    calls: Arc<Mutex<Vec<GitCall>>>,
}

impl Forge {
    pub(crate) fn new() -> Self {
        Self {
            head: Arc::new(Mutex::new(HEAD.into())),
            names: Arc::new(Mutex::new("M\tsrc/a.rs\n".into())),
            merged: Arc::new(Mutex::new(false)),
            down: Arc::new(Mutex::new(false)),
            closed: Arc::new(Mutex::new(false)),
            tree: Arc::new(Mutex::new("100644 blob aa       16\tsrc/a.rs\0".into())),
            base_ref: Arc::new(Mutex::new("main".into())),
            diff: Arc::new(Mutex::new(
                "diff --git a/src/a.rs b/src/a.rs\n+devices\n".into(),
            )),
            file_diff: Arc::default(),
            body: Arc::new(Mutex::new(String::new())),
            calls: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn set_merged(&self) {
        *self.merged.lock().unwrap() = true;
    }

    fn set_closed(&self) {
        *self.closed.lock().unwrap() = true;
    }

    fn set_down(&self, down: bool) {
        *self.down.lock().unwrap() = down;
    }

    fn head(&self) -> String {
        self.head.lock().unwrap().clone()
    }

    fn set_head(&self, sha: &str) {
        *self.head.lock().unwrap() = sha.into();
    }

    fn set_names(&self, names: &str) {
        *self.names.lock().unwrap() = names.into();
    }

    /// A git that answers the reviewer's fetch, diff and export. `archive`
    /// writes a real tar of one file, so the export unpacks.
    pub(crate) fn git(&self) -> FakeGitRunner {
        let forge = self.clone();
        FakeGitRunner::with_options(move |args, opts| {
            let mut rest = args;
            loop {
                match rest.first().map(String::as_str) {
                    Some("-c") => rest = &rest[2..],
                    Some(flag) if flag.starts_with("--") => rest = &rest[1..],
                    _ => break,
                }
            }
            if matches!(
                rest.first().map(String::as_str),
                Some(
                    "init" | "fetch" | "rev-parse" | "merge-base" | "diff" | "ls-tree" | "archive"
                )
            ) {
                forge
                    .calls
                    .lock()
                    .unwrap()
                    .push((args.to_vec(), opts.cwd.clone()));
            }
            match rest.first().map(String::as_str) {
                Some("init" | "fetch" | "status" | "update-ref") => stdout(""),
                Some("ls-tree") => stdout(&forge.tree.lock().unwrap()),
                // The commit asked about, as a clone that has it answers.
                Some("rev-parse") => {
                    let asked = rest.last().unwrap().trim_end_matches("^{commit}");
                    stdout(&format!("{asked}\n"))
                }
                Some("merge-base") => stdout("base000\n"),
                Some("diff") if rest.iter().any(|a| a == "--raw") => {
                    stdout(&raw_from_names(&forge.names.lock().unwrap()))
                }
                Some("diff") if rest.iter().any(|a| a == "--numstat") => stdout(""),
                Some("diff") => {
                    let one_file = rest.last().unwrap().starts_with(":(literal)");
                    let file_diff = forge.file_diff.lock().unwrap().clone();
                    match file_diff.filter(|_| one_file) {
                        Some(diff) => stdout(&diff),
                        None => stdout(&forge.diff.lock().unwrap()),
                    }
                }
                Some("archive") => {
                    let out = rest
                        .iter()
                        .position(|a| a == "-o")
                        .map(|i| rest[i + 1].clone())
                        .unwrap();
                    let src = tempfile::tempdir().unwrap();
                    std::fs::create_dir(src.path().join("src")).unwrap();
                    std::fs::write(src.path().join("src/a.rs"), "fn devices() {}\n").unwrap();
                    let made = std::process::Command::new("tar")
                        .arg("-cf")
                        .arg(&out)
                        .arg("-C")
                        .arg(src.path())
                        .arg("src")
                        .status()
                        .unwrap();
                    assert!(made.success());
                    stdout("")
                }
                _ => exit(1, "offline"),
            }
        })
    }

    /// GitHub's answer about the PR.
    pub(crate) fn pr_reply(&self, number: i32) -> axum::response::Response {
        if *self.down.lock().unwrap() {
            return json_reply(502, &json!({ "message": "GitHub is down" }));
        }
        let merged = *self.merged.lock().unwrap();
        json_reply(
            200,
            &json!({
                "number": number,
                "state": if merged || *self.closed.lock().unwrap() { "closed" } else { "open" },
                "merged": merged,
                "head": { "sha": self.head(), "ref": "factory/7" },
                "base": { "ref": *self.base_ref.lock().unwrap(), "sha": BASE },
                "node_id": format!("PR_kwDOfactory{number}"),
                "body": *self.body.lock().unwrap(),
            }),
        )
    }

    /// GitHub: the PR's head and base, and the issue for a queue.
    fn answer_github(&self, github: &Fake) {
        let forge = self.clone();
        github.answer(move |seen| match seen.path.as_str() {
            "/repos/acme/widget/pulls/41" => forge.pr_reply(41),
            "/repos/acme/widget" => json_reply(200, &json!({ "private": true })),
            "/repos/acme/widget/issues/7" => json_reply(200, &issue_json(7, "open")),
            "/repos/acme/widget/issues/7/comments" => json_reply(200, &json!([])),
            _ => json_reply(500, &json!({ "message": "use REST" })),
        });
    }
}

/// A run whose build reported its PR, on a line with `fix_rounds`, the fake
/// claude its reviewer uses and the folder the fake writes to.
struct Review {
    api: Api,
    github: Fake,
    forge: Forge,
    run_id: Uuid,
    workspace: Uuid,
    dir: tempfile::TempDir,
    _root: tempfile::TempDir,
}

impl Review {
    async fn start(fix_rounds: u32, replies: Vec<Reply>) -> Self {
        let (mut api, github) = setup(Some("ghp_test")).await;
        no_background_ticks(&mut api);
        let root = tempfile::tempdir().unwrap();
        let forge = Forge::new();
        api.state.workspaces = State::with_root(root.path())
            .with_git(Arc::new(forge.git()))
            .with_starter(|_| Box::pin(async { Err("no sessions in tests".to_string()) }));
        let repo = add_repo(&api).await;
        let (status, body) = api
            .core(
                "set_factory_lines",
                json!({ "lines": [{
                    "id": "main",
                    "name": "Main",
                    "priority": "normal",
                    "repos": [repo],
                    "harness": "claude",
                    "merge": "ask",
                    "inFlight": { "limit": 1, "mode": "hold" },
                    "criteriaReview": "skip",
                    "fixRounds": fix_rounds,
                }] }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let queued = queue(&api, repo, 7).await;
        let workspace = tick_to_build(&api, queued.id).await;
        let review = Self {
            api,
            github,
            forge,
            run_id: queued.id,
            workspace,
            dir: tempfile::tempdir().unwrap(),
            _root: root,
        };
        review.forge.answer_github(&review.github);
        review.hold_workspace_active().await;
        let worktree: String =
            sqlx::query_scalar("SELECT worktree_path FROM workspace_repos WHERE workspace_id = $1")
                .bind(workspace)
                .fetch_one(review.db())
                .await
                .unwrap();
        std::fs::create_dir_all(&worktree).unwrap();
        review.link_pr(41).await;
        review.install_fake();
        review.queue_replies(replies);
        review.report_done(None).await.unwrap();
        review
    }

    fn db(&self) -> &sqlx::PgPool {
        self.api.db()
    }

    async fn hold_workspace_active(&self) {
        until("provisioning to finish", || async {
            let status: String =
                sqlx::query_scalar("SELECT status::text FROM workspaces WHERE id = $1")
                    .bind(self.workspace)
                    .fetch_one(self.db())
                    .await
                    .unwrap();
            (status != "creating").then_some(())
        })
        .await;
        sqlx::query("UPDATE workspaces SET status = 'active', error = NULL WHERE id = $1")
            .bind(self.workspace)
            .execute(self.db())
            .await
            .unwrap();
    }

    async fn link_pr(&self, number: i32) {
        sqlx::query(
            "INSERT INTO workspace_repo_pr
                (workspace_repo_id, pr_number, pr_url, pr_state, head_sha)
             SELECT id, $2, 'https://github.com/acme/widget/pull/' || $2, 'open', $3
             FROM workspace_repos WHERE workspace_id = $1",
        )
        .bind(self.workspace)
        .bind(number)
        .bind(HEAD)
        .execute(self.db())
        .await
        .unwrap();
    }

    /// Writes the fake's answers for its next runs, numbered on from those
    /// it already has.
    fn queue_replies(&self, replies: Vec<Reply>) {
        let d = std::fs::canonicalize(self.dir.path()).unwrap();
        let first = (1..)
            .find(|n| {
                !d.join(format!("answer-{n}.jsonl")).exists()
                    && !d.join(format!("crash-{n}")).exists()
            })
            .unwrap();
        for (i, reply) in replies.iter().enumerate() {
            let n = first + i;
            match reply {
                Reply::Answer(answer) => std::fs::write(
                    d.join(format!("answer-{n}.jsonl")),
                    lines(&[result_line(json!({ "structured_output": answer }))]),
                )
                .unwrap(),
                Reply::Crash => std::fs::write(d.join(format!("crash-{n}")), "").unwrap(),
                Reply::Gated(answer) => {
                    std::fs::write(d.join(format!("gate-{n}")), "").unwrap();
                    std::fs::write(
                        d.join(format!("answer-{n}.jsonl")),
                        lines(&[result_line(json!({ "structured_output": answer }))]),
                    )
                    .unwrap();
                }
            }
        }
    }

    /// Sets the fake claude, which answers from the files [`Self::queue_replies`]
    /// writes, as the agent command.
    fn install_fake(&self) {
        let d = std::fs::canonicalize(self.dir.path()).unwrap();
        let dd = d.display();
        let program = fake_claude(
            self.dir.path(),
            "claude",
            &format!(
                r#"{reader}
n=$(cat "{dd}/count" 2>/dev/null || echo 0); n=$((n+1)); echo $n > "{dd}/count"
cat > "{dd}/prompt.tmp"; mv "{dd}/prompt.tmp" "{dd}/prompt-$n.txt"
printf '%s\n' "$@" > "{dd}/argv.tmp"; mv "{dd}/argv.tmp" "{dd}/argv-$n.txt"
pwd > "{dd}/cwd-$n.txt"; find . -print | sort > "{dd}/files-$n.txt"
prev=; for a in "$@"; do [ "$prev" = "--add-dir" ] && cp "$a/pr.diff" "{dd}/diff-$n.txt" && cp "$a/changed-files.txt" "{dd}/changes-$n.txt"; prev=$a; done
[ -e "{dd}/crash-$n" ] && exit 1
i=0; while [ -e "{dd}/gate-$n" ] && [ ! -e "{dd}/go-$n" ] && [ $i -lt 1200 ]; do sleep 0.05; i=$((i+1)); done
cat "{dd}/answer-$n.jsonl""#,
                reader = fake_blind_reader(&d),
            ),
        );
        self.api
            .state
            .settings
            .set_agent(None, Some(program))
            .unwrap();
    }

    fn read(&self, name: &str) -> String {
        let path: PathBuf = std::fs::canonicalize(self.dir.path()).unwrap().join(name);
        std::fs::read_to_string(path).unwrap()
    }

    /// Reports the live build step done, as the builder's MCP call does.
    async fn report_done(&self, pr: Option<i32>) -> Result<Value, ReportError> {
        let key = format!("ws-claude:{}", self.workspace);
        let step = bound_step(self.db(), &key)
            .await
            .unwrap()
            .expect("a live build step");
        complete_step(
            &self.api.state,
            step,
            &key,
            CompleteInput {
                outcome: StepOutcome::Done,
                summary: "Built it.".into(),
                data: pr.map(|n| json!({ "prNumber": n })),
            },
        )
        .await
    }

    async fn set_paused(&self, paused: bool) {
        let action = if paused { "pause" } else { "resume" };
        let (status, body) = self
            .api
            .call(
                "POST",
                &format!("/api/factory/runs/{}/{action}", self.run_id),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    /// Starts the reviewer on a [`Reply::Gated`] answer, pauses the run,
    /// lets the answer arrive and waits for the agent run to finish.
    async fn finish_a_review_while_paused(&self) {
        self.tick().await;
        let agent_run = self.agent_run_until(0).await;
        self.set_paused(true).await;
        self.release(1);
        until("the reviewer run to finish", || async {
            (self.agent_run_status(&agent_run).await == "succeeded").then_some(())
        })
        .await;
        self.tick().await;
    }

    async fn run(&self) -> FactoryRun {
        run(&self.api, self.run_id).await
    }

    async fn tick(&self) {
        tick(&self.api.state).await.unwrap();
    }

    async fn until<T, F, Fut>(&self, what: &str, check: F) -> T
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Option<T>>,
    {
        until_run(&self.api, self.run_id, what, check).await
    }

    /// Ticks, which starts the reviewer, then waits until `done` holds.
    async fn tick_until(&self, what: &str, done: impl Fn(&FactoryRun) -> bool) {
        self.tick().await;
        self.until(what, || async {
            let run = self.run().await;
            done(&run).then_some(())
        })
        .await;
    }

    async fn review_until_stage(&self, stage: &str) {
        self.tick_until(&format!("the run to reach {stage}"), |r| {
            r.stage.as_deref() == Some(stage)
        })
        .await;
    }

    async fn review_until_shipping(&self) {
        self.tick_until("the run to ship", |r| {
            r.status == "pr_open" && r.ticket.work_stream_id.is_some()
        })
        .await;
    }

    async fn open_request(&self) -> Option<Value> {
        let (status, body) = self.api.get("/api/factory/requests").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["requests"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["runId"] == json!(self.run_id))
            .cloned()
    }

    async fn request_until(&self, purpose: &str) -> Value {
        self.tick().await;
        self.until(&format!("a {purpose} request"), || async {
            self.open_request()
                .await
                .filter(|r| r["purpose"] == purpose)
        })
        .await
    }

    async fn answer(&self, request: &Value, body: Value) -> (StatusCode, Value) {
        self.api
            .call(
                "POST",
                &format!(
                    "/api/factory/requests/{}/answer",
                    request["id"].as_str().unwrap()
                ),
                Some(body),
            )
            .await
    }

    async fn run_json(&self) -> Value {
        let (status, body) = self.api.get("/api/factory/runs").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["runs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == json!(self.run_id))
            .unwrap()
            .clone()
    }

    async fn build_steps(&self) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT status::text FROM factory_steps WHERE run_id = $1 AND kind = 'build'
             ORDER BY created_at, id",
        )
        .bind(self.run_id)
        .fetch_all(self.db())
        .await
        .unwrap()
    }

    async fn stream_status(&self) -> String {
        let stream = self
            .run()
            .await
            .ticket
            .work_stream_id
            .expect("a ship stream");
        sqlx::query_scalar("SELECT status::text FROM work_streams WHERE id = $1")
            .bind(stream)
            .fetch_one(self.db())
            .await
            .unwrap()
    }

    async fn has_bell(&self, title: &str) -> bool {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM attention_items WHERE title = $1 AND status = 'pending')",
        )
        .bind(title)
        .fetch_one(self.db())
        .await
        .unwrap()
    }

    /// Waits for the bell titled `title`, which rings after the change that
    /// files it commits.
    async fn bell_until(&self, title: &str) {
        self.until(&format!("the {title} bell"), || async {
            self.has_bell(title).await.then_some(())
        })
        .await;
    }

    async fn set_pr_state(&self, state: &str) {
        sqlx::query(
            "UPDATE workspace_repo_pr SET pr_state = $2
             WHERE pr_number = 41 AND workspace_repo_id IN
                (SELECT id FROM workspace_repos WHERE workspace_id = $1)",
        )
        .bind(self.workspace)
        .bind(state)
        .execute(self.db())
        .await
        .unwrap();
    }

    /// Lets a [`Reply::Gated`] run `n` answer.
    fn release(&self, n: usize) {
        let d = std::fs::canonicalize(self.dir.path()).unwrap();
        std::fs::write(d.join(format!("go-{n}")), "").unwrap();
    }

    async fn cancel(&self) {
        let (status, body) = self
            .api
            .call(
                "POST",
                &format!("/api/factory/runs/{}/cancel", self.run_id),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    async fn reviews(&self) -> Vec<Value> {
        self.run_json().await["prReviews"]
            .as_array()
            .unwrap()
            .clone()
    }

    /// The id of attempt `i`'s agent run, once it registered.
    async fn agent_run_until(&self, i: usize) -> String {
        self.until("the reviewer to start", || async {
            self.reviews().await.get(i)?["agentRunId"]
                .as_str()
                .map(String::from)
        })
        .await
    }

    async fn agent_run_status(&self, id: &str) -> String {
        sqlx::query_scalar("SELECT status FROM agent_runs WHERE id = $1")
            .bind(Uuid::parse_str(id).unwrap())
            .fetch_one(self.db())
            .await
            .unwrap()
    }

    async fn pr_review_steps(&self) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT status::text FROM factory_steps WHERE run_id = $1 AND kind = 'pr_review'
             ORDER BY created_at, id",
        )
        .bind(self.run_id)
        .fetch_all(self.db())
        .await
        .unwrap()
    }

    async fn events(&self, kind: &str) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM factory_events WHERE run_id = $1 AND kind = $2")
            .bind(self.run_id)
            .bind(kind)
            .fetch_one(self.db())
            .await
            .unwrap()
    }

    /// The live review step.
    async fn review_step(&self) -> Uuid {
        sqlx::query_scalar(
            "SELECT id FROM factory_steps
             WHERE run_id = $1 AND kind = 'pr_review' AND status = 'running'",
        )
        .bind(self.run_id)
        .fetch_one(self.db())
        .await
        .unwrap()
    }

    /// An attempt as a server that died would have left it.
    async fn insert_attempt(&self, agent_run: Option<Uuid>, age_minutes: i32, error: Option<&str>) {
        sqlx::query(
            "INSERT INTO factory_pr_reviews
                (run_id, ticket_id, step_id, round, pr_number, criteria, agent_run_id, error,
                 created_at)
             VALUES ($1, (SELECT id FROM factory_tickets WHERE run_id = $1), $2, 1, 41, '[\"It works\"]', $3, $4,
                     now() - make_interval(mins => $5))",
        )
        .bind(self.run_id)
        .bind(self.review_step().await)
        .bind(agent_run)
        .bind(error)
        .bind(age_minutes)
        .execute(self.db())
        .await
        .unwrap();
    }

    /// An agent run row as another process left it.
    async fn insert_agent_run(&self, status: &str) -> Uuid {
        sqlx::query_scalar(
            "INSERT INTO agent_runs (kind, target_key, status, instance)
             VALUES ('factory-pr-review', 'factory-run', $1, 'gone') RETURNING id",
        )
        .bind(status)
        .fetch_one(self.db())
        .await
        .unwrap()
    }

    async fn forget_workspace(&self) {
        sqlx::query("UPDATE factory_tickets SET workspace_id = NULL WHERE run_id = $1")
            .bind(self.run_id)
            .execute(self.db())
            .await
            .unwrap();
    }

    /// A ship stream for PR #41 the user opened, with `status`.
    async fn user_ship_stream(&self, status: WorkStreamStatus) -> Uuid {
        let url = "https://github.com/acme/widget/pull/41";
        create_stream_with_links(
            self.db(),
            CreateStreamInput {
                status: Some(status),
                ship: Some(initial_ship(ShipPr {
                    repo: "acme/widget".into(),
                    number: 41,
                    url: url.into(),
                })),
                ..CreateStreamInput::new("Ship it")
            },
            vec![LinkToStreamInput::new(WorkStreamLinkRef::Pr {
                provider: PrProvider::Github,
                url: url.into(),
            })],
        )
        .await
        .unwrap()
        .stream
        .id
    }

    async fn status_of_stream(&self, id: Uuid) -> String {
        sqlx::query_scalar("SELECT status::text FROM work_streams WHERE id = $1")
            .bind(id)
            .fetch_one(self.db())
            .await
            .unwrap()
    }

    async fn stream_owned(&self) -> bool {
        sqlx::query_scalar("SELECT work_stream_owned FROM factory_tickets WHERE run_id = $1")
            .bind(self.run_id)
            .fetch_one(self.db())
            .await
            .unwrap()
    }

    /// Makes the shipping run's stream look unmoved past the stall limit.
    async fn stall(&self) {
        sqlx::query(
            "UPDATE factory_tickets SET ship_stage_changed_at = now() - interval '49 hours'
             WHERE run_id = $1",
        )
        .bind(self.run_id)
        .execute(self.db())
        .await
        .unwrap();
    }

    /// The folder holding the export run `n` worked in.
    fn context_dir(&self, n: usize) -> PathBuf {
        PathBuf::from(self.read(&format!("cwd-{n}.txt")).trim_end())
            .parent()
            .unwrap()
            .to_path_buf()
    }

    async fn context_dir_gone(&self, n: usize) {
        let dir = self.context_dir(n);
        until(&format!("{} to be removed", dir.display()), || async {
            (!dir.exists()).then_some(())
        })
        .await;
    }
}

/// The answers of a reviewer that fails both its attempts, each of which asks
/// it twice.
fn failed_twice(failure: impl Fn() -> Reply) -> Vec<Reply> {
    (0..4).map(|_| failure()).collect()
}

fn reply_value(reply: Reply) -> Value {
    match reply {
        Reply::Answer(value) | Reply::Gated(value) => value,
        Reply::Crash => unreachable!(),
    }
}

fn labels(request: &Value) -> Vec<&str> {
    request["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["label"].as_str().unwrap())
        .collect()
}

// ---- the review ----

#[tokio::test]
async fn a_pass_hands_the_pr_to_a_ship_stream_and_rings() {
    let review = Review::start(2, vec![pass()]).await;
    assert_eq!(review.run().await.stage.as_deref(), Some("pr_review"));
    review.review_until_shipping().await;

    let argv = review.read("argv-1.txt");
    assert!(argv.contains("--restricted"), "{argv}");
    assert!(argv.contains("--add-dir"), "{argv}");
    assert!(!argv.lines().any(|a| a == "--agent"), "{argv}");
    assert!(
        review.read("diff-1.txt").contains("+devices"),
        "the reviewer gets the PR's diff"
    );
    let prompt = review.read("prompt-1.txt");
    assert!(prompt.contains("pull request #41"), "{prompt}");
    assert!(prompt.contains("pr.diff"), "{prompt}");
    // It reads an export of the PR's head, not the builder's checkout.
    let cwd = review.read("cwd-1.txt");
    assert!(cwd.trim_end().ends_with("/repo"), "{cwd}");
    assert!(cwd.contains("yarvis-factory-pr-review-"), "{cwd}");
    assert_eq!(review.read("files-1.txt"), ".\n./src\n./src/a.rs\n");
    assert_eq!(review.read("changes-1.txt"), "M\tsrc/a.rs\n");

    let shipped = review.run().await;
    assert_eq!(shipped.stage, None);
    assert_eq!(shipped.ticket.ship_stage.as_deref(), Some("ci"));
    let stream = shipped.ticket.work_stream_id.expect("a ship stream");
    let (title, ship_pr): (String, i64) =
        sqlx::query_as("SELECT title, (ship->>'number')::bigint FROM work_streams WHERE id = $1")
            .bind(stream)
            .fetch_one(review.db())
            .await
            .unwrap();
    assert_eq!((title.as_str(), ship_pr), ("Ship acme/widget#41", 41));
    let sources: Vec<String> = sqlx::query_scalar(
        "SELECT created_by::text FROM work_stream_links WHERE stream_id = $1 ORDER BY kind",
    )
    .bind(stream)
    .fetch_all(review.db())
    .await
    .unwrap();
    assert_eq!(
        sources,
        ["factory", "factory"],
        "a PR link and a workspace link"
    );
    review.bell_until("Factory PR ready: acme/widget#41").await;

    let reviews = review.run_json().await["prReviews"].clone();
    assert_eq!(reviews[0]["verdict"], "pass");
    assert_eq!(reviews[0]["headSha"], HEAD);

    // A second tick doesn't open another stream.
    review.tick().await;
    assert_eq!(review.run().await.ticket.work_stream_id, Some(stream));
}

#[tokio::test]
async fn a_fix_goes_back_to_the_builder_then_its_next_report_is_reviewed() {
    let review = Review::start(2, vec![fix(), pass()]).await;
    review.review_until_stage("build").await;
    assert_eq!(review.build_steps().await, ["done", "running"]);
    // Recorded once the send-back was tried, after the stage moved.
    until("the send-back to be recorded", || async {
        (review.events("pr_sent_back").await == 1).then_some(())
    })
    .await;

    // A fix round reports on the run's own PR.
    review.link_pr(42).await;
    let refused = review.report_done(Some(42)).await;
    assert!(
        matches!(&refused, Err(ReportError::Caller(text)) if text.contains("#41")),
        "{refused:?}"
    );
    review.report_done(None).await.unwrap();
    assert_eq!(review.run().await.ticket.pr_number, Some(41));
    review.review_until_shipping().await;
    let reviews = review.run_json().await["prReviews"].clone();
    assert_eq!(reviews.as_array().unwrap().len(), 2);
    assert_eq!(reviews[1]["round"], 2);
}

#[tokio::test]
async fn a_fix_past_the_lines_rounds_asks_the_user_who_can_ship_it() {
    let review = Review::start(0, vec![fix()]).await;
    let request = review.request_until("pr_review_unresolved").await;
    assert_eq!(review.run().await.stage.as_deref(), Some("pr_review"));
    let options: Vec<&str> = request["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["label"].as_str().unwrap())
        .collect();
    assert_eq!(options, ["Fix again", "Ship it as is", "Fail the run"]);
    assert!(
        request["checkerNotes"]
            .as_str()
            .unwrap()
            .contains("The page doesn't list devices."),
        "{request}"
    );

    let (status, reply) = review
        .answer(&request, json!({ "choice": "Ship it as is" }))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["shipped"], true);
    let shipped = review.run().await;
    assert_eq!(shipped.status, "pr_open");
    assert!(shipped.ticket.work_stream_id.is_some());
}

#[tokio::test]
async fn fix_again_gives_the_reviewer_its_rounds_again() {
    let review = Review::start(1, vec![fix(), fix()]).await;
    review.review_until_stage("build").await;
    review.report_done(None).await.unwrap();
    let request = review.request_until("pr_review_unresolved").await;

    let (status, body) = review
        .answer(&request, json!({ "choice": "Fix again" }))
        .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "Fix again needs words: {body}"
    );
    let (status, reply) = review
        .answer(
            &request,
            json!({ "choice": "Fix again", "answer": "List the devices in a table." }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(review.run().await.stage.as_deref(), Some("build"));

    // The next review is round 1 again, so its fix goes to the builder.
    review.queue_replies(vec![fix()]);
    review.report_done(None).await.unwrap();
    review.review_until_stage("build").await;
    assert!(review.open_request().await.is_none());
    assert_eq!(review.build_steps().await.len(), 4);
}

#[tokio::test]
async fn a_reviewer_wanting_a_person_asks_even_on_a_pass() {
    let review = Review::start(2, vec![Reply::Answer(answer("pass", json!([]), true))]).await;
    let request = review.request_until("pr_review_unresolved").await;
    assert!(
        request["checkerNotes"]
            .as_str()
            .unwrap()
            .contains("It edits the CI workflow."),
        "{request}"
    );
    assert_eq!(request["options"][1]["recommended"], true, "{request}");
}

#[tokio::test]
async fn two_failures_ask_the_user_who_can_review_again() {
    let mut replies = failed_twice(|| Reply::Crash);
    replies.push(pass());
    let review = Review::start(2, replies).await;
    let request = review.request_until("pr_review_failed").await;
    assert!(
        request["body"].as_str().unwrap().contains("the run failed"),
        "{request}"
    );
    let (status, reply) = review
        .answer(&request, json!({ "choice": "Review again" }))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    review.review_until_shipping().await;
}

// ---- shipping ----

#[tokio::test]
async fn a_merged_pr_ends_the_run() {
    let review = Review::start(2, vec![pass()]).await;
    review.review_until_shipping().await;
    review.set_pr_state("merged").await;
    review.tick().await;
    assert_eq!(review.run().await.status, "merged");
}

#[tokio::test]
async fn the_run_follows_the_streams_stage() {
    let review = Review::start(2, vec![pass()]).await;
    review.review_until_shipping().await;
    let stream = review.run().await.ticket.work_stream_id.unwrap();
    sqlx::query(
        "UPDATE work_streams SET ship = jsonb_set(ship, '{stage}', '\"reviewer\"') WHERE id = $1",
    )
    .bind(stream)
    .execute(review.db())
    .await
    .unwrap();
    review.tick().await;
    assert_eq!(
        review.run().await.ticket.ship_stage.as_deref(),
        Some("reviewer")
    );

    // A stream marked done with the PR open didn't ship it.
    sqlx::query("UPDATE work_streams SET status = 'done' WHERE id = $1")
        .bind(stream)
        .execute(review.db())
        .await
        .unwrap();
    review.request_until("stream_dropped").await;
    assert_eq!(review.run().await.status, "pr_open");
    review.set_pr_state("merged").await;
    review.tick().await;
    assert_eq!(review.run().await.status, "merged");
}

#[tokio::test]
async fn a_closed_pr_asks_and_accepting_drops_the_stream() {
    let review = Review::start(2, vec![pass()]).await;
    review.review_until_shipping().await;
    review.set_pr_state("closed").await;
    let request = review.request_until("pr_closed").await;
    let (status, reply) = review
        .answer(&request, json!({ "choice": "Accept the close" }))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(review.run().await.status, "closed");
    assert_eq!(review.stream_status().await, "dropped");
}

#[tokio::test]
async fn queueing_a_closed_prs_ticket_again_goes_through_the_queue() {
    let review = Review::start(2, vec![pass()]).await;
    review.review_until_shipping().await;
    review.set_pr_state("closed").await;
    let request = review.request_until("pr_closed").await;
    let (status, reply) = review
        .answer(&request, json!({ "choice": "Queue it again" }))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let again: Uuid = reply["requeuedRunId"].as_str().unwrap().parse().unwrap();
    assert_eq!(run(&review.api, again).await.status, "queued");
    assert_eq!(review.run().await.status, "closed");
    assert_eq!(review.stream_status().await, "dropped");
}

#[tokio::test]
async fn queueing_a_fed_ticket_again_uses_the_text_it_was_built_from() {
    let review = Review::start(2, vec![pass()]).await;
    // As the feeder would have queued it: the checked text, not the live issue.
    sqlx::query(
        "UPDATE factory_runs SET queued_by = 'feeder', source_body = 'The checked text.',
                source_author = 'octocat' WHERE id = $1",
    )
    .bind(review.run_id)
    .execute(review.db())
    .await
    .unwrap();
    review.review_until_shipping().await;
    review.set_pr_state("closed").await;
    let request = review.request_until("pr_closed").await;
    let (status, reply) = review
        .answer(&request, json!({ "choice": "Queue it again" }))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let again: Uuid = reply["requeuedRunId"].as_str().unwrap().parse().unwrap();
    let again = run(&review.api, again).await;
    assert_eq!(again.status, "queued");
    assert_eq!(again.source_body, "The checked text.");
    assert_eq!(again.source_author.as_deref(), Some("octocat"));
    assert_eq!(again.queued_by, "feeder");
    // The line confirms fed tickets, so it waits for Start again.
    assert!(again.awaiting_confirm);
    let purpose: String = sqlx::query_scalar(
        "SELECT purpose FROM factory_requests WHERE run_id = $1 AND status = 'open'",
    )
    .bind(again.id)
    .fetch_one(review.db())
    .await
    .unwrap();
    assert_eq!(purpose, "fed_confirm");
}

/// A closed build of a shaped plan, queued again.
async fn plan_queued_again(accepted: bool) -> (Uuid, FactoryRun) {
    let review = Review::start(2, vec![pass()]).await;
    let plan: Uuid = sqlx::query_scalar(
        "INSERT INTO factory_shaping_runs (kind, title, pitch) VALUES ('pitch', 'T', 'P')
         RETURNING id",
    )
    .fetch_one(review.db())
    .await
    .unwrap();
    sqlx::query(
        "WITH ticket AS (UPDATE factory_tickets SET criteria = $2 WHERE run_id = $1)
         UPDATE factory_runs SET source_kind = 'description', source_number = NULL,
                source_url = NULL, source_key = 'slack:C1/1.2',
                source_title = 'Add a dark theme', source_body = 'People read at night.',
                criteria_accepted = $4, shaping_run_id = $3
         WHERE id = $1",
    )
    .bind(review.run_id)
    .bind(json!(["The page has a dark theme"]))
    .bind(plan)
    .bind(accepted)
    .execute(review.db())
    .await
    .unwrap();
    review.review_until_shipping().await;
    review.set_pr_state("closed").await;
    let request = review.request_until("pr_closed").await;
    let (status, reply) = review
        .answer(&request, json!({ "choice": "Queue it again" }))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let again: Uuid = reply["requeuedRunId"].as_str().unwrap().parse().unwrap();
    (plan, run(&review.api, again).await)
}

#[tokio::test]
async fn queueing_a_description_again_queues_the_same_text() {
    let (plan, again) = plan_queued_again(true).await;
    assert_eq!(again.status, "queued");
    assert_eq!(again.source_kind, "description");
    assert_eq!(again.source_number, None);
    assert_eq!(again.source_title, "Add a dark theme");
    assert_eq!(again.source_body, "People read at night.");
    assert_eq!(again.source_key.as_deref(), Some("slack:C1/1.2"));
    // A plan the user accepted stays accepted.
    assert_eq!(again.shaping_run_id, Some(plan));
    assert!(again.criteria_accepted);
    assert_eq!(again.criteria(), ["The page has a dark theme"]);
}

#[tokio::test]
async fn queueing_a_changed_plan_again_keeps_it_to_its_own_repo() {
    let (plan, again) = plan_queued_again(false).await;
    assert_eq!(again.shaping_run_id, Some(plan));
    assert!(!again.criteria_accepted);
    assert!(again.criteria().is_empty());
    let heading = ticket_heading(&again);
    assert!(
        heading.contains("only for the part that changes"),
        "{heading}"
    );
}

#[tokio::test]
async fn a_stalled_stream_asks_and_keep_waiting_restarts_the_clock() {
    let review = Review::start(2, vec![pass()]).await;
    review.review_until_shipping().await;
    sqlx::query(
        "UPDATE factory_tickets SET ship_stage_changed_at = now() - interval '49 hours' WHERE run_id = $1",
    )
    .bind(review.run_id)
    .execute(review.db())
    .await
    .unwrap();
    let request = review.request_until("ship_stalled").await;
    let (status, reply) = review
        .answer(&request, json!({ "choice": "Keep waiting" }))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["keptWaiting"], true);
    review.tick().await;
    assert!(review.open_request().await.is_none());
    assert_eq!(review.run().await.status, "pr_open");
}

#[tokio::test]
async fn a_dropped_stream_asks_and_the_user_can_take_the_pr() {
    let review = Review::start(2, vec![pass()]).await;
    review.review_until_shipping().await;
    let stream = review.run().await.ticket.work_stream_id.unwrap();
    sqlx::query("UPDATE work_streams SET status = 'dropped' WHERE id = $1")
        .bind(stream)
        .execute(review.db())
        .await
        .unwrap();
    let request = review.request_until("stream_dropped").await;
    let (status, reply) = review
        .answer(&request, json!({ "choice": "Leave the PR to me" }))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(review.run().await.status, "handed_off");
}

#[tokio::test]
async fn a_deleted_stream_counts_as_dropped() {
    let review = Review::start(2, vec![pass()]).await;
    review.review_until_shipping().await;
    let stream = review.run().await.ticket.work_stream_id.unwrap();
    sqlx::query("DELETE FROM work_streams WHERE id = $1")
        .bind(stream)
        .execute(review.db())
        .await
        .unwrap();
    review.request_until("stream_dropped").await;
    assert_eq!(review.run().await.ticket.work_stream_id, None);
}

#[tokio::test]
async fn cancelling_a_shipping_run_drops_its_stream() {
    let review = Review::start(2, vec![pass()]).await;
    review.review_until_shipping().await;
    let (status, body) = review
        .api
        .call(
            "POST",
            &format!("/api/factory/runs/{}/cancel", review.run_id),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(review.run().await.status, "cancelled");
    assert_eq!(review.stream_status().await, "dropped");
}

#[tokio::test]
async fn a_shipping_run_is_outside_the_lines_limit() {
    let review = Review::start(2, vec![pass()]).await;
    review.review_until_shipping().await;
    // The line holds one build; the shipping run doesn't take it.
    let next = queue(&review.api, review.run().await.repo_id, 8).await;
    review.tick().await;
    assert_eq!(run(&review.api, next.id).await.status, "building");
}

// ---- pausing ----

#[tokio::test]
async fn a_paused_run_starts_no_pr_review_until_resumed() {
    let review = Review::start(2, vec![pass()]).await;
    review.set_paused(true).await;
    review.tick().await;
    assert_eq!(review.run().await.stage.as_deref(), Some("pr_review"));
    assert!(review.reviews().await.is_empty());
    assert!(
        !std::fs::canonicalize(review.dir.path())
            .unwrap()
            .join("count")
            .exists(),
        "the reviewer ran"
    );

    review.set_paused(false).await;
    review.review_until_shipping().await;
}

#[tokio::test]
async fn a_fix_that_arrived_while_paused_starts_no_build_until_resumed() {
    let review = Review::start(2, vec![Reply::Gated(reply_value(fix())), pass()]).await;
    review.finish_a_review_while_paused().await;
    assert_eq!(review.run().await.stage.as_deref(), Some("pr_review"));
    assert_eq!(review.build_steps().await, ["done"]);
    assert_eq!(review.events("pr_sent_back").await, 0);
    assert_eq!(review.reviews().await[0]["verdict"], Value::Null);

    review.set_paused(false).await;
    review.review_until_stage("build").await;
    assert_eq!(review.build_steps().await, ["done", "running"]);
}

#[tokio::test]
async fn a_pass_that_arrived_while_paused_doesnt_open_the_pr_until_resumed() {
    let review = Review::start(2, vec![Reply::Gated(reply_value(pass()))]).await;
    review.finish_a_review_while_paused().await;
    let run = review.run().await;
    assert_eq!(run.stage.as_deref(), Some("pr_review"));
    assert_eq!(run.ticket.work_stream_id, None);
    assert_eq!(review.reviews().await[0]["verdict"], Value::Null);

    review.set_paused(false).await;
    review.review_until_shipping().await;
    assert_eq!(review.reviews().await[0]["verdict"], "pass");
}

// ---- more of the review ----

#[tokio::test]
async fn a_pass_for_a_head_that_moved_reviews_the_new_head_without_using_a_round() {
    let review = Review::start(2, vec![Reply::Gated(reply_value(pass())), pass()]).await;
    review.tick().await;
    review.agent_run_until(0).await;
    review.forge.set_head(NEW_HEAD);
    review.release(1);
    review.review_until_shipping().await;

    let reviews = review.reviews().await;
    assert_eq!(reviews.len(), 2, "{reviews:?}");
    assert_eq!(reviews[0]["headSha"], HEAD);
    assert_eq!(
        reviews[0]["error"],
        "the PR's head or base branch moved during the review"
    );
    assert_eq!(reviews[0]["verdict"], Value::Null);
    assert_eq!(reviews[1]["headSha"], NEW_HEAD);
    assert_eq!(reviews[1]["verdict"], "pass");
    assert_eq!(reviews[1]["round"], 1, "no fix round was used");
    assert_eq!(review.pr_review_steps().await, ["done", "done"]);
    assert_eq!(review.events("pr_head_moved").await, 1);
    // The builder heard nothing.
    assert_eq!(review.build_steps().await, ["done"]);
    assert_eq!(review.events("pr_sent_back").await, 0);
}

#[tokio::test]
async fn a_pr_touching_ci_config_needs_a_person_even_on_a_pass() {
    let review = Review::start(2, vec![pass()]).await;
    review.forge.set_names("M\t.github/workflows/ci.yml\n");
    let request = review.request_until("pr_review_unresolved").await;
    assert_eq!(request["title"], "Factory PR needs a person: acme/widget#7");
    assert!(
        request["body"]
            .as_str()
            .unwrap()
            .contains("CI config (.github/workflows/ci.yml)"),
        "{request}"
    );
    assert_eq!(request["options"][1]["recommended"], true, "{request}");
    let reviews = review.reviews().await;
    assert_eq!(reviews[0]["verdict"], "pass");
    assert!(
        reviews[0]["appFlag"]
            .as_str()
            .unwrap()
            .contains(".github/workflows/ci.yml"),
        "{reviews:?}"
    );
    assert_eq!(review.run().await.status, "building");
}

#[tokio::test]
async fn a_pr_touching_a_protected_path_needs_a_person_even_on_a_pass() {
    let review = Review::start(2, vec![pass()]).await;
    sqlx::query("UPDATE repos SET protected_paths = '{src/billing}'")
        .execute(review.api.db())
        .await
        .unwrap();
    review.forge.set_names("M\tsrc/billing/charge.rs\n");
    let request = review.request_until("pr_review_unresolved").await;
    assert!(
        request["body"]
            .as_str()
            .unwrap()
            .contains("(src/billing/charge.rs)"),
        "{request}"
    );
    assert_eq!(review.reviews().await[0]["verdict"], "pass");
}

/// A token shape no real credential has: the scan matches on its prefix.
const FAKE_GITHUB_TOKEN: &str = "ghp_FAKEFAKEFAKEFAKEFAKE0000";

#[tokio::test]
async fn a_credential_the_builder_pushed_sends_the_pr_to_a_person_even_on_a_pass() {
    let review = Review::start(2, vec![pass()]).await;
    *review.forge.diff.lock().unwrap() = format!(
        "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n\
         @@ -1,1 +1,2 @@\n one\n+let key = \"{FAKE_GITHUB_TOKEN}\";\n"
    );
    let request = review.request_until("pr_review_unresolved").await;
    let body = request["body"].as_str().unwrap();
    assert!(
        body.contains("a GitHub token on line 2 of src/a.rs"),
        "{request}"
    );
    assert!(body.contains("on GitHub already"), "{request}");
    assert!(!body.contains(FAKE_GITHUB_TOKEN), "{request}");
    assert_eq!(review.reviews().await[0]["verdict"], "pass");
}

#[tokio::test]
async fn a_credential_in_the_pr_description_is_caught_too() {
    let review = Review::start(2, vec![pass()]).await;
    *review.forge.body.lock().unwrap() = format!("Testing with\n{FAKE_GITHUB_TOKEN}");
    let request = review.request_until("pr_review_unresolved").await;
    let body = request["body"].as_str().unwrap();
    assert!(
        body.contains("a GitHub token on line 2 of the PR body"),
        "{request}"
    );
    assert!(!body.contains(FAKE_GITHUB_TOKEN), "{request}");
}

#[tokio::test]
async fn a_diff_too_big_to_scan_whole_says_the_credential_scan_is_incomplete() {
    let review = Review::start(2, vec![pass()]).await;
    *review.forge.diff.lock().unwrap() = format!(
        "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1,1 +1,2 @@\n{}",
        "+filler line of ordinary code\n".repeat(5000)
    );
    let request = review.request_until("pr_review_unresolved").await;
    let body = request["body"].as_str().unwrap();
    assert!(body.contains("Credential scan incomplete"), "{request}");
}

#[tokio::test]
async fn a_credential_the_pr_removes_doesnt_count() {
    let review = Review::start(2, vec![pass()]).await;
    *review.forge.diff.lock().unwrap() = format!(
        "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n\
         @@ -1,2 +1,1 @@\n one\n-let key = \"{FAKE_GITHUB_TOKEN}\";\n"
    );
    review.review_until_shipping().await;
}

#[tokio::test]
async fn a_fix_wanting_a_person_goes_to_the_user_not_the_builder() {
    let review = Review::start(
        2,
        vec![Reply::Answer(answer(
            "fix",
            json!([{ "criterion": 1, "kind": "unmet", "detail": "The page doesn't list devices." }]),
            true,
        ))],
    )
    .await;
    let request = review.request_until("pr_review_unresolved").await;
    assert_eq!(request["title"], "Factory PR needs a person: acme/widget#7");
    assert_eq!(review.run().await.stage.as_deref(), Some("pr_review"));
    assert_eq!(review.build_steps().await, ["done"]);
    assert_eq!(review.events("pr_sent_back").await, 0);
}

#[tokio::test]
async fn a_malformed_answer_counts_as_a_failed_attempt_and_is_retried() {
    let malformed = || Reply::Answer(answer("fix", json!([]), false));
    let review = Review::start(2, vec![malformed(), malformed(), pass()]).await;
    review.review_until_shipping().await;
    let reviews = review.reviews().await;
    assert_eq!(reviews.len(), 2, "{reviews:?}");
    assert!(
        reviews[0]["error"]
            .as_str()
            .unwrap()
            .contains("at least one finding"),
        "{reviews:?}"
    );
    assert_eq!(reviews[1]["verdict"], "pass");
    assert_eq!(reviews[1]["round"], 1);
}

#[tokio::test]
async fn two_malformed_answers_ask_the_user() {
    let malformed = || Reply::Answer(answer("fix", json!([]), false));
    let review = Review::start(2, failed_twice(malformed)).await;
    let request = review.request_until("pr_review_failed").await;
    assert!(
        request["body"]
            .as_str()
            .unwrap()
            .contains("its answer wasn't in the expected shape"),
        "{request}"
    );
    assert_eq!(labels(&request), ["Review again", "Fail the run"]);
}

#[tokio::test]
async fn a_pass_carrying_a_blocking_finding_is_a_bad_answer() {
    let blocking = || {
        Reply::Answer(answer(
            "pass",
            json!([{ "criterion": 1, "kind": "bug", "detail": "It panics on an empty list." }]),
            false,
        ))
    };
    let review = Review::start(2, failed_twice(blocking)).await;
    let request = review.request_until("pr_review_failed").await;
    assert!(
        request["body"]
            .as_str()
            .unwrap()
            .contains("its answer wasn't in the expected shape"),
        "{request}"
    );
    let reviews = review.reviews().await;
    assert_eq!(reviews.len(), 2, "{reviews:?}");
    for r in &reviews {
        assert!(
            r["error"]
                .as_str()
                .unwrap()
                .contains("a pass can't carry an unmet, bug or safety finding"),
            "{reviews:?}"
        );
    }
    assert_eq!(review.run().await.ticket.work_stream_id, None);
}

#[tokio::test]
async fn fail_the_run_from_an_unresolved_review_fails_it() {
    let review = Review::start(0, vec![fix()]).await;
    let request = review.request_until("pr_review_unresolved").await;
    review.bell_until(request["title"].as_str().unwrap()).await;
    let (status, reply) = review
        .answer(&request, json!({ "choice": "Fail the run" }))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let run = review.run().await;
    assert_eq!(run.status, "failed");
    assert_eq!(run.error.as_deref(), Some(FAILED_BY_USER));
    assert!(!review.has_bell(request["title"].as_str().unwrap()).await);
}

#[tokio::test]
async fn fail_the_run_from_a_failed_review_fails_it() {
    let review = Review::start(2, failed_twice(|| Reply::Crash)).await;
    let request = review.request_until("pr_review_failed").await;
    let (status, reply) = review
        .answer(&request, json!({ "choice": "Fail the run" }))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let run = review.run().await;
    assert_eq!(run.status, "failed");
    assert_eq!(run.error.as_deref(), Some(FAILED_BY_USER));
}

#[tokio::test]
async fn review_again_is_refused_once_the_build_workspace_is_gone() {
    let review = Review::start(2, failed_twice(|| Reply::Crash)).await;
    let request = review.request_until("pr_review_failed").await;
    review.forget_workspace().await;
    let (status, body) = review
        .answer(&request, json!({ "choice": "Review again" }))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    // Refused, not settled: the request is still there to fail the run.
    assert_eq!(review.open_request().await.unwrap()["id"], request["id"]);
}

#[tokio::test]
async fn fix_again_is_refused_once_the_build_workspace_is_gone() {
    let review = Review::start(0, vec![fix()]).await;
    let request = review.request_until("pr_review_unresolved").await;
    review.forget_workspace().await;
    let (status, body) = review
        .answer(
            &request,
            json!({ "choice": "Fix again", "answer": "List the devices." }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(review.open_request().await.unwrap()["id"], request["id"]);
    assert_eq!(review.run().await.stage.as_deref(), Some("pr_review"));
}

#[tokio::test]
async fn a_fix_round_cant_report_once_the_runs_pr_closed() {
    let review = Review::start(2, vec![fix()]).await;
    review.review_until_stage("build").await;
    review.set_pr_state("closed").await;
    let refused = review.report_done(None).await;
    assert!(
        matches!(&refused, Err(ReportError::Caller(text)) if text.contains("#41")),
        "{refused:?}"
    );
    assert_eq!(review.run().await.stage.as_deref(), Some("build"));
}

// ---- cancelling, and what a server that died leaves behind ----

#[tokio::test]
async fn cancelling_a_run_in_pr_review_stops_its_reviewer_and_a_late_answer_moves_nothing() {
    let review = Review::start(2, vec![Reply::Gated(reply_value(pass()))]).await;
    review.tick().await;
    let agent_run = review.agent_run_until(0).await;
    review.cancel().await;
    until("the reviewer run to be cancelled", || async {
        (review.agent_run_status(&agent_run).await == "cancelled").then_some(())
    })
    .await;
    assert_eq!(review.reviews().await[0]["error"], "the run ended");

    // A pass that lands anyway, as from a run on another instance.
    sqlx::query("UPDATE agent_runs SET status = 'succeeded', result = $2 WHERE id = $1")
        .bind(Uuid::parse_str(&agent_run).unwrap())
        .bind(reply_value(pass()))
        .execute(review.db())
        .await
        .unwrap();
    advance(&review.api.state, review.run_id).await.unwrap();
    review.tick().await;
    let run = review.run().await;
    assert_eq!(run.status, "cancelled");
    assert_eq!(run.ticket.work_stream_id, None);
    let reviews = review.reviews().await;
    assert_eq!(reviews.len(), 1, "{reviews:?}");
    assert_eq!(reviews[0]["verdict"], Value::Null);
}

#[tokio::test]
async fn cancelling_while_the_reviewer_failed_closes_its_request_and_bell() {
    let review = Review::start(2, failed_twice(|| Reply::Crash)).await;
    let request = review.request_until("pr_review_failed").await;
    let title = request["title"].as_str().unwrap();
    review.bell_until(title).await;
    review.cancel().await;
    assert_eq!(review.run().await.status, "cancelled");
    assert!(review.open_request().await.is_none());
    assert!(!review.has_bell(title).await);
}

#[tokio::test]
async fn a_pr_review_attempt_whose_run_never_registered_fails_after_the_grace() {
    let review = Review::start(2, vec![pass()]).await;
    review.insert_attempt(None, 16, None).await;
    review.review_until_shipping().await;
    let reviews = review.reviews().await;
    assert_eq!(reviews[0]["error"], "the run never started");
    assert_eq!(reviews[1]["verdict"], "pass");
}

#[tokio::test]
async fn a_pr_review_run_that_outlived_its_time_limit_counts_as_failed() {
    let review = Review::start(2, vec![pass()]).await;
    let agent_run = review.insert_agent_run("running").await;
    // Its limit counts from its start, which can come a while after the attempt's.
    review.insert_attempt(Some(agent_run), 55, None).await;
    review.tick().await;
    assert_eq!(review.reviews().await[0]["error"], Value::Null);
    sqlx::query("UPDATE factory_pr_reviews SET created_at = now() - interval '61 minutes'")
        .execute(review.db())
        .await
        .unwrap();
    review.review_until_shipping().await;
    let reviews = review.reviews().await;
    assert!(
        reviews[0]["error"]
            .as_str()
            .unwrap()
            .starts_with("timed out"),
        "{reviews:?}"
    );
    assert_eq!(reviews[1]["verdict"], "pass");
}

#[tokio::test]
async fn a_pr_review_failure_left_mid_settle_is_retried() {
    let review = Review::start(2, vec![pass()]).await;
    review.insert_attempt(None, 1, Some("the run failed")).await;
    review.review_until_shipping().await;
    assert_eq!(review.reviews().await.len(), 2);
}

#[tokio::test]
async fn a_review_whose_build_workspace_is_gone_fails_the_run() {
    let review = Review::start(2, vec![pass()]).await;
    review.forget_workspace().await;
    review.tick().await;
    let run = review.run().await;
    assert_eq!(run.status, "failed");
    assert_eq!(run.error.as_deref(), Some(BUILD_WORKSPACE_GONE));
}

#[tokio::test]
async fn the_context_folder_is_removed_after_a_pass() {
    let review = Review::start(2, vec![pass()]).await;
    review.review_until_shipping().await;
    review.context_dir_gone(1).await;
}

#[tokio::test]
async fn the_context_folder_is_removed_after_a_crash() {
    let review = Review::start(2, failed_twice(|| Reply::Crash)).await;
    review.request_until("pr_review_failed").await;
    review.context_dir_gone(1).await;
    review.context_dir_gone(3).await;
}

// ---- more of shipping ----

#[tokio::test]
async fn an_open_ship_stream_for_the_pr_is_taken_over_and_left_on_cancel() {
    let review = Review::start(2, vec![pass()]).await;
    let theirs = review.user_ship_stream(WorkStreamStatus::Active).await;
    sqlx::query(
        "UPDATE work_streams SET ship = jsonb_set(ship, '{stage}', '\"reviewer\"') WHERE id = $1",
    )
    .bind(theirs)
    .execute(review.db())
    .await
    .unwrap();
    review.review_until_shipping().await;
    let shipped = review.run().await;
    assert_eq!(shipped.ticket.work_stream_id, Some(theirs));
    assert_eq!(shipped.ticket.ship_stage.as_deref(), Some("reviewer"));
    assert!(!review.stream_owned().await);

    review.cancel().await;
    assert_eq!(review.run().await.status, "cancelled");
    assert_eq!(review.status_of_stream(theirs).await, "active");
}

#[tokio::test]
async fn a_dropped_or_done_ship_stream_isnt_taken_over() {
    let review = Review::start(2, vec![pass()]).await;
    let dropped = review.user_ship_stream(WorkStreamStatus::Dropped).await;
    let done = review.user_ship_stream(WorkStreamStatus::Done).await;
    review.review_until_shipping().await;
    let stream = review.run().await.ticket.work_stream_id.unwrap();
    assert_ne!(stream, dropped);
    assert_ne!(stream, done);
    assert!(review.stream_owned().await);
}

#[tokio::test]
async fn stopping_a_stalled_run_hands_it_off_and_drops_its_stream() {
    let review = Review::start(2, vec![pass()]).await;
    review.review_until_shipping().await;
    review.stall().await;
    let request = review.request_until("ship_stalled").await;
    review.bell_until(request["title"].as_str().unwrap()).await;
    let (status, body) = review
        .answer(&request, json!({ "choice": "Merge it" }))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, body) = review.answer(&request, json!({})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let (status, reply) = review
        .answer(&request, json!({ "choice": "Stop the run" }))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["handedOff"], true);
    assert_eq!(review.run().await.status, "handed_off");
    assert_eq!(review.stream_status().await, "dropped");
    assert!(!review.has_bell(request["title"].as_str().unwrap()).await);
}

#[tokio::test]
async fn failing_the_run_when_its_stream_ended_fails_it() {
    let review = Review::start(2, vec![pass()]).await;
    review.review_until_shipping().await;
    let stream = review.run().await.ticket.work_stream_id.unwrap();
    sqlx::query("UPDATE work_streams SET status = 'dropped' WHERE id = $1")
        .bind(stream)
        .execute(review.db())
        .await
        .unwrap();
    let request = review.request_until("stream_dropped").await;
    let (status, reply) = review
        .answer(&request, json!({ "choice": "Fail the run" }))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["failed"], true);
    let run = review.run().await;
    assert_eq!(run.status, "failed");
    assert_eq!(run.error.as_deref(), Some(FAILED_BY_USER));
}

#[tokio::test]
async fn queueing_again_after_the_line_went_ends_the_run_and_says_why() {
    let review = Review::start(2, vec![pass()]).await;
    review.review_until_shipping().await;
    review.set_pr_state("closed").await;
    let request = review.request_until("pr_closed").await;
    let (status, body) = review
        .api
        .core("set_factory_lines", json!({ "lines": [] }))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, reply) = review
        .answer(&request, json!({ "choice": "Queue it again" }))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["ended"], true);
    let reason = reply["requeueRefused"].as_str().unwrap();
    let run = review.run().await;
    assert_eq!(run.status, "closed");
    assert_eq!(
        run.error.as_deref(),
        Some(format!("Couldn't queue the ticket again: {reason}").as_str())
    );
    assert_eq!(review.stream_status().await, "dropped");
    assert_eq!(review.events("requeue_refused").await, 1);
}

#[tokio::test]
async fn queueing_again_after_the_pr_merged_is_refused_and_queues_nothing() {
    let review = Review::start(2, vec![pass()]).await;
    review.review_until_shipping().await;
    review.set_pr_state("closed").await;
    let request = review.request_until("pr_closed").await;
    // The PR is reopened and merged before the user answers.
    review.set_pr_state("merged").await;
    review.tick().await;
    assert_eq!(review.run().await.status, "merged");

    let (status, body) = review
        .answer(&request, json!({ "choice": "Queue it again" }))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let runs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM factory_runs WHERE source_number = 7")
        .fetch_one(review.db())
        .await
        .unwrap();
    assert_eq!(runs, 1);
}

#[tokio::test]
async fn a_merge_while_a_ship_request_is_open_closes_it_and_its_bell() {
    let review = Review::start(2, vec![pass()]).await;
    review.review_until_shipping().await;
    review.stall().await;
    let request = review.request_until("ship_stalled").await;
    let title = request["title"].as_str().unwrap();
    review.bell_until(title).await;
    review.set_pr_state("merged").await;
    review.tick().await;
    assert_eq!(review.run().await.status, "merged");
    assert!(review.open_request().await.is_none());
    assert!(!review.has_bell(title).await);
}

#[tokio::test]
async fn a_public_repos_builder_cant_recall_while_its_pr_ships() {
    let review = Review::start(2, vec![pass()]).await;
    sqlx::query("UPDATE factory_tickets SET repo_private = false WHERE run_id = $1")
        .bind(review.run_id)
        .execute(review.db())
        .await
        .unwrap();
    review.review_until_shipping().await;
    let mcp = Mcp::on_api(Api {
        state: review.api.state.clone(),
        token: review.api.token.clone(),
    });
    let terminal = mcp.terminal_of(&review.workspace.to_string());
    let tools = mcp.list_tools(&terminal).await;
    for hidden in ["recall", "list_memories", "remember"] {
        assert!(!tools.iter().any(|t| t == hidden), "{hidden}: {tools:?}");
    }

    review.set_pr_state("merged").await;
    review.tick().await;
    assert_eq!(review.run().await.status, "merged");
    let tools = mcp.list_tools(&terminal).await;
    for offered in ["recall", "list_memories", "remember"] {
        assert!(tools.iter().any(|t| t == offered), "{offered}: {tools:?}");
    }
}

#[tokio::test]
async fn a_pr_review_attempt_gets_time_to_fetch_before_it_counts_as_never_started() {
    let review = Review::start(2, vec![pass()]).await;
    review.insert_attempt(None, 3, None).await;
    review.tick().await;
    let reviews = review.reviews().await;
    assert_eq!(reviews.len(), 1, "{reviews:?}");
    assert_eq!(reviews[0]["error"], Value::Null);
}

#[tokio::test]
async fn a_pass_waits_while_github_cant_confirm_the_head() {
    let review = Review::start(2, vec![Reply::Gated(reply_value(pass()))]).await;
    review.tick().await;
    let agent_run = review.agent_run_until(0).await;
    review.forge.set_down(true);
    review.release(1);
    until("the reviewer to finish", || async {
        (review.agent_run_status(&agent_run).await == "succeeded").then_some(())
    })
    .await;
    review.tick().await;
    review.tick().await;
    let reviews = review.reviews().await;
    assert_eq!(reviews.len(), 1, "{reviews:?}");
    assert_eq!(
        reviews[0]["error"],
        Value::Null,
        "not the reviewer's failure"
    );
    assert_eq!(reviews[0]["verdict"], Value::Null);
    assert_eq!(review.run().await.stage.as_deref(), Some("pr_review"));

    review.forge.set_down(false);
    review.review_until_shipping().await;
    let reviews = review.reviews().await;
    assert_eq!(reviews.len(), 1, "{reviews:?}");
    assert_eq!(reviews[0]["verdict"], "pass");
}

#[tokio::test]
async fn a_merge_github_reports_ends_the_run_when_the_poller_missed_it() {
    let review = Review::start(2, vec![pass()]).await;
    review.review_until_shipping().await;
    let stream = review.run().await.ticket.work_stream_id.unwrap();
    // The workspace was archived, so its PR row still says open.
    review.forge.set_merged();
    sqlx::query("UPDATE work_streams SET status = 'done' WHERE id = $1")
        .bind(stream)
        .execute(review.db())
        .await
        .unwrap();
    review
        .tick_until("the run to end as merged", |run| run.status == "merged")
        .await;
    assert!(review.open_request().await.is_none());
}

#[tokio::test]
async fn a_stream_the_factory_left_from_a_failed_hand_off_is_taken_over_as_its_own() {
    let review = Review::start(2, vec![pass()]).await;
    review.review_until_shipping().await;
    let stream = review.run().await.ticket.work_stream_id.unwrap();
    // As if the hand-off's commit had failed after the stream was made.
    sqlx::query(
        "UPDATE factory_tickets SET work_stream_id = NULL, work_stream_owned = false,
                ship_stage = NULL, ship_stage_changed_at = NULL
         WHERE run_id = $1",
    )
    .bind(review.run_id)
    .execute(review.db())
    .await
    .unwrap();
    review
        .tick_until("the stream to be taken over", |run| {
            run.ticket.work_stream_id.is_some()
        })
        .await;
    assert_eq!(review.run().await.ticket.work_stream_id, Some(stream));
    assert!(review.stream_owned().await);
}

impl Review {
    /// The repo's id and primary clone.
    async fn repo(&self) -> (Uuid, PathBuf) {
        let (id, path): (Uuid, String) = sqlx::query_as(
            "SELECT r.id, r.primary_clone_path FROM repos r
             JOIN factory_tickets t ON t.repo_id = r.id WHERE t.run_id = $1",
        )
        .bind(self.run_id)
        .fetch_one(self.db())
        .await
        .unwrap();
        (id, PathBuf::from(path))
    }
}

#[tokio::test]
async fn the_reviewers_git_reads_a_server_owned_repo_never_the_clone() {
    let review = Review::start(2, vec![pass()]).await;
    review.review_until_shipping().await;
    let (repo_id, clone) = review.repo().await;
    let calls = review.forge.calls.lock().unwrap().clone();
    let repo = calls[0].1.clone().unwrap();
    assert!(
        repo.ends_with(format!("factory/snapshots/{repo_id}")),
        "{repo:?}"
    );
    let git_dir = format!("--git-dir={}", repo.join(".git").display());
    let clone_text = clone.to_string_lossy().into_owned();
    for (args, cwd) in &calls {
        assert_eq!(cwd.as_deref(), Some(repo.as_path()), "{args:?}");
        assert!(!args.iter().any(|a| a.contains(&clone_text)), "{args:?}");
        if args[0] == "init" {
            assert_eq!(args[1..3], ["--bare", "--quiet"]);
            continue;
        }
        assert_eq!(args[0], git_dir, "{args:?}");
        assert!(args.iter().any(|a| a == "--bare"), "{args:?}");
        assert!(
            args.iter()
                .any(|a| a == "--attr-source=4b825dc642cb6eb9a060e54bf8d69288fbee4904"),
            "{args:?}"
        );
    }
    let fetch = calls
        .iter()
        .find(|(args, _)| args.iter().any(|a| a == "fetch"))
        .unwrap();
    let tail: Vec<&str> = fetch.0.iter().map(String::as_str).rev().take(4).collect();
    assert_eq!(
        tail,
        [
            "+refs/heads/main:refs/factory/base/main",
            "+refs/pull/41/head:refs/factory/pull/41",
            "git@github.com:acme/widget.git",
            "--",
        ]
    );
    let archive = calls
        .iter()
        .find(|(args, _)| args.iter().any(|a| a == "archive"))
        .unwrap();
    assert!(archive.0.iter().any(|a| a == "--worktree-attributes"));
    let merge_base = calls
        .iter()
        .find(|(args, _)| args.iter().any(|a| a == "merge-base"))
        .unwrap();
    assert!(merge_base.0.iter().any(|a| a == BASE), "{merge_base:?}");
    let node_id: Option<String> =
        sqlx::query_scalar("SELECT pr_node_id FROM factory_tickets WHERE run_id = $1")
            .bind(review.run_id)
            .fetch_one(review.db())
            .await
            .unwrap();
    assert_eq!(node_id.as_deref(), Some("PR_kwDOfactory41"));
}

#[tokio::test]
async fn the_export_leaves_out_links_and_refuses_a_tree_past_the_cap() {
    let review = Review::start(2, vec![pass()]).await;
    *review.forge.tree.lock().unwrap() =
        "100644 blob aa       16\tsrc/a.rs\x00120000 blob bb        5\tA\0".into();
    review.review_until_shipping().await;
    let calls = review.forge.calls.lock().unwrap().clone();
    let archive = calls
        .iter()
        .find(|(args, _)| args.iter().any(|a| a == "archive"))
        .unwrap();
    assert!(
        archive.0.iter().any(|a| a == ":(exclude,literal)A"),
        "{archive:?}"
    );

    let big = Review::start(2, vec![]).await;
    *big.forge.tree.lock().unwrap() = "100644 blob aa 600000000\tbig.bin\0".into();
    big.request_until("pr_review_failed").await;
    let reviews = big.reviews().await;
    assert!(
        reviews[0]["error"].as_str().unwrap().contains("too big"),
        "{reviews:?}"
    );
    let archived = big
        .forge
        .calls
        .lock()
        .unwrap()
        .iter()
        .any(|(args, _)| args.iter().any(|a| a == "archive"));
    assert!(!archived, "nothing past the cap is written");
}

#[tokio::test]
async fn a_pr_targeting_another_branch_isnt_reviewed() {
    let review = Review::start(2, vec![]).await;
    *review.forge.base_ref.lock().unwrap() = "release".into();
    review.request_until("pr_review_failed").await;
    let reviews = review.reviews().await;
    assert!(
        reviews[0]["error"]
            .as_str()
            .unwrap()
            .contains("targets release rather than the run's branch, main"),
        "{reviews:?}"
    );
}

#[tokio::test]
async fn a_pr_retargeted_during_its_review_isnt_passed() {
    let review = Review::start(2, vec![Reply::Gated(reply_value(pass())), pass()]).await;
    review.tick().await;
    review.agent_run_until(0).await;
    *review.forge.base_ref.lock().unwrap() = "release".into();
    review.release(1);
    let request = review.request_until("pr_review_failed").await;
    assert!(request["body"].as_str().is_some());
    let reviews = review.reviews().await;
    assert_eq!(
        reviews[0]["error"],
        "the PR's head or base branch moved during the review"
    );
    // The review it goes back for refuses the new base.
    assert!(
        reviews[1]["error"]
            .as_str()
            .unwrap()
            .contains("targets release"),
        "{reviews:?}"
    );
}

#[tokio::test]
async fn a_pr_retargeted_while_it_ships_asks_without_the_poller() {
    let review = Review::start(2, vec![pass()]).await;
    review.review_until_shipping().await;
    review.set_polled_head(HEAD).await;
    review.tick().await;
    assert!(review.open_request().await.is_none());
    *review.forge.base_ref.lock().unwrap() = "release".into();
    sqlx::query("UPDATE factory_tickets SET pr_checked_at = NULL WHERE run_id = $1")
        .bind(review.run_id)
        .execute(review.db())
        .await
        .unwrap();
    let request = review.request_until("pr_head_changed").await;
    let body = request["body"].as_str().unwrap();
    assert!(body.contains("on main"), "{body}");
    assert!(body.contains("on release"), "{body}");
    assert!(
        body.contains(
            "The PR now targets release, not main, the branch the run was built against."
        ),
        "{body}"
    );
}

#[tokio::test]
async fn a_submodule_bump_or_a_path_git_would_quote_needs_a_person() {
    let review = Review::start(2, vec![pass()]).await;
    review
        .forge
        .set_names("MG\tvendor/lib\nA\t.github/workflows/c\u{e9}\t.yml\n");
    let request = review.request_until("pr_review_unresolved").await;
    let body = request["body"].as_str().unwrap();
    assert!(body.contains("submodules (vendor/lib)"), "{body}");
    assert!(body.contains("CI config"), "{body}");
}

#[tokio::test]
async fn a_tampered_clone_stops_the_review_before_any_fetch() {
    let review = Review::start(2, vec![]).await;
    let clone = tempfile::tempdir().unwrap();
    sqlx::query(
        "UPDATE repos SET primary_clone_path = $2
         WHERE id = (SELECT repo_id FROM factory_tickets WHERE run_id = $1)",
    )
    .bind(review.run_id)
    .bind(clone.path().to_string_lossy().as_ref())
    .execute(review.db())
    .await
    .unwrap();
    let git_dir = clone.path().join(".git");
    std::fs::create_dir_all(&git_dir).unwrap();
    std::fs::write(git_dir.join("commondir"), "/elsewhere\n").unwrap();
    let request = review.request_until("pr_review_failed").await;
    assert!(
        request["body"].as_str().unwrap().contains("couldn't start"),
        "{request}"
    );
    let reviews = review.reviews().await;
    assert!(
        reviews[0]["error"]
            .as_str()
            .unwrap()
            .contains("signs of tampering"),
        "{reviews:?}"
    );
    let fetched = review
        .forge
        .calls
        .lock()
        .unwrap()
        .iter()
        .any(|(args, _)| args.iter().any(|a| a == "fetch"));
    assert!(!fetched);
}

impl Review {
    /// The PR's head as the workspace poller stores it.
    async fn set_polled_head(&self, sha: &str) {
        sqlx::query(
            "UPDATE workspace_repo_pr SET head_sha = $2
             WHERE pr_number = 41 AND workspace_repo_id IN
                (SELECT id FROM workspace_repos WHERE workspace_id = $1)",
        )
        .bind(self.workspace)
        .bind(sha)
        .execute(self.db())
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn a_pr_that_changes_after_review_asks_and_ships_only_the_head_shown() {
    let review = Review::start(2, vec![pass()]).await;
    review.review_until_shipping().await;
    let run = review.run_json().await;
    assert_eq!(run["shippedHeadSha"], HEAD, "{run}");
    review.set_polled_head(HEAD).await;
    review.tick().await;
    assert!(review.open_request().await.is_none());

    review.forge.set_head(NEW_HEAD);
    review.set_polled_head(NEW_HEAD).await;
    let request = review.request_until("pr_head_changed").await;
    assert_eq!(
        request["title"],
        "Factory PR changed after review: acme/widget#7"
    );
    assert!(
        request["body"]
            .as_str()
            .unwrap()
            .contains("read 0123456 on main; the PR is now at 89abcde on main"),
        "{request}"
    );
    // GitHub moves again before the answer: what ships is what was shown.
    const THIRD_HEAD: &str = "fedcba9876543210fedcba9876543210fedcba98";
    review.forge.set_head(THIRD_HEAD);
    let (status, body) = review
        .answer(&request, json!({ "choice": "Ship it as is" }))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["shipped"], true);
    let run = review.run().await;
    assert_eq!(run.status, "pr_open");
    assert_eq!(run.ticket.shipped_head_sha.as_deref(), Some(NEW_HEAD));
    let again = review.request_until("pr_head_changed").await;
    assert_ne!(again["id"], request["id"]);
    assert!(
        again["body"].as_str().unwrap().contains("now at fedcba9"),
        "{again}"
    );
}

#[tokio::test]
async fn a_pr_that_changes_after_review_can_go_back_to_the_reviewer() {
    let review = Review::start(2, vec![pass()]).await;
    review.review_until_shipping().await;
    let stream = review.run().await.ticket.work_stream_id;
    review.forge.set_head(NEW_HEAD);
    review.set_polled_head(NEW_HEAD).await;
    let request = review.request_until("pr_head_changed").await;
    review.queue_replies(vec![pass()]);
    let (status, body) = review
        .answer(&request, json!({ "choice": "Review again" }))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["reviewingAgain"], true);
    review.review_until_shipping().await;
    let run = review.run().await;
    assert_eq!(run.ticket.shipped_head_sha.as_deref(), Some(NEW_HEAD));
    assert_eq!(run.ticket.work_stream_id, stream, "the ship stream stays");
    let reviews = review.reviews().await;
    assert_eq!(reviews.len(), 2, "{reviews:?}");
    assert_eq!(reviews[1]["headSha"], NEW_HEAD);
}

#[tokio::test]
async fn a_poller_behind_the_reviewed_head_doesnt_ask() {
    let review = Review::start(2, vec![Reply::Gated(reply_value(pass())), pass()]).await;
    review.tick().await;
    review.agent_run_until(0).await;
    review.forge.set_head(NEW_HEAD);
    review.release(1);
    review.review_until_shipping().await;
    assert_eq!(
        review.run().await.ticket.shipped_head_sha.as_deref(),
        Some(NEW_HEAD)
    );
    // The poller still has the old head; GitHub has the reviewed one.
    review.tick().await;
    review.tick().await;
    assert!(review.open_request().await.is_none());
}

#[tokio::test]
async fn a_pass_waiting_an_hour_on_github_rings_once_and_clears_when_it_settles() {
    let review = Review::start(2, vec![Reply::Gated(reply_value(pass()))]).await;
    review.tick().await;
    let agent_run = review.agent_run_until(0).await;
    review.forge.set_down(true);
    review.release(1);
    until("the reviewer to finish", || async {
        (review.agent_run_status(&agent_run).await == "succeeded").then_some(())
    })
    .await;
    let title = "Factory PR review waiting on GitHub: acme/widget#7";
    review.tick().await;
    assert!(!review.has_bell(title).await, "not before the hour");

    sqlx::query("UPDATE agent_runs SET finished_at = now() - interval '61 minutes' WHERE id = $1")
        .bind(Uuid::parse_str(&agent_run).unwrap())
        .execute(review.db())
        .await
        .unwrap();
    review.tick().await;
    assert!(review.has_bell(title).await);
    review.tick().await;
    let items: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM attention_items WHERE title = $1")
        .bind(title)
        .fetch_one(review.db())
        .await
        .unwrap();
    assert_eq!(items, 1);
    assert!(review.open_request().await.is_none(), "no request");
    assert_eq!(
        review.run().await.status,
        "building",
        "the run doesn't fail"
    );

    review.forge.set_down(false);
    review.review_until_shipping().await;
    assert!(!review.has_bell(title).await);
}

#[tokio::test]
async fn a_dropped_stream_request_ends_the_run_when_github_reports_a_merge() {
    let review = Review::start(2, vec![pass()]).await;
    review.review_until_shipping().await;
    let stream = review.run().await.ticket.work_stream_id.unwrap();
    sqlx::query("UPDATE work_streams SET status = 'dropped' WHERE id = $1")
        .bind(stream)
        .execute(review.db())
        .await
        .unwrap();
    review.request_until("stream_dropped").await;
    review.forge.set_merged();
    review
        .tick_until("the run to end as merged", |run| run.status == "merged")
        .await;
    assert!(review.open_request().await.is_none());
    assert!(
        !review
            .has_bell("Factory PR's ship stream ended: acme/widget#7")
            .await
    );
}

#[tokio::test]
async fn a_dropped_stream_request_becomes_a_closed_pr_request_when_github_reports_a_close() {
    let review = Review::start(2, vec![pass()]).await;
    review.review_until_shipping().await;
    let stream = review.run().await.ticket.work_stream_id.unwrap();
    sqlx::query("UPDATE work_streams SET status = 'dropped' WHERE id = $1")
        .bind(stream)
        .execute(review.db())
        .await
        .unwrap();
    review.request_until("stream_dropped").await;
    review.forge.set_closed();
    review.tick().await;
    let request = review.request_until("pr_closed").await;
    assert_eq!(request["title"], "Factory PR closed: acme/widget#7");
    assert!(
        !review
            .has_bell("Factory PR's ship stream ended: acme/widget#7")
            .await
    );
    // Read at most every few minutes.
    let checked: bool = sqlx::query_scalar(
        "SELECT pr_checked_at IS NOT NULL FROM factory_tickets WHERE run_id = $1",
    )
    .bind(review.run_id)
    .fetch_one(review.db())
    .await
    .unwrap();
    assert!(checked);
}

/// A body every merge route takes; the ordinary ones ignore the extra fields.
fn merge_request(head: &str) -> Value {
    json!({ "method": "SQUASH", "headSha": head, "baseRef": "main", "rules": [] })
}

#[tokio::test]
async fn yarvis_wont_merge_a_factory_pr_that_changed_after_review() {
    let review = Review::start(2, vec![pass()]).await;
    review.review_until_shipping().await;
    let refused = |status: StatusCode, body: &Value| {
        status == StatusCode::CONFLICT
            && body["error"]
                .as_str()
                .is_some_and(|e| e.contains("changed after its review"))
    };
    for route in ["merge", "auto-merge", "merge-bypass"] {
        let path = format!("/api/github/pr/acme/widget/41/{route}");
        let (status, body) = review
            .api
            .call("POST", &path, Some(merge_request(NEW_HEAD)))
            .await;
        assert!(refused(status, &body), "{route}: {status} {body}");
        // The reviewed head gets past the guard to GitHub.
        let (status, body) = review
            .api
            .call("POST", &path, Some(merge_request(HEAD)))
            .await;
        assert!(!refused(status, &body), "{route}: {status} {body}");
    }

    review.forge.set_head(NEW_HEAD);
    review.set_polled_head(NEW_HEAD).await;
    review.request_until("pr_head_changed").await;
    let (status, body) = review
        .api
        .call(
            "POST",
            "/api/github/pr/acme/widget/41/merge",
            Some(json!({ "headSha": HEAD })),
        )
        .await;
    assert!(
        refused(status, &body),
        "an open request blocks: {status} {body}"
    );
}

#[tokio::test]
async fn yarvis_wont_merge_a_factory_pr_mid_build_or_mid_review() {
    let review = Review::start(2, vec![pass()]).await;
    review.review_until_shipping().await;
    sqlx::query(
        "WITH run AS (UPDATE factory_runs SET status = 'building' WHERE id = $1)
         UPDATE factory_tickets SET status = 'pr_review' WHERE run_id = $1",
    )
    .bind(review.run_id)
    .execute(review.db())
    .await
    .unwrap();
    for route in ["merge", "auto-merge", "merge-bypass"] {
        let path = format!("/api/github/pr/acme/widget/41/{route}");
        let (status, body) = review
            .api
            .call("POST", &path, Some(merge_request(HEAD)))
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "{route}: {body}");
        assert!(
            body["error"]
                .as_str()
                .is_some_and(|e| e.contains("still building or reviewing")),
            "{route}: {body}"
        );
    }
}

#[tokio::test]
async fn merging_a_factory_pr_needs_the_approve_scope() {
    let review = Review::start(2, vec![pass()]).await;
    review.review_until_shipping().await;
    let chat = review.api.token_with(&[Scope::Read, Scope::Chat]).await;
    for route in ["merge", "auto-merge"] {
        let path = format!("/api/github/pr/acme/widget/41/{route}");
        let (status, body) = review
            .api
            .call_as(Some(&chat), "POST", &path, Some(json!({ "headSha": HEAD })))
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{route}: {body}");
        // A PR no factory run opened is the chat device's to merge.
        let other = format!("/api/github/pr/acme/widget/99/{route}");
        let (status, body) = review
            .api
            .call_as(
                Some(&chat),
                "POST",
                &other,
                Some(json!({ "headSha": HEAD })),
            )
            .await;
        assert_ne!(status, StatusCode::FORBIDDEN, "{route}: {body}");
    }
}

/// GitHub's merge side of the PR, for a line that merges its own PRs.
#[derive(Clone)]
struct MergeSide {
    /// The one check's conclusion.
    check: Arc<Mutex<&'static str>>,
    draft: Arc<Mutex<bool>>,
    /// Why GitHub refuses the merge, when it does.
    refusal: Arc<Mutex<Option<&'static str>>>,
    /// `ready`, or `merge` with its method and head, in order.
    log: Arc<Mutex<Vec<String>>>,
    /// The state of the one human review, when there is one.
    review: Arc<Mutex<Option<&'static str>>>,
    /// Marking the PR ready fails.
    ready_fails: Arc<Mutex<bool>>,
}

impl MergeSide {
    fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }

    fn reply(&self, forge: &Forge, body: &Value) -> axum::response::Response {
        let query = body["query"].as_str().unwrap_or_default();
        let vars = &body["variables"];
        let data = if query.contains("markPullRequestReadyForReview") {
            if *self.ready_fails.lock().unwrap() {
                return json_reply(200, &json!({ "errors": [{ "message": "Not allowed" }] }));
            }
            *self.draft.lock().unwrap() = false;
            self.log.lock().unwrap().push("ready".into());
            json!({ "markPullRequestReadyForReview": { "clientMutationId": null } })
        } else if query.contains("mergePullRequest") {
            if let Some(why) = *self.refusal.lock().unwrap() {
                return json_reply(200, &json!({ "errors": [{ "message": why }] }));
            }
            self.log.lock().unwrap().push(format!(
                "merge {} {}",
                vars["method"].as_str().unwrap(),
                vars["head"].as_str().unwrap()
            ));
            forge.set_merged();
            json!({ "mergePullRequest": { "clientMutationId": null } })
        } else if query.contains("object(oid:") {
            json!({ "repository": { "object": {
                "oid": vars["oid"],
                "statusCheckRollup": { "contexts": { "nodes": [{
                    "__typename": "CheckRun",
                    "status": "COMPLETED",
                    "conclusion": *self.check.lock().unwrap(),
                }] } }
            } } })
        } else {
            let merged = *forge.merged.lock().unwrap();
            let reviews: Vec<Value> = (*self.review.lock().unwrap())
                .iter()
                .map(|state| json!({ "state": state }))
                .collect();
            json!({ "repository": {
                "mergeCommitAllowed": true,
                "squashMergeAllowed": false,
                "rebaseMergeAllowed": true,
                "pullRequest": {
                    "id": "PR_node",
                    "state": if merged { "MERGED" } else { "OPEN" },
                    "merged": merged,
                    "mergeStateStatus": "CLEAN",
                    "isDraft": *self.draft.lock().unwrap(),
                    "baseRefName": *forge.base_ref.lock().unwrap(),
                    "headRefOid": forge.head(),
                    "latestOpinionatedReviews": { "nodes": reviews },
                }
            } })
        };
        json_reply(200, &json!({ "data": data }))
    }
}

impl Review {
    /// Sets how the line merges, as it is now and as the run was queued with.
    async fn set_merge(&self, now: &str, queued: &str) {
        let mut line: Value = serde_json::to_value(self.run().await.line().unwrap()).unwrap();
        line["merge"] = json!(queued);
        sqlx::query("UPDATE factory_runs SET line_config = $2 WHERE id = $1")
            .bind(self.run_id)
            .bind(&line)
            .execute(self.db())
            .await
            .unwrap();
        line["merge"] = json!(now);
        let (status, body) = self
            .api
            .core("set_factory_lines", json!({ "lines": [line] }))
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    /// Puts the run on a line that merges its own PRs.
    async fn merges_itself(&self) -> MergeSide {
        self.set_merge("auto", "auto").await;
        let side = MergeSide {
            check: Arc::new(Mutex::new("SUCCESS")),
            draft: Arc::new(Mutex::new(true)),
            refusal: Arc::new(Mutex::new(None)),
            log: Arc::new(Mutex::new(Vec::new())),
            review: Arc::new(Mutex::new(None)),
            ready_fails: Arc::new(Mutex::new(false)),
        };
        let (forge, github) = (self.forge.clone(), side.clone());
        self.github.answer(move |seen| match seen.path.as_str() {
            "/repos/acme/widget/pulls/41" => forge.pr_reply(41),
            "/graphql" => github.reply(&forge, &seen.body),
            _ => json_reply(500, &json!({ "message": "use REST" })),
        });
        side
    }

    /// Ticks as if everything about the shipping PR were `minutes` older.
    async fn tick_after(&self, minutes: i32) {
        sqlx::query(
            "UPDATE factory_tickets SET pr_checked_at = pr_checked_at - make_interval(mins => $2),
                    pr_ready_at = pr_ready_at - make_interval(mins => $2),
                    ship_stage_changed_at = ship_stage_changed_at - make_interval(mins => $2)
             WHERE run_id = $1",
        )
        .bind(self.run_id)
        .bind(minutes)
        .execute(self.db())
        .await
        .unwrap();
        self.tick().await;
    }

    async fn tick_later(&self) {
        self.tick_after(10).await;
    }

    /// The text of the pending bell about the PR.
    async fn pr_bell(&self) -> Option<String> {
        sqlx::query_scalar(
            "SELECT body FROM attention_items WHERE title = $1 AND status = 'pending'",
        )
        .bind(PR_READY_BELL)
        .fetch_optional(self.db())
        .await
        .unwrap()
    }
}

const PR_READY_BELL: &str = "Factory PR ready: acme/widget#41";

#[tokio::test]
async fn a_line_that_merges_its_prs_marks_a_passed_one_ready_then_merges_it() {
    let review = Review::start(2, vec![pass()]).await;
    let github = review.merges_itself().await;
    review.review_until_shipping().await;
    review.tick().await;
    assert_eq!(github.log(), ["ready"], "CI gets time to start");
    review.tick_later().await;
    // The repo doesn't allow squashing.
    assert_eq!(github.log(), ["ready", &format!("merge MERGE {HEAD}")]);
    assert_eq!(review.run().await.status, "merged");
    assert!(!review.has_bell(PR_READY_BELL).await);
}

#[tokio::test]
async fn a_failed_check_holds_the_merge_and_rings_once_until_it_passes() {
    let review = Review::start(2, vec![pass()]).await;
    let github = review.merges_itself().await;
    *github.check.lock().unwrap() = "FAILURE";
    review.review_until_shipping().await;
    review.tick().await;
    review.tick_later().await;
    review.tick_later().await;
    assert_eq!(github.log(), ["ready"]);
    assert!(review.has_bell(PR_READY_BELL).await);
    assert_eq!(review.events("auto_merge_waiting").await, 1);

    *github.check.lock().unwrap() = "SUCCESS";
    review.tick_later().await;
    assert_eq!(review.run().await.status, "merged");
    assert!(!review.has_bell(PR_READY_BELL).await);
}

#[tokio::test]
async fn a_merge_github_goes_on_refusing_leaves_the_pr_to_the_user() {
    let review = Review::start(2, vec![pass()]).await;
    let github = review.merges_itself().await;
    *github.refusal.lock().unwrap() = Some("Merges are frozen");
    review.review_until_shipping().await;
    review.tick().await;
    review.tick_later().await;
    assert_eq!(review.pr_bell().await, None, "one refusal can pass");
    review.tick_after(60).await;
    assert_eq!(review.run().await.status, "pr_open");
    let bell = review.pr_bell().await.unwrap();
    assert!(bell.contains("Merges are frozen"), "{bell}");
}

#[tokio::test]
async fn a_pr_yarvis_cant_mark_ready_goes_to_the_user_after_an_hour() {
    let review = Review::start(2, vec![pass()]).await;
    let github = review.merges_itself().await;
    *github.ready_fails.lock().unwrap() = true;
    review.review_until_shipping().await;
    review.tick().await;
    assert_eq!(review.pr_bell().await, None);
    review.tick_after(61).await;
    let bell = review.pr_bell().await.unwrap();
    assert!(bell.contains("mark it ready"), "{bell}");
}

#[tokio::test]
async fn a_reviewer_asking_for_changes_holds_the_merge() {
    let review = Review::start(2, vec![pass()]).await;
    let github = review.merges_itself().await;
    review.review_until_shipping().await;
    review.tick().await;
    *github.review.lock().unwrap() = Some("CHANGES_REQUESTED");
    review.tick_later().await;
    assert_eq!(github.log(), ["ready"]);
    let bell = review.pr_bell().await.unwrap();
    assert!(bell.contains("asked for changes"), "{bell}");
}

#[tokio::test]
async fn a_stalled_pr_still_merges_once_it_can() {
    let review = Review::start(2, vec![pass()]).await;
    let github = review.merges_itself().await;
    *github.refusal.lock().unwrap() = Some("Review required");
    review.review_until_shipping().await;
    review.tick().await;
    review.tick_after(49 * 60).await;
    assert_eq!(
        review.open_request().await.unwrap()["purpose"],
        "ship_stalled"
    );
    *github.refusal.lock().unwrap() = None;
    review.tick_later().await;
    assert_eq!(review.run().await.status, "merged");
    assert!(review.open_request().await.is_none());
}

#[tokio::test]
async fn a_pr_the_review_sent_to_the_user_never_merges_itself() {
    let review = Review::start(2, vec![pass()]).await;
    let github = review.merges_itself().await;
    review.forge.set_names("M\t.github/workflows/ci.yml\n");
    let request = review.request_until("pr_review_unresolved").await;
    let (status, body) = review
        .answer(&request, json!({ "choice": "Ship it as is" }))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    review.review_until_shipping().await;
    review.tick().await;
    review.tick_later().await;
    assert!(github.log().is_empty(), "{:?}", github.log());
    assert!(review.has_bell(PR_READY_BELL).await);
}

#[tokio::test]
async fn a_pr_the_user_sent_back_to_the_builder_never_merges_itself() {
    let review = Review::start(0, vec![fix(), pass()]).await;
    let github = review.merges_itself().await;
    let request = review.request_until("pr_review_unresolved").await;
    let (status, body) = review
        .answer(
            &request,
            json!({ "choice": "Fix again", "answer": "List the devices." }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    review.forge.set_head(NEW_HEAD);
    review.report_done(None).await.unwrap();
    review.review_until_shipping().await;
    review.tick().await;
    review.tick_later().await;
    assert!(github.log().is_empty(), "{:?}", github.log());
    assert!(review.has_bell(PR_READY_BELL).await);
}

#[tokio::test]
async fn turning_the_setting_off_or_the_pr_back_to_draft_stops_the_merge() {
    let review = Review::start(2, vec![pass()]).await;
    let github = review.merges_itself().await;
    review.review_until_shipping().await;
    review.tick().await;
    *github.draft.lock().unwrap() = true;
    review.tick_later().await;
    *github.draft.lock().unwrap() = false;
    review.set_merge("ask", "auto").await;
    review.tick_later().await;
    assert_eq!(github.log(), ["ready"]);
    assert_eq!(review.run().await.status, "pr_open");
    let bell = review.pr_bell().await.unwrap();
    assert!(bell.contains("no longer merges its own"), "{bell}");
}

const AZURE_CLONE: &str = "https://dev.azure.com/acme/Shop/_git/widget";
const AZURE_PR: &str = "https://dev.azure.com/acme/Shop/_git/widget/pullrequest/41";

/// Azure DevOps answering about PR 41 as [`Forge`] has it.
struct AzureSide(Forge);

impl Transport for AzureSide {
    fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, ClientError>> {
        let path = request
            .url
            .split('?')
            .next()
            .unwrap_or_default()
            .to_string();
        let found =
            path == "https://dev.azure.com/acme/Shop/_apis/git/repositories/widget/pullRequests/41";
        let branch = path.ends_with("/repositories/widget/refs");
        let found = found || branch;
        let refs = json!({ "value": [
            { "name": "refs/heads/factory/7", "objectId": self.0.head() },
        ] });
        let pr = json!({
            "pullRequestId": 41,
            "status": if *self.0.merged.lock().unwrap() { "completed" } else { "active" },
            "isDraft": true,
            "sourceRefName": "refs/heads/factory/7",
            "targetRefName": "refs/heads/main",
            "lastMergeSourceCommit": { "commitId": self.0.head() },
            "lastMergeTargetCommit": { "commitId": BASE },
        });
        let body = if branch { refs } else { pr };
        Box::pin(async move {
            Ok(Response {
                status: if found { 200 } else { 404 },
                body: body.to_string().into_bytes(),
            })
        })
    }
}

impl Review {
    /// Moves the run's repo and PR to Azure DevOps.
    async fn moves_to_azure(&mut self) {
        azure_boards::configure(&self.api, "https://dev.azure.com/acme");
        let github = GithubEndpoints::loopback("http://127.0.0.1:1", "http://127.0.0.1:1/graphql");
        self.api.state.forge = ForgeState::with_azure_transport(
            github.unwrap(),
            Arc::new(AzureSide(self.forge.clone())),
        );
        sqlx::query("UPDATE repos SET owner = '_git', clone_url = $1 WHERE repo = 'widget'")
            .bind(AZURE_CLONE)
            .execute(self.db())
            .await
            .unwrap();
        for table in ["factory_tickets", "workspace_repo_pr"] {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE {table} SET pr_url = $1"
            )))
            .bind(AZURE_PR)
            .execute(self.db())
            .await
            .unwrap();
        }
    }
}

#[tokio::test]
async fn a_pr_in_azure_devops_is_reviewed_shipped_and_seen_merged() {
    let mut review = Review::start(2, vec![pass()]).await;
    // The line merging its own PRs changes nothing on Azure DevOps.
    review.set_merge("auto", "auto").await;
    review.moves_to_azure().await;
    review.review_until_shipping().await;

    let calls = review.forge.calls.lock().unwrap().clone();
    let (fetch, _) = calls
        .iter()
        .find(|(args, _)| args.iter().any(|a| a == "fetch"))
        .unwrap();
    assert!(
        fetch.contains(&"+refs/heads/factory/7:refs/factory/pull/41".to_string()),
        "{fetch:?}"
    );

    let (ship, provider, url): (Value, String, String) = sqlx::query_as(
        "SELECT w.ship, l.ref->>'provider', l.ref->>'url'
         FROM work_streams w JOIN work_stream_links l ON l.stream_id = w.id AND l.kind = 'pr'",
    )
    .fetch_one(review.db())
    .await
    .unwrap();
    assert_eq!(ship["repo"], "acme/Shop/widget");
    assert_eq!((provider.as_str(), url.as_str()), ("azure", AZURE_PR));
    // The bell rings just after the ticket gets its stream.
    let target: Value = review
        .until("the ready bell", async || {
            sqlx::query_scalar("SELECT nav_target FROM attention_items WHERE title = $1")
                .bind("Factory PR ready: _git/widget#41")
                .fetch_optional(review.db())
                .await
                .unwrap()
        })
        .await;
    assert_eq!(
        (&target["org"], &target["project"], &target["prId"]),
        (&json!("acme"), &json!("Shop"), &json!(41)),
        "{target}"
    );

    review.tick_later().await;
    assert_eq!(review.run().await.status, "pr_open");
    review.forge.set_merged();
    review.tick_after(20).await;
    assert_eq!(review.run().await.status, "merged");
}

#[tokio::test]
async fn an_azure_repo_in_another_organization_isnt_read_with_this_ones_token() {
    let mut review = Review::start(2, vec![pass()]).await;
    review.moves_to_azure().await;
    azure_boards::configure(&review.api, "https://dev.azure.com/other");
    review.tick().await;
    review.tick().await;
    assert_eq!(review.run().await.status, "building");
    assert!(review.forge.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_azure_pr_merged_before_its_review_ends_its_run_as_merged() {
    let mut review = Review::start(2, vec![]).await;
    review.moves_to_azure().await;
    review.forge.set_merged();
    review
        .tick_until("the run to end", |r| r.status == "merged")
        .await;
    assert!(review.forge.calls.lock().unwrap().is_empty());
    assert!(review.open_request().await.is_none());
}

// ---- what the code does that nobody asked for ----

/// A pass whose first criterion covers `covers`, and whose `asked` are the
/// behaviours the ticket is said to ask for.
fn pass_covering(covers: Value, asked: Value) -> Reply {
    let mut answer = reply_value(pass());
    answer["criteria"][0]["covers"] = covers;
    answer["askedByTicket"] = asked;
    Reply::Answer(answer)
}

const A_PATCH: &str = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n\
    @@ -1,1 +1,1 @@\n-fn old() {}\n+fn devices() {}\n";

impl Review {
    /// What the blind reader says the code does: each behaviour and whether it
    /// is minor.
    fn code_does(&self, behaviours: &[(&str, bool)]) {
        self.reader_answers("behaviours.jsonl", behaviours);
    }

    fn reader_answers(&self, file: &str, behaviours: &[(&str, bool)]) {
        let behaviours: Vec<Value> = behaviours
            .iter()
            .map(|(behaviour, minor)| {
                json!({ "behaviour": behaviour, "path": "src/a.rs", "line": 1,
                        "quote": "fn devices() {}", "minor": minor })
            })
            .collect();
        let line = result_line(json!({ "structured_output": { "behaviours": behaviours } }));
        std::fs::write(self.dir.path().join(file), lines(&[line])).unwrap();
    }

    /// Makes the blind reader's fake do what the file `name` stands for.
    fn reader(&self, name: &str) {
        std::fs::write(self.dir.path().join(name), "").unwrap();
    }
}

#[tokio::test]
async fn a_behaviour_nobody_asked_for_goes_back_to_the_builder_though_the_reviewer_passed() {
    let review = Review::start(2, vec![pass_covering(json!(["B1"]), json!([]))]).await;
    review.code_does(&[("Lists devices", false), ("Refuses big uploads", false)]);
    review.review_until_stage("build").await;
    let reviews = review.reviews().await;
    assert_eq!(reviews[0]["verdict"], "fix");
    let nobody_asked = json!([{
        "criterion": null, "kind": "out_of_scope", "location": "src/a.rs:1",
        "detail": "Nobody asked for this: Refuses big uploads",
    }]);
    assert_eq!(reviews[0]["findings"], nobody_asked);
    assert_eq!(
        reviews[0]["uncovered"],
        json!([{ "behaviour": "Refuses big uploads", "path": "src/a.rs", "line": 1 }])
    );
    assert!(reviews[0]["costUsd"].as_f64().unwrap() > 0.0, "{reviews:?}");
    let prompt = review.read("prompt-1.txt");
    assert!(prompt.contains("Refuses big uploads"), "{prompt}");
}

#[tokio::test]
async fn the_blind_reader_sees_neither_the_ticket_nor_the_prs_words() {
    let review = Review::start(2, vec![pass()]).await;
    *review.forge.body.lock().unwrap() = "Adds the devices page.".into();
    review.review_until_shipping().await;
    let run = review.run().await;
    let prompt = review.read("reader-prompt.txt");
    for hidden in [
        run.source_title.as_str(),
        "Adds the devices page.",
        run.criteria()[0].as_str(),
    ] {
        assert!(!prompt.contains(hidden), "{hidden}: {prompt}");
    }
    let files = review.read("reader-files.txt");
    assert!(files.contains("patches/src/a.rs.diff"), "{files}");
    assert!(!files.contains("pr.diff"), "{files}");
    assert!(!files.contains("pr.md"), "{files}");
}

#[tokio::test]
async fn only_the_users_words_can_ask_for_a_behaviour() {
    // The builder wrote the PR's description, so it can't ask for anything.
    let review = Review::start(0, vec![pass_quoting("Refuse big uploads.")]).await;
    *review.forge.body.lock().unwrap() = "Refuse big uploads.".into();
    review.code_does(&[("Refuses big uploads", false)]);
    let request = review.request_until("pr_review_unresolved").await;
    assert!(
        request["checkerNotes"]
            .as_str()
            .unwrap()
            .contains("Nobody asked for this: Refuses big uploads"),
        "{request}"
    );

    // The same words from the user do.
    review.queue_replies(vec![pass_quoting("Refuse big uploads.")]);
    let (status, body) = review
        .answer(
            &request,
            json!({ "choice": "Fix again", "answer": "Keep it. Refuse big uploads." }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    review.report_done(None).await.unwrap();
    review.review_until_shipping().await;
    let prompt = review.read("prompt-2.txt");
    assert!(prompt.contains("Keep it. Refuse big uploads."), "{prompt}");
}

/// A pass that says the user asked for the first behaviour with `quote`.
fn pass_quoting(quote: &str) -> Reply {
    pass_covering(json!([]), json!([{ "id": "B1", "quote": quote }]))
}

#[tokio::test]
async fn a_note_on_the_run_asks_for_a_behaviour_and_its_sentence_is_shown() {
    let review = Review::start(2, vec![pass_quoting("refuse big uploads")]).await;
    review.code_does(&[("Refuses big uploads", false)]);
    let (status, body) = review
        .api
        .call(
            "POST",
            &format!("/api/factory/runs/{}/notes", review.run_id),
            Some(json!({ "text": "Looks good. Also refuse big uploads, over 10 MB." })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    review.review_until_shipping().await;
    let reviews = review.reviews().await;
    assert_eq!(
        reviews[0]["covered"],
        json!([{
            "behaviour": "Refuses big uploads", "path": "src/a.rs", "line": 1,
            "criteria": [], "quote": "Also refuse big uploads, over 10 MB.",
        }])
    );
    assert_eq!(reviews[0]["uncovered"], json!([]));
}

/// Has the builder ask "Should it refuse big uploads?", answers it with
/// `answer`, and reports the build done.
async fn answer_the_builder(review: &Review, answer: Value) {
    review.review_until_stage("build").await;
    let key = format!("ws-claude:{}", review.workspace);
    let step = bound_step(review.db(), &key).await.unwrap().unwrap();
    let options = ["Refuse them", "Take them"].map(|label| RequestOption {
        label: label.into(),
        recommended: false,
    });
    let input = AskInput {
        question: "Should it refuse big uploads?".into(),
        options: options.into(),
    };
    ask_human(review.db(), step, input).await.unwrap();
    let request = review.open_request().await.unwrap();
    let (status, body) = review.answer(&request, answer).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    review.report_done(None).await.unwrap();
}

#[tokio::test]
async fn an_answer_to_the_builders_question_asks_for_a_behaviour() {
    for (quote, answer) in [
        ("Refuse them", json!({ "choice": "Refuse them" })),
        (
            "refuse any over 10 MB",
            json!({ "answer": "Yes, refuse any over 10 MB." }),
        ),
    ] {
        let review = Review::start(2, vec![fix(), pass_quoting(quote)]).await;
        review.code_does(&[("Refuses big uploads", false)]);
        answer_the_builder(&review, answer).await;
        review.review_until_shipping().await;
        // The question is there for context.
        let prompt = review.read("prompt-2.txt");
        assert!(prompt.contains("Should it refuse big uploads?"), "{prompt}");
    }
}

#[tokio::test]
async fn an_answer_to_a_blocked_builder_asks_for_a_behaviour() {
    let review = Review::start(2, vec![fix(), pass_quoting("refuse any over 10 MB")]).await;
    review.code_does(&[("Refuses big uploads", false)]);
    review.review_until_stage("build").await;
    let key = format!("ws-claude:{}", review.workspace);
    let step = bound_step(review.db(), &key).await.unwrap().unwrap();
    let blocked = CompleteInput {
        outcome: StepOutcome::Blocked,
        summary: "I can't tell what to do with big uploads.".into(),
        data: None,
    };
    complete_step(&review.api.state, step, &key, blocked)
        .await
        .unwrap();
    let request = review.open_request().await.unwrap();
    let answer = json!({
        "choice": "Continue the build",
        "answer": "Yes, refuse any over 10 MB.",
    });
    let (status, body) = review.answer(&request, answer).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    review.report_done(None).await.unwrap();
    review.review_until_shipping().await;
    let reviews = review.reviews().await;
    assert_eq!(
        reviews[1]["covered"][0]["quote"],
        "Yes, refuse any over 10 MB."
    );
}

#[tokio::test]
async fn the_builders_question_doesnt_ask_for_a_behaviour_itself() {
    let quoting = pass_quoting("refuse big uploads");
    let review = Review::start(2, vec![fix(), quoting]).await;
    review.code_does(&[("Refuses big uploads", false)]);
    answer_the_builder(&review, json!({ "choice": "Take them" })).await;
    review.review_until_stage("build").await;
    let reviews = review.reviews().await;
    assert_eq!(reviews[1]["verdict"], "fix", "{reviews:?}");
}

#[tokio::test]
async fn a_reader_whose_list_is_full_is_asked_for_the_rest() {
    let review = Review::start(0, vec![pass(), pass()]).await;
    let texts: Vec<String> = (1..=12).map(|i| format!("Rewords log line {i}")).collect();
    let full: Vec<(&str, bool)> = texts.iter().map(|t| (t.as_str(), true)).collect();
    review.code_does(&full);
    review.reader_answers("rest.jsonl", &[("Refuses big uploads", false)]);
    let request = review.request_until("pr_review_unresolved").await;
    let reviews = review.reviews().await;
    assert_eq!(reviews[0]["ledgerNotes"], json!([]));
    assert_eq!(reviews[0]["uncovered"].as_array().unwrap().len(), 13);
    assert_eq!(reviews[0]["findings"].as_array().unwrap().len(), 1);

    // A second full list may still leave something out, so a pass isn't clean.
    std::fs::remove_file(review.dir.path().join("rest.jsonl")).unwrap();
    let (status, body) = review
        .answer(
            &request,
            json!({ "choice": "Fix again", "answer": "Drop it." }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    review.report_done(None).await.unwrap();
    let request = review.request_until("pr_review_unresolved").await;
    assert!(
        request["body"].as_str().unwrap().contains("list was full"),
        "{request}"
    );
}

#[tokio::test]
async fn a_minor_behaviour_nobody_asked_for_is_shown_but_doesnt_hold_the_pr() {
    let review = Review::start(2, vec![pass()]).await;
    review.code_does(&[("Rewords a log line", true)]);
    review.review_until_shipping().await;
    let reviews = review.reviews().await;
    assert_eq!(reviews[0]["findings"], json!([]));
    assert_eq!(reviews[0]["uncovered"][0]["minor"], true, "{reviews:?}");
}

#[tokio::test]
async fn a_blind_reader_that_keeps_failing_leaves_the_pr_to_the_user() {
    let review = Review::start(2, vec![pass()]).await;
    review.reader("reader-crash");
    let request = review.request_until("pr_review_unresolved").await;
    assert_eq!(
        labels(&request),
        ["Fix again", "Ship it as is", "Fail the run"]
    );
    assert_eq!(review.reviews().await.len(), 1);
}

#[tokio::test]
async fn one_blind_reader_of_two_failing_leaves_the_pr_to_the_user() {
    let review = Review::start(2, vec![pass_covering(json!(["B1"]), json!([]))]).await;
    let github = review.merges_itself().await;
    review.forge.set_names("M\tsrc/a.rs\nM\tsrc/b.rs\n");
    // Two of these are more than one reader is given.
    let lines = 25_000;
    let big = format!(
        "--- a/src/a.rs\n+++ b/src/a.rs\n@@ -0,0 +1,{lines} @@\n{}",
        "+let x = 1;\n".repeat(lines)
    );
    *review.forge.file_diff.lock().unwrap() = Some(big);
    review.code_does(&[("Lists devices", false)]);
    review.reader("reader-crash-2");
    let request = review.request_until("pr_review_unresolved").await;
    assert_eq!(
        labels(&request),
        ["Fix again", "Ship it as is", "Fail the run"]
    );
    let reviews = review.reviews().await;
    let notes = reviews[0]["ledgerNotes"].as_array().unwrap();
    assert!(
        notes.contains(&json!(
            "A blind reader failed twice, so its files weren't checked."
        )),
        "{notes:?}"
    );
    // What the other one listed still counts.
    assert_eq!(reviews[0]["covered"][0]["criteria"], json!([1]));
    review.tick_later().await;
    assert!(github.log().is_empty(), "{:?}", github.log());
}

#[tokio::test]
async fn comments_that_couldnt_be_removed_are_shown_but_dont_hold_the_pr() {
    let review = Review::start(2, vec![pass()]).await;
    review.forge.set_names("M\tbuild.zig\n");
    review.review_until_shipping().await;
    let reviews = review.reviews().await;
    assert_eq!(
        reviews[0]["commentsNote"],
        "Comments couldn't be removed for the blind reader from build.zig."
    );
    assert_eq!(reviews[0]["ledgerNotes"], json!([]));
}

#[tokio::test]
async fn a_pass_with_part_of_the_change_unread_goes_to_the_user_and_never_merges_itself() {
    let review = Review::start(2, vec![pass()]).await;
    let github = review.merges_itself().await;
    *review.forge.diff.lock().unwrap() = A_PATCH.into();
    review.reader("reader-skips");
    let request = review.request_until("pr_review_unresolved").await;
    let body = request["body"].as_str().unwrap();
    assert!(
        body.contains(
            "Part of the change wasn't checked against the ticket. The blind reader didn't \
             finish reading src/a.rs."
        ),
        "{request}"
    );
    let reviews = review.reviews().await;
    assert_eq!(
        reviews[0]["ledgerNotes"],
        json!(["The blind reader didn't finish reading src/a.rs."])
    );

    let (status, body) = review
        .answer(&request, json!({ "choice": "Ship it as is" }))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    review.review_until_shipping().await;
    review.tick().await;
    review.tick_later().await;
    assert!(github.log().is_empty(), "{:?}", github.log());
}

#[tokio::test]
async fn a_pass_that_changes_vendored_code_goes_to_the_user() {
    let review = Review::start(2, vec![pass()]).await;
    review.forge.set_names("M\tvendor/lib.js\n");
    review.request_until("pr_review_unresolved").await;
    let reviews = review.reviews().await;
    assert_eq!(
        reviews[0]["ledgerNotes"],
        json!(["The blind reader wasn't given vendor/lib.js: vendored, built or minified."])
    );
}

#[tokio::test]
async fn a_pr_with_only_docs_is_reviewed_without_a_blind_reader() {
    let review = Review::start(2, vec![pass()]).await;
    review.forge.set_names("M\tdocs/devices.md\n");
    review.review_until_shipping().await;
    assert!(!review.dir.path().join("reader-prompt.txt").exists());
    let reviews = review.reviews().await;
    assert_eq!(reviews[0]["uncovered"], json!([]));
    assert_eq!(reviews[0]["ledgerNotes"], json!([]));
}
