//! Tests for the criteria checker: the read-only Claude Code run that judges
//! refine's criteria before gate A. A fake `claude`, set as the agent
//! command, records its argv and prompt and prints the answers each test
//! queues, one per run.

use std::path::PathBuf;
use std::sync::Arc;

use axum::http::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;
use yarvis_git::FakeGitRunner;
use yarvis_git::runner::{exit, stdout};
use yarvis_server::features::factory::steps::StepStatus;
use yarvis_server::features::workspaces::State;

use crate::agent_runs::{fake_claude, lines, result_line};
use crate::common::features::Api;
use crate::common::until;
use crate::factory_refine::{Refine, complete};

/// What a checker run answers.
enum Reply {
    Answer(Value),
    /// Exits 1 with nothing printed, as a crash does.
    Crash,
    /// Sleeps past any test, for cancelling.
    Hang,
}

/// A run refining on a line with the checker on, the fake claude it uses,
/// and the folder the fake writes to.
struct Checker {
    refine: Refine,
    dir: tempfile::TempDir,
}

impl Checker {
    async fn start(settings: Value, replies: Vec<Reply>) -> Self {
        Self::start_with(settings, replies, "").await
    }

    /// `status` is what `git status --porcelain` prints in the planner's
    /// checkout. Every other git call fails, as offline.
    async fn start_with(settings: Value, replies: Vec<Reply>, status: &'static str) -> Self {
        let mut line = json!({ "criteriaReview": "on" });
        for (key, value) in settings.as_object().unwrap() {
            line[key] = value.clone();
        }
        let refine = Refine::start_with(line, move |api: &mut Api| {
            let root = tempfile::tempdir().unwrap();
            api.state.workspaces = State::with_root(root.path())
                .with_git(Arc::new(FakeGitRunner::new(move |args| {
                    if args.first().map(String::as_str) == Some("status") {
                        stdout(status)
                    } else {
                        exit(1, "offline")
                    }
                })))
                .with_starter(|_| Box::pin(async { Err("no sessions in tests".to_string()) }));
            root
        })
        .await;
        refine.hold_planning_active().await;
        // Provisioning never ran, so the checkout the checker reads is made here.
        let worktree: String =
            sqlx::query_scalar("SELECT worktree_path FROM workspace_repos WHERE workspace_id = $1")
                .bind(refine.planning)
                .fetch_one(refine.api().db())
                .await
                .unwrap();
        std::fs::create_dir_all(&worktree).unwrap();

        let dir = tempfile::tempdir().unwrap();
        let d = std::fs::canonicalize(dir.path()).unwrap();
        for (i, reply) in replies.iter().enumerate() {
            let n = i + 1;
            match reply {
                Reply::Answer(answer) => std::fs::write(
                    d.join(format!("answer-{n}.jsonl")),
                    lines(&[result_line(json!({ "structured_output": answer }))]),
                )
                .unwrap(),
                Reply::Crash => std::fs::write(d.join(format!("crash-{n}")), "").unwrap(),
                Reply::Hang => std::fs::write(d.join(format!("hang-{n}")), "").unwrap(),
            }
        }
        let d = d.display();
        let program = fake_claude(
            dir.path(),
            "claude",
            &format!(
                r#"n=$(cat "{d}/count" 2>/dev/null || echo 0); n=$((n+1)); echo $n > "{d}/count"
cat > "{d}/prompt.tmp"; mv "{d}/prompt.tmp" "{d}/prompt-$n.txt"
printf '%s\n' "$@" > "{d}/argv.tmp"; mv "{d}/argv.tmp" "{d}/argv-$n.txt"
[ -e "{d}/crash-$n" ] && exit 1
[ -e "{d}/hang-$n" ] && sleep 60
cat "{d}/answer-$n.jsonl""#
            ),
        );
        refine
            .api()
            .state
            .settings
            .set_agent(None, Some(program))
            .unwrap();
        Self { refine, dir }
    }

    fn api(&self) -> &Api {
        self.refine.api()
    }

    fn file(&self, name: &str) -> PathBuf {
        std::fs::canonicalize(self.dir.path()).unwrap().join(name)
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.file(name)).unwrap()
    }

    async fn stage(&self) -> Option<String> {
        self.refine.run().await.stage
    }

    /// Ticks, which starts the checker, then waits for the run to leave review.
    async fn review_until_stage(&self, stage: &str) {
        self.refine.tick().await;
        until(&format!("the run to reach {stage}"), || async {
            (self.stage().await.as_deref() == Some(stage)).then_some(())
        })
        .await;
    }

    async fn reviews(&self) -> Vec<Value> {
        let (status, body) = self.api().get("/api/factory/runs").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let run = body["runs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == json!(self.refine.run_id))
            .unwrap()
            .clone();
        run["criteriaReviews"].as_array().unwrap().clone()
    }

    async fn agent_run_status(&self, id: &str) -> String {
        sqlx::query_scalar("SELECT status FROM agent_runs WHERE id = $1")
            .bind(Uuid::parse_str(id).unwrap())
            .fetch_one(self.api().db())
            .await
            .unwrap()
    }
}

fn pass() -> Reply {
    Reply::Answer(json!({ "verdict": "pass", "problems": [] }))
}

fn revise(detail: &str) -> Reply {
    Reply::Answer(json!({
        "verdict": "revise",
        "problems": [{ "kind": "missing", "criterion": 1, "detail": detail }],
    }))
}

fn arg_after<'a>(argv: &'a [&'a str], flag: &str) -> Option<&'a str> {
    let at = argv.iter().position(|a| *a == flag)?;
    argv.get(at + 1).copied()
}

#[tokio::test]
async fn a_pass_goes_on_to_the_build_and_the_checker_reads_with_no_mcp_servers() {
    let checker = Checker::start(json!({}), vec![pass()]).await;
    checker
        .refine
        .report_ok(complete(&["The page lists devices"]))
        .await;
    assert_eq!(checker.stage().await.as_deref(), Some("criteria_review"));
    // The review step isn't bound to the planner's terminal, so the planner
    // gets no factory tools while it runs.
    let steps = checker.refine.steps().await;
    let review = steps.iter().find(|s| s.kind == "criteria_review").unwrap();
    assert_eq!(review.session_key, None);
    let tools = checker
        .refine
        .mcp
        .list_tools(&checker.refine.terminal())
        .await;
    assert!(
        !tools.iter().any(|t| t == "factory_complete_step"),
        "{tools:?}"
    );

    checker.review_until_stage("build_queued").await;

    // No MCP servers at all: strict config with none given, and no settings
    // files that could add one. Only the read tools.
    let argv = checker.read("argv-1.txt");
    let argv: Vec<&str> = argv.lines().collect();
    assert!(argv.contains(&"--strict-mcp-config"), "{argv:?}");
    assert!(
        !argv.iter().any(|a| a.starts_with("--mcp-config")),
        "{argv:?}"
    );
    assert_eq!(arg_after(&argv, "--setting-sources"), Some(""));
    assert!(!argv.contains(&"--plugin-dir"), "{argv:?}");
    assert!(!argv.contains(&"--agent"), "{argv:?}");
    // Each list is the arguments after its flag, up to the next flag.
    let listed = |flag: &str| -> Vec<&str> {
        let at = argv.iter().position(|a| *a == flag).expect(flag);
        argv[at + 1..]
            .iter()
            .take_while(|a| !a.starts_with("--"))
            .copied()
            .collect()
    };
    assert_eq!(listed("--allowedTools"), ["Read", "Grep", "Glob"]);
    let denied = listed("--disallowedTools");
    for tool in ["Bash", "Write", "Edit", "WebFetch", "Task"] {
        assert!(denied.contains(&tool), "{denied:?}");
    }

    // The ticket and the criteria reach it fenced, and it's told to judge
    // the committed code.
    let prompt = checker.read("prompt-1.txt");
    assert!(prompt.contains("committed code"), "{prompt}");
    assert!(!prompt.contains("uncommitted changes"), "{prompt}");
    assert!(prompt.contains("1. The page lists devices"), "{prompt}");
    assert!(prompt.contains("Do the thing."), "{prompt}");

    let reviews = checker.reviews().await;
    assert_eq!(reviews.len(), 1, "{reviews:?}");
    assert_eq!(reviews[0]["verdict"], "pass");
    assert_eq!(reviews[0]["round"], 1);
    assert_eq!(reviews[0]["checkoutDirty"], false);
    assert_eq!(reviews[0]["criteria"], json!(["The page lists devices"]));
    let agent_run = reviews[0]["agentRunId"].as_str().unwrap();
    assert_eq!(checker.agent_run_status(agent_run).await, "succeeded");

    checker.refine.tick().await;
    assert!(checker.refine.run().await.workspace_id.is_some());
}

#[tokio::test]
async fn a_pass_on_an_ask_line_waits_at_gate_a() {
    let checker = Checker::start(json!({ "gateA": "ask" }), vec![pass()]).await;
    checker.refine.report_ok(complete(&["It works"])).await;
    checker.review_until_stage("gate_a").await;
    let request = checker.refine.only_request().await;
    assert_eq!(request["kind"], "gate");
    assert_eq!(
        request["title"],
        "Factory criteria to approve: acme/widget#7"
    );
}

#[tokio::test]
async fn a_revise_sends_the_criteria_back_to_the_planner_until_they_pass() {
    let checker = Checker::start(
        json!({}),
        vec![revise("Nothing covers the empty list."), pass()],
    )
    .await;
    checker
        .refine
        .report_ok(complete(&["The page lists devices"]))
        .await;
    checker.review_until_stage("refine").await;

    // A new refine step on the planner's terminal, and the planner can
    // report again.
    let steps = checker.refine.steps().await;
    let kinds: Vec<(&str, StepStatus)> =
        steps.iter().map(|s| (s.kind.as_str(), s.status)).collect();
    assert_eq!(
        kinds,
        [
            ("refine", StepStatus::Done),
            ("criteria_review", StepStatus::Done),
            ("refine", StepStatus::Running)
        ]
    );
    let review = &steps[1];
    assert_eq!(review.outcome, None);
    assert_eq!(
        review.summary.as_deref(),
        Some("The criteria checker asked for changes (1 found).")
    );
    let reviews = checker.reviews().await;
    assert_eq!(reviews[0]["verdict"], "revise");
    assert_eq!(
        reviews[0]["problems"],
        json!([{ "kind": "missing", "criterion": 1, "detail": "Nothing covers the empty list." }])
    );

    checker
        .refine
        .report_ok(complete(&[
            "The page lists devices",
            "An empty list says so",
        ]))
        .await;
    checker.review_until_stage("build_queued").await;
    let reviews = checker.reviews().await;
    assert_eq!(reviews.len(), 2, "{reviews:?}");
    assert_eq!(reviews[1]["verdict"], "pass");
    assert_eq!(reviews[1]["round"], 2);
    assert_eq!(
        reviews[1]["criteria"],
        json!(["The page lists devices", "An empty list says so"])
    );
}

#[tokio::test]
async fn a_revise_past_the_last_round_asks_the_user_even_on_an_auto_line() {
    let checker = Checker::start(
        json!({ "criteriaReviewRounds": 1 }),
        vec![revise("Too vague to check.")],
    )
    .await;
    checker.refine.report_ok(complete(&["It works"])).await;
    checker.review_until_stage("gate_a").await;
    let request = checker.refine.only_request().await;
    assert_eq!(request["kind"], "gate");
    assert_eq!(
        request["title"],
        "Factory criteria to approve, the checker still has concerns: acme/widget#7"
    );
    // The checker's words aren't put in the planner's mouth.
    assert!(!request["body"].as_str().unwrap().contains("Too vague"));

    let (status, _) = checker
        .refine
        .answer(&request, json!({ "choice": "Approve" }))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(checker.stage().await.as_deref(), Some("build_queued"));
}

#[tokio::test]
async fn a_crash_is_retried_once_then_the_user_is_asked() {
    let checker = Checker::start(json!({}), vec![Reply::Crash, Reply::Crash, pass()]).await;
    checker.refine.report_ok(complete(&["It works"])).await;
    checker.refine.tick().await;
    let request = until("the escalation", || async {
        checker.refine.open_requests().await.into_iter().next()
    })
    .await;
    assert_eq!(request["kind"], "escalation");
    assert_eq!(
        request["title"],
        "Factory criteria review failed: acme/widget#7"
    );
    assert_eq!(request["bodySource"], "app");
    assert!(
        request["body"].as_str().unwrap().contains("the run failed"),
        "{request}"
    );
    let options: Vec<&str> = request["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["label"].as_str().unwrap())
        .collect();
    assert_eq!(options, ["Review again", "Fail the run"]);
    assert_eq!(checker.read("count").trim(), "2");
    let reviews = checker.reviews().await;
    assert_eq!(reviews.len(), 2);
    assert!(
        reviews
            .iter()
            .all(|r| r["error"].is_string() && r["round"] == 1)
    );
    // Held for the user: still in review, and no time limit applies.
    assert_eq!(checker.stage().await.as_deref(), Some("criteria_review"));

    let (status, body) = checker
        .refine
        .answer(&request, json!({ "choice": "Review again" }))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["restarted"], true);
    checker.review_until_stage("build_queued").await;
}

#[tokio::test]
async fn an_answer_in_the_wrong_shape_counts_as_a_failure_and_is_retried() {
    let checker = Checker::start(
        json!({}),
        vec![
            Reply::Answer(json!({ "verdict": "revise", "problems": [] })),
            pass(),
        ],
    )
    .await;
    checker.refine.report_ok(complete(&["It works"])).await;
    checker.review_until_stage("build_queued").await;
    let reviews = checker.reviews().await;
    assert_eq!(reviews.len(), 2, "{reviews:?}");
    assert!(
        reviews[0]["error"]
            .as_str()
            .unwrap()
            .contains("at least one problem"),
        "{reviews:?}"
    );
    assert_eq!(reviews[1]["verdict"], "pass");
    assert_eq!(reviews[1]["round"], 1);
}

#[tokio::test]
async fn failing_the_run_from_the_escalation_ends_it() {
    let checker = Checker::start(json!({}), vec![Reply::Crash, Reply::Crash]).await;
    checker.refine.report_ok(complete(&["It works"])).await;
    checker.refine.tick().await;
    let request = until("the escalation", || async {
        checker.refine.open_requests().await.into_iter().next()
    })
    .await;
    let (status, body) = checker
        .refine
        .answer(&request, json!({ "choice": "Fail the run" }))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(checker.refine.run().await.status, "failed");
}

#[tokio::test]
async fn a_dirty_checkout_is_recorded_and_the_checker_told_to_ignore_it() {
    let checker = Checker::start_with(json!({}), vec![pass()], " M src/lib.rs\n").await;
    checker.refine.report_ok(complete(&["It works"])).await;
    checker.review_until_stage("build_queued").await;
    let reviews = checker.reviews().await;
    assert_eq!(reviews[0]["checkoutDirty"], true);
    let prompt = checker.read("prompt-1.txt");
    assert!(prompt.contains("uncommitted changes"), "{prompt}");
}

#[tokio::test]
async fn cancelling_a_run_in_review_cancels_its_checker() {
    let checker = Checker::start(json!({}), vec![Reply::Hang]).await;
    checker.refine.report_ok(complete(&["It works"])).await;
    checker.refine.tick().await;
    let agent_run = until("the checker to start", || async {
        checker.reviews().await.first()?["agentRunId"]
            .as_str()
            .map(String::from)
    })
    .await;
    checker.refine.cancel().await;
    until("the checker run to be cancelled", || async {
        (checker.agent_run_status(&agent_run).await == "cancelled").then_some(())
    })
    .await;
    let reviews = checker.reviews().await;
    assert_eq!(reviews[0]["error"], "the run ended");
}

#[tokio::test]
async fn a_line_refuses_checker_rounds_out_of_range() {
    let api = Api::new().await;
    let repo = crate::factory::add_repo(&api).await;
    for rounds in [0, 6] {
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
                    "criteriaReviewRounds": rounds,
                }] }),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }
}
